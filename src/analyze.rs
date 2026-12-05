//! 在录下来的订单簿上做统计: 市场定价准不准(校准表)、盘口有多厚(流动性)。
//!
//! 统一的口径: 某个时刻"能看到的订单簿"是那一刻之前最近的一帧, 而且不能太旧;
//! 录制有缺口的时刻不参与统计。价格一律用"吃单能成交的价格"(卖一价), 不用中间价。
//!
//! "太旧"有两层意思。一是录到这一帧的时间离要看的那一刻太远(`max_stale_ms`, 录制有缺口)。
//! 二是这一帧本身就是旧的: 每一帧除了录到它的时间, 还带着交易所标的"盘口最后更新的时间";
//! 接口偶尔会把一份旧盘口当成新的反复给出来, 这时录到的时间一直在走, 来源时间却停在原地。
//! 开盘之后盘口每秒都在变, 两个时间正常只差零点几秒, 差得太多(`max_lag_ms`)的帧不用 —— 见 [`Replay::with_max_lag`]。

use serde_json::{json, Value};

use crate::api::RoundResult;
use crate::book::{fee_usdt, Book, Outcome};
use crate::store::{Snapshot, Store, StoredRound};

/// 订单簿超过这么久没更新就当作"这一刻没录到"。
pub const DEFAULT_MAX_STALE_MS: i64 = 3000;

/// 开盘之后录到的一帧, 交易所标的更新时间比录到它的时间早了这么多, 就当作接口给的是一份旧盘口, 这一帧不用。
/// 实测开盘后这个差一般是 0.1 ~ 0.6 秒, 几千帧里最大的 3 秒多; 10 秒留足了余地。
pub const DEFAULT_MAX_LAG_MS: i64 = 10_000;

/// 一轮和它的全部订单簿, 回放用。
pub struct Replay {
    pub round: StoredRound,
    /// 能用的帧(来源时间太旧的已经拿掉了), 按录到的时间排
    pub snaps: Vec<Snapshot>,
    /// 开盘前一般隔多久录一帧(毫秒)。开盘前录得比开盘后稀(默认 5 秒一次), 判断"太旧"时要把它算进去。
    lead_gap_ms: i64,
    /// 因为来源时间太旧被拿掉的帧数
    pub stale_frames: usize,
}

impl Replay {
    /// 按默认的界限(命令行上 --max-lag 的默认值)。
    #[cfg(test)]
    pub fn new(round: StoredRound, snaps: Vec<Snapshot>) -> Replay {
        Replay::with_max_lag(round, snaps, DEFAULT_MAX_LAG_MS)
    }

    /// `max_lag_ms`: 开盘之后录到的帧, 来源时间(交易所标的更新时间)比录到的时间早了这么多以上的拿掉, 之后的统计和回测
    /// 都当它没录到; 0 表示不检查。
    ///
    /// - 两边的钟可能有固定的偏差(机器的时间没对准), 所以比的不是差的绝对值, 而是它比这一轮里最小的那个差多出多少。
    /// - 只管开盘之后录到的帧: 开盘前挂单的人少, 盘口十几秒不变是常事, 来源时间旧不说明问题。
    /// - 没有来源时间的帧(接口没给)没法判断, 留着。
    pub fn with_max_lag(round: StoredRound, mut snaps: Vec<Snapshot>, max_lag_ms: i64) -> Replay {
        let start_ms = round.start * 1000;
        let mut stale_frames = 0;
        let lag = |snap: &Snapshot| (snap.upd_ms > 0).then(|| snap.recv_ms - snap.upd_ms);
        if let (true, Some(least)) = (max_lag_ms > 0, snaps.iter().filter_map(lag).min()) {
            let before = snaps.len();
            snaps.retain(|snap| snap.recv_ms < start_ms || lag(snap).is_none_or(|lag| lag - least <= max_lag_ms));
            stale_frames = before - snaps.len();
        }
        let mut gaps: Vec<i64> = snaps
            .windows(2)
            .filter(|pair| pair[1].recv_ms < start_ms)
            .map(|pair| pair[1].recv_ms - pair[0].recv_ms)
            .collect();
        gaps.sort_unstable();
        let lead_gap_ms = gaps.get(gaps.len() / 2).copied().unwrap_or(0);
        Replay { round, snaps, lead_gap_ms, stale_frames }
    }

    pub fn scale(&self) -> u16 {
        self.round.scale()
    }

    pub fn start_ms(&self) -> i64 {
        self.round.start * 1000
    }

    pub fn end_ms(&self) -> i64 {
        self.round.end * 1000
    }

    /// 时刻 `at_ms` 之前(含)最近的一帧是第几个。
    pub fn index_at(&self, at_ms: i64) -> Option<usize> {
        let after = self.snaps.partition_point(|snap| snap.recv_ms <= at_ms);
        after.checked_sub(1)
    }

    /// 从 `from_ms` 到 `to_ms` 这段时间没有新的一帧, 算不算录制有缺口。
    /// 开盘后超过 `max_stale_ms` 就算; 开盘前本来就录得稀, 再让出一个采样间隔。
    fn covered(&self, from_ms: i64, to_ms: i64, max_stale_ms: i64) -> bool {
        if to_ms - from_ms <= max_stale_ms {
            return true;
        }
        let start_ms = self.start_ms();
        from_ms < start_ms
            && to_ms.min(start_ms) - from_ms <= max_stale_ms + self.lead_gap_ms
            && to_ms - start_ms <= max_stale_ms
    }

    /// 时刻 `at_ms` 能看到的订单簿; 最近一帧太旧(录制有缺口)就算没有。
    pub fn at(&self, at_ms: i64, max_stale_ms: i64) -> Option<&Snapshot> {
        let snap = &self.snaps[self.index_at(at_ms)?];
        self.covered(snap.recv_ms, at_ms, max_stale_ms).then_some(snap)
    }

    /// 时刻 `at_ms` 或之后的第一帧(下单要过一会儿才到交易所, 成交按那时的订单簿算);
    /// 要等太久(录制有缺口)就算没有。
    pub fn first_from(&self, at_ms: i64, max_stale_ms: i64) -> Option<&Snapshot> {
        let index = self.snaps.partition_point(|snap| snap.recv_ms < at_ms);
        self.snaps.get(index).filter(|snap| self.covered(at_ms, snap.recv_ms, max_stale_ms))
    }
}

/// 逐轮读出一段时间里的录制数据, 交给 `visit`, 返回一共读了几轮。一次只在内存里放一轮。
/// 每读一轮之前先问一下 `keep_going`: 它说不了就停下, 返回 `None`。`max_lag_ms` 见 [`Replay::with_max_lag`]。
pub fn for_each_round_while(
    store: &Store,
    series: &str,
    (from, to): (i64, i64),
    max_lag_ms: i64,
    keep_going: impl Fn() -> bool,
    mut visit: impl FnMut(Replay),
) -> crate::store::Result<Option<usize>> {
    let rounds = store.rounds(series, from, to)?;
    let mut count = 0;
    for round in rounds {
        if !keep_going() {
            return Ok(None);
        }
        let snaps = store.snapshots(round.market_id)?;
        if snaps.is_empty() {
            continue;
        }
        count += 1;
        visit(Replay::with_max_lag(round, snaps, max_lag_ms));
    }
    Ok(Some(count))
}

/// 用卖一价买 1 USDT 的某个方向, 持有到结算, 净赚多少(已扣吃单手续费)。
pub fn settle_return(price: f64, fee_bps: u32, payout: f64) -> f64 {
    let net_shares = (1.0 - fee_usdt(price, 1.0, fee_bps) / price) / price;
    net_shares * payout - 1.0
}

/// 累加器: 个数、均值、标准误。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moments {
    pub n: u64,
    sum: f64,
    sum_sq: f64,
}

impl Moments {
    pub fn add(&mut self, value: f64) {
        self.n += 1;
        self.sum += value;
        self.sum_sq += value * value;
    }

    pub fn mean(&self) -> Option<f64> {
        (self.n > 0).then(|| self.sum / self.n as f64)
    }

    /// 均值的标准误(样本不足两个时没有)。
    pub fn std_err(&self) -> Option<f64> {
        if self.n < 2 {
            return None;
        }
        let n = self.n as f64;
        let variance = ((self.sum_sq - self.sum * self.sum / n) / (n - 1.0)).max(0.0);
        Some((variance / n).sqrt())
    }
}

/// 校准表里的一格: 收盘前某个时刻、卖一价落在某个区间的那些买入机会。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    /// 样本数(一轮里每个方向最多算一次)
    pub n: u64,
    /// 赢的次数(平局算半次)
    pub wins: f64,
    price_sum: f64,
    /// 每投入 1 USDT 的盈亏
    pub ret: Moments,
}

impl Cell {
    pub fn win_rate(&self) -> Option<f64> {
        (self.n > 0).then(|| self.wins / self.n as f64)
    }

    pub fn avg_price(&self) -> Option<f64> {
        (self.n > 0).then(|| self.price_sum / self.n as f64)
    }
}

#[derive(Clone, Debug)]
pub struct Spec {
    /// 收盘前多少秒看一眼(从大到小)
    pub checkpoints: Vec<i64>,
    /// 价格分几档(10 就是每 0.1 一档)
    pub buckets: usize,
    pub max_stale_ms: i64,
    /// 流动性统计里试着吃多大的单(USDT)
    pub budgets: Vec<f64>,
}

impl Default for Spec {
    fn default() -> Spec {
        Spec {
            checkpoints: vec![240, 180, 120, 90, 60, 45, 30, 20, 10, 5],
            buckets: 10,
            max_stale_ms: DEFAULT_MAX_STALE_MS,
            budgets: vec![100.0, 500.0, 2000.0],
        }
    }
}

/// 某个检查点的流动性样本(每轮每个方向一个)。
#[derive(Clone, Debug, Default)]
struct LiquiditySamples {
    spread: Vec<f64>,
    top: Vec<f64>,
    depth_2c: Vec<f64>,
    depth_5c: Vec<f64>,
    /// 每个下单金额: 吃满时均价比卖一价高出多少
    slip: Vec<Vec<f64>>,
    /// 每个下单金额: 有多少次盘口不够吃满
    short: Vec<u64>,
    /// 有多少次这个方向根本没有卖盘
    no_ask: u64,
    seen: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiquidityRow {
    pub checkpoint: i64,
    pub samples: u64,
    /// 买卖价差的中位数(价格单位)
    pub spread: Option<f64>,
    /// 卖一档挂单量的中位数(份)
    pub top: Option<f64>,
    /// 卖一价往上 0.02 / 0.05 以内挂单量的中位数(份)
    pub depth_2c: Option<f64>,
    pub depth_5c: Option<f64>,
    /// 每个下单金额: (吃满时均价比卖一价高出多少的中位数, 吃不满的比例)
    pub slip: Vec<(Option<f64>, f64)>,
    /// 没有卖盘的比例
    pub no_ask: f64,
}

pub struct Analysis {
    pub spec: Spec,
    /// 有数据的轮数
    pub rounds: u64,
    /// 其中已经结算、能算胜负的
    pub resolved: u64,
    pub up: u64,
    pub down: u64,
    pub ties: u64,
    pub first_start: Option<i64>,
    pub last_start: Option<i64>,
    /// 这些轮次里, 因为来源时间太旧没有用的帧数(见 `Replay::with_max_lag`)
    pub stale_frames: u64,
    /// 已结算的轮次里, 接口没给吃单费率、回报按估的费率算的轮数
    pub guessed_fees: u64,
    /// cells[检查点][价格档]
    pub cells: Vec<Vec<Cell>>,
    liquidity: Vec<LiquiditySamples>,
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let middle = values.len() / 2;
    Some(if values.len() % 2 == 1 { values[middle] } else { (values[middle - 1] + values[middle]) / 2.0 })
}

impl Analysis {
    pub fn new(spec: Spec) -> Analysis {
        let cells = vec![vec![Cell::default(); spec.buckets.max(1)]; spec.checkpoints.len()];
        let liquidity = spec
            .checkpoints
            .iter()
            .map(|_| LiquiditySamples {
                slip: vec![Vec::new(); spec.budgets.len()],
                short: vec![0; spec.budgets.len()],
                ..LiquiditySamples::default()
            })
            .collect();
        Analysis {
            spec,
            rounds: 0,
            resolved: 0,
            up: 0,
            down: 0,
            ties: 0,
            first_start: None,
            last_start: None,
            stale_frames: 0,
            guessed_fees: 0,
            cells,
            liquidity,
        }
    }

    /// 价格(第几档 / 一共多少档)落在第几个价格区间。用整数算, 免得 0.3 这样的边界值被浮点误差算到隔壁去。
    pub fn bucket_of(&self, tick: u16, scale: u16) -> usize {
        let buckets = self.spec.buckets.max(1);
        (tick as usize * buckets / scale.max(1) as usize).min(buckets - 1)
    }

    pub fn add(&mut self, replay: &Replay) {
        self.rounds += 1;
        self.stale_frames += replay.stale_frames as u64;
        self.first_start = Some(self.first_start.map_or(replay.round.start, |first| first.min(replay.round.start)));
        self.last_start = Some(self.last_start.map_or(replay.round.start, |last| last.max(replay.round.start)));
        match replay.round.result {
            Some(RoundResult::Up) => self.up += 1,
            Some(RoundResult::Down) => self.down += 1,
            Some(RoundResult::Tie) => self.ties += 1,
            None => {}
        }
        if replay.round.result.is_some() {
            self.resolved += 1;
            if !replay.round.fee_known {
                self.guessed_fees += 1;
            }
        }
        let scale = replay.scale();
        let length_s = replay.round.end - replay.round.start;
        for (index, &checkpoint) in self.spec.checkpoints.clone().iter().enumerate() {
            if checkpoint <= 0 || checkpoint >= length_s {
                continue;
            }
            let Some(snap) = replay.at(replay.end_ms() - checkpoint * 1000, self.spec.max_stale_ms) else {
                continue;
            };
            for outcome in [Outcome::Up, Outcome::Down] {
                self.add_liquidity(index, &snap.book, outcome, scale);
                let (Some(ask), Some(result)) = (snap.book.best_ask_for(outcome, scale), replay.round.result) else {
                    continue;
                };
                let price = ask.tick as f64 / scale as f64;
                let payout = result.payout(outcome);
                let bucket = self.bucket_of(ask.tick, scale);
                let cell = &mut self.cells[index][bucket];
                cell.n += 1;
                cell.wins += payout;
                cell.price_sum += price;
                cell.ret.add(settle_return(price, replay.round.fee_bps, payout));
            }
        }
    }

    fn add_liquidity(&mut self, index: usize, book: &Book, outcome: Outcome, scale: u16) {
        let budgets = self.spec.budgets.clone();
        let samples = &mut self.liquidity[index];
        samples.seen += 1;
        let Some(ask) = book.best_ask_for(outcome, scale) else {
            samples.no_ask += 1;
            return;
        };
        let best = ask.tick as f64 / scale as f64;
        if let Some(bid) = book.best_bid_for(outcome, scale) {
            samples.spread.push((ask.tick as f64 - bid.tick as f64) / scale as f64);
        }
        samples.top.push(ask.shares());
        let ticks = |cents: f64| (cents * scale as f64 / 100.0).round() as u16;
        samples.depth_2c.push(book.depth_shares(outcome, scale, true, ticks(2.0)));
        samples.depth_5c.push(book.depth_shares(outcome, scale, true, ticks(5.0)));
        for (slot, budget) in budgets.iter().enumerate() {
            let fill = book.buy(outcome, scale, *budget, None, 0);
            if fill.cost + 1e-6 < *budget {
                samples.short[slot] += 1;
            } else {
                samples.slip[slot].push(fill.avg_price() - best);
            }
        }
    }

    pub fn liquidity(&self) -> Vec<LiquidityRow> {
        self.spec
            .checkpoints
            .iter()
            .zip(&self.liquidity)
            .map(|(&checkpoint, samples)| {
                let mut samples = samples.clone();
                let with_ask = samples.seen - samples.no_ask;
                let ratio = |count: u64, total: u64| if total > 0 { count as f64 / total as f64 } else { 0.0 };
                LiquidityRow {
                    checkpoint,
                    samples: samples.seen,
                    spread: median(&mut samples.spread),
                    top: median(&mut samples.top),
                    depth_2c: median(&mut samples.depth_2c),
                    depth_5c: median(&mut samples.depth_5c),
                    slip: samples
                        .slip
                        .iter_mut()
                        .zip(&samples.short)
                        .map(|(values, short)| (median(values), ratio(*short, with_ask)))
                        .collect(),
                    no_ask: ratio(samples.no_ask, samples.seen),
                }
            })
            .collect()
    }

    /// 每个价格档的下界, 例如 10 档时是 0.0, 0.1, ...
    pub fn bucket_floor(&self, bucket: usize) -> f64 {
        bucket as f64 / self.spec.buckets.max(1) as f64
    }

    pub fn to_json(&self) -> Value {
        let buckets = self.spec.buckets.max(1);
        let calibration: Vec<Value> = self
            .spec
            .checkpoints
            .iter()
            .zip(&self.cells)
            .map(|(checkpoint, row)| {
                let cells: Vec<Value> = row
                    .iter()
                    .enumerate()
                    .map(|(bucket, cell)| {
                        json!({
                            "from": self.bucket_floor(bucket),
                            "to": (bucket + 1) as f64 / buckets as f64,
                            "n": cell.n,
                            "wins": cell.wins,
                            "winRate": cell.win_rate(),
                            "avgPrice": cell.avg_price(),
                            "ret": cell.ret.mean(),
                            "retErr": cell.ret.std_err(),
                        })
                    })
                    .collect();
                json!({"secondsLeft": checkpoint, "cells": cells})
            })
            .collect();
        let liquidity: Vec<Value> = self
            .liquidity()
            .iter()
            .map(|row| {
                let slip: Vec<Value> = row
                    .slip
                    .iter()
                    .zip(&self.spec.budgets)
                    .map(|((slip, short), budget)| json!({"budget": budget, "slip": slip, "short": short}))
                    .collect();
                json!({
                    "secondsLeft": row.checkpoint,
                    "samples": row.samples,
                    "spread": row.spread,
                    "top": row.top,
                    "depth2c": row.depth_2c,
                    "depth5c": row.depth_5c,
                    "slip": slip,
                    "noAsk": row.no_ask,
                })
            })
            .collect();
        json!({
            "rounds": self.rounds,
            "resolved": self.resolved,
            "up": self.up,
            "down": self.down,
            "ties": self.ties,
            "firstStart": self.first_start,
            "lastStart": self.last_start,
            "buckets": buckets,
            "maxStaleMs": self.spec.max_stale_ms,
            "staleFrames": self.stale_frames,
            "guessedFees": self.guessed_fees,
            "calibration": calibration,
            "liquidity": liquidity,
        })
    }
}

/// 一轮里每秒一个点的盘口走势, 给回放用。
pub fn series_json(replay: &Replay, max_stale_ms: i64, before_s: i64, after_s: i64) -> Value {
    let scale = replay.scale();
    let price = |tick: u16| tick as f64 / scale as f64;
    let ticks = |cents: f64| (cents * scale as f64 / 100.0).round() as u16;
    let mut points = Vec::new();
    for second in -before_s..=(replay.round.end - replay.round.start + after_s) {
        let at_ms = replay.start_ms() + second * 1000;
        let Some(snap) = replay.at(at_ms, max_stale_ms) else {
            continue;
        };
        let (bid, ask) = (snap.book.best_bid(), snap.book.best_ask());
        points.push(json!({
            "t": second,
            "bid": bid.map(|level| price(level.tick)),
            "ask": ask.map(|level| price(level.tick)),
            "bidSize": bid.map(|level| level.shares()),
            "askSize": ask.map(|level| level.shares()),
            "bidDepth": snap.book.depth_shares(Outcome::Up, scale, false, ticks(5.0)),
            "askDepth": snap.book.depth_shares(Outcome::Up, scale, true, ticks(5.0)),
        }));
    }
    json!(points)
}

/// 某一刻完整的订单簿(两边都从最优价排起)。
pub fn ladder_json(book: &Book, scale: u16) -> Value {
    let level = |level: &crate::book::Level| json!([level.tick as f64 / scale as f64, level.shares()]);
    json!({
        "bids": book.bids.iter().rev().map(level).collect::<Vec<_>>(),
        "asks": book.asks.iter().map(level).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::store::tests::book;

    pub const START: i64 = 1_796_286_900;

    pub fn round(start: i64, result: Option<RoundResult>) -> StoredRound {
        StoredRound {
            series: "btc-updown-5m".into(),
            start,
            end: start + 300,
            market_id: start / 300,
            title: String::new(),
            precision: 2,
            fee_bps: 200,
            fee_known: true,
            status: "RESOLVED".into(),
            start_price: Some(56000.0),
            end_price: Some(56010.0),
            result,
            frames: None,
            first_ms: None,
            last_ms: None,
            gap_ms: None,
        }
    }

    /// 每秒一帧的回放; `quote(第几秒)` 给出 (买一档, 卖一档), 每档挂 `size` 份。
    pub fn replay(start: i64, result: Option<RoundResult>, size: u64, quote: impl Fn(i64) -> (u16, u16)) -> Replay {
        let snaps = (0..=300)
            .map(|second| {
                let (bid, ask) = quote(second);
                Snapshot {
                    recv_ms: start * 1000 + second * 1000 + 150,
                    upd_ms: start * 1000 + second * 1000,
                    book: book(&[(bid - 1, size * 100), (bid, size * 100)], &[(ask, size * 100), (ask + 1, size * 100)]),
                }
            })
            .collect();
        Replay::new(round(start, result), snaps)
    }

    /// 第 `second` 秒录到的一帧(开盘前是负数), 来源时间比录到的时间早 `lag_ms`(None: 接口没给来源时间)。
    fn frame(second: i64, lag_ms: Option<i64>) -> Snapshot {
        let recv_ms = START * 1000 + second * 1000 + 150;
        Snapshot { recv_ms, upd_ms: lag_ms.map_or(0, |lag| recv_ms - lag), book: book(&[(49, 1000)], &[(51, 1000)]) }
    }

    fn seconds(replay: &Replay) -> Vec<i64> {
        replay.snaps.iter().map(|snap| (snap.recv_ms - START * 1000 - 150) / 1000).collect()
    }

    #[test]
    fn frames_with_an_old_source_time_are_set_aside() {
        // 接口从第 100 秒起把同一份旧盘口当成新的反复给: 录到的时间照常走, 来源时间停在第 100 秒
        let stuck = |second: i64| frame(second, Some(if (100..200).contains(&second) { 150 + (second - 100) * 1000 } else { 150 }));
        let snaps: Vec<Snapshot> = (-20..=300).map(stuck).collect();
        let replay = Replay::new(round(START, None), snaps.clone());
        // 来源时间比录到的时间早出 10 秒以上的帧拿掉: 第 111 ~ 199 秒
        assert_eq!(replay.stale_frames, 89);
        assert_eq!(seconds(&replay), (-20..=110).chain(200..=300).collect::<Vec<_>>());
        let base = START * 1000;
        // 之后这些时刻就和没录到一样: 旧盘口不会被当成那一刻的盘口(最后一帧可信的在第 110 秒, 再过 3 秒就不算数了)
        assert_eq!(replay.at(base + 112_000, 3000).unwrap().recv_ms, base + 110_150);
        assert!(replay.at(base + 150_000, 3000).is_none());
        assert!(replay.first_from(base + 150_000, 3000).is_none());
        assert_eq!(replay.at(base + 200_500, 3000).unwrap().recv_ms, base + 200_150);
        // 界限可以调; 0 是不检查
        let loose = Replay::with_max_lag(round(START, None), snaps.clone(), 60_000);
        assert_eq!((loose.stale_frames, loose.snaps.len()), (39, 321 - 39));
        let unchecked = Replay::with_max_lag(round(START, None), snaps.clone(), 0);
        assert_eq!((unchecked.stale_frames, unchecked.snaps.len()), (0, 321));
        assert_eq!(unchecked.at(base + 150_000, 3000).unwrap().recv_ms, base + 149_150);
        // 刚好 10 秒的还留着, 多 1 毫秒就不留
        let edge = |extra: i64| Replay::new(round(START, None), vec![frame(0, Some(150)), frame(1, Some(10_150 + extra))]).stale_frames;
        assert_eq!((edge(0), edge(1)), (0, 1));

        // 开盘前挂单的人少, 盘口十几秒、几十秒不变是常事: 开盘前录到的帧不管
        let quiet: Vec<Snapshot> = (-20..=10).map(|second| frame(second, Some(if second < 0 { 45_000 } else { 200 }))).collect();
        let replay = Replay::new(round(START, None), quiet);
        assert_eq!((replay.stale_frames, replay.snaps.len()), (0, 31));

        // 两边的钟有固定的偏差(这里是这台机器快了 40 秒): 比的是比最小的那个差多出多少, 不会把所有帧都当成旧的
        let skewed: Vec<Snapshot> = (0..=60).map(|second| frame(second, Some(40_000 + if second == 30 { 12_000 } else { second % 5 * 100 }))).collect();
        let replay = Replay::new(round(START, None), skewed);
        assert_eq!(replay.stale_frames, 1);
        assert!(!seconds(&replay).contains(&30));
        // 机器的钟慢了也一样(来源时间比录到的时间还"晚")
        let behind: Vec<Snapshot> = (0..=60).map(|second| frame(second, Some(-40_000 + if second == 30 { 12_000 } else { 0 }))).collect();
        assert_eq!(Replay::new(round(START, None), behind).stale_frames, 1);

        // 接口没给来源时间的帧没法判断, 留着; 全都没有时什么也不拿掉
        let unknown: Vec<Snapshot> = (0..=20).map(|second| frame(second, if second % 2 == 0 { None } else { Some(200) })).collect();
        assert_eq!(Replay::new(round(START, None), unknown).stale_frames, 0);
        let blank: Vec<Snapshot> = (0..=20).map(|second| frame(second, None)).collect();
        assert_eq!(Replay::new(round(START, None), blank).snaps.len(), 21);

        // 统计里记着一共有多少帧没用
        let mut analysis = Analysis::new(Spec::default());
        analysis.add(&Replay::new(round(START, None), snaps.clone()));
        analysis.add(&Replay::new(round(START + 300, None), (0..=300).map(|second| frame(second + 300, Some(150))).collect()));
        assert_eq!(analysis.stale_frames, 89);
        assert_eq!(analysis.to_json()["staleFrames"], 89);
    }

    #[test]
    fn replay_finds_the_visible_book() {
        let replay = replay(START, None, 10, |second| (40 + (second / 100) as u16, 60));
        let base = START * 1000;
        assert!(replay.at(base, 3000).is_none(), "第一帧还没到");
        assert_eq!(replay.at(base + 150, 3000).unwrap().recv_ms, base + 150);
        assert_eq!(replay.at(base + 1149, 3000).unwrap().recv_ms, base + 150);
        assert_eq!(replay.at(base + 250_500, 3000).unwrap().book.best_bid().unwrap().tick, 42);
        assert!(replay.at(base + 305_000, 3000).is_none(), "最后一帧已经太旧");
        assert_eq!(replay.at(base + 305_000, 10_000).unwrap().recv_ms, base + 300_150);
        assert_eq!(replay.first_from(base + 151, 3000).unwrap().recv_ms, base + 1150);
        assert_eq!(replay.first_from(base + 150, 3000).unwrap().recv_ms, base + 150);
        assert!(replay.first_from(base + 300_151, 3000).is_none());
        assert!(replay.first_from(base - 5000, 3000).is_none(), "等太久也不算");
    }

    #[test]
    fn sparse_frames_before_the_open_are_not_gaps() {
        let base = START * 1000;
        // 开盘前每 5 秒一帧(-300 秒起), 开盘后每秒一帧
        let frame = |ms: i64| Snapshot { recv_ms: base + ms, upd_ms: base + ms, book: book(&[(49, 1000)], &[(51, 1000)]) };
        let mut snaps: Vec<Snapshot> = (0..60).map(|index| frame(-299_800 + index * 5000)).collect();
        snaps.extend((0..=300).map(|second| frame(second * 1000 + 150)));
        let replay = Replay::new(round(START, None), snaps);
        assert_eq!(replay.lead_gap_ms, 5000);
        // 开盘前: 上一帧在 4.8 秒前也算数
        assert_eq!(replay.at(base - 280_000, 3000).unwrap().recv_ms, base - 284_800);
        assert_eq!(replay.at(base, 3000).unwrap().recv_ms, base - 4_800);
        assert!(replay.at(base - 300_000, 3000).is_none(), "还没开始录");
        // 开盘后还是按 3 秒算
        assert_eq!(replay.at(base + 3_100, 3000).unwrap().recv_ms, base + 3_150 - 1000);
        // 开盘前下的单, 等到下一帧(最多一个采样间隔)成交
        assert_eq!(replay.first_from(base - 284_000, 3000).unwrap().recv_ms, base - 279_800);

        // 开盘前少录了几帧: 缺口照样认得出来
        let mut holey = Replay::new(round(START, None), replay.snaps.clone());
        holey.snaps.retain(|snap| !(-200_000..-100_000).contains(&(snap.recv_ms - base)));
        assert!(holey.at(base - 150_000, 3000).is_none());
        assert!(holey.first_from(base - 190_000, 3000).is_none());
        assert_eq!(holey.at(base - 197_000, 3000).unwrap().recv_ms, base - 204_800);
        assert!(holey.at(base - 196_000, 3000).is_none(), "超过一个采样间隔加 3 秒");

        // 开盘后头几秒没录到: 开盘前的那一帧不能一直用下去
        let mut late = Replay::new(round(START, None), replay.snaps.clone());
        late.snaps.retain(|snap| !(0..10_000).contains(&(snap.recv_ms - base)));
        assert_eq!(late.at(base + 2_000, 3000).unwrap().recv_ms, base - 4_800);
        assert!(late.at(base + 4_000, 3000).is_none());
        assert!(late.first_from(base - 1_000, 3000).is_none(), "下一帧在开盘 10 秒之后");
    }

    #[test]
    fn settle_return_accounts_for_the_fee() {
        // 0.50 买入: 1 USDT 买到 2 份, 手续费扣 2% 的份额, 赢了拿回 1.96
        assert!((settle_return(0.5, 200, 1.0) - 0.96).abs() < 1e-12);
        assert!((settle_return(0.5, 200, 0.0) + 1.0).abs() < 1e-12);
        assert!((settle_return(0.5, 200, 0.5) + 0.02).abs() < 1e-12);
        // 0.80 买入: 费率乘的是 min(p, 1-p) = 0.2
        let expected = (1.0 - 0.02 * 0.2 / 0.8) / 0.8 - 1.0;
        assert!((settle_return(0.8, 200, 1.0) - expected).abs() < 1e-12);
        assert!((settle_return(0.8, 0, 1.0) - 0.25).abs() < 1e-12);
    }

    #[test]
    fn moments() {
        let mut moments = Moments::default();
        assert_eq!((moments.mean(), moments.std_err()), (None, None));
        for value in [1.0, 2.0, 3.0, 4.0] {
            moments.add(value);
        }
        assert_eq!(moments.mean(), Some(2.5));
        // 样本标准差 1.29099, 标准误 = 1.29099 / 2
        assert!((moments.std_err().unwrap() - 0.6454972).abs() < 1e-6);
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&mut [4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(&mut []), None);
    }

    #[test]
    fn calibration_counts_each_side_once_per_round() {
        let mut analysis = Analysis::new(Spec { checkpoints: vec![60, 10, 400], buckets: 10, ..Spec::default() });
        // 三轮: Up 的卖一价 0.72, 其中两轮 Up 赢
        for (index, result) in [RoundResult::Up, RoundResult::Up, RoundResult::Down].into_iter().enumerate() {
            analysis.add(&replay(START + index as i64 * 300, Some(result), 10, |_| (70, 72)));
        }
        // 一轮还没结算: 只进流动性, 不进校准
        analysis.add(&replay(START + 900, None, 10, |_| (70, 72)));
        assert_eq!((analysis.rounds, analysis.resolved, analysis.up, analysis.down), (4, 3, 2, 1));

        let up_cell = analysis.cells[0][7];
        assert_eq!(up_cell.n, 3);
        assert_eq!(up_cell.wins, 2.0);
        assert!((up_cell.avg_price().unwrap() - 0.72).abs() < 1e-12);
        assert!((up_cell.win_rate().unwrap() - 2.0 / 3.0).abs() < 1e-12);
        let win = settle_return(0.72, 200, 1.0);
        assert!((up_cell.ret.mean().unwrap() - (2.0 * win - 1.0) / 3.0).abs() < 1e-12);
        // Down 的卖一价是 1 - 0.70 = 0.30, 三轮里赢一轮
        let down_cell = analysis.cells[0][3];
        assert_eq!((down_cell.n, down_cell.wins), (3, 1.0));
        assert!((down_cell.avg_price().unwrap() - 0.30).abs() < 1e-12);
        // 第二个检查点同样有数; 超出这一轮长度的检查点没有
        assert_eq!(analysis.cells[1][7].n, 3);
        assert!(analysis.cells[2].iter().all(|cell| cell.n == 0));
        assert_eq!(analysis.bucket_of(99, 100), 9);
        assert_eq!(analysis.bucket_of(100, 100), 9);
        assert_eq!(analysis.bucket_of(5, 100), 0);
        assert_eq!(analysis.bucket_of(999, 1000), 9);
        for tick in 1..100u16 {
            assert_eq!(analysis.bucket_of(tick, 100), tick as usize / 10, "{tick}");
        }

        let json = analysis.to_json();
        assert_eq!(json["calibration"][0]["secondsLeft"], 60);
        assert_eq!(json["calibration"][0]["cells"][7]["n"], 3);
        assert_eq!(json["calibration"][0]["cells"][0]["winRate"], Value::Null);
        assert_eq!(json["resolved"], 3);
    }

    #[test]
    fn stale_moments_are_left_out() {
        let mut analysis = Analysis::new(Spec { checkpoints: vec![60, 10], ..Spec::default() });
        let mut holey = replay(START, Some(RoundResult::Up), 10, |_| (70, 72));
        // 收盘前 70 秒到 50 秒之间没录到
        holey.snaps.retain(|snap| {
            let second = (snap.recv_ms - START * 1000) / 1000;
            !(230..=250).contains(&second)
        });
        analysis.add(&holey);
        assert!(analysis.cells[0].iter().all(|cell| cell.n == 0));
        assert_eq!(analysis.cells[1][7].n, 1);
        let liquidity = analysis.liquidity();
        assert_eq!((liquidity[0].samples, liquidity[1].samples), (0, 2));
    }

    #[test]
    fn liquidity_reports_medians() {
        let mut analysis = Analysis::new(Spec { checkpoints: vec![60], budgets: vec![2.0, 5.0, 1000.0], ..Spec::default() });
        // 每档 10 份: 卖一 0.72、卖二 0.73; 买一 0.70、买二 0.69
        analysis.add(&replay(START, Some(RoundResult::Up), 10, |_| (70, 72)));
        let row = &analysis.liquidity()[0];
        assert_eq!(row.samples, 2);
        assert!((row.spread.unwrap() - 0.02).abs() < 1e-12);
        assert_eq!(row.top, Some(10.0));
        assert_eq!(row.depth_2c, Some(20.0));
        assert_eq!(row.no_ask, 0.0);
        // 2 USDT 两个方向都是一档就吃得下
        assert!(row.slip[0].0.unwrap().abs() < 1e-12 && row.slip[0].1 == 0.0);
        // 5 USDT: Up 一档够(10 份 × 0.72), Down 要吃到第二档(3 USDT @0.30 + 2 USDT @0.31)
        let down_avg = 5.0 / (10.0 + 2.0 / 0.31);
        assert!((row.slip[1].0.unwrap() - (down_avg - 0.30) / 2.0).abs() < 1e-12);
        // 1000 USDT 两个方向都吃不满
        assert_eq!(row.slip[2], (None, 1.0));

        // 一边没有卖盘(快收盘时赢面大的那边常常这样)
        let mut analysis = Analysis::new(Spec { checkpoints: vec![60], ..Spec::default() });
        let mut lopsided = replay(START, Some(RoundResult::Up), 10, |_| (98, 99));
        for snap in &mut lopsided.snaps {
            snap.book.asks.clear();
        }
        analysis.add(&lopsided);
        let row = &analysis.liquidity()[0];
        assert_eq!((row.samples, row.no_ask), (2, 0.5));
        assert_eq!(analysis.cells[0][0].n, 1, "只有 Down 一侧(卖一价 0.02)能买");
        assert_eq!(analysis.cells[0][9].n, 0);
    }

    #[test]
    fn resolved_rounds_with_a_guessed_fee_are_counted() {
        let mut analysis = Analysis::new(Spec::default());
        let mut guessed = replay(START, Some(RoundResult::Up), 10, |_| (60, 62));
        guessed.round.fee_known = false;
        let mut open = replay(START + 300, None, 10, |_| (60, 62));
        open.round.fee_known = false;
        analysis.add(&guessed);
        analysis.add(&open);
        analysis.add(&replay(START + 600, Some(RoundResult::Down), 10, |_| (60, 62)));
        assert_eq!((analysis.resolved, analysis.guessed_fees), (2, 1));
        assert_eq!(analysis.to_json()["guessedFees"], 1);
    }

    #[test]
    fn series_and_ladder_json() {
        let replay = replay(START, None, 10, |second| (40 + (second / 100) as u16, 60));
        let series = series_json(&replay, 3000, 2, 1);
        let points = series.as_array().unwrap();
        // 开盘那一秒的帧 150 毫秒后才到, 所以从第 1 秒开始有点
        assert_eq!(points[0]["t"], 1);
        assert_eq!(points.last().unwrap()["t"], 301);
        assert_eq!(points[0]["bid"], 0.4);
        assert_eq!(points[0]["ask"], 0.6);
        assert_eq!(points[0]["bidSize"], 10.0);
        assert_eq!(points[0]["askDepth"], 20.0);
        let ladder = ladder_json(&replay.snaps[0].book, 100);
        assert_eq!(ladder["bids"], json!([[0.4, 10.0], [0.39, 10.0]]));
        assert_eq!(ladder["asks"], json!([[0.6, 10.0], [0.61, 10.0]]));
    }
}
