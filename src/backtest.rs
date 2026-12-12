//! 回测: 按规则在录下来的订单簿上吃单进场, 持有到结算或者中途平仓, 算盈亏。
//!
//! 只模拟吃单(市价扫盘口): 成交价、成交量都按当时录到的挂单逐档计算, 手续费按平台公式扣。
//! 决定下单到订单真正到达交易所之间有延迟, 成交用的是延迟之后的那一帧订单簿。
//!
//! 时间只往前走, 同一时刻只有一张单在路上: 一张单成没成交, 要到它成交的那一帧才知道, 下一次决定只能用那之后的订单簿
//! (买入、卖出都一样)。订单到的那一刻要是没录到(录制有缺口), 当它没成交, 下一次决定最早也在它到达之后。
//! 挂单(做市)策略没法只靠订单簿快照回测(不知道排在队列第几位), 这里不做。

use serde_json::{json, Value};

use crate::analyze::Replay;
use crate::api::RoundResult;
use crate::book::{Book, Outcome};

/// 买哪一边。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideRule {
    Up,
    Down,
    /// 卖一价更高的一边(市场认为更可能赢的)
    Favorite,
    /// 卖一价更低的一边
    Underdog,
    /// 最近一段时间价格涨了的一边
    Momentum,
    /// 最近一段时间价格跌了的一边
    Reversal,
}

impl SideRule {
    pub fn parse(text: &str) -> Option<SideRule> {
        match text.trim().to_ascii_lowercase().as_str() {
            "up" => Some(SideRule::Up),
            "down" => Some(SideRule::Down),
            "favorite" | "fav" | "热门" => Some(SideRule::Favorite),
            "underdog" | "dog" | "冷门" => Some(SideRule::Underdog),
            "momentum" | "追涨" => Some(SideRule::Momentum),
            "reversal" | "抄底" => Some(SideRule::Reversal),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            SideRule::Up => "up",
            SideRule::Down => "down",
            SideRule::Favorite => "favorite",
            SideRule::Underdog => "underdog",
            SideRule::Momentum => "momentum",
            SideRule::Reversal => "reversal",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SideRule::Up => "只买 Up",
            SideRule::Down => "只买 Down",
            SideRule::Favorite => "买热门方",
            SideRule::Underdog => "买冷门方",
            SideRule::Momentum => "追涨",
            SideRule::Reversal => "抄底",
        }
    }

    fn needs_lookback(self) -> bool {
        matches!(self, SideRule::Momentum | SideRule::Reversal)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Strategy {
    pub side: SideRule,
    /// 进场窗口: 收盘前 from_s 秒到 to_s 秒之间
    pub from_s: i64,
    pub to_s: i64,
    /// 要买的那一边的卖一价必须落在这个区间里; max_price 同时是下单的限价
    pub min_price: f64,
    pub max_price: f64,
    /// 追涨/抄底: 和多少秒之前比, 中间价至少变了多少
    pub lookback_s: i64,
    pub min_move: f64,
    /// 买卖价差超过这个数就不进场
    pub max_spread: Option<f64>,
    /// 每次投入多少 USDT
    pub stake: f64,
    /// 决定下单到订单到达交易所的延迟(毫秒)
    pub latency_ms: i64,
    /// 买一价比买入均价高出这么多就卖掉
    pub take_profit: Option<f64>,
    /// 买一价比买入均价低出这么多就卖掉
    pub stop_loss: Option<f64>,
    /// 收盘前多少秒无论如何卖掉(不设就持有到结算)
    pub exit_at_s: Option<i64>,
}

impl Default for Strategy {
    fn default() -> Strategy {
        Strategy {
            side: SideRule::Favorite,
            from_s: 60,
            to_s: 5,
            min_price: 0.0,
            max_price: 1.0,
            lookback_s: 30,
            min_move: 0.05,
            max_spread: None,
            stake: 100.0,
            latency_ms: 500,
            take_profit: None,
            stop_loss: None,
            exit_at_s: None,
        }
    }
}

impl Strategy {
    pub fn validate(&self) -> Result<(), String> {
        if self.from_s <= self.to_s || self.to_s < 0 {
            return Err(format!("进场窗口不对: --from({})要大于 --to({}), --to 不能是负数", self.from_s, self.to_s));
        }
        if !(0.0..=1.0).contains(&self.min_price) || !(0.0..=1.0).contains(&self.max_price) || self.min_price > self.max_price {
            return Err(format!("价格区间不对: {} ~ {}(要在 0 到 1 之间, 下限不超过上限)", self.min_price, self.max_price));
        }
        if !(self.stake > 0.0 && self.stake.is_finite()) {
            return Err("每次投入的金额(--stake)要大于 0".into());
        }
        if self.latency_ms < 0 || self.latency_ms > 60_000 {
            return Err("下单延迟(--latency)要在 0 到 60 秒之间".into());
        }
        if self.side.needs_lookback() && (self.lookback_s <= 0 || !self.min_move.is_finite() || self.min_move <= 0.0) {
            return Err("追涨/抄底需要 --lookback(秒)和 --min-move(价格变动)都大于 0".into());
        }
        for (name, value) in [("--take-profit", self.take_profit), ("--stop-loss", self.stop_loss), ("--max-spread", self.max_spread)] {
            if value.is_some_and(|value| !(value > 0.0 && value <= 1.0)) {
                return Err(format!("{name} 要在 0 到 1 之间"));
            }
        }
        if self.exit_at_s.is_some_and(|exit| exit < 0 || exit >= self.to_s) {
            return Err("--exit-at 要比进场窗口更靠近收盘(小于 --to)".into());
        }
        Ok(())
    }

    fn holds_to_settlement(&self) -> bool {
        self.take_profit.is_none() && self.stop_loss.is_none() && self.exit_at_s.is_none()
    }

    /// 一句话说清这个策略。
    pub fn describe(&self) -> String {
        let mut text = format!(
            "{}(卖一价 {:.2}~{:.2}), 收盘前 {}~{} 秒进场, 每次 {} USDT",
            self.side.label(),
            self.min_price,
            self.max_price,
            self.from_s,
            self.to_s,
            trim_number(self.stake),
        );
        if self.side.needs_lookback() {
            text.push_str(&format!(", {} 秒内变动 ≥ {:.2}", self.lookback_s, self.min_move));
        }
        if let Some(spread) = self.max_spread {
            text.push_str(&format!(", 价差 ≤ {spread:.2}"));
        }
        if self.holds_to_settlement() {
            text.push_str(", 持有到结算");
        } else {
            if let Some(profit) = self.take_profit {
                text.push_str(&format!(", 止盈 +{profit:.2}"));
            }
            if let Some(loss) = self.stop_loss {
                text.push_str(&format!(", 止损 -{loss:.2}"));
            }
            if let Some(exit) = self.exit_at_s {
                text.push_str(&format!(", 收盘前 {exit} 秒平仓"));
            }
        }
        text.push_str(&format!(", 下单延迟 {} 秒", trim_number(self.latency_ms as f64 / 1000.0)));
        text
    }

    pub fn to_json(&self) -> Value {
        json!({
            "side": self.side.code(),
            "from": self.from_s,
            "to": self.to_s,
            "minPrice": self.min_price,
            "maxPrice": self.max_price,
            "lookback": self.lookback_s,
            "minMove": self.min_move,
            "maxSpread": self.max_spread,
            "stake": self.stake,
            "latencyMs": self.latency_ms,
            "takeProfit": self.take_profit,
            "stopLoss": self.stop_loss,
            "exitAt": self.exit_at_s,
            "text": self.describe(),
        })
    }
}

/// 数字去掉多余的 0: 100.0 -> "100", 0.5 -> "0.5"。
pub fn trim_number(value: f64) -> String {
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Settle,
    TakeProfit,
    StopLoss,
    Timed,
}

impl Exit {
    pub fn code(self) -> &'static str {
        match self {
            Exit::Settle => "settle",
            Exit::TakeProfit => "takeProfit",
            Exit::StopLoss => "stopLoss",
            Exit::Timed => "timed",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Exit::Settle => "结算",
            Exit::TakeProfit => "止盈",
            Exit::StopLoss => "止损",
            Exit::Timed => "到点平仓",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Trade {
    pub round_start: i64,
    pub side: Outcome,
    /// 出信号的时刻、成交的时刻(毫秒)
    pub decided_ms: i64,
    pub entry_ms: i64,
    /// 买入均价(未计手续费)
    pub entry_price: f64,
    /// 花了多少 USDT
    pub cost: f64,
    /// 扣完手续费到手的份数
    pub shares: f64,
    /// 手续费合计(USDT, 进场 + 平仓)
    pub fee: f64,
    pub exit: Exit,
    pub exit_ms: Option<i64>,
    pub exit_price: Option<f64>,
    /// 中途卖掉了多少份(持有到结算的是 0)。买盘不够厚时比 `shares` 少, 剩下的拿到结算
    pub sold: f64,
    /// 拿回多少 USDT(卖出所得扣费 + 没卖掉的部分按结算兑付)
    pub back: f64,
    pub pnl: f64,
    pub result: Option<RoundResult>,
}

/// 一轮跑下来的结果。
#[derive(Clone, Debug, PartialEq)]
pub enum RoundRun {
    /// 没出现过符合条件的时刻
    NoSignal,
    /// 有信号, 但下的单一份也没成交(价格跑了, 或者那一刻没录到)
    Unfilled,
    /// 要持有到结算, 但这一轮还不知道结果
    Unresolved,
    Trade(Trade),
}

fn ask_price(book: &Book, outcome: Outcome, scale: u16) -> Option<f64> {
    book.best_ask_for(outcome, scale).map(|level| level.tick as f64 / scale as f64)
}

fn bid_price(book: &Book, outcome: Outcome, scale: u16) -> Option<f64> {
    book.best_bid_for(outcome, scale).map(|level| level.tick as f64 / scale as f64)
}

/// 按规则挑出这一刻要买的那一边。
fn choose_side(strategy: &Strategy, replay: &Replay, at_ms: i64, book: &Book, max_stale_ms: i64) -> Option<Outcome> {
    let scale = replay.scale();
    match strategy.side {
        SideRule::Up => Some(Outcome::Up),
        SideRule::Down => Some(Outcome::Down),
        SideRule::Favorite | SideRule::Underdog => {
            let favorite = match (ask_price(book, Outcome::Up, scale), ask_price(book, Outcome::Down, scale)) {
                (Some(up), Some(down)) if up > down => Outcome::Up,
                (Some(up), Some(down)) if down > up => Outcome::Down,
                (Some(up), None) if up != 0.5 => {
                    if up > 0.5 { Outcome::Up } else { Outcome::Down }
                }
                (None, Some(down)) if down != 0.5 => {
                    if down > 0.5 { Outcome::Down } else { Outcome::Up }
                }
                _ => return None,
            };
            Some(if strategy.side == SideRule::Favorite { favorite } else { favorite.other() })
        }
        SideRule::Momentum | SideRule::Reversal => {
            let now = book.mid(scale)?;
            let then = replay.at(at_ms - strategy.lookback_s * 1000, max_stale_ms)?.book.mid(scale)?;
            let change = now - then;
            let rising = if change >= strategy.min_move - 1e-9 {
                Outcome::Up
            } else if change <= -strategy.min_move + 1e-9 {
                Outcome::Down
            } else {
                return None;
            };
            Some(if strategy.side == SideRule::Momentum { rising } else { rising.other() })
        }
    }
}

/// 这一刻的订单簿满不满足进场条件; 满足的话返回要买的方向。
fn signal(strategy: &Strategy, replay: &Replay, at_ms: i64, book: &Book, max_stale_ms: i64) -> Option<Outcome> {
    let scale = replay.scale();
    let side = choose_side(strategy, replay, at_ms, book, max_stale_ms)?;
    let ask = ask_price(book, side, scale)?;
    if ask < strategy.min_price - 1e-9 || ask > strategy.max_price + 1e-9 {
        return None;
    }
    if let Some(limit) = strategy.max_spread {
        let bid = bid_price(book, side, scale)?;
        if ask - bid > limit + 1e-9 {
            return None;
        }
    }
    Some(side)
}

/// 在一轮上跑一遍策略。
pub fn run_round(strategy: &Strategy, replay: &Replay, max_stale_ms: i64) -> RoundRun {
    let result = replay.round.result;
    if result.is_none() && strategy.holds_to_settlement() {
        return RoundRun::Unresolved;
    }
    let scale = replay.scale();
    let fee_bps = replay.round.fee_bps;
    let end_ms = replay.end_ms();
    let open_ms = end_ms - strategy.from_s * 1000;
    let close_ms = end_ms - strategy.to_s * 1000;
    let limit_tick = (strategy.max_price * scale as f64 + 1e-9).floor() as u16;

    // 决策时刻: 窗口一开时看到的订单簿, 以及之后每来一帧
    let mut index = replay.snaps.partition_point(|snap| snap.recv_ms < open_ms);
    let mut pending: Option<(i64, &Book)> = replay.at(open_ms, max_stale_ms).map(|snap| (open_ms, &snap.book));
    let mut attempted = false;
    let mut entry: Option<(Outcome, i64, i64, crate::book::Fill)> = None;
    loop {
        let (at_ms, book) = match pending.take() {
            Some(point) => point,
            None => {
                let Some(snap) = replay.snaps.get(index) else { break };
                index += 1;
                (snap.recv_ms, &snap.book)
            }
        };
        if at_ms > close_ms {
            break;
        }
        let Some(side) = signal(strategy, replay, at_ms, book, max_stale_ms) else {
            continue;
        };
        attempted = true;
        // 订单过了延迟才到: 按那时的订单簿成交; 收盘之后不再进场
        let arrive_ms = at_ms + strategy.latency_ms;
        let Some(exec) = replay.first_from(arrive_ms, max_stale_ms).filter(|snap| snap.recv_ms < end_ms) else {
            // 订单到的那一刻没录到: 当它没成交。它还在路上的时候不会再下一张, 下一次决定最早在它到达之后
            index = index.max(replay.snaps.partition_point(|snap| snap.recv_ms < arrive_ms));
            continue;
        };
        let fill = exec.book.buy(side, scale, strategy.stake, Some(limit_tick), fee_bps);
        if fill.is_empty() {
            // 这一单没成交; 知道没成交的时候已经是 exec 那一帧了, 从它之后接着找机会
            index = index.max(replay.snaps.partition_point(|snap| snap.recv_ms <= exec.recv_ms));
            continue;
        }
        entry = Some((side, at_ms, exec.recv_ms, fill));
        break;
    }
    let Some((side, decided_ms, entry_ms, fill)) = entry else {
        return if attempted { RoundRun::Unfilled } else { RoundRun::NoSignal };
    };

    let entry_price = fill.avg_price();
    let mut held = fill.net_shares;
    let mut fee = fill.fee;
    let mut back = 0.0;
    let mut exit = Exit::Settle;
    let mut exit_ms = None;
    let mut exit_price = None;
    let mut sold = 0.0;
    if !strategy.holds_to_settlement() {
        let timed_ms = strategy.exit_at_s.map(|seconds| end_ms - seconds * 1000);
        // 买到了没有, 是 entry_ms 那一帧才知道的: 从它之后的帧开始看要不要卖
        let mut index = replay.snaps.partition_point(|snap| snap.recv_ms <= entry_ms);
        while let Some(snap) = replay.snaps.get(index) {
            index += 1;
            if snap.recv_ms >= end_ms {
                break;
            }
            let bid = bid_price(&snap.book, side, scale);
            let reason = if strategy.take_profit.is_some_and(|gain| bid.is_some_and(|bid| bid >= entry_price + gain - 1e-9)) {
                Exit::TakeProfit
            } else if strategy.stop_loss.is_some_and(|loss| bid.is_some_and(|bid| bid <= entry_price - loss + 1e-9)) {
                Exit::StopLoss
            } else if timed_ms.is_some_and(|timed| snap.recv_ms >= timed) {
                Exit::Timed
            } else {
                continue;
            };
            let arrive_ms = snap.recv_ms + strategy.latency_ms;
            let Some(exec) = replay.first_from(arrive_ms, max_stale_ms).filter(|exec| exec.recv_ms < end_ms) else {
                // 卖单到的那一刻没录到(或者已经收盘了): 当它没成交。下一次决定最早在它到达之后 ——
                // 到达时已经收盘的话后面就没有帧可看了, 剩下的拿到结算
                index = index.max(replay.snaps.partition_point(|snap| snap.recv_ms < arrive_ms));
                continue;
            };
            // 这张卖单成没成交, 要到 exec 那一帧才知道: 不管结果怎样, 下一次决定只能看它之后的帧
            // (不这样的话, 延迟比录制间隔长时, 会在还不知道上一张单结果的时候又"提前"下了一张)
            index = index.max(replay.snaps.partition_point(|snap| snap.recv_ms <= exec.recv_ms));
            let fill = exec.book.sell(side, scale, held, None, fee_bps);
            if fill.is_empty() {
                continue; // 没有买盘接, 之后条件还满足的话再试
            }
            held -= fill.shares;
            sold = fill.shares;
            fee += fill.fee;
            back += fill.cost - fill.fee;
            exit = reason;
            exit_ms = Some(exec.recv_ms);
            exit_price = Some(fill.avg_price());
            break; // 只卖这一次: 买盘不够厚没卖完的, 拿到结算
        }
    }
    if held > 1e-9 {
        match result {
            Some(result) => back += held * result.payout(side),
            // 没卖掉、又不知道结果: 这一轮算不出盈亏
            None => return RoundRun::Unresolved,
        }
    }
    RoundRun::Trade(Trade {
        round_start: replay.round.start,
        side,
        decided_ms,
        entry_ms,
        entry_price,
        cost: fill.cost,
        shares: fill.net_shares,
        fee,
        exit,
        exit_ms,
        exit_price,
        sold,
        back,
        pnl: back - fill.cost,
        result,
    })
}

/// 一个策略在所有轮次上的汇总。
#[derive(Clone, Debug)]
pub struct Report {
    pub strategy: Strategy,
    /// 有录制数据的轮数
    pub rounds: u64,
    /// 没出过信号的轮数
    pub no_signal: u64,
    /// 有信号但没成交的轮数
    pub unfilled: u64,
    /// 因为还没结算而没法算的轮数
    pub unresolved: u64,
    /// 有多少笔交易所在的那一轮接口没给费率、手续费是按估的费率算的
    pub guessed_fees: u64,
    /// 每一笔交易。只要汇总的报告(`Report::summary_only`)不留, 这里是空的
    pub trades: Vec<Trade>,
    tally: Tally,
    keep_trades: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub entries: u64,
    pub wins: u64,
    pub cost: f64,
    pub pnl: f64,
    pub fees: f64,
    pub avg_price: f64,
    /// 单笔盈亏的均值和标准误
    pub mean: f64,
    pub std_err: Option<f64>,
    /// 累计盈亏从高点回落的最大幅度(正数)
    pub max_drawdown: f64,
    pub best: f64,
    pub worst: f64,
    /// 按时间先后把交易对半分, 各自的盈亏(看看是不是只有某一段赚钱)
    pub first_half: f64,
    pub second_half: f64,
}

impl Metrics {
    pub fn win_rate(&self) -> Option<f64> {
        (self.entries > 0).then(|| self.wins as f64 / self.entries as f64)
    }

    /// 盈亏 / 投入。
    pub fn roi(&self) -> Option<f64> {
        (self.cost > 0.0).then(|| self.pnl / self.cost)
    }
}

/// 边跑边累计的汇总: 一笔交易来了就记一笔, 不用把交易本身留着。
/// 批量比较几百组参数、又是很多天的数据时, 每组都留着全部交易会占掉几百 MB 内存。
#[derive(Clone, Debug, Default)]
struct Tally {
    entries: u64,
    wins: u64,
    cost: f64,
    pnl: f64,
    fees: f64,
    price_weight: f64,
    moments: crate::analyze::Moments,
    peak: f64,
    max_drawdown: f64,
    best: f64,
    worst: f64,
    /// 每一笔的盈亏, 按时间先后("前半段 / 后半段"要等全部跑完才知道从哪里分)
    pnls: Vec<f64>,
}

impl Tally {
    fn add(&mut self, trade: &Trade) {
        if self.entries == 0 {
            self.best = trade.pnl;
            self.worst = trade.pnl;
        } else {
            self.best = self.best.max(trade.pnl);
            self.worst = self.worst.min(trade.pnl);
        }
        self.entries += 1;
        if trade.pnl > 0.0 {
            self.wins += 1;
        }
        self.cost += trade.cost;
        self.pnl += trade.pnl;
        self.fees += trade.fee;
        self.price_weight += trade.entry_price * trade.cost;
        self.moments.add(trade.pnl);
        self.peak = self.peak.max(self.pnl);
        self.max_drawdown = self.max_drawdown.max(self.peak - self.pnl);
        self.pnls.push(trade.pnl);
    }

    fn metrics(&self) -> Metrics {
        if self.entries == 0 {
            return Metrics::default();
        }
        let (first, second) = self.pnls.split_at(self.pnls.len() / 2);
        Metrics {
            entries: self.entries,
            wins: self.wins,
            cost: self.cost,
            pnl: self.pnl,
            fees: self.fees,
            avg_price: if self.cost > 0.0 { self.price_weight / self.cost } else { 0.0 },
            mean: self.moments.mean().unwrap_or(0.0),
            std_err: self.moments.std_err(),
            max_drawdown: self.max_drawdown,
            best: self.best,
            worst: self.worst,
            first_half: first.iter().sum(),
            second_half: second.iter().sum(),
        }
    }
}

pub fn metrics_of(trades: &[Trade]) -> Metrics {
    let mut tally = Tally::default();
    for trade in trades {
        tally.add(trade);
    }
    tally.metrics()
}

impl Report {
    pub fn new(strategy: Strategy) -> Report {
        Report { strategy, rounds: 0, no_signal: 0, unfilled: 0, unresolved: 0, guessed_fees: 0, trades: Vec::new(), tally: Tally::default(), keep_trades: true }
    }

    /// 只要汇总数字、不留每一笔交易的报告(批量比较时用)。
    pub fn summary_only(strategy: Strategy) -> Report {
        Report { keep_trades: false, ..Report::new(strategy) }
    }

    /// 进场了多少次。
    pub fn entries(&self) -> u64 {
        self.tally.entries
    }

    pub fn add(&mut self, replay: &Replay, max_stale_ms: i64) {
        self.rounds += 1;
        match run_round(&self.strategy, replay, max_stale_ms) {
            RoundRun::NoSignal => self.no_signal += 1,
            RoundRun::Unfilled => self.unfilled += 1,
            RoundRun::Unresolved => self.unresolved += 1,
            RoundRun::Trade(trade) => {
                if !replay.round.fee_known {
                    self.guessed_fees += 1;
                }
                self.tally.add(&trade);
                if self.keep_trades {
                    self.trades.push(trade);
                }
            }
        }
    }

    pub fn metrics(&self) -> Metrics {
        self.tally.metrics()
    }

    pub fn summary_json(&self) -> Value {
        let metrics = self.metrics();
        json!({
            "strategy": self.strategy.to_json(),
            "rounds": self.rounds,
            "noSignal": self.no_signal,
            "unfilled": self.unfilled,
            "unresolved": self.unresolved,
            "guessedFees": self.guessed_fees,
            "entries": metrics.entries,
            "wins": metrics.wins,
            "winRate": metrics.win_rate(),
            "cost": metrics.cost,
            "pnl": metrics.pnl,
            "roi": metrics.roi(),
            "fees": metrics.fees,
            "avgPrice": if metrics.entries > 0 { Some(metrics.avg_price) } else { None },
            "mean": if metrics.entries > 0 { Some(metrics.mean) } else { None },
            "stdErr": metrics.std_err,
            "maxDrawdown": metrics.max_drawdown,
            "best": if metrics.entries > 0 { Some(metrics.best) } else { None },
            "worst": if metrics.entries > 0 { Some(metrics.worst) } else { None },
            "firstHalf": metrics.first_half,
            "secondHalf": metrics.second_half,
        })
    }
}

pub fn trade_json(trade: &Trade) -> Value {
    json!({
        "round": trade.round_start,
        "side": trade.side.label(),
        "decidedMs": trade.decided_ms,
        "entryMs": trade.entry_ms,
        "entryPrice": trade.entry_price,
        "cost": trade.cost,
        "shares": trade.shares,
        "fee": trade.fee,
        "exit": trade.exit.code(),
        "exitMs": trade.exit_ms,
        "exitPrice": trade.exit_price,
        "sold": trade.sold,
        "back": trade.back,
        "pnl": trade.pnl,
        "result": trade.result.map(|result| result.code()),
    })
}

/// 参数网格: 每个参数给几个候选值, 全部组合起来。
#[derive(Clone, Debug)]
pub struct Grid {
    pub sides: Vec<SideRule>,
    pub from_s: Vec<i64>,
    pub to_s: Vec<i64>,
    pub min_price: Vec<f64>,
    pub max_price: Vec<f64>,
    pub lookback_s: Vec<i64>,
    pub min_move: Vec<f64>,
    pub take_profit: Vec<Option<f64>>,
    pub stop_loss: Vec<Option<f64>>,
    pub exit_at_s: Vec<Option<i64>>,
    pub max_spread: Option<f64>,
    pub stake: f64,
    pub latency_ms: i64,
}

/// 网格最多展开成多少个策略。
pub const MAX_COMBINATIONS: usize = 5000;

impl Grid {
    /// 展开成一个个策略; 不成立的组合(比如价格下限高于上限)直接跳过。
    pub fn expand(&self) -> Result<Vec<Strategy>, String> {
        let mut total = 1usize;
        for size in [
            self.sides.len(),
            self.from_s.len(),
            self.to_s.len(),
            self.min_price.len(),
            self.max_price.len(),
            self.take_profit.len(),
            self.stop_loss.len(),
            self.exit_at_s.len(),
        ] {
            if size == 0 {
                return Err("每个参数至少要给一个值".into());
            }
            total = total.saturating_mul(size);
        }
        let lookbacks = self.lookback_s.len().max(1) * self.min_move.len().max(1);
        if total.saturating_mul(lookbacks) > MAX_COMBINATIONS {
            return Err(format!("参数组合太多了(超过 {MAX_COMBINATIONS} 个), 请少给几个候选值"));
        }
        let mut out = Vec::new();
        let mut first_error = None;
        for &side in &self.sides {
            // 只有追涨/抄底才用得上 lookback 和 min_move, 别的方向不用为它们重复展开
            let (lookbacks, moves): (Vec<i64>, Vec<f64>) = if side.needs_lookback() {
                (self.lookback_s.clone(), self.min_move.clone())
            } else {
                (vec![self.lookback_s.first().copied().unwrap_or(30)], vec![self.min_move.first().copied().unwrap_or(0.05)])
            };
            for &from_s in &self.from_s {
                for &to_s in &self.to_s {
                    for &min_price in &self.min_price {
                        for &max_price in &self.max_price {
                            for &lookback_s in &lookbacks {
                                for &min_move in &moves {
                                    for &take_profit in &self.take_profit {
                                        for &stop_loss in &self.stop_loss {
                                            for &exit_at_s in &self.exit_at_s {
                                                let strategy = Strategy {
                                                    side,
                                                    from_s,
                                                    to_s,
                                                    min_price,
                                                    max_price,
                                                    lookback_s,
                                                    min_move,
                                                    max_spread: self.max_spread,
                                                    stake: self.stake,
                                                    latency_ms: self.latency_ms,
                                                    take_profit,
                                                    stop_loss,
                                                    exit_at_s,
                                                };
                                                match strategy.validate() {
                                                    Ok(()) => out.push(strategy),
                                                    Err(err) => {
                                                        first_error.get_or_insert(err);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if out.is_empty() {
            return Err(first_error.unwrap_or_else(|| "没有可用的参数组合".into()));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::tests::{replay, round, START};
    use crate::store::tests::book;
    use crate::store::Snapshot;

    const STALE: i64 = 3000;

    fn trade_of(run: RoundRun) -> Trade {
        match run {
            RoundRun::Trade(trade) => trade,
            other => panic!("没有成交: {other:?}"),
        }
    }

    /// 自己摆每一秒的订单簿。
    fn custom(result: Option<RoundResult>, books: impl Fn(i64) -> Book) -> Replay {
        let snaps = (0..=300)
            .map(|second| Snapshot { recv_ms: START * 1000 + second * 1000 + 100, upd_ms: START * 1000 + second * 1000, book: books(second) })
            .collect();
        Replay::new(round(START, result), snaps)
    }

    #[test]
    fn favorite_is_bought_and_settled() {
        // Up 卖一 0.72(每档 1000 份), 费率 2%
        let replay = replay(START, Some(RoundResult::Up), 1000, |_| (70, 72));
        let strategy = Strategy { side: SideRule::Favorite, from_s: 60, to_s: 5, stake: 100.0, ..Strategy::default() };
        let trade = trade_of(run_round(&strategy, &replay, STALE));
        assert_eq!(trade.side, Outcome::Up);
        // 窗口一开(收盘前 60 秒)就有信号; 0.5 秒后的第一帧成交
        assert_eq!(trade.decided_ms, (START + 240) * 1000);
        assert_eq!(trade.entry_ms, (START + 241) * 1000 + 150);
        assert!((trade.entry_price - 0.72).abs() < 1e-12);
        assert!((trade.cost - 100.0).abs() < 1e-9);
        let gross = 100.0 / 0.72;
        let fee = 0.02 * 0.28 * gross;
        assert!((trade.fee - fee).abs() < 1e-9);
        assert!((trade.shares - (gross - fee / 0.72)).abs() < 1e-9);
        assert_eq!(trade.exit, Exit::Settle);
        assert!((trade.back - trade.shares).abs() < 1e-12, "赢了每份兑 1");
        assert!((trade.pnl - (trade.shares - 100.0)).abs() < 1e-12);

        // 同样的盘口, Down 赢: 全亏
        let lost = replay_with(Some(RoundResult::Down));
        let trade = trade_of(run_round(&strategy, &lost, STALE));
        assert!((trade.pnl + 100.0).abs() < 1e-9);
        // 平局每份兑 0.5
        let tie = replay_with(Some(RoundResult::Tie));
        let trade = trade_of(run_round(&strategy, &tie, STALE));
        assert!((trade.back - trade.shares * 0.5).abs() < 1e-12);
        // 没结算: 算不了
        assert_eq!(run_round(&strategy, &replay_with(None), STALE), RoundRun::Unresolved);

        // 冷门方: 买 Down, 卖一价 1 - 0.70 = 0.30
        let underdog = Strategy { side: SideRule::Underdog, ..strategy.clone() };
        let trade = trade_of(run_round(&underdog, &replay, STALE));
        assert_eq!(trade.side, Outcome::Down);
        assert!((trade.entry_price - 0.30).abs() < 1e-9);
        assert!((trade.pnl + 100.0).abs() < 1e-9);
    }

    fn replay_with(result: Option<RoundResult>) -> Replay {
        replay(START, result, 1000, |_| (70, 72))
    }

    #[test]
    fn price_band_limits_entries_and_fills() {
        // 价格在收盘前 30 秒从 0.72 跳到 0.86
        let moving = replay(START, Some(RoundResult::Up), 1000, |second| if second < 270 { (70, 72) } else { (84, 86) });
        let narrow = Strategy { min_price: 0.80, max_price: 0.90, ..Strategy::default() };
        let trade = trade_of(run_round(&narrow, &moving, STALE));
        assert_eq!(trade.decided_ms, (START + 270) * 1000 + 150, "要等价格进了区间才有信号");
        assert!((trade.entry_price - 0.86).abs() < 1e-12);
        // 区间外: 一直没信号
        let high = Strategy { min_price: 0.90, max_price: 0.95, ..Strategy::default() };
        assert_eq!(run_round(&high, &moving, STALE), RoundRun::NoSignal);
        // 限价就是价格上限: 盘口不够深时只成交一部分。每档 10 份: 0.72 和 0.73 两档共 14.5 USDT
        let thin = replay(START, Some(RoundResult::Up), 10, |_| (70, 72));
        let capped = Strategy { max_price: 0.72, ..Strategy::default() };
        let trade = trade_of(run_round(&capped, &thin, STALE));
        assert!((trade.cost - 7.2).abs() < 1e-9, "只吃到 0.72 这一档");
        let wide = Strategy { max_price: 0.99, ..Strategy::default() };
        let trade = trade_of(run_round(&wide, &thin, STALE));
        assert!((trade.cost - 14.5).abs() < 1e-9);
        assert!((trade.entry_price - 14.5 / 20.0).abs() < 1e-9);
    }

    #[test]
    fn orders_execute_after_the_latency_at_the_new_price() {
        // 信号出现时卖一 0.72, 一秒后跳到 0.80
        // 窗口一开(第 240 秒)看到的还是上一帧的 0.72, 但订单到的时候已经是 0.80
        let jumpy = replay(START, Some(RoundResult::Up), 1000, |second| if second < 240 { (70, 72) } else { (78, 80) });
        let fast = Strategy { max_price: 0.75, latency_ms: 0, ..Strategy::default() };
        let run = run_round(&fast, &jumpy, STALE);
        assert_eq!(run, RoundRun::Unfilled, "价格跑到限价上面, 一份也买不到");
        // 限价放宽: 按跳价之后的 0.80 成交, 不是信号那一刻的 0.72
        let loose = Strategy { max_price: 0.85, latency_ms: 500, ..Strategy::default() };
        let trade = trade_of(run_round(&loose, &jumpy, STALE));
        assert!((trade.entry_price - 0.80).abs() < 1e-12);
        // 没成交之后还会接着找机会: 价格回到 0.72 后成交
        let dip = replay(START, Some(RoundResult::Up), 1000, |second| if (240..250).contains(&second) { (78, 80) } else { (70, 72) });
        let trade = trade_of(run_round(&fast, &dip, STALE));
        assert!((trade.entry_price - 0.72).abs() < 1e-12);
        assert_eq!(trade.entry_ms, (START + 250) * 1000 + 150);
    }

    #[test]
    fn entries_stop_before_the_close() {
        let replay = replay_with(Some(RoundResult::Up));
        // 进场窗口到收盘前 0 秒, 延迟 2 秒: 最后的信号来不及成交也没关系, 前面的早成交了
        let late = Strategy { from_s: 1, to_s: 0, latency_ms: 2000, ..Strategy::default() };
        assert_eq!(run_round(&late, &replay, STALE), RoundRun::Unfilled, "订单到的时候已经收盘");
        let ok = Strategy { from_s: 3, to_s: 0, latency_ms: 2000, ..Strategy::default() };
        let trade = trade_of(run_round(&ok, &replay, STALE));
        assert!(trade.entry_ms < (START + 300) * 1000);
    }

    #[test]
    fn spread_filter() {
        let wide = replay(START, Some(RoundResult::Up), 1000, |second| if second < 280 { (60, 72) } else { (71, 72) });
        let picky = Strategy { max_spread: Some(0.02), ..Strategy::default() };
        let trade = trade_of(run_round(&picky, &wide, STALE));
        assert_eq!(trade.decided_ms, (START + 280) * 1000 + 150);
        let relaxed = Strategy { max_spread: None, ..Strategy::default() };
        assert_eq!(trade_of(run_round(&relaxed, &wide, STALE)).decided_ms, (START + 240) * 1000);
    }

    #[test]
    fn momentum_and_reversal() {
        // 中间价 0.50, 第 250 秒起跳到 0.60
        let jump = replay(START, Some(RoundResult::Up), 1000, |second| if second < 250 { (49, 51) } else { (59, 61) });
        let momentum = Strategy { side: SideRule::Momentum, lookback_s: 10, min_move: 0.05, from_s: 120, to_s: 5, ..Strategy::default() };
        let trade = trade_of(run_round(&momentum, &jump, STALE));
        assert_eq!(trade.side, Outcome::Up);
        assert_eq!(trade.decided_ms, (START + 250) * 1000 + 150);
        assert!((trade.entry_price - 0.61).abs() < 1e-12);
        let reversal = Strategy { side: SideRule::Reversal, ..momentum.clone() };
        let trade = trade_of(run_round(&reversal, &jump, STALE));
        assert_eq!(trade.side, Outcome::Down);
        assert!((trade.entry_price - 0.41).abs() < 1e-9);
        // 变动不够大: 没信号
        let big = Strategy { min_move: 0.2, ..momentum.clone() };
        assert_eq!(run_round(&big, &jump, STALE), RoundRun::NoSignal);
        // 跳价 10 秒之后, 和 10 秒前比已经没有变化
        let later = Strategy { from_s: 35, ..momentum.clone() };
        assert_eq!(run_round(&later, &jump, STALE), RoundRun::NoSignal);
    }

    #[test]
    fn take_profit_stop_loss_and_timed_exits() {
        // 0.72 买入; 第 260 秒起买一涨到 0.85
        let rally = replay(START, None, 1000, |second| if second < 260 { (70, 72) } else { (85, 87) });
        let take = Strategy { take_profit: Some(0.10), ..Strategy::default() };
        let trade = trade_of(run_round(&take, &rally, STALE));
        assert_eq!(trade.exit, Exit::TakeProfit);
        assert_eq!(trade.exit_ms, Some((START + 261) * 1000 + 150), "看到 0.85 之后过 0.5 秒才卖出");
        assert!((trade.exit_price.unwrap() - 0.85).abs() < 1e-12);
        let sell_fee = 0.02 * 0.15 * trade.shares;
        assert!((trade.back - (trade.shares * 0.85 - sell_fee)).abs() < 1e-9);
        assert!((trade.pnl - (trade.back - 100.0)).abs() < 1e-12);
        assert!(trade.pnl > 0.0);
        assert_eq!(trade.result, None, "中途卖光了, 不需要结算结果");

        // 止损: 第 260 秒起买一跌到 0.55
        let slump = replay(START, None, 1000, |second| if second < 260 { (70, 72) } else { (55, 57) });
        let stop = Strategy { stop_loss: Some(0.10), take_profit: Some(0.10), ..Strategy::default() };
        let trade = trade_of(run_round(&stop, &slump, STALE));
        assert_eq!(trade.exit, Exit::StopLoss);
        assert!((trade.exit_price.unwrap() - 0.55).abs() < 1e-12);
        assert!(trade.pnl < 0.0);

        // 到点平仓
        let flat = replay(START, None, 1000, |_| (70, 72));
        let timed = Strategy { exit_at_s: Some(3), ..Strategy::default() };
        let trade = trade_of(run_round(&timed, &flat, STALE));
        assert_eq!(trade.exit, Exit::Timed);
        assert_eq!(trade.exit_ms, Some((START + 298) * 1000 + 150));
        assert!((trade.exit_price.unwrap() - 0.70).abs() < 1e-12);

        // 止盈没触发、也没结果: 算不了
        assert_eq!(run_round(&take, &flat, STALE), RoundRun::Unresolved);
        // 有结果就按结算算
        let settled = replay(START, Some(RoundResult::Up), 1000, |_| (70, 72));
        assert_eq!(trade_of(run_round(&take, &settled, STALE)).exit, Exit::Settle);
    }

    #[test]
    fn partial_exits_keep_the_rest_to_settlement() {
        // 买盘很薄: 止盈时只能卖掉一部分
        let thin_bids = custom(Some(RoundResult::Up), |second| {
            if second < 260 {
                book(&[(70, 100_000)], &[(72, 100_000)])
            } else {
                book(&[(85, 5_000)], &[(87, 100_000)])
            }
        });
        let take = Strategy { take_profit: Some(0.10), ..Strategy::default() };
        let trade = trade_of(run_round(&take, &thin_bids, STALE));
        assert_eq!(trade.exit, Exit::TakeProfit);
        let sold = 50.0;
        let expected = sold * 0.85 - 0.02 * 0.15 * sold + (trade.shares - sold) * 1.0;
        assert!((trade.back - expected).abs() < 1e-9);
        // 卖掉了多少单独记着: 明细里据此标出"只卖出一部分"
        assert!((trade.sold - sold).abs() < 1e-9 && trade.sold < trade.shares);
        assert!((trade_json(&trade)["sold"].as_f64().unwrap() - sold).abs() < 1e-9);
        // 买盘够厚时全部卖掉; 持有到结算的没有卖出
        let rally = replay(START, None, 1000, |second| if second < 260 { (70, 72) } else { (85, 87) });
        let whole = trade_of(run_round(&take, &rally, STALE));
        assert!((whole.sold - whole.shares).abs() < 1e-9);
        let held = trade_of(run_round(&Strategy::default(), &thin_bids, STALE));
        assert_eq!((held.exit, held.sold), (Exit::Settle, 0.0));
    }

    /// 每秒一帧(第 second 秒的那一帧在 second + 0.1 秒收到), 可以抽掉几帧。
    fn frames(result: Option<RoundResult>, missing: std::ops::RangeInclusive<i64>, books: impl Fn(i64) -> Book) -> Replay {
        let mut replay = custom(result, books);
        replay.snaps.retain(|snap| !missing.contains(&((snap.recv_ms - START * 1000) / 1000)));
        replay
    }

    fn at(second: i64) -> i64 {
        (START + second) * 1000 + 100
    }

    #[test]
    fn a_sell_is_not_retried_before_its_outcome_is_known() {
        // 下单延迟 2 秒, 比录制间隔(1 秒)长: 一张单在路上的时候会有新的帧进来
        let slow = Strategy { take_profit: Some(0.10), latency_ms: 2000, ..Strategy::default() };
        let bids = |cents: u16| book(&[(cents, 100_000)], &[(cents + 2, 100_000)]);
        let none = || book(&[], &[(87, 100_000)]);

        // 0.72 买入。第 260 秒买一到 0.85, 触发止盈; 卖单第 262 秒到, 那一帧正好没有买盘 —— 没卖掉。
        // 这个结果是第 262 秒才知道的, 所以下一次决定在第 263 秒(那时买一 0.83, 还够止盈), 卖单第 265 秒到, 按那时的 0.90 成交。
        // (第 261 秒也够止盈, 但那时上一张单还在路上: 不能在那一刻"提前"再下一张、于第 263 秒按 0.83 卖掉)
        let recovers = custom(None, |second| match second {
            0..=259 => bids(70),
            260 | 261 => bids(85),
            262 => none(),
            263 | 264 => bids(83),
            _ => bids(90),
        });
        let trade = trade_of(run_round(&slow, &recovers, STALE));
        assert_eq!((trade.decided_ms, trade.entry_ms), ((START + 240) * 1000, at(242)));
        assert_eq!((trade.exit, trade.exit_ms), (Exit::TakeProfit, Some(at(265))));
        assert!((trade.exit_price.unwrap() - 0.90).abs() < 1e-12, "{:?}", trade.exit_price);
        assert!((trade.sold - trade.shares).abs() < 1e-9);
        let fee = 0.02 * 0.10 * trade.shares;
        assert!((trade.back - (trade.shares * 0.90 - fee)).abs() < 1e-9);

        // 知道没卖掉的时候, 价格已经回落到止盈线以下: 不再卖, 拿到结算
        // (按错的时间线, 会凭第 261 秒的价格下单, 于第 263 秒按 0.75 "止盈"卖掉)
        let fades = custom(Some(RoundResult::Up), |second| match second {
            0..=259 => bids(70),
            260 | 261 => bids(85),
            262 => none(),
            _ => bids(75),
        });
        let trade = trade_of(run_round(&slow, &fades, STALE));
        assert_eq!((trade.exit, trade.exit_ms, trade.exit_price, trade.sold), (Exit::Settle, None, None, 0.0));
        assert!((trade.back - trade.shares).abs() < 1e-12);

        // 止损也一样: 第 260 秒跌破止损线, 卖单第 262 秒到时没有买盘; 第 263 秒再决定, 第 265 秒按 0.40 卖掉
        let stop = Strategy { stop_loss: Some(0.10), latency_ms: 2000, ..Strategy::default() };
        let slump = custom(None, |second| match second {
            0..=259 => bids(70),
            260 | 261 => bids(55),
            262 => none(),
            263 | 264 => bids(50),
            _ => bids(40),
        });
        let trade = trade_of(run_round(&stop, &slump, STALE));
        assert_eq!((trade.exit, trade.exit_ms), (Exit::StopLoss, Some(at(265))));
        assert!((trade.exit_price.unwrap() - 0.40).abs() < 1e-12);

        // 到点平仓(收盘前 30 秒): 第 270 秒决定, 第 272 秒没有买盘; 第 273 秒再决定, 第 275 秒卖掉
        let timed = Strategy { exit_at_s: Some(30), latency_ms: 2000, ..Strategy::default() };
        let empty_once = custom(None, |second| match second {
            272 => none(),
            0..=274 => bids(70),
            _ => bids(60),
        });
        let trade = trade_of(run_round(&timed, &empty_once, STALE));
        assert_eq!((trade.exit, trade.exit_ms), (Exit::Timed, Some(at(275))));
        assert!((trade.exit_price.unwrap() - 0.60).abs() < 1e-12);
        // 延迟比录制间隔短的时候(默认 0.5 秒), 落空之后的下一帧就能再决定: 第 270 秒决定的那张第 271 秒到, 没有买盘;
        // 第 272 秒再决定, 第 273 秒成交
        let quick = Strategy { latency_ms: 500, ..timed.clone() };
        let empty_sooner = custom(None, |second| if second == 271 { none() } else { bids(70) });
        let trade = trade_of(run_round(&quick, &empty_sooner, STALE));
        assert_eq!((trade.exit, trade.exit_ms), (Exit::Timed, Some(at(273))));
        // 买盘一直都在的话, 第 270 秒决定, 第 271 秒就卖掉了
        let trade = trade_of(run_round(&quick, &custom(None, |_| bids(70)), STALE));
        assert_eq!((trade.exit, trade.exit_ms), (Exit::Timed, Some(at(271))));
    }

    #[test]
    fn an_order_that_arrives_in_a_recording_gap_counts_as_unfilled() {
        let slow = Strategy { take_profit: Some(0.10), latency_ms: 2000, ..Strategy::default() };
        let bids = |cents: u16| book(&[(cents, 100_000)], &[(cents + 2, 100_000)]);
        // 卖出: 第 260.1 秒触发止盈, 卖单第 262.1 秒到; 第 262 ~ 265 秒没录到(下一帧在 4 秒之后, 太久了) —— 这张单的下落看不到。
        // 当它没成交; 等录制恢复(第 266.1 秒)再决定, 第 268.1 秒卖掉。以前是从此不再卖、拿到结算。
        // (第 261.1 秒那一帧也够止盈, 它的卖单第 263.1 秒到、离第 266.1 秒那一帧正好 3 秒、算得出成交 —— 但那时上一张单还在路上, 不能下)
        let gap = frames(None, 262..=265, |second| if second < 260 { bids(70) } else { bids(85) });
        let trade = trade_of(run_round(&slow, &gap, STALE));
        assert_eq!((trade.exit, trade.exit_ms), (Exit::TakeProfit, Some(at(268))));
        // 录制到收盘都没有恢复: 没有卖出, 要结算结果才能算
        let lost = frames(None, 262..=300, |second| if second < 260 { bids(70) } else { bids(85) });
        assert_eq!(run_round(&slow, &lost, STALE), RoundRun::Unresolved);
        let lost = frames(Some(RoundResult::Down), 262..=300, |second| if second < 260 { bids(70) } else { bids(85) });
        let trade = trade_of(run_round(&slow, &lost, STALE));
        assert_eq!((trade.exit, trade.sold, trade.back), (Exit::Settle, 0.0, 0.0));
        // 决定得太晚、卖单到的时候已经收盘了: 也是拿到结算
        let late = custom(Some(RoundResult::Up), |second| if second < 299 { bids(70) } else { bids(85) });
        let trade = trade_of(run_round(&slow, &late, STALE));
        assert_eq!((trade.exit, trade.sold), (Exit::Settle, 0.0));

        // 买入: 窗口一开(第 240.0 秒)就下单, 第 242.0 秒到; 第 242 ~ 244 秒没录到, 下一帧(第 245.1 秒)离得太远 —— 看不到下落, 当没成交。
        // 这张单还在路上的时候(第 240.1、241.1 秒的两帧)不会再下一张; 第 245.1 秒再决定, 第 247.1 秒成交
        let entry_gap = frames(Some(RoundResult::Up), 242..=244, |_| bids(70));
        let trade = trade_of(run_round(&Strategy { latency_ms: 2000, ..Strategy::default() }, &entry_gap, STALE));
        assert_eq!((trade.decided_ms, trade.entry_ms), (at(245), at(247)));
        // 没有缺口时: 第 240.0 秒决定, 第 242.1 秒那一帧成交
        let whole = custom(Some(RoundResult::Up), |_| bids(70));
        let trade = trade_of(run_round(&Strategy { latency_ms: 2000, ..Strategy::default() }, &whole, STALE));
        assert_eq!((trade.decided_ms, trade.entry_ms), ((START + 240) * 1000, at(242)));
    }

    #[test]
    fn favorite_needs_a_clear_side() {
        // 两边卖一价一样高: 没有热门方
        let even = custom(Some(RoundResult::Up), |_| book(&[(45, 100_000)], &[(55, 100_000)]));
        assert_eq!(run_round(&Strategy::default(), &even, STALE), RoundRun::NoSignal);
        // 赢面大的一边没有卖盘(只剩 Down 能买, 卖一 0.02): 热门方买不到, 冷门方能买
        let lopsided = custom(Some(RoundResult::Up), |_| book(&[(98, 100_000)], &[]));
        assert_eq!(run_round(&Strategy::default(), &lopsided, STALE), RoundRun::NoSignal);
        let underdog = Strategy { side: SideRule::Underdog, ..Strategy::default() };
        let trade = trade_of(run_round(&underdog, &lopsided, STALE));
        assert_eq!(trade.side, Outcome::Down);
        assert!((trade.entry_price - 0.02).abs() < 1e-9);
    }

    #[test]
    fn gaps_in_the_recording_are_not_traded() {
        let mut holey = replay_with(Some(RoundResult::Up));
        // 收盘前 70 秒起没录到
        holey.snaps.retain(|snap| snap.recv_ms < (START + 230) * 1000);
        assert_eq!(run_round(&Strategy::default(), &holey, STALE), RoundRun::NoSignal);
    }

    #[test]
    fn metrics_summarise_trades() {
        let mut report = Report::new(Strategy::default());
        for (index, result) in [RoundResult::Up, RoundResult::Down, RoundResult::Up, RoundResult::Up].into_iter().enumerate() {
            report.add(&replay(START + index as i64 * 300, Some(result), 1000, |_| (70, 72)), STALE);
        }
        report.add(&replay(START + 1200, None, 1000, |_| (70, 72)), STALE);
        report.add(&replay(START + 1500, Some(RoundResult::Up), 1000, |_| (45, 55)), STALE);
        assert_eq!((report.rounds, report.unresolved, report.no_signal, report.trades.len()), (6, 1, 1, 4));
        let metrics = report.metrics();
        let win = report.trades[0].pnl;
        assert!(win > 0.0);
        assert_eq!((metrics.entries, metrics.wins), (4, 3));
        assert!((metrics.cost - 400.0).abs() < 1e-9);
        assert!((metrics.pnl - (3.0 * win - 100.0)).abs() < 1e-9);
        assert!((metrics.roi().unwrap() - metrics.pnl / 400.0).abs() < 1e-12);
        assert!((metrics.avg_price - 0.72).abs() < 1e-12);
        assert!((metrics.max_drawdown - 100.0).abs() < 1e-9);
        assert!((metrics.best - win).abs() < 1e-12 && (metrics.worst + 100.0).abs() < 1e-9);
        assert!((metrics.first_half - (win - 100.0)).abs() < 1e-9);
        assert!((metrics.second_half - 2.0 * win).abs() < 1e-9);
        assert_eq!(metrics.win_rate(), Some(0.75));
        let json = report.summary_json();
        assert_eq!(json["entries"], 4);
        assert_eq!(json["strategy"]["side"], "favorite");
        assert_eq!(trade_json(&report.trades[1])["result"], "down");

        let empty = metrics_of(&[]);
        assert_eq!((empty.entries, empty.win_rate(), empty.roi()), (0, None, None));
        assert_eq!(empty, Metrics::default());
        assert_eq!(metrics_of(&report.trades), metrics);
    }

    #[test]
    fn summary_only_reports_give_the_same_numbers_without_keeping_trades() {
        let mut full = Report::new(Strategy::default());
        let mut slim = Report::summary_only(Strategy::default());
        let results = [RoundResult::Down, RoundResult::Up, RoundResult::Up, RoundResult::Down, RoundResult::Up];
        for (index, result) in results.into_iter().enumerate() {
            let round = replay(START + index as i64 * 300, Some(result), 1000, |_| (60 + index as u16 * 5, 62 + index as u16 * 5));
            full.add(&round, STALE);
            slim.add(&round, STALE);
        }
        assert_eq!((full.trades.len(), full.entries()), (5, 5));
        assert_eq!((slim.trades.len(), slim.entries()), (0, 5));
        assert_eq!(slim.metrics(), full.metrics());
        assert_eq!(slim.summary_json(), full.summary_json());
        let metrics = slim.metrics();
        assert_eq!(metrics.wins, 3);
        // 5 笔对半分: 前 2 笔(一输一赢)和后 3 笔
        assert!((metrics.first_half - (full.trades[0].pnl + full.trades[1].pnl)).abs() < 1e-9);
        assert!((metrics.first_half + metrics.second_half - metrics.pnl).abs() < 1e-9);
        // 累计盈亏从没高过 0, 最低点在第 4 笔之后: 回撤就是前 4 笔合计亏掉的
        let lowest: f64 = full.trades[..4].iter().map(|trade| trade.pnl).sum();
        assert!(lowest < -100.0 && (metrics.max_drawdown + lowest).abs() < 1e-9);
        assert!((metrics.best - full.trades[1].pnl).abs() < 1e-12 && (metrics.worst + 100.0).abs() < 1e-9);
    }

    #[test]
    fn trades_priced_with_a_guessed_fee_are_counted() {
        let mut report = Report::new(Strategy::default());
        let known = replay(START, Some(RoundResult::Up), 1000, |_| (70, 72));
        let mut guessed = replay(START + 300, Some(RoundResult::Up), 1000, |_| (70, 72));
        guessed.round.fee_known = false;
        // 没结算的一轮没有交易, 费率是不是估的都不影响结果
        let mut open = replay(START + 600, None, 1000, |_| (70, 72));
        open.round.fee_known = false;
        for round in [&known, &guessed, &open] {
            report.add(round, STALE);
        }
        assert_eq!((report.entries(), report.unresolved, report.guessed_fees), (2, 1, 1));
        assert_eq!(report.summary_json()["guessedFees"], 1);
    }

    #[test]
    fn strategies_are_validated_and_described() {
        assert!(Strategy::default().validate().is_ok());
        assert!(Strategy { from_s: 5, to_s: 60, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { min_price: 0.9, max_price: 0.8, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { stake: 0.0, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { side: SideRule::Momentum, min_move: 0.0, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { side: SideRule::Momentum, min_move: f64::INFINITY, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { side: SideRule::Momentum, min_move: f64::NAN, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { take_profit: Some(0.0), ..Strategy::default() }.validate().is_err());
        assert!(Strategy { latency_ms: -1, ..Strategy::default() }.validate().is_err());
        assert!(Strategy { exit_at_s: Some(10), ..Strategy::default() }.validate().is_err(), "平仓时刻要在进场窗口之后");
        assert!(Strategy { exit_at_s: Some(3), ..Strategy::default() }.validate().is_ok());
        let text = Strategy { min_price: 0.6, max_price: 0.9, take_profit: Some(0.1), ..Strategy::default() }.describe();
        assert_eq!(text, "买热门方(卖一价 0.60~0.90), 收盘前 60~5 秒进场, 每次 100 USDT, 止盈 +0.10, 下单延迟 0.5 秒");
        assert_eq!(Strategy::default().describe(), "买热门方(卖一价 0.00~1.00), 收盘前 60~5 秒进场, 每次 100 USDT, 持有到结算, 下单延迟 0.5 秒");
        for code in ["up", "down", "favorite", "underdog", "momentum", "reversal"] {
            assert_eq!(SideRule::parse(code).unwrap().code(), code);
        }
        assert_eq!(SideRule::parse("热门"), Some(SideRule::Favorite));
        assert_eq!(SideRule::parse("sideways"), None);
        assert_eq!(trim_number(100.0), "100");
        assert_eq!(trim_number(0.5), "0.5");
    }

    #[test]
    fn grids_expand_to_valid_combinations() {
        let grid = Grid {
            sides: vec![SideRule::Favorite, SideRule::Momentum],
            from_s: vec![120, 60],
            to_s: vec![5],
            min_price: vec![0.6, 0.8],
            max_price: vec![0.7, 0.9],
            lookback_s: vec![10, 30],
            min_move: vec![0.05],
            take_profit: vec![None],
            stop_loss: vec![None],
            exit_at_s: vec![None],
            max_spread: None,
            stake: 50.0,
            latency_ms: 300,
        };
        let strategies = grid.expand().unwrap();
        // 价格组合 (0.8, 0.7) 不成立: 每个方向 2 × 3 = 6 个; 追涨再乘 2 个 lookback
        assert_eq!(strategies.len(), 6 + 12);
        assert!(strategies.iter().all(|strategy| strategy.stake == 50.0 && strategy.latency_ms == 300));
        assert!(strategies.iter().all(|strategy| strategy.validate().is_ok()));

        let impossible = Grid { min_price: vec![0.9], max_price: vec![0.5], ..grid.clone() };
        assert!(impossible.expand().unwrap_err().contains("价格区间不对"));
        let empty = Grid { from_s: vec![], ..grid.clone() };
        assert!(empty.expand().is_err());
        let huge = Grid { from_s: (10..200).collect(), min_price: (0..50).map(|step| step as f64 / 100.0).collect(), ..grid };
        assert!(huge.expand().unwrap_err().contains("参数组合太多"));
    }
}
