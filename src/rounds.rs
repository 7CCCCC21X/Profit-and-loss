//! 一轮的账: 把一轮的全部成交拆到每个地址头上, 算出各自的盈亏和交易方式; 以及一个地址和每个对手的往来。
//!
//! 记账逻辑与 `ledger.rs`(账户盈亏)完全相同, 只是这里对事件里的每一个地址都记。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::client::{paginate, Api, Query, PAGE_SIZE};
use crate::clock;
use crate::dec::{Dec, Rounding};
use crate::error::{Error, Res};
use crate::ledger::{
    event_key, fee_token, from_wei, maker_rebates, makers_complete, outcome_payouts, taker_fill_price, taker_notional, Market, Role, RoundPnl,
};
use crate::py::{equal, float_of, int_of, repr, repr_str, round_int, round_places, text_of, text_or_empty, truthy};

/// 计算方法或存储格式变了就加 1, 旧缓存会自动重算
pub const CACHE_VERSION: i64 = 3;
/// 买入金额按入场时间分成几段: 开盘前 + 把一轮均分成 5 段(5 分钟市场就是每分钟一段)
pub const PHASES: usize = 6;
/// 每一轮的价格走势分成几格: 开盘前 + 把一轮均分成 10 格(5 分钟市场就是每 30 秒一格)
pub const PATH_BUCKETS: usize = 11;

/// 缓存里每个地址在一轮中的数据, 顺序即存储顺序。金额、份额都是百万分之一的整数。
/// a / b 是这一轮的两个方向(按 indexSet 从小到大, 涨跌市场里 a = Up, b = Down)。
pub const FIELDS: [&str; 21] = [
    "pnl", "maker_volume", "fees", "rebates", "fills",
    "buy_a", "buy_shares_a", "sell_a", "sell_shares_a", // 方向 a: 买入金额/份额, 卖出金额/份额
    "buy_b", "buy_shares_b", "sell_b", "sell_shares_b", // 方向 b
    "t_first", "t_last", // 首笔、末笔成交距开盘的秒数(开盘前为负)
    "buy_pre", "buy_p1", "buy_p2", "buy_p3", "buy_p4", "buy_p5", // 各时间段的买入金额
];

/// [`FIELDS`] 里各项的位置(整张表都列在这儿, 不是每一项都单独用得上)。
#[allow(dead_code)]
pub mod f {
    pub const PNL: usize = 0;
    pub const MAKER_VOLUME: usize = 1;
    pub const FEES: usize = 2;
    pub const REBATES: usize = 3;
    pub const FILLS: usize = 4;
    pub const BUY_A: usize = 5;
    pub const BUY_SHARES_A: usize = 6;
    pub const SELL_A: usize = 7;
    pub const SELL_SHARES_A: usize = 8;
    pub const BUY_B: usize = 9;
    pub const BUY_SHARES_B: usize = 10;
    pub const SELL_B: usize = 11;
    pub const SELL_SHARES_B: usize = 12;
    pub const T_FIRST: usize = 13;
    pub const T_LAST: usize = 14;
    pub const BUY_PRE: usize = 15;
    pub const BUY_P5: usize = 20;
}

/// 一个地址在若干轮里的合计(排行榜的一行)。前 7 个是按轮次数出来的, 后面的直接把 [`FIELDS`] 里
/// 同名的两段(挂单成交额 ~ 各方向买卖, 各时间段买入金额)逐项相加。
pub const SUM_FIELDS: [&str; 25] = [
    "pnl", "rounds", "wins", "losses",
    "gain", // 盈利轮次的盈利合计(亏损合计 = gain - pnl), 用来算盈亏比
    "dir_rounds", "dir_wins", // 有净方向且分出涨跌的轮数, 其中净方向押对的轮数
    "maker_volume", "fees", "rebates", "fills",
    "buy_a", "buy_shares_a", "sell_a", "sell_shares_a",
    "buy_b", "buy_shares_b", "sell_b", "sell_shares_b",
    "buy_pre", "buy_p1", "buy_p2", "buy_p3", "buy_p4", "buy_p5",
];

/// [`SUM_FIELDS`] 里各项的位置(整张表都列在这儿, 不是每一项都单独用得上)。
#[allow(dead_code)]
pub mod s {
    pub const PNL: usize = 0;
    pub const ROUNDS: usize = 1;
    pub const WINS: usize = 2;
    pub const LOSSES: usize = 3;
    pub const GAIN: usize = 4;
    pub const DIR_ROUNDS: usize = 5;
    pub const DIR_WINS: usize = 6;
    pub const MAKER_VOLUME: usize = 7;
    pub const FEES: usize = 8;
    pub const REBATES: usize = 9;
    pub const FILLS: usize = 10;
    pub const BUY_A: usize = 11;
    pub const BUY_SHARES_A: usize = 12;
    pub const SELL_A: usize = 13;
    pub const SELL_SHARES_A: usize = 14;
    pub const BUY_B: usize = 15;
    pub const BUY_SHARES_B: usize = 16;
    pub const SELL_B: usize = 17;
    pub const SELL_SHARES_B: usize = 18;
    pub const BUY_PRE: usize = 19;
    pub const BUY_P5: usize = 24;
}

/// FIELDS 里要逐项加进合计的两段, 以及它们在 SUM_FIELDS 里的位置
const BODY: std::ops::Range<usize> = f::MAKER_VOLUME..f::SELL_SHARES_B + 1;
const TAIL: std::ops::Range<usize> = f::BUY_PRE..f::BUY_P5 + 1;
const SUM_BODY: std::ops::Range<usize> = s::MAKER_VOLUME..s::SELL_SHARES_B + 1;
const SUM_TAIL: std::ops::Range<usize> = s::BUY_PRE..s::BUY_P5 + 1;

static MICRO: LazyLock<Dec> = LazyLock::new(|| Dec::from(1_000_000));

/// 金额(USDT 或份额) -> 缓存里的整数: 百万分之一, 四舍六入五成双。
pub fn micro(value: &Dec) -> Res<i64> {
    (value * &*MICRO)
        .to_integral(Rounding::HalfEven)
        .to_i64()
        .ok_or_else(|| Error::usage(format!("数额超出了能表示的范围: {value}")))
}

pub fn from_micro(value: i64) -> Dec {
    Dec::from(value) / &*MICRO
}

/// 一条 FIELDS 记录里的买入额。
pub fn record_buy(values: &[i64]) -> i64 {
    values[f::BUY_A] + values[f::BUY_B]
}

pub fn record_sell(values: &[i64]) -> i64 {
    values[f::SELL_A] + values[f::SELL_B]
}

/// 成交额 = 买入额 + 卖出额。
pub fn record_volume(values: &[i64]) -> i64 {
    record_buy(values) + record_sell(values)
}

/// 一条 FIELDS 记录的净方向: 正数 = 净买入方向 a(Up), 负数 = 方向 b(Down), 0 = 两边一样多。
///
/// 拆分得到的份额不在成交里, 所以拆分后卖出 Up 的做市地址这里是负数 —— 实际上也确实相当于看跌。
pub fn exposure(values: &[i64]) -> i64 {
    (values[f::BUY_SHARES_A] - values[f::SELL_SHARES_A]) - (values[f::BUY_SHARES_B] - values[f::SELL_SHARES_B])
}

/// 净方向([`exposure`])那一边, 平均一份花了多少(百万分之一 USDT, 0 ~ 1_000_000), 也就是它成交的价格里隐含的胜率。
/// 买这一边的和卖另一边的都算: 卖 1 份 Down 收 0.4, 等于花 0.6 押 Up。没有净方向的是 None。
pub fn lean_price(values: &[i64]) -> Option<i64> {
    let (buy, bought, sell, sold) = match exposure(values) {
        lean if lean > 0 => (f::BUY_A, f::BUY_SHARES_A, f::SELL_B, f::SELL_SHARES_B),
        lean if lean < 0 => (f::BUY_B, f::BUY_SHARES_B, f::SELL_A, f::SELL_SHARES_A),
        _ => return None,
    };
    let shares = i128::from(values[bought]) + i128::from(values[sold]);
    if shares <= 0 {
        return None;
    }
    let cost = i128::from(values[buy]) + i128::from(values[sold]) - i128::from(values[sell]);
    i64::try_from((cost * 1_000_000 / shares).clamp(0, 1_000_000)).ok()
}

/// 这一轮卖得比买得多的份数(两边各算各的, 百万分之一份): 那些是拆分份额得来的, 卖 1 份 Down 收 0.4 等于花 0.6 买 1 份 Up。
/// 这一轮一共买进多少份 = 两边买的 + 这些。
pub fn oversold_shares(values: &[i64]) -> i64 {
    let over = |sold: usize, bought: usize| (values[sold] - values[bought]).max(0);
    over(f::SELL_SHARES_A, f::BUY_SHARES_A) + over(f::SELL_SHARES_B, f::BUY_SHARES_B)
}

/// 没扣手续费、没加返佣的盈亏(百万分之一 USDT)。
pub fn gross_pnl(values: &[i64]) -> i64 {
    values[f::PNL] + values[f::FEES] - values[f::REBATES]
}

/// 把一个地址一轮的 FIELDS 记录累加进它的 SUM_FIELDS 合计。`win` 是这一轮的结果(0 = a 胜, 1 = b 胜)。
///
/// `total` 可以比 SUM_FIELDS 长, 多出来的位置留给调用方自己用。
pub fn add_record(total: &mut [i64], values: &[i64], win: Option<i64>) {
    let pnl = values[f::PNL];
    total[s::PNL] += pnl;
    total[s::ROUNDS] += 1;
    if pnl > 0 {
        total[s::WINS] += 1;
        total[s::GAIN] += pnl;
    } else if pnl < 0 {
        total[s::LOSSES] += 1;
    }
    if let Some(win @ (0 | 1)) = win {
        let lean = exposure(values);
        if lean != 0 {
            total[s::DIR_ROUNDS] += 1;
            if (lean > 0) == (win == 0) {
                total[s::DIR_WINS] += 1;
            }
        }
    }
    for (slot, value) in total[SUM_BODY].iter_mut().zip(&values[BODY]) {
        *slot += value;
    }
    for (slot, value) in total[SUM_TAIL].iter_mut().zip(&values[TAIL]) {
        *slot += value;
    }
}

pub fn total_buy(total: &[i64]) -> i64 {
    total[s::BUY_A] + total[s::BUY_B]
}

pub fn total_sell(total: &[i64]) -> i64 {
    total[s::SELL_A] + total[s::SELL_B]
}

// --------------------------------------------------------------------------- //
// 一轮的盈亏: 把全部成交拆到每个地址头上
// --------------------------------------------------------------------------- //
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// 已结算, 结果已定, 可以缓存
    Settled,
    /// 已结束但还没结算, 下次再拉
    Open,
    /// 这个时间点没有这一轮
    Missing,
    /// 这一轮在平台的新协议上成交(见 [`foreign_protocol`]): 老接口读不到它的成交, 给的是空列表。
    /// 从来不存进缓存 —— 存了就成了"这一轮没人交易"。协议的名字放在 [`RoundResult::result`] 里
    Foreign,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Settled => "settled",
            State::Open => "open",
            State::Missing => "missing",
            State::Foreign => "foreign",
        }
    }

    pub fn parse(text: &str) -> Option<State> {
        match text {
            "settled" => Some(State::Settled),
            "open" => Some(State::Open),
            "missing" => Some(State::Missing),
            _ => None,
        }
    }
}

/// 地址 -> FIELDS 对应的数值, 按第一次出现的先后排。
pub type Stats = IndexMap<String, Vec<i64>>;

#[derive(Clone, Debug, PartialEq)]
pub struct RoundResult {
    pub series: String,
    /// 这一轮开始的 Unix 秒
    pub start: i64,
    pub state: State,
    pub market_id: Option<i64>,
    /// Up / Down / 平局
    pub result: String,
    /// 成交事件数
    pub events: i64,
    pub stats: Stats,
    /// 这一轮本身的信息: outcomes(两个方向的名字)、win(0 = a 胜, 1 = b 胜, 2 = 平局)、
    /// startPrice / endPrice(标的开盘、收盘价)、volume / fees(全场成交额、手续费)、
    /// buy / shares(两个方向各买入的金额、份额)、path / flow(各时间格里方向 a 的成交均价、成交额)、
    /// best / worst(盈亏最多的地址)
    pub meta: Map<String, Value>,
}

impl RoundResult {
    pub fn new(series: &str, start: i64, state: State) -> RoundResult {
        RoundResult {
            series: series.to_string(),
            start,
            state,
            market_id: None,
            result: String::new(),
            events: 0,
            stats: Stats::new(),
            meta: Map::new(),
        }
    }

    #[cfg(test)]
    pub fn slug(&self) -> String {
        crate::clock::round_slug(&self.series, self.start)
    }

    /// 这一轮的结果: 0 = 方向 a 胜, 1 = 方向 b 胜; 平局或不知道时是 `None`。
    pub fn win(&self) -> Option<i64> {
        win_of(&self.meta)
    }
}

/// 从一轮的 meta 里读出胜负(只认 0 和 1)。
pub fn win_of(meta: &Map<String, Value>) -> Option<i64> {
    let win = meta.get("win")?;
    [0i64, 1].into_iter().find(|side| equal(win, &Value::from(*side)))
}

/// 成交时间串(2026-12-03T02:14:52.000Z) -> UTC 微秒。
pub fn event_micros(value: &Value) -> Res<i64> {
    let text = text_of(value);
    text.strip_suffix('Z')
        .and_then(clock::parse_iso_naive)
        .or_else(|| clock::parse_time(&text))
        .ok_or_else(|| Error::usage(format!("无法解析时间: {}", repr_str(&text))))
}

/// 成交时间串(2026-12-03T02:14:52.000Z) -> Unix 秒。
pub fn event_seconds(value: &Value) -> Res<f64> {
    Ok(event_micros(value)? as f64 / 1e6)
}

/// 成交距开盘 offset 秒, 落在第几个时间段: 0 = 开盘前, 1..=phases-1 = 一轮的等分(收盘后入账的算最后一段)。
pub fn phase_of(offset: f64, interval: i64, phases: usize) -> usize {
    if offset < 0.0 {
        return 0;
    }
    let last = phases as i64 - 1;
    let step = crate::py::floor_div(offset * last as f64, interval.max(1) as f64);
    // 浮点数转整数: 太大的数会被截到整数的上限, 反正下面只取到最后一段
    last.min((step as i64).saturating_add(1)).max(0) as usize
}

/// 一个地址在单轮里的异常检测细粒度信号(随成交遍历一次性提取, 存入独立的 `anomaly_signals` 表)。
/// 金额/份额单位均为百万分之一整数(micro)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoundSignal {
    pub taker_fills: i64,
    pub early60_rev_a_usd: i64,
    pub early60_rev_a_shares: i64,
    pub early60_rev_b_usd: i64,
    pub early60_rev_b_shares: i64,
    pub low30_a_usd: i64,
    pub low30_a_shares: i64,
    pub low30_b_usd: i64,
    pub low30_b_shares: i64,
}

impl RoundSignal {
    pub fn is_empty(&self) -> bool {
        self.taker_fills == 0
            && self.early60_rev_a_usd == 0
            && self.early60_rev_b_usd == 0
            && self.low30_a_usd == 0
            && self.low30_b_usd == 0
    }
}

/// 一个地址在一轮里怎么交易的: 分方向的买卖金额和份额、首末成交时间、买入金额的时间分布。
#[derive(Clone, Debug, Default)]
pub struct Activity {
    /// (方向 indexSet, 是否买入) -> USDT
    pub usd: IndexMap<(i64, bool), Dec>,
    /// (方向 indexSet, 是否买入) -> 份额
    pub shares: IndexMap<(i64, bool), Dec>,
    /// 首笔、末笔成交距开盘的秒数
    pub first: Option<f64>,
    pub last: Option<f64>,
    pub phases: [Dec; PHASES],
    /// 开盘后 0..=60s 内主动吃单且成交价 < 0.50 的买入(方向 indexSet -> (USDT, 份额))
    pub early60_rev: IndexMap<i64, (Dec, Dec)>,
    /// 成交价 <= 0.30 的买入(方向 indexSet -> (USDT, 份额))
    pub low30_buy: IndexMap<i64, (Dec, Dec)>,
}

static HALF: LazyLock<Dec> = LazyLock::new(|| Dec::parse("0.5").expect("0.5"));
static LOW30: LazyLock<Dec> = LazyLock::new(|| Dec::parse("0.3").expect("0.3"));

impl Activity {
    pub fn add(&mut self, index: i64, buying: bool, usd: &Dec, shares: &Dec, offset: f64, interval: i64) {
        let key = (index, buying);
        *self.usd.entry(key).or_default() += usd;
        *self.shares.entry(key).or_default() += shares;
        if self.first.is_none_or(|first| offset < first) {
            self.first = Some(offset);
        }
        if self.last.is_none_or(|last| offset > last) {
            self.last = Some(offset);
        }
        if buying {
            self.phases[phase_of(offset, interval, PHASES)] += usd;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_signal(&mut self, role: Role, index: i64, buying: bool, price: &Dec, usd: &Dec, shares: &Dec, offset: f64) {
        if !buying || !usd.is_positive() || !shares.is_positive() {
            return;
        }
        if role == Role::Taker && (0.0..=60.0).contains(&offset) && *price < *HALF {
            let slot = self.early60_rev.entry(index).or_default();
            slot.0 += usd;
            slot.1 += shares;
        }
        if *price <= *LOW30 {
            let slot = self.low30_buy.entry(index).or_default();
            slot.0 += usd;
            slot.1 += shares;
        }
    }

    pub fn usd_of(&self, index: i64, buying: bool) -> Dec {
        self.usd.get(&(index, buying)).cloned().unwrap_or_default()
    }

    pub fn shares_of(&self, index: i64, buying: bool) -> Dec {
        self.shares.get(&(index, buying)).cloned().unwrap_or_default()
    }

    pub fn early60_of(&self, index: i64) -> (Dec, Dec) {
        self.early60_rev.get(&index).cloned().unwrap_or_default()
    }

    pub fn low30_of(&self, index: i64) -> (Dec, Dec) {
        self.low30_buy.get(&index).cloned().unwrap_or_default()
    }
}

/// 一个地址在这一轮里的全部数据。
#[derive(Clone, Debug)]
pub struct Seat {
    /// 原始写法(第一次见到时的大小写)
    pub spelling: String,
    pub book: RoundPnl,
    pub activity: Activity,
    /// 挂单成交额; 没当过挂单方是 `None`
    pub maker_volume: Option<Dec>,
}

/// 一轮的账: 把成交事件逐条记到每个签名地址头上。
///
/// 可以一次喂完(统计已结束的轮次), 也可以边拉边喂(实时监控正在进行的轮次)。
#[derive(Clone, Debug)]
pub struct RoundBook {
    pub start: i64,
    pub rebate_rate: Dec,
    pub interval: i64,
    /// 第一条事件带的市场快照(这一轮每个地址的账都指着它, 不各存一份)
    pub market: Option<Arc<Market>>,
    /// 小写地址 -> 账, 按第一次出现的先后排。一项有近 1 KB, 所以单独放, 表里只留指针:
    /// 表是成倍扩容的, 直接放进去的话空着的位置也要占那么多
    pub seats: IndexMap<String, Box<Seat>>,
    seen: HashSet<String>,
    /// 价格走势: 每一格里成交了多少份、折合方向 a 的价格 × 份额、吃单一侧的成交额
    pub path_shares: [Dec; PATH_BUCKETS],
    pub path_value: [Dec; PATH_BUCKETS],
    pub path_volume: [Dec; PATH_BUCKETS],
    side_a: Option<i64>,
}

fn index_set(leg: &Value) -> Res<i64> {
    int_of(&leg["outcome"]["indexSet"]).ok_or_else(|| Error::usage("成交记录里缺少方向(outcome.indexSet)"))
}

fn is_bid(leg: &Value) -> bool {
    text_or_empty(&leg["quoteType"]).to_lowercase() == "bid"
}

impl RoundBook {
    pub fn new(start: i64, rebate_rate: Dec, interval: i64) -> RoundBook {
        RoundBook {
            start,
            rebate_rate,
            interval,
            market: None,
            seats: IndexMap::new(),
            seen: HashSet::new(),
            path_shares: Default::default(),
            path_value: Default::default(),
            path_volume: Default::default(),
            side_a: None,
        }
    }

    /// 已经记了多少条成交事件。
    pub fn count(&self) -> i64 {
        self.seen.len() as i64
    }

    /// 报错时怎么称呼这一轮。
    fn label(&self) -> String {
        match &self.market {
            Some(market) if truthy(&market.category_slug) => text_of(&market.category_slug),
            _ => "这一轮".into(),
        }
    }

    /// 两个方向的 indexSet, 从小到大(涨跌市场里是 Up、Down)。
    pub fn sides(&self) -> Res<(i64, i64)> {
        let mut outcomes = Vec::new();
        for outcome in self.market.iter().flat_map(|market| &market.outcomes) {
            if !outcome.index_set.is_null() {
                outcomes.push(
                    int_of(&outcome.index_set)
                        .ok_or_else(|| Error::usage(format!("方向编号不是整数: {}", repr(&outcome.index_set))))?,
                );
            }
        }
        outcomes.sort_unstable();
        match outcomes.as_slice() {
            [side_a, side_b] => Ok((*side_a, *side_b)),
            _ => Err(Error::usage(format!("{} 不是两个方向的市场, 排行榜不支持", self.label()))),
        }
    }

    /// 一条成交事件的标识(去重用)。
    pub fn key(event: &Value) -> String {
        event_key(&[
            &event["transactionHash"],
            &event["settlementId"],
            &event["taker"]["hash"],
            &event["executedAt"],
            &event["amountFilled"],
        ])
    }

    /// 这条成交事件记过了吗。
    pub fn has(&self, event: &Value) -> bool {
        self.seen.contains(&Self::key(event))
    }

    /// 记一条成交事件; 重复的事件返回 `false`。
    pub fn add(&mut self, event: &Value) -> Res<bool> {
        let taker = &event["taker"];
        if !self.seen.insert(Self::key(event)) {
            return Ok(false);
        }
        let market = &event["market"];
        match &self.market {
            None => self.market = Some(Arc::new(Market::slim(market))),
            // 涨跌系列每一轮只有一个市场; 万一不是, 宁可报错也不要把两个市场的份额混在一起算
            Some(known) if !equal(&market["id"], &known.id) => {
                return Err(Error::usage(format!("{} 里有不止一个市场, 排行榜不支持这种系列", self.label())));
            }
            Some(_) => {}
        }
        let makers: &[Value] = event["makers"].as_array().map(Vec::as_slice).unwrap_or_default();
        let rebates = if self.rebate_rate.is_positive() {
            maker_rebates(taker, makers, &market["feeRateBps"], &self.rebate_rate)?
        } else {
            Vec::new()
        };
        let offset = event_seconds(&event["executedAt"])? - self.start as f64;

        let taker_shares = from_wei(&taker["amount"])?;
        let raw_taker_price = from_wei(&taker["price"])?;
        let (taker_notional, taker_price) = match taker_notional(taker, makers)? {
            Some(notional) => {
                let price = if taker_shares.is_positive() { &notional / &taker_shares } else { raw_taker_price };
                (notional, price)
            }
            None => (&taker_shares * &raw_taker_price, raw_taker_price),
        };
        self.leg_parsed(Role::Taker, taker, offset, &taker_shares, &taker_price, &taker_notional)?;
        self.trace_parsed(taker, offset, &taker_shares, &taker_price, taker_notional)?;
        for (position, maker) in makers.iter().enumerate() {
            let Some((seat, notional)) = self.leg(Role::Maker, maker, offset)? else {
                continue;
            };
            let seat = &mut self.seats[seat];
            seat.maker_volume = Some(seat.maker_volume.take().unwrap_or_default() + notional);
            if let Some((amount, taker_price)) = rebates.get(position) {
                if !amount.is_zero() {
                    seat.book.apply_rebate(fee_token(taker), index_set(taker)?, amount, taker_price);
                }
            }
        }
        Ok(true)
    }

    /// 把一腿成交记到签它的地址头上, 返回这个地址在 `seats` 里的位置和名义成交额; 没有签名地址的腿不记。
    fn leg(&mut self, role: Role, leg: &Value, offset: f64) -> Res<Option<(usize, Dec)>> {
        if text_or_empty(&leg["signer"]).is_empty() {
            return Ok(None);
        }
        let shares = from_wei(&leg["amount"])?;
        let price = from_wei(&leg["price"])?;
        let notional = &shares * &price;
        let seat = self.leg_parsed(role, leg, offset, &shares, &price, &notional)?;
        Ok(seat.map(|seat| (seat, notional)))
    }

    fn leg_parsed(
        &mut self,
        role: Role,
        leg: &Value,
        offset: f64,
        shares: &Dec,
        price: &Dec,
        notional: &Dec,
    ) -> Res<Option<usize>> {
        let signer = text_or_empty(&leg["signer"]);
        if signer.is_empty() {
            return Ok(None);
        }
        let key = signer.to_lowercase();
        let position = match self.seats.get_index_of(&key) {
            Some(position) => position,
            None => {
                let market = self.market.clone().unwrap_or_else(|| Arc::new(Market::slim(&Value::Null)));
                let market_id = int_of(&market.id).unwrap_or(0);
                let seat = Seat {
                    spelling: signer,
                    book: RoundPnl::new(market, market_id, true),
                    activity: Activity::default(),
                    maker_volume: None,
                };
                self.seats.insert_full(key, Box::new(seat)).0
            }
        };
        let seat = &mut self.seats[position];
        let index = index_set(leg)?;
        let buying = is_bid(leg);
        seat.book.apply_fill_parsed(role, leg, 0, shares, price, notional)?;
        seat.activity.add(index, buying, notional, shares, offset, self.interval);
        seat.activity.add_signal(role, index, buying, price, notional, shares, offset);
        Ok(Some(position))
    }

    /// 把这笔成交记进价格走势。买卖方向 b 的成交价是 p, 就相当于方向 a 的价格是 1 - p。
    fn trace_parsed(&mut self, taker: &Value, offset: f64, shares: &Dec, price: &Dec, notional: Dec) -> Res<()> {
        let index = &taker["outcome"]["indexSet"];
        if !shares.is_positive() || index.is_null() {
            return Ok(());
        }
        let side_a = match self.side_a {
            Some(side_a) => side_a,
            None => match self.sides() {
                Ok((side_a, _)) => *self.side_a.insert(side_a),
                Err(_) => return Ok(()),
            },
        };
        let bucket = phase_of(offset, self.interval, PATH_BUCKETS);
        self.path_shares[bucket] += shares;
        let quoted = if index_set(taker)? == side_a { price.clone() } else { Dec::one() - price };
        self.path_value[bucket] += quoted * shares;
        self.path_volume[bucket] += notional;
        Ok(())
    }

    /// 每一格里方向 a(Up) 的成交均价; 没有成交的格子是 `None`。
    pub fn price_path(&self) -> Vec<Option<f64>> {
        self.path_value
            .iter()
            .zip(&self.path_shares)
            .map(|(value, shares)| shares.is_positive().then(|| round_places((value / shares).to_f64(), 4)))
            .collect()
    }

    /// 某个地址(小写)在这一轮的数据, 顺序见 [`FIELDS`]; `sides` 是 [`RoundBook::sides`] 的结果。
    pub fn record(&self, address: &str, sides: (i64, i64)) -> Res<Vec<i64>> {
        let seat = self.seats.get(address).ok_or_else(|| Error::usage(format!("这一轮里没有地址 {address}")))?;
        let (book, act) = (&seat.book, &seat.activity);
        let mut values = Vec::with_capacity(FIELDS.len());
        values.push(micro(&book.pnl().unwrap_or_default())?);
        values.push(micro(&seat.maker_volume.clone().unwrap_or_default())?);
        values.push(micro(&book.fees())?);
        values.push(micro(&(&book.rebate_usd + &book.rebate_shares_usd))?);
        values.push(book.fills as i64);
        for index in [sides.0, sides.1] {
            for buying in [true, false] {
                values.push(micro(&act.usd_of(index, buying))?);
                values.push(micro(&act.shares_of(index, buying))?);
            }
        }
        values.push(round_int(act.first.unwrap_or(0.0)));
        values.push(round_int(act.last.unwrap_or(0.0)));
        for amount in &act.phases {
            values.push(micro(amount)?);
        }
        Ok(values)
    }

    /// 这一轮各个地址(小写)的异常检测细粒度信号。
    pub fn signals(&self, sides: (i64, i64)) -> Res<HashMap<String, RoundSignal>> {
        let mut out = HashMap::new();
        for (address, seat) in &self.seats {
            let (e_a_usd, e_a_sh) = seat.activity.early60_of(sides.0);
            let (e_b_usd, e_b_sh) = seat.activity.early60_of(sides.1);
            let (l_a_usd, l_a_sh) = seat.activity.low30_of(sides.0);
            let (l_b_usd, l_b_sh) = seat.activity.low30_of(sides.1);
            let sig = RoundSignal {
                taker_fills: seat.book.taker_fills as i64,
                early60_rev_a_usd: micro(&e_a_usd)?,
                early60_rev_a_shares: micro(&e_a_sh)?,
                early60_rev_b_usd: micro(&e_b_usd)?,
                early60_rev_b_shares: micro(&e_b_sh)?,
                low30_a_usd: micro(&l_a_usd)?,
                low30_a_shares: micro(&l_a_sh)?,
                low30_b_usd: micro(&l_b_usd)?,
                low30_b_shares: micro(&l_b_sh)?,
            };
            if !sig.is_empty() {
                out.insert(address.clone(), sig);
            }
        }
        Ok(out)
    }
}

/// 平台现在这套(老)协议在分类的 `protocol` 里的名字。
///
/// Predict 从 2026-12-17 起逐步把新开的市场放到新协议(PREDICT)上: 分类里的 `protocol` 写着这一轮在哪个协议上成交;
/// 新协议上的成交在另一套接口(v2)里, 这里用的老接口看不到。
const LEGACY_PROTOCOL: &str = "LEGACY";

/// 这一轮(分类)在看板读不了的协议上成交时, 返回那个协议的名字。没写协议的当作老协议(以前的接口不写)。
pub fn foreign_protocol(category: &Value) -> Option<String> {
    let name = crate::py::strip(category["protocol"].as_str()?);
    (!name.is_empty() && !name.eq_ignore_ascii_case(LEGACY_PROTOCOL)).then(|| name.chars().take(40).collect::<String>().to_uppercase())
}

/// 一轮在哪里成交(见 [`round_venue`])。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Venue {
    /// 老协议: 看板读得到
    Legacy,
    /// 看板读不了的协议, 里面是它的名字
    Foreign(String),
    /// 平台上没有这一轮(还没建出来, 或者休市)
    Missing,
}

/// 问一轮在哪个协议上成交(一次请求, 只看分类)。还没开始的轮次也能问: 平台提前一天左右就建好了。
pub fn round_venue(api: &dyn Api, series: &str, start: i64) -> Result<Venue, crate::api::ApiError> {
    match api.get(&format!("/categories/{}", clock::round_slug(series, start)), &Query::new()) {
        Ok(payload) => Ok(foreign_protocol(&payload["data"]).map_or(Venue::Legacy, Venue::Foreign)),
        Err(err) if err.status == 404 => Ok(Venue::Missing),
        Err(err) => Err(err),
    }
}

/// 接口里的价格(数字或数字写成的字符串) -> 浮点数; 读不出来、不是有限的数都当作没有。
pub fn price(value: &Value) -> Value {
    match float_of(value) {
        Some(number) if number.is_finite() => Value::from(number),
        _ => Value::Null,
    }
}

/// 拉取一轮的全部成交并算出每个地址的盈亏。
///
/// 只统计成交: 拆分/合并不影响已结算轮次的盈亏(1 USDT 换成的一对 Up+Down 结算时
/// 正好兑回 1 USDT), 所以不需要逐个地址去查。`stop` 被置位时尽快停下, 返回 [`Error::Cancelled`]。
#[cfg(test)]
pub fn fetch_round(
    api: &dyn Api,
    series: &str,
    start: i64,
    rebate_rate: &Dec,
    stop: Option<&AtomicBool>,
    interval: i64,
) -> Res<RoundResult> {
    fetch_round_with_signals(api, series, start, rebate_rate, stop, interval).map(|(round, _)| round)
}

/// 同 [`fetch_round`], 同时返回各地址本轮的细粒度异常检测信号(开盘 60 秒低价主动买、≤30¢ 买入等)。
pub fn fetch_round_with_signals(
    api: &dyn Api,
    series: &str,
    start: i64,
    rebate_rate: &Dec,
    stop: Option<&AtomicBool>,
    interval: i64,
) -> Res<(RoundResult, HashMap<String, RoundSignal>)> {
    let slug = crate::clock::round_slug(series, start);
    let mut book = RoundBook::new(start, rebate_rate.clone(), interval);
    for event in paginate(api, "/orders/matches", Query::new().with("categoryId", &slug), PAGE_SIZE) {
        let event = event?;
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(Error::Cancelled(slug));
        }
        book.add(&event)?;
    }

    if book.market.is_none() {
        // 没有任何成交: 可能是这一轮不存在, 也可能只是没人交易, 还可能是换到新协议上成交了(老接口看不到)
        let category = match api.get(&format!("/categories/{slug}"), &Query::new()) {
            Ok(mut payload) => payload["data"].take(),
            Err(err) if err.status == 404 => return Ok((RoundResult::new(series, start, State::Missing), HashMap::new())),
            Err(err) => return Err(err.into()),
        };
        if let Some(protocol) = foreign_protocol(&category) {
            let mut result = RoundResult::new(series, start, State::Foreign);
            result.result = protocol;
            return Ok((result, HashMap::new()));
        }
        match category["markets"].as_array().and_then(|markets| markets.first()) {
            Some(first) => book.market = Some(Arc::new(Market::slim(first))),
            None => return Ok((RoundResult::new(series, start, State::Missing), HashMap::new())),
        }
    }
    let market = book.market.clone().unwrap_or_else(|| Arc::new(Market::slim(&Value::Null)));

    let market_id = match &market.id {
        Value::Null => None,
        id => Some(int_of(id).ok_or_else(|| Error::usage(format!("市场编号不是整数: {}", repr(id))))?),
    };
    let Some(payouts) = outcome_payouts(&market) else {
        let mut result = RoundResult::new(series, start, State::Open);
        result.market_id = market_id;
        result.events = book.count();
        return Ok((result, HashMap::new()));
    };

    let sides = book.sides()?;
    let (side_a, side_b) = sides;
    let name_of = |side: i64| {
        let found = market.outcomes.iter().rev().find(|outcome| int_of(&outcome.index_set) == Some(side));
        found.map(|outcome| text_or_empty(&outcome.name)).unwrap_or_default()
    };
    let mut stats = Stats::with_capacity(book.seats.len());
    for (address, seat) in &book.seats {
        stats.insert(seat.spelling.clone(), book.record(address, sides)?);
    }
    let signals = book.signals(sides)?;
    let won = |side: i64| payouts.iter().any(|(index, value)| *index == side && value.is_positive());
    let (won_a, won_b) = (won(side_a), won(side_b));
    let total = |pick: &dyn Fn(&[i64]) -> i64| stats.values().map(|values| pick(values)).sum::<i64>();

    let mut meta = Map::new();
    meta.insert("outcomes".into(), Value::from(vec![name_of(side_a), name_of(side_b)]));
    meta.insert("win".into(), Value::from(if won_a == won_b { 2 } else if won_a { 0 } else { 1 }));
    meta.insert("startPrice".into(), price(&market.start_price));
    meta.insert("endPrice".into(), price(&market.end_price));
    meta.insert("volume".into(), Value::from(total(&|values| record_volume(values) - values[f::MAKER_VOLUME])));
    meta.insert("fees".into(), Value::from(total(&|values| values[f::FEES])));
    // 全场在两个方向上各买了多少钱、多少份: 能看出资金往哪边押, 以及这一轮的平均成交价
    meta.insert("buy".into(), Value::from(vec![total(&|values| values[f::BUY_A]), total(&|values| values[f::BUY_B])]));
    meta.insert(
        "shares".into(),
        Value::from(vec![total(&|values| values[f::BUY_SHARES_A]), total(&|values| values[f::BUY_SHARES_B])]),
    );
    // 价格走势: 开盘前 + 十等分, 每格里方向 a 的成交均价和成交额
    meta.insert("path".into(), Value::from(book.price_path()));
    let flow: Vec<i64> = book.path_volume.iter().map(micro).collect::<Res<_>>()?;
    meta.insert("flow".into(), Value::from(flow));
    let by_pnl = |(address, values): &(&String, &Vec<i64>)| (values[f::PNL], address.to_string());
    if let (Some(best), Some(worst)) = (stats.iter().max_by_key(by_pnl), stats.iter().min_by_key(by_pnl)) {
        meta.insert("best".into(), Value::Array(vec![Value::from(best.0.as_str()), Value::from(best.1[f::PNL])]));
        meta.insert("worst".into(), Value::Array(vec![Value::from(worst.0.as_str()), Value::from(worst.1[f::PNL])]));
    }

    Ok((
        RoundResult {
            series: series.to_string(),
            start,
            state: State::Settled,
            market_id,
            result: RoundPnl::new(market, market_id.unwrap_or(0), true).result(),
            events: book.count(),
            stats,
            meta,
        },
        signals,
    ))
}

/// [`peek_round`] 问几笔成交。几笔就够: 成交按先后出现在接口里, 挂单明细还没写全的只会是最新出现的那几笔。
pub const PEEK_SIZE: usize = 5;

/// 一轮最新几笔成交的样子(见 [`peek_round`])。
#[derive(Clone, Debug, PartialEq)]
pub struct Peek {
    /// 平台结算了没有(看最新那笔成交带的市场快照); 一笔成交都没有时还不知道(要看分类, 留给 [`fetch_round`])
    pub settled: Option<bool>,
    /// 这几笔成交的挂单明细都写全了
    pub complete: bool,
    /// 最新那笔成交的标识(见 [`RoundBook::key`]); 没有成交是 None
    pub newest: Option<String>,
    /// 若已经结算且判平局(两个方向都胜出): `(startPrice, endPrice)`
    pub tie: Option<(Option<f64>, Option<f64>)>,
}

impl Peek {
    /// 可以拉全了: 结算了(或者还不知道), 最新的成交也都写全了。
    pub fn ready(&self) -> bool {
        self.settled != Some(false) && self.complete
    }
}

/// 只问一轮最新的几笔成交(一次请求, 几 KB): 平台结算了没有、最新的成交写全了没有、最新那笔是哪一笔。
///
/// 看板在一轮刚收盘时用它: 还没结算就先不拉全(结算前算不出盈亏, 拉了也是白下载几千笔成交), 过几秒再问;
/// 拉全以后过一会儿再问一次, 最新那笔变了(收盘后又冒出来成交)就重拉。
pub fn peek_round(api: &dyn Api, series: &str, start: i64) -> Res<Peek> {
    let query = Query::new().with("categoryId", crate::clock::round_slug(series, start)).with("first", PEEK_SIZE);
    let payload = api.get("/orders/matches", &query)?;
    let events = payload["data"].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(newest) = events.first() else {
        return Ok(Peek { settled: None, complete: true, newest: None, tie: None });
    };
    // 数量读不出来的当作写全了: 拉全的时候记账那一步会照样报错
    let complete = events.iter().all(|event| {
        let makers = event["makers"].as_array().map(Vec::as_slice).unwrap_or_default();
        makers_complete(&event["taker"], makers).unwrap_or(true)
    });
    let slim = Market::slim(&newest["market"]);
    let payouts = outcome_payouts(&slim);
    let winners = payouts.as_ref().map_or(0, |list| list.iter().filter(|(_, value)| value.is_positive()).count());
    let tie = (winners >= 2).then(|| (price(&slim.start_price).as_f64(), price(&slim.end_price).as_f64()));
    Ok(Peek {
        settled: Some(payouts.is_some()),
        complete,
        newest: Some(RoundBook::key(newest)),
        tie,
    })
}

// --------------------------------------------------------------------------- //
// 对手方: 一个地址的每一笔成交是和谁做的
// --------------------------------------------------------------------------- //
/// 对手方数据的算法或格式变了就加 1, 存下来的旧数据会重新拉
pub const PAIR_VERSION: i64 = 1;

/// 一个地址在一轮里和某个对手的往来, 顺序即存储顺序。金额、份额都是百万分之一的整数。
pub const PAIR_FIELDS: [&str; 8] = [
    "fills",     // 成交笔数: 吃单的一笔如果吃到几笔挂单, 每笔挂单各算一笔
    "taker_usd", // 我吃单、对方挂单成交的金额
    "maker_usd", // 我挂单、对方吃单成交的金额
    "buy_usd",   // 其中我买入的金额(其余是我卖出的)
    "shares",    // 成交份额
    "edge",      // 我对这个对手的输赢: 按结算价算, 不含手续费和返佣; 对方对我的输赢正好相反
    "t_first",   // 首笔、末笔成交距开盘的秒数
    "t_last",
];

/// [`PAIR_FIELDS`] 里各项的位置(整张表都列在这儿, 不是每一项都单独用得上)。
#[allow(dead_code)]
pub mod p {
    pub const FILLS: usize = 0;
    pub const TAKER_USD: usize = 1;
    pub const MAKER_USD: usize = 2;
    pub const BUY_USD: usize = 3;
    pub const SHARES: usize = 4;
    pub const EDGE: usize = 5;
    pub const T_FIRST: usize = 6;
    pub const T_LAST: usize = 7;
}

/// 一个地址在一轮里按成交价位的账(和对手方数据同一次拉下来): 每个(价位, 方向, 买卖)一行。
/// 看它在 0.49、0.48、0.45 这些价位各买(卖)了多少、拿到结算是赚是亏 —— 盘前预挂的地址就是在几个价位上挂着等人来吃。
pub const LEVEL_FIELDS: [&str; 8] = [
    "price",  // 成交价 × 1000(0.49 是 490)
    "side",   // 0 = 方向 a(涨跌市场里是 Up), 1 = 方向 b(Down)
    "buy",    // 1 是买入, 0 是卖出
    "fills",  // 笔数: 吃单的一笔吃到几笔挂单, 各算一笔(和对手方的笔数一样)
    "shares", // 份数(百万分之一)
    "usd",    // 金额(百万分之一)
    "worth",  // 这些份额结算时值多少(百万分之一; 还没结算是 0): 买入的盈亏是 worth − usd, 卖出的是 usd − worth
    "taker",  // 其中吃单成交的份数(百万分之一), 其余是挂单被吃到的
];

/// [`LEVEL_FIELDS`] 里各项的位置(整张表都列在这儿, 不是每一项都单独用得上)。
#[allow(dead_code)]
pub mod l {
    pub const PRICE: usize = 0;
    pub const SIDE: usize = 1;
    pub const BUY: usize = 2;
    pub const FILLS: usize = 3;
    pub const SHARES: usize = 4;
    pub const USD: usize = 5;
    pub const WORTH: usize = 6;
    pub const TAKER: usize = 7;
}

/// 一个地址在一轮里自己的每一笔(和对手方数据同一次拉的): 什么时候、哪一边、买还是卖、多少。
///
/// 每轮的合计里没有"先后": 它是先买后卖、还是买了又反手, 只有逐笔才看得出来。跟单实测照着它跟着减仓、反手。
pub const TRADE_FIELDS: [&str; 5] = [
    "at",     // 距开盘多少毫秒(负数是开盘前)
    "side",   // 0 = 方向 a(Up), 1 = 方向 b(Down)
    "buy",    // 1 是买入, 0 是卖出
    "shares", // 份数(百万分之一)
    "usd",    // 金额(百万分之一)
];

/// [`TRADE_FIELDS`] 里各项的位置。
pub mod tr {
    pub const AT: usize = 0;
    pub const SIDE: usize = 1;
    pub const BUY: usize = 2;
    pub const SHARES: usize = 3;
    pub const USD: usize = 4;
}

/// 一个价位上的账(还没换算成整数)。
#[derive(Clone, Debug, Default)]
struct Level {
    fills: i64,
    shares: Dec,
    usd: Dec,
    taker: Dec,
}

/// 和某个对手的往来里, 跟结算无关的那几项: 笔数、吃单金额、挂单金额、首末成交时间。
#[derive(Clone, Debug)]
struct Note {
    fills: i64,
    taker_usd: Dec,
    maker_usd: Dec,
    first: f64,
    last: f64,
}

/// 一个地址在一轮里的对手方账。
///
/// 每一笔成交都正好有两方: 吃单的一方, 和被它吃到的某一笔挂单。所以这个地址当吃单方时, 对手是
/// 事件里的每一笔挂单(各按各的数量和价格); 当挂单方时, 对手是吃单方 —— 同一条事件里别的挂单
/// 和它没有关系。自己吃到自己的挂单(自成交)时, 对手就是它自己。
///
/// 两方之间是零和的: 不管是一买一卖, 还是两边各买一个方向(互补撮合)、各卖一个方向, 一方按
/// 结算价算出来赚的, 正好是另一方亏的。把一个地址对所有对手的输赢加起来, 再扣掉它付的手续费、
/// 加上它拿的返佣, 就是它这一轮的盈亏。
/// 对手 -> (方向, 是否买入) -> (份额, 金额)
type PairCells = IndexMap<String, IndexMap<(i64, bool), (Dec, Dec)>>;

#[derive(Clone, Debug)]
pub struct PairBook {
    /// 这个地址(小写)
    pub me: String,
    pub start: i64,
    seen: HashSet<String>,
    spelling: HashMap<String, String>,
    /// 对手 -> (方向, 是否买入) -> (份额, 金额)
    cells: PairCells,
    notes: HashMap<String, Note>,
    /// (方向, 是否买入, 成交价 × 1000) -> 这个价位上的账
    levels: IndexMap<(i64, bool, i64), Level>,
    /// 它自己的每一笔, 按接口给的顺序(新的在前)
    trades: Vec<Trade>,
}

/// 这个地址自己的一笔成交。
#[derive(Clone, Debug)]
struct Trade {
    /// 距开盘多少毫秒(负数是开盘前)
    at: i64,
    /// 方向编号(indexSet)
    index: i64,
    buying: bool,
    shares: Dec,
    usd: Dec,
}

impl PairBook {
    pub fn new(address: &str, start: i64) -> PairBook {
        PairBook {
            me: address.to_lowercase(),
            start,
            seen: HashSet::new(),
            spelling: HashMap::new(),
            cells: IndexMap::new(),
            notes: HashMap::new(),
            levels: IndexMap::new(),
            trades: Vec::new(),
        }
    }

    /// 记一条成交事件(这个地址没参与的事件不会记下任何东西); 重复的事件返回 `false`。
    pub fn add(&mut self, event: &Value) -> Res<bool> {
        let taker = &event["taker"];
        let key = event_key(&[
            &event["transactionHash"],
            &event["settlementId"],
            &taker["hash"],
            &event["executedAt"],
            &event["amountFilled"],
        ]);
        if !self.seen.insert(key) {
            return Ok(false);
        }
        let makers: &[Value] = event["makers"].as_array().map(Vec::as_slice).unwrap_or_default();
        let offset = event_seconds(&event["executedAt"])? - self.start as f64;
        let taker_signer = text_or_empty(&taker["signer"]);
        if taker_signer.to_lowercase() == self.me {
            for maker in makers {
                let shares = from_wei(&maker["amount"])?;
                let usd = taker_fill_price(taker, maker)? * &shares;
                self.slice(&text_or_empty(&maker["signer"]), true, taker, shares, usd, offset)?;
            }
        }
        for maker in makers {
            if text_or_empty(&maker["signer"]).to_lowercase() == self.me {
                let shares = from_wei(&maker["amount"])?;
                let usd = &shares * from_wei(&maker["price"])?;
                self.slice(&taker_signer, false, maker, shares, usd, offset)?;
            }
        }
        Ok(true)
    }

    /// 记一笔: `leg` 是这个地址自己的那一腿, `other` 是对手的地址。
    fn slice(&mut self, other: &str, as_taker: bool, leg: &Value, shares: Dec, usd: Dec, offset: f64) -> Res<()> {
        let index = &leg["outcome"]["indexSet"];
        if other.is_empty() || index.is_null() || !shares.is_positive() {
            return Ok(());
        }
        let index = int_of(index).ok_or_else(|| Error::usage(format!("方向编号不是整数: {}", repr(index))))?;
        let key = other.to_lowercase();
        let at = round_int(offset * 1000.0);
        // 一次吃到几个人的挂单是同一笔: 时间、方向、买卖都一样的挨着的合成一条
        match self.trades.last_mut().filter(|last| last.at == at && last.index == index && last.buying == is_bid(leg)) {
            Some(last) => {
                last.shares += &shares;
                last.usd += &usd;
            }
            None => self.trades.push(Trade { at, index, buying: is_bid(leg), shares: shares.clone(), usd: usd.clone() }),
        }
        self.spelling.entry(key.clone()).or_insert_with(|| other.to_string());
        let cell = self.cells.entry(key.clone()).or_default().entry((index, is_bid(leg))).or_default();
        cell.0 += &shares;
        cell.1 += &usd;
        // 按价位: 这一笔自己的成交价(吃单时按吃到的那笔挂单折成自己这一边的价格), 修约到千分之一
        if let Some(price) = usd.checked_div(&shares) {
            let milli = (price * Dec::from(1000)).to_integral(Rounding::HalfEven).to_i64().unwrap_or(0);
            let level = self.levels.entry((index, is_bid(leg), milli)).or_default();
            level.fills += 1;
            level.shares += &shares;
            level.usd += &usd;
            if as_taker {
                level.taker += &shares;
            }
        }
        let note = self.notes.entry(key).or_insert_with(|| Note {
            fills: 0,
            taker_usd: Dec::zero(),
            maker_usd: Dec::zero(),
            first: offset,
            last: offset,
        });
        note.fills += 1;
        if as_taker {
            note.taker_usd += usd;
        } else {
            note.maker_usd += usd;
        }
        if offset < note.first {
            note.first = offset;
        }
        if offset > note.last {
            note.last = offset;
        }
        Ok(())
    }

    /// 对手地址(原始写法) -> PAIR_FIELDS 对应的数值。`payouts` 是结算后每份各方向兑多少;
    /// 还没结算时传 `None`, 输赢记 0。
    pub fn rows(&self, payouts: Option<&[(i64, Dec)]>) -> Res<Stats> {
        let mut out = Stats::with_capacity(self.cells.len());
        for (key, cells) in &self.cells {
            let (Some(note), Some(spelling)) = (self.notes.get(key), self.spelling.get(key)) else {
                continue;
            };
            let (mut buy, mut shares, mut edge) = (Dec::zero(), Dec::zero(), Dec::zero());
            for ((index, buying), (quantity, usd)) in cells {
                shares += quantity;
                if *buying {
                    buy += usd;
                }
                if let Some(payouts) = payouts {
                    let each = payouts.iter().find(|(known, _)| known == index).map(|(_, value)| value.clone());
                    let worth = quantity * each.unwrap_or_default();
                    edge += if *buying { worth - usd } else { usd - worth };
                }
            }
            out.insert(
                spelling.clone(),
                vec![
                    note.fills,
                    micro(&note.taker_usd)?,
                    micro(&note.maker_usd)?,
                    micro(&buy)?,
                    micro(&shares)?,
                    micro(&edge)?,
                    round_int(note.first),
                    round_int(note.last),
                ],
            );
        }
        Ok(out)
    }
}

impl PairBook {
    /// 按价位的账 -> LEVEL_FIELDS 对应的数值, 价高的在前(一样的价位 Up 在前、买入在前)。
    /// `payouts` 同 [`PairBook::rows`]; `sides` 是两个方向的 indexSet(方向 a 在前, 见 [`RoundBook::sides`])。
    pub fn level_rows(&self, payouts: Option<&[(i64, Dec)]>, sides: (i64, i64)) -> Res<Vec<Vec<i64>>> {
        let mut out = Vec::with_capacity(self.levels.len());
        for ((index, buying, price), level) in &self.levels {
            let side = if *index == sides.0 {
                0
            } else if *index == sides.1 {
                1
            } else {
                continue;
            };
            let each = payouts.and_then(|payouts| payouts.iter().find(|(known, _)| known == index).map(|(_, value)| value.clone())).unwrap_or_default();
            out.push(vec![
                *price,
                side,
                i64::from(*buying),
                level.fills,
                micro(&level.shares)?,
                micro(&level.usd)?,
                micro(&(&level.shares * &each))?,
                micro(&level.taker)?,
            ]);
        }
        out.sort_by_key(|row| (std::cmp::Reverse(row[l::PRICE]), row[l::SIDE], std::cmp::Reverse(row[l::BUY])));
        Ok(out)
    }

    /// 它自己的每一笔 -> TRADE_FIELDS 对应的数值, 早的在前。`sides` 同 [`PairBook::level_rows`]。
    pub fn trade_rows(&self, sides: (i64, i64)) -> Res<Vec<Vec<i64>>> {
        let mut out = Vec::with_capacity(self.trades.len());
        // 接口给的是新的在前: 倒过来再按时间排(同一刻的保持先后)
        for trade in self.trades.iter().rev() {
            let side = if trade.index == sides.0 {
                0
            } else if trade.index == sides.1 {
                1
            } else {
                continue;
            };
            out.push(vec![trade.at, side, i64::from(trade.buying), micro(&trade.shares)?, micro(&trade.usd)?]);
        }
        out.sort_by_key(|row| row[tr::AT]);
        Ok(out)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PairResult {
    pub start: i64,
    pub address: String,
    /// 对手地址 -> PAIR_FIELDS 对应的数值
    pub pairs: Stats,
    /// 这个地址参与的成交事件数
    pub events: i64,
    /// 用这些成交重算出来的这个地址的 FIELDS 记录(没有成交时是 `None`)
    pub record: Option<Vec<i64>>,
    /// 市场是否已经结算(没结算时 pairs 里的输赢都是 0)
    pub settled: bool,
    /// 按成交价位的账(LEVEL_FIELDS); 认不出两个方向时是空的
    pub levels: Vec<Vec<i64>>,
    /// 它自己的每一笔(TRADE_FIELDS), 早的在前; 认不出两个方向时是空的
    pub trades: Vec<Vec<i64>>,
}

/// 拉取某个地址在一轮里参与的全部成交, 算出它和每个对手的往来。
///
/// 只拉这个地址自己的成交(接口按 signerAddress 过滤, 它当吃单方或挂单方的都算), 所以比拉整轮快得多。
pub fn fetch_pairs(
    api: &dyn Api,
    series: &str,
    start: i64,
    address: &str,
    interval: i64,
    stop: Option<&AtomicBool>,
) -> Res<PairResult> {
    let slug = crate::clock::round_slug(series, start);
    let mut pairs = PairBook::new(address, start);
    let mut book = RoundBook::new(start, Dec::zero(), interval);
    let query = Query::new().with("categoryId", &slug).with("signerAddress", address);
    for event in paginate(api, "/orders/matches", query, PAGE_SIZE) {
        let event = event?;
        if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(Error::Cancelled(slug));
        }
        if book.add(&event)? {
            pairs.add(&event)?;
        }
    }
    let payouts = book.market.as_deref().and_then(outcome_payouts);
    let record = match book.seats.contains_key(&pairs.me) {
        true => book.sides().and_then(|sides| book.record(&pairs.me, sides)).ok(),
        false => None,
    };
    let (levels, trades) = match book.sides() {
        Ok(sides) => (pairs.level_rows(payouts.as_deref(), sides)?, pairs.trade_rows(sides)?),
        Err(_) => (Vec::new(), Vec::new()),
    };
    Ok(PairResult {
        start,
        address: address.to_string(),
        pairs: pairs.rows(payouts.as_deref())?,
        events: book.count(),
        record,
        settled: payouts.is_some(),
        levels,
        trades,
    })
}

/// 两条 FIELDS 记录的成交是否一致(笔数、各方向买卖的金额和份额; 不比盈亏和返佣, 它们取决于返佣比例)。
///
/// 用来核对按地址拉回来的成交和当初拉整轮时算的是不是同一批: 一致就说明这个地址的成交拉全了。
pub fn same_trades(record: Option<&[i64]>, cached: Option<&[i64]>) -> bool {
    match (record, cached) {
        (Some(record), Some(cached)) => {
            (f::FILLS..=f::SELL_SHARES_B).all(|index| record.get(index).is_some() && record.get(index) == cached.get(index))
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "rounds_tests.rs"]
mod tests;
