//! 跟单实测: 用录下来的订单簿, 模拟这个地址每次成交以后隔 0 / 2 / 5 / 10 秒照着它进出, 看跟得上多少。
//!
//! 录了盘口的轮次全都算, 不挑: 只留"从头到尾只买了一边、没卖过"的轮次, 等于事后把它止损、反手的那些剔掉,
//! 一个不赚钱的止损型地址也能算出很漂亮的收益。它第一笔成交就跟进去, 之后它减仓、平仓、反手也照跟, 只用当时已经发生的事。
//!
//! 只买了一边、没卖过的轮次, 每轮的合计里就有要用的(哪一边、第一笔是什么时候); 卖过、或者两边都买过的, 得有它的逐笔
//! 成交才知道先后(见 [`Versus::trades`](super::versus::Versus::trades), 一轮一次请求)。缺得多时不给结论, 只说缺几轮。

use std::collections::BTreeMap;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::analyze::{DEFAULT_MAX_LAG_MS, DEFAULT_MAX_STALE_MS};
use crate::book::{apply_frame, is_key_frame, Book, Outcome};
use crate::clock::shift_date;
use crate::rounds::{f, tr, TRADE_FIELDS};
use crate::store::{Store, StoredRound};

use super::app::Market;
use super::{Fail, Out};

/// 最多回放最近多少轮
const COPY_MAX_ROUNDS: usize = 100;
/// 跟单的延迟分几档(秒)
const COPY_DELAYS: [i64; 4] = [0, 2, 5, 10];
/// 开盘前录制采样默认每 5 秒一帧, 盘前成交额外放宽 6 秒
const COPY_PREOPEN_EXTRA_MS: i64 = 6_000;
/// 跟进去以后, 它再减仓、反手时盘口断着: 最多等这么久才恢复的还照跟(价格是恢复后的), 再久这一轮就不算
const COPY_LATE_MS: i64 = 15_000;
/// 仓位比例变了不到这么多的先不动: 一轮里几百笔小单的, 每一笔都跟没有意义(平台也有最小下单额)
const COPY_STEP: f64 = 0.05;
/// 要用逐笔、却还没有逐笔的轮次超过这么多(百分比), 就不给结论: 缺的都是它卖过、反过手的, 只算剩下的会偏
const COPY_MISSING_PCT: usize = 5;

/// 一次测算: 看哪个地址、哪几天。
pub struct CopyAsk<'a> {
    pub address: &'a str,
    pub end: Date,
    pub days: usize,
    /// 只算这一段里开始的轮次(近 24 小时用): `[从, 到)`
    pub window: Option<(i64, i64)>,
    /// 每轮跟多少 USDT
    pub budget: f64,
    /// 还没有的逐笔要不要去拉; 不然只看已经拉过的
    pub fetch: bool,
}

/// 要跟的一步: 它的一笔成交以后。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CopyStep {
    /// 距开盘多少毫秒(负数是开盘前)
    pub at: i64,
    /// 它的净仓位占到这时为止最大净仓位的几成: 正数是 Up, 负数是 Down, 0 是平了
    pub part: f64,
    /// 它这一次建仓(从开仓到平掉或反手)的均价, 按这一边算。只用来算跟单贵了多少, 不拿来决定买不买
    pub price: f64,
}

/// 从头到尾只买了一边、没卖过的一轮: 第一笔跟进去, 之后一直拿着。别的返回 `None`(要逐笔才知道先后)。
pub(crate) fn single_step(record: &[i64]) -> Option<CopyStep> {
    if record.len() <= f::T_FIRST || record[f::SELL_A] > 0 || record[f::SELL_B] > 0 {
        return None;
    }
    let (part, usd, shares) = match (record[f::BUY_A], record[f::BUY_B]) {
        (up, 0) if up > 0 => (1.0, up, record[f::BUY_SHARES_A]),
        (0, down) if down > 0 => (-1.0, down, record[f::BUY_SHARES_B]),
        _ => return None,
    };
    (shares > 0).then(|| CopyStep { at: record[f::T_FIRST] * 1000, part, price: usd as f64 / shares as f64 })
}

/// 它的逐笔成交(TRADE_FIELDS, 早的在前) -> 每一步要跟成什么样。买 Up 和卖 Down 都是往 Up 加, 反过来往 Down 加。
pub(crate) fn copy_steps(trades: &[Vec<i64>]) -> Vec<CopyStep> {
    let (mut net, mut peak) = (0i64, 0i64);
    // 每一次建仓: (按这一边的价格算花了多少, 多少份)
    let mut spells: Vec<(f64, f64)> = Vec::new();
    let mut steps: Vec<(i64, f64, usize)> = Vec::new();
    for row in trades {
        if row.len() < TRADE_FIELDS.len() || row[tr::SHARES] <= 0 {
            continue;
        }
        let (shares, buying) = (row[tr::SHARES], row[tr::BUY] == 1);
        let up = (row[tr::SIDE] == 0) == buying;
        let paid = row[tr::USD] as f64 / shares as f64;
        let before = net;
        net += if up { shares } else { -shares };
        peak = peak.max(net.abs());
        // 这一笔让仓位多了多少(反手时是越过 0 的那一截); 减仓、平仓的不算
        let grown = if net.signum() == before.signum() {
            net.abs() - before.abs()
        } else {
            if net != 0 {
                spells.push((0.0, 0.0));
            }
            net.abs()
        };
        if let Some(spell) = spells.last_mut().filter(|_| grown > 0) {
            // 往这一边加的: 买的就是它的价, 卖另一边的等于按 1 − 价 买这一边
            spell.0 += grown as f64 * if buying { paid } else { 1.0 - paid };
            spell.1 += grown as f64;
        }
        steps.push((row[tr::AT], net as f64 / peak as f64, spells.len().saturating_sub(1)));
    }
    let price = |spell: usize| spells.get(spell).filter(|(_, shares)| *shares > 0.0).map_or(0.0, |(cost, shares)| cost / shares);
    steps.into_iter().map(|(at, part, spell)| CopyStep { at, part, price: price(spell) }).collect()
}

/// 跟单的人这一轮: 满仓是 budget, 照着它的仓位比例进出。每次都按当时的盘口吃单, 盘口不够厚没成交完的不再追, 剩下的拿到结算。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Copier {
    /// 现在跟成什么样了(同 [`CopyStep::part`])
    part: f64,
    /// 手上 Up、Down 各多少份
    held: [f64; 2],
    /// 买入一共花了多少、买了多少份(没扣手续费的), 以及这些份按它的建仓均价要花多少
    pub spent: f64,
    bought: f64,
    fair: f64,
    /// 卖回来多少(扣了手续费)
    back: f64,
    /// 最近一次买入的均价(按买的那一边算)
    price: f64,
    /// 跟着卖过
    sold: bool,
}

const OUTCOMES: [Outcome; 2] = [Outcome::Up, Outcome::Down];

impl Copier {
    /// 跟到 goal 这个仓位比例。price: 它这一次建仓的均价(按 goal 那一边算)。
    pub fn follow(&mut self, goal: f64, price: f64, budget: f64, book: &Book, scale: u16, fee_bps: u32) {
        let goal = if goal.abs() < COPY_STEP { 0.0 } else { goal };
        let now = self.part;
        if goal == now || (goal != 0.0 && (goal - now).abs() < COPY_STEP) {
            return;
        }
        let side_of = |part: f64| usize::from(part < 0.0);
        let same = goal * now > 0.0;
        // 减仓、平仓、反手: 先把多出来的卖掉
        if now != 0.0 && (!same || goal.abs() < now.abs()) {
            let side = side_of(now);
            let keep = if same { goal.abs() / now.abs() } else { 0.0 };
            let fill = book.sell(OUTCOMES[side], scale, self.held[side] * (1.0 - keep), None, fee_bps);
            self.held[side] -= fill.net_shares;
            self.back += fill.cost - fill.fee;
            self.sold |= !fill.is_empty();
        }
        let from = if same { now.abs() } else { 0.0 };
        if goal.abs() > from {
            let side = side_of(goal);
            let fill = book.buy(OUTCOMES[side], scale, budget * (goal.abs() - from), None, fee_bps);
            self.held[side] += fill.net_shares;
            self.spent += fill.cost;
            self.bought += fill.shares;
            self.fair += fill.shares * price;
            if !fill.is_empty() {
                self.price = fill.avg_price();
            }
        }
        self.part = goal;
    }

    /// 拿到结算(win: 0 = Up, 1 = Down, 2 = 平局), 这一轮一共赚亏多少。
    pub fn pnl(&self, win: i64) -> f64 {
        let worth: f64 = self
            .held
            .iter()
            .enumerate()
            .map(|(side, shares)| shares * if win == 2 { 0.5 } else { f64::from(u8::from(win == side as i64)) })
            .sum();
        self.back + worth - self.spent
    }

    /// 价格公平时, 拿到结算的这些份输赢的方差: 份数² × p × (1 − p)。
    fn luck(&self) -> f64 {
        (self.held[0] - self.held[1]).powi(2) * self.price * (1.0 - self.price)
    }
}

/// 一档延迟: 跟到第几步了, 跟着它的和反着来的两个人。
#[derive(Clone, Copy, Debug)]
struct Lane {
    delay_ms: i64,
    next: usize,
    /// 盘口断着、没法照着跟: 这一档这一轮不算
    lost: bool,
    follow: Copier,
    fade: Copier,
}

/// 把一轮的盘口从头放一遍, 四档延迟各跟一遍。盘口接不上的、第一步就没赶上盘口的那几档标着 `lost`。
fn replay(store: &Store, round: &StoredRound, steps: &[CopyStep], budget: f64) -> Out<Vec<Lane>> {
    let internal = |err: crate::store::StoreError| Fail::internal(err.to_string());
    let (start_ms, end_ms) = (round.start * 1000, round.end * 1000);
    let mut lanes: Vec<Lane> = COPY_DELAYS
        .iter()
        .map(|delay| Lane { delay_ms: delay * 1000, next: 0, lost: false, follow: Copier::default(), fade: Copier::default() })
        .collect();
    let due = |lane: &Lane, step: usize| start_ms + steps[step].at + lane.delay_ms;
    // 第一步(进场)的盘口要够新, 之后的放宽一些
    let patience = |lane: &Lane| match lane.next {
        0 if due(lane, 0) < start_ms => DEFAULT_MAX_STALE_MS + COPY_PREOPEN_EXTRA_MS,
        0 => DEFAULT_MAX_STALE_MS,
        _ => COPY_LATE_MS,
    };
    // 只有一步的读到最慢那一档该看到盘口为止; 之后还要照着进出的, 读到收盘
    let until = match steps.len() {
        0 => return Ok(Vec::new()),
        1 => lanes.iter().map(|lane| due(lane, 0) + patience(lane)).max().unwrap_or(end_ms).min(end_ms),
        _ => end_ms,
    };
    let frames = store.frame_rows_until(round.market_id, until).map_err(internal)?;
    // 与 Replay::with_max_lag 同口径: 以全轮最小 (recv_ms - upd_ms) 为基线剔除交易所冻住的旧盘口
    let least_lag = store.min_lag(round.market_id).map_err(internal)?;
    let (mut book, mut anchored) = (Book::default(), false);
    for frame in &frames {
        if !anchored && !is_key_frame(&frame.data) {
            continue;
        }
        anchored = true;
        if apply_frame(&mut book, &frame.data).is_err() {
            return Ok(Vec::new());
        }
        let now = frame.recv_ms;
        if now >= end_ms {
            break;
        }
        if now >= start_ms {
            if let (Some(least), true) = (least_lag, frame.upd_ms > 0) {
                if (now - frame.upd_ms) - least > DEFAULT_MAX_LAG_MS {
                    continue;
                }
            }
        }
        // 因果口径(对齐 Replay::first_from): 用这一步该动手的时刻或之后的第一份盘口, 不往前看
        for lane in lanes.iter_mut().filter(|lane| !lane.lost && lane.next < steps.len() && due(lane, lane.next) <= now) {
            if now - due(lane, lane.next) > patience(lane) {
                lane.lost = true;
                continue;
            }
            while lane.next < steps.len() && due(lane, lane.next) <= now {
                lane.next += 1;
            }
            let step = steps[lane.next - 1];
            lane.follow.follow(step.part, step.price, budget, &book, round.scale(), round.fee_bps);
            lane.fade.follow(-step.part, 1.0 - step.price, budget, &book, round.scale(), round.fee_bps);
        }
        if lanes.iter().all(|lane| lane.lost || lane.next == steps.len()) {
            break;
        }
    }
    for lane in &mut lanes {
        // 一步都没跟上的(盘口没录到、或者它动手时已经来不及了); 后面的盘口没录到、少跟了几步的
        lane.lost |= lane.next == 0 || (lane.next < steps.len() && due(lane, lane.next) + COPY_LATE_MS < end_ms);
    }
    Ok(lanes)
}

/// 一档延迟、一种做法, 各轮加起来。
#[derive(Default)]
struct Tally {
    filled: usize,
    wins: usize,
    ties: usize,
    exits: usize,
    pnl: f64,
    spent: f64,
    /// 每一轮盈亏的平方、价格公平时每一轮输赢的方差(见 [`Copier::luck`])各加起来: 算误差用
    square: f64,
    luck: f64,
    slip_sum: f64,
    price_sum: f64,
}

impl Tally {
    fn add(&mut self, copier: &Copier, win: i64) {
        if copier.spent <= 0.0 || copier.bought <= 0.0 {
            return;
        }
        let pnl = copier.pnl(win);
        self.filled += 1;
        self.wins += usize::from(pnl > 0.0);
        self.ties += usize::from(win == 2);
        self.exits += usize::from(copier.sold);
        self.pnl += pnl;
        self.spent += copier.spent;
        self.square += pnl * pnl;
        self.luck += copier.luck();
        self.price_sum += copier.spent / copier.bought;
        self.slip_sum += (copier.spent - copier.fair) / copier.bought;
    }

    fn to_json(&self) -> Value {
        let each = |sum: f64| (self.filled > 0).then(|| sum / self.filled as f64);
        json!({
            "filled": self.filled,
            "wins": self.wins,
            "ties": self.ties,
            "exits": self.exits, // 其中跟着它卖过(减仓、平仓、反手)的轮数
            "winRate": each(self.wins as f64),
            "pnl": self.pnl,
            "spent": self.spent,
            "roi": (self.spent > 0.0).then(|| self.pnl / self.spent),
            // 误差(1 个标准差): 光凭运气, 收益率会差这么多。和超额胜率一样, 实际每一轮的起伏、按价格推出来的取大的
            "roiError": (self.spent > 0.0).then(|| self.square.max(self.luck).sqrt() / self.spent),
            "avgPrice": each(self.price_sum),
            "avgSlippage": each(self.slip_sum),
        })
    }
}

/// 它自己在这几轮里的成绩, 和跟单的比着看。只有"合计净盈亏 ÷ 合计投入"(和排行榜的 ROI 一样算), 不把每一轮的收益率平均:
/// 那等于每一轮都投一样多, 可它这一轮一共要买多少, 收盘了才知道 —— 价格公平时, 越跌越买的地址那样算也有 +18%。
#[derive(Default)]
struct Own {
    rounds: usize,
    pnl: i64,
    invested: i64,
}

impl Own {
    fn add(&mut self, record: &[i64]) {
        // 卖得比买得多的: 先把 1 USDT 铸造成一对再卖出去, 铸造的本金也算投入
        let minted = (record[f::SELL_SHARES_A] - record[f::BUY_SHARES_A]).max(record[f::SELL_SHARES_B] - record[f::BUY_SHARES_B]).max(0);
        self.rounds += 1;
        self.pnl += record[f::PNL];
        self.invested += record[f::BUY_A] + record[f::BUY_B] + minted;
    }

    fn to_json(&self) -> Value {
        json!({
            "rounds": self.rounds,
            "roi": (self.invested > 0).then(|| self.pnl as f64 / self.invested as f64),
        })
    }
}

/// 它在这段时间里成交过、已经结算的每一轮: 开始时间 -> 排行榜里它这一轮的记录。
fn traded_rounds(market: &Market, ask: &CopyAsk) -> Out<BTreeMap<i64, Vec<i64>>> {
    let engine = &market.engine;
    let (first, last) = match ask.window {
        Some((from, to)) => (engine.day_of(from), engine.day_of(to.saturating_sub(1).max(from))),
        None => (shift_date(ask.end, 1 - ask.days as i64).unwrap_or(ask.end), ask.end),
    };
    let target = ask.address.to_ascii_lowercase();
    let mut records = BTreeMap::new();
    let mut day = first;
    while day <= last {
        if engine.day_info(day)?.settled > 0 {
            let rows = engine.address_days(day, std::slice::from_ref(&target))?.swap_remove(&target).unwrap_or_default();
            for row in rows {
                let inside = |start: i64| ask.window.is_none_or(|(from, to)| start >= from && start < to);
                if row.len() > 1 + f::T_FIRST && inside(row[0]) {
                    records.insert(row[0], row[1..].to_vec());
                }
            }
        }
        let Some(next) = shift_date(day, 1) else {
            break;
        };
        day = next;
    }
    Ok(records)
}

/// 跟单实测(见模块说明)。返回里:
/// `totalDirectional` 它成交过的轮数, `totalRecorded` 其中录了盘口的, `scannedRounds` 拿来算的(最近 100 轮以内),
/// `recordedMatched` 真放得出来的; `tradeRounds` 要逐笔的, `missing` 其中还没有的, `complete` 够不够给结论(不够时 `delays` 是空的)。
pub fn copy_check(market: &Market, ask: &CopyAsk) -> Out<Value> {
    let store_path = market.lab.store_path();
    if !store_path.exists() {
        return Ok(json!({
            "available": false,
            "reason": "还没有录制的订单簿数据(启动看板时开启 --record 或 PREDICT_RECORD=1 后可用)",
        }));
    }
    let internal = |err: crate::store::StoreError| Fail::internal(err.to_string());
    let engine = &market.engine;
    let records = traded_rounds(market, ask)?;
    let store = Store::open_readonly(&store_path).map_err(internal)?;
    let mut stored: Vec<StoredRound> = match (records.keys().next(), records.keys().next_back()) {
        (Some(first), Some(last)) => store.rounds(&engine.series, *first, last + 1).map_err(internal)?,
        _ => Vec::new(),
    };
    stored.retain(|round| round.frames != Some(0) && records.contains_key(&round.start));
    let recorded = stored.len();
    stored.drain(..recorded.saturating_sub(COPY_MAX_ROUNDS));

    // 每一轮要跟的每一步: 只买了一边、没卖过的照合计就行, 别的要逐笔
    let mut plans: BTreeMap<i64, Vec<CopyStep>> = BTreeMap::new();
    let mut unclear: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for round in &stored {
        let record = &records[&round.start];
        match single_step(record) {
            Some(step) => {
                plans.insert(round.start, vec![step]);
            }
            None => {
                unclear.insert(round.start, record.clone());
            }
        }
    }
    let trades = market.versus.trades(ask.address, &unclear, ask.fetch && !unclear.is_empty())?;
    for (start, rows) in &trades.rows {
        let steps = copy_steps(rows);
        if !steps.is_empty() {
            plans.insert(*start, steps);
        }
    }
    let missing = stored.len() - plans.len();
    let complete = missing * 100 <= COPY_MISSING_PCT * stored.len();

    let mut everything = Own::default();
    records.values().for_each(|record| everything.add(record));
    let mut own = Own::default();
    let mut tallies: Vec<(Tally, Tally)> = COPY_DELAYS.iter().map(|_| Default::default()).collect();
    if complete && !plans.is_empty() {
        let _slot = market.lab.slot()?;
        let starts: Vec<i64> = plans.keys().copied().collect();
        let wins = engine.cache.settled_wins_for(&engine.series, &starts)?;
        for round in &stored {
            let (Some(steps), Some(&win)) = (plans.get(&round.start), wins.get(&round.start)) else {
                continue;
            };
            let lanes = replay(&store, round, steps, ask.budget)?;
            if lanes.iter().all(|lane| lane.lost) {
                continue;
            }
            own.add(&records[&round.start]);
            for (lane, (follow, fade)) in lanes.iter().zip(&mut tallies).filter(|(lane, _)| !lane.lost) {
                follow.add(&lane.follow, win);
                fade.add(&lane.fade, win);
            }
        }
    }
    let delays: Vec<Value> = match own.rounds {
        0 => Vec::new(),
        _ => COPY_DELAYS
            .iter()
            .zip(&tallies)
            .map(|(delay, (follow, fade))| json!({"delay": delay, "follow": follow.to_json(), "fade": fade.to_json()}))
            .collect(),
    };
    Ok(json!({
        "available": true,
        "causalStrict": true,
        "budget": ask.budget,
        "totalDirectional": records.len(),
        "totalRecorded": recorded,
        "scannedRounds": stored.len(),
        "recordedMatched": own.rounds,
        "tradeRounds": unclear.len(),
        "missing": missing,
        "skippedAmbiguousRounds": missing,
        "pending": trades.pending,
        "online": trades.online,
        "error": trades.error,
        "complete": complete,
        "own": own.to_json(),
        "ownAll": everything.to_json(),
        "delays": delays,
    }))
}
