//! 深度研究分析接口(纯本地 SQLite 计算, 不发外部网络请求):
//! - `cohorts`: 同步下单关联地址识别(同一批轮次、净敞口同方向、首笔/末笔时刻相近且场次高度重合的地址)
//! - `pair_compare`: 指定双钱包(A vs B)逐轮成交时间、方向、作息、仓位与集群特征比对
//! - `round_clusters`: 单轮疑似同集群钱包自动识别(本轮同向且首尾时间接近 + 近期参与场次重合度交叉验证)
//! - `correlate`: 同周期跨市场同向联动统计(如 BTC 5m vs ETH/SOL/BNB 5m)
//! - `copy_check`: 基于已录制订单簿(`predict_book.sqlite3`)的 +0s/+2s/+5s/+10s 真实延迟跟单测算

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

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
/// 视为"几乎同时进场/收手"的时间差上限(秒)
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

/// 同步下单关联地址识别: 找出在选定日期范围内与 `address` 高度同轮、同方向、首笔或末笔时刻相近且场次高度重合的地址。
pub fn cohorts(engine: &Engine, address: &str, end: Date, count: usize) -> Out<Value> {
    let target = address.to_ascii_lowercase();
    let dates: Vec<Date> = (0..count as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    let mut target_rounds: Vec<(i64, usize, i64, i64)> = Vec::new();
    for &day in &dates {
        if engine.day_info(day)?.settled == 0 {
            continue;
        }
        let mut found = engine.address_days(day, std::slice::from_ref(&target))?;
        if let Some(rows) = found.swap_remove(&target) {
            for row in rows {
                if row.len() < 1 + f::T_LAST + 1 {
                    continue;
                }
                let start = row[0];
                let values = &row[1..];
                if let Some(side) = net_exposure_side(values) {
                    target_rounds.push((start, side, values[f::T_FIRST], values[f::T_LAST]));
                }
            }
        }
    }
    let total_directional = target_rounds.len();
    let truncated = total_directional > COHORT_MAX_ROUNDS;
    if truncated {
        let skip = total_directional - COHORT_MAX_ROUNDS;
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
        key: String,
        spelling: String,
        overlap: usize,
        same_side: usize,
        close_15s: usize,
        close_last_15s: usize,
        close_both_15s: usize,
        peer_pnl: i64,
        peer_buy: i64,
        gap_sum: i64,
        gap_last_sum: i64,
        peer_rounds: Option<usize>,
        jaccard: Option<f64>,
    }
    let by_start: HashMap<i64, (usize, i64, i64)> =
        target_rounds.iter().map(|&(s, side, first, last)| (s, (side, first, last))).collect();
    let starts: Vec<i64> = target_rounds.iter().map(|&(s, _, _, _)| s).collect();
    let mut peers: HashMap<String, Acc> = HashMap::new();

    for row in engine.cache.raw_rounds_exact(&engine.series, &starts, true)? {
        if row.state != State::Settled.as_str() {
            continue;
        }
        let Some(&(target_side, target_first, target_last)) = by_start.get(&row.start) else {
            continue;
        };
        for (addr, values) in decode_stats(row.data.as_deref())? {
            if values.len() <= f::T_LAST {
                continue;
            }
            let key = addr.to_ascii_lowercase();
            if key == target {
                continue;
            }
            let Some(side) = net_exposure_side(&values) else {
                continue;
            };
            let same = side == target_side;
            let signed_gap = values[f::T_FIRST] - target_first;
            let signed_gap_last = values[f::T_LAST] - target_last;
            let acc = peers.entry(key.clone()).or_insert_with(|| Acc {
                key,
                spelling: addr,
                overlap: 0,
                same_side: 0,
                close_15s: 0,
                close_last_15s: 0,
                close_both_15s: 0,
                peer_pnl: 0,
                peer_buy: 0,
                gap_sum: 0,
                gap_last_sum: 0,
                peer_rounds: None,
                jaccard: None,
            });
            acc.overlap += 1;
            acc.peer_pnl += values[f::PNL];
            acc.peer_buy += values[f::BUY_A] + values[f::BUY_B];
            if same {
                acc.same_side += 1;
                acc.gap_sum += signed_gap;
                acc.gap_last_sum += signed_gap_last;
                let close_first = signed_gap.abs() <= COHORT_CLOSE_SECS;
                let close_last = signed_gap_last.abs() <= COHORT_CLOSE_SECS;
                if close_first {
                    acc.close_15s += 1;
                }
                if close_last {
                    acc.close_last_15s += 1;
                }
                if close_first && close_last {
                    acc.close_both_15s += 1;
                }
            }
        }
    }

    let mut matched: Vec<Acc> = peers
        .into_values()
        .filter(|acc| {
            let first_ok = acc.close_15s >= 2 && acc.close_15s * 100 >= acc.same_side * 30;
            let last_ok = acc.close_last_15s >= 2 && acc.close_last_15s * 100 >= acc.same_side * 30;
            acc.overlap >= COHORT_MIN_OVERLAP
                && acc.same_side * 100 >= acc.overlap * COHORT_MIN_SAME_PCT
                && (first_ok || last_ok)
        })
        .collect();

    // 先粗排截取前 60 个候选, 再计算精确的双方场次重合度(Jaccard), 避免全量做市机器人霸榜
    matched.sort_by(|a, b| {
        b.close_both_15s
            .cmp(&a.close_both_15s)
            .then_with(|| b.close_15s.max(b.close_last_15s).cmp(&a.close_15s.max(a.close_last_15s)))
            .then_with(|| b.same_side.cmp(&a.same_side))
            .then_with(|| b.overlap.cmp(&a.overlap))
            .then_with(|| b.peer_buy.cmp(&a.peer_buy))
            .then_with(|| a.key.cmp(&b.key))
    });
    matched.truncate(COHORT_LIMIT * 3);

    if !matched.is_empty() {
        let cand_keys: HashSet<String> = matched.iter().map(|a| a.key.clone()).collect();
        if !truncated {
            // 未截断时, 直接读内存缓存的 day_people 累加各候选地址在选定日期内的定向轮数(dir_rounds, 与 overlap 同口径, 零额外 BLOB 解压)
            let mut totals: HashMap<String, usize> = HashMap::new();
            for &day in &dates {
                if let Some(people) = engine.day_people(day, true)? {
                    for person in people.rows.iter() {
                        let k = person.address.to_ascii_lowercase();
                        if k == target || cand_keys.contains(&k) {
                            *totals.entry(k).or_insert(0) += person.dir_rounds.max(0) as usize;
                        }
                    }
                }
            }
            let target_total = totals.get(&target).copied().unwrap_or(scanned).max(scanned);
            for acc in &mut matched {
                let p_rounds = totals.get(&acc.key).copied().unwrap_or(acc.overlap).max(acc.overlap);
                let t_eff = target_total.max(acc.overlap);
                let union = (t_eff + p_rounds).saturating_sub(acc.overlap).max(1);
                acc.peer_rounds = Some(p_rounds);
                acc.jaccard = Some((acc.overlap as f64 / union as f64).min(1.0));
            }
        } else if let (Some(&(first_s, _, _, _)), Some(&(last_s, _, _, _))) = (target_rounds.first(), target_rounds.last()) {
            // 截断至最近 120 轮时, 按完整日历跨度 [day_of(first_s)..=day_of(last_s)] 统计, 仅当跨度不超过 3 天才扫描
            let d0 = engine.day_of(first_s);
            let d1 = engine.day_of(last_s);
            let mut span_days: Vec<Date> = Vec::new();
            let mut cursor = d0;
            while cursor <= d1 && span_days.len() <= 4 {
                span_days.push(cursor);
                let Some(next) = shift_date(cursor, 1) else {
                    break;
                };
                cursor = next;
            }
            if span_days.len() <= 3 {
                let cand_addrs: Vec<String> = matched.iter().map(|a| a.key.clone()).collect();
                let mut counts: HashMap<String, usize> = HashMap::new();
                for day in span_days {
                    let found = engine.address_days(day, &cand_addrs)?;
                    for (k, rows) in found {
                        let cnt = rows
                            .iter()
                            .filter(|r| {
                                r.len() > 1 + f::T_LAST
                                    && r[0] >= first_s
                                    && r[0] <= last_s
                                    && net_exposure_side(&r[1..]).is_some()
                            })
                            .count();
                        *counts.entry(k).or_insert(0) += cnt;
                    }
                }
                for acc in &mut matched {
                    let p_rounds = counts.get(&acc.key).copied().unwrap_or(acc.overlap).max(acc.overlap);
                    let t_eff = scanned.max(acc.overlap);
                    let union = (t_eff + p_rounds).saturating_sub(acc.overlap).max(1);
                    acc.peer_rounds = Some(p_rounds);
                    acc.jaccard = Some((acc.overlap as f64 / union as f64).min(1.0));
                }
            }
        }
    }

    // 综合首尾双同步、首/末同步和双方场次重合度(Jaccard)排序, 优先突出真正同场次同节奏的集群号
    matched.sort_by(|a, b| {
        let weight = |acc: &Acc| {
            let j_bps = (acc.jaccard.unwrap_or(0.0) * 1000.0).round() as usize;
            let sync_strength = acc.close_both_15s * 3 + acc.close_15s + acc.close_last_15s;
            sync_strength * (500 + j_bps)
        };
        weight(b)
            .cmp(&weight(a))
            .then_with(|| b.close_both_15s.cmp(&a.close_both_15s))
            .then_with(|| b.close_15s.cmp(&a.close_15s))
            .then_with(|| b.close_last_15s.cmp(&a.close_last_15s))
            .then_with(|| b.same_side.cmp(&a.same_side))
            .then_with(|| b.overlap.cmp(&a.overlap))
            .then_with(|| b.peer_buy.cmp(&a.peer_buy))
            .then_with(|| a.key.cmp(&b.key))
    });
    matched.truncate(COHORT_LIMIT);

    let out_rows: Vec<Value> = matched
        .into_iter()
        .map(|acc| {
            let same_rate = acc.same_side as f64 / acc.overlap as f64;
            let overlap_rate = acc.overlap as f64 / scanned as f64;
            let close_rate = if acc.same_side > 0 { acc.close_15s as f64 / acc.same_side as f64 } else { 0.0 };
            let close_last_rate = if acc.same_side > 0 { acc.close_last_15s as f64 / acc.same_side as f64 } else { 0.0 };
            let avg_gap = if acc.same_side > 0 { Some(acc.gap_sum as f64 / acc.same_side as f64) } else { None };
            let avg_gap_last = if acc.same_side > 0 { Some(acc.gap_last_sum as f64 / acc.same_side as f64) } else { None };
            json!({
                "address": acc.spelling,
                "overlap": acc.overlap,
                "sameSide": acc.same_side,
                "sameRate": same_rate,
                "close15s": acc.close_15s,
                "closeRate": close_rate,
                "closeLast15s": acc.close_last_15s,
                "closeLastRate": close_last_rate,
                "closeBoth15s": acc.close_both_15s,
                "overlapRate": overlap_rate,
                "peerRounds": acc.peer_rounds,
                "jaccard": acc.jaccard,
                "avgGap": avg_gap,
                "avgGapLast": avg_gap_last,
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
    let mut skipped_ambiguous = 0usize;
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
                // 严格因果约束(消除前视偏差): 本地轮次汇总只存首笔时间 T_FIRST 和整轮净敞口,
                // 若该轮存在双边买入或中途卖出调仓, 无法证明 T_FIRST 时刻的首笔方向与最终净方向一致,
                // 因此只对纯单边只买轮次(无对立面买入、无卖出)执行首笔延迟跟单回测, 并显式汇报跳过的轮数。
                let buy_a = values[f::BUY_A];
                let buy_b = values[f::BUY_B];
                let sell_any = values[f::SELL_A] > 0 || values[f::SELL_B] > 0;
                let strictly_single_side = !sell_any && ((side == 0 && buy_a > 0 && buy_b == 0) || (side == 1 && buy_b > 0 && buy_a == 0));
                if !strictly_single_side {
                    skipped_ambiguous += 1;
                    continue;
                }
                let (buy, shares) = if side == 0 {
                    (buy_a, values[f::BUY_SHARES_A])
                } else {
                    (buy_b, values[f::BUY_SHARES_B])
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
            "causalStrict": true,
            "budget": budget,
            "totalDirectional": 0,
            "skippedAmbiguousRounds": skipped_ambiguous,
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
        let cutoff_ms = targets_ms
            .iter()
            .copied()
            .filter(|&t| t < end_ms)
            .map(|t| {
                let stale = if t < start_ms {
                    DEFAULT_MAX_STALE_MS + COPY_PREOPEN_EXTRA_MS
                } else {
                    DEFAULT_MAX_STALE_MS
                };
                (t + stale).min(end_ms)
            })
            .max();
        let Some(cutoff_ms) = cutoff_ms else {
            continue;
        };
        let frames = store
            .frame_rows_until(stored.market_id, cutoff_ms)
            .map_err(|err| Fail::internal(err.to_string()))?;
        if frames.is_empty() {
            continue;
        }
        // 与 Replay::with_max_lag 同口径: 以全轮最小 (recv_ms - upd_ms) 为基线剔除交易所冻住的旧盘口
        let least_lag = store
            .min_lag(stored.market_id)
            .map_err(|err| Fail::internal(err.to_string()))?;

        let outcome = if entry.side == 0 { Outcome::Up } else { Outcome::Down };
        let scale = stored.scale();
        let fee_bps = stored.fee_bps;
        let mut evaluated = [false; 4];
        let mut round_follow: [Option<(f64, f64, f64)>; 4] = [None; 4];
        let mut round_fade: [Option<(f64, f64, f64)>; 4] = [None; 4];

        let mut book = Book::default();
        let mut anchored = false;
        let mut broken = false;
        let mut any_sampled = false;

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
                        any_sampled = true;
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
        if broken || !anchored || !any_sampled {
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
        "causalStrict": true,
        "budget": budget,
        "totalDirectional": total_directional,
        "skippedAmbiguousRounds": skipped_ambiguous,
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

    let dates: Vec<Date> = if let Some((from_ts, to_ts)) = window {
        let mut list = Vec::new();
        let d0 = engine.day_of(from_ts);
        let d1 = engine.day_of(to_ts.saturating_sub(1).max(from_ts));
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
    let query_addrs = [key_a.clone(), key_b.clone()];
    let mut map_a: BTreeMap<i64, WalletRound> = BTreeMap::new();
    let mut map_b: BTreeMap<i64, WalletRound> = BTreeMap::new();
    let mut raw_a: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut raw_b: HashMap<i64, Vec<i64>> = HashMap::new();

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
                    raw_a.insert(start, row[1..].to_vec());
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
                    raw_b.insert(start, row[1..].to_vec());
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

    // 顺带窥探本地已有对手方缓存(零外部请求, 核验 ok 与 basis 避免计入过期旧缓存): 看看 A 与 B 是否在重合轮次里发生过直接对手成交
    let mut direct_by_round: HashMap<i64, (i64, i64)> = HashMap::new(); // start -> (fills, usd)
    let mut direct_cached_rounds = 0usize;
    let mut checked_starts: HashSet<i64> = HashSet::new();
    let basis_ok = |ok: bool, peers: &crate::rounds::Stats, basis: &Option<String>, record: Option<&Vec<i64>>| -> bool {
        if !ok {
            return false;
        }
        let Some(rec) = record else {
            return false;
        };
        match basis {
            Some(b) => *b == super::versus::record_basis(rec),
            None => super::versus::legacy_matches(peers, rec),
        }
    };
    if !overlap_starts.is_empty() {
        let pairs_a = engine.cache.get_pairs(&engine.series, &key_a, &overlap_starts)?;
        for (&start, (ok, peers, basis)) in &pairs_a {
            if !basis_ok(*ok, peers, basis, raw_a.get(&start)) {
                continue;
            }
            checked_starts.insert(start);
            direct_cached_rounds += 1;
            if let Some(vals) = peers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&key_b)).map(|(_, v)| v) {
                if vals.len() > p::MAKER_USD {
                    direct_by_round.insert(start, (vals[p::FILLS], vals[p::TAKER_USD] + vals[p::MAKER_USD]));
                }
            }
        }
        let missing: Vec<i64> = overlap_starts.iter().copied().filter(|s| !checked_starts.contains(s)).collect();
        if !missing.is_empty() {
            let pairs_b = engine.cache.get_pairs(&engine.series, &key_b, &missing)?;
            for (&start, (ok, peers, basis)) in &pairs_b {
                if !basis_ok(*ok, peers, basis, raw_b.get(&start)) {
                    continue;
                }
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
    let mut sync_last_5s = 0usize;
    let mut sync_last_15s = 0usize;
    let mut sync_both_5s = 0usize;
    let mut sync_both_15s = 0usize;
    let mut sync5_same = 0usize;
    let mut sync15_same = 0usize;
    let mut sync_last_5_same = 0usize;
    let mut sync_last_15_same = 0usize;
    let mut sync_both_15_same = 0usize;
    let mut sync5_opp = 0usize;
    let mut sync15_opp = 0usize;
    let mut a_first_count = 0usize;
    let mut b_first_count = 0usize;
    let mut tie_time_count = 0usize;

    let mut gaps_all: Vec<f64> = Vec::with_capacity(overlap_rounds);
    let mut abs_gaps_all: Vec<f64> = Vec::with_capacity(overlap_rounds);
    let mut abs_gaps_same: Vec<f64> = Vec::new();
    let mut gaps_same: Vec<f64> = Vec::new();
    let mut gaps_last_all: Vec<f64> = Vec::with_capacity(overlap_rounds);
    let mut gaps_last_same: Vec<f64> = Vec::new();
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
        let hour = engine.zone.hour_of(start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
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
                gaps_last_all.push(gl as f64);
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
                if agl <= 5 {
                    sync_last_5s += 1;
                }
                if agl <= 15 {
                    sync_last_15s += 1;
                }
                if agf <= 5 && agl <= 5 {
                    sync_both_5s += 1;
                }
                if agf <= 15 && agl <= 15 {
                    sync_both_15s += 1;
                }

                let bi = gap_bucket(gf);
                hist_total[bi] += 1;
                match (a.side, b.side) {
                    (Some(sa), Some(sb)) if sa == sb => {
                        same_side += 1;
                        hist_same[bi] += 1;
                        gaps_same.push(gf as f64);
                        abs_gaps_same.push(agf as f64);
                        gaps_last_same.push(gl as f64);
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
                        if agl <= 5 {
                            sync_last_5_same += 1;
                        }
                        if agl <= 15 {
                            sync_last_15_same += 1;
                        }
                        if agf <= 15 && agl <= 15 {
                            sync_both_15_same += 1;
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
    let median_gap_last = median_f64(&gaps_last_all);
    let iqr_gap_last = iqr_f64(&gaps_last_all);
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
    let first_sync_strong =
        sync15_same * 100 >= same_side.max(1) * 40 || (sync5_same >= 2 && median_f64(&abs_gaps_same).is_some_and(|m| m <= 8.0));
    let last_sync_strong = sync_last_15_same >= 2 && sync_last_15_same * 100 >= same_side.max(1) * 40;
    let (verdict_code, verdict_label, verdict_tone) = if rounds_a < 3 || rounds_b < 3 {
        reasons.push(format!("A 仅参与 {rounds_a} 轮、B 仅参与 {rounds_b} 轮，样本太少不足以判断是否同集群"));
        ("thin", "样本不足", "muted")
    } else if overlap_dir >= 3 && same_side * 100 >= overlap_dir * 70 && (first_sync_strong || last_sync_strong) {
        let med_same = median_f64(&gaps_same).unwrap_or(0.0);
        let pct_same = (same_side as f64 / overlap_dir as f64) * 100.0;
        let pct_15 = (sync15_same as f64 / same_side as f64) * 100.0;
        reasons.push(format!(
            "重合定向 {overlap_dir} 轮中 {same_side} 轮同向 ({pct_same:.0}%)，首笔 ≤5 秒同步 {sync5_same} 轮、≤15 秒同步 {sync15_same} 轮 ({pct_15:.0}%)"
        ));
        if sync_both_15_same >= 2 || last_sync_strong {
            let med_last = median_f64(&gaps_last_same).unwrap_or(0.0);
            reasons.push(format!(
                "收手节奏同样同步：同向末笔 ≤5 秒 {sync_last_5_same} 轮、≤15 秒 {sync_last_15_same} 轮（首尾双 ≤15 秒 {sync_both_15_same} 轮，末笔差中位 {med_last:+.1}s）"
            ));
        }
        if overlap_rounds >= 3 {
            if let Some(j) = jaccard {
                if j >= 0.65 {
                    reasons.push(format!(
                        "参与场次高度一致：A 共 {rounds_a} 轮、B 共 {rounds_b} 轮，共同参与 {overlap_rounds} 轮（双方场次重合度 {:.0}%）",
                        j * 100.0
                    ));
                }
            }
        }
        let b_trails_a = first_sync_strong
            && (med_same > 2.0 || (med_same > 0.0 && same_a_first >= 3 && same_a_first >= same_b_first * 3));
        let a_trails_b = first_sync_strong
            && (med_same < -2.0 || (med_same < 0.0 && same_b_first >= 3 && same_b_first >= same_a_first * 3));
        let lead = if b_trails_a {
            "B 稳定滞后于 A（疑似主从分仓或跟单）"
        } else if a_trails_b {
            "A 稳定滞后于 B（疑似主从分仓或跟单）"
        } else if !first_sync_strong && last_sync_strong {
            "首笔略分散但收手时间高度一致（疑似同一策略统一截单 / 批处理）"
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
        } else if !first_sync_strong && last_sync_strong {
            "高度疑似同源集群（末笔收手同步）"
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
        if overlap_rounds >= 3 {
            if let Some(j) = jaccard {
                if j >= 0.65 {
                    reasons.push(format!(
                        "双方参与场次重合度 {:.0}%（A {rounds_a} 轮 · B {rounds_b} 轮 · 重合 {overlap_rounds} 轮）",
                        j * 100.0
                    ));
                }
            }
        }
        let has_direct_wash = direct_rounds >= 2 || (direct_rounds >= 1 && jaccard.is_some_and(|j| j >= 0.50));
        if direct_rounds > 0 {
            reasons.push(format!(
                "已缓存对手方记录中两者直接互成交 {direct_rounds} 轮（{direct_fills} 笔，{:.2} USDT）",
                direct_usd as f64 / 1_000_000.0
            ));
        } else if direct_cached_rounds >= 3 {
            reasons.push(format!(
                "已核查 {direct_cached_rounds} 轮对手方缓存，双方 0 次直接互成交，更可能是对同一行情采取相反策略（如追涨 vs 抄底）而非对敲"
            ));
        } else {
            reasons.push("尚未拉取足够的对手方缓存证实直接互成交，暂不能仅凭反向同步判定对敲".into());
        }
        if has_direct_wash {
            ("sync_wash", "高度疑似反向对冲 / 直接对敲集群", "high")
        } else if direct_rounds > 0 {
            ("sync_opp", "反向同步（偶见直接互成交，样本偏少暂不判定对敲）", "warn")
        } else if direct_cached_rounds >= 3 {
            ("sync_opp", "反向同步（已核查无直接互成交，更像相反策略）", "low")
        } else {
            ("sync_opp", "反向同步（未见直接互成交，暂不判定对敲）", "warn")
        }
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
            "重合定向 {overlap_dir} 轮中 {same_side} 轮同向 ({pct_same:.0}%)，但首笔绝对时差中位数 {med_abs:.1}s 较分散（首笔 ≤15s 仅 {sync15_same} 轮、末笔 ≤15s 仅 {sync_last_15_same} 轮）"
        ));
        if overlap_rounds >= 4 && jaccard.is_some_and(|j| j >= 0.65) {
            reasons.push(format!(
                "但双方参与场次重合度高达 {:.0}%（A {rounds_a} 轮 · B {rounds_b} 轮 · 重合 {overlap_rounds} 轮），可能是同一套选场条件或手动分号错峰下单",
                jaccard.unwrap_or(0.0) * 100.0
            ));
        } else {
            reasons.push("更可能是对同一市场信号各自独立判断，而非同一集群同步下单".into());
        }
        ("signal_only", "同向共振但时差分散（弱集群证据）", "mid")
    } else {
        reasons.push(format!(
            "共重合 {overlap_rounds} 轮（A {rounds_a} 轮 · B {rounds_b} 轮），其中同向 {same_side} 轮、反向 {opp_side} 轮、首笔 ≤15s 同步 {sync15s} 轮、末笔 ≤15s 同步 {sync_last_15s} 轮"
        ));
        if overlap_rounds >= 3 {
            if let Some(j) = jaccard {
                if j >= 0.65 {
                    reasons.push(format!("双方参与场次重合度 {:.0}%", j * 100.0));
                }
            }
        }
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
    put("syncLast5s", json!(sync_last_5s));
    put("syncLast15s", json!(sync_last_15s));
    put("syncBoth5s", json!(sync_both_5s));
    put("syncBoth15s", json!(sync_both_15s));
    put("aFirstCount", json!(a_first_count));
    put("bFirstCount", json!(b_first_count));
    put("tieTimeCount", json!(tie_time_count));
    put("avgGap", json!(avg_gap));
    put("medianGap", json!(median_gap));
    put("iqrGap", json!(iqr_gap));
    put("medianAbsGap", json!(median_abs_gap));
    put("medianGapLast", json!(median_gap_last));
    put("iqrGapLast", json!(iqr_gap_last));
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

/// 单轮集群识别参数上限: 最多保留多少个候选时间组、每组最多回查多少个成员、最多返回多少组
const ROUND_CLUSTER_CAND_GROUPS: usize = 24;
const ROUND_CLUSTER_MAX_MEMBERS: usize = 16;
const ROUND_CLUSTER_MAX_ADDRS: usize = 80;
const ROUND_CLUSTER_LIMIT: usize = 15;

#[derive(Clone)]
struct RoundWallet {
    address: String,
    key: String,
    side: usize,
    pnl: i64,
    buy: i64,
    t_first: i64,
    t_last: i64,
    fills: i64,
}

#[derive(Clone, Copy)]
struct HistRound {
    side: Option<usize>,
    t_first: i64,
    t_last: i64,
}

#[derive(Clone, Copy, Default)]
struct PairHist {
    overlap_all: usize,
    jaccard: f64,
    overlap_dir: usize,
    same_side: usize,
    same_rate: f64,
    both_sync: usize,
    first_sync_rate: f64,
    both_sync_rate: f64,
}

fn pair_hist_metrics(
    a: &HashMap<i64, HistRound>,
    b: &HashMap<i64, HistRound>,
    max_gap: i64,
) -> PairHist {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut overlap_all = 0usize;
    let mut overlap_dir = 0usize;
    let mut same_side = 0usize;
    let mut first_sync = 0usize;
    let mut both_sync = 0usize;
    for (&start, &ra) in small {
        let Some(&rb) = large.get(&start) else {
            continue;
        };
        overlap_all += 1;
        if let (Some(sa), Some(sb)) = (ra.side, rb.side) {
            overlap_dir += 1;
            if sa == sb {
                same_side += 1;
                let f_ok = (ra.t_first - rb.t_first).abs() <= max_gap;
                let l_ok = (ra.t_last - rb.t_last).abs() <= max_gap;
                if f_ok {
                    first_sync += 1;
                }
                if f_ok && l_ok {
                    both_sync += 1;
                }
            }
        }
    }
    let union_all = (a.len() + b.len()).saturating_sub(overlap_all);
    let jaccard = if union_all > 0 { overlap_all as f64 / union_all as f64 } else { 0.0 };
    let same_rate = if overlap_dir > 0 { same_side as f64 / overlap_dir as f64 } else { 0.0 };
    let first_sync_rate = if same_side > 0 { first_sync as f64 / same_side as f64 } else { 0.0 };
    let both_sync_rate = if same_side > 0 { both_sync as f64 / same_side as f64 } else { 0.0 };
    PairHist {
        overlap_all,
        jaccard,
        overlap_dir,
        same_side,
        same_rate,
        both_sync,
        first_sync_rate,
        both_sync_rate,
    }
}

/// 单轮疑似同集群钱包自动识别:
/// 1) 先在单轮 `start` 内找出同净方向、首笔时间与末笔时间双双贴近(`<= max_gap` 秒)的钱包组(直径有界, 防止链式漂移);
/// 2) 再用最近 `days` 天本地已缓存历史场次做交叉验证, 识别出"首尾下单时间差不多 + 买的场次也高度一致"的同源集群。
pub fn round_clusters(
    engine: &Engine,
    start: i64,
    days: usize,
    scope: &str,
    max_gap: i64,
) -> Out<Value> {
    let scope = if scope == "all" { "all" } else { "win" };
    let rows = engine.cache.raw_rounds_exact(&engine.series, &[start], true)?;
    let Some(raw) = rows.into_iter().find(|r| r.start == start && r.state == State::Settled.as_str()) else {
        return Ok(json!({
            "available": false,
            "start": start,
            "scope": scope,
            "days": days,
            "maxGap": max_gap,
            "reason": "这一轮还没有已结算缓存明细",
            "clusters": [],
        }));
    };

    let mut total_participants = 0usize;
    let mut directional_count = 0usize;
    let mut winning_directional = 0usize;
    let mut wallets: Vec<RoundWallet> = Vec::new();
    for (address, values) in decode_stats(raw.data.as_deref())? {
        if values.len() <= f::T_LAST {
            continue;
        }
        total_participants += 1;
        let Some(side) = net_exposure_side(&values) else {
            continue;
        };
        directional_count += 1;
        let pnl = values[f::PNL];
        if pnl > 0 {
            winning_directional += 1;
        }
        if scope == "win" && pnl <= 0 {
            continue;
        }
        wallets.push(RoundWallet {
            key: address.to_ascii_lowercase(),
            address,
            side,
            pnl,
            buy: values[f::BUY_A] + values[f::BUY_B],
            t_first: values[f::T_FIRST],
            t_last: values[f::T_LAST],
            fills: values[f::FILLS],
        });
    }

    let analyzed = wallets.len();
    let end_day = engine.day_of(start);
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(end_day, -back)).collect();
    let date_strings: Vec<String> = dates.iter().map(ToString::to_string).collect();

    if analyzed < 2 {
        return Ok(json!({
            "available": true,
            "start": start,
            "scope": scope,
            "days": days,
            "dates": date_strings,
            "maxGap": max_gap,
            "totalParticipants": total_participants,
            "directionalCount": directional_count,
            "winningDirectional": winning_directional,
            "analyzed": analyzed,
            "clusters": [],
        }));
    }

    // Step 1: 按净方向分别用滑动窗口找"首笔差 <= max_gap 且 末笔差 <= max_gap"的有界直径时间组
    struct RawGroup {
        side: usize,
        members: Vec<RoundWallet>,
        total_members: usize,
        sum_pnl: i64,
    }
    let mut raw_groups: Vec<RawGroup> = Vec::new();
    for target_side in [0usize, 1usize] {
        let mut side_w: Vec<RoundWallet> = wallets.iter().filter(|w| w.side == target_side).cloned().collect();
        if side_w.len() < 2 {
            continue;
        }
        side_w.sort_by_key(|w| (w.t_first, w.t_last, Reverse(w.pnl), Reverse(w.buy)));
        let n = side_w.len();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        for i in 0..n {
            for j in (i + 1)..n {
                if side_w[j].t_first - side_w[i].t_first > max_gap {
                    break;
                }
                if (side_w[j].t_last - side_w[i].t_last).abs() <= max_gap {
                    adj[i].push(j);
                    adj[j].push(i);
                }
            }
        }
        let mut order: Vec<usize> = (0..n).filter(|&i| !adj[i].is_empty()).collect();
        order.sort_by_key(|&i| (Reverse(adj[i].len()), Reverse(side_w[i].pnl), Reverse(side_w[i].buy)));
        let mut used = vec![false; n];
        for seed in order {
            if used[seed] {
                continue;
            }
            let mut cands: Vec<usize> = adj[seed].iter().copied().filter(|&u| !used[u]).collect();
            if cands.is_empty() {
                continue;
            }
            cands.sort_by_key(|&u| {
                (
                    (side_w[u].t_first - side_w[seed].t_first).abs() + (side_w[u].t_last - side_w[seed].t_last).abs(),
                    Reverse(side_w[u].pnl),
                    Reverse(side_w[u].buy),
                )
            });
            let mut picked = vec![seed];
            let (mut min_f, mut max_f) = (side_w[seed].t_first, side_w[seed].t_first);
            let (mut min_l, mut max_l) = (side_w[seed].t_last, side_w[seed].t_last);
            for u in cands {
                let nf_min = min_f.min(side_w[u].t_first);
                let nf_max = max_f.max(side_w[u].t_first);
                let nl_min = min_l.min(side_w[u].t_last);
                let nl_max = max_l.max(side_w[u].t_last);
                if nf_max - nf_min <= max_gap && nl_max - nl_min <= max_gap {
                    picked.push(u);
                    min_f = nf_min;
                    max_f = nf_max;
                    min_l = nl_min;
                    max_l = nl_max;
                }
            }
            if picked.len() >= 2 {
                for &u in &picked {
                    used[u] = true;
                }
                let mut members: Vec<RoundWallet> = picked.into_iter().map(|u| side_w[u].clone()).collect();
                members.sort_by_key(|w| (Reverse(w.pnl), Reverse(w.buy)));
                let total_members = members.len();
                let sum_pnl: i64 = members.iter().map(|w| w.pnl).sum();
                members.truncate(ROUND_CLUSTER_MAX_MEMBERS);
                raw_groups.push(RawGroup {
                    side: target_side,
                    members,
                    total_members,
                    sum_pnl,
                });
            }
        }
    }

    if raw_groups.is_empty() {
        return Ok(json!({
            "available": true,
            "start": start,
            "scope": scope,
            "days": days,
            "dates": date_strings,
            "maxGap": max_gap,
            "totalParticipants": total_participants,
            "directionalCount": directional_count,
            "winningDirectional": winning_directional,
            "analyzed": analyzed,
            "clusters": [],
        }));
    }

    raw_groups.sort_by_key(|g| (Reverse(g.members.len()), Reverse(g.sum_pnl)));
    raw_groups.truncate(ROUND_CLUSTER_CAND_GROUPS);

    // Step 2: 按整组粒度收集候选地址(不截断在某组中间, 防止同组内成员历史缺失被错误拆裂)
    let mut unique_addrs: Vec<String> = Vec::new();
    let mut seen_addr: HashSet<String> = HashSet::new();
    let mut group_loaded: Vec<bool> = Vec::with_capacity(raw_groups.len());
    for g in &raw_groups {
        let mut add_keys: Vec<String> = Vec::new();
        for m in &g.members {
            if !seen_addr.contains(&m.key) && !add_keys.contains(&m.key) {
                add_keys.push(m.key.clone());
            }
        }
        if unique_addrs.is_empty() || unique_addrs.len() + add_keys.len() <= ROUND_CLUSTER_MAX_ADDRS {
            for key in add_keys {
                seen_addr.insert(key.clone());
                unique_addrs.push(key);
            }
            group_loaded.push(true);
        } else {
            group_loaded.push(false);
        }
    }

    let mut history: HashMap<String, HashMap<i64, HistRound>> = HashMap::new();
    for &day in &dates {
        if engine.day_info(day)?.settled == 0 {
            continue;
        }
        let found = engine.address_days(day, &unique_addrs)?;
        for (addr, day_rows) in found {
            let map = history.entry(addr).or_default();
            for r in day_rows {
                if r.len() <= 1 + f::T_LAST {
                    continue;
                }
                map.insert(
                    r[0],
                    HistRound {
                        side: net_exposure_side(&r[1..]),
                        t_first: r[1 + f::T_FIRST],
                        t_last: r[1 + f::T_LAST],
                    },
                );
            }
        }
    }
    // 兜底确保已加载历史的成员至少包含本轮记录
    for (g, &loaded) in raw_groups.iter().zip(&group_loaded) {
        if !loaded {
            continue;
        }
        for m in &g.members {
            history.entry(m.key.clone()).or_default().entry(start).or_insert(HistRound {
                side: Some(m.side),
                t_first: m.t_first,
                t_last: m.t_last,
            });
        }
    }

    // Step 3: 若一个已加载历史的时间组内人数 >= 3 且混入了偶发路人, 按历史场次重合 + 同向把真正的历史集群拆分出来, 避免稀释场次重合率
    let mut refined_groups: Vec<(usize, Vec<RoundWallet>, usize, bool)> = Vec::new();
    for (g, loaded) in raw_groups.into_iter().zip(group_loaded) {
        let k = g.members.len();
        if !loaded || k < 3 {
            refined_groups.push((g.side, g.members, g.total_members, loaded));
            continue;
        }
        let mut h_adj: Vec<Vec<usize>> = vec![Vec::new(); k];
        let mut any_hist_edge = false;
        for i in 0..k {
            let Some(ha) = history.get(&g.members[i].key) else {
                continue;
            };
            for j in (i + 1)..k {
                let Some(hb) = history.get(&g.members[j].key) else {
                    continue;
                };
                let ph = pair_hist_metrics(ha, hb, max_gap);
                // 要求至少 2 轮定向重合 + 70% 同向 + 有效 Jaccard(防止全天做市机器人仅靠 both_sync >= 2 把无关钱包串联成团)
                if ph.overlap_dir >= 2
                    && ph.same_side >= 2
                    && ph.same_rate >= 0.70
                    && (ph.jaccard >= 0.40 || (ph.both_sync >= 2 && ph.jaccard >= 0.20))
                {
                    h_adj[i].push(j);
                    h_adj[j].push(i);
                    any_hist_edge = true;
                }
            }
        }
        if !any_hist_edge {
            refined_groups.push((g.side, g.members, g.total_members, true));
            continue;
        }
        let mut visited = vec![false; k];
        let mut leftovers: Vec<RoundWallet> = Vec::new();
        for i in 0..k {
            if visited[i] {
                continue;
            }
            if h_adj[i].is_empty() {
                visited[i] = true;
                leftovers.push(g.members[i].clone());
                continue;
            }
            let mut comp = Vec::new();
            let mut stack = vec![i];
            visited[i] = true;
            while let Some(u) = stack.pop() {
                comp.push(g.members[u].clone());
                for &v in &h_adj[u] {
                    if !visited[v] {
                        visited[v] = true;
                        stack.push(v);
                    }
                }
            }
            if comp.len() >= 2 {
                // 若所有截断后的成员仍留在同一连通块, 保留截断前的总人数; 真正拆分后按子块实际人数计
                let total = if comp.len() == k { g.total_members } else { comp.len() };
                refined_groups.push((g.side, comp, total, true));
            } else {
                leftovers.extend(comp);
            }
        }
        if leftovers.len() >= 2 {
            let len = leftovers.len();
            refined_groups.push((g.side, leftovers, len, true));
        }
    }

    // Step 4: 为每个集群计算精确的本轮首尾跨度、近期场次重合度(Jaccard)、历史同向/首尾同步率并定级
    struct BuiltCluster {
        strength_rank: u8,
        jaccard_bps: usize,
        both_bps: usize,
        total_pnl: i64,
        member_count: usize,
        json: Value,
    }
    let empty_hist: HashMap<i64, HistRound> = HashMap::new();
    let mut built: Vec<BuiltCluster> = Vec::new();

    for (side, mut members, total_members, history_loaded) in refined_groups {
        let k = members.len();
        if k < 2 {
            continue;
        }
        // 选出集群中心领头钱包: 仅按多轮历史重合与同步打分, 其次按本轮盈利/买入额
        let mut link_score: Vec<f64> = vec![0.0; k];
        if history_loaded {
            for i in 0..k {
                let ha = history.get(&members[i].key).unwrap_or(&empty_hist);
                for j in (i + 1)..k {
                    let hb = history.get(&members[j].key).unwrap_or(&empty_hist);
                    let ph = pair_hist_metrics(ha, hb, max_gap);
                    if ph.overlap_dir >= 2 && ph.same_side >= 2 {
                        let s = (ph.overlap_dir as f64) * (0.5 + ph.jaccard + ph.both_sync_rate);
                        link_score[i] += s;
                        link_score[j] += s;
                    }
                }
            }
        }
        let lead_idx = (0..k)
            .max_by(|&i, &j| {
                link_score[i]
                    .total_cmp(&link_score[j])
                    .then_with(|| members[i].pnl.cmp(&members[j].pnl))
                    .then_with(|| members[i].buy.cmp(&members[j].buy))
                    .then_with(|| members[j].key.cmp(&members[i].key))
            })
            .unwrap_or(0);
        if lead_idx != 0 {
            members.swap(0, lead_idx);
        }
        let lead_hist = if history_loaded {
            history.get(&members[0].key).unwrap_or(&empty_hist).clone()
        } else {
            HashMap::new()
        };
        if history_loaded {
            members[1..].sort_by(|a, b| {
                let pa = pair_hist_metrics(&lead_hist, history.get(&a.key).unwrap_or(&empty_hist), max_gap);
                let pb = pair_hist_metrics(&lead_hist, history.get(&b.key).unwrap_or(&empty_hist), max_gap);
                let ja = if pa.overlap_all >= 2 { pa.jaccard } else { -1.0 };
                let jb = if pb.overlap_all >= 2 { pb.jaccard } else { -1.0 };
                jb.total_cmp(&ja)
                    .then_with(|| pb.both_sync.cmp(&pa.both_sync))
                    .then_with(|| pb.overlap_all.cmp(&pa.overlap_all))
                    .then_with(|| b.pnl.cmp(&a.pnl))
                    .then_with(|| a.key.cmp(&b.key))
            });
        } else {
            members[1..].sort_by(|a, b| b.pnl.cmp(&a.pnl).then_with(|| b.buy.cmp(&a.buy)).then_with(|| a.key.cmp(&b.key)));
        }

        // 仅对存在多轮历史重合的钱包对统计历史均值与定级(单轮陌生人 overlap == 1 天然同向且同步, 绝不能稀释或拉高历史定级)
        let mut pair_cnt = 0usize;
        let mut sum_overlap = 0.0;
        let mut max_overlap = 0usize;
        let mut max_dir_overlap = 0usize;
        let mut max_same_side = 0usize;
        let mut multi_jaccard_pairs = 0usize;
        let mut sum_jaccard = 0.0;
        let mut max_jaccard = 0.0f64;
        let mut multi_dir_pairs = 0usize;
        let mut sum_same_rate = 0.0;
        let mut sum_both_rate = 0.0;
        let mut sum_first_rate = 0.0;
        if history_loaded {
            for (i, ma) in members.iter().enumerate() {
                let ha = history.get(&ma.key).unwrap_or(&empty_hist);
                for mb in &members[(i + 1)..] {
                    let hb = history.get(&mb.key).unwrap_or(&empty_hist);
                    let ph = pair_hist_metrics(ha, hb, max_gap);
                    pair_cnt += 1;
                    sum_overlap += ph.overlap_all as f64;
                    if ph.overlap_all > max_overlap {
                        max_overlap = ph.overlap_all;
                    }
                    if ph.overlap_all >= 2 {
                        multi_jaccard_pairs += 1;
                        sum_jaccard += ph.jaccard;
                        if ph.jaccard > max_jaccard {
                            max_jaccard = ph.jaccard;
                        }
                    }
                    if ph.overlap_dir >= 2 {
                        multi_dir_pairs += 1;
                        if ph.overlap_dir > max_dir_overlap {
                            max_dir_overlap = ph.overlap_dir;
                        }
                        if ph.same_side > max_same_side {
                            max_same_side = ph.same_side;
                        }
                        sum_same_rate += ph.same_rate;
                        // 仅当至少 2 轮同向(除本轮外还有历史同向)才计历史同步率, 避免 1 轮巧合直接算 100%
                        if ph.same_side >= 2 {
                            sum_both_rate += ph.both_sync_rate;
                            sum_first_rate += ph.first_sync_rate;
                        }
                    }
                }
            }
        }
        let avg_overlap = if pair_cnt > 0 { sum_overlap / pair_cnt as f64 } else { 1.0 };
        let avg_jaccard = if multi_jaccard_pairs > 0 { sum_jaccard / multi_jaccard_pairs as f64 } else { 0.0 };
        let avg_same_rate = if multi_dir_pairs > 0 { sum_same_rate / multi_dir_pairs as f64 } else { 0.0 };
        let avg_both_sync_rate = if multi_dir_pairs > 0 { sum_both_rate / multi_dir_pairs as f64 } else { 0.0 };
        let avg_first_sync_rate = if multi_dir_pairs > 0 { sum_first_rate / multi_dir_pairs as f64 } else { 0.0 };

        // 全部成员共同参与过的轮次数(交集)
        let mut common_rounds = if history_loaded { 0usize } else { 1usize };
        if history_loaded {
            for &r_start in lead_hist.keys() {
                if members[1..].iter().all(|m| history.get(&m.key).is_some_and(|h| h.contains_key(&r_start))) {
                    common_rounds += 1;
                }
            }
        }

        let min_first = members.iter().map(|m| m.t_first).min().unwrap_or(0);
        let max_first = members.iter().map(|m| m.t_first).max().unwrap_or(0);
        let min_last = members.iter().map(|m| m.t_last).min().unwrap_or(0);
        let max_last = members.iter().map(|m| m.t_last).max().unwrap_or(0);
        let first_span = max_first - min_first;
        let last_span = max_last - min_last;
        let total_pnl: i64 = members.iter().map(|m| m.pnl).sum();
        let total_buy: i64 = members.iter().map(|m| m.buy).sum();

        // 强度定级: 严格要求多轮定向历史交叉验证(且至少多轮同向), 单轮巧合/历史反向/纯对冲轮绝不误报为高置信集群
        let (strength, strength_label, strength_rank) = if history_loaded
            && max_dir_overlap >= 3
            && max_same_side >= 3
            && avg_same_rate >= 0.70
            && (avg_jaccard >= 0.50 || avg_both_sync_rate >= 0.50 || avg_first_sync_rate >= 0.50)
        {
            ("high", "高度疑似集群", 3u8)
        } else if history_loaded
            && max_dir_overlap >= 2
            && max_same_side >= 2
            && avg_same_rate >= 0.65
            && (avg_jaccard >= 0.28 || avg_both_sync_rate >= 0.35 || avg_first_sync_rate >= 0.35)
        {
            ("mid", "中度疑似集群", 2u8)
        } else {
            ("round_only", "仅本轮首尾时间贴近", 1u8)
        };

        let lead = &members[0];
        let members_json: Vec<Value> = members
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                let (hist_rounds, overlap_lead, jaccard_lead, same_lead, both_lead, first_gap, last_gap) = if !history_loaded {
                    (None, 1usize, None, None, 1usize, m.t_first - lead.t_first, m.t_last - lead.t_last)
                } else {
                    let mh = history.get(&m.key).unwrap_or(&empty_hist);
                    let h_len = mh.len();
                    if idx == 0 {
                        (Some(h_len), h_len, Some(1.0), Some(1.0), h_len, 0i64, 0i64)
                    } else {
                        let ph = pair_hist_metrics(&lead_hist, mh, max_gap);
                        (
                            Some(h_len),
                            ph.overlap_all,
                            if ph.overlap_all >= 2 { Some(ph.jaccard) } else { None },
                            if ph.overlap_dir >= 2 { Some(ph.same_rate) } else { None },
                            ph.both_sync,
                            m.t_first - lead.t_first,
                            m.t_last - lead.t_last,
                        )
                    }
                };
                json!({
                    "address": m.address,
                    "isLead": idx == 0,
                    "pnl": m.pnl,
                    "buy": m.buy,
                    "tFirst": m.t_first,
                    "tLast": m.t_last,
                    "fills": m.fills,
                    "firstGapFromLead": first_gap,
                    "lastGapFromLead": last_gap,
                    "histRounds": hist_rounds,
                    "overlapWithLead": overlap_lead,
                    "jaccardWithLead": jaccard_lead,
                    "sameRateWithLead": same_lead,
                    "bothSyncWithLead": both_lead,
                })
            })
            .collect();

        built.push(BuiltCluster {
            strength_rank,
            jaccard_bps: if multi_jaccard_pairs > 0 { (avg_jaccard * 1000.0).round() as usize } else { 0 },
            both_bps: if multi_dir_pairs > 0 { (avg_both_sync_rate * 1000.0).round() as usize } else { 0 },
            total_pnl,
            member_count: k,
            json: json!({
                "side": side,
                "strength": strength,
                "strengthLabel": strength_label,
                "historyLoaded": history_loaded,
                "memberCount": k,
                "totalMembers": total_members,
                "totalPnl": total_pnl,
                "totalBuy": total_buy,
                "firstSpan": first_span,
                "lastSpan": last_span,
                "minFirst": min_first,
                "maxFirst": max_first,
                "minLast": min_last,
                "maxLast": max_last,
                "commonRounds": common_rounds,
                "avgOverlap": avg_overlap,
                "maxOverlap": max_overlap,
                "avgJaccard": if multi_jaccard_pairs > 0 { Some(avg_jaccard) } else { None },
                "maxJaccard": if multi_jaccard_pairs > 0 { Some(max_jaccard) } else { None },
                "avgSameRate": if multi_dir_pairs > 0 { Some(avg_same_rate) } else { None },
                "avgFirstSyncRate": if multi_dir_pairs > 0 { Some(avg_first_sync_rate) } else { None },
                "avgBothSyncRate": if multi_dir_pairs > 0 { Some(avg_both_sync_rate) } else { None },
                "members": members_json,
            }),
        });
    }

    built.sort_by_key(|c| {
        (
            Reverse(c.strength_rank),
            Reverse(c.jaccard_bps),
            Reverse(c.both_bps),
            Reverse(c.total_pnl),
            Reverse(c.member_count),
        )
    });
    built.truncate(ROUND_CLUSTER_LIMIT);

    let clusters_out: Vec<Value> = built.into_iter().map(|c| c.json).collect();
    Ok(json!({
        "available": true,
        "start": start,
        "scope": scope,
        "days": days,
        "dates": date_strings,
        "maxGap": max_gap,
        "totalParticipants": total_participants,
        "directionalCount": directional_count,
        "winningDirectional": winning_directional,
        "analyzed": analyzed,
        "clusters": clusters_out,
    }))
}


