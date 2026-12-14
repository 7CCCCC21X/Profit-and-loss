//! 深度研究分析接口(纯本地 SQLite 计算, 不发外部网络请求):
//! - `cohorts`: 同步下单关联地址识别(同一批轮次、净敞口同方向、入场时刻相近的地址)
//! - `pair_compare`: 指定双钱包(A vs B)逐轮成交时间、方向、作息、仓位与集群特征比对
//! - `correlate`: 同周期跨市场同向联动统计(如 BTC 5m vs ETH/SOL/BNB 5m)
//! - `copy_check`: 基于已录制订单簿(`predict_book.sqlite3`)的 +0s/+2s/+5s/+10s 真实延迟跟单测算

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::analyze::{DEFAULT_MAX_LAG_MS, DEFAULT_MAX_STALE_MS};
use crate::book::{apply_frame, is_key_frame, Book, Outcome};
use crate::cache::decode_stats;
use crate::clock::shift_date;
use crate::rounds::{exposure, f, p, State, PHASES};
use crate::store::Store;

use super::app::{App, Market};
use super::engine::Engine;
use super::{Fail, Out};

/// 关联地址识别最多回看多少轮目标地址的定向成交(控制在毫秒级响应)
const COHORT_MAX_ROUNDS: usize = 120;
/// 至少共同参与这么多轮定向成交才列入疑似关联候选
const COHORT_MIN_OVERLAP: usize = 3;
/// 同方向比例门槛(百分比)
const COHORT_MIN_SAME_PCT: usize = 70;
/// 视为"几乎同时进场"的首笔时间差上限(秒)
const COHORT_CLOSE_SECS: i64 = 15;
/// 最多返回多少个疑似同步关联地址
const COHORT_LIMIT: usize = 20;

/// 延迟跟单测算最多回放多少轮
const COPY_MAX_ROUNDS: usize = 100;
/// 测算的跟单延迟档位(秒)
const COPY_DELAYS: [i64; 4] = [0, 2, 5, 10];
/// 开盘前录制采样默认每 5 秒一帧, 盘前成交额外放宽 6 秒
const COPY_PREOPEN_EXTRA_MS: i64 = 6_000;

/// 按真实净份额敞口判断这一轮的方向: `0 = Up, 1 = Down, None = 对冲持平`。
fn net_exposure_side(values: &[i64]) -> Option<usize> {
    let net = exposure(values);
    if net > 0 {
        Some(0)
    } else if net < 0 {
        Some(1)
    } else {
        None
    }
}

/// 同步下单关联地址识别: 找出在选定日期范围内与 `address` 高度同轮、同方向、相近秒数进场的地址。
pub fn cohorts(engine: &Engine, address: &str, end: Date, count: usize) -> Out<Value> {
    let target = address.to_ascii_lowercase();
    let dates: Vec<Date> = (0..count as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    let mut target_rounds: Vec<(i64, usize, i64)> = Vec::new();
    for &day in &dates {
        if engine.day_info(day)?.settled == 0 {
            continue;
        }
        let mut found = engine.address_days(day, std::slice::from_ref(&target))?;
        if let Some(rows) = found.swap_remove(&target) {
            for row in rows {
                if row.len() < 1 + f::T_FIRST + 1 {
                    continue;
                }
                let start = row[0];
                let values = &row[1..];
                if let Some(side) = net_exposure_side(values) {
                    target_rounds.push((start, side, values[f::T_FIRST]));
                }
            }
        }
    }
    let total_directional = target_rounds.len();
    if target_rounds.len() > COHORT_MAX_ROUNDS {
        let skip = target_rounds.len() - COHORT_MAX_ROUNDS;
        target_rounds.drain(0..skip);
    }
    let scanned = target_rounds.len();
    if scanned < COHORT_MIN_OVERLAP {
        return Ok(json!({
            "address": target,
            "targetRounds": total_directional,
            "scannedRounds": scanned,
            "minOverlap": COHORT_MIN_OVERLAP,
            "rows": [],
        }));
    }

    struct Acc {
        spelling: String,
        overlap: usize,
        same_side: usize,
        close_15s: usize,
        peer_pnl: i64,
        peer_buy: i64,
        gap_sum: i64,
    }
    let by_start: HashMap<i64, (usize, i64)> = target_rounds.iter().map(|&(s, side, first)| (s, (side, first))).collect();
    let starts: Vec<i64> = target_rounds.iter().map(|&(s, _, _)| s).collect();
    let mut peers: HashMap<String, Acc> = HashMap::new();

    for row in engine.cache.raw_rounds_exact(&engine.series, &starts, true)? {
        if row.state != State::Settled.as_str() {
            continue;
        }
        let Some(&(target_side, target_first)) = by_start.get(&row.start) else {
            continue;
        };
        for (addr, values) in decode_stats(row.data.as_deref())? {
            let key = addr.to_ascii_lowercase();
            if key == target {
                continue;
            }
            let Some(side) = net_exposure_side(&values) else {
                continue;
            };
            let same = side == target_side;
            let signed_gap = values[f::T_FIRST] - target_first;
            let acc = peers.entry(key).or_insert_with(|| Acc {
                spelling: addr,
                overlap: 0,
                same_side: 0,
                close_15s: 0,
                peer_pnl: 0,
                peer_buy: 0,
                gap_sum: 0,
            });
            acc.overlap += 1;
            acc.peer_pnl += values[f::PNL];
            acc.peer_buy += values[f::BUY_A] + values[f::BUY_B];
            if same {
                acc.same_side += 1;
                acc.gap_sum += signed_gap;
                if signed_gap.abs() <= COHORT_CLOSE_SECS {
                    acc.close_15s += 1;
                }
            }
        }
    }

    let mut matched: Vec<Acc> = peers
        .into_values()
        .filter(|acc| {
            acc.overlap >= COHORT_MIN_OVERLAP
                && acc.same_side * 100 >= acc.overlap * COHORT_MIN_SAME_PCT
                && acc.close_15s >= 2
                && acc.close_15s * 100 >= acc.same_side * 30
        })
        .collect();
    matched.sort_by_key(|acc| (Reverse(acc.close_15s), Reverse(acc.same_side), Reverse(acc.overlap), Reverse(acc.peer_buy)));
    matched.truncate(COHORT_LIMIT);

    let out_rows: Vec<Value> = matched
        .into_iter()
        .map(|acc| {
            let same_rate = acc.same_side as f64 / acc.overlap as f64;
            let overlap_rate = acc.overlap as f64 / scanned as f64;
            let close_rate = if acc.same_side > 0 { acc.close_15s as f64 / acc.same_side as f64 } else { 0.0 };
            let avg_gap = if acc.same_side > 0 { Some(acc.gap_sum as f64 / acc.same_side as f64) } else { None };
            json!({
                "address": acc.spelling,
                "overlap": acc.overlap,
                "sameSide": acc.same_side,
                "sameRate": same_rate,
                "close15s": acc.close_15s,
                "closeRate": close_rate,
                "overlapRate": overlap_rate,
                "avgGap": avg_gap,
                "peerPnl": acc.peer_pnl,
                "peerBuy": acc.peer_buy,
            })
        })
        .collect();

    Ok(json!({
        "address": target,
        "targetRounds": total_directional,
        "scannedRounds": scanned,
        "minOverlap": COHORT_MIN_OVERLAP,
        "rows": out_rows,
    }))
}

/// 同周期跨市场同向联动统计: 以 `base` 为基准, 计算所有相同轮次时长市场在同期已结算轮次的同向率。
pub fn correlate(app: &App, base: &Market, end: Date, count: usize) -> Out<Value> {
    let dates: Vec<Date> = (0..count as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    let date_strings: Vec<String> = dates.iter().map(Date::to_string).collect();
    let mut first: Option<i64> = None;
    let mut last: Option<i64> = None;
    for &day in &dates {
        let slots = base.engine.slots(day)?;
        if let (Some(&s0), Some(&s1)) = (slots.first(), slots.last()) {
            first = Some(first.map_or(s0, |cur| cur.min(s0)));
            last = Some(last.map_or(s1, |cur| cur.max(s1)));
        }
    }
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(json!({
            "base": { "series": base.engine.series, "label": base.label, "interval": base.engine.interval },
            "days": count,
            "dates": date_strings,
            "baseSettled": 0,
            "markets": [],
        }));
    };

    let base_wins = base.engine.cache.settled_wins_in(&base.engine.series, first, last)?;
    let base_settled = base_wins.len();
    let mut rows: Vec<Value> = Vec::new();
    for peer in &app.markets {
        if peer.engine.series == base.engine.series || peer.engine.interval != base.engine.interval {
            continue;
        }
        let peer_wins = peer.engine.cache.settled_wins_in(&peer.engine.series, first, last)?;
        let (mut overlap, mut same, mut both_up, mut both_down, mut base_up, mut base_down, mut both_tie, mut total_shared) =
            (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        for (&start, &bw) in &base_wins {
            let Some(&pw) = peer_wins.get(&start) else {
                continue;
            };
            total_shared += 1;
            if bw == 2 && pw == 2 {
                both_tie += 1;
            }
            if (bw == 0 || bw == 1) && (pw == 0 || pw == 1) {
                overlap += 1;
                if bw == 0 {
                    base_up += 1;
                    if pw == 0 {
                        both_up += 1;
                        same += 1;
                    }
                } else {
                    base_down += 1;
                    if pw == 1 {
                        both_down += 1;
                        same += 1;
                    }
                }
            }
        }
        if total_shared == 0 {
            continue;
        }
        rows.push(json!({
            "series": peer.engine.series,
            "label": peer.label,
            "shared": total_shared,
            "overlap": overlap,
            "same": same,
            "sameRate": if overlap > 0 { Some(same as f64 / overlap as f64) } else { None },
            "upSync": if base_up > 0 { Some(both_up as f64 / base_up as f64) } else { None },
            "downSync": if base_down > 0 { Some(both_down as f64 / base_down as f64) } else { None },
            "baseUp": base_up,
            "baseDown": base_down,
            "bothTie": both_tie,
        }));
    }
    rows.sort_by(|a, b| {
        let oa = a["overlap"].as_u64().unwrap_or(0);
        let ob = b["overlap"].as_u64().unwrap_or(0);
        let ra = a["sameRate"].as_f64().unwrap_or(-1.0);
        let rb = b["sameRate"].as_f64().unwrap_or(-1.0);
        ob.cmp(&oa).then_with(|| rb.total_cmp(&ra))
    });

    Ok(json!({
        "base": { "series": base.engine.series, "label": base.label, "interval": base.engine.interval },
        "days": count,
        "dates": date_strings,
        "baseSettled": base_settled,
        "markets": rows,
    }))
}

#[derive(Default)]
struct DelayBucket {
    filled: usize,
    wins: usize,
    ties: usize,
    pnl: f64,
    spent: f64,
    slip_sum: f64,
    price_sum: f64,
}

impl DelayBucket {
    fn record(&mut self, fill_cost: f64, net_shares: f64, avg_price: f64, ref_price: f64, outcome: Outcome, win: i64) {
        let payout_unit = match (outcome, win) {
            (_, 2) => 0.5,
            (Outcome::Up, 0) | (Outcome::Down, 1) => 1.0,
            _ => 0.0,
        };
        let pnl = payout_unit * net_shares - fill_cost;
        self.filled += 1;
        if pnl > 0.0 {
            self.wins += 1;
        }
        if win == 2 {
            self.ties += 1;
        }
        self.pnl += pnl;
        self.spent += fill_cost;
        self.price_sum += avg_price;
        self.slip_sum += avg_price - ref_price;
    }

    fn to_json(&self) -> Value {
        json!({
            "filled": self.filled,
            "wins": self.wins,
            "ties": self.ties,
            "winRate": if self.filled > 0 { Some(self.wins as f64 / self.filled as f64) } else { None },
            "pnl": self.pnl,
            "spent": self.spent,
            "roi": if self.spent > 0.0 { Some(self.pnl / self.spent) } else { None },
            "avgPrice": if self.filled > 0 { Some(self.price_sum / self.filled as f64) } else { None },
            "avgSlippage": if self.filled > 0 { Some(self.slip_sum / self.filled as f64) } else { None },
        })
    }
}

/// 结合已录制订单簿(`predict_book.sqlite3`), 模拟在目标地址首笔成交后 +0s/+2s/+5s/+10s 按当时卖盘市价跟单/反买。
pub fn copy_check(
    market: &Market,
    address: &str,
    end: Date,
    count: usize,
    budget: f64,
    window: Option<(i64, i64)>,
) -> Out<Value> {
    let store_path = market.lab.store_path();
    if !store_path.exists() {
        return Ok(json!({
            "available": false,
            "reason": "还没有录制的订单簿数据(启动看板时开启 --record 或 PREDICT_RECORD=1 后可用)",
        }));
    }
    let _slot = market.lab.slot()?;
    let store = Store::open_readonly(&store_path).map_err(|err| Fail::internal(err.to_string()))?;
    let target = address.to_ascii_lowercase();
    let dates: Vec<Date> = if let Some((w_first, w_end)) = window {
        let mut list = Vec::new();
        let d0 = market.engine.day_of(w_first);
        let d1 = market.engine.day_of(w_end.saturating_sub(1).max(w_first));
        let mut cursor = d0;
        while cursor <= d1 {
            list.push(cursor);
            let Some(next) = shift_date(cursor, 1) else {
                break;
            };
            cursor = next;
        }
        list
    } else {
        (0..count as i64).rev().filter_map(|back| shift_date(end, -back)).collect()
    };

    struct Entry {
        start: i64,
        side: usize,
        first: i64,
        avg_price: f64,
    }
    let mut entries: Vec<Entry> = Vec::new();
    for &day in &dates {
        if market.engine.day_info(day)?.settled == 0 {
            continue;
        }
        let mut found = market.engine.address_days(day, std::slice::from_ref(&target))?;
        if let Some(rows) = found.swap_remove(&target) {
            for row in rows {
                if row.len() < 1 + f::T_FIRST + 1 {
                    continue;
                }
                let start = row[0];
                if let Some((w_first, w_end)) = window {
                    if start < w_first || start >= w_end {
                        continue;
                    }
                }
                let values = &row[1..];
                let Some(side) = net_exposure_side(values) else {
                    continue;
                };
                let (buy, shares) = if side == 0 {
                    (values[f::BUY_A], values[f::BUY_SHARES_A])
                } else {
                    (values[f::BUY_B], values[f::BUY_SHARES_B])
                };
                if buy <= 0 || shares <= 0 {
                    continue;
                }
                entries.push(Entry { start, side, first: values[f::T_FIRST], avg_price: buy as f64 / shares as f64 });
            }
        }
    }
    entries.sort_by_key(|e| e.start);
    let total_directional = entries.len();
    if entries.is_empty() {
        return Ok(json!({
            "available": true,
            "budget": budget,
            "totalDirectional": 0,
            "scannedRounds": 0,
            "recordedMatched": 0,
            "delays": [],
        }));
    }

    // 先按全区间对齐已录制轮次(跳过无帧轮次), 再截断到最近 COPY_MAX_ROUNDS 轮回放, 避免丢失已录轮次或误报命中分母
    let first_start = entries.first().map(|e| e.start).unwrap_or(0);
    let last_start = entries.last().map(|e| e.start).unwrap_or(0);
    let stored_list = store
        .rounds(&market.engine.series, first_start, last_start + 1)
        .map_err(|err| Fail::internal(err.to_string()))?;
    let stored_map: HashMap<i64, _> = stored_list
        .into_iter()
        .filter(|r| r.frames != Some(0))
        .map(|r| (r.start, r))
        .collect();

    let mut recorded_entries: Vec<Entry> = entries.into_iter().filter(|e| stored_map.contains_key(&e.start)).collect();
    let total_recorded = recorded_entries.len();
    if recorded_entries.len() > COPY_MAX_ROUNDS {
        let skip = recorded_entries.len() - COPY_MAX_ROUNDS;
        recorded_entries.drain(0..skip);
    }
    let scanned_rounds = recorded_entries.len();
    let matched_starts: Vec<i64> = recorded_entries.iter().map(|e| e.start).collect();
    let wins = market.engine.cache.settled_wins_for(&market.engine.series, &matched_starts)?;

    let mut follow_buckets: [DelayBucket; 4] = Default::default();
    let mut fade_buckets: [DelayBucket; 4] = Default::default();
    let mut matched = 0usize;

    for entry in &recorded_entries {
        let Some(&win) = wins.get(&entry.start) else {
            continue;
        };
        let Some(stored) = stored_map.get(&entry.start) else {
            continue;
        };
        let start_ms = stored.start * 1000;
        let end_ms = stored.end * 1000;
        let targets_ms: [i64; 4] = COPY_DELAYS.map(|d| (entry.start + entry.first + d) * 1000);
        let max_target_ms = targets_ms.iter().copied().filter(|&t| t < end_ms).max();
        let Some(max_target_ms) = max_target_ms else {
            continue;
        };
        let max_stale = if max_target_ms < start_ms {
            DEFAULT_MAX_STALE_MS + COPY_PREOPEN_EXTRA_MS
        } else {
            DEFAULT_MAX_STALE_MS
        };
        let cutoff_ms = (max_target_ms + max_stale).min(end_ms);
        let frames = store
            .frame_rows_until(stored.market_id, cutoff_ms)
            .map_err(|err| Fail::internal(err.to_string()))?;
        if frames.is_empty() {
            continue;
        }
        // 与 Replay::with_max_lag 同口径: 以本轮最小 (recv_ms - upd_ms) 为基线剔除交易所冻住的旧盘口
        let least_lag = frames
            .iter()
            .filter_map(|f| (f.upd_ms > 0).then_some(f.recv_ms - f.upd_ms))
            .min();

        let outcome = if entry.side == 0 { Outcome::Up } else { Outcome::Down };
        let scale = stored.scale();
        let fee_bps = stored.fee_bps;
        let mut evaluated = [false; 4];
        let mut round_follow: [Option<(f64, f64, f64)>; 4] = [None; 4];
        let mut round_fade: [Option<(f64, f64, f64)>; 4] = [None; 4];

        let mut book = Book::default();
        let mut anchored = false;
        let mut broken = false;

        for frame in &frames {
            if !anchored && !is_key_frame(&frame.data) {
                continue;
            }
            anchored = true;
            if apply_frame(&mut book, &frame.data).is_err() {
                broken = true;
                break;
            }
            let cur_ms = frame.recv_ms;
            if cur_ms >= end_ms {
                break;
            }
            // 开盘后来源时间滞后超过 DEFAULT_MAX_LAG_MS 的冻结帧不用于成交评估
            if cur_ms >= start_ms {
                if let (Some(least), true) = (least_lag, frame.upd_ms > 0) {
                    if (cur_ms - frame.upd_ms) - least > DEFAULT_MAX_LAG_MS {
                        continue;
                    }
                }
            }
            // 因果口径(对齐 Replay::first_from): 取目标时刻或之后的第一帧有效盘口, 不向前偷看成交前的旧盘口
            for (i, &t_ms) in targets_ms.iter().enumerate() {
                if !evaluated[i] && t_ms < end_ms && cur_ms >= t_ms {
                    evaluated[i] = true;
                    let allowed = if t_ms < start_ms {
                        DEFAULT_MAX_STALE_MS + COPY_PREOPEN_EXTRA_MS
                    } else {
                        DEFAULT_MAX_STALE_MS
                    };
                    if cur_ms - t_ms <= allowed {
                        let f_fill = book.buy(outcome, scale, budget, None, fee_bps);
                        if !f_fill.is_empty() {
                            round_follow[i] = Some((f_fill.cost, f_fill.net_shares, f_fill.avg_price()));
                        }
                        let r_fill = book.buy(outcome.other(), scale, budget, None, fee_bps);
                        if !r_fill.is_empty() {
                            round_fade[i] = Some((r_fill.cost, r_fill.net_shares, r_fill.avg_price()));
                        }
                    }
                }
            }
            if evaluated.iter().all(|&e| e) {
                break;
            }
        }
        if broken {
            continue;
        }
        matched += 1;
        for i in 0..4 {
            if let Some((cost, net_shares, avg_price)) = round_follow[i] {
                follow_buckets[i].record(cost, net_shares, avg_price, entry.avg_price, outcome, win);
            }
            if let Some((cost, net_shares, avg_price)) = round_fade[i] {
                fade_buckets[i].record(cost, net_shares, avg_price, 1.0 - entry.avg_price, outcome.other(), win);
            }
        }
    }

    let delays: Vec<Value> = COPY_DELAYS
        .iter()
        .enumerate()
        .map(|(i, &delay)| {
            json!({
                "delay": delay,
                "follow": follow_buckets[i].to_json(),
                "fade": fade_buckets[i].to_json(),
            })
        })
        .collect();

    Ok(json!({
        "available": true,
        "budget": budget,
        "totalDirectional": total_directional,
        "totalRecorded": total_recorded,
        "scannedRounds": scanned_rounds,
        "recordedMatched": matched,
        "delays": delays,
    }))
}

/// 双钱包时间对照明细最多返回多少轮(全部统计指标仍覆盖所选区间内的 100% 轮次)
const PAIR_MAX_ROUNDS: usize = 400;

struct WalletRound {
    side: Option<usize>,
    t_first: i64,
    t_last: i64,
    buy_a: i64,
    buy_b: i64,
    vol: i64,
    maker: i64,
    fills: i64,
    pnl: i64,
    phases: [i64; PHASES],
}

impl WalletRound {
    fn from_values(v: &[i64]) -> Option<Self> {
        if v.len() <= f::BUY_P5 {
            return None;
        }
        let buy_a = v[f::BUY_A];
        let buy_b = v[f::BUY_B];
        let vol = buy_a + buy_b + v[f::SELL_A] + v[f::SELL_B];
        let mut phases = [0i64; PHASES];
        for (i, slot) in phases.iter_mut().enumerate() {
            *slot = v[f::BUY_PRE + i];
        }
        Some(Self {
            side: net_exposure_side(v),
            t_first: v[f::T_FIRST],
            t_last: v[f::T_LAST],
            buy_a,
            buy_b,
            vol,
            maker: v[f::MAKER_VOLUME],
            fills: v[f::FILLS],
            pnl: v[f::PNL],
            phases,
        })
    }

    fn buy_total(&self) -> i64 {
        self.buy_a + self.buy_b
    }

    fn to_json(&self) -> Value {
        json!({
            "side": self.side,
            "tFirst": self.t_first,
            "tLast": self.t_last,
            "buy": self.buy_total(),
            "vol": self.vol,
            "maker": self.maker,
            "fills": self.fills,
            "pnl": self.pnl,
        })
    }
}

fn percentile_sorted(sorted: &[f64], p_ratio: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let pos = p_ratio * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    Some(sorted[lo] + (sorted[hi] - sorted[lo]) * frac)
}

fn median_f64(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_by(|x, y| x.total_cmp(y));
    percentile_sorted(&s, 0.5)
}

fn iqr_f64(vals: &[f64]) -> Option<f64> {
    if vals.len() < 4 {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_by(|x, y| x.total_cmp(y));
    let q1 = percentile_sorted(&s, 0.25)?;
    let q3 = percentile_sorted(&s, 0.75)?;
    Some(q3 - q1)
}

fn cosine_sim(a: &[f64], b: &[f64]) -> Option<f64> {
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 0.0 || nb <= 0.0 {
        return None;
    }
    Some((dot / (na.sqrt() * nb.sqrt())).clamp(0.0, 1.0))
}

fn gap_bucket(gap: i64) -> usize {
    if gap <= -30 {
        0
    } else if gap <= -16 {
        1
    } else if gap <= -6 {
        2
    } else if gap <= -1 {
        3
    } else if gap == 0 {
        4
    } else if gap <= 5 {
        5
    } else if gap <= 15 {
        6
    } else if gap <= 29 {
        7
    } else {
        8
    }
}

const GAP_BUCKET_LABELS: [&str; 9] = ["≤-30s", "-30~-15s", "-15~-5s", "-5~-1s", "0s 同秒", "+1~+5s", "+5~+15s", "+15~+30s", "≥+30s"];

/// 指定双钱包(A vs B)集群与成交时间比对: 纯本地 SQLite 计算, 零额外上游 API。
pub fn pair_compare(engine: &Engine, addr_a: &str, addr_b: &str, end: Date, count: usize, window: Option<(i64, i64)>) -> Out<Value> {
    let key_a = addr_a.to_ascii_lowercase();
    let key_b = addr_b.to_ascii_lowercase();
    if key_a == key_b {
        return Err(Fail::bad("请选择两个不同的地址进行对比"));
    }

    let dates: Vec<Date> = (0..count as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    let query_addrs = [key_a.clone(), key_b.clone()];
    let mut map_a: BTreeMap<i64, WalletRound> = BTreeMap::new();
    let mut map_b: BTreeMap<i64, WalletRound> = BTreeMap::new();

    for &day in &dates {
        if engine.day_info(day)?.settled == 0 {
            continue;
        }
        let mut found = engine.address_days(day, &query_addrs)?;
        if let Some(rows) = found.swap_remove(&key_a) {
            for row in rows {
                if row.is_empty() {
                    continue;
                }
                let start = row[0];
                if let Some((from_ts, to_ts)) = window {
                    if start < from_ts || start >= to_ts {
                        continue;
                    }
                }
                if let Some(rec) = WalletRound::from_values(&row[1..]) {
                    map_a.insert(start, rec);
                }
            }
        }
        if let Some(rows) = found.swap_remove(&key_b) {
            for row in rows {
                if row.is_empty() {
                    continue;
                }
                let start = row[0];
                if let Some((from_ts, to_ts)) = window {
                    if start < from_ts || start >= to_ts {
                        continue;
                    }
                }
                if let Some(rec) = WalletRound::from_values(&row[1..]) {
                    map_b.insert(start, rec);
                }
            }
        }
    }

    // 统一时间轴(升序): 合并 A 和 B 参与过的全部已结算轮次
    let mut timeline: BTreeMap<i64, (Option<&WalletRound>, Option<&WalletRound>)> = BTreeMap::new();
    for (&start, rec) in &map_a {
        timeline.entry(start).or_insert((None, None)).0 = Some(rec);
    }
    for (&start, rec) in &map_b {
        timeline.entry(start).or_insert((None, None)).1 = Some(rec);
    }

    let all_starts: Vec<i64> = timeline.keys().copied().collect();
    let overlap_starts: Vec<i64> = timeline.iter().filter_map(|(&s, (a, b))| if a.is_some() && b.is_some() { Some(s) } else { None }).collect();
    let wins = engine.cache.settled_wins_for(&engine.series, &all_starts)?;

    // 顺带窥探本地已有对手方缓存(零外部请求): 看看 A 与 B 是否在重合轮次里发生过直接对手成交
    let mut direct_by_round: HashMap<i64, (i64, i64)> = HashMap::new(); // start -> (fills, usd)
    let mut direct_cached_rounds = 0usize;
    if !overlap_starts.is_empty() {
        let pairs_a = engine.cache.get_pairs(&engine.series, &key_a, &overlap_starts)?;
        for (&start, (_, peers, _)) in &pairs_a {
            direct_cached_rounds += 1;
            if let Some(vals) = peers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&key_b)).map(|(_, v)| v) {
                if vals.len() > p::MAKER_USD {
                    direct_by_round.insert(start, (vals[p::FILLS], vals[p::TAKER_USD] + vals[p::MAKER_USD]));
                }
            }
        }
        let missing: Vec<i64> = overlap_starts.iter().copied().filter(|s| !pairs_a.contains_key(s)).collect();
        if !missing.is_empty() {
            let pairs_b = engine.cache.get_pairs(&engine.series, &key_b, &missing)?;
            for (&start, (_, peers, _)) in &pairs_b {
                direct_cached_rounds += 1;
                if let Some(vals) = peers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&key_a)).map(|(_, v)| v) {
                    if vals.len() > p::MAKER_USD {
                        direct_by_round.insert(start, (vals[p::FILLS], vals[p::TAKER_USD] + vals[p::MAKER_USD]));
                    }
                }
            }
        }
    }

    // 汇总各维度指标(全量统计, 不截断)
    let rounds_a = map_a.len();
    let rounds_b = map_b.len();
    let union_rounds = timeline.len();
    let overlap_rounds = overlap_starts.len();
    let only_a = rounds_a - overlap_rounds;
    let only_b = rounds_b - overlap_rounds;

    let mut same_side = 0usize;
    let mut opp_side = 0usize;
    let mut hedged_overlap = 0usize;
    let mut sync0s = 0usize;
    let mut sync3s = 0usize;
    let mut sync5s = 0usize;
    let mut sync15s = 0usize;
    let mut sync30s = 0usize;
    let mut sync_last_15s = 0usize;
    let mut sync5_same = 0usize;
    let mut sync15_same = 0usize;
    let mut sync5_opp = 0usize;
    let mut sync15_opp = 0usize;
    let mut a_first_count = 0usize;
    let mut b_first_count = 0usize;
    let mut tie_time_count = 0usize;

    let mut gaps_all: Vec<f64> = Vec::with_capacity(overlap_rounds);
    let mut abs_gaps_all: Vec<f64> = Vec::with_capacity(overlap_rounds);
    let mut abs_gaps_same: Vec<f64> = Vec::new();
    let mut gaps_same: Vec<f64> = Vec::new();
    let mut abs_gaps_opp: Vec<f64> = Vec::new();
    let mut abs_gaps_last: Vec<f64> = Vec::with_capacity(overlap_rounds);
    let mut size_ratios: Vec<f64> = Vec::new();

    let mut hist_total = [0usize; 9];
    let mut hist_same = [0usize; 9];
    let mut hist_opp = [0usize; 9];
    let mut entry_buckets_a = [0usize; 6];
    let mut entry_buckets_b = [0usize; 6];
    let mut same_a_first = 0usize;
    let mut same_b_first = 0usize;
    let entry_bucket = |sec: i64| -> usize {
        if sec < 0 {
            0
        } else if sec < 15 {
            1
        } else if sec < 30 {
            2
        } else if sec < 60 {
            3
        } else if sec < 120 {
            4
        } else {
            5
        }
    };

    let mut hours_a = [0f64; 24];
    let mut hours_b = [0f64; 24];
    let mut phases_a = [0f64; PHASES];
    let mut phases_b = [0f64; PHASES];
    let mut entries_a: Vec<f64> = Vec::with_capacity(rounds_a);
    let mut entries_b: Vec<f64> = Vec::with_capacity(rounds_b);

    let (mut vol_a, mut maker_a, mut buy_sum_a, mut pnl_a, mut overlap_pnl_a) = (0i64, 0i64, 0i64, 0i64, 0i64);
    let (mut vol_b, mut maker_b, mut buy_sum_b, mut pnl_b, mut overlap_pnl_b) = (0i64, 0i64, 0i64, 0i64, 0i64);

    let mut adjacent_exclusive_pairs = 0usize;
    let mut adjacent_switches = 0usize;
    let mut prev_exclusive: Option<(i64, u8)> = None; // (start, 1 = only_a, 2 = only_b)

    for (&start, &(ra, rb)) in &timeline {
        let hour = engine.zone.hour_of(start * 1_000_000).clamp(0, 23) as usize;
        if let Some(a) = ra {
            hours_a[hour] += 1.0;
            for (i, &v) in a.phases.iter().enumerate() {
                phases_a[i] += v.max(0) as f64;
            }
            entries_a.push(a.t_first as f64);
            entry_buckets_a[entry_bucket(a.t_first)] += 1;
            vol_a += a.vol;
            maker_a += a.maker;
            buy_sum_a += a.buy_total();
            pnl_a += a.pnl;
        }
        if let Some(b) = rb {
            hours_b[hour] += 1.0;
            for (i, &v) in b.phases.iter().enumerate() {
                phases_b[i] += v.max(0) as f64;
            }
            entries_b.push(b.t_first as f64);
            entry_buckets_b[entry_bucket(b.t_first)] += 1;
            vol_b += b.vol;
            maker_b += b.maker;
            buy_sum_b += b.buy_total();
            pnl_b += b.pnl;
        }

        match (ra, rb) {
            (Some(a), Some(b)) => {
                prev_exclusive = None;
                overlap_pnl_a += a.pnl;
                overlap_pnl_b += b.pnl;
                let gf = b.t_first - a.t_first;
                let gl = b.t_last - a.t_last;
                let agf = gf.abs();
                let agl = gl.abs();
                gaps_all.push(gf as f64);
                abs_gaps_all.push(agf as f64);
                abs_gaps_last.push(agl as f64);

                if gf > 0 {
                    a_first_count += 1;
                } else if gf < 0 {
                    b_first_count += 1;
                } else {
                    tie_time_count += 1;
                }
                if agf == 0 {
                    sync0s += 1;
                }
                if agf <= 3 {
                    sync3s += 1;
                }
                if agf <= 5 {
                    sync5s += 1;
                }
                if agf <= 15 {
                    sync15s += 1;
                }
                if agf <= 30 {
                    sync30s += 1;
                }
                if agl <= 15 {
                    sync_last_15s += 1;
                }

                let bi = gap_bucket(gf);
                hist_total[bi] += 1;
                match (a.side, b.side) {
                    (Some(sa), Some(sb)) if sa == sb => {
                        same_side += 1;
                        hist_same[bi] += 1;
                        gaps_same.push(gf as f64);
                        abs_gaps_same.push(agf as f64);
                        if gf > 0 {
                            same_a_first += 1;
                        } else if gf < 0 {
                            same_b_first += 1;
                        }
                        if agf <= 5 {
                            sync5_same += 1;
                        }
                        if agf <= 15 {
                            sync15_same += 1;
                        }
                    }
                    (Some(_), Some(_)) => {
                        opp_side += 1;
                        hist_opp[bi] += 1;
                        abs_gaps_opp.push(agf as f64);
                        if agf <= 5 {
                            sync5_opp += 1;
                        }
                        if agf <= 15 {
                            sync15_opp += 1;
                        }
                    }
                    _ => {
                        hedged_overlap += 1;
                    }
                }
                let ba = a.buy_total();
                let bb = b.buy_total();
                if ba > 0 && bb > 0 {
                    size_ratios.push(bb as f64 / ba as f64);
                }
            }
            (Some(_), None) => {
                if let Some((ps, who)) = prev_exclusive {
                    if start - ps == engine.interval {
                        adjacent_exclusive_pairs += 1;
                        if who == 2 {
                            adjacent_switches += 1;
                        }
                    }
                }
                prev_exclusive = Some((start, 1));
            }
            (None, Some(_)) => {
                if let Some((ps, who)) = prev_exclusive {
                    if start - ps == engine.interval {
                        adjacent_exclusive_pairs += 1;
                        if who == 1 {
                            adjacent_switches += 1;
                        }
                    }
                }
                prev_exclusive = Some((start, 2));
            }
            (None, None) => {}
        }
    }

    let overlap_dir = same_side + opp_side;
    let same_rate = if overlap_dir > 0 { Some(same_side as f64 / overlap_dir as f64) } else { None };
    let opp_rate = if overlap_dir > 0 { Some(opp_side as f64 / overlap_dir as f64) } else { None };
    let min_rounds = rounds_a.min(rounds_b);
    let overlap_rate_min = if min_rounds > 0 { Some(overlap_rounds as f64 / min_rounds as f64) } else { None };
    let jaccard = if union_rounds > 0 { Some(overlap_rounds as f64 / union_rounds as f64) } else { None };
    let avg_gap = if !gaps_all.is_empty() { Some(gaps_all.iter().sum::<f64>() / gaps_all.len() as f64) } else { None };
    let median_gap = median_f64(&gaps_all);
    let iqr_gap = iqr_f64(&gaps_all);
    let median_abs_gap = median_f64(&abs_gaps_all);
    let median_abs_gap_last = median_f64(&abs_gaps_last);
    let hour_cosine = cosine_sim(&hours_a, &hours_b);
    let phase_cosine = cosine_sim(&phases_a, &phases_b);
    let median_entry_a = median_f64(&entries_a);
    let median_entry_b = median_f64(&entries_b);
    let median_size_ratio = median_f64(&size_ratios);
    let iqr_size_ratio = iqr_f64(&size_ratios);
    let maker_share_a = if vol_a > 0 { Some(maker_a as f64 / vol_a as f64) } else { None };
    let maker_share_b = if vol_b > 0 { Some(maker_b as f64 / vol_b as f64) } else { None };
    let avg_buy_a = if rounds_a > 0 { Some(buy_sum_a as f64 / rounds_a as f64) } else { None };
    let avg_buy_b = if rounds_b > 0 { Some(buy_sum_b as f64 / rounds_b as f64) } else { None };

    let direct_rounds = direct_by_round.len();
    let direct_fills: i64 = direct_by_round.values().map(|&(f_cnt, _)| f_cnt).sum();
    let direct_usd: i64 = direct_by_round.values().map(|&(_, usd)| usd).sum();

    // 客观数据驱动的集群特征判定(不凭空下结论, 每条理由均给出确切样本与数值)
    let mut reasons: Vec<String> = Vec::new();
    let (verdict_code, verdict_label, verdict_tone) = if rounds_a < 3 || rounds_b < 3 {
        reasons.push(format!("A 仅参与 {rounds_a} 轮、B 仅参与 {rounds_b} 轮，样本太少不足以判断是否同集群"));
        ("thin", "样本不足", "muted")
    } else if overlap_dir >= 3
        && same_side * 100 >= overlap_dir * 70
        && (sync15_same * 100 >= same_side * 40
            || (sync5_same >= 2 && median_f64(&abs_gaps_same).is_some_and(|m| m <= 8.0)))
    {
        let med_same = median_f64(&gaps_same).unwrap_or(0.0);
        let pct_same = (same_side as f64 / overlap_dir as f64) * 100.0;
        let pct_15 = (sync15_same as f64 / same_side as f64) * 100.0;
        reasons.push(format!(
            "重合定向 {overlap_dir} 轮中 {same_side} 轮同向 ({pct_same:.0}%)，其中 {sync5_same} 轮 ≤5 秒同步、{sync15_same} 轮 ≤15 秒同步 ({pct_15:.0}%)"
        ));
        let b_trails_a = med_same > 2.0 || (med_same > 0.0 && same_a_first >= 3 && same_a_first >= same_b_first * 3);
        let a_trails_b = med_same < -2.0 || (med_same < 0.0 && same_b_first >= 3 && same_b_first >= same_a_first * 3);
        let lead = if b_trails_a {
            "B 稳定滞后于 A（疑似主从分仓或跟单）"
        } else if a_trails_b {
            "A 稳定滞后于 B（疑似主从分仓或跟单）"
        } else {
            "几乎同时出手（疑似并行分仓 / 同源脚本）"
        };
        reasons.push(format!("同向首笔时差(B−A)中位数 {med_same:+.1}s：{lead}"));
        if let Some(iqr) = iqr_f64(&gaps_same) {
            reasons.push(format!("时差四分位距 IQR {iqr:.1}s{}", if iqr <= 6.0 { "（节拍非常稳定）" } else { "" }));
        }
        if let Some(hc) = hour_cosine {
            if hc >= 0.75 {
                reasons.push(format!("24 小时作息指纹余弦相似度 {:.0}%", hc * 100.0));
            }
        }
        let sub = if b_trails_a {
            "高度疑似同源 / 跟单集群（B 滞后 A）"
        } else if a_trails_b {
            "高度疑似同源 / 跟单集群（A 滞后 B）"
        } else {
            "高度疑似同源集群（同步并行）"
        };
        ("sync_same", sub, "high")
    } else if overlap_dir >= 3
        && opp_side * 100 >= overlap_dir * 70
        && (sync15_opp * 100 >= opp_side * 40
            || (sync5_opp >= 2 && median_f64(&abs_gaps_opp).is_some_and(|m| m <= 8.0)))
    {
        let pct_opp = (opp_side as f64 / overlap_dir as f64) * 100.0;
        let pct_15 = (sync15_opp as f64 / opp_side as f64) * 100.0;
        reasons.push(format!(
            "重合定向 {overlap_dir} 轮中 {opp_side} 轮押相反方向 ({pct_opp:.0}%)，其中 {sync5_opp} 轮 ≤5 秒同步、{sync15_opp} 轮 ≤15 秒同步 ({pct_15:.0}%)"
        ));
        if direct_rounds > 0 {
            reasons.push(format!(
                "已缓存对手方记录中两者直接互成交 {direct_rounds} 轮（{direct_fills} 笔，{:.2} USDT）",
                direct_usd as f64 / 1_000_000.0
            ));
        }
        ("sync_opp", "高度疑似反向对冲 / 对敲集群", "warn")
    } else if overlap_rounds <= 2
        && rounds_a >= 5
        && rounds_b >= 5
        && adjacent_switches >= 3
        && hour_cosine.is_some_and(|c| c >= 0.75)
        && phase_cosine.is_some_and(|c| c >= 0.80)
    {
        reasons.push(format!(
            "同轮仅重合 {overlap_rounds} 轮，但在相邻轮次间交替切换出手 {adjacent_switches} 次"
        ));
        if let (Some(hc), Some(pc)) = (hour_cosine, phase_cosine) {
            reasons.push(format!(
                "24H 作息相似度 {:.0}%、轮内 6 段入场节拍相似度 {:.0}%",
                hc * 100.0,
                pc * 100.0
            ));
        }
        ("rotation", "疑似轮换分号（低重合但作息与节拍一致）", "warn")
    } else if overlap_dir >= 3 && same_side * 100 >= overlap_dir * 70 {
        let pct_same = (same_side as f64 / overlap_dir as f64) * 100.0;
        let med_abs = median_f64(&abs_gaps_same).unwrap_or(0.0);
        reasons.push(format!(
            "重合定向 {overlap_dir} 轮中 {same_side} 轮同向 ({pct_same:.0}%)，但首笔绝对时差中位数 {med_abs:.1}s 较分散（≤15s 仅 {sync15_same} 轮）"
        ));
        reasons.push("更可能是对同一市场信号各自独立判断，而非同一集群同步下单".into());
        ("signal_only", "同向共振但时差分散（弱集群证据）", "mid")
    } else {
        reasons.push(format!(
            "共重合 {overlap_rounds} 轮（A {rounds_a} 轮 · B {rounds_b} 轮），其中同向 {same_side} 轮、反向 {opp_side} 轮、≤15s 同步 {sync15s} 轮"
        ));
        if let Some(hc) = hour_cosine {
            reasons.push(format!("24H 作息相似度 {:.0}%", hc * 100.0));
        }
        ("low", "未见明显集群特征", "muted")
    };

    // 构造逐轮明细(按时间倒序, 最多返回 PAIR_MAX_ROUNDS 轮)
    let rounds_out: Vec<Value> = timeline
        .iter()
        .rev()
        .take(PAIR_MAX_ROUNDS)
        .map(|(&start, &(ra, rb))| {
            let (kind, gap_first, gap_last, size_ratio) = match (ra, rb) {
                (Some(a), Some(b)) => {
                    let k = match (a.side, b.side) {
                        (Some(sa), Some(sb)) if sa == sb => "same",
                        (Some(_), Some(_)) => "opp",
                        _ => "hedged",
                    };
                    let sr = if a.buy_total() > 0 && b.buy_total() > 0 {
                        Some(b.buy_total() as f64 / a.buy_total() as f64)
                    } else {
                        None
                    };
                    (k, Some(b.t_first - a.t_first), Some(b.t_last - a.t_last), sr)
                }
                (Some(_), None) => ("only_a", None, None, None),
                (None, Some(_)) => ("only_b", None, None, None),
                (None, None) => ("none", None, None, None),
            };
            let direct = direct_by_round.get(&start).copied();
            json!({
                "start": start,
                "win": wins.get(&start).copied(),
                "kind": kind,
                "bucket": gap_first.map(gap_bucket),
                "a": ra.map(WalletRound::to_json),
                "b": rb.map(WalletRound::to_json),
                "gapFirst": gap_first,
                "gapLast": gap_last,
                "sizeRatio": size_ratio,
                "directUsd": direct.map(|(_, usd)| usd),
                "directFills": direct.map(|(f_cnt, _)| f_cnt),
            })
        })
        .collect();

    let histogram: Vec<Value> = GAP_BUCKET_LABELS
        .iter()
        .enumerate()
        .map(|(i, &label)| {
            json!({
                "index": i,
                "label": label,
                "total": hist_total[i],
                "same": hist_same[i],
                "opp": hist_opp[i],
            })
        })
        .collect();

    let entry_bucket_labels = ["开盘前", "0~15s", "15~30s", "30~60s", "60~120s", "≥120s"];
    let entry_buckets: Vec<Value> = entry_bucket_labels
        .iter()
        .enumerate()
        .map(|(i, &label)| {
            json!({
                "label": label,
                "a": entry_buckets_a[i],
                "b": entry_buckets_b[i],
            })
        })
        .collect();

    let hours_a_int: Vec<u64> = hours_a.iter().map(|&x| x as u64).collect();
    let hours_b_int: Vec<u64> = hours_b.iter().map(|&x| x as u64).collect();
    let phases_a_sum: f64 = phases_a.iter().sum();
    let phases_b_sum: f64 = phases_b.iter().sum();
    let phases_a_share: Vec<f64> = phases_a.iter().map(|&v| if phases_a_sum > 0.0 { v / phases_a_sum } else { 0.0 }).collect();
    let phases_b_share: Vec<f64> = phases_b.iter().map(|&v| if phases_b_sum > 0.0 { v / phases_b_sum } else { 0.0 }).collect();

    let verdict = json!({
        "code": verdict_code,
        "label": verdict_label,
        "tone": verdict_tone,
        "reasons": reasons,
    });
    let mut summary = serde_json::Map::new();
    let mut put = |k: &str, v: Value| {
        summary.insert(k.into(), v);
    };
    put("roundsA", json!(rounds_a));
    put("roundsB", json!(rounds_b));
    put("unionRounds", json!(union_rounds));
    put("overlapRounds", json!(overlap_rounds));
    put("onlyA", json!(only_a));
    put("onlyB", json!(only_b));
    put("jaccard", json!(jaccard));
    put("overlapRateMin", json!(overlap_rate_min));
    put("overlapDirectional", json!(overlap_dir));
    put("sameSide", json!(same_side));
    put("oppSide", json!(opp_side));
    put("hedgedOverlap", json!(hedged_overlap));
    put("sameRate", json!(same_rate));
    put("oppRate", json!(opp_rate));
    put("sync0s", json!(sync0s));
    put("sync3s", json!(sync3s));
    put("sync5s", json!(sync5s));
    put("sync15s", json!(sync15s));
    put("sync30s", json!(sync30s));
    put("syncLast15s", json!(sync_last_15s));
    put("aFirstCount", json!(a_first_count));
    put("bFirstCount", json!(b_first_count));
    put("tieTimeCount", json!(tie_time_count));
    put("avgGap", json!(avg_gap));
    put("medianGap", json!(median_gap));
    put("iqrGap", json!(iqr_gap));
    put("medianAbsGap", json!(median_abs_gap));
    put("medianAbsGapLast", json!(median_abs_gap_last));
    put("adjacentExclusivePairs", json!(adjacent_exclusive_pairs));
    put("adjacentSwitches", json!(adjacent_switches));
    put("hourCosine", json!(hour_cosine));
    put("phaseCosine", json!(phase_cosine));
    put("medianEntryA", json!(median_entry_a));
    put("medianEntryB", json!(median_entry_b));
    put("makerShareA", json!(maker_share_a));
    put("makerShareB", json!(maker_share_b));
    put("avgBuyA", json!(avg_buy_a));
    put("avgBuyB", json!(avg_buy_b));
    put("medianSizeRatio", json!(median_size_ratio));
    put("iqrSizeRatio", json!(iqr_size_ratio));
    put("totalPnlA", json!(pnl_a));
    put("totalPnlB", json!(pnl_b));
    put("overlapPnlA", json!(overlap_pnl_a));
    put("overlapPnlB", json!(overlap_pnl_b));
    put(
        "directPairs",
        json!({
            "cachedRounds": direct_cached_rounds,
            "rounds": direct_rounds,
            "fills": direct_fills,
            "usd": direct_usd,
        }),
    );
    Ok(json!({
        "a": key_a,
        "b": key_b,
        "interval": engine.interval,
        "dates": dates.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "totalTimelineRounds": union_rounds,
        "returnedRounds": rounds_out.len(),
        "verdict": verdict,
        "summary": summary,
        "histogram": histogram,
        "entryBuckets": entry_buckets,
        "hours": {
            "a": hours_a_int,
            "b": hours_b_int,
        },
        "phases": {
            "a": phases_a_share,
            "b": phases_b_share,
        },
        "rounds": rounds_out,
    }))
}

