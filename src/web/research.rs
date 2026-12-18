//! 钱包研究后台模块:
//! - 阶段 2: 我的亏损对手反查 / 疑似毒流与盘口异动检测 (`/api/researchconfig`, `/api/predators`)
//! - 阶段 3: 聪明钱 4 类分榜 (`/api/smartmoney`) + 报警后收益追踪 (`/api/postalert`)
//! - 阶段 4: 批量钱包集群发现与链上资金关联 (`/api/clusters`)

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::RwLock;

use indexmap::IndexMap;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::book::{scale_of, Book, Outcome, QTY_SCALE};
use crate::clock::shift_date;
use crate::rounds::{f, l, p, record_buy, record_volume};
use crate::store::{Snapshot, Store};

use super::app::{market_label, App, Market};
use super::versus::{legacy_matches, record_basis, Want};
use super::watch::write_json;
use super::{is_address, Fail, Log, Out};

/// 最多保存多少个"我的地址"用于亏损对手反查
pub const MAX_MY_ADDRESSES: usize = 20;
/// 盘口 Markout 与深度骤降单次最多读取多少轮录制订单簿(避免慢磁盘阻塞接口)
const MAX_BOOK_ROUNDS: usize = 60;
/// 深度骤降阈值: 单侧前 5 档总量在 <=3 秒内骤降 >= 40% 且至少减少 500 份
const DEPTH_DROP_RATIO: f64 = 0.40;
const DEPTH_DROP_MIN_SHARES: f64 = 500.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchConfig {
    #[serde(default)]
    pub my_addresses: Vec<String>,
    #[serde(default)]
    pub default_series: Option<String>,
    #[serde(default = "default_days")]
    pub default_days: u32,
}

fn default_days() -> u32 {
    14
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self { my_addresses: Vec::new(), default_series: None, default_days: 14 }
    }
}

pub struct ResearchStore {
    path: Option<PathBuf>,
    config: RwLock<ResearchConfig>,
    log: Log,
}

impl ResearchStore {
    pub fn open(path: Option<PathBuf>, log: Log) -> Self {
        let mut cfg = ResearchConfig::default();
        if let Some(ref p) = path {
            if p.exists() {
                match std::fs::read_to_string(p)
                    .ok()
                    .and_then(|s| serde_json::from_str::<ResearchConfig>(&s).ok())
                {
                    Some(loaded) => cfg = sanitize_config(loaded),
                    None => log(&format!("[注意] 研究配置 {} 读取失败, 先使用默认配置", p.display())),
                }
            }
        }
        Self { path, config: RwLock::new(cfg), log }
    }

    pub fn config(&self) -> ResearchConfig {
        self.config.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn config_json(&self) -> Value {
        let cfg = self.config();
        json!({
            "myAddresses": cfg.my_addresses,
            "defaultSeries": cfg.default_series,
            "defaultDays": cfg.default_days,
            "persisted": self.path.is_some(),
        })
    }

    pub fn update_config(&self, body: &Value) -> Out<Value> {
        let Some(obj) = body.as_object() else {
            return Err(Fail::bad("请求体应当是一个 JSON 对象"));
        };
        let mut next = self.config();
        if let Some(raw_addrs) = obj.get("myAddresses") {
            let Some(arr) = raw_addrs.as_array() else {
                return Err(Fail::bad("myAddresses 应当是钱包地址数组"));
            };
            if arr.len() > MAX_MY_ADDRESSES {
                return Err(Fail::bad(format!("最多保存 {MAX_MY_ADDRESSES} 个我的地址")));
            }
            let mut clean = Vec::new();
            let mut seen = HashSet::new();
            for item in arr {
                let Some(text) = item.as_str() else {
                    return Err(Fail::bad("myAddresses 里的每一项都应当是字符串"));
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !is_address(trimmed) {
                    return Err(Fail::bad(format!("无效的钱包地址: {trimmed}")));
                }
                let lower = trimmed.to_ascii_lowercase();
                if seen.insert(lower) {
                    clean.push(trimmed.to_string());
                }
            }
            next.my_addresses = clean;
        }
        if let Some(series_val) = obj.get("defaultSeries") {
            match series_val {
                Value::Null => next.default_series = None,
                Value::String(s) => {
                    let t = s.trim();
                    next.default_series = (!t.is_empty()).then(|| t.to_string());
                }
                _ => return Err(Fail::bad("defaultSeries 应当是字符串或 null")),
            }
        }
        if let Some(days_val) = obj.get("defaultDays") {
            let Some(d) = days_val.as_u64() else {
                return Err(Fail::bad("defaultDays 应当是 1~30 的整数"));
            };
            if !(1..=30).contains(&d) {
                return Err(Fail::bad("defaultDays 应当在 1 到 30 之间"));
            }
            next.default_days = d as u32;
        }
        let next = sanitize_config(next);
        if let Some(ref path) = self.path {
            let doc = serde_json::to_value(&next).map_err(|e| Fail::internal(e.to_string()))?;
            if let Err(err) = write_json(path, &doc, "research") {
                (self.log)(&format!("[注意] 保存研究配置 {} 失败: {err}", path.display()));
                return Err(Fail::internal(format!("保存研究配置失败: {err}")));
            }
        }
        *self.config.write().unwrap_or_else(|p| p.into_inner()) = next;
        Ok(self.config_json())
    }
}

fn sanitize_config(mut cfg: ResearchConfig) -> ResearchConfig {
    let mut seen = HashSet::new();
    cfg.my_addresses.retain(|a| {
        let t = a.trim();
        is_address(t) && seen.insert(t.to_ascii_lowercase())
    });
    cfg.my_addresses.truncate(MAX_MY_ADDRESSES);
    cfg.default_days = cfg.default_days.clamp(1, 30);
    cfg
}

// --------------------------------------------------------------------------- //
// 阶段 2: 我的亏损对手反查 / 疑似毒流与盘口异动检测
// --------------------------------------------------------------------------- //

#[derive(Default)]
struct PeerAgg {
    spelling: String,
    meetings: usize,
    fills: i64,
    gain_from_me: i64, // -edge (micro USDT): 对手从我身上赚走多少
    my_maker_usd: i64, // 我挂单被对方主动吃掉的成交额
    my_taker_usd: i64, // 我吃对方挂单的成交额
    my_buy_usd: i64,
    shares: i64,
    peer_won: usize,
    peer_lost: usize,
    maker_loss_rounds: usize,
    // 吃单时间桶 (基于 pairs 的 p::T_FIRST, 距开盘秒数)
    pre300: usize, // <= -300s
    pre120: usize, // -300..-120s
    pre60: usize,  // -120..-60s
    pre20: usize,  // -60..-20s
    pre0: usize,   // -20..0s
    in_round: usize,
    offsets: Vec<i64>,
    // 价格档位特征 (以我成交的均价近似, 核验是否集中在 46-49¢ 预挂区)
    price_weighted_sum: f64,
    price_shares_sum: f64,
    band46_49_usd: i64,
    band46_49_rounds: usize,
    // 逐轮明细 (用于盘口 Markout 与详情展开)
    rounds: Vec<MeetingSample>,
}

#[derive(Clone)]
struct MeetingSample {
    start: i64,
    gain_from_me: i64,
    my_maker_usd: i64,
    my_taker_usd: i64,
    fills: i64,
    t_first: i64,
    t_last: i64,
    my_price: Option<f64>,
    win: Option<i64>,
}

#[derive(Default)]
struct MarkoutStats {
    samples: usize,
    sum_1s: f64,
    cnt_1s: usize,
    sum_3s: f64,
    cnt_3s: usize,
    fav_3s: usize,
    sum_5s: f64,
    cnt_5s: usize,
    fav_5s: usize,
    sum_10s: f64,
    cnt_10s: usize,
    fav_10s: usize,
    depth_drop_events: usize,
    depth_drop_samples: Vec<Value>,
}

#[derive(Clone)]
struct WalletRoundLite {
    side: Option<usize>, // 0 = Up, 1 = Down
    t_first: i64,
}

fn net_exposure_side_lite(values: &[i64]) -> Option<usize> {
    if values.len() <= f::SELL_SHARES_B {
        return None;
    }
    let net_a = values[f::BUY_SHARES_A] - values[f::SELL_SHARES_A];
    let net_b = values[f::BUY_SHARES_B] - values[f::SELL_SHARES_B];
    let total = net_a.abs() + net_b.abs();
    if total <= 0 {
        return None;
    }
    let diff = net_a - net_b;
    if diff.abs() * 5 < total {
        return None;
    }
    Some(if diff > 0 { 0 } else { 1 })
}

fn top_k_depth_shares(book: &Book, is_bid: bool, k: usize) -> f64 {
    let sum_qty: u64 = if is_bid {
        book.bids.iter().rev().take(k).map(|lv| lv.qty).sum()
    } else {
        book.asks.iter().take(k).map(|lv| lv.qty).sum()
    };
    sum_qty as f64 / QTY_SCALE
}

fn mid_price_for(book: &Book, outcome: Outcome, scale: u16) -> Option<f64> {
    let bid = book.best_bid_for(outcome, scale).map(|l| l.tick as f64 / scale as f64);
    let ask = book.best_ask_for(outcome, scale).map(|l| l.tick as f64 / scale as f64);
    match (bid, ask) {
        (Some(b), Some(a)) => Some((b + a) * 0.5),
        (Some(b), None) => Some(b),
        (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// 在已排序快照列表里找距离 `target_ms` 最近、处于 `[target_ms - max_before_ms, target_ms + max_after_ms]`
/// 且交易所时间戳新鲜(`recv_ms - upd_ms <= 5000`)的一帧。
fn find_snap_near(snaps: &[Snapshot], target_ms: i64, max_before_ms: i64, max_after_ms: i64) -> Option<&Snapshot> {
    let lo = target_ms - max_before_ms;
    let hi = target_ms + max_after_ms;
    let idx = snaps.partition_point(|s| s.recv_ms < lo);
    let mut best: Option<(&Snapshot, i64)> = None;
    for snap in &snaps[idx..] {
        if snap.recv_ms > hi {
            break;
        }
        if snap.recv_ms - snap.upd_ms > 5_000 {
            continue;
        }
        let dist = (snap.recv_ms - target_ms).abs();
        if best.is_none_or(|(_, d)| dist < d) {
            best = Some((snap, dist));
        }
    }
    best.map(|(s, _)| s)
}

/// 检查在 `t0_ms` 之前的 5 秒窗口内, 订单簿任意一侧前 5 档挂单总量是否在 <=3 秒内骤降 >=40% 且 >=500 份。
fn detect_depth_drop_before(snaps: &[Snapshot], t0_ms: i64) -> Option<(f64, f64, f64, &'static str)> {
    let start_ms = t0_ms - 5_000;
    let idx = snaps.partition_point(|s| s.recv_ms < start_ms);
    let mut window: Vec<&Snapshot> = Vec::new();
    for snap in &snaps[idx..] {
        if snap.recv_ms > t0_ms + 500 {
            break;
        }
        if snap.recv_ms - snap.upd_ms <= 5_000 {
            window.push(snap);
        }
    }
    if window.len() < 2 {
        return None;
    }
    let mut best_drop: Option<(f64, f64, f64, &'static str)> = None;
    for i in 0..window.len() {
        let a = window[i];
        for b in &window[i + 1..] {
            if b.recv_ms - a.recv_ms > 3_000 {
                break;
            }
            for (is_bid, side_name) in [(true, "买盘前5档"), (false, "卖盘前5档")] {
                let before = top_k_depth_shares(&a.book, is_bid, 5);
                let after = top_k_depth_shares(&b.book, is_bid, 5);
                if before >= DEPTH_DROP_MIN_SHARES && before > after {
                    let drop = before - after;
                    let ratio = drop / before;
                    if drop >= DEPTH_DROP_MIN_SHARES && ratio >= DEPTH_DROP_RATIO
                        && best_drop.is_none_or(|(_, _, prev_r, _)| ratio > prev_r)
                    {
                        best_drop = Some((before, after, ratio, side_name));
                    }
                }
            }
        }
    }
    best_drop
}

fn median_i64(mut vals: Vec<i64>) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    let n = vals.len();
    Some(if n % 2 == 1 {
        vals[n / 2] as f64
    } else {
        (vals[n / 2 - 1] + vals[n / 2]) as f64 / 2.0
    })
}

fn cosine_24(a: &[usize; 24], b: &[usize; 24]) -> f64 {
    let (mut dot, mut na, mut nb) = (0.0, 0.0, 0.0);
    for i in 0..24 {
        let x = a[i] as f64;
        let y = b[i] as f64;
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 0.0 || nb <= 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

/// 阶段 2 核心接口: `GET /api/predators`
/// 从指定"我的地址"的已缓存对手方往来反查: 谁赚走我的钱最多、是否持续吃我挂单、吃单时间/价格档位、
/// 录制盘口 Markout (+1/+3/+5/+10s) 与大额深度骤降紧随事件、以及对手背后的关联集群规模。
pub fn predators(
    app: &App,
    market: &Market,
    address_opt: Option<&str>,
    end: Date,
    days: usize,
    trigger_fetch: bool,
    limit: usize,
) -> Out<Value> {
    let cfg = app.research.config();
    let addr_raw = match address_opt {
        Some(a) if !a.trim().is_empty() => a.trim().to_string(),
        _ => match cfg.my_addresses.first() {
            Some(first) => first.clone(),
            None => {
                return Ok(json!({
                    "configured": false,
                    "myAddresses": cfg.my_addresses,
                    "series": market.series(),
                    "marketLabel": market_label(market.series(), market.engine.interval),
                    "end": end.to_string(),
                    "days": days,
                    "rows": [],
                    "myMakerLevels": [],
                    "coverage": { "totalRounds": 0, "cachedRounds": 0, "missingRounds": 0, "missingDates": [], "canFetch": app.api.is_some(), "fetching": false },
                    "book": { "available": false, "matchedRounds": 0 },
                    "disclaimer": "盘口快照仅记录各价位总挂单量，无法直接识别未成交挂单归属；本功能用于识别高危毒流与疑似盘口异动，不作为操盘定论。",
                }));
            }
        },
    };
    if !is_address(&addr_raw) {
        return Err(Fail::bad("钱包地址格式不正确"));
    }
    let me_key = addr_raw.to_ascii_lowercase();
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }

    // 1. 收集"我的地址"在该区间内全部已结算轮次记录
    let mut my_rounds: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut round_day: HashMap<i64, Date> = HashMap::new();
    let mut my_total_pnl: i64 = 0;
    let mut my_total_vol: i64 = 0;
    let mut my_maker_vol: i64 = 0;
    for &day in &dates {
        if market.engine.day_info(day)?.settled == 0 {
            continue;
        }
        let mut found = market.engine.address_days(day, std::slice::from_ref(&me_key))?;
        if let Some(rows) = found.swap_remove(&me_key) {
            for row in rows {
                if row.len() <= f::BUY_P5 + 1 {
                    continue;
                }
                let start = row[0];
                let vals = row[1..].to_vec();
                my_total_pnl += vals[f::PNL];
                my_total_vol += record_volume(&vals);
                my_maker_vol += vals[f::MAKER_VOLUME];
                my_rounds.insert(start, vals);
                round_day.insert(start, day);
            }
        }
    }

    let all_starts: Vec<i64> = my_rounds.keys().copied().collect();
    let wins = if all_starts.is_empty() {
        BTreeMap::new()
    } else {
        market.engine.cache.settled_wins_for(market.series(), &all_starts)?
    };

    // 2. 读取本地已缓存的 pairs 与 pair_levels (严格校验 basis, 过滤过期旧缓存)
    let mut valid_starts: Vec<i64> = Vec::new();
    let mut missing_starts: Vec<i64> = Vec::new();
    let mut missing_days_set: BTreeMap<Date, usize> = BTreeMap::new();
    let pairs_map = if all_starts.is_empty() {
        IndexMap::new()
    } else {
        market.engine.cache.get_pairs(market.series(), &me_key, &all_starts)?
    };
    let levels_map = if all_starts.is_empty() {
        IndexMap::new()
    } else {
        market.engine.cache.get_levels(market.series(), &me_key, &all_starts)?
    };

    let mut peers: HashMap<String, PeerAgg> = HashMap::new();
    let mut total_loss_to_predators: i64 = 0;
    let mut total_maker_usd_cached: i64 = 0;
    let mut total_taker_usd_cached: i64 = 0;

    for &start in &all_starts {
        let Some(my_rec) = my_rounds.get(&start) else { continue };
        let valid = match pairs_map.get(&start) {
            Some((ok, peer_stats, basis)) if *ok => match basis {
                Some(b) => *b == record_basis(my_rec),
                None => legacy_matches(peer_stats, my_rec),
            },
            _ => false,
        };
        if !valid {
            missing_starts.push(start);
            if let Some(&d) = round_day.get(&start) {
                *missing_days_set.entry(d).or_insert(0) += 1;
            }
            continue;
        }
        valid_starts.push(start);
        let (_, peer_stats, _) = &pairs_map[&start];
        let win = wins.get(&start).copied();
        for (peer_addr, vals) in peer_stats {
            let pkey = peer_addr.to_ascii_lowercase();
            if pkey == me_key || vals.len() <= p::T_LAST {
                continue;
            }
            let fills = vals[p::FILLS];
            let my_taker = vals[p::TAKER_USD];
            let my_maker = vals[p::MAKER_USD];
            let my_buy = vals[p::BUY_USD];
            let shares = vals[p::SHARES];
            let edge = vals[p::EDGE];
            let t_first = vals[p::T_FIRST];
            let t_last = vals[p::T_LAST];
            let gain = -edge; // 对手从我身上赚走多少
            let vol = my_taker + my_maker;
            total_maker_usd_cached += my_maker;
            total_taker_usd_cached += my_taker;

            let agg = peers.entry(pkey).or_insert_with(|| PeerAgg { spelling: peer_addr.clone(), ..Default::default() });
            agg.meetings += 1;
            agg.fills += fills;
            agg.gain_from_me += gain;
            agg.my_maker_usd += my_maker;
            agg.my_taker_usd += my_taker;
            agg.my_buy_usd += my_buy;
            agg.shares += shares;
            if gain > 0 {
                agg.peer_won += 1;
                if my_maker > 0 {
                    agg.maker_loss_rounds += 1;
                }
            } else if gain < 0 {
                agg.peer_lost += 1;
            }
            agg.offsets.push(t_first);
            if t_first <= -300 {
                agg.pre300 += 1;
            } else if t_first <= -120 {
                agg.pre120 += 1;
            } else if t_first <= -60 {
                agg.pre60 += 1;
            } else if t_first <= -20 {
                agg.pre20 += 1;
            } else if t_first < 0 {
                agg.pre0 += 1;
            } else {
                agg.in_round += 1;
            }
            let my_price = if shares > 0 && vol > 0 {
                let px = (vol as f64 / shares as f64).clamp(0.0, 1.0);
                agg.price_weighted_sum += px * shares as f64;
                agg.price_shares_sum += shares as f64;
                if (0.455..=0.495).contains(&px) {
                    agg.band46_49_usd += vol;
                    agg.band46_49_rounds += 1;
                }
                Some(px)
            } else {
                None
            };
            agg.rounds.push(MeetingSample {
                start,
                gain_from_me: gain,
                my_maker_usd: my_maker,
                my_taker_usd: my_taker,
                fills,
                t_first,
                t_last,
                my_price,
                win,
            });
        }
    }

    // 若用户点击"补拉缺失对手方缓存", 仅触发最新 2 个缺失日(非阻塞批量拉取)
    let mut triggered_days: Vec<String> = Vec::new();
    let mut fetching = false;
    if trigger_fetch && !missing_days_set.is_empty() && app.api.is_some() {
        for &day in missing_days_set.keys().rev().take(2) {
            if let Ok(reply) = market.versus.day(day, &addr_raw, None, true, Want { levels: true, levels_only: false, peek: false }) {
                triggered_days.push(day.to_string());
                if reply["done"].as_bool() == Some(false) {
                    fetching = true;
                }
            }
        }
    }

    // 3. 汇总我自己的挂单按价位盈亏(特别是 49¢ / 48¢ / 47¢ / 46¢ 档位)
    let mut maker_lvl_map: BTreeMap<Reverse<i64>, (usize, i64, i64, i64)> = BTreeMap::new(); // price_milli -> (rounds, shares, usd, pnl)
    for &start in &valid_starts {
        let Some(my_rec) = my_rounds.get(&start) else { continue };
        let Some((basis, rows)) = levels_map.get(&start) else { continue };
        if *basis != record_basis(my_rec) {
            continue;
        }
        let mut seen_price_round: HashSet<i64> = HashSet::new();
        for row in rows {
            if row.len() <= l::TAKER || row[l::BUY] != 1 || row[l::SHARES] <= 0 {
                continue;
            }
            let maker_sh = (row[l::SHARES] - row[l::TAKER]).max(0);
            if maker_sh <= 0 {
                continue;
            }
            let scale = maker_sh as f64 / row[l::SHARES] as f64;
            let usd = (row[l::USD] as f64 * scale).round() as i64;
            let worth = (row[l::WORTH] as f64 * scale).round() as i64;
            let pnl = worth - usd;
            let entry = maker_lvl_map.entry(Reverse(row[l::PRICE])).or_default();
            if seen_price_round.insert(row[l::PRICE]) {
                entry.0 += 1;
            }
            entry.1 += maker_sh;
            entry.2 += usd;
            entry.3 += pnl;
        }
    }
    let my_maker_levels: Vec<Value> = maker_lvl_map
        .into_iter()
        .map(|(Reverse(price), (rounds, shares, usd, pnl))| {
            let roi = if usd > 0 { Some(pnl as f64 / usd as f64) } else { None };
            json!({
                "price": price,
                "rounds": rounds,
                "shares": shares,
                "usd": usd,
                "pnl": pnl,
                "roi": roi,
                "isBand46_49": (455..=495).contains(&price),
            })
        })
        .collect();

    // 4. 排序: 按从我身上赚走最多(gainFromMe desc)排前 N
    let mut ranked: Vec<(String, PeerAgg)> = peers.into_iter().collect();
    for (_, agg) in &ranked {
        if agg.gain_from_me > 0 {
            total_loss_to_predators += agg.gain_from_me;
        }
    }
    ranked.sort_unstable_by(|a, b| {
        b.1.gain_from_me
            .cmp(&a.1.gain_from_me)
            .then_with(|| b.1.my_maker_usd.cmp(&a.1.my_maker_usd))
            .then_with(|| b.1.meetings.cmp(&a.1.meetings))
            .then_with(|| a.0.cmp(&b.0))
    });
    let total_peers = ranked.len();
    let focus_n = ranked.len().min(25);
    let focus_keys: Vec<String> = ranked.iter().take(focus_n).map(|(k, _)| k.clone()).collect();
    let scan_keys: Vec<String> = ranked.iter().take(ranked.len().min(80)).map(|(k, _)| k.clone()).collect();

    // 5. 读取这批高危对手在同市场同区间的全部轮次表现 -> 计算:
    //    (a) 盈利来源集中度(从我身上赚的占它总盈利的比例)
    //    (b) 同伴集群数量(同场同步/相邻轮换)
    //    (c) 供盘口 Markout 使用的每轮净方向
    let mut peer_total_pnl: HashMap<String, i64> = HashMap::new();
    let mut peer_total_rounds: HashMap<String, usize> = HashMap::new();
    let mut peer_total_buy: HashMap<String, i64> = HashMap::new();
    let mut peer_round_map: HashMap<String, BTreeMap<i64, WalletRoundLite>> = HashMap::new();
    let mut peer_hours: HashMap<String, [usize; 24]> = HashMap::new();

    if !scan_keys.is_empty() {
        for &day in &dates {
            if market.engine.day_info(day)?.settled == 0 {
                continue;
            }
            let found = market.engine.address_days(day, &scan_keys)?;
            for (addr, rows) in found {
                let k = addr.to_ascii_lowercase();
                let rmap = peer_round_map.entry(k.clone()).or_default();
                let hrs = peer_hours.entry(k.clone()).or_insert([0; 24]);
                for row in rows {
                    if row.len() <= f::T_LAST + 1 {
                        continue;
                    }
                    let start = row[0];
                    let vals = &row[1..];
                    *peer_total_pnl.entry(k.clone()).or_insert(0) += vals[f::PNL];
                    *peer_total_rounds.entry(k.clone()).or_insert(0) += 1;
                    *peer_total_buy.entry(k.clone()).or_insert(0) += record_buy(vals);
                    let hr = market.engine.zone.hour_of(start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
                    hrs[hr] += 1;
                    rmap.insert(start, WalletRoundLite { side: net_exposure_side_lite(vals), t_first: vals[f::T_FIRST] });
                }
            }
        }
    }

    // 计算前 focus_n 个高危对手的关联集群数量(与 scan_keys 中其他对手对比)
    let mut assoc_map: HashMap<String, Vec<(String, &'static str, usize)>> = HashMap::new();
    let interval = market.engine.interval.max(1);
    for a in &focus_keys {
        let Some(ma) = peer_round_map.get(a) else { continue };
        if ma.len() < 3 {
            continue;
        }
        let ha = peer_hours.get(a).copied().unwrap_or([0; 24]);
        let mut links: Vec<(String, &'static str, usize)> = Vec::new();
        for b in &scan_keys {
            if a == b {
                continue;
            }
            let Some(mb) = peer_round_map.get(b) else { continue };
            if mb.len() < 3 {
                continue;
            }
            let (mut overlap, mut dir_overlap, mut same_side, mut sync15) = (0usize, 0usize, 0usize, 0usize);
            for (&st, ra) in ma {
                if let Some(rb) = mb.get(&st) {
                    overlap += 1;
                    if let (Some(sa), Some(sb)) = (ra.side, rb.side) {
                        dir_overlap += 1;
                        if sa == sb {
                            same_side += 1;
                        }
                    }
                    if (ra.t_first - rb.t_first).abs() <= 15 {
                        sync15 += 1;
                    }
                }
            }
            if overlap >= 3
                && sync15 * 2 >= overlap
                && (dir_overlap == 0 || same_side * 10 >= dir_overlap * 7)
            {
                links.push((b.clone(), "同向同步", sync15));
                continue;
            }
            // 检测相邻场次轮换(重合极低但紧邻轮交替出场且作息一致)
            if overlap <= 1 {
                let mut adj_switches = 0usize;
                for &st in ma.keys() {
                    if mb.contains_key(&(st + interval)) && !ma.contains_key(&(st + interval)) {
                        adj_switches += 1;
                    }
                    if mb.contains_key(&(st - interval)) && !ma.contains_key(&(st - interval)) {
                        adj_switches += 1;
                    }
                }
                let hb = peer_hours.get(b).copied().unwrap_or([0; 24]);
                if adj_switches >= 4 && cosine_24(&ha, &hb) >= 0.72 {
                    links.push((b.clone(), "相邻轮换", adj_switches));
                }
            }
        }
        links.sort_unstable_by(|x, y| y.2.cmp(&x.2).then_with(|| x.0.cmp(&y.0)));
        assoc_map.insert(a.clone(), links);
    }

    // 6. 结合录制订单簿(predict_book.sqlite3)计算吃单后 +1/+3/+5/+10s Markout 与大额深度骤降紧随事件
    let mut markouts: HashMap<String, MarkoutStats> = HashMap::new();
    let mut book_available = false;
    let mut book_matched_rounds = 0usize;
    let store_path = market.lab.store_path();
    if !focus_keys.is_empty() && store_path.exists() {
        if let Ok(store) = Store::open_readonly(&store_path) {
            if let (Some(&first_st), Some(&last_st)) = (valid_starts.first(), valid_starts.last()) {
                if let Ok(stored_rounds) = store.rounds(market.series(), first_st, last_st.saturating_add(1)) {
                    book_available = !stored_rounds.is_empty();
                    let stored_by_start: HashMap<i64, _> = stored_rounds.into_iter().map(|r| (r.start, r)).collect();
                    // 收集前 focus_n 个对手在已录制轮次中的相遇样本(最新优先, 最多处理 MAX_BOOK_ROUNDS 轮)
                    let mut round_targets: BTreeMap<i64, Vec<(String, i64, i64)>> = BTreeMap::new(); // start -> [(peer, t_first, my_maker_usd)]
                    for (pkey, agg) in ranked.iter().take(focus_n) {
                        for m in &agg.rounds {
                            if stored_by_start.contains_key(&m.start) {
                                round_targets.entry(m.start).or_default().push((pkey.clone(), m.t_first, m.my_maker_usd));
                            }
                        }
                    }
                    for (&start, entries) in round_targets.iter().rev().take(MAX_BOOK_ROUNDS) {
                        let Some(sr) = stored_by_start.get(&start) else { continue };
                        let Ok(snaps) = store.snapshots(sr.market_id) else { continue };
                        if snaps.is_empty() {
                            continue;
                        }
                        book_matched_rounds += 1;
                        let scale = scale_of(sr.precision);
                        for (pkey, t_first, my_maker_usd) in entries {
                            let t0_ms = (start + *t_first) * 1000;
                            let ms = markouts.entry(pkey.clone()).or_default();
                            // 1) Markout: 需要知道对手本轮的净押注方向
                            if let Some(side) = peer_round_map.get(pkey).and_then(|m| m.get(&start)).and_then(|r| r.side) {
                                let outcome = if side == 0 { Outcome::Up } else { Outcome::Down };
                                if let Some(s0) = find_snap_near(&snaps, t0_ms, 1_500, 1_500) {
                                    if let Some(m0) = mid_price_for(&s0.book, outcome, scale) {
                                        let mut any = false;
                                        for (dt_ms, sum, cnt, fav_opt) in [
                                            (1_000i64, &mut ms.sum_1s, &mut ms.cnt_1s, None),
                                            (3_000i64, &mut ms.sum_3s, &mut ms.cnt_3s, Some(&mut ms.fav_3s)),
                                            (5_000i64, &mut ms.sum_5s, &mut ms.cnt_5s, Some(&mut ms.fav_5s)),
                                            (10_000i64, &mut ms.sum_10s, &mut ms.cnt_10s, Some(&mut ms.fav_10s)),
                                        ] {
                                            if let Some(s1) = find_snap_near(&snaps, t0_ms + dt_ms, 800, 1_500) {
                                                if let Some(m1) = mid_price_for(&s1.book, outcome, scale) {
                                                    let drift_c = (m1 - m0) * 100.0;
                                                    *sum += drift_c;
                                                    *cnt += 1;
                                                    if let Some(fav) = fav_opt {
                                                        if drift_c > 0.25 {
                                                            *fav += 1;
                                                        }
                                                    }
                                                    any = true;
                                                }
                                            }
                                        }
                                        if any {
                                            ms.samples += 1;
                                        }
                                    }
                                }
                            }
                            // 2) 盘口大额深度骤降紧随对方主动吃单
                            if *my_maker_usd > 0 {
                                if let Some((before_sh, after_sh, ratio, side_name)) = detect_depth_drop_before(&snaps, t0_ms) {
                                    ms.depth_drop_events += 1;
                                    if ms.depth_drop_samples.len() < 5 {
                                        ms.depth_drop_samples.push(json!({
                                            "start": start,
                                            "offsetSec": *t_first,
                                            "side": side_name,
                                            "beforeShares": (before_sh * 10.0).round() / 10.0,
                                            "afterShares": (after_sh * 10.0).round() / 10.0,
                                            "dropPct": (ratio * 1000.0).round() / 10.0,
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 7. 组装返回列表(查昵称、备注、观察列表状态)
    let out_n = ranked.len().min(limit.clamp(1, 200));
    let mut name_addrs: Vec<String> = ranked.iter().take(out_n).map(|(k, _)| k.clone()).collect();
    name_addrs.push(me_key.clone());
    for links in assoc_map.values() {
        for (a, _, _) in links.iter().take(3) {
            name_addrs.push(a.clone());
        }
    }
    let names_map = app.names(&name_addrs).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app
        .watchlist
        .addresses()
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut rows: Vec<Value> = Vec::with_capacity(out_n);
    for (pkey, mut agg) in ranked.into_iter().take(out_n) {
        let total_usd = agg.my_maker_usd + agg.my_taker_usd;
        let peer_taker_share = if total_usd > 0 { agg.my_maker_usd as f64 / total_usd as f64 } else { 0.0 };
        let pre_count = agg.pre300 + agg.pre120 + agg.pre60 + agg.pre20 + agg.pre0;
        let pre_open_share = if agg.meetings > 0 { pre_count as f64 / agg.meetings as f64 } else { 0.0 };
        let avg_my_price = if agg.price_shares_sum > 0.0 {
            Some(agg.price_weighted_sum / agg.price_shares_sum)
        } else {
            None
        };
        let band46_49_share = if total_usd > 0 { agg.band46_49_usd as f64 / total_usd as f64 } else { 0.0 };
        let med_offset = median_i64(agg.offsets.clone());
        let p_total_pnl = peer_total_pnl.get(&pkey).copied();
        let share_of_peer_pnl = match p_total_pnl {
            Some(tp) if tp > 0 && agg.gain_from_me > 0 => Some((agg.gain_from_me as f64 / tp as f64).min(9.99)),
            _ => None,
        };
        let links = assoc_map.get(&pkey).cloned().unwrap_or_default();
        let assoc_count = links.len();
        let assoc_preview: Vec<Value> = links
            .iter()
            .take(5)
            .map(|(a, kind, cnt)| {
                json!({
                    "address": a,
                    "name": remarks_map.get(a).or_else(|| names_map.get(a)).cloned(),
                    "kind": kind,
                    "count": cnt,
                })
            })
            .collect();

        let mk = markouts.get(&pkey);
        let mk_json = mk.map(|m| {
            let avg = |sum: f64, cnt: usize| if cnt > 0 { Some((sum / cnt as f64 * 100.0).round() / 100.0) } else { None };
            let rate = |fav: usize, cnt: usize| if cnt > 0 { Some(fav as f64 / cnt as f64) } else { None };
            json!({
                "samples": m.samples,
                "drift1s": avg(m.sum_1s, m.cnt_1s),
                "drift3s": avg(m.sum_3s, m.cnt_3s),
                "drift5s": avg(m.sum_5s, m.cnt_5s),
                "drift10s": avg(m.sum_10s, m.cnt_10s),
                "fav3sRate": rate(m.fav_3s, m.cnt_3s),
                "fav5sRate": rate(m.fav_5s, m.cnt_5s),
                "fav10sRate": rate(m.fav_10s, m.cnt_10s),
                "depthDropEvents": m.depth_drop_events,
                "depthDropSamples": m.depth_drop_samples,
            })
        });

        // 透明、可解释的毒流/疑似针对风险评分(0..100)与原因标签
        let mut score: u32 = 0;
        let mut flags: Vec<&'static str> = Vec::new();
        if agg.gain_from_me >= 100_000_000 && agg.meetings >= 5 {
            score += 20;
        }
        if peer_taker_share >= 0.85 && agg.my_maker_usd >= 200_000_000 {
            score += 22;
            flags.push("持续主动吃我挂单");
        }
        if pre_open_share >= 0.70 && agg.meetings >= 5 {
            score += 14;
            flags.push("开盘前集中吃单");
        }
        if band46_49_share >= 0.60 && agg.band46_49_rounds >= 3 {
            score += 12;
            flags.push("专吃46-49¢档位");
        }
        if let Some(m) = mk {
            if m.cnt_5s >= 3 && (m.sum_5s / m.cnt_5s as f64) >= 1.5 {
                score += 16;
                flags.push("吃单后行情显著同向");
            }
            if m.depth_drop_events >= 2 {
                score += 16;
                flags.push("深度骤降紧随吃单");
            }
        }
        if assoc_count >= 2 {
            score += 10;
            flags.push("存在关联集群号");
        }
        if share_of_peer_pnl.is_some_and(|r| r >= 0.45 && agg.gain_from_me >= 200_000_000) {
            score += 10;
            flags.push("盈利高度来自我");
        }
        let risk_score = score.min(100);

        // 逐轮明细按对手盈利最高排前 30 条
        agg.rounds.sort_unstable_by(|a, b| b.gain_from_me.cmp(&a.gain_from_me).then_with(|| b.start.cmp(&a.start)));
        let recent_meetings: Vec<Value> = agg
            .rounds
            .iter()
            .take(30)
            .map(|m| {
                json!({
                    "start": m.start,
                    "gainFromMe": m.gain_from_me,
                    "myMakerUsd": m.my_maker_usd,
                    "myTakerUsd": m.my_taker_usd,
                    "fills": m.fills,
                    "tFirst": m.t_first,
                    "tLast": m.t_last,
                    "myPrice": m.my_price,
                    "win": m.win,
                })
            })
            .collect();

        rows.push(json!({
            "address": agg.spelling,
            "name": names_map.get(&pkey).cloned(),
            "remark": remarks_map.get(&pkey).cloned(),
            "watched": watch_set.contains(&pkey),
            "gainFromMe": agg.gain_from_me,
            "myPnlVsPeer": -agg.gain_from_me,
            "meetings": agg.meetings,
            "fills": agg.fills,
            "myMakerUsd": agg.my_maker_usd,
            "myTakerUsd": agg.my_taker_usd,
            "totalUsd": total_usd,
            "peerTakerShare": peer_taker_share,
            "peerWonRounds": agg.peer_won,
            "peerLostRounds": agg.peer_lost,
            "makerLossRounds": agg.maker_loss_rounds,
            "peerWinRate": if agg.peer_won + agg.peer_lost > 0 { Some(agg.peer_won as f64 / (agg.peer_won + agg.peer_lost) as f64) } else { None },
            "avgMyPrice": avg_my_price,
            "band46_49Share": band46_49_share,
            "band46_49Usd": agg.band46_49_usd,
            "timing": {
                "pre300": agg.pre300,
                "pre120": agg.pre120,
                "pre60": agg.pre60,
                "pre20": agg.pre20,
                "pre0": agg.pre0,
                "inRound": agg.in_round,
                "preOpenShare": pre_open_share,
                "medianOffsetSec": med_offset,
            },
            "peerTotalPnl": p_total_pnl,
            "peerTotalRounds": peer_total_rounds.get(&pkey).copied(),
            "peerTotalBuy": peer_total_buy.get(&pkey).copied(),
            "shareOfPeerPnl": share_of_peer_pnl,
            "associatedCount": assoc_count,
            "associatedPeers": assoc_preview,
            "markout": mk_json,
            "riskScore": risk_score,
            "flags": flags,
            "recentMeetings": recent_meetings,
        }));
    }

    let missing_dates: Vec<String> = missing_days_set.keys().map(|d| d.to_string()).collect();
    Ok(json!({
        "configured": true,
        "address": addr_raw,
        "addressName": remarks_map.get(&me_key).or_else(|| names_map.get(&me_key)).cloned(),
        "myAddresses": cfg.my_addresses,
        "series": market.series(),
        "marketLabel": market_label(market.series(), market.engine.interval),
        "interval": market.engine.interval,
        "start": dates.first().map(|d| d.to_string()),
        "end": end.to_string(),
        "days": days,
        "summary": {
            "myTotalPnl": my_total_pnl,
            "myTotalVolume": my_total_vol,
            "myMakerVolume": my_maker_vol,
            "myMakerShare": if my_total_vol > 0 { my_maker_vol as f64 / my_total_vol as f64 } else { 0.0 },
            "totalLossToPredators": total_loss_to_predators,
            "cachedMakerUsd": total_maker_usd_cached,
            "cachedTakerUsd": total_taker_usd_cached,
            "totalPeers": total_peers,
        },
        "coverage": {
            "totalRounds": all_starts.len(),
            "cachedRounds": valid_starts.len(),
            "missingRounds": missing_starts.len(),
            "missingDates": missing_dates,
            "canFetch": app.api.is_some(),
            "fetching": fetching,
            "triggeredDays": triggered_days,
        },
        "book": {
            "available": book_available,
            "matchedRounds": book_matched_rounds,
        },
        "myMakerLevels": my_maker_levels,
        "rows": rows,
        "disclaimer": "盘口快照仅记录各价位总挂单量，无法直接识别未成交挂单归属；「深度骤降紧随吃单」与「吃单后行情同向」仅提示疑似毒流或盘口异动特征，不作为操盘定论。",
    }))
}
