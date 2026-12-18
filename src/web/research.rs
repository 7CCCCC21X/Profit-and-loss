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
        let mut guard = self.config.write().unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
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
        *guard = next.clone();
        drop(guard);
        Ok(json!({
            "myAddresses": next.my_addresses,
            "defaultSeries": next.default_series,
            "defaultDays": next.default_days,
            "persisted": self.path.is_some(),
        }))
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

/// 统计一轮录制快照里的最小时钟偏移 `min(recv_ms - upd_ms)`（仅计 `upd_ms > 0`），用于抵消本机与交易所时钟差。
fn round_min_lag(snaps: &[Snapshot]) -> Option<i64> {
    snaps.iter().filter(|s| s.upd_ms > 0).map(|s| s.recv_ms - s.upd_ms).min()
}

/// 与 `analyze.rs` 一致的盘口新鲜度判定:
/// - `upd_ms == 0`(交易所未提供源时间戳)视为可用；
/// - 盘前帧(`recv_ms < round_start_ms`)安静挂单可能 10s+ 不变动，视为可用；
/// - 盘中帧在扣除本轮 `min_lag` 时钟偏差后，源延迟 <= 10s 视为新鲜。
fn snap_is_fresh(snap: &Snapshot, round_start_ms: i64, min_lag: Option<i64>) -> bool {
    if snap.upd_ms <= 0 || snap.recv_ms < round_start_ms {
        return true;
    }
    match min_lag {
        Some(base) => (snap.recv_ms - snap.upd_ms) - base <= 10_000,
        None => true,
    }
}

/// 在已排序快照列表里找距离 `target_ms` 最近、处于 `[target_ms - max_before_ms, target_ms + max_after_ms]`
/// 且满足新鲜度判定的帧。
fn find_snap_near(
    snaps: &[Snapshot],
    target_ms: i64,
    max_before_ms: i64,
    max_after_ms: i64,
    round_start_ms: i64,
    min_lag: Option<i64>,
) -> Option<&Snapshot> {
    let lo = target_ms - max_before_ms;
    let hi = target_ms + max_after_ms;
    let idx = snaps.partition_point(|s| s.recv_ms < lo);
    let mut best: Option<(&Snapshot, i64)> = None;
    for snap in &snaps[idx..] {
        if snap.recv_ms > hi {
            break;
        }
        if !snap_is_fresh(snap, round_start_ms, min_lag) {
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
fn detect_depth_drop_before(
    snaps: &[Snapshot],
    t0_ms: i64,
    round_start_ms: i64,
    min_lag: Option<i64>,
) -> Option<(f64, f64, f64, &'static str)> {
    let start_ms = t0_ms - 5_000;
    let idx = snaps.partition_point(|s| s.recv_ms < start_ms);
    let mut window: Vec<&Snapshot> = Vec::new();
    for snap in &snaps[idx..] {
        if snap.recv_ms > t0_ms + 500 {
            break;
        }
        if snap_is_fresh(snap, round_start_ms, min_lag) {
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
    // 若用户点击"补拉缺失对手方缓存"(trigger_fetch=true), 先检查缺失日期并同步触发最新 2 天拉取，然后重读新鲜缓存!
    let mut pairs_map = if all_starts.is_empty() {
        IndexMap::new()
    } else {
        market.engine.cache.get_pairs(market.series(), &me_key, &all_starts)?
    };
    let mut triggered_days: Vec<String> = Vec::new();
    let mut fetching = false;
    if trigger_fetch && app.api.is_some() && !all_starts.is_empty() {
        let mut pre_missing_days: BTreeMap<Date, usize> = BTreeMap::new();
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
                if let Some(&d) = round_day.get(&start) {
                    *pre_missing_days.entry(d).or_insert(0) += 1;
                }
            }
        }
        if !pre_missing_days.is_empty() {
            for &day in pre_missing_days.keys().rev().take(2) {
                if let Ok(reply) = market.versus.day(day, &addr_raw, None, true, Want { levels: true, levels_only: false, peek: false }) {
                    triggered_days.push(day.to_string());
                    if reply["done"].as_bool() == Some(false) {
                        fetching = true;
                    }
                }
            }
            if !triggered_days.is_empty() {
                pairs_map = market.engine.cache.get_pairs(market.series(), &me_key, &all_starts)?;
            }
        }
    }
    let levels_map = if all_starts.is_empty() {
        IndexMap::new()
    } else {
        market.engine.cache.get_levels(market.series(), &me_key, &all_starts)?
    };

    let mut valid_starts: Vec<i64> = Vec::new();
    let mut missing_starts: Vec<i64> = Vec::new();
    let mut missing_days_set: BTreeMap<Date, usize> = BTreeMap::new();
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
            // 检测相邻场次轮换(重合极低但紧邻轮交替出场且作息一致, 仅统计双方互斥轮次)
            if overlap <= 1 {
                let mut adj_switches = 0usize;
                for &st in ma.keys() {
                    if mb.contains_key(&st) {
                        continue;
                    }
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
                        let round_start_ms = start.saturating_mul(1000);
                        let min_lag = round_min_lag(&snaps);
                        for (pkey, t_first, my_maker_usd) in entries {
                            let t0_ms = (start + *t_first) * 1000;
                            let ms = markouts.entry(pkey.clone()).or_default();
                            // 1) Markout: s0 限定在 [t0-2.0s, t0+0.3s]，与 +1s [t0+0.6s, t0+2.2s] 严格互斥，避免重复命中同一帧产生虚假 0 漂移
                            if let Some(side) = peer_round_map.get(pkey).and_then(|m| m.get(&start)).and_then(|r| r.side) {
                                let outcome = if side == 0 { Outcome::Up } else { Outcome::Down };
                                if let Some(s0) = find_snap_near(&snaps, t0_ms, 2_000, 300, round_start_ms, min_lag) {
                                    if let Some(m0) = mid_price_for(&s0.book, outcome, scale) {
                                        let mut any = false;
                                        for (dt_ms, before_ms, after_ms, sum, cnt, fav_opt) in [
                                            (1_000i64, 400i64, 1_200i64, &mut ms.sum_1s, &mut ms.cnt_1s, None),
                                            (3_000i64, 800i64, 1_500i64, &mut ms.sum_3s, &mut ms.cnt_3s, Some(&mut ms.fav_3s)),
                                            (5_000i64, 1_000i64, 1_500i64, &mut ms.sum_5s, &mut ms.cnt_5s, Some(&mut ms.fav_5s)),
                                            (10_000i64, 1_500i64, 2_000i64, &mut ms.sum_10s, &mut ms.cnt_10s, Some(&mut ms.fav_10s)),
                                        ] {
                                            if let Some(s1) = find_snap_near(&snaps, t0_ms + dt_ms, before_ms, after_ms, round_start_ms, min_lag) {
                                                if s1.recv_ms > s0.recv_ms {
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
                                        }
                                        if any {
                                            ms.samples += 1;
                                        }
                                    }
                                }
                            }
                            // 2) 盘口大额深度骤降紧随对方主动吃单
                            if *my_maker_usd > 0 {
                                if let Some((before_sh, after_sh, ratio, side_name)) =
                                    detect_depth_drop_before(&snaps, t0_ms, round_start_ms, min_lag)
                                {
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

// --------------------------------------------------------------------------- //
// 阶段 3A: 聪明钱 4 类分榜 (/api/smartmoney)
// --------------------------------------------------------------------------- //

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmartMoneyKind {
    Steady,
    Direction,
    Reversal,
    NewBurst,
}

impl SmartMoneyKind {
    pub fn parse(raw: &str) -> Out<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "steady" => Ok(Self::Steady),
            "direction" | "dir" => Ok(Self::Direction),
            "reversal" | "lowprice" => Ok(Self::Reversal),
            "newburst" | "new" => Ok(Self::NewBurst),
            _ => Err(Fail::bad("type 应当是 steady、direction、reversal 或 newburst")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steady => "steady",
            Self::Direction => "direction",
            Self::Reversal => "reversal",
            Self::NewBurst => "newburst",
        }
    }
}

pub struct SmartMoneyRequest {
    pub scope: String,
    pub end: Date,
    pub days: usize,
    pub kind: SmartMoneyKind,
    // 稳定盈利型
    pub min_days: usize,
    pub min_win_day_pct: f64,
    pub require_ex_top3: bool,
    // 方向预测型
    pub min_taker_pct: f64,
    pub min_dir_rounds: i64,
    // 低价反转型
    pub max_price_cents: f64,
    pub min_rounds: i64,
    // 新号爆发型
    pub max_age_hours: f64,
    pub min_pnl_usd: f64,
    pub min_roi_pct: f64,
    pub limit: usize,
}

#[derive(Default)]
struct SmAcc {
    spelling: String,
    pnl: i64,
    rounds: i64,
    wins: i64,
    losses: i64,
    fees: i64,
    rebates: i64,
    fills: i64,
    volume: i64,
    invested: i64,
    maker_volume: i64,
    dir_rounds: i64,
    dir_wins: i64,
    buy_usd: i64,
    buy_shares: i64,
    last: i64,
    active_days: usize,
    profit_days: usize,
    top10_days: usize,
    top10_days_pnl: i64,
    // 按日期升序的每日净盈亏(用于计算区间最大回撤)
    daily_pnls: Vec<i64>,
}

impl SmAcc {
    fn taker_share(&self) -> f64 {
        if self.volume > 0 {
            ((self.volume - self.maker_volume).max(0) as f64 / self.volume as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn avg_buy_price(&self) -> Option<f64> {
        (self.buy_shares > 0 && self.buy_usd > 0).then(|| (self.buy_usd as f64 / self.buy_shares as f64).clamp(0.0, 1.0))
    }

    fn roi(&self) -> Option<f64> {
        (self.invested > 0).then(|| self.pnl as f64 / self.invested as f64)
    }

    fn win_rate(&self) -> Option<f64> {
        let total = self.wins + self.losses;
        (total > 0).then(|| self.wins as f64 / total as f64)
    }

    fn dir_rate(&self) -> Option<f64> {
        (self.dir_rounds > 0).then(|| self.dir_wins as f64 / self.dir_rounds as f64)
    }

    fn profit_day_ratio(&self) -> f64 {
        if self.active_days > 0 { self.profit_days as f64 / self.active_days as f64 } else { 0.0 }
    }

    fn max_drawdown(&self) -> i64 {
        let (mut cum, mut peak, mut max_dd) = (0i64, 0i64, 0i64);
        for &d in &self.daily_pnls {
            cum += d;
            if cum > peak {
                peak = cum;
            }
            let dd = peak - cum;
            if dd > max_dd {
                max_dd = dd;
            }
        }
        max_dd
    }

    fn price_edge(&self) -> Option<f64> {
        match (self.dir_rate(), self.avg_buy_price()) {
            (Some(dr), Some(ap)) => Some(dr - ap),
            _ => None,
        }
    }
}

type SmTop3Scan = (HashMap<String, (i64, usize)>, HashSet<String>);

/// 扫描候选地址在区间内的最高 3 轮单轮盈利之和(用于核算剔除最赚 3 轮后盈亏, 控制扫描上限与时间预算)。
/// 超过时间预算(1800ms)或读取异常时返回 `None`，绝不返回残缺数据假冒精确值；同时返回实际扫描集合 `scanned_set`。
fn collect_sm_top3_gains(
    markets: &[&Market],
    dates: &[Date],
    keys: &[String],
) -> Option<SmTop3Scan> {
    if keys.is_empty() || markets.is_empty() || dates.is_empty() {
        return Some((HashMap::new(), HashSet::new()));
    }
    let capped: Vec<String> = keys.iter().take(200).cloned().collect();
    let scanned_set: HashSet<String> = capped.iter().cloned().collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1800);
    let mut top3: HashMap<String, Vec<i64>> = HashMap::with_capacity(capped.len());
    for market in markets {
        for &day in dates {
            if std::time::Instant::now() >= deadline {
                return None;
            }
            let info = market.engine.day_info(day).ok()?;
            if info.settled == 0 {
                continue;
            }
            let found = market.engine.address_days(day, &capped).ok()?;
            for (addr, rows) in found {
                let k = addr.to_ascii_lowercase();
                let list = top3.entry(k).or_default();
                for row in rows {
                    if row.len() <= 1 + f::PNL {
                        continue;
                    }
                    let pnl = row[1 + f::PNL];
                    if pnl <= 0 {
                        continue;
                    }
                    if list.len() < 3 {
                        list.push(pnl);
                        list.sort_unstable_by_key(|&v| Reverse(v));
                    } else if pnl > list[2] {
                        list[2] = pnl;
                        list.sort_unstable_by_key(|&v| Reverse(v));
                    }
                }
            }
        }
    }
    let out = top3.into_iter().map(|(k, v)| (k, (v.iter().sum(), v.len()))).collect();
    Some((out, scanned_set))
}

pub fn smart_money(app: &App, req: &SmartMoneyRequest) -> Out<Value> {
    let resolved = super::topn::resolve_scope(app, &req.scope)?;
    let days = req.days.clamp(1, 30);
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(req.end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }

    #[derive(Default)]
    struct DayRow {
        spelling: String,
        pnl: i64,
        rounds: i64,
        wins: i64,
        losses: i64,
        fees: i64,
        rebates: i64,
        fills: i64,
        volume: i64,
        invested: i64,
        maker_volume: i64,
        dir_rounds: i64,
        dir_wins: i64,
        buy_usd: i64,
        buy_shares: i64,
        last: i64,
    }

    // 1. 单次遍历全区间按日缓存(engine.day_people 零开销复用内存/SQLite 汇总), 同步统计每日 Top 10 以核算"未上榜日盈亏"
    let mut accs: HashMap<String, SmAcc> = HashMap::new();
    let mut valid_days = 0usize;
    for &day in &dates {
        let mut day_map: HashMap<String, DayRow> = HashMap::new();
        let mut any_settled = false;
        for market in &resolved.markets {
            if let Ok(Some(found)) = market.engine.day_people(day, true) {
                if found.info.settled > 0 {
                    any_settled = true;
                }
                for row in found.rows.iter() {
                    let key = row.address.to_ascii_lowercase();
                    let e = day_map.entry(key).or_insert_with(|| DayRow { spelling: row.address.clone(), ..Default::default() });
                    e.pnl += row.pnl;
                    e.rounds += row.rounds;
                    e.wins += row.wins;
                    e.losses += row.losses;
                    e.fees += row.fees;
                    e.rebates += row.rebates;
                    e.fills += row.fills;
                    e.volume += row.volume;
                    e.invested += row.invested;
                    e.maker_volume += row.maker_volume;
                    e.dir_rounds += row.dir_rounds;
                    e.dir_wins += row.dir_wins;
                    e.buy_usd += row.buy_usd;
                    e.buy_shares += row.buy_shares;
                    if row.last > e.last {
                        e.last = row.last;
                    }
                }
            }
        }
        if !any_settled || day_map.is_empty() {
            continue;
        }
        valid_days += 1;

        // 找出当日盈利 Top 10(用于核算未上榜日盈亏)
        let mut day_rank: Vec<(&String, i64)> = day_map.iter().filter(|(_, v)| v.pnl > 0).map(|(k, v)| (k, v.pnl)).collect();
        day_rank.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let top10_set: HashSet<&String> = day_rank.iter().take(10).map(|(k, _)| *k).collect();

        for (key, d) in &day_map {
            let acc = accs.entry(key.clone()).or_insert_with(|| SmAcc { spelling: d.spelling.clone(), ..Default::default() });
            acc.pnl += d.pnl;
            acc.rounds += d.rounds;
            acc.wins += d.wins;
            acc.losses += d.losses;
            acc.fees += d.fees;
            acc.rebates += d.rebates;
            acc.fills += d.fills;
            acc.volume += d.volume;
            acc.invested += d.invested;
            acc.maker_volume += d.maker_volume;
            acc.dir_rounds += d.dir_rounds;
            acc.dir_wins += d.dir_wins;
            acc.buy_usd += d.buy_usd;
            acc.buy_shares += d.buy_shares;
            if d.last > acc.last {
                acc.last = d.last;
            }
            acc.active_days += 1;
            if d.pnl > 0 {
                acc.profit_days += 1;
            }
            if top10_set.contains(key) {
                acc.top10_days += 1;
                acc.top10_days_pnl += d.pnl;
            }
            acc.daily_pnls.push(d.pnl);
        }
    }

    let now_ms = (app.engine.now() * 1000.0) as i64;
    let min_pnl_micro = (req.min_pnl_usd * 1e6).round() as i64;

    // 2. 分别初筛 4 类候选, 并计算每类数量给前端切换标签展示(非当前页签使用该类默认门槛, 避免切换至新号500U门槛时误伤其他3类计数)
    let steady_min_pnl = if req.kind == SmartMoneyKind::Steady { min_pnl_micro } else { 0 };
    let steady_pre: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.active_days >= req.min_days
                && a.profit_day_ratio() * 100.0 >= req.min_win_day_pct - 1e-9
                && a.pnl > steady_min_pnl
        })
        .map(|(k, _)| k.clone())
        .collect();

    let dir_min_pnl = if req.kind == SmartMoneyKind::Direction { min_pnl_micro } else { 0 };
    let dir_cands: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.taker_share() * 100.0 >= req.min_taker_pct - 1e-9
                && a.dir_rounds >= req.min_dir_rounds
                && a.pnl > dir_min_pnl
                && a.price_edge().is_some_and(|e| e > 0.0)
        })
        .map(|(k, _)| k.clone())
        .collect();

    let rev_min_pnl = if req.kind == SmartMoneyKind::Reversal { min_pnl_micro } else { 0 };
    let rev_min_rounds = if req.kind == SmartMoneyKind::Reversal { req.min_rounds } else { 20 };
    let rev_cands: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.rounds >= rev_min_rounds
                && a.pnl > rev_min_pnl
                && a.avg_buy_price().is_some_and(|p| p * 100.0 <= req.max_price_cents + 1e-9)
        })
        .map(|(k, _)| k.clone())
        .collect();

    // 新号爆发型: 先按轮次/净利/ROI 初筛, 再一次性批量读本地缓存的首次交易时间(accounts)
    let nb_min_pnl = if req.kind == SmartMoneyKind::NewBurst { min_pnl_micro } else { 500_000_000 };
    let nb_min_rounds = if req.kind == SmartMoneyKind::NewBurst { req.min_rounds } else { 5 };
    let nb_pre: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.rounds >= nb_min_rounds
                && a.pnl >= nb_min_pnl
                && a.roi().is_some_and(|r| r * 100.0 >= req.min_roi_pct - 1e-9)
        })
        .map(|(k, _)| k.clone())
        .collect();
    let first_trades_nb = app.engine.cache.get_first_trades_batch(&nb_pre).unwrap_or_default();
    let mut nb_age_known = 0usize;
    let mut nb_age_unknown = 0usize;
    let mut nb_cands: Vec<String> = Vec::new();
    for k in &nb_pre {
        if let Some(&first_ms) = first_trades_nb.get(k) {
            nb_age_known += 1;
            let age_h = (now_ms - first_ms) as f64 / 3_600_000.0;
            if (0.0..=req.max_age_hours).contains(&age_h) {
                nb_cands.push(k.clone());
            }
        } else {
            nb_age_unknown += 1;
        }
    }

    // 3. 根据当前选中的类别做精确二次核验(如稳健型的剔除最赚3轮后仍盈利)并排序
    let mut active_keys: Vec<String> = match req.kind {
        SmartMoneyKind::Steady => steady_pre.clone(),
        SmartMoneyKind::Direction => dir_cands.clone(),
        SmartMoneyKind::Reversal => rev_cands.clone(),
        SmartMoneyKind::NewBurst => nb_cands.clone(),
    };
    active_keys.sort_unstable_by(|a, b| {
        let pa = accs.get(a).map(|x| x.pnl).unwrap_or(0);
        let pb = accs.get(b).map(|x| x.pnl).unwrap_or(0);
        pb.cmp(&pa).then_with(|| a.cmp(b))
    });

    // 为当前榜单的前 200 名核算"剔除最赚 3 轮后盈亏"（超时返回 None，绝不伪造 top3=0）
    let top3_res = collect_sm_top3_gains(&resolved.markets, &dates, &active_keys);
    let ex_top3_timed_out = top3_res.is_none();
    if req.kind == SmartMoneyKind::Steady && req.require_ex_top3 {
        if let Some((ref map, ref scanned)) = top3_res {
            active_keys.retain(|k| {
                if !scanned.contains(k) {
                    return false;
                }
                let pnl = accs.get(k).map(|a| a.pnl).unwrap_or(0);
                let t3 = map.get(k).map(|x| x.0).unwrap_or(0);
                pnl - t3 > 0
            });
        }
    }
    let matched_total = active_keys.len();
    active_keys.truncate(req.limit.clamp(1, 200));

    let first_trades_all = app.engine.cache.get_first_trades_batch(&active_keys).unwrap_or_default();
    let names_map = app.names(&active_keys).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();
    let flags_map = app.engine.cache.get_flags(Some(&active_keys)).unwrap_or_default();

    let mut rows: Vec<Value> = Vec::with_capacity(active_keys.len());
    for k in &active_keys {
        let Some(a) = accs.get(k) else { continue };
        let (top3_pnl, top3_cnt, ex_top3) = match top3_res.as_ref() {
            Some((map, scanned)) if scanned.contains(k) => {
                let (t3, cnt) = map.get(k).copied().unwrap_or((0, 0));
                (Some(t3), Some(cnt), Some(a.pnl - t3))
            }
            _ => (None, None, None),
        };
        let non_top_days_pnl = a.pnl - a.top10_days_pnl;
        let age_hours = first_trades_all.get(k).map(|&ms| ((now_ms - ms) as f64 / 3_600_000.0).max(0.0));
        let api_flag = flags_map.get(k).map(|(flag, _, _)| if *flag == 1 { "api" } else { "human" });
        rows.push(json!({
            "address": a.spelling,
            "name": names_map.get(k).cloned(),
            "remark": remarks_map.get(k).cloned(),
            "watched": watch_set.contains(k),
            "apiFlag": api_flag,
            "pnl": a.pnl,
            "invested": a.invested,
            "roi": a.roi(),
            "volume": a.volume,
            "fees": a.fees,
            "rebates": a.rebates,
            "rounds": a.rounds,
            "wins": a.wins,
            "losses": a.losses,
            "winRate": a.win_rate(),
            "dirRounds": a.dir_rounds,
            "dirWins": a.dir_wins,
            "dirRate": a.dir_rate(),
            "takerShare": a.taker_share(),
            "makerShare": 1.0 - a.taker_share(),
            "avgBuyPrice": a.avg_buy_price(),
            "priceEdge": a.price_edge(),
            "activeDays": a.active_days,
            "profitDays": a.profit_days,
            "profitDayRatio": a.profit_day_ratio(),
            "top10Days": a.top10_days,
            "top10DaysPnl": a.top10_days_pnl,
            "nonTopDaysPnl": non_top_days_pnl,
            "top3RoundsPnl": top3_pnl,
            "top3RoundsCount": top3_cnt,
            "exTop3RoundsPnl": ex_top3,
            "maxDrawdown": a.max_drawdown(),
            "ageHours": age_hours,
            "lastTrade": a.last,
        }));
    }

    Ok(json!({
        "type": req.kind.as_str(),
        "scope": resolved.canonical,
        "scopeLabel": resolved.label,
        "marketCount": resolved.markets.len(),
        "start": dates.first().map(|d| d.to_string()),
        "end": req.end.to_string(),
        "days": days,
        "validDays": valid_days,
        "totalWalletsScanned": accs.len(),
        "matchedTotal": matched_total,
        "exTop3TimedOut": ex_top3_timed_out,
        "counts": {
            "steady": if req.kind == SmartMoneyKind::Steady { matched_total } else { steady_pre.len() },
            "direction": dir_cands.len(),
            "reversal": rev_cands.len(),
            "newburst": nb_cands.len(),
        },
        "newBurstAgeCoverage": {
            "candidates": nb_pre.len(),
            "ageKnown": nb_age_known,
            "ageUnknown": nb_age_unknown,
        },
        "params": {
            "minDays": req.min_days,
            "minWinDayPct": req.min_win_day_pct,
            "requireExTop3": req.require_ex_top3,
            "minTakerPct": req.min_taker_pct,
            "minDirRounds": req.min_dir_rounds,
            "maxPriceCents": req.max_price_cents,
            "minRounds": req.min_rounds,
            "maxAgeHours": req.max_age_hours,
            "minPnlUsd": req.min_pnl_usd,
            "minRoiPct": req.min_roi_pct,
        },
        "rows": rows,
    }))
}

// --------------------------------------------------------------------------- //
// 阶段 3B: 报警后收益追踪 (+1h / +6h / +24h / +7d, /api/postalert)
// --------------------------------------------------------------------------- //

const HORIZONS: [(&str, i64); 4] = [("1h", 3_600), ("6h", 21_600), ("24h", 86_400), ("7d", 604_800)];

#[derive(Clone, Copy)]
struct ForwardRound {
    start: i64,
    pnl: i64,
    invested: i64,
    is_win: bool,
}

#[derive(Default)]
struct HorizonRollup {
    completed: usize,
    pending: usize,
    active: usize,
    profitable: usize,
    total_pnl: i64,
    pnls: Vec<i64>,
}

impl HorizonRollup {
    fn record(&mut self, pending: bool, rounds: usize, pnl: i64) {
        if pending {
            self.pending += 1;
            return;
        }
        self.completed += 1;
        if rounds > 0 {
            self.active += 1;
            self.total_pnl += pnl;
            self.pnls.push(pnl);
            if pnl > 0 {
                self.profitable += 1;
            }
        }
    }

    fn to_json(&self) -> Value {
        let med = median_i64(self.pnls.clone()).map(|m| m.round() as i64);
        let avg = (self.active > 0).then(|| (self.total_pnl as f64 / self.active as f64).round() as i64);
        let rate = (self.active > 0).then(|| self.profitable as f64 / self.active as f64);
        json!({
            "completed": self.completed,
            "pending": self.pending,
            "active": self.active,
            "profitable": self.profitable,
            "profitableRate": rate,
            "totalPnl": self.total_pnl,
            "avgPnl": avg,
            "medianPnl": med,
        })
    }
}

fn split_alert_rules(raw: &str) -> Vec<String> {
    raw.split(" / ")
        .flat_map(|part| part.split([';', '；']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn post_alert_tracking(app: &App, days: usize, level_filter: Option<i64>, rule_filter: Option<&str>, limit: usize) -> Out<Value> {
    let now = app.engine.now() as i64;
    let days = days.clamp(1, 60);
    let since = now - (days as i64) * 86_400;
    let raw_alerts = app.engine.cache.list_anomaly_alerts(None, 500)?;
    let rule_q = rule_filter.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());

    let mut alerts = Vec::new();
    for a in raw_alerts {
        if a.triggered_at < since {
            continue;
        }
        if let Some(lv) = level_filter {
            if a.level != lv {
                continue;
            }
        }
        if let Some(ref rq) = rule_q {
            if !a.rules.to_ascii_lowercase().contains(rq) {
                continue;
            }
        }
        alerts.push(a);
    }
    let total_alerts = alerts.len();
    let row_limit = limit.clamp(1, 300);

    if alerts.is_empty() {
        let empty_h = HorizonRollup::default().to_json();
        return Ok(json!({
            "days": days,
            "now": now,
            "totalAlerts": 0,
            "shownAlerts": 0,
            "uniqueWallets": 0,
            "summary": { "1h": empty_h, "6h": empty_h, "24h": empty_h, "7d": empty_h },
            "byLevel": [],
            "byRule": [],
            "rows": [],
            "note": "只统计报警触发时刻之后新开盘并已结算的轮次(start >= triggeredAt)，未走完且尚未结算完毕的观察窗口标为进行中且不计入胜率分母。",
        }));
    }

    let mut unique_addrs: Vec<String> = Vec::new();
    let mut seen_addr: HashSet<String> = HashSet::new();
    let mut min_trigger = i64::MAX;
    for a in &alerts {
        let k = a.address.to_ascii_lowercase();
        if seen_addr.insert(k.clone()) {
            unique_addrs.push(k);
        }
        if a.triggered_at < min_trigger {
            min_trigger = a.triggered_at;
        }
    }

    // 扫描从 min_trigger 当天到今天(含全部市场)中这批报警地址的所有已结算轮次
    let start_day = app.engine.day_of(min_trigger);
    let end_day = app.engine.today();
    let mut scan_dates: Vec<Date> = Vec::new();
    let mut cursor = start_day;
    while cursor <= end_day && scan_dates.len() < 70 {
        scan_dates.push(cursor);
        let Some(next) = shift_date(cursor, 1) else { break };
        cursor = next;
    }

    let mut wallet_rounds: HashMap<String, Vec<ForwardRound>> = HashMap::new();
    for market in &app.markets {
        for &day in &scan_dates {
            let Ok(info) = market.engine.day_info(day) else { continue };
            if info.settled == 0 {
                continue;
            }
            let Ok(found) = market.engine.address_days(day, &unique_addrs) else { continue };
            for (addr, rows) in found {
                let k = addr.to_ascii_lowercase();
                let list = wallet_rounds.entry(k).or_default();
                for row in rows {
                    if row.len() <= 1 + f::SELL_SHARES_B {
                        continue;
                    }
                    let start = row[0];
                    if start < min_trigger {
                        continue;
                    }
                    let vals = &row[1..];
                    let pnl = vals[f::PNL];
                    let buy = record_buy(vals);
                    let minted = (vals[f::SELL_SHARES_A] - vals[f::BUY_SHARES_A])
                        .max(vals[f::SELL_SHARES_B] - vals[f::BUY_SHARES_B])
                        .max(0);
                    list.push(ForwardRound { start, pnl, invested: buy + minted, is_win: pnl > 0 });
                }
            }
        }
    }
    for list in wallet_rounds.values_mut() {
        list.sort_unstable_by_key(|r| r.start);
    }

    let names_map = app.names(&unique_addrs).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();

    // 预留最后一轮的结算缓冲时长(按当前市场最大周期，限制在 5~15 分钟 + 60s 结算入库余量)，
    // 防止在 cutoff 刚过 10 秒、最后一轮尚未结算时就提前标为 completed。
    let settle_grace = app
        .markets
        .iter()
        .map(|m| m.engine.interval)
        .max()
        .unwrap_or(300)
        .clamp(300, 900)
        + 60;

    let mut overall: [HorizonRollup; 4] = Default::default();
    let mut by_level: BTreeMap<i64, (usize, [HorizonRollup; 4])> = BTreeMap::new();
    let mut by_rule: BTreeMap<String, (usize, [HorizonRollup; 4])> = BTreeMap::new();
    let mut rows: Vec<Value> = Vec::with_capacity(alerts.len().min(row_limit));

    for (idx, a) in alerts.iter().enumerate() {
        let k = a.address.to_ascii_lowercase();
        let rounds = wallet_rounds.get(&k).map(Vec::as_slice).unwrap_or(&[]);
        let start_idx = rounds.partition_point(|r| r.start < a.triggered_at);
        let forward = &rounds[start_idx..];

        let mut h_map = serde_json::Map::new();
        let rule_list = split_alert_rules(&a.rules);
        by_level.entry(a.level).or_default().0 += 1;
        for rule_name in &rule_list {
            by_rule.entry(rule_name.clone()).or_default().0 += 1;
        }

        for (h_idx, &(h_label, h_secs)) in HORIZONS.iter().enumerate() {
            let cutoff = a.triggered_at + h_secs;
            let pending = now < cutoff + settle_grace;
            let (mut r_cnt, mut w_cnt, mut pnl_sum, mut inv_sum) = (0usize, 0usize, 0i64, 0i64);
            for fr in forward {
                if fr.start >= cutoff {
                    break;
                }
                r_cnt += 1;
                if fr.is_win {
                    w_cnt += 1;
                }
                pnl_sum += fr.pnl;
                inv_sum += fr.invested;
            }
            let roi = (inv_sum > 0).then(|| pnl_sum as f64 / inv_sum as f64);
            overall[h_idx].record(pending, r_cnt, pnl_sum);
            by_level.entry(a.level).or_default().1[h_idx].record(pending, r_cnt, pnl_sum);
            for rule_name in &rule_list {
                by_rule.entry(rule_name.clone()).or_default().1[h_idx].record(pending, r_cnt, pnl_sum);
            }
            if idx < row_limit {
                h_map.insert(
                    h_label.to_string(),
                    json!({
                        "pending": pending,
                        "rounds": r_cnt,
                        "wins": w_cnt,
                        "pnl": pnl_sum,
                        "invested": inv_sum,
                        "roi": roi,
                    }),
                );
            }
        }

        if idx < row_limit {
            rows.push(json!({
                "id": a.id,
                "address": a.address,
                "name": names_map.get(&k).cloned(),
                "remark": remarks_map.get(&k).cloned(),
                "watched": watch_set.contains(&k),
                "level": a.level,
                "rules": a.rules,
                "strategy": a.strategy,
                "triggeredAt": a.triggered_at,
                "windowPnl": a.window_pnl,
                "windowRoi": a.roi,
                "tgSent": a.tg_sent,
                "horizons": Value::Object(h_map),
            }));
        }
    }

    let level_rows: Vec<Value> = by_level
        .into_iter()
        .map(|(lv, (cnt, hr))| {
            json!({
                "level": lv,
                "alerts": cnt,
                "h1": hr[0].to_json(),
                "h6": hr[1].to_json(),
                "h24": hr[2].to_json(),
                "d7": hr[3].to_json(),
            })
        })
        .collect();

    let mut rule_rows: Vec<(usize, Value)> = by_rule
        .into_iter()
        .map(|(name, (cnt, hr))| {
            (
                cnt,
                json!({
                    "rule": name,
                    "alerts": cnt,
                    "h1": hr[0].to_json(),
                    "h6": hr[1].to_json(),
                    "h24": hr[2].to_json(),
                    "d7": hr[3].to_json(),
                }),
            )
        })
        .collect();
    rule_rows.sort_unstable_by_key(|a| Reverse(a.0));

    Ok(json!({
        "days": days,
        "now": now,
        "totalAlerts": total_alerts,
        "shownAlerts": rows.len(),
        "uniqueWallets": unique_addrs.len(),
        "summary": {
            "1h": overall[0].to_json(),
            "6h": overall[1].to_json(),
            "24h": overall[2].to_json(),
            "7d": overall[3].to_json(),
        },
        "byLevel": level_rows,
        "byRule": rule_rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "rows": rows,
        "note": "严格前向口径：只统计报警触发时刻之后新开盘并已结算的轮次(start >= triggeredAt)，并预留最后一轮结算缓冲期；未走完的窗口标为进行中且不计入胜率分母。",
    }))
}

// --------------------------------------------------------------------------- //
// 阶段 4: 批量钱包集群发现 (最多 50 钱包 N×N + 链上资金共源/归集/同步充提关联)
// --------------------------------------------------------------------------- //

/// 单次集群扫描最多支持多少个钱包
pub const MAX_CLUSTER_WALLETS: usize = 50;
/// 外部充提时间同步判定阈值(秒): 5 分钟内同向充提视为同步(如 QQGE 与 79063945 的 13s~98s 同步提现)
const FUNDING_SYNC_WINDOW_SEC: i64 = 300;
/// 触发 `fetchFunding=true` 时单次请求最多外网刷新多少个未缓存钱包(避免速率限制)
const MAX_FUNDING_REFRESH_PER_CALL: usize = 12;

#[derive(Clone, Debug)]
struct FundingEvent {
    direction: String, // "in" | "out"
    peer: String,      // lowercase 0x...
    amount_usd: f64,
    time: i64,
    is_exchange_hot: bool,
}

#[derive(Clone)]
struct ClusterRound {
    side: Option<usize>,
    t_first: i64,
    t_last: i64,
    buy_usd: i64,
}

#[derive(Default)]
struct ClusterWallet {
    spelling: String,
    pnl: i64,
    volume: i64,
    rounds: BTreeMap<i64, ClusterRound>,
    hours: [usize; 24],
    counterparties: HashSet<String>,
    funding_status: String,
    funding_error: String,
    funding_events: Vec<FundingEvent>,
    first_trade_ms: Option<i64>,
}

struct PairEdge {
    a_idx: usize,
    b_idx: usize,
    score: u32,
    confidence: &'static str,
    confidence_label: &'static str,
    tags: Vec<&'static str>,
    overlap: usize,
    jaccard: f64,
    same_side: usize,
    dir_overlap: usize,
    sync15: usize,
    sync_last15: usize,
    sync_both15: usize,
    adjacent_switches: usize,
    hour_cosine: f64,
    median_size_ratio: Option<f64>,
    iqr_size_ratio: Option<f64>,
    shared_counterparties: usize,
    // 链上资金关联证据
    direct_transfers: Vec<Value>,
    shared_in_peers: Vec<String>,
    shared_out_peers: Vec<String>,
    synced_funding_gaps: Vec<i64>,
    creation_gap_hours: Option<f64>,
}

fn parse_funding_events(rec: &crate::cache::WalletFundingRecord) -> Vec<FundingEvent> {
    let mut out = Vec::new();
    let Some(arr) = rec.flows.as_array() else { return out };
    for item in arr {
        let Some(dir) = item.get("direction").and_then(Value::as_str) else { continue };
        // 主口径为 anomaly.rs(Etherscan V2) 写入的 counterparty / amountUsdt / timestamp，同时兼容旧字段名
        let Some(peer) = item
            .get("counterparty")
            .or_else(|| item.get("peer"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let peer_low = peer.trim().to_ascii_lowercase();
        if peer_low.is_empty() {
            continue;
        }
        let amount_usd = item
            .get("amountUsdt")
            .or_else(|| item.get("amountUsd"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let time = item
            .get("timestamp")
            .or_else(|| item.get("time"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let is_cex = item.get("isExchangeHot").and_then(Value::as_bool).unwrap_or(false)
            || super::anomaly::known_cex_hot_wallet(&peer_low).is_some();
        out.push(FundingEvent {
            direction: dir.to_string(),
            peer: peer_low,
            amount_usd,
            time,
            is_exchange_hot: is_cex,
        });
    }
    out
}

fn quantiles_f64(mut vals: Vec<f64>) -> Option<(f64, f64)> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let pick = |p: f64| -> f64 {
        let idx = ((vals.len() - 1) as f64 * p).round() as usize;
        vals[idx]
    };
    let med = pick(0.5);
    let iqr = pick(0.75) - pick(0.25);
    Some((med, iqr))
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        parent[rb] = ra;
    }
}

/// 批量钱包集群发现 (`POST /api/clusters`):
/// 支持传入最多 50 个自定义地址, 或按 `seed` 自动选种(`top` / `watchlist` / `predators` / `anomalies`),
/// 在一次 N×N 扫描里融合行为同步、轮换、仓位倍数、同对手方与 Etherscan V2 链上资金关联(直转/共源/归集/充提时间同步)。
pub fn clusters(app: &App, body: &Value) -> Out<Value> {
    let Some(obj) = body.as_object() else {
        return Err(Fail::bad("请求体应当是一个 JSON 对象"));
    };
    let series_raw = obj.get("series").and_then(Value::as_str).unwrap_or("");
    let market = app.market(series_raw)?;
    let end = match obj.get("end").and_then(Value::as_str).unwrap_or("") {
        "" => market.engine.today(),
        text => super::parse_iso_day(text)?,
    };
    let days = obj
        .get("days")
        .and_then(Value::as_u64)
        .map(|d| d.clamp(1, 30) as usize)
        .unwrap_or(14);
    let fetch_funding = obj.get("fetchFunding").and_then(Value::as_bool).unwrap_or(false);
    let seed = obj.get("seed").and_then(Value::as_str).unwrap_or("top").trim().to_ascii_lowercase();
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }

    // 1. 解析目标钱包集合(自定义最多 50 个, 否则按 seed 自动选种)
    let mut target_list: Vec<String> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    fn push_addr(list: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str, cap: usize) -> bool {
        if list.len() >= cap {
            return false;
        }
        let t = raw.trim();
        if !is_address(t) {
            return false;
        }
        let low = t.to_ascii_lowercase();
        if seen.insert(low) {
            list.push(t.to_string());
            true
        } else {
            false
        }
    }

    let seed_used: String;
    match obj.get("addresses") {
        None | Some(Value::Null) => {
            seed_used = seed.clone();
        }
        Some(Value::Array(arr)) => {
            if !arr.is_empty() {
                if arr.len() > MAX_CLUSTER_WALLETS {
                    return Err(Fail::bad(format!("单次集群分析最多支持 {MAX_CLUSTER_WALLETS} 个钱包")));
                }
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return Err(Fail::bad("addresses 里的每一项都应当是字符串"));
                    };
                    if !s.trim().is_empty() && !is_address(s.trim()) {
                        return Err(Fail::bad(format!("无效的钱包地址: {}", s.trim())));
                    }
                    push_addr(&mut target_list, &mut seen_keys, s, MAX_CLUSTER_WALLETS);
                }
                seed_used = "custom".to_string();
            } else {
                seed_used = seed.clone();
            }
        }
        Some(_) => {
            return Err(Fail::bad("addresses 应当是钱包地址数组"));
        }
    }

    if target_list.is_empty() {
        match seed_used.as_str() {
            "custom" => {}
            "watchlist" => {
                for a in app.watchlist.addresses() {
                    if target_list.len() >= MAX_CLUSTER_WALLETS {
                        break;
                    }
                    push_addr(&mut target_list, &mut seen_keys, &a, MAX_CLUSTER_WALLETS);
                }
            }
            "anomalies" => {
                if let Ok(alerts) = app.engine.cache.list_anomaly_alerts(None, 200) {
                    for a in alerts {
                        if target_list.len() >= 30 {
                            break;
                        }
                        push_addr(&mut target_list, &mut seen_keys, &a.address, 30);
                    }
                }
            }
            "predators" => {
                if let Some(my_addr) = app.research.config().my_addresses.first() {
                    if let Ok(pred_val) = predators(app, market, Some(my_addr), end, days, false, 30) {
                        if let Some(rows) = pred_val.get("rows").and_then(Value::as_array) {
                            for r in rows {
                                if target_list.len() >= 30 {
                                    break;
                                }
                                if r.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0) > 0 {
                                    if let Some(addr) = r.get("address").and_then(Value::as_str) {
                                        push_addr(&mut target_list, &mut seen_keys, addr, 30);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                // 默认 "top": 取该市场近 days 天盈利前 30 名(至少参与 3 轮)
                let mut totals: HashMap<String, (String, i64, i64)> = HashMap::new();
                for &day in &dates {
                    if let Ok(Some(found)) = market.engine.day_people(day, true) {
                        for row in found.rows.iter() {
                            let k = row.address.to_ascii_lowercase();
                            let e = totals.entry(k).or_insert_with(|| (row.address.clone(), 0, 0));
                            e.1 += row.pnl;
                            e.2 += row.rounds;
                        }
                    }
                }
                let mut ranked: Vec<(String, i64)> = totals
                    .into_values()
                    .filter(|(_, pnl, r)| *r >= 3 && *pnl > 0)
                    .map(|(addr, pnl, _)| (addr, pnl))
                    .collect();
                ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (addr, _) in ranked.into_iter().take(30) {
                    push_addr(&mut target_list, &mut seen_keys, &addr, 30);
                }
            }
        }
    }

    let keys: Vec<String> = target_list.iter().map(|a| a.to_ascii_lowercase()).collect();
    if keys.len() < 2 {
        return Ok(json!({
            "series": market.series(),
            "marketLabel": market_label(market.series(), market.engine.interval),
            "start": dates.first().map(|d| d.to_string()),
            "end": end.to_string(),
            "days": days,
            "seed": seed_used,
            "scannedWallets": keys.len(),
            "clusters": [],
            "pairs": [],
            "fundingCoverage": { "cached": 0, "ok": 0, "error": 0, "refreshed": 0, "hasApiKey": app.anomaly.has_etherscan_key() },
            "note": "至少需要 2 个钱包才能进行 N×N 集群关联扫描。",
        }));
    }

    // 2. 一次性载入全部钱包的逐轮行为数据、首次交易时间、本地已缓存对手方、以及链上外部充提记录
    let mut wallets: Vec<ClusterWallet> = target_list
        .iter()
        .map(|s| ClusterWallet { spelling: s.clone(), ..Default::default() })
        .collect();
    let key_to_idx: HashMap<String, usize> = keys.iter().enumerate().map(|(i, k)| (k.clone(), i)).collect();

    for &day in &dates {
        if market.engine.day_info(day)?.settled == 0 {
            continue;
        }
        let found = market.engine.address_days(day, &keys)?;
        for (addr, rows) in found {
            let Some(&idx) = key_to_idx.get(&addr.to_ascii_lowercase()) else { continue };
            let w = &mut wallets[idx];
            for row in rows {
                if row.len() <= 1 + f::T_LAST {
                    continue;
                }
                let start = row[0];
                let vals = &row[1..];
                w.pnl += vals[f::PNL];
                w.volume += record_volume(vals);
                let hr = market.engine.zone.hour_of(start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
                w.hours[hr] += 1;
                w.rounds.insert(
                    start,
                    ClusterRound {
                        side: net_exposure_side_lite(vals),
                        t_first: vals[f::T_FIRST],
                        t_last: vals[f::T_LAST],
                        buy_usd: record_buy(vals),
                    },
                );
            }
        }
    }

    // 读取本地已缓存对手方(零外网请求)
    for (idx, k) in keys.iter().enumerate() {
        let starts: Vec<i64> = wallets[idx].rounds.keys().copied().collect();
        if starts.is_empty() {
            continue;
        }
        if let Ok(pmap) = market.engine.cache.get_pairs(market.series(), k, &starts) {
            for (_, (ok, peers, _)) in pmap {
                if !ok {
                    continue;
                }
                for peer in peers.keys() {
                    let pl = peer.to_ascii_lowercase();
                    if pl != *k {
                        wallets[idx].counterparties.insert(pl);
                    }
                }
            }
        }
    }

    // 读取本地首次交易时间(用于判断建号时间接近)
    let first_trades = app.engine.cache.get_first_trades_batch(&keys).unwrap_or_default();
    for (idx, k) in keys.iter().enumerate() {
        wallets[idx].first_trade_ms = first_trades.get(k).copied();
    }

    // 读取链上外部充提记录(Phase 1 wallet_funding 表); 仅在线模式且配置了 Etherscan Key 时按需刷新，不浪费配额于冷却内失败缓存
    let now_s = app.engine.now() as i64;
    let mut funding_map = app.engine.cache.load_wallet_funding_batch(&keys).unwrap_or_default();
    let mut refreshed_funding = 0usize;
    if fetch_funding && app.api.is_some() && app.anomaly.has_etherscan_key() {
        for k in &keys {
            if refreshed_funding >= MAX_FUNDING_REFRESH_PER_CALL {
                break;
            }
            let (rec, did_net) = app.anomaly.fetch_funding_if_needed(k, &[], now_s);
            if did_net {
                funding_map.insert(k.clone(), rec);
                refreshed_funding += 1;
            }
        }
    }

    let mut funding_ok = 0usize;
    let mut funding_err = 0usize;
    // 统计每个外部资金对手地址在当前批次中被多少个钱包碰到(用于过滤超高频公共池噪声)
    let mut ext_peer_wallet_count: HashMap<String, usize> = HashMap::new();
    for (idx, k) in keys.iter().enumerate() {
        if let Some(rec) = funding_map.get(k) {
            wallets[idx].funding_status = rec.status.clone();
            wallets[idx].funding_error = rec.error.clone();
            if rec.status == "ok" || rec.status == "partial" {
                funding_ok += 1;
            } else if rec.status == "error" {
                funding_err += 1;
            }
            let evs = parse_funding_events(rec);
            let mut uniq_peers: HashSet<String> = HashSet::new();
            for ev in &evs {
                uniq_peers.insert(ev.peer.clone());
            }
            for p_addr in uniq_peers {
                *ext_peer_wallet_count.entry(p_addr).or_insert(0) += 1;
            }
            wallets[idx].funding_events = evs;
        }
    }

    // 3. N×N 全对关联矩阵分析
    let interval = market.engine.interval.max(1);
    let n = wallets.len();
    let mut edges: Vec<PairEdge> = Vec::new();
    for i in 0..n {
        for j in (i + 1)..n {
            let wa = &wallets[i];
            let wb = &wallets[j];
            let ka = &keys[i];
            let kb = &keys[j];

            // --- A. 行为维度 ---
            let (mut overlap, mut dir_overlap, mut same_side, mut sync15, mut sync_last15, mut sync_both15) = (0, 0, 0, 0, 0, 0);
            let mut size_ratios: Vec<f64> = Vec::new();
            let mut log_ratios: Vec<f64> = Vec::new();
            for (&st, ra) in &wa.rounds {
                if let Some(rb) = wb.rounds.get(&st) {
                    overlap += 1;
                    if let (Some(sa), Some(sb)) = (ra.side, rb.side) {
                        dir_overlap += 1;
                        if sa == sb {
                            same_side += 1;
                        }
                    }
                    let c_first = (ra.t_first - rb.t_first).abs() <= 15;
                    let c_last = (ra.t_last - rb.t_last).abs() <= 15;
                    if c_first {
                        sync15 += 1;
                    }
                    if c_last {
                        sync_last15 += 1;
                    }
                    if c_first && c_last {
                        sync_both15 += 1;
                    }
                    if ra.buy_usd > 0 && rb.buy_usd > 0 {
                        let ratio = rb.buy_usd as f64 / ra.buy_usd as f64;
                        size_ratios.push(ratio);
                        log_ratios.push(ratio.ln());
                    }
                }
            }
            let union_cnt = wa.rounds.len() + wb.rounds.len() - overlap;
            let jaccard = if union_cnt > 0 { overlap as f64 / union_cnt as f64 } else { 0.0 };
            let same_rate = if dir_overlap > 0 { same_side as f64 / dir_overlap as f64 } else { 0.0 };
            let sync15_rate = if overlap > 0 { sync15 as f64 / overlap as f64 } else { 0.0 };
            let sync_both_rate = if overlap > 0 { sync_both15 as f64 / overlap as f64 } else { 0.0 };
            let size_ratio_samples = size_ratios.len();
            // 尺度无关且顺序对称的对数 IQR（iqr(ln(rb/ra)) == iqr(ln(ra/rb)) <= 0.22 约等于 ±11% 稳定比例）
            let med_ratio = quantiles_f64(size_ratios).map(|(m, _)| (m * 100.0).round() / 100.0);
            let rel_iqr = quantiles_f64(log_ratios).map(|(_, liqr)| (liqr * 1000.0).round() / 1000.0);

            let mut adj_switches = 0usize;
            if overlap <= 2 && wa.rounds.len() >= 3 && wb.rounds.len() >= 3 {
                for &st in wa.rounds.keys() {
                    if wb.rounds.contains_key(&st) {
                        continue;
                    }
                    if wb.rounds.contains_key(&(st + interval)) && !wa.rounds.contains_key(&(st + interval)) {
                        adj_switches += 1;
                    }
                    if wb.rounds.contains_key(&(st - interval)) && !wa.rounds.contains_key(&(st - interval)) {
                        adj_switches += 1;
                    }
                }
            }
            let h_cos = cosine_24(&wa.hours, &wb.hours);
            let shared_cp = if !wa.counterparties.is_empty() && !wb.counterparties.is_empty() {
                wa.counterparties.intersection(&wb.counterparties).count()
            } else {
                0
            };

            // --- B. 链上资金维度 ---
            let mut direct_transfers: Vec<Value> = Vec::new();
            for ev in &wa.funding_events {
                if ev.peer == *kb {
                    direct_transfers.push(json!({
                        "from": if ev.direction == "out" { wa.spelling.as_str() } else { wb.spelling.as_str() },
                        "to": if ev.direction == "out" { wb.spelling.as_str() } else { wa.spelling.as_str() },
                        "amountUsd": (ev.amount_usd * 100.0).round() / 100.0,
                        "time": ev.time,
                    }));
                }
            }
            // 仅当 A 没记到时查 B 侧, 避免双向重复计同一笔直转
            if direct_transfers.is_empty() {
                for ev in &wb.funding_events {
                    if ev.peer == *ka {
                        direct_transfers.push(json!({
                            "from": if ev.direction == "out" { wb.spelling.as_str() } else { wa.spelling.as_str() },
                            "to": if ev.direction == "out" { wa.spelling.as_str() } else { wb.spelling.as_str() },
                            "amountUsd": (ev.amount_usd * 100.0).round() / 100.0,
                            "time": ev.time,
                        }));
                    }
                }
            }

            let is_private_peer = |ev: &FundingEvent| -> bool {
                !ev.is_exchange_hot
                    && ev.peer != *ka
                    && ev.peer != *kb
                    && ext_peer_wallet_count.get(&ev.peer).copied().unwrap_or(0) <= 10
            };
            let in_a: HashSet<&str> = wa.funding_events.iter().filter(|e| e.direction == "in" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let in_b: HashSet<&str> = wb.funding_events.iter().filter(|e| e.direction == "in" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let shared_in: Vec<String> = in_a.intersection(&in_b).map(|s| (*s).to_string()).collect();

            let out_a: HashSet<&str> = wa.funding_events.iter().filter(|e| e.direction == "out" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let out_b: HashSet<&str> = wb.funding_events.iter().filter(|e| e.direction == "out" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let shared_out: Vec<String> = out_a.intersection(&out_b).map(|s| (*s).to_string()).collect();

            // 充提时间同步匹配(同方向且时间差 <= 300s, 一对一贪心去重, 精确复刻 QQGE/79063945 13~98s 同步提现特征!)
            let mut synced_gaps: Vec<i64> = Vec::new();
            let mut used_b: HashSet<usize> = HashSet::new();
            for ea in &wa.funding_events {
                if ea.time <= 0 {
                    continue;
                }
                let mut best_match: Option<(usize, i64)> = None;
                for (bi, eb) in wb.funding_events.iter().enumerate() {
                    if used_b.contains(&bi) || eb.time <= 0 || ea.direction != eb.direction {
                        continue;
                    }
                    let dt = (ea.time - eb.time).abs();
                    if dt <= FUNDING_SYNC_WINDOW_SEC && best_match.is_none_or(|(_, prev)| dt < prev) {
                        best_match = Some((bi, dt));
                    }
                }
                if let Some((bi, dt)) = best_match {
                    used_b.insert(bi);
                    synced_gaps.push(dt);
                }
            }
            synced_gaps.sort_unstable();

            // 建号/首次交易时间接近(<= 24h)
            let creation_gap_hours = match (wa.first_trade_ms, wb.first_trade_ms) {
                (Some(fa), Some(fb)) => Some((fa - fb).abs() as f64 / 3_600_000.0),
                _ => None,
            };

            // --- C. 透明可解释的综合打分(0..100)与证据标签 ---
            let mut score: u32 = 0;
            let mut tags: Vec<&'static str> = Vec::new();
            if !direct_transfers.is_empty() {
                score += 48;
                tags.push("资金直转");
            }
            if !shared_in.is_empty() {
                score += if shared_in.len() >= 2 { 45 } else { 35 };
                tags.push("共用私人入金源");
            }
            if !shared_out.is_empty() {
                score += if shared_out.len() >= 2 { 45 } else { 35 };
                tags.push("共用私人归集");
            }
            if synced_gaps.len() >= 3 {
                score += 42;
                tags.push("充提时间同步");
            } else if synced_gaps.len() == 2 {
                score += 32;
                tags.push("充提时间同步");
            } else if synced_gaps.len() == 1 && synced_gaps[0] <= 120 {
                score += 18;
                tags.push("充提时间同步");
            }
            if creation_gap_hours.is_some_and(|h| h <= 24.0) {
                score += 10;
                tags.push("建号时间接近");
            }
            if overlap >= 3 && sync_both_rate >= 0.50 && (dir_overlap == 0 || same_rate >= 0.70) {
                score += 36;
                tags.push("首尾双同步");
            } else if overlap >= 3 && sync15_rate >= 0.55 && (dir_overlap == 0 || same_rate >= 0.70) {
                score += 28;
                tags.push("首笔同步");
            }
            if overlap >= 5 && jaccard >= 0.50 && (dir_overlap == 0 || same_rate >= 0.70) {
                score += 16;
                tags.push("场次高度重合");
            }
            if size_ratio_samples >= 4
                && med_ratio.is_some_and(|m| m > 0.0)
                && rel_iqr.is_some_and(|liqr| liqr <= 0.22)
                && (dir_overlap == 0 || same_rate >= 0.70)
            {
                score += 14;
                tags.push("固定仓位倍数");
            }
            let iqr_ratio = rel_iqr;
            if adj_switches >= 4 && h_cos >= 0.72 {
                score += 38;
                tags.push("相邻场次轮换");
            }
            if shared_cp >= 2 {
                score += 8;
                tags.push("共同对手方");
            }

            let score = score.min(100);
            if score < 38 {
                continue;
            }
            let (confidence, confidence_label) = if score >= 70 {
                ("very_high", "极高置信度")
            } else if score >= 52 {
                ("high", "高置信度")
            } else {
                ("medium", "中置信度")
            };

            edges.push(PairEdge {
                a_idx: i,
                b_idx: j,
                score,
                confidence,
                confidence_label,
                tags,
                overlap,
                jaccard,
                same_side,
                dir_overlap,
                sync15,
                sync_last15,
                sync_both15,
                adjacent_switches: adj_switches,
                hour_cosine: h_cos,
                median_size_ratio: med_ratio,
                iqr_size_ratio: iqr_ratio,
                shared_counterparties: shared_cp,
                direct_transfers,
                shared_in_peers: shared_in,
                shared_out_peers: shared_out,
                synced_funding_gaps: synced_gaps,
                creation_gap_hours,
            });
        }
    }
    edges.sort_unstable_by(|a, b| b.score.cmp(&a.score).then_with(|| b.overlap.cmp(&a.overlap)));

    // 4. 并查集(Union-Find)归并为连通分量集群
    let mut parent: Vec<usize> = (0..n).collect();
    for e in &edges {
        uf_union(&mut parent, e.a_idx, e.b_idx);
    }
    let mut comp_members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let root = uf_find(&mut parent, i);
        comp_members.entry(root).or_default().push(i);
    }

    let names_map = app.names(&keys).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();

    let edge_to_json = |e: &PairEdge| -> Value {
        let wa = &wallets[e.a_idx];
        let wb = &wallets[e.b_idx];
        let ka = &keys[e.a_idx];
        let kb = &keys[e.b_idx];
        json!({
            "a": wa.spelling,
            "aName": remarks_map.get(ka).or_else(|| names_map.get(ka)).cloned(),
            "b": wb.spelling,
            "bName": remarks_map.get(kb).or_else(|| names_map.get(kb)).cloned(),
            "score": e.score,
            "confidence": e.confidence,
            "confidenceLabel": e.confidence_label,
            "tags": e.tags,
            "overlap": e.overlap,
            "jaccard": (e.jaccard * 1000.0).round() / 1000.0,
            "sameSide": e.same_side,
            "dirOverlap": e.dir_overlap,
            "sync15": e.sync15,
            "syncLast15": e.sync_last15,
            "syncBoth15": e.sync_both15,
            "adjacentSwitches": e.adjacent_switches,
            "hourCosine": (e.hour_cosine * 1000.0).round() / 1000.0,
            "medianSizeRatio": e.median_size_ratio,
            "iqrSizeRatio": e.iqr_size_ratio,
            "sharedCounterparties": e.shared_counterparties,
            "funding": {
                "directTransfers": e.direct_transfers,
                "sharedInPeers": e.shared_in_peers,
                "sharedOutPeers": e.shared_out_peers,
                "syncedGapsSec": e.synced_funding_gaps,
                "creationGapHours": e.creation_gap_hours.map(|h| (h * 10.0).round() / 10.0),
            }
        })
    };

    struct ClusterOut {
        max_score: u32,
        member_count: usize,
        combined_pnl: i64,
        val: Value,
    }
    let mut cluster_list: Vec<ClusterOut> = Vec::new();
    for (root, mut members) in comp_members {
        if members.len() < 2 {
            continue;
        }
        members.sort_unstable_by(|&a, &b| wallets[b].pnl.cmp(&wallets[a].pnl));
        let comp_edges: Vec<&PairEdge> = edges.iter().filter(|e| uf_find(&mut parent, e.a_idx) == root).collect();
        let max_score = comp_edges.iter().map(|e| e.score).max().unwrap_or(0);
        let avg_score = if comp_edges.is_empty() {
            0
        } else {
            comp_edges.iter().map(|e| e.score as usize).sum::<usize>() / comp_edges.len()
        };
        let (conf, conf_label) = if max_score >= 70 {
            ("very_high", "极高置信度")
        } else if max_score >= 52 {
            ("high", "高置信度")
        } else {
            ("medium", "中置信度")
        };

        let mut combined_pnl = 0i64;
        let mut combined_vol = 0i64;
        let mut combined_rounds = 0usize;
        let mut member_vals: Vec<Value> = Vec::with_capacity(members.len());
        for &m_idx in &members {
            let w = &wallets[m_idx];
            let k = &keys[m_idx];
            combined_pnl += w.pnl;
            combined_vol += w.volume;
            combined_rounds += w.rounds.len();
            member_vals.push(json!({
                "address": w.spelling,
                "name": names_map.get(k).cloned(),
                "remark": remarks_map.get(k).cloned(),
                "watched": watch_set.contains(k),
                "pnl": w.pnl,
                "volume": w.volume,
                "rounds": w.rounds.len(),
                "firstTradeMs": w.first_trade_ms,
                "fundingStatus": w.funding_status,
                "fundingCount": w.funding_events.len(),
            }));
        }

        // 去重汇总证据标签(链上资金证据排最前)
        let mut tag_set: HashSet<&'static str> = HashSet::new();
        let mut evidence_tags: Vec<&'static str> = Vec::new();
        let mut funding_highlights: Vec<String> = Vec::new();
        for e in &comp_edges {
            for &t in &e.tags {
                if tag_set.insert(t) {
                    evidence_tags.push(t);
                }
            }
            if !e.direct_transfers.is_empty() {
                funding_highlights.push(format!("钱包间直接转账 {} 笔", e.direct_transfers.len()));
            }
            if !e.shared_in_peers.is_empty() {
                funding_highlights.push(format!("共用 {} 个私人入金来源", e.shared_in_peers.len()));
            }
            if !e.shared_out_peers.is_empty() {
                funding_highlights.push(format!("共用 {} 个私人归集地址", e.shared_out_peers.len()));
            }
            if !e.synced_funding_gaps.is_empty() {
                let gaps_txt: Vec<String> = e.synced_funding_gaps.iter().take(6).map(|g| format!("{g}s")).collect();
                funding_highlights.push(format!("充提时间同步 {} 次（间隔 {}）", e.synced_funding_gaps.len(), gaps_txt.join(" / ")));
            }
        }
        funding_highlights.sort();
        funding_highlights.dedup();

        let pair_vals: Vec<Value> = comp_edges.iter().map(|e| edge_to_json(e)).collect();
        cluster_list.push(ClusterOut {
            max_score,
            member_count: members.len(),
            combined_pnl,
            val: json!({
                "confidence": conf,
                "confidenceLabel": conf_label,
                "maxScore": max_score,
                "avgScore": avg_score,
                "memberCount": members.len(),
                "edgeCount": comp_edges.len(),
                "combinedPnl": combined_pnl,
                "combinedVolume": combined_vol,
                "combinedRounds": combined_rounds,
                "evidenceTags": evidence_tags,
                "fundingHighlights": funding_highlights,
                "members": member_vals,
                "pairs": pair_vals,
            }),
        });
    }
    cluster_list.sort_unstable_by(|a, b| {
        b.max_score
            .cmp(&a.max_score)
            .then_with(|| b.member_count.cmp(&a.member_count))
            .then_with(|| b.combined_pnl.cmp(&a.combined_pnl))
    });
    let final_clusters: Vec<Value> = cluster_list
        .into_iter()
        .enumerate()
        .map(|(i, mut c)| {
            if let Some(map) = c.val.as_object_mut() {
                map.insert("id".into(), json!(format!("C{}", i + 1)));
            }
            c.val
        })
        .collect();

    let all_pairs_json: Vec<Value> = edges.iter().take(120).map(edge_to_json).collect();
    Ok(json!({
        "series": market.series(),
        "marketLabel": market_label(market.series(), market.engine.interval),
        "start": dates.first().map(|d| d.to_string()),
        "end": end.to_string(),
        "days": days,
        "seed": seed_used,
        "scannedWallets": n,
        "clusterCount": final_clusters.len(),
        "strongEdgeCount": edges.len(),
        "fundingCoverage": {
            "cached": funding_map.len(),
            "ok": funding_ok,
            "error": funding_err,
            "refreshed": refreshed_funding,
            "hasApiKey": app.anomaly.has_etherscan_key(),
        },
        "clusters": final_clusters,
        "pairs": all_pairs_json,
        "note": "链上资金关联已自动排除已知交易所热钱包(Binance/OKX/Bybit 等)与超高频公共池，但仍保留多笔 ≤300 秒紧同步充提作为时间指纹证据。",
    }))
}


