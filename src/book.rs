//! 订单簿: 内存里的样子、存盘用的帧编码、按盘口吃单的成交计算。
//!
//! 接口给的订单簿只有 Up(第一个方向)的报价, Down 一侧是它的镜像:
//! 买 Down 吃的是 Up 的买盘, 价格取补数(1 - p)。价格一律用"档"(tick)表示,
//! 即 价格 × 10^precision 的整数; 数量用 0.01 份为单位的整数。

use std::fmt;

/// 数量的最小单位: 0.01 份。
pub const QTY_SCALE: f64 = 100.0;

/// 两个方向。Up 是接口里 indexSet = 1 的那个, 订单簿就是按它报价的。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Up,
    Down,
}

impl Outcome {
    pub fn other(self) -> Outcome {
        match self {
            Outcome::Up => Outcome::Down,
            Outcome::Down => Outcome::Up,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Outcome::Up => "Up",
            Outcome::Down => "Down",
        }
    }
}

/// 一个价位: 第几档、挂了多少(0.01 份)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub tick: u16,
    pub qty: u64,
}

impl Level {
    pub fn shares(self) -> f64 {
        self.qty as f64 / QTY_SCALE
    }
}

#[derive(Clone, Debug)]
pub struct LevelIter<'a> {
    levels: std::slice::Iter<'a, Level>,
    forward: bool,
    invert_scale: Option<u16>,
}

impl Iterator for LevelIter<'_> {
    type Item = Level;

    #[inline]
    fn next(&mut self) -> Option<Level> {
        let level = if self.forward { self.levels.next()? } else { self.levels.next_back()? };
        Some(match self.invert_scale {
            Some(scale) => Level { tick: scale.saturating_sub(level.tick), qty: level.qty },
            None => *level,
        })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.levels.size_hint()
    }
}

impl ExactSizeIterator for LevelIter<'_> {}
impl std::iter::FusedIterator for LevelIter<'_> {}

/// 某一时刻的订单簿(Up 的报价)。两边都按档位从低到高排:
/// 最优买价是 bids 的最后一个, 最优卖价是 asks 的第一个。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Book {
    pub bids: Vec<Level>,
    pub asks: Vec<Level>,
}

/// 接口返回的订单簿解析不了。
#[derive(Debug, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

/// 价格小数位数对应的档数: 2 位小数是 100 档(0.01 一档), 3 位是 1000 档。
pub fn scale_of(precision: u8) -> u16 {
    match precision {
        0 => 1,
        1 => 10,
        2 => 100,
        3 => 1000,
        _ => 10000,
    }
}

fn parse_side(levels: &serde_json::Value, scale: u16, name: &str) -> Result<Vec<Level>, ParseError> {
    let rows = levels
        .as_array()
        .ok_or_else(|| ParseError(format!("订单簿里的 {name} 不是数组")))?;
    let mut out: Vec<Level> = Vec::with_capacity(rows.len());
    for row in rows {
        let pair = row.as_array().filter(|pair| pair.len() >= 2);
        let (price, size) = match pair.map(|pair| (pair[0].as_f64(), pair[1].as_f64())) {
            Some((Some(price), Some(size))) => (price, size),
            _ => return Err(ParseError(format!("订单簿里的 {name} 有一档不是 [价格, 数量]"))),
        };
        if !price.is_finite() || !size.is_finite() {
            return Err(ParseError(format!("订单簿里的 {name} 有一档不是有限的数")));
        }
        let tick = (price * scale as f64).round();
        if tick < 1.0 || tick >= scale as f64 {
            continue; // 0 和 1 这种价位没法成交, 不记
        }
        let qty = (size * QTY_SCALE).round();
        if qty < 1.0 {
            continue; // 不足 0.01 份的零头
        }
        out.push(Level { tick: tick as u16, qty: qty.min(u64::MAX as f64) as u64 });
    }
    out.sort_by_key(|level| level.tick);
    // 同一档出现两次就合并
    let mut merged: Vec<Level> = Vec::with_capacity(out.len());
    for level in out {
        match merged.last_mut() {
            Some(last) if last.tick == level.tick => last.qty = last.qty.saturating_add(level.qty),
            _ => merged.push(level),
        }
    }
    Ok(merged)
}

impl Book {
    /// 从接口的 `{"bids": [[价格, 数量], ...], "asks": [...]}` 解析。
    pub fn from_json(data: &serde_json::Value, precision: u8) -> Result<Book, ParseError> {
        let scale = scale_of(precision);
        Ok(Book {
            bids: parse_side(&data["bids"], scale, "bids")?,
            asks: parse_side(&data["asks"], scale, "asks")?,
        })
    }

    /// Up 的最优买价。
    pub fn best_bid(&self) -> Option<Level> {
        self.bids.last().copied()
    }

    /// Up 的最优卖价。
    pub fn best_ask(&self) -> Option<Level> {
        self.asks.first().copied()
    }

    /// 买入某个方向时能吃到的卖盘, 从便宜到贵。价格已经换算成那个方向自己的档位。
    pub fn asks_for(&self, outcome: Outcome, scale: u16) -> LevelIter<'_> {
        match outcome {
            Outcome::Up => LevelIter { levels: self.asks.iter(), forward: true, invert_scale: None },
            Outcome::Down => LevelIter { levels: self.bids.iter(), forward: false, invert_scale: Some(scale) },
        }
    }

    /// 卖出某个方向时能砸到的买盘, 从贵到便宜。
    pub fn bids_for(&self, outcome: Outcome, scale: u16) -> LevelIter<'_> {
        match outcome {
            Outcome::Up => LevelIter { levels: self.bids.iter(), forward: false, invert_scale: None },
            Outcome::Down => LevelIter { levels: self.asks.iter(), forward: true, invert_scale: Some(scale) },
        }
    }

    /// 某个方向的最优卖价(买它最便宜要多少)。
    pub fn best_ask_for(&self, outcome: Outcome, scale: u16) -> Option<Level> {
        match outcome {
            Outcome::Up => self.asks.first().copied(),
            Outcome::Down => self.bids.last().map(|level| Level { tick: scale.saturating_sub(level.tick), qty: level.qty }),
        }
    }

    /// 某个方向的最优买价(卖它最多能拿多少)。
    pub fn best_bid_for(&self, outcome: Outcome, scale: u16) -> Option<Level> {
        match outcome {
            Outcome::Up => self.bids.last().copied(),
            Outcome::Down => self.asks.first().map(|level| Level { tick: scale.saturating_sub(level.tick), qty: level.qty }),
        }
    }

    /// Up 的中间价(两边都有报价时)。
    pub fn mid(&self, scale: u16) -> Option<f64> {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => Some((bid.tick as f64 + ask.tick as f64) / 2.0 / scale as f64),
            _ => None,
        }
    }

    /// 吃单买入: 最多花 `budget` USDT, 价格不超过 `limit_tick`(该方向自己的档位)。
    /// 手续费按每一档的成交价算, 从买到的份额里扣。
    pub fn buy(&self, outcome: Outcome, scale: u16, budget: f64, limit_tick: Option<u16>, fee_bps: u32) -> Fill {
        let mut fill = Fill::default();
        let mut left = budget;
        for level in self.asks_for(outcome, scale) {
            if left <= 1e-9 || limit_tick.is_some_and(|limit| level.tick > limit) {
                break;
            }
            let price = level.tick as f64 / scale as f64;
            let take = level.shares().min(left / price);
            if take <= 0.0 {
                break;
            }
            let fee = fee_usdt(price, take, fee_bps);
            fill.shares += take;
            fill.cost += take * price;
            fill.fee += fee;
            fill.net_shares += take - fee / price;
            fill.worst_tick = level.tick;
            fill.levels += 1;
            left -= take * price;
        }
        fill
    }

    /// 吃单卖出 `shares` 份, 价格不低于 `limit_tick`。手续费从卖得的 USDT 里扣。
    /// 返回值里 cost 是卖得的总额(未扣费), net_shares 是实际卖掉的份数。
    pub fn sell(&self, outcome: Outcome, scale: u16, shares: f64, limit_tick: Option<u16>, fee_bps: u32) -> Fill {
        let mut fill = Fill::default();
        let mut left = shares;
        for level in self.bids_for(outcome, scale) {
            if left <= 1e-9 || limit_tick.is_some_and(|limit| level.tick < limit) {
                break;
            }
            let price = level.tick as f64 / scale as f64;
            let take = level.shares().min(left);
            if take <= 0.0 {
                break;
            }
            fill.shares += take;
            fill.cost += take * price;
            fill.fee += fee_usdt(price, take, fee_bps);
            fill.net_shares += take;
            fill.worst_tick = level.tick;
            fill.levels += 1;
            left -= take;
        }
        fill
    }

    /// 距离最优价 `within` 档以内(含)的挂单总量, 单位是份。
    pub fn depth_shares(&self, outcome: Outcome, scale: u16, buying: bool, within: u16) -> f64 {
        let levels = if buying { self.asks_for(outcome, scale) } else { self.bids_for(outcome, scale) };
        let mut best: Option<u16> = None;
        let mut total = 0.0;
        for level in levels {
            let first = *best.get_or_insert(level.tick);
            if level.tick.abs_diff(first) > within {
                break;
            }
            total += level.shares();
        }
        total
    }
}

/// 吃单手续费(USDT): 费率 × min(p, 1 - p) × 份数。挂单不收费。
pub fn fee_usdt(price: f64, shares: f64, fee_bps: u32) -> f64 {
    fee_bps as f64 / 10000.0 * price.min(1.0 - price) * shares
}

/// 一次吃单的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fill {
    /// 成交的份数(扣手续费之前)
    pub shares: f64,
    /// 成交额: 买入是付出的 USDT, 卖出是卖得的 USDT(都未计手续费)
    pub cost: f64,
    /// 手续费, 折成 USDT
    pub fee: f64,
    /// 买入: 扣掉手续费后实际到手的份数; 卖出: 卖掉的份数
    pub net_shares: f64,
    /// 吃到的最差的一档
    pub worst_tick: u16,
    /// 吃了几档
    pub levels: u32,
}

impl Fill {
    pub fn is_empty(&self) -> bool {
        self.shares <= 0.0
    }

    /// 成交均价(未计手续费)。
    pub fn avg_price(&self) -> f64 {
        if self.shares > 0.0 {
            self.cost / self.shares
        } else {
            0.0
        }
    }
}

// --------------------------------------------------------------------------- //
// 帧编码
// --------------------------------------------------------------------------- //
//
// 一帧 = 一个标志字节 + 买盘的改动 + 卖盘的改动。
//   标志 bit0 = 1: 关键帧, 先把订单簿清空再套用改动(也就是完整的一份订单簿);
//                0: 增量帧, 在上一帧的基础上改。
//   每一边: varint 改动的档数, 然后每档 (varint 与上一档的档位差, varint 新的数量)。
//   档位从低到高, 第一档的差值从 0 算起; 数量为 0 表示这一档撤光了。
// 订单簿每秒都有几十档在变, 增量帧比整份小不了太多, 但不花什么代价。

const FLAG_KEY: u8 = 1;

/// 帧数据损坏或者接不上。
#[derive(Debug, PartialEq, Eq)]
pub struct FrameError(pub &'static str);

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for FrameError {}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn get_varint(data: &[u8], pos: &mut usize) -> Result<u64, FrameError> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    loop {
        let byte = *data.get(*pos).ok_or(FrameError("帧数据不完整"))?;
        *pos += 1;
        if shift >= 64 || (shift == 63 && byte > 1) {
            return Err(FrameError("帧里的数字太大"));
        }
        value |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

/// 两份(按档位排好序的)报价之间的差别: 变了的档和撤掉的档(数量记 0)。
fn diff_side(prev: &[Level], cur: &[Level]) -> Vec<Level> {
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < prev.len() || j < cur.len() {
        match (prev.get(i), cur.get(j)) {
            (Some(old), Some(new)) if old.tick == new.tick => {
                if old.qty != new.qty {
                    changes.push(*new);
                }
                i += 1;
                j += 1;
            }
            (Some(old), Some(new)) if old.tick < new.tick => {
                changes.push(Level { tick: old.tick, qty: 0 });
                i += 1;
            }
            (Some(old), None) => {
                changes.push(Level { tick: old.tick, qty: 0 });
                i += 1;
            }
            (_, Some(new)) => {
                changes.push(*new);
                j += 1;
            }
            (None, None) => unreachable!(),
        }
    }
    changes
}

fn put_side(out: &mut Vec<u8>, changes: &[Level]) {
    put_varint(out, changes.len() as u64);
    let mut last = 0u16;
    for level in changes {
        put_varint(out, (level.tick - last) as u64);
        put_varint(out, level.qty);
        last = level.tick;
    }
}

fn get_side(data: &[u8], pos: &mut usize) -> Result<Vec<Level>, FrameError> {
    let count = get_varint(data, pos)?;
    if count > u16::MAX as u64 {
        return Err(FrameError("帧里的档数不合理"));
    }
    let mut changes = Vec::with_capacity(count as usize);
    let mut last = 0u64;
    for index in 0..count {
        let step = get_varint(data, pos)?;
        if step == 0 && index > 0 {
            return Err(FrameError("帧里的档位没有从低到高排"));
        }
        last = last.checked_add(step).filter(|tick| *tick <= u16::MAX as u64).ok_or(FrameError("帧里的档位越界"))?;
        if last == 0 {
            return Err(FrameError("帧里的档位越界"));
        }
        changes.push(Level { tick: last as u16, qty: get_varint(data, pos)? });
    }
    Ok(changes)
}

/// 把改动套到一边的报价上(两者都按档位从低到高)。
fn apply_side(side: &mut Vec<Level>, changes: &[Level]) {
    if changes.is_empty() {
        return;
    }
    let mut merged = Vec::with_capacity(side.len() + changes.len());
    let (mut i, mut j) = (0, 0);
    while i < side.len() || j < changes.len() {
        let take_change = match (side.get(i), changes.get(j)) {
            (Some(old), Some(change)) => {
                if old.tick == change.tick {
                    i += 1; // 被改动覆盖
                    true
                } else {
                    change.tick < old.tick
                }
            }
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => unreachable!(),
        };
        if take_change {
            if changes[j].qty > 0 {
                merged.push(changes[j]);
            }
            j += 1;
        } else {
            merged.push(side[i]);
            i += 1;
        }
    }
    *side = merged;
}

/// 把 `cur` 编成一帧。`prev` 是上一帧之后的订单簿; 传 None 就编成关键帧。
pub fn encode_frame(prev: Option<&Book>, cur: &Book) -> Vec<u8> {
    let empty = Book::default();
    let base = prev.unwrap_or(&empty);
    let bids = diff_side(&base.bids, &cur.bids);
    let asks = diff_side(&base.asks, &cur.asks);
    let mut out = Vec::with_capacity(4 + (bids.len() + asks.len()) * 5);
    out.push(if prev.is_none() { FLAG_KEY } else { 0 });
    put_side(&mut out, &bids);
    put_side(&mut out, &asks);
    out
}

/// 一帧是不是关键帧(不依赖上一帧)。
pub fn is_key_frame(data: &[u8]) -> bool {
    data.first().is_some_and(|flags| flags & FLAG_KEY != 0)
}

/// 把一帧套到 `state` 上, 得到那一刻的订单簿。
pub fn apply_frame(state: &mut Book, data: &[u8]) -> Result<(), FrameError> {
    let flags = *data.first().ok_or(FrameError("帧是空的"))?;
    if flags & !FLAG_KEY != 0 {
        return Err(FrameError("认不出的帧格式"));
    }
    let mut pos = 1;
    let bids = get_side(data, &mut pos)?;
    let asks = get_side(data, &mut pos)?;
    if pos != data.len() {
        return Err(FrameError("帧后面有多余的数据"));
    }
    if flags & FLAG_KEY != 0 {
        if bids.iter().chain(asks.iter()).any(|level| level.qty == 0) {
            return Err(FrameError("关键帧里不该有撤单"));
        }
        state.bids = bids;
        state.asks = asks;
    } else {
        apply_side(&mut state.bids, &bids);
        apply_side(&mut state.asks, &asks);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn book(bids: &[(u16, u64)], asks: &[(u16, u64)]) -> Book {
        Book {
            bids: bids.iter().map(|&(tick, qty)| Level { tick, qty }).collect(),
            asks: asks.iter().map(|&(tick, qty)| Level { tick, qty }).collect(),
        }
    }

    /// 不依赖外部库的小随机数(xorshift), 只给测试用。
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn random_book(rng: &mut Rng, scale: u16) -> Book {
        let split = 1 + rng.below(scale as u64 - 1) as u16;
        let mut out = Book::default();
        for tick in 1..scale {
            if rng.below(4) == 0 {
                continue;
            }
            let qty = match rng.below(5) {
                0 => 1 + rng.below(100),
                1 => 1 + rng.below(1 << 40),
                _ => 1 + rng.below(5_000_000),
            };
            if tick < split {
                out.bids.push(Level { tick, qty });
            } else {
                out.asks.push(Level { tick, qty });
            }
        }
        out
    }

    #[test]
    fn parses_api_levels() {
        let data = json!({
            "bids": [[0.62, 928.88], [0.61, 1918.44], [0.6, 1696.4091836734694]],
            "asks": [[0.63, 320], [0.64, 437.2], [0.65, 0.004], [1.0, 5], [0, 7]],
        });
        let parsed = Book::from_json(&data, 2).unwrap();
        assert_eq!(parsed, book(&[(60, 169641), (61, 191844), (62, 92888)], &[(63, 32000), (64, 43720)]));
        assert_eq!(parsed.best_bid(), Some(Level { tick: 62, qty: 92888 }));
        assert_eq!(parsed.best_ask(), Some(Level { tick: 63, qty: 32000 }));
        assert_eq!(parsed.mid(100), Some(0.625));
    }

    #[test]
    fn parses_three_decimal_prices_and_merges_duplicates() {
        let data = json!({"bids": [[0.491, 10], [0.4910, 2.5]], "asks": [[0.492, 1]]});
        let parsed = Book::from_json(&data, 3).unwrap();
        assert_eq!(parsed, book(&[(491, 1250)], &[(492, 100)]));
    }

    #[test]
    fn rejects_malformed_books() {
        assert!(Book::from_json(&json!({"bids": [], "asks": {}}), 2).is_err());
        assert!(Book::from_json(&json!({"bids": [[0.5]], "asks": []}), 2).is_err());
        assert!(Book::from_json(&json!({"bids": [["0.5", 1]], "asks": []}), 2).is_err());
        assert!(Book::from_json(&json!({"asks": []}), 2).is_err());
        assert_eq!(Book::from_json(&json!({"bids": [], "asks": []}), 2).unwrap(), Book::default());
    }

    #[test]
    fn down_side_is_the_mirror_of_up() {
        let current = book(&[(60, 500), (61, 300)], &[(63, 200), (64, 900)]);
        let asks: Vec<Level> = current.asks_for(Outcome::Down, 100).collect();
        assert_eq!(asks, vec![Level { tick: 39, qty: 300 }, Level { tick: 40, qty: 500 }]);
        let bids: Vec<Level> = current.bids_for(Outcome::Down, 100).collect();
        assert_eq!(bids, vec![Level { tick: 37, qty: 200 }, Level { tick: 36, qty: 900 }]);
        assert_eq!(current.best_ask_for(Outcome::Up, 100), Some(Level { tick: 63, qty: 200 }));
        assert_eq!(current.best_bid_for(Outcome::Up, 100), Some(Level { tick: 61, qty: 300 }));
    }

    #[test]
    fn fee_matches_the_documented_examples() {
        // 文档里的例子: 费率 2%, 100 份
        assert!((fee_usdt(0.50, 100.0, 200) - 1.0).abs() < 1e-12);
        assert!((fee_usdt(0.99, 100.0, 200) - 0.02).abs() < 1e-12);
        let current = book(&[(50, 10000)], &[(50, 10000)]);
        let bought = current.buy(Outcome::Up, 100, 50.0, None, 200);
        assert!((bought.shares - 100.0).abs() < 1e-9 && (bought.cost - 50.0).abs() < 1e-9);
        assert!((bought.net_shares - 98.0).abs() < 1e-9, "买 100 份到手 98 份");
        let sold = current.sell(Outcome::Up, 100, 100.0, None, 200);
        assert!((sold.cost - sold.fee - 49.0).abs() < 1e-9, "卖 100 份到手 49 USDT");
        let high = book(&[], &[(99, 10000)]);
        let bought = high.buy(Outcome::Up, 100, 99.0, None, 200);
        assert!((bought.net_shares - 99.979798).abs() < 1e-5);
    }

    #[test]
    fn buying_sweeps_levels_within_budget_and_limit() {
        let current = book(&[(40, 1000)], &[(60, 10000), (61, 10000), (70, 100000)]);
        // 100 份 @0.60 = 60, 100 份 @0.61 = 61, 之后是 0.70
        let fill = current.buy(Outcome::Up, 100, 150.0, None, 0);
        assert_eq!(fill.levels, 3);
        assert_eq!(fill.worst_tick, 70);
        assert!((fill.cost - 150.0).abs() < 1e-9);
        assert!((fill.shares - (200.0 + 29.0 / 0.70)).abs() < 1e-9);
        // 限价 0.61: 只吃前两档, 钱花不完
        let fill = current.buy(Outcome::Up, 100, 150.0, Some(61), 0);
        assert_eq!((fill.levels, fill.worst_tick), (2, 61));
        assert!((fill.cost - 121.0).abs() < 1e-9 && (fill.shares - 200.0).abs() < 1e-9);
        assert!((fill.avg_price() - 0.605).abs() < 1e-9);
        // 限价比最优价还低: 一份也买不到
        assert!(current.buy(Outcome::Up, 100, 150.0, Some(59), 0).is_empty());
        // 买 Down 吃的是 Up 的买盘: 10 份 @ (1 - 0.40)
        let fill = current.buy(Outcome::Down, 100, 100.0, None, 0);
        assert!((fill.shares - 10.0).abs() < 1e-9 && (fill.cost - 6.0).abs() < 1e-9);
        assert_eq!(fill.worst_tick, 60);
    }

    #[test]
    fn selling_walks_down_the_bids() {
        let current = book(&[(55, 5000), (58, 2000), (60, 1000)], &[(62, 1000)]);
        let fill = current.sell(Outcome::Up, 100, 40.0, None, 0);
        assert_eq!((fill.levels, fill.worst_tick), (3, 55));
        assert!((fill.cost - (10.0 * 0.60 + 20.0 * 0.58 + 10.0 * 0.55)).abs() < 1e-9);
        let fill = current.sell(Outcome::Up, 100, 40.0, Some(58), 0);
        assert!((fill.shares - 30.0).abs() < 1e-9);
        // 卖 Down 砸的是 Up 的卖盘
        let fill = current.sell(Outcome::Down, 100, 4.0, None, 100);
        assert!((fill.cost - 4.0 * 0.38).abs() < 1e-9);
        assert!((fill.fee - 0.01 * 0.38 * 4.0).abs() < 1e-12);
    }

    #[test]
    fn depth_counts_levels_near_the_best_price() {
        let current = book(&[(55, 5000), (58, 2000), (60, 1000)], &[(62, 1000), (63, 500), (70, 9000)]);
        assert_eq!(current.depth_shares(Outcome::Up, 100, true, 0), 10.0);
        assert_eq!(current.depth_shares(Outcome::Up, 100, true, 1), 15.0);
        assert_eq!(current.depth_shares(Outcome::Up, 100, true, 8), 105.0);
        assert_eq!(current.depth_shares(Outcome::Up, 100, false, 2), 30.0);
        assert_eq!(current.depth_shares(Outcome::Down, 100, true, 2), 30.0);
        assert_eq!(Book::default().depth_shares(Outcome::Up, 100, true, 5), 0.0);
    }

    #[test]
    fn frames_round_trip() {
        let first = book(&[(60, 500), (61, 300)], &[(63, 200), (64, 900)]);
        let key = encode_frame(None, &first);
        assert!(is_key_frame(&key));
        let mut state = book(&[(1, 1)], &[(99, 1)]); // 关键帧会把原来的内容清掉
        apply_frame(&mut state, &key).unwrap();
        assert_eq!(state, first);

        let second = book(&[(59, 100), (61, 250)], &[(62, 40), (63, 200), (64, 900), (65, 1)]);
        let delta = encode_frame(Some(&first), &second);
        assert!(!is_key_frame(&delta));
        apply_frame(&mut state, &delta).unwrap();
        assert_eq!(state, second);

        // 没变化的增量帧只有 3 个字节
        let same = encode_frame(Some(&second), &second);
        assert_eq!(same, vec![0, 0, 0]);
        apply_frame(&mut state, &same).unwrap();
        assert_eq!(state, second);

        // 清空
        let cleared = encode_frame(Some(&second), &Book::default());
        apply_frame(&mut state, &cleared).unwrap();
        assert_eq!(state, Book::default());
    }

    #[test]
    fn random_books_survive_delta_chains() {
        let mut rng = Rng(0x9e3779b97f4a7c15);
        for scale in [100u16, 1000] {
            let mut state = Book::default();
            let mut previous: Option<Book> = None;
            for step in 0..300 {
                let current = random_book(&mut rng, scale);
                let key = step % 37 == 0;
                let data = encode_frame(if key { None } else { previous.as_ref() }, &current);
                assert_eq!(is_key_frame(&data), key || previous.is_none());
                apply_frame(&mut state, &data).unwrap();
                assert_eq!(state, current, "第 {step} 步, {scale} 档");
                previous = Some(current);
            }
        }
    }

    #[test]
    fn damaged_frames_are_rejected() {
        let current = book(&[(60, 500)], &[(63, 200)]);
        let good = encode_frame(None, &current);
        let mut state = Book::default();
        assert_eq!(apply_frame(&mut state, &[]), Err(FrameError("帧是空的")));
        assert!(apply_frame(&mut state, &good[..good.len() - 1]).is_err());
        let mut extra = good.clone();
        extra.push(0);
        assert!(apply_frame(&mut state, &extra).is_err());
        let mut unknown = good.clone();
        unknown[0] |= 0x40;
        assert!(apply_frame(&mut state, &unknown).is_err());
        // 档位差为 0(同一档出现两次)
        assert!(apply_frame(&mut state, &[1, 2, 60, 5, 0, 5, 0]).is_err());
        // 关键帧里出现数量 0
        assert!(apply_frame(&mut state, &[1, 1, 60, 0, 0]).is_err());
        // 数字没有结尾
        assert!(apply_frame(&mut state, &[1, 0x80, 0x80]).is_err());
        assert!(apply_frame(&mut state, &[1, 1, 60, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f, 0]).is_err());
        // 档位超过 u16
        assert!(apply_frame(&mut state, &[1, 1, 0x80, 0x80, 0x04, 5, 0]).is_err());
        assert_eq!(state, Book::default(), "失败的帧不能改动已有的订单簿");
    }
}
