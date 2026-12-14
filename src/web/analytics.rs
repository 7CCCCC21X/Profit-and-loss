//! 深度研究分析接口(纯本地 SQLite 计算, 不发外部网络请求):
//! - `cohorts`: 同步下单关联地址识别(同一批轮次、净敞口同方向、入场时刻相近的地址)
//! - `correlate`: 同周期跨市场同向联动统计(如 BTC 5m vs ETH/SOL/BNB 5m)
//! - `copy_check`: 基于已录制订单簿(`predict_book.sqlite3`)的 +0s/+2s/+5s/+10s 真实延迟跟单测算

use std::cmp::Reverse;
use std::collections::HashMap;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::analyze::{DEFAULT_MAX_LAG_MS, DEFAULT_MAX_STALE_MS};
use crate::book::{apply_frame, is_key_frame, Book, Outcome};
use crate::cache::decode_stats;
use crate::clock::shift_date;
use crate::rounds::{exposure, f, State};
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
