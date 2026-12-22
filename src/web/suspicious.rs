//! 阶段 A: 疑似操控钱包统一发现中心 (`GET /api/suspicious`)
//!
//! 将「扩展集群扫描(含亏损配合号+对敲/利益转移)」「盘口三段骤降+毒流」「历史异常盈利预警」
//! 「尾盘集中大额交易」归并成一张按复核优先级排序的统一待复核清单，并与 `research.json` 的
//! 持久化复核状态(`待复核 / 观察中 / 已排除` + 新关键证据自动重提)打通。
//! 所有时间判断严格受 `as_of_cutoff(zone, end, now_s)` 约束，杜绝未来信息泄露到历史回看。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::clock::shift_date;
use crate::rounds::{f, record_buy, record_volume};

use super::app::{market_label, App, Market};
use super::research::{
    as_of_cutoff, canonical_review_id, clusters_for_market_with_seeds, parse_funding_events, predators, ReviewEntry,
};
use super::{Fail, Out};

/// 能触发「已排除线索自动重回待复核」的高价值关键行为信号代码
const CRITICAL_REOPEN_CODES: &[&str] = &[
    "wash_direct",
    "one_way_transfer",
    "book_pre_drop",
    "predator_toxic",
    "coord_sync",
    "rotation",
    "late_round",
    "anomaly_t3",
    "new_cluster_member",
];

#[derive(Default, Clone)]
pub(crate) struct LateRoundWallet {
    spelling: String,
    total_rounds: usize,
    late_rounds: usize,
    late_wins: usize,
    late_buy_usd: i64,
    total_pnl: i64,
    total_volume: i64,
    last_active: i64,
    samples: Vec<Value>,
}

fn scan_late_round_day(market: &Market, day: Date, late_start_offset: i64) -> Arc<HashMap<String, LateRoundWallet>> {
    let Ok(info) = market.engine.day_info(day) else {
        return Arc::new(HashMap::new());
    };
    if info.settled <= 0 {
        return Arc::new(HashMap::new());
    }
    let cache_key = (day, info.signature.clone());
    if let Ok(guard) = market.late_day_cache.lock() {
        if let Some(hit) = guard.get(&cache_key) {
            return Arc::clone(hit);
        }
    }
    let Ok(slots) = market.engine.slots(day) else {
        return Arc::new(HashMap::new());
    };
    let mut day_agg: HashMap<String, LateRoundWallet> = HashMap::new();
    for chunk in slots.chunks(300) {
        let Ok(raw_rows) = market.engine.cache.raw_rounds_exact(market.series(), chunk, true) else {
            continue;
        };
        for rr in raw_rows {
            if rr.state != crate::rounds::State::Settled.as_str() {
                continue;
            }
            let Ok(stats) = crate::cache::decode_stats(rr.data.as_deref()) else {
                continue;
            };
            let start = rr.start;
            for (addr, vals) in &stats {
                if vals.len() <= f::T_LAST {
                    continue;
                }
                let buy = record_buy(vals);
                let vol = record_volume(vals);
                let pnl = vals[f::PNL];
                let t_first = vals[f::T_FIRST];
                let t_last = vals[f::T_LAST];
                let key = addr.to_ascii_lowercase();
                let w = day_agg.entry(key).or_insert_with(|| LateRoundWallet {
                    spelling: addr.clone(),
                    ..Default::default()
                });
                w.total_rounds += 1;
                w.total_pnl += pnl;
                w.total_volume += vol;
                let act = start + t_last;
                if act > w.last_active {
                    w.last_active = act;
                }
                // 尾盘集中入场: 首笔就在最后 20% 时段内且单轮买入 >= 80U
                if t_first >= late_start_offset && buy >= 80_000_000 {
                    w.late_rounds += 1;
                    w.late_buy_usd += buy;
                    if pnl > 0 {
                        w.late_wins += 1;
                    }
                    if w.samples.len() < 8 {
                        w.samples.push(json!({
                            "start": start,
                            "offsetSec": t_first,
                            "tLast": t_last,
                            "buyUsd": buy,
                            "pnl": pnl,
                            "kind": "late_round",
                        }));
                    }
                }
            }
        }
    }
    let arc = Arc::new(day_agg);
    if let Ok(mut guard) = market.late_day_cache.lock() {
        // 移除同一天的旧签名缓存并限制缓存容量上限
        guard.retain(|(d, _), _| *d != day);
        if guard.len() >= 45 {
            if let Some(oldest) = guard.keys().min_by_key(|(d, _)| *d).cloned() {
                guard.remove(&oldest);
            }
        }
        guard.insert(cache_key, Arc::clone(&arc));
    }
    arc
}

/// 扫描所选时间窗口内已结算轮次缓存(纯本地 SQLite + 按日签名内存缓存)，识别「临近结算尾盘集中大额交易」钱包。
fn scan_late_round_anomalies(
    market: &Market,
    dates: &[Date],
) -> HashMap<String, LateRoundWallet> {
    let interval = market.engine.interval.max(60);
    // 尾盘窗口: 最后 20% 时段(5m 市场为最后 60s; 15m 为最后 90s; 限制在 45..=90s)
    let late_win = (interval / 5).clamp(45, 90);
    let late_start_offset = interval - late_win;

    let mut agg: HashMap<String, LateRoundWallet> = HashMap::new();
    // 每一天几个线程一起扫(第一次要解压当天每一轮), 再按日期顺序合起来(和一天天扫的结果一样)
    let day_maps = super::par_map(dates.to_vec(), super::heavy_threads(), |day| scan_late_round_day(market, day, late_start_offset));
    for day_map in day_maps {
        for (key, dw) in day_map.iter() {
            let w = agg.entry(key.clone()).or_insert_with(|| LateRoundWallet {
                spelling: dw.spelling.clone(),
                ..Default::default()
            });
            w.total_rounds += dw.total_rounds;
            w.late_rounds += dw.late_rounds;
            w.late_wins += dw.late_wins;
            w.late_buy_usd += dw.late_buy_usd;
            w.total_pnl += dw.total_pnl;
            w.total_volume += dw.total_volume;
            if dw.last_active > w.last_active {
                w.last_active = dw.last_active;
            }
            for s in &dw.samples {
                if w.samples.len() < 8 {
                    w.samples.push(s.clone());
                }
            }
        }
    }

    // 仅保留满足显著尾盘集中门槛的钱包: 尾盘 >= 4 轮、占比 >= 65%、尾盘累计买额 >= 500U
    agg.retain(|_, w| {
        w.late_rounds >= 4
            && w.total_rounds >= 4
            && (w.late_rounds as f64 / w.total_rounds as f64) >= 0.65
            && w.late_buy_usd >= 500_000_000
    });
    for w in agg.values_mut() {
        w.samples.sort_unstable_by(|a, b| {
            b.get("start").and_then(Value::as_i64).unwrap_or(0)
                .cmp(&a.get("start").and_then(Value::as_i64).unwrap_or(0))
        });
    }
    agg
}

fn short_addr(a: &str) -> String {
    let chars: Vec<char> = a.chars().collect();
    if chars.len() >= 12 {
        let head: String = chars[..6].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    } else {
        a.to_string()
    }
}

fn priority_rank(p: &str) -> u8 {
    match p {
        "high" => 3,
        "needs_data" => 2,
        _ => 1,
    }
}

fn priority_label(p: &str) -> &'static str {
    match p {
        "high" => "重点复核",
        "needs_data" => "待补数据",
        _ => "低优先",
    }
}

fn signal_matches_filter(codes: &[String], filter: &str) -> bool {
    match filter {
        "" | "all" => true,
        "wash" => codes.iter().any(|c| c == "wash_direct" || c == "one_way_transfer" || c == "opp_sync_pending"),
        "coord" => codes.iter().any(|c| c == "coord_sync" || c == "coord_overlap" || c == "coord_size" || c == "rotation"),
        "book" => codes.iter().any(|c| c == "book_pre_drop" || c == "predator_toxic"),
        "predator" => codes.iter().any(|c| c == "predator_toxic" || c == "book_pre_drop"),
        "late" => codes.iter().any(|c| c == "late_round"),
        "funding" => codes.iter().any(|c| c.starts_with("funding_")),
        "anomaly" => codes.iter().any(|c| c.starts_with("anomaly_")),
        other => codes.iter().any(|c| c == other),
    }
}

fn signal_display_name(code: &str) -> &'static str {
    match code {
        "wash_direct" => "反向同步 / 直接互成交",
        "one_way_transfer" => "利益单向转移",
        "opp_sync_pending" => "反向同步(待补对手缓存)",
        "coord_sync" => "多钱包时间同步协同",
        "coord_overlap" => "场次高度重合",
        "coord_size" => "固定仓位倍数",
        "rotation" => "多号相邻轮换",
        "book_pre_drop" => "盘口骤降后立即吃单",
        "predator_toxic" => "持续毒流吃我挂单",
        "late_round" => "尾盘集中大额交易",
        "funding_direct" => "钱包间资金直转",
        "funding_shared_in" => "共用私人入金源",
        "funding_shared_out" => "共用私人归集",
        "funding_sync" => "充提时间同步",
        "anomaly_t3" => "全站三级异常预警",
        "anomaly_t2" => "全站二级异常预警",
        "anomaly_t1" => "全站一级/特殊异常预警",
        "new_cluster_member" => "老集群新增成员",
        _ => "其他异常信号",
    }
}

fn format_usd_short(micro: i64) -> String {
    let u = micro.abs() as f64 / 1_000_000.0;
    if u >= 1000.0 {
        format!("{:.0}U", u)
    } else {
        format!("{:.1}U", u)
    }
}

/// 匹配持久化复核记录(精准 id 匹配优先；若老集群新增了成员, 自动识别为「老集群扩容」并触发重提)。
fn match_review_entry<'a>(
    reviews: &'a BTreeMap<String, ReviewEntry>,
    id: &str,
    kind: &str,
    addr_lows: &HashSet<String>,
) -> (Option<&'a ReviewEntry>, bool) {
    if let Some(exact) = reviews.get(id) {
        return (Some(exact), false);
    }
    if kind == "cluster" && addr_lows.len() >= 2 {
        // 查找已复核的旧集群是否是当前集群的严格子集(说明老集群出现了新成员!); 等大子集优先保留 watching 而非 dismissed
        let mut best: Option<&ReviewEntry> = None;
        let mut best_overlap = 0usize;
        for entry in reviews.values() {
            if entry.kind != "cluster" || entry.addresses.len() < 2 || entry.addresses.len() >= addr_lows.len() {
                continue;
            }
            let e_set: HashSet<String> = entry.addresses.iter().map(|a| a.to_ascii_lowercase()).collect();
            if e_set.is_subset(addr_lows)
                && (e_set.len() > best_overlap
                    || (e_set.len() == best_overlap
                        && entry.status == "watching"
                        && best.is_none_or(|b| b.status != "watching")))
            {
                best_overlap = e_set.len();
                best = Some(entry);
            }
        }
        if let Some(found) = best {
            return (Some(found), true);
        }
    }
    (None, false)
}

/// 疑似操控钱包统一发现中心主入口 (`GET /api/suspicious`)。
#[allow(clippy::too_many_arguments)]
pub fn suspicious(
    app: &App,
    market: &Market,
    end: Date,
    days: usize,
    status_filter: &str,
    signal_filter: &str,
    fetch_funding: bool,
) -> Out<Value> {
    let days = days.clamp(1, 30);
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }
    let now_s = app.engine.now() as i64;
    let (as_of_sec, _) = as_of_cutoff(&market.engine.zone, end, now_s);
    let start_day = dates[0];
    let window_start_sec = market.engine.zone.instant(start_day.at(0, 0, 0, 0)).div_euclid(1_000_000);

    // 1. 我的亏损对手与盘口三段骤降(只计算一次并覆盖全部已配置 myAddresses, 随后复用于集群选种避免重复扫盘口与 pairs)
    let cfg = app.research.config();
    let mut pred_by_addr: HashMap<String, Value> = HashMap::new();
    let mut book_available = false;
    let mut book_matched_rounds = 0usize;
    for my_addr in cfg.my_addresses.iter().take(5) {
        if let Ok(pv) = predators(app, market, Some(my_addr), end, days, false, 40) {
            if pv.pointer("/book/available").and_then(Value::as_bool).unwrap_or(false) {
                book_available = true;
            }
            book_matched_rounds = book_matched_rounds.max(
                pv.pointer("/book/matchedRounds").and_then(Value::as_u64).unwrap_or(0) as usize,
            );
            if let Some(rows) = pv.get("rows").and_then(Value::as_array) {
                for r in rows {
                    if let Some(a) = r.get("address").and_then(Value::as_str) {
                        let low = a.to_ascii_lowercase();
                        let new_risk = r.get("riskScore").and_then(Value::as_u64).unwrap_or(0);
                        let new_gain = r.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0);
                        match pred_by_addr.get(&low) {
                            Some(prev) => {
                                let prev_risk = prev.get("riskScore").and_then(Value::as_u64).unwrap_or(0);
                                let prev_gain = prev.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0);
                                if new_risk > prev_risk || (new_risk == prev_risk && new_gain > prev_gain) {
                                    pred_by_addr.insert(low, r.clone());
                                }
                            }
                            None => {
                                pred_by_addr.insert(low, r.clone());
                            }
                        }
                    }
                }
            }
        }
    }
    let mut pred_seed_pairs: Vec<(i64, String)> = pred_by_addr
        .values()
        .filter_map(|r| {
            let g = r.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0);
            let a = r.get("address").and_then(Value::as_str)?;
            (g > 0).then(|| (g, a.to_string()))
        })
        .collect();
    pred_seed_pairs.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let pred_seeds: Vec<String> = pred_seed_pairs.into_iter().map(|(_, a)| a).collect();

    // 2. 扩展集群扫描(auto 选种: 盈利+亏损+高量+历史报警+已算亏损对手+本地一跳资金邻居, 严格 < as_of_sec)
    let clu_val = clusters_for_market_with_seeds(
        app,
        market,
        end,
        days,
        "auto",
        None,
        fetch_funding,
        Some(&pred_seeds),
    )?;

    // 3. 历史异常盈利报警(SQL 侧严格限定 window_start_sec <= triggered_at < as_of_sec, 绝不未来穿越也不被新报警挤掉!)
    let mut anomaly_by_addr: HashMap<String, Vec<crate::cache::AnomalyAlertRecord>> = HashMap::new();
    if let Ok(alerts) = app
        .engine
        .cache
        .list_anomaly_alerts_window(None, Some(window_start_sec), Some(as_of_sec), 250)
    {
        for a in alerts {
            anomaly_by_addr.entry(a.address.to_ascii_lowercase()).or_default().push(a);
        }
    }

    // 4. 尾盘集中大额交易扫描(纯本地缓存)
    let late_by_addr = scan_late_round_anomalies(market, &dates);

    // 收集所有涉及地址，统一查昵称/备注/观察状态/链上资金缓存(< as_of_sec)
    let mut all_addrs_set: HashSet<String> = HashSet::new();
    let mut addr_spelling: HashMap<String, String> = HashMap::new();
    let mut remember_addr = |raw: &str| {
        let low = raw.to_ascii_lowercase();
        all_addrs_set.insert(low.clone());
        addr_spelling.entry(low).or_insert_with(|| raw.to_string());
    };
    if let Some(clus) = clu_val.get("clusters").and_then(Value::as_array) {
        for c in clus {
            if let Some(ms) = c.get("members").and_then(Value::as_array) {
                for m in ms {
                    if let Some(a) = m.get("address").and_then(Value::as_str) {
                        remember_addr(a);
                    }
                }
            }
        }
    }
    for (k, v) in &pred_by_addr {
        let sp = v.get("address").and_then(Value::as_str).unwrap_or(k.as_str());
        remember_addr(sp);
    }
    for (k, list) in &anomaly_by_addr {
        let sp = list.first().map(|x| x.address.as_str()).unwrap_or(k.as_str());
        remember_addr(sp);
    }
    for w in late_by_addr.values() {
        remember_addr(&w.spelling);
    }
    let all_keys: Vec<String> = all_addrs_set.iter().cloned().collect();
    let mut names_map = app.names_limited(&all_keys, super::research::RESEARCH_NAME_FETCH).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();
    let funding_cache = app.engine.cache.load_wallet_funding_batch(&all_keys).unwrap_or_default();
    let reviews_map = app.research.reviews();

    // 为历史复核台账里的窗口外地址也从本地 SQLite 补齐已缓存昵称(零外网请求)
    let mut extra_review_addrs: Vec<String> = Vec::new();
    for entry in reviews_map.values() {
        for a in &entry.addresses {
            let low = a.to_ascii_lowercase();
            addr_spelling.entry(low.clone()).or_insert_with(|| a.clone());
            if !names_map.contains_key(&low) {
                extra_review_addrs.push(low);
            }
        }
    }
    if !extra_review_addrs.is_empty() {
        if let Ok(extra_names) = app.engine.cache.names_of(&extra_review_addrs) {
            for (k, v) in extra_names {
                if !v.is_empty() {
                    names_map.entry(k).or_insert(v);
                }
            }
        }
    }

    let display_name = |low: &str| -> String {
        if let Some(r) = remarks_map.get(low).filter(|s| !s.is_empty()) {
            return r.clone();
        }
        if let Some(n) = names_map.get(low).filter(|s| !s.is_empty()) {
            return n.clone();
        }
        short_addr(addr_spelling.get(low).map(String::as_str).unwrap_or(low))
    };

    // 5. 构建统一线索列表: 先入集群线索(同批钱包合并为一条, 并把成员的盘口/毒流/尾盘/异常证据归并进来)
    struct RawLead {
        id: String,
        kind: &'static str,
        title: String,
        addresses: Vec<String>,
        addr_lows: HashSet<String>,
        priority: &'static str,
        priority_score: u32,
        link_score: u32,
        behavior_score: u32,
        evidence_score: u32,
        top_reasons: Vec<String>,
        signal_codes: Vec<String>,
        hit_rounds: usize,
        total_rounds: usize,
        last_active: i64,
        combined_pnl: i64,
        combined_gain: i64,
        combined_loss: i64,
        combined_volume: i64,
        members: Value,
        evidence: Value,
    }

    let mut raw_leads: Vec<RawLead> = Vec::new();
    let mut clustered_wallets: HashSet<String> = HashSet::new();

    if let Some(clus) = clu_val.get("clusters").and_then(Value::as_array) {
        for c in clus {
            let Some(members_arr) = c.get("members").and_then(Value::as_array) else { continue };
            let mut addrs: Vec<String> = Vec::new();
            let mut lows: HashSet<String> = HashSet::new();
            // 成员按集群里的先后排(lows 是集合, 按它排的话每次请求的证据顺序都可能不一样)
            let mut low_order: Vec<String> = Vec::new();
            for m in members_arr {
                if let Some(a) = m.get("address").and_then(Value::as_str) {
                    addrs.push(a.to_string());
                    let low = a.to_ascii_lowercase();
                    if lows.insert(low.clone()) {
                        low_order.push(low.clone());
                    }
                    clustered_wallets.insert(low);
                }
            }
            if addrs.len() < 2 {
                continue;
            }
            let canon_id = canonical_review_id("cluster", &addrs);
            let mut link_score = c.get("linkScore").and_then(Value::as_u64).unwrap_or(0) as u32;
            let mut behavior_score = c.get("behaviorScore").and_then(Value::as_u64).unwrap_or(0) as u32;
            let mut evidence_score = c.get("evidenceScore").and_then(Value::as_u64).unwrap_or(0) as u32;
            let mut last_active = c.get("lastActive").and_then(Value::as_i64).unwrap_or(0);
            let mut codes: Vec<String> = c
                .get("signalCodes")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            let mut code_set: HashSet<String> = codes.iter().cloned().collect();
            let mut add_code = |code: &str| {
                if code_set.insert(code.to_string()) {
                    codes.push(code.to_string());
                }
            };

            // 从集群 pairs 里提炼最核心的命中轮次、样例轮次与可读原因
            let pairs = c.get("pairs").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut hit_rounds = 0usize;
            let mut total_rounds = 0usize;
            let mut sample_rounds: Vec<Value> = Vec::new();
            // 收集每对钱包证据，按信号类别去重/聚合，避免同类文案重复刷屏挤掉其他维度证据
            let mut reasons_weighted: Vec<(u32, &'static str, i64, String)> = Vec::new();
            let mut wash_pairs: Vec<(usize, i64, String)> = Vec::new();
            let mut repeat_direct_pairs: Vec<(usize, i64, String)> = Vec::new();
            let mut transfer_pairs: Vec<(usize, i64, String)> = Vec::new();
            let mut seen_sample_keys: HashSet<(i64, String, String)> = HashSet::new();

            for p in &pairs {
                let ov = p.get("overlap").and_then(Value::as_u64).unwrap_or(0) as usize;
                let sync15 = p.get("sync15").and_then(Value::as_u64).unwrap_or(0) as usize;
                let sync_both = p.get("syncBoth15").and_then(Value::as_u64).unwrap_or(0) as usize;
                let adj = p.get("adjacentSwitches").and_then(Value::as_u64).unwrap_or(0) as usize;
                let d_rounds = p.pointer("/directTrade/rounds").and_then(Value::as_u64).unwrap_or(0) as usize;
                let d_usd = p.pointer("/directTrade/usd").and_then(Value::as_i64).unwrap_or(0);
                let d_net = p.pointer("/directTrade/netEdgeA").and_then(Value::as_i64).unwrap_or(0);
                let a_lbl = p
                    .get("aName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| short_addr(p.get("a").and_then(Value::as_str).unwrap_or("")));
                let b_lbl = p
                    .get("bName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| short_addr(p.get("b").and_then(Value::as_str).unwrap_or("")));
                let pair_lbl = format!("{a_lbl} ↔ {b_lbl}");
                let p_tags: Vec<&str> = p
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();

                if p_tags.contains(&"反向同步直接对敲") {
                    hit_rounds = hit_rounds.max(d_rounds);
                    total_rounds = total_rounds.max(ov.max(d_rounds));
                    wash_pairs.push((d_rounds, d_usd, pair_lbl.clone()));
                } else if p_tags.contains(&"高频直接互成交") {
                    hit_rounds = hit_rounds.max(d_rounds);
                    total_rounds = total_rounds.max(ov.max(d_rounds));
                    repeat_direct_pairs.push((d_rounds, d_usd, pair_lbl.clone()));
                } else if p_tags.contains(&"反向同步(待补对手缓存)") {
                    let s_opp = p.get("sync15Opp").and_then(Value::as_u64).unwrap_or(0) as usize;
                    hit_rounds = hit_rounds.max(s_opp);
                    total_rounds = total_rounds.max(ov);
                    reasons_weighted.push((
                        62,
                        "opp_sync_pending",
                        s_opp as i64,
                        format!("反向同步 {s_opp}/{ov} 轮（{pair_lbl}，待补对手方缓存核实对敲）"),
                    ));
                }
                if p_tags.contains(&"利益单向转移") {
                    hit_rounds = hit_rounds.max(d_rounds);
                    total_rounds = total_rounds.max(ov.max(d_rounds));
                    transfer_pairs.push((d_rounds, d_net.abs(), pair_lbl.clone()));
                }
                if p_tags.contains(&"首尾双同步") {
                    hit_rounds = hit_rounds.max(sync_both);
                    total_rounds = total_rounds.max(ov);
                    reasons_weighted.push((
                        80,
                        "coord_sync",
                        sync_both as i64,
                        format!("首尾双同步同向交易 ({sync_both}/{ov} 轮 · {pair_lbl})"),
                    ));
                } else if p_tags.contains(&"首笔同步") {
                    hit_rounds = hit_rounds.max(sync15);
                    total_rounds = total_rounds.max(ov);
                    reasons_weighted.push((
                        72,
                        "coord_sync",
                        sync15 as i64,
                        format!("首笔 ≤15s 同步交易 ({sync15}/{ov} 轮 · {pair_lbl})"),
                    ));
                }
                if p_tags.contains(&"相邻场次轮换") {
                    hit_rounds = hit_rounds.max(adj);
                    total_rounds = total_rounds.max(c.get("combinedRounds").and_then(Value::as_u64).unwrap_or(0) as usize);
                    reasons_weighted.push((
                        76,
                        "rotation",
                        adj as i64,
                        format!("相邻轮次交替轮换 ({adj} 次 · {pair_lbl})"),
                    ));
                }
                if p_tags.contains(&"固定仓位倍数") {
                    if let Some(mr) = p.get("medianSizeRatio").and_then(Value::as_f64) {
                        reasons_weighted.push((
                            56,
                            "coord_size",
                            ov as i64,
                            format!("固定仓位倍数 ({mr:.2}× · {pair_lbl})"),
                        ));
                    }
                }
                if let Some(srs) = p.get("sampleRounds").and_then(Value::as_array) {
                    for sr in srs {
                        if sample_rounds.len() >= 10 {
                            break;
                        }
                        let st = sr.get("start").and_then(Value::as_i64).unwrap_or(0);
                        let kd = sr.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
                        if seen_sample_keys.insert((st, pair_lbl.clone(), kd)) {
                            let mut item = sr.clone();
                            if let Some(obj) = item.as_object_mut() {
                                obj.entry("pairLabel".to_string()).or_insert_with(|| Value::String(pair_lbl.clone()));
                            }
                            sample_rounds.push(item);
                        }
                    }
                }
            }
            if !wash_pairs.is_empty() {
                wash_pairs.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
                let (top_r, top_u, ref top_lbl) = wash_pairs[0];
                let txt = if wash_pairs.len() == 1 {
                    format!("反向同步且直接互成交（{top_lbl} · {top_r} 轮 · {}）", format_usd_short(top_u))
                } else {
                    let sum_u: i64 = wash_pairs.iter().map(|x| x.1).sum();
                    format!(
                        "反向同步且直接互成交（{} 对 · 合计 {}，最高 {top_lbl} {top_r} 轮）",
                        wash_pairs.len(),
                        format_usd_short(sum_u)
                    )
                };
                reasons_weighted.push((100, "wash_direct", top_u, txt));
            } else if !repeat_direct_pairs.is_empty() {
                repeat_direct_pairs.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
                let (top_r, top_u, ref top_lbl) = repeat_direct_pairs[0];
                let txt = if repeat_direct_pairs.len() == 1 {
                    format!("高频直接互成交（{top_lbl} · {top_r} 轮 · {}）", format_usd_short(top_u))
                } else {
                    let sum_u: i64 = repeat_direct_pairs.iter().map(|x| x.1).sum();
                    format!("高频直接互成交（{} 对 · 合计 {}）", repeat_direct_pairs.len(), format_usd_short(sum_u))
                };
                reasons_weighted.push((88, "wash_direct", top_u, txt));
            }
            if !transfer_pairs.is_empty() {
                transfer_pairs.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
                let (top_r, top_u, ref top_lbl) = transfer_pairs[0];
                let txt = if transfer_pairs.len() == 1 {
                    format!("固定钱包长期单向转移利益（{top_lbl} · {top_r} 轮 · 净转 {}）", format_usd_short(top_u))
                } else {
                    let sum_u: i64 = transfer_pairs.iter().map(|x| x.1).sum();
                    format!(
                        "固定钱包长期单向转移利益（{} 对 · 累计净转 {}）",
                        transfer_pairs.len(),
                        format_usd_short(sum_u)
                    )
                };
                reasons_weighted.push((94, "one_way_transfer", top_u, txt));
            }
            if let Some(fhs) = c.get("fundingHighlights").and_then(Value::as_array) {
                for fh in fhs {
                    if let Some(txt) = fh.as_str() {
                        let (w, cat) = if txt.contains("直接转账") {
                            (58, "fund_direct")
                        } else if txt.contains("入金") {
                            (54, "fund_in")
                        } else if txt.contains("归集") {
                            (53, "fund_out")
                        } else {
                            (50, "fund_sync")
                        };
                        reasons_weighted.push((w, cat, 0, txt.to_string()));
                    }
                }
            }

            // 归并集群成员的盘口/毒流/异常盈利/尾盘证据(防止同一批钱包拆成多条重复线索，同时保留单钱包原有最高风险水位，绝不因存在资金关联反而降级为低优先)
            let base_priority = match c.get("priority").and_then(Value::as_str) {
                Some("high") => "high",
                Some("needs_data") => "needs_data",
                _ => "low",
            };
            let mut merged_predators: Vec<Value> = Vec::new();
            let mut merged_book_samples: Vec<Value> = Vec::new();
            let mut merged_anomalies: Vec<Value> = Vec::new();
            let mut merged_late: Vec<Value> = Vec::new();
            let mut member_standalone_floor: u32 = 0;
            let mut merged_added_threat = false;
            let mut merged_needs_more_book = false;
            for low in &low_order {
                if let Some(pr) = pred_by_addr.get(low) {
                    let risk = pr.get("riskScore").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let g = pr.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0);
                    let pre_drops = pr.pointer("/markout/preDropEvents").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let cov_r = pr.pointer("/markout/bookCoveredRounds").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if pre_drops >= 1 {
                        add_code("book_pre_drop");
                        let standalone_s = if pre_drops >= 2 { 50 } else { 26 };
                        member_standalone_floor = member_standalone_floor.max(standalone_s);
                        behavior_score = behavior_score.saturating_add(if pre_drops >= 2 { 24 } else { 12 }).min(100);
                        evidence_score = evidence_score.max(if cov_r >= 3 { 70 } else { 45 });
                        if cov_r < 3 {
                            merged_needs_more_book = true;
                        }
                        merged_added_threat = true;
                        reasons_weighted.push((
                            92,
                            "book_pre_drop",
                            pre_drops as i64,
                            format!("盘口骤降后立即吃单 ({pre_drops}/{cov_r} 轮)"),
                        ));
                        if let Some(samps) = pr.pointer("/markout/depthDropSamples").and_then(Value::as_array) {
                            for s in samps {
                                merged_book_samples.push(s.clone());
                                if sample_rounds.len() < 12 {
                                    sample_rounds.push(s.clone());
                                }
                            }
                        }
                    }
                    if risk >= 45 && g > 0 {
                        add_code("predator_toxic");
                        let standalone_s = (risk / 2).max(24);
                        member_standalone_floor = member_standalone_floor.max(standalone_s);
                        behavior_score = behavior_score.saturating_add(16).min(100);
                        if cov_r == 0 {
                            merged_needs_more_book = true;
                        }
                        merged_added_threat = true;
                        reasons_weighted.push((
                            84,
                            "predator_toxic",
                            g,
                            format!("持续主动吃我挂单（赚走 {}）", format_usd_short(g)),
                        ));
                    }
                    merged_predators.push(pr.clone());
                }
                if let Some(als) = anomaly_by_addr.get(low) {
                    let max_lvl = als.iter().map(|x| x.level).max().unwrap_or(0);
                    let (code, bonus, standalone_s) = if max_lvl >= 3 {
                        ("anomaly_t3", 14, 46)
                    } else if max_lvl == 2 {
                        ("anomaly_t2", 10, 34)
                    } else {
                        ("anomaly_t1", 6, 24)
                    };
                    add_code(code);
                    member_standalone_floor = member_standalone_floor.max(standalone_s);
                    behavior_score = behavior_score.saturating_add(bonus).min(100);
                    evidence_score = evidence_score.max(55);
                    merged_added_threat = true;
                    if let Some(top_a) = als.first() {
                        let lbl = if top_a.rules.is_empty() {
                            top_a.strategy.clone()
                        } else {
                            top_a.rules.clone()
                        };
                        reasons_weighted.push((
                            68,
                            "anomaly",
                            top_a.window_pnl,
                            format!("成员触发全站异常规则（{lbl}）"),
                        ));
                    }
                    for a in als.iter().take(2) {
                        if a.triggered_at > last_active {
                            last_active = a.triggered_at;
                        }
                        merged_anomalies.push(json!({
                            "address": a.address,
                            "level": a.level,
                            "triggeredAt": a.triggered_at,
                            "strategy": a.strategy,
                            "reasons": a.rules,
                            "pnl": a.window_pnl,
                        }));
                    }
                }
                if let Some(lw) = late_by_addr.get(low) {
                    add_code("late_round");
                    let standalone_s = if lw.late_rounds >= 8 { 48 } else { 36 };
                    member_standalone_floor = member_standalone_floor.max(standalone_s);
                    behavior_score = behavior_score.saturating_add(16).min(100);
                    evidence_score = evidence_score.max(55);
                    merged_added_threat = true;
                    if lw.last_active > last_active {
                        last_active = lw.last_active;
                    }
                    reasons_weighted.push((
                        70,
                        "late_round",
                        lw.late_buy_usd,
                        format!("成员尾盘集中大额交易 ({}/{} 轮)", lw.late_rounds, lw.total_rounds),
                    ));
                    merged_late.push(json!({
                        "address": lw.spelling,
                        "lateRounds": lw.late_rounds,
                        "totalRounds": lw.total_rounds,
                        "lateBuyUsd": lw.late_buy_usd,
                        "lateWinRate": lw.late_wins as f64 / lw.late_rounds.max(1) as f64,
                        "samples": lw.samples,
                    }));
                }
            }
            behavior_score = behavior_score.max(member_standalone_floor).min(100);

            // 按信号类别去重，挑出最重要的 2~3 条不重复维度的入选原因
            reasons_weighted.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)).then_with(|| a.3.cmp(&b.3)));
            let mut seen_cats: HashSet<&'static str> = HashSet::new();
            let mut top_reasons: Vec<String> = Vec::new();
            for (_, cat, _, txt) in reasons_weighted {
                if seen_cats.insert(cat) && !top_reasons.contains(&txt) {
                    top_reasons.push(txt);
                }
                if top_reasons.len() >= 3 {
                    break;
                }
            }
            if top_reasons.is_empty() {
                if behavior_score == 0 {
                    top_reasons.push("仅资金关联，暂无异常交易重合".to_string());
                } else {
                    top_reasons.push("检测到多钱包异常交易联动".to_string());
                }
            }

            // 保留集群按边聚合的基础优先级(避免不同边交叉拼分误升或被单条待补边降级)，仅当归并进来的单钱包高危信号更强时向上升级
            let upgraded_priority = if merged_added_threat {
                if behavior_score >= 45 && !merged_needs_more_book {
                    "high"
                } else if merged_needs_more_book || (behavior_score >= 24 && evidence_score < 55) {
                    "needs_data"
                } else if behavior_score >= 34 {
                    "high"
                } else {
                    "low"
                }
            } else {
                "low"
            };
            let priority = if priority_rank(upgraded_priority) > priority_rank(base_priority) {
                upgraded_priority
            } else {
                base_priority
            };
            link_score = link_score.min(100);
            let priority_score = if behavior_score > 0 {
                ((behavior_score * 70 + evidence_score * 15 + link_score * 15) / 100).min(100)
            } else {
                (link_score / 3).min(35)
            };

            // 标题: 核心双钱包 `A ↔ B` (超 2 人时标注 `+N`)
            let title = if addrs.len() == 2 {
                format!("{} ↔ {}", display_name(&addrs[0].to_ascii_lowercase()), display_name(&addrs[1].to_ascii_lowercase()))
            } else {
                format!(
                    "{} ↔ {} 等 {} 个钱包",
                    display_name(&addrs[0].to_ascii_lowercase()),
                    display_name(&addrs[1].to_ascii_lowercase()),
                    addrs.len()
                )
            };

            // 阶段 C: 集群核心/外围盈亏拆分(仅统计 core 与 peripheral，不把 link_only 资金关联成员混进 corePnl)
            let mut core_pnl: i64 = 0;
            let mut peripheral_pnl: i64 = 0;
            if let Some(ms) = c.get("members").and_then(Value::as_array) {
                for m in ms {
                    let mp = m.get("pnl").and_then(Value::as_i64).unwrap_or(0);
                    match m.get("role").and_then(Value::as_str) {
                        Some("core") => core_pnl += mp,
                        Some("peripheral") => peripheral_pnl += mp,
                        _ => {}
                    }
                }
            }
            let mut internal_seen: HashSet<(String, String, i64, i64)> = HashSet::new();
            let mut direct_tx_cnt = 0usize;
            let mut direct_tx_usd = 0.0f64;
            let mut ext_in_usd = 0.0f64;
            let mut ext_out_usd = 0.0f64;
            for low in &low_order {
                if let Some(rec) = funding_cache.get(low) {
                    for ev in parse_funding_events(rec) {
                        if ev.time <= 0 || ev.time >= as_of_sec {
                            continue;
                        }
                        if lows.contains(&ev.peer) {
                            let (p1, p2) = if *low <= ev.peer {
                                (low.clone(), ev.peer.clone())
                            } else {
                                (ev.peer.clone(), low.clone())
                            };
                            let cents = (ev.amount_usd * 100.0).round() as i64;
                            if internal_seen.insert((p1, p2, ev.time, cents)) {
                                direct_tx_cnt += 1;
                                direct_tx_usd += ev.amount_usd;
                            }
                        } else if ev.direction == "in" {
                            ext_in_usd += ev.amount_usd;
                        } else if ev.direction == "out" {
                            ext_out_usd += ev.amount_usd;
                        }
                    }
                }
            }
            let round2 = |v: f64| (v * 100.0).round() / 100.0;

            raw_leads.push(RawLead {
                id: canon_id,
                kind: "cluster",
                title,
                addresses: addrs,
                addr_lows: lows,
                priority,
                priority_score,
                link_score,
                behavior_score,
                evidence_score,
                top_reasons,
                signal_codes: codes,
                hit_rounds,
                total_rounds,
                last_active,
                combined_pnl: c.get("combinedPnl").and_then(Value::as_i64).unwrap_or(0),
                combined_gain: c.get("combinedGain").and_then(Value::as_i64).unwrap_or(0),
                combined_loss: c.get("combinedLoss").and_then(Value::as_i64).unwrap_or(0),
                combined_volume: c.get("combinedVolume").and_then(Value::as_i64).unwrap_or(0),
                members: c.get("members").cloned().unwrap_or_else(|| json!([])),
                evidence: json!({
                    "clusterId": c.get("id"),
                    "coreCount": c.get("coreCount"),
                    "peripheralCount": c.get("peripheralCount"),
                    "corePnl": core_pnl,
                    "peripheralPnl": peripheral_pnl,
                    "fundingFlowSummary": {
                        "directTransferCount": direct_tx_cnt,
                        "directTransferUsd": round2(direct_tx_usd),
                        "extInUsd": round2(ext_in_usd),
                        "extOutUsd": round2(ext_out_usd),
                        "netExtFlowUsd": round2(ext_in_usd - ext_out_usd),
                    },
                    "fundingHighlights": c.get("fundingHighlights"),
                    "pairs": pairs,
                    "sampleRounds": sample_rounds,
                    "book": {
                        "samples": merged_book_samples,
                        "available": book_available,
                    },
                    "predators": merged_predators,
                    "anomalies": merged_anomalies,
                    "lateRound": merged_late,
                }),
            });
        }
    }

    // 6. 补充独立单钱包线索(未归入任何集群的 盘口骤降/毒流对手 / 尾盘异常 / 历史异常盈利预警)，排除用户自身地址
    let my_addr_set: HashSet<String> = cfg.my_addresses.iter().map(|a| a.to_ascii_lowercase()).collect();
    let mut standalone_keys: HashSet<String> = HashSet::new();
    for k in pred_by_addr.keys() {
        if !clustered_wallets.contains(k) && !my_addr_set.contains(k) {
            standalone_keys.insert(k.clone());
        }
    }
    for k in anomaly_by_addr.keys() {
        if !clustered_wallets.contains(k) && !my_addr_set.contains(k) {
            standalone_keys.insert(k.clone());
        }
    }
    for k in late_by_addr.keys() {
        if !clustered_wallets.contains(k) && !my_addr_set.contains(k) {
            standalone_keys.insert(k.clone());
        }
    }

    for low in standalone_keys {
        let spelling = addr_spelling.get(&low).cloned().unwrap_or_else(|| low.clone());
        let pred = pred_by_addr.get(&low);
        let anoms = anomaly_by_addr.get(&low);
        let late = late_by_addr.get(&low);

        let mut behavior_score: u32 = 0;
        let mut link_score: u32 = 0;
        let mut evidence_score: u32 = 0;
        let mut codes: Vec<String> = Vec::new();
        let mut reasons_weighted: Vec<(u32, String)> = Vec::new();
        let mut sample_rounds: Vec<Value> = Vec::new();
        let mut hit_rounds = 0usize;
        let mut total_rounds = 0usize;
        let mut last_active = 0i64;
        let mut pnl = 0i64;
        let mut volume = 0i64;
        let mut needs_more_book = false;

        if let Some(pr) = pred {
            let risk = pr.get("riskScore").and_then(Value::as_u64).unwrap_or(0) as u32;
            let gain_me = pr.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0);
            let meetings = pr.get("meetings").and_then(Value::as_u64).unwrap_or(0) as usize;
            let taker_sh = pr.get("peerTakerShare").and_then(Value::as_f64).unwrap_or(0.0);
            let pre_drops = pr.pointer("/markout/preDropEvents").and_then(Value::as_u64).unwrap_or(0) as usize;
            let cov_r = pr.pointer("/markout/bookCoveredRounds").and_then(Value::as_u64).unwrap_or(0) as usize;
            let lift = pr.pointer("/markout/liftRatio").and_then(Value::as_f64);
            let assoc = pr.get("associatedCount").and_then(Value::as_u64).unwrap_or(0) as u32;
            pnl = pr.get("peerTotalPnl").and_then(Value::as_i64).unwrap_or(gain_me);
            volume = pr.get("totalUsd").and_then(Value::as_i64).unwrap_or(0);
            if assoc > 0 {
                link_score = (assoc * 18).min(60);
            }
            if pre_drops >= 1 {
                codes.push("book_pre_drop".to_string());
                behavior_score += if pre_drops >= 2 { 50 } else { 26 };
                hit_rounds = hit_rounds.max(pre_drops);
                total_rounds = total_rounds.max(cov_r.max(meetings));
                let lift_txt = lift.map(|l| format!(" · 基线 {l:.1}×")).unwrap_or_default();
                reasons_weighted.push((95, format!("盘口骤降后立即吃单 ({pre_drops}/{cov_r} 轮{lift_txt})")));
                if cov_r < 3 {
                    needs_more_book = true;
                }
                if let Some(samps) = pr.pointer("/markout/depthDropSamples").and_then(Value::as_array) {
                    for s in samps {
                        sample_rounds.push(s.clone());
                    }
                }
            }
            if risk >= 40 && gain_me > 0 {
                codes.push("predator_toxic".to_string());
                behavior_score += (risk / 2).max(24);
                hit_rounds = hit_rounds.max(meetings);
                total_rounds = total_rounds.max(pr.get("peerTotalRounds").and_then(Value::as_u64).unwrap_or(meetings as u64) as usize);
                reasons_weighted.push((
                    82,
                    format!(
                        "持续主动吃我挂单（吃单 {:.0}% · 赚走 {}）",
                        taker_sh * 100.0,
                        format_usd_short(gain_me)
                    ),
                ));
                if cov_r == 0 {
                    needs_more_book = true;
                }
            }
            if let Some(rms) = pr.get("recentMeetings").and_then(Value::as_array) {
                for m in rms.iter().take(6) {
                    let st = m.get("start").and_then(Value::as_i64).unwrap_or(0);
                    if st > last_active {
                        last_active = st;
                    }
                    if sample_rounds.len() < 8 {
                        sample_rounds.push(m.clone());
                    }
                }
            }
            if cov_r >= 3 {
                evidence_score += 45;
            } else if cov_r >= 1 {
                evidence_score += 22;
            }
            if meetings >= 5 {
                evidence_score += 30;
            } else if meetings >= 2 {
                evidence_score += 18;
            }
        }

        if let Some(lw) = late {
            codes.push("late_round".to_string());
            behavior_score += if lw.late_rounds >= 8 { 48 } else { 36 };
            hit_rounds = hit_rounds.max(lw.late_rounds);
            total_rounds = total_rounds.max(lw.total_rounds);
            if lw.last_active > last_active {
                last_active = lw.last_active;
            }
            if pnl == 0 {
                pnl = lw.total_pnl;
            }
            if volume == 0 {
                volume = lw.total_volume;
            }
            let wr = lw.late_wins as f64 / lw.late_rounds.max(1) as f64 * 100.0;
            reasons_weighted.push((
                74,
                format!(
                    "尾盘集中大额交易 ({}/{} 轮 · {} · 胜率 {:.0}%)",
                    lw.late_rounds,
                    lw.total_rounds,
                    format_usd_short(lw.late_buy_usd),
                    wr
                ),
            ));
            for s in lw.samples.iter().take(6) {
                if sample_rounds.len() < 10 {
                    sample_rounds.push(s.clone());
                }
            }
            evidence_score += 30;
        }

        if let Some(als) = anoms {
            let max_lvl = als.iter().map(|x| x.level).max().unwrap_or(0);
            if max_lvl >= 3 {
                codes.push("anomaly_t3".to_string());
                behavior_score += 46;
            } else if max_lvl == 2 {
                codes.push("anomaly_t2".to_string());
                behavior_score += 34;
            } else {
                codes.push("anomaly_t1".to_string());
                behavior_score += 24;
            }
            if let Some(top_a) = als.first() {
                if top_a.triggered_at > last_active {
                    last_active = top_a.triggered_at;
                }
                if pnl == 0 {
                    pnl = top_a.window_pnl;
                }
                let lbl = if top_a.rules.is_empty() {
                    top_a.strategy.clone()
                } else {
                    top_a.rules.clone()
                };
                reasons_weighted.push((68, format!("触发全站异常规则（{lbl}）")));
            }
            evidence_score += 25;
        }

        // 过滤无显著异常的普通对手
        if behavior_score < 24 || codes.is_empty() {
            continue;
        }

        // 检查该钱包的 Point-in-Time 资金缓存完整度
        let mut fund_count = 0usize;
        let mut fund_status = String::new();
        if let Some(rec) = funding_cache.get(&low) {
            fund_count = parse_funding_events(rec)
                .into_iter()
                .filter(|e| e.time > 0 && e.time < as_of_sec)
                .count();
            if fund_count > 0 || rec.fetched_at < as_of_sec {
                fund_status = rec.status.clone();
                if rec.status == "ok" || rec.status == "partial" {
                    evidence_score += 25;
                }
            }
        }

        behavior_score = behavior_score.min(100);
        evidence_score = evidence_score.min(100);
        reasons_weighted.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut top_reasons: Vec<String> = Vec::new();
        for (_, txt) in reasons_weighted {
            if !top_reasons.contains(&txt) {
                top_reasons.push(txt);
            }
            if top_reasons.len() >= 3 {
                break;
            }
        }

        let priority = if behavior_score >= 45 && !needs_more_book {
            "high"
        } else if needs_more_book || evidence_score < 55 {
            "needs_data"
        } else if behavior_score >= 34 {
            "high"
        } else {
            "low"
        };
        let priority_score = ((behavior_score * 70 + evidence_score * 20 + link_score * 10) / 100).min(100);
        let id = canonical_review_id("wallet", std::slice::from_ref(&spelling));
        let mut lows = HashSet::new();
        lows.insert(low.clone());
        let anom_json: Vec<Value> = anoms
            .map(|list| {
                list.iter()
                    .take(4)
                    .map(|a| {
                        json!({
                            "level": a.level,
                            "triggeredAt": a.triggered_at,
                            "strategy": a.strategy,
                            "reasons": a.rules,
                            "pnl": a.window_pnl,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        raw_leads.push(RawLead {
            id,
            kind: "wallet",
            title: display_name(&low),
            addresses: vec![spelling.clone()],
            addr_lows: lows,
            priority,
            priority_score,
            link_score,
            behavior_score,
            evidence_score,
            top_reasons,
            signal_codes: codes,
            hit_rounds,
            total_rounds,
            last_active,
            combined_pnl: pnl,
            combined_gain: pnl.max(0),
            combined_loss: pnl.min(0),
            combined_volume: volume,
            members: json!([{
                "address": spelling,
                "name": names_map.get(&low).cloned(),
                "remark": remarks_map.get(&low).cloned(),
                "watched": watch_set.contains(&low),
                "role": "core",
                "roleLabel": "主体钱包",
                "linkType": "core",
                "hopsFromCore": 0,
                "maxBehaviorScore": behavior_score,
                "maxLinkScore": link_score,
                "pnl": pnl,
                "volume": volume,
                "rounds": total_rounds,
                "lastActive": last_active,
                "fundingStatus": fund_status,
                "fundingCount": fund_count,
            }]),
            evidence: json!({
                "sampleRounds": sample_rounds,
                "book": pred.and_then(|p| p.get("markout")).cloned().unwrap_or(Value::Null),
                "predators": pred.cloned().map(|p| vec![p]).unwrap_or_default(),
                "anomalies": anom_json,
                "lateRound": late.map(|lw| vec![json!({
                    "address": lw.spelling,
                    "lateRounds": lw.late_rounds,
                    "totalRounds": lw.total_rounds,
                    "lateBuyUsd": lw.late_buy_usd,
                    "lateWinRate": lw.late_wins as f64 / lw.late_rounds.max(1) as f64,
                    "samples": lw.samples,
                })]).unwrap_or_default(),
            }),
        });
    }

    // 7. 叠加持久化复核状态(待复核 / 观察中 / 已排除) + 关键新证据自动重提 + 规则复核转化统计
    struct FinalLead {
        reopened: bool,
        priority_rank: u8,
        priority_score: u32,
        behavior_score: u32,
        last_active: i64,
        status: String,
        signal_codes: Vec<String>,
        val: Value,
    }

    let (mut cnt_pending, mut cnt_watching, mut cnt_dismissed, mut cnt_reopened) = (0usize, 0usize, 0usize, 0usize);
    let (mut cnt_high, mut cnt_needs_data, mut cnt_low) = (0usize, 0usize, 0usize);
    // 规则效果统计: signal_code -> (total, watching, dismissed, pending)
    let mut rule_eff: BTreeMap<String, (usize, usize, usize, usize)> = BTreeMap::new();
    let mut final_leads: Vec<FinalLead> = Vec::with_capacity(raw_leads.len());

    for mut lead in raw_leads {
        let (review_opt, new_member_added) = match_review_entry(&reviews_map, &lead.id, lead.kind, &lead.addr_lows);
        let mut new_members: Vec<Value> = Vec::new();
        if new_member_added {
            if let Some(entry) = review_opt {
                let prev_addrs: HashSet<String> = entry.addresses.iter().map(|a| a.to_ascii_lowercase()).collect();
                for addr in &lead.addresses {
                    let low = addr.to_ascii_lowercase();
                    if !prev_addrs.contains(&low) {
                        new_members.push(json!({
                            "address": addr,
                            "name": display_name(&low),
                        }));
                    }
                }
            }
            if !lead.signal_codes.iter().any(|c| c == "new_cluster_member") {
                lead.signal_codes.push("new_cluster_member".to_string());
                let lbl = if new_members.is_empty() {
                    "老集群出现新关联成员".to_string()
                } else {
                    format!("老集群新增 {} 个关联成员", new_members.len())
                };
                lead.top_reasons.insert(0, lbl);
                lead.top_reasons.truncate(3);
            }
        }

        let mut status = review_opt.map(|r| r.status.clone()).unwrap_or_else(|| "pending".to_string());
        let review_reason = review_opt.map(|r| r.reason.clone()).unwrap_or_default();
        let reviewed_at = review_opt.map(|r| r.updated_at);
        let review_history = review_opt.map(|r| &r.history).cloned().unwrap_or_default();
        let mut reopened = false;
        let mut new_evidence: Vec<String> = Vec::new();

        // 已排除线索的新关键证据自动重提(严格使用当前 as_of_sec 内的证据, 不受未来数据污染!)
        if status == "dismissed" {
            if let Some(entry) = review_opt {
                if new_member_added {
                    new_evidence.push(if new_members.is_empty() {
                        "老集群出现新关联成员".to_string()
                    } else {
                        format!("老集群新增 {} 个关联成员", new_members.len())
                    });
                }
                let prev_codes: HashSet<&str> = entry.snapshot_evidence_codes.iter().map(String::as_str).collect();
                for code in &lead.signal_codes {
                    if code == "new_cluster_member" {
                        continue;
                    }
                    if CRITICAL_REOPEN_CODES.contains(&code.as_str()) && !prev_codes.contains(code.as_str()) {
                        new_evidence.push(signal_display_name(code).to_string());
                    }
                }
                if lead.behavior_score >= entry.snapshot_behavior_score.saturating_add(25) {
                    new_evidence.push(format!(
                        "异常行为分较排除时上升 +{}",
                        lead.behavior_score - entry.snapshot_behavior_score
                    ));
                }
                if !new_evidence.is_empty() {
                    reopened = true;
                    status = "pending".to_string();
                }
            }
        } else if status == "watching" && !new_members.is_empty() {
            new_evidence.push(format!("老集群新增 {} 个关联成员", new_members.len()));
        }

        match status.as_str() {
            "watching" => cnt_watching += 1,
            "dismissed" => cnt_dismissed += 1,
            _ => cnt_pending += 1,
        }
        if reopened {
            cnt_reopened += 1;
        }
        match lead.priority {
            "high" => cnt_high += 1,
            "needs_data" => cnt_needs_data += 1,
            _ => cnt_low += 1,
        }
        for code in &lead.signal_codes {
            let e = rule_eff.entry(code.clone()).or_insert((0, 0, 0, 0));
            e.0 += 1;
            match status.as_str() {
                "watching" => e.1 += 1,
                "dismissed" => e.2 += 1,
                _ => e.3 += 1,
            }
        }

        let p_rank = priority_rank(lead.priority);
        let val = json!({
            "id": lead.id,
            "kind": lead.kind,
            "title": lead.title,
            "addresses": lead.addresses,
            "priority": lead.priority,
            "priorityLabel": priority_label(lead.priority),
            "status": status,
            "reopened": reopened,
            "newEvidence": new_evidence,
            "newMembers": new_members,
            "reviewReason": review_reason,
            "reviewedAt": reviewed_at,
            "reviewHistory": review_history,
            "topReasons": lead.top_reasons,
            "signalCodes": lead.signal_codes,
            "hitRounds": lead.hit_rounds,
            "totalRounds": lead.total_rounds,
            "lastActive": lead.last_active,
            "combinedPnl": lead.combined_pnl,
            "combinedGain": lead.combined_gain,
            "combinedLoss": lead.combined_loss,
            "combinedVolume": lead.combined_volume,
            "scores": {
                "linkScore": lead.link_score,
                "behaviorScore": lead.behavior_score,
                "evidenceScore": lead.evidence_score,
                "priorityScore": lead.priority_score,
            },
            "members": lead.members,
            "evidence": lead.evidence,
        });
        final_leads.push(FinalLead {
            reopened,
            priority_rank: p_rank,
            priority_score: lead.priority_score,
            behavior_score: lead.behavior_score,
            last_active: lead.last_active,
            status,
            signal_codes: lead.signal_codes,
            val,
        });
    }

    // 按复核优先级排序: 新证据重提优先 -> 重点复核 -> 待补数据 -> 低优先 -> 行为分 -> 最近出现(不按盈利额排!)
    final_leads.sort_unstable_by(|a, b| {
        b.reopened
            .cmp(&a.reopened)
            .then_with(|| b.priority_rank.cmp(&a.priority_rank))
            .then_with(|| b.priority_score.cmp(&a.priority_score))
            .then_with(|| b.behavior_score.cmp(&a.behavior_score))
            .then_with(|| b.last_active.cmp(&a.last_active))
            // 都一样的按线索编号排, 每次请求的先后一样
            .then_with(|| a.val.get("id").and_then(Value::as_str).cmp(&b.val.get("id").and_then(Value::as_str)))
    });

    let status_norm = status_filter.trim().to_ascii_lowercase();
    let signal_norm = signal_filter.trim().to_ascii_lowercase();
    let filtered_items: Vec<Value> = final_leads
        .into_iter()
        .filter(|item| {
            let st_ok = match status_norm.as_str() {
                "" | "all" => true,
                "pending" => item.status == "pending",
                "watching" => item.status == "watching",
                "dismissed" => item.status == "dismissed",
                _ => true,
            };
            st_ok && signal_matches_filter(&item.signal_codes, &signal_norm)
        })
        .map(|item| item.val)
        .collect();

    let rule_stats: Vec<Value> = rule_eff
        .into_iter()
        .map(|(code, (tot, wat, dis, pen))| {
            let reviewed = wat + dis;
            let confirm_rate = if reviewed > 0 {
                Some((wat as f64 / reviewed as f64 * 1000.0).round() / 1000.0)
            } else {
                None
            };
            json!({
                "code": code,
                "label": signal_display_name(&code),
                "total": tot,
                "watching": wat,
                "dismissed": dis,
                "pending": pen,
                "confirmRate": confirm_rate,
            })
        })
        .collect();

    // 阶段 C: 持久化历史调查与排除台账(按更新时间倒序, 最多 100 条, 供「效果复盘」查阅与导出)
    let mut review_entries: Vec<&ReviewEntry> = reviews_map.values().collect();
    review_entries.sort_unstable_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    let review_log: Vec<Value> = review_entries
        .into_iter()
        .take(100)
        .map(|e| {
            let title = if e.addresses.len() >= 2 {
                let first = display_name(&e.addresses[0].to_ascii_lowercase());
                let second = display_name(&e.addresses[1].to_ascii_lowercase());
                if e.addresses.len() == 2 {
                    format!("{first} ↔ {second}")
                } else {
                    format!("{first} ↔ {second} 等 {} 个钱包", e.addresses.len())
                }
            } else if let Some(a) = e.addresses.first() {
                display_name(&a.to_ascii_lowercase())
            } else {
                e.id.clone()
            };
            json!({
                "id": e.id,
                "kind": e.kind,
                "title": title,
                "addresses": e.addresses,
                "status": e.status,
                "reason": e.reason,
                "updatedAt": e.updated_at,
                "snapshotBehaviorScore": e.snapshot_behavior_score,
                "snapshotEvidenceCodes": e.snapshot_evidence_codes,
                "historyCount": e.history.len(),
                "history": e.history,
            })
        })
        .collect();

    Ok(json!({
        "series": market.series(),
        "marketLabel": market_label(market.series(), market.engine.interval),
        "interval": market.engine.interval,
        "start": start_day.to_string(),
        "end": end.to_string(),
        "asOf": as_of_sec,
        "days": days,
        "statusFilter": if status_norm.is_empty() { "all" } else { status_norm.as_str() },
        "signalFilter": if signal_norm.is_empty() { "all" } else { signal_norm.as_str() },
        "counts": {
            "total": cnt_pending + cnt_watching + cnt_dismissed,
            "pending": cnt_pending,
            "watching": cnt_watching,
            "dismissed": cnt_dismissed,
            "reopened": cnt_reopened,
            "high": cnt_high,
            "needsData": cnt_needs_data,
            "low": cnt_low,
        },
        "coverage": {
            "scannedWallets": clu_val.get("scannedWallets").and_then(Value::as_u64).unwrap_or(0),
            "funding": clu_val.get("fundingCoverage").cloned().unwrap_or(Value::Null),
            "bookAvailable": book_available,
            "bookMatchedRounds": book_matched_rounds,
            "myAddressConfigured": !cfg.my_addresses.is_empty(),
        },
        "ruleStats": rule_stats,
        "reviewLog": review_log,
        "items": filtered_items,
        "note": "所有线索严格按所选截止日 Point-in-Time 截断，按异常交易行为与复核优先级排序（仅资金关联且无异常交易自动降为低优先）；仅在看板内复核存档，不发 Telegram 私信。",
    }))
}
