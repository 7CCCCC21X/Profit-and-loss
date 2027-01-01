//! 数据: 按天汇总、地址明细、单轮明细。只读缓存, 不发网络请求; 多个线程可以同时用。

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use indexmap::IndexMap;
use jiff::civil::Date;
use serde::de::{Deserializer, Error as _, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::cache::{decode_stats, find_records, Cache, RawRound};
use crate::clock::{shift_date, Zone};
use crate::error::Res;
use crate::py::{self, dumps, dumps_into, Json};
use crate::rank::day_slots;
use crate::rounds::{add_record, exposure, f, gross_pnl, lean_price, oversold_shares, s, win_of, State, CACHE_VERSION, FIELDS, SUM_FIELDS};

use super::{
    brief, eg, gunzip, gzip, locked, micros_of, row_fields, st, Clock, Fail, Out, DAY_VERSION, EDGE_FIELDS, HOUR_FIELDS, MAX_ADDRESS_DAYS, PAIR_LOW,
    ROUND_FIELDS, SMART_COUNT, STYLE_FIELDS, TAKER_SLACK,
};

/// 一轮的写入标记(Cache::round_stamps): (写入序号, 状态, 写入时间)。
pub type Stamp = (i64, String, i64);

/// 一天的看板数据: (数据签名, gzip 压缩的 JSON)。
pub type Payload = (String, Arc<Vec<u8>>);
/// 榜单的几行: 地址和它的那一排数。
type Lines<'a> = Vec<(&'a str, &'a Vec<i64>)>;

/// 一天的排行榜数据。合计放在内存里, 每多结算一轮就把这一轮加进去, 不用整天重算。
#[derive(Default)]
pub struct DayBoard {
    /// 小写地址 -> SUM_FIELDS 合计 + 最后成交的那一轮 + STYLE_FIELDS(有成交的钟点先记成位图, 写出去时换成个数, 见 add_style) + EDGE_FIELDS
    totals: IndexMap<String, Vec<i64>>,
    spelling: HashMap<String, String>,
    /// 开始时间 -> ROUND_FIELDS
    rounds: BTreeMap<i64, Value>,
    missing: BTreeSet<i64>,
    /// 已经加进来的轮次 -> 当时的写入标记
    pub stamps: HashMap<i64, Stamp>,
    /// 最近加进来的几轮(先后按加进来的)各动了哪些地址(totals 里的位置): 页面只要"从那以后变了的"时用, 见 changed_since
    touched: VecDeque<(i64, Vec<u32>)>,
    rendered: Option<Payload>,
}

/// 记着最近多少轮各动了哪些地址。隔得更久的页面(电脑睡了几个小时)拿整份, 那时候变了的也占了大半
const TOUCHED_ROUNDS: usize = 36;

/// `值 or 默认` 之后取第 index 项。
fn item_or(value: Option<&Value>, index: usize, fallback: [Value; 2]) -> Value {
    match value.filter(|value| py::truthy(value)) {
        Some(value) => value.get(index).cloned().unwrap_or(Value::Null),
        None => fallback[index].clone(),
    }
}

impl DayBoard {
    /// 把缓存里的一轮(Cache::raw_rounds 的一行)加进来。`zone`: 看板的时区(数有成交的钟点用)。
    pub fn absorb(&mut self, row: &RawRound, stamp: Stamp, zone: &Zone) -> Res<()> {
        let hour = zone.hour_of(row.start.saturating_mul(1_000_000));
        self.absorb_with_hour(row, stamp, hour)
    }

    /// 按调用方指定的小时桶编号吸纳一轮(滚动多日/跨夏令时窗口使用相对小时桶避免 0..23 碰撞)。
    pub fn absorb_with_hour(&mut self, row: &RawRound, stamp: Stamp, hour: i64) -> Res<()> {
        let start = row.start;
        if self.stamps.contains_key(&start) {
            return Ok(());
        }
        self.stamps.insert(start, stamp);
        self.touched.push_back((start, Vec::new()));
        if self.touched.len() > TOUCHED_ROUNDS {
            self.touched.pop_front();
        }
        match State::parse(&row.state) {
            Some(State::Missing) => {
                self.missing.insert(start);
                return Ok(());
            }
            Some(State::Settled) => {}
            _ => return Ok(()),
        }
        let meta = row.meta()?;
        let win = win_of(&meta);
        let width = SUM_FIELDS.len();
        for (address, values) in decode_stats(row.data.as_deref())? {
            let key = address.to_lowercase();
            let entry = self.totals.entry(key);
            if let Some((_, addresses)) = self.touched.back_mut() {
                addresses.push(entry.index() as u32);
            }
            let total = match entry {
                indexmap::map::Entry::Occupied(entry) => entry.into_mut(),
                indexmap::map::Entry::Vacant(entry) => {
                    self.spelling.insert(entry.key().clone(), address);
                    entry.insert(vec![0; width + 1 + STYLE_FIELDS.len() + EDGE_FIELDS.len()])
                }
            };
            add_record(total, &values, win);
            let last_at = start.saturating_add(values.get(f::T_LAST).copied().unwrap_or(0));
            if last_at > total[width] {
                total[width] = last_at;
            }
            let prev_hours = total[width + 1 + st::ACTIVE_HOURS];
            add_style(&mut total[width + 1..], &values, hour.min(23));
            if hour > 23 {
                total[width + 1 + st::ACTIVE_HOURS] = prev_hours | (1i64 << hour.clamp(0, 62));
            }
            add_edge(&mut total[width + 1 + STYLE_FIELDS.len()..], &values);
        }
        let field = |name: &str| meta.get(name).cloned().unwrap_or(Value::Null);
        let number = |name: &str| meta.get(name).cloned().unwrap_or_else(|| json!(0));
        let pair = |name: &str, index: usize, fallback: [Value; 2]| item_or(meta.get(name), index, fallback);
        let nothing = || [Value::Null, json!(0)];
        let zeros = || [json!(0), json!(0)];
        self.rounds.insert(
            start,
            json!([
                start,
                field("win"),
                field("startPrice"),
                field("endPrice"),
                number("volume"),
                number("fees"),
                row.accounts,
                row.events,
                pair("buy", 0, zeros()),
                pair("buy", 1, zeros()),
                pair("shares", 0, zeros()),
                pair("shares", 1, zeros()),
                pair("best", 0, nothing()),
                pair("best", 1, nothing()),
                pair("worst", 0, nothing()),
                pair("worst", 1, nothing()),
                field("path"),
                field("flow"),
            ]),
        );
        Ok(())
    }

    /// 排行榜的全部行: (地址原来的写法, 各项合计), 按净盈亏从高到低; 盈亏相同时成交额大的在前(与命令行的排名一致)。
    fn ranked(&self) -> Lines<'_> {
        self.in_order(self.totals.iter().collect())
    }

    /// 这几行按排行榜的先后排好(见 ranked)。
    fn in_order<'a>(&'a self, mut order: Vec<(&'a String, &'a Vec<i64>)>) -> Vec<(&'a str, &'a Vec<i64>)> {
        let volume = |total: &[i64]| total[s::BUY_A] + total[s::SELL_A] + total[s::BUY_B] + total[s::SELL_B];
        order.sort_by(|(left_key, left), (right_key, right)| {
            (Reverse(left[s::PNL]), Reverse(volume(left)), left_key).cmp(&(Reverse(right[s::PNL]), Reverse(volume(right)), right_key))
        });
        order.into_iter().map(|(key, total)| (self.spelling.get(key).map(String::as_str).unwrap_or(key.as_str()), total)).collect()
    }

    /// 排行榜的全部行, 每行是 [地址, 各项合计...]。
    #[cfg(test)]
    pub fn rows(&self) -> Vec<Value> {
        self.ranked()
            .into_iter()
            .map(|(address, total)| {
                let mut row = Vec::with_capacity(total.len() + 1);
                row.push(Value::from(address));
                row.extend(written(total).map(Value::from));
                Value::Array(row)
            })
            .collect()
    }

    /// 排行榜的全部行写成一行 JSON, 接到 `out` 后面。
    ///
    /// 一天有一万多个地址、几十万个数: 先展开成一棵 JSON 树再写要多占几十 MB, 而这一天每新结算一轮都要重写一遍,
    /// 所以这里一个数一个数直接写。写出来的和把 `rows()` 整个交给 `dumps` 一个字不差(有测试盯着)。
    pub fn write_rows(&self, out: &mut String) {
        write_lines(&self.ranked(), out);
    }

    /// 从签名是 `since` 的那一份到现在变了什么: (变了的轮次, 变了的地址的那几行)。说不准的给 None: 那一份的版本不一样,
    /// 里面有的轮次后来删掉、重拉过(加出来的合计就对不上了), 隔了太多轮, 或者变了的比没变的还多 —— 都不如给整份。
    fn changed_since(&self, since: &str) -> Option<(BTreeSet<i64>, Lines<'_>)> {
        let serial: i64 = since.rsplit('.').next()?.parse().ok()?;
        let known = |stamp: &Stamp| stamp.0 <= serial; // 写入序号只会往上走: 不比它大的就是那一份里有的
        let before: HashMap<i64, Stamp> = self.stamps.iter().filter(|(_, stamp)| known(stamp)).map(|(start, stamp)| (*start, stamp.clone())).collect();
        if stamps_signature(&before) != since {
            return None;
        }
        let rounds: BTreeSet<i64> = self.stamps.iter().filter(|(_, stamp)| !known(stamp)).map(|(start, _)| *start).collect();
        let recent: Vec<&Vec<u32>> = self.touched.iter().filter(|(start, _)| rounds.contains(start)).map(|(_, addresses)| addresses).collect();
        if recent.len() < rounds.len() {
            return None;
        }
        let addresses: BTreeSet<u32> = recent.into_iter().flatten().copied().collect();
        if addresses.len() * 2 > self.totals.len() {
            return None;
        }
        let rows = addresses.into_iter().filter_map(|position| self.totals.get_index(position as usize)).collect();
        Some((rounds, self.in_order(rows)))
    }
}

/// 排行榜的这几行写成 JSON: 每行是 [地址, 各项合计...]。
fn write_lines(lines: &[(&str, &Vec<i64>)], out: &mut String) {
    out.push('[');
    for (position, (address, total)) in lines.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push('[');
        dumps_into(out, &Value::from(*address), Json::COMPACT);
        for value in written(total) {
            out.push(',');
            let _ = write!(out, "{value}");
        }
        out.push(']');
    }
    out.push(']');
}

/// 判断交易类型用的几项(STYLE_FIELDS), 一个地址的一轮加一次。`style` 是合计里 STYLE_FIELDS 那一段, `values` 是这一轮的记录(FIELDS),
/// `hour` 是这一轮开始的钟点。有成交的钟点先记成位图(第几位就是几点), 写出去时才换成个数(见 [`written`])。
pub(crate) fn add_style(style: &mut [i64], values: &[i64], hour: i64) {
    let (buy_a, sell_a, buy_b, sell_b) = (values[f::BUY_A], values[f::SELL_A], values[f::BUY_B], values[f::SELL_B]);
    let (shares_a, shares_b) = (values[f::BUY_SHARES_A], values[f::BUY_SHARES_B]);
    if buy_a + sell_a > 0 && buy_b + sell_b > 0 {
        style[st::BOTH_ROUNDS] += 1;
    }
    if sell_a + sell_b > 0 {
        style[st::SOLD_ROUNDS] += 1;
    }
    if buy_a > 0 && buy_b > 0 && shares_a > 0 && shares_b > 0 {
        style[st::PAIR_ROUNDS] += 1;
        // 两边均价 buy_a / shares_a + buy_b / shares_b 和门槛比: 乘开了比整数, 不受小数误差影响
        let (below, scale) = (i128::from(PAIR_LOW.0), i128::from(PAIR_LOW.1));
        let (shares_a, shares_b) = (i128::from(shares_a), i128::from(shares_b));
        if (i128::from(buy_a) * shares_b + i128::from(buy_b) * shares_a) * scale < below * shares_a * shares_b {
            style[st::PAIR_LOW] += 1;
        }
    }
    style[st::ACTIVE_HOURS] |= 1 << hour.clamp(0, 23);
    if buy_a + sell_a + buy_b + sell_b - values[f::MAKER_VOLUME] > TAKER_SLACK {
        style[st::TAKER_ROUNDS] += 1;
    }
}

/// 算超额胜率用的三项(EDGE_FIELDS), 一个地址的一轮加一次, 每一轮都算(平局、两边一样多、平掉了的也算: 毛利里有它们)。
/// `edge` 是合计里 EDGE_FIELDS 那一段, `values` 是这一轮的记录(FIELDS)。平方只记到 0.01 USDT²(每天的数据小一些), 太大的加满为止, 不溢出。
pub(crate) fn add_edge(edge: &mut [i64], values: &[i64]) {
    let whole = |micro: i64| micro as f64 / 1e6;
    let mut add = |at: usize, value: f64| edge[at] = edge[at].saturating_add((value * 100.0).round() as i64);
    add(eg::SQUARE, whole(gross_pnl(values)).powi(2));
    if let Some(price) = lean_price(values).map(whole) {
        add(eg::VAR, whole(exposure(values)).powi(2) * price * (1.0 - price));
    }
    edge[eg::OVERSOLD] += oversold_shares(values);
}

/// 合计写到排行榜那一行里的样子: 有成交的钟点从位图换成个数, 别的照抄。
fn written(total: &[i64]) -> impl Iterator<Item = i64> + '_ {
    let hours_at = SUM_FIELDS.len() + 1 + st::ACTIVE_HOURS;
    total.iter().enumerate().map(move |(index, value)| if index == hours_at { i64::from(value.count_ones()) } else { *value })
}

/// 一天的汇总里, 排行榜的一行只取三样: 地址、净盈亏、参与轮数; 别的格子跳过不读。
struct SlimRow {
    address: Option<String>,
    pnl: i64,
    rounds: i64,
}

impl<'de> Deserialize<'de> for SlimRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Cells;
        impl<'de> Visitor<'de> for Cells {
            type Value = SlimRow;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("排行榜的一行")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut cells: A) -> Result<SlimRow, A::Error> {
                let (pnl_at, rounds_at) = (1 + s::PNL, 1 + s::ROUNDS);
                let mut row = SlimRow { address: None, pnl: 0, rounds: 0 };
                let mut index = 0;
                loop {
                    if index == 0 || index == pnl_at || index == rounds_at {
                        let Some(cell) = cells.next_element::<Value>()? else {
                            break;
                        };
                        match (index, cell) {
                            (0, Value::String(address)) => row.address = Some(address),
                            (0, _) => {}
                            (_, cell) if index == pnl_at => row.pnl = cell.as_i64().unwrap_or(0),
                            (_, cell) => row.rounds = cell.as_i64().unwrap_or(0),
                        }
                    } else if cells.next_element::<IgnoredAny>()?.is_none() {
                        break;
                    }
                    index += 1;
                }
                Ok(row)
            }
        }
        deserializer.deserialize_seq(Cells)
    }
}

/// 汇总页(全部市场合起来)与按日 Top N 提取要的几格, 下标是排行榜一行里的(第 0 格是地址, 所以 SUM_FIELDS 里的要再加 1)。
const PEOPLE_CELLS: [usize; 22] = [
    1 + s::PNL,
    1 + s::ROUNDS,
    1 + s::WINS,
    1 + s::LOSSES,
    1 + s::FEES,
    1 + s::REBATES,
    1 + s::FILLS,
    1 + s::BUY_A,
    1 + s::SELL_A,
    1 + s::BUY_B,
    1 + s::SELL_B,
    1 + s::BUY_SHARES_A,
    1 + s::SELL_SHARES_A,
    1 + s::BUY_SHARES_B,
    1 + s::SELL_SHARES_B,
    1 + s::DIR_ROUNDS,
    1 + s::DIR_WINS,
    1 + s::MAKER_VOLUME,
    1 + SUM_FIELDS.len(),
    EDGE_AT + eg::OVERSOLD,
    EDGE_AT + eg::SQUARE,
    EDGE_AT + eg::VAR,
];

/// EDGE_FIELDS 在排行榜一行里从第几格开始: 地址、SUM_FIELDS、最后成交的时间、STYLE_FIELDS 的后面。
const EDGE_AT: usize = 1 + SUM_FIELDS.len() + 1 + STYLE_FIELDS.len();

/// 排行榜的一行里只取地址和 PEOPLE_CELLS 那几格, 别的格子跳过不读。
struct PeopleRow {
    address: Option<String>,
    cells: [i64; PEOPLE_CELLS.len()],
}

impl<'de> Deserialize<'de> for PeopleRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Cells;
        impl<'de> Visitor<'de> for Cells {
            type Value = PeopleRow;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("排行榜的一行")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut cells: A) -> Result<PeopleRow, A::Error> {
                let mut row = PeopleRow { address: None, cells: [0; PEOPLE_CELLS.len()] };
                let last = PEOPLE_CELLS.iter().copied().max().unwrap_or(0);
                let mut index = 0;
                loop {
                    let wanted = PEOPLE_CELLS.iter().position(|cell| *cell == index);
                    if index == 0 || wanted.is_some() {
                        let Some(cell) = cells.next_element::<Value>()? else {
                            break;
                        };
                        match (wanted, cell) {
                            (None, Value::String(address)) => row.address = Some(address),
                            (None, _) => {}
                            (Some(at), cell) => row.cells[at] = cell.as_i64().unwrap_or(0),
                        }
                    } else if cells.next_element::<IgnoredAny>()?.is_none() {
                        break;
                    }
                    if index > last {
                        // 要的都读到了: 剩下的格子跳过
                        while cells.next_element::<IgnoredAny>()?.is_some() {}
                        break;
                    }
                    index += 1;
                }
                Ok(row)
            }
        }
        deserializer.deserialize_seq(Cells)
    }
}

#[derive(Deserialize)]
struct PeopleDay {
    #[serde(default)]
    rows: Vec<PeopleRow>,
    /// 各轮的概况: 只为了加出这一天的市场成交额和开盘前的
    #[serde(default)]
    rounds: Vec<SumRound>,
    /// 滚动窗口的概况(见 [`Engine::recent_people`]): 数据签名、从哪一轮开始、一共几轮、没有成交的是哪几轮
    #[serde(default)]
    signature: String,
    #[serde(default)]
    first: i64,
    #[serde(default)]
    slots: i64,
    #[serde(default)]
    missing: Vec<i64>,
}

impl PeopleDay {
    /// 从一份汇总(day_payload、recent_payload 给的压缩数据)里读。
    fn from_payload(payload: &[u8]) -> Out<PeopleDay> {
        let raw = gunzip(payload).map_err(Fail::internal)?;
        serde_json::from_slice(&raw).map_err(|err| Fail::internal(format!("这一天的汇总读不出来: {err}")))
    }

    /// 每个地址一行, 和各轮加起来的市场成交额、涨跌平。
    fn people(self, info: DayInfo) -> DayPeople {
        let market = MarketSums::of(&self.rounds);
        DayPeople { info, rows: Arc::new(self.rows.into_iter().filter_map(PersonDay::from_row).collect()), market }
    }
}

/// 一个地址在一个市场一天里的合计(汇总页与按日 Top N 提取用; 金额都是百万分之一 USDT)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonDay {
    /// 地址(大小写照排行榜里的)
    pub address: String,
    pub pnl: i64,
    pub rounds: i64,
    pub wins: i64,
    pub losses: i64,
    pub fees: i64,
    pub rebates: i64,
    pub fills: i64,
    /// 成交额: 两个方向买入、卖出的金额加起来(和页面上"成交额"一样算)
    pub volume: i64,
    /// 投入(算 ROI 用, 和页面上 calc.invested 一样算): 买入花掉的钱; 这一天卖出的份额比买入的多时(先把 1 USDT 铸造成一对再卖出去,
    /// 多是做市地址), 多卖的那部分按 1 USDT 一份的铸造本金也算进来
    pub invested: i64,
    /// 有净方向敞口(非对冲持平)的轮数(供 cohorts 精确计算定向场次重合度)
    pub dir_rounds: i64,
    /// 净方向押中的轮数(算方向胜率用)
    pub dir_wins: i64,
    /// 算超额胜率用的三项(见 EDGE_FIELDS): 卖得比买得多的份数、每一轮毛利的平方、价格公平时每一轮输赢的方差
    pub oversold: i64,
    pub edge_sq: i64,
    pub edge_var: i64,
    /// 挂单成交额(算挂单占比用)
    pub maker_volume: i64,
    /// 两个方向买入总额与买入总份额(算买入均价用)
    pub buy_usd: i64,
    pub buy_shares: i64,
    /// 该地址在这一天这个市场最后一次成交的 Unix 秒时间戳
    pub last: i64,
}

impl PersonDay {
    fn from_row(row: PeopleRow) -> Option<PersonDay> {
        let address = row.address?;
        let [pnl, rounds, wins, losses, fees, rebates, fills, buy_a, sell_a, buy_b, sell_b, bought_a, sold_a, bought_b, sold_b, dir_rounds, dir_wins, maker_volume, last, oversold, edge_sq, edge_var] =
            row.cells;
        let minted = (sold_a - bought_a).max(sold_b - bought_b).max(0);
        Some(PersonDay {
            address,
            pnl,
            rounds,
            wins,
            losses,
            fees,
            rebates,
            fills,
            volume: buy_a + sell_a + buy_b + sell_b,
            invested: buy_a + buy_b + minted,
            dir_rounds,
            dir_wins,
            oversold,
            edge_sq,
            edge_var,
            maker_volume,
            buy_usd: buy_a + buy_b,
            buy_shares: bought_a + bought_b,
            last,
        })
    }
}

/// 一个市场一天里(见 [`Engine::day_people`]), 或者滚动近几个小时里(见 [`Engine::recent_people`])每个地址一行, 连同这一段的概况和
/// 算的时候的数据签名。
#[derive(Clone, Debug)]
pub struct DayPeople {
    pub info: DayInfo,
    pub rows: Arc<Vec<PersonDay>>,
    /// 这一天的市场成交额(每笔成交只算吃单一侧)、其中开盘前成交的, 和涨、跌、平局各几轮
    pub market: MarketSums,
}

/// 几天里出现过的一个地址(见 [`Engine::seen_addresses`])。
pub struct Seen {
    /// 头一回见到时的写法(大小写照原样; 拿去 predict.fun 查时用)
    pub spelling: String,
    /// 出现了几天
    pub days: u32,
    /// 参与轮数合计
    pub rounds: i64,
    /// 净盈亏合计(百万分之一 USDT)
    pub pnl: i64,
    /// 最近出现的那一天
    pub last: Date,
}

/// 一天的汇总(render_day 写出来的那份 JSON)里只读排行榜那一部分。
#[derive(Deserialize)]
struct SlimDay {
    #[serde(default)]
    rows: Vec<SlimRow>,
}

/// 一天的合计要把排行榜每一行的这几格加起来(下标是 SUM_FIELDS 里的; 行里第 0 格是地址, 所以要再加 1)。
const SUMMED: [usize; 8] = [s::PNL, s::MAKER_VOLUME, s::FEES, s::REBATES, s::BUY_A, s::SELL_A, s::BUY_B, s::SELL_B];

/// 排行榜的一行里只取要相加的那几格(顺序同 SUMMED), 别的格子跳过不读。
struct SumRow([i64; SUMMED.len()]);

impl<'de> Deserialize<'de> for SumRow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Cells;
        impl<'de> Visitor<'de> for Cells {
            type Value = SumRow;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("排行榜的一行")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut cells: A) -> Result<SumRow, A::Error> {
                let mut row = SumRow([0; SUMMED.len()]);
                let mut index = 0;
                loop {
                    match SUMMED.iter().position(|column| index == column + 1) {
                        Some(slot) => match cells.next_element::<i64>()? {
                            Some(value) => row.0[slot] = value,
                            None => break,
                        },
                        None => {
                            if cells.next_element::<IgnoredAny>()?.is_none() {
                                break;
                            }
                        }
                    }
                    index += 1;
                }
                Ok(row)
            }
        }
        deserializer.deserialize_seq(Cells)
    }
}

/// 排行榜的全部行加起来(不把每一行留下来)。
#[derive(Default)]
struct SumRows {
    accounts: i64,
    sums: [i64; SUMMED.len()],
}

impl<'de> Deserialize<'de> for SumRows {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Rows;
        impl<'de> Visitor<'de> for Rows {
            type Value = SumRows;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("排行榜")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<SumRows, A::Error> {
                let mut total = SumRows::default();
                while let Some(SumRow(cells)) = rows.next_element::<SumRow>()? {
                    total.accounts += 1;
                    for (sum, value) in total.sums.iter_mut().zip(cells) {
                        *sum = sum.saturating_add(value);
                    }
                }
                Ok(total)
            }
        }
        deserializer.deserialize_seq(Rows)
    }
}

/// ROUND_FIELDS 里某一项的位置。编译时就查好: 那边改了名字, 这里编译不过。
const fn round_field(name: &str) -> usize {
    let want = name.as_bytes();
    let mut index = 0;
    while index < ROUND_FIELDS.len() {
        let have = ROUND_FIELDS[index].as_bytes();
        let mut at = 0;
        while at < have.len() && at < want.len() && have[at] == want[at] {
            at += 1;
        }
        if at == have.len() && at == want.len() {
            return index;
        }
        index += 1;
    }
    panic!("ROUND_FIELDS 里没有这一项");
}

/// 算每个钟点的合计, 要读一轮里的这几格: 开始时间、结果、成交额、手续费、地址数、成交笔数。
const HOUR_SOURCES: [usize; 6] =
    [round_field("start"), round_field("win"), round_field("volume"), round_field("fees"), round_field("accounts"), round_field("events")];
/// 还有每一段的成交额(开盘前 + 十等分): 只要第一格, 开盘前的。
const FLOW_SOURCE: usize = round_field("flow");

/// 一轮的 flow(开盘前 + 十等分, 每一段的成交额)里只取第一格: 开盘前成交的。别的格子跳过不读。
struct FirstCell(Option<i64>);

impl<'de> Deserialize<'de> for FirstCell {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct First;
        impl<'de> Visitor<'de> for First {
            type Value = FirstCell;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("每一段的成交额")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut cells: A) -> Result<FirstCell, A::Error> {
                let first = cells.next_element::<Option<i64>>()?.flatten();
                while cells.next_element::<IgnoredAny>()?.is_some() {}
                Ok(FirstCell(first))
            }
        }
        deserializer.deserialize_seq(First)
    }
}

/// 一轮(ROUND_FIELDS 那一行)里只取 HOUR_SOURCES 那几格和开盘前的成交额, 别的格子跳过不读。没有数(null)的当 0,
/// 结果没有的是 None; 没有分段成交额(flow)的, 开盘前的成交额是 None。
struct SumRound {
    start: i64,
    win: Option<i64>,
    volume: i64,
    fees: i64,
    accounts: i64,
    events: i64,
    /// 开盘前成交的(每笔只算吃单一侧, 和 volume 一样算)
    pre: Option<i64>,
}

impl<'de> Deserialize<'de> for SumRound {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Cells;
        impl<'de> Visitor<'de> for Cells {
            type Value = SumRound;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("一轮的概况")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut cells: A) -> Result<SumRound, A::Error> {
                let mut found = [None; HOUR_SOURCES.len()];
                let mut pre = None;
                let mut index = 0;
                loop {
                    if index == FLOW_SOURCE {
                        match cells.next_element::<Option<FirstCell>>()? {
                            Some(flow) => pre = flow.and_then(|cell| cell.0),
                            None => break,
                        }
                    } else {
                        match HOUR_SOURCES.iter().position(|column| index == *column) {
                            Some(slot) => match cells.next_element::<Option<i64>>()? {
                                Some(value) => found[slot] = value,
                                None => break,
                            },
                            None => {
                                if cells.next_element::<IgnoredAny>()?.is_none() {
                                    break;
                                }
                            }
                        }
                    }
                    index += 1;
                }
                let [start, win, volume, fees, accounts, events] = found;
                Ok(SumRound {
                    start: start.ok_or_else(|| A::Error::custom("一轮的概况里没有开始时间"))?,
                    win,
                    volume: volume.unwrap_or(0),
                    fees: fees.unwrap_or(0),
                    accounts: accounts.unwrap_or(0),
                    events: events.unwrap_or(0),
                    pre,
                })
            }
        }
        deserializer.deserialize_seq(Cells)
    }
}

/// 一天的汇总里, 算合计要用的: 轮数、排行榜加起来的几项、每一轮的概况(按钟点加)。
#[derive(Deserialize)]
struct SumDay {
    slots: i64,
    settled: i64,
    #[serde(default)]
    missing: Vec<IgnoredAny>,
    complete: bool,
    #[serde(default)]
    rounds: Vec<SumRound>,
    #[serde(default)]
    rows: SumRows,
}

/// 每个钟点(0 ~ 23 点)的合计, 一个钟点一行, 各列见 HOUR_FIELDS。
pub type HourSums = [i64; HOUR_FIELDS.len()];

/// 把一天的各轮按开始时间是几点(看板的时区)加到 24 个钟点里。
fn hour_sums(rounds: &[SumRound], zone: &Zone) -> Vec<HourSums> {
    let mut hours: Vec<HourSums> = vec![[0; HOUR_FIELDS.len()]; 24];
    for round in rounds {
        let hour = zone.hour_of(round.start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
        let cell = &mut hours[hour];
        let won = [i64::from(round.win == Some(0)), i64::from(round.win == Some(1))];
        let pre = round.pre.unwrap_or(0);
        for (sum, value) in cell.iter_mut().zip([1, round.volume, round.fees, round.accounts, round.events, won[0], won[1], pre]) {
            *sum = sum.saturating_add(value);
        }
    }
    hours
}

/// 一天里各轮加起来的: 市场成交额(每笔成交只算吃单一侧)、其中开盘前成交的, 和涨、跌、平局各几轮。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarketSums {
    /// 市场成交额: 各轮的成交额加起来
    pub market: i64,
    /// 其中开盘前成交的: 各轮开盘前那一段的成交额加起来(这一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了)
    pub pre: i64,
    /// 有分段成交额的轮数(pre 是这几轮的); 都有的时候就是已结算的轮数
    pub pre_rounds: i64,
    /// 这几轮的市场成交额(算开盘前的占多少用; 都有分段成交额的时候和 market 一样)
    pub pre_base: i64,
    /// 涨了几轮(Up 赢)、跌了几轮(Down 赢)、平局几轮(收盘价和开盘价一样): 三个加起来就是已结算的轮数
    pub up: i64,
    pub down: i64,
    pub tie: i64,
}

impl MarketSums {
    fn of(rounds: &[SumRound]) -> MarketSums {
        let mut out = MarketSums::default();
        for round in rounds {
            match round.win {
                Some(0) => out.up += 1,
                Some(1) => out.down += 1,
                Some(2) => out.tie += 1,
                _ => {}
            }
            out.market = out.market.saturating_add(round.volume);
            if let Some(pre) = round.pre {
                out.pre = out.pre.saturating_add(pre);
                out.pre_rounds += 1;
                out.pre_base = out.pre_base.saturating_add(round.volume);
            }
        }
        out
    }

    /// 几天(或几个市场)的加在一起。
    pub fn add(&mut self, other: MarketSums) {
        self.market = self.market.saturating_add(other.market);
        self.pre = self.pre.saturating_add(other.pre);
        self.pre_rounds += other.pre_rounds;
        self.pre_base = self.pre_base.saturating_add(other.pre_base);
        self.up += other.up;
        self.down += other.down;
        self.tie += other.tie;
    }
}

/// 一天里全体地址的合计, 就是把这一天排行榜的每一行加起来(和页面上"当天概况"那几张卡片用的同一份数)。
/// 金额都是百万分之一 USDT。大家互相输赢会抵消, 所以全体的净盈亏取负数就是平台净收的手续费(已经扣掉返佣)。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DayTotals {
    /// 是按哪一版数据算的(同 DayInfo.signature)
    pub signature: String,
    pub slots: i64,
    pub settled: i64,
    pub missing: i64,
    pub complete: bool,
    /// 有成交的地址数
    pub accounts: i64,
    /// 全体地址的净盈亏合计
    pub pnl: i64,
    pub fees: i64,
    pub rebates: i64,
    /// 各地址的买入额和卖出额加在一起(一笔成交两边各算一次)
    pub volume: i64,
    /// 其中以挂单方式成交的部分: 市场成交额(每笔成交只算吃单一侧) = volume - maker
    pub maker: i64,
    /// 市场成交额里开盘前成交的(各轮开盘前那一段加起来), 和是几轮的(见 [`MarketSums`])
    pub pre: i64,
    pub pre_rounds: i64,
    /// 每个钟点(0 ~ 23 点)的合计; 一轮都还没结算的日子是空的
    pub hours: Vec<HourSums>,
}

impl DayTotals {
    /// 从一天的汇总(day_payload 给的那份压缩数据)加出来。钟点按 `zone` 算。
    fn from_payload(signature: &str, payload: &[u8], zone: &Zone) -> Out<DayTotals> {
        let raw = gunzip(payload).map_err(Fail::internal)?;
        let day: SumDay = serde_json::from_slice(&raw).map_err(|err| Fail::internal(format!("这一天的汇总读不出来: {err}")))?;
        let [pnl, maker, fees, rebates, buy_a, sell_a, buy_b, sell_b] = day.rows.sums;
        let market = MarketSums::of(&day.rounds);
        Ok(DayTotals {
            signature: signature.to_string(),
            slots: day.slots,
            settled: day.settled,
            missing: day.missing.len() as i64,
            complete: day.complete,
            accounts: day.rows.accounts,
            pnl,
            fees,
            rebates,
            volume: buy_a.saturating_add(sell_a).saturating_add(buy_b).saturating_add(sell_b),
            maker,
            pre: market.pre,
            pre_rounds: market.pre_rounds,
            hours: hour_sums(&day.rounds, zone),
        })
    }

    /// 一轮都还没结算的日子: 各项都是 0。
    fn empty(info: &DayInfo) -> DayTotals {
        DayTotals {
            signature: info.signature.clone(),
            slots: info.total as i64,
            missing: info.missing,
            complete: info.complete,
            ..DayTotals::default()
        }
    }

    pub fn json(&self, day: Date) -> Value {
        json!({
            "date": day.to_string(),
            "slots": self.slots,
            "settled": self.settled,
            "missing": self.missing,
            "complete": self.complete,
            "accounts": self.accounts,
            "pnl": self.pnl,
            "fees": self.fees,
            "rebates": self.rebates,
            "volume": self.volume,
            "maker": self.maker,
            "pre": self.pre,
            "preRounds": self.pre_rounds,
            "hours": self.hours,
        })
    }
}

/// 策略页每一轮要用的几项(/api/rounds 的 fields), 顺序即每一轮的顺序。都是一天汇总里 ROUND_FIELDS 中的同名项:
/// 开始时间、结果、BTC 起止价、市场成交额、价格走势(开盘前 + 十等分, 每格 Up 的成交均价)和每格的成交额。不带任何地址。
pub const PATTERN_FIELDS: [&str; 7] = ["start", "win", "startPrice", "endPrice", "volume", "path", "flow"];

/// 一天里各轮的概况(策略页用), 连同算的时候的数据签名。各轮写成 JSON 数组的文本存着(一天几十 KB), 回答时直接拼进去。
#[derive(Clone)]
pub struct DayRounds {
    /// 是按哪一版数据算的(同 DayInfo.signature)
    pub signature: String,
    pub utc_offset: i64,
    pub interval: i64,
    pub slots: i64,
    pub settled: i64,
    /// 平台上没有的轮次有几个(休市的时段): slots 里数着它们, 算"应有几轮"时要去掉
    pub missing: i64,
    pub complete: bool,
    /// 各轮(每一轮是 PATTERN_FIELDS 那几项)的 JSON 数组
    pub rounds: Arc<String>,
}

/// 一天的汇总里, 策略页要用的: 时区偏移、每轮多长、轮数, 和每一轮的概况(排行榜的行不展开)。
#[derive(Deserialize)]
struct RoundsDay {
    #[serde(default)]
    first: i64,
    #[serde(rename = "utcOffset", default)]
    utc_offset: i64,
    interval: i64,
    slots: i64,
    settled: i64,
    #[serde(default)]
    missing: Vec<i64>,
    complete: bool,
    #[serde(default)]
    rounds: Vec<Vec<Value>>,
}

impl DayRounds {
    /// 从一天(或者近几小时)的汇总里挑出来, 前面是这一段第一轮的开始时间。
    fn from_payload(signature: &str, payload: &[u8]) -> Out<(i64, DayRounds)> {
        let raw = gunzip(payload).map_err(Fail::internal)?;
        let day: RoundsDay = serde_json::from_slice(&raw).map_err(|err| Fail::internal(format!("这一天的汇总读不出来: {err}")))?;
        let columns: Vec<Option<usize>> = PATTERN_FIELDS.iter().map(|name| ROUND_FIELDS.iter().position(|field| field == name)).collect();
        let rounds: Vec<Value> = day
            .rounds
            .into_iter()
            .map(|round| Value::Array(columns.iter().map(|at| at.and_then(|at| round.get(at).cloned()).unwrap_or(Value::Null)).collect()))
            .collect();
        let rounds = DayRounds {
            signature: signature.to_string(),
            utc_offset: day.utc_offset,
            interval: day.interval,
            slots: day.slots,
            settled: day.settled,
            missing: day.missing.len() as i64,
            complete: day.complete,
            rounds: Arc::new(dumps(&Value::Array(rounds), Json::COMPACT)),
        };
        Ok((day.first, rounds))
    }

    /// 一轮都还没结算的日子: 没有轮次。
    fn empty(info: &DayInfo, utc_offset: i64, interval: i64) -> DayRounds {
        DayRounds {
            signature: info.signature.clone(),
            utc_offset,
            interval,
            slots: info.total as i64,
            settled: 0,
            missing: info.missing,
            complete: info.complete,
            rounds: Arc::new("[]".to_string()),
        }
    }

    /// 这一天写成 JSON 文本: {"date", "utcOffset", "interval", "slots", "settled", "missing", "complete", "rounds"}。
    pub fn json_text(&self, day: Date) -> String {
        let head = json!({
            "date": day.to_string(),
            "utcOffset": self.utc_offset,
            "interval": self.interval,
            "slots": self.slots,
            "settled": self.settled,
            "missing": self.missing,
            "complete": self.complete,
        });
        let mut text = dumps(&head, Json::COMPACT);
        text.pop(); // 去掉结尾的 "}", 接着写 rounds
        text.push_str(",\"rounds\":");
        text.push_str(&self.rounds);
        text.push('}');
        text
    }
}

/// 一个地址在某一天的逐轮记录, 以及已经查过哪些轮次(新结算的轮次只需要补查)。
#[derive(Clone, Default)]
struct AddressDay {
    /// 查过的轮次 -> 当时的写入标记
    done: HashMap<i64, Stamp>,
    rows: BTreeMap<i64, Vec<i64>>,
}

/// 已经算进去的轮次里, 有没有哪一轮后来被删掉或重新拉取过(那就不能接着往上加, 得从头再算)。
fn stale(done: &HashMap<i64, Stamp>, stamps: &HashMap<i64, Stamp>) -> bool {
    done.iter().any(|(start, stamp)| stamps.get(start) != Some(stamp))
}

/// 同一个地址同时有两个请求在算, 存回去的时候: 别的请求在这期间存了一份查得更全、而且还作数的(查过的轮次后来没有被
/// 删掉、重拉过), 就留它的; 不然留这次算的。
fn fuller(theirs: Option<AddressDay>, mine: AddressDay, stamps: &HashMap<i64, Stamp>) -> AddressDay {
    match theirs {
        Some(theirs) if theirs.done.len() > mine.done.len() && !stale(&theirs.done, stamps) => theirs,
        _ => mine,
    }
}

/// 一天的数据签名: 缓存里这一天的轮次有任何增减、重拉, 签名都会变。
fn signature(settled: i64, missing: i64, newest: i64, serial: i64) -> String {
    format!("{DAY_VERSION}.{CACHE_VERSION}.{settled}.{missing}.{newest}.{serial}")
}

/// 和 signature(span_stats(...)) 算出来一样, 只是从逐轮的写入标记来算。
fn stamps_signature(stamps: &HashMap<i64, Stamp>) -> String {
    let count = |state: State| stamps.values().filter(|stamp| stamp.1 == state.as_str()).count() as i64;
    signature(
        count(State::Settled),
        count(State::Missing),
        stamps.values().map(|stamp| stamp.2).max().unwrap_or(0),
        stamps.values().map(|stamp| stamp.0).max().unwrap_or(0),
    )
}

/// 一天的概况。
#[derive(Clone, Debug, PartialEq)]
pub struct DayInfo {
    pub date: Date,
    pub total: usize,
    pub settled: i64,
    pub missing: i64,
    pub ended: usize,
    pub complete: bool,
    pub signature: String,
}

impl DayInfo {
    pub fn json(&self) -> Value {
        json!({
            "date": self.date.to_string(),
            "total": self.total,
            "settled": self.settled,
            "missing": self.missing,
            "ended": self.ended,
            "complete": self.complete,
            "signature": self.signature,
        })
    }
}

type Shared<T> = Arc<Mutex<T>>;

fn lru_get<K: Eq + std::hash::Hash, V: Clone>(cache: &mut IndexMap<K, V>, key: &K) -> Option<V> {
    let idx = cache.get_index_of(key)?;
    let last = cache.len().saturating_sub(1);
    if idx < last {
        cache.move_index(idx, last);
    }
    cache.get_index(last).map(|(_, v)| v.clone())
}

fn lru_put<K: Eq + std::hash::Hash, V>(cache: &mut IndexMap<K, V>, key: K, value: V, cap: usize) {
    cache.shift_remove(&key);
    cache.insert(key, value);
    while cache.len() > cap {
        cache.shift_remove_index(0);
    }
}

type ActiveCache = Mutex<IndexMap<Date, (String, Arc<HashSet<String>>)>>;

pub struct Engine {
    pub cache: Arc<Cache>,
    pub series: String,
    pub zone: Zone,
    pub interval: i64,
    pub offset: i64,
    pub clock: Clock,
    slot_cache: Mutex<IndexMap<Date, Arc<Vec<i64>>>>,
    /// 没收齐的日期的合计, 最近用过的排在后面
    boards: Mutex<IndexMap<Date, Shared<DayBoard>>>,
    day_locks: Mutex<HashMap<Date, Shared<()>>>,
    /// (日期, 小写地址) 单飞锁: 避免 /api/address 与 /api/versus 等并发重复解压同一天全部轮次
    address_locks: Mutex<HashMap<(Date, String), Shared<()>>>,
    /// (日期, 小写地址) -> 逐轮记录, 最近用过的排在后面
    address_cache: Mutex<IndexMap<(Date, String), AddressDay>>,
    top_cache: Mutex<IndexMap<String, Arc<Vec<Value>>>>,
    /// 每天全体地址的合计(连同算的时候的数据签名)
    totals_cache: Mutex<IndexMap<Date, DayTotals>>,
    /// 每天各轮的概况(策略页用, 连同算的时候的数据签名)
    rounds_cache: Mutex<IndexMap<Date, DayRounds>>,
    /// 每天每个地址一行(汇总页用, 连同这一天的概况)
    people_cache: Mutex<IndexMap<Date, DayPeople>>,
    /// 滚动近几个小时里每个地址一行(同上): 小时数 -> 算的时候的那一份
    recent_people_cache: Mutex<IndexMap<i64, DayPeople>>,
    /// 每天有成交的地址集合(小写, 连同数据签名): 算一个地址在本地缓存里的活跃天数用
    active_cache: ActiveCache,
    /// 滚动窗口单飞锁与按小时桶分槽缓存
    recent_lock: Mutex<()>,
    recent_cache: Mutex<IndexMap<i64, RecentEntry>>,
    /// 截好的一小份(见 brief_of): 哪一天(哪个滚动窗口)/ 前几名 / 哪个地址 -> (从哪一份截的, 截好的), 最近用过的排在后面
    brief_cache: Mutex<IndexMap<String, (Vec<u8>, Payload)>>,
}

struct RecentEntry {
    first: i64,
    last: i64,
    today: Date,
    utc_offset: i64,
    payload: Payload,
}

impl Engine {
    pub fn new(cache: Arc<Cache>, series: &str, zone: Zone, interval: i64, offset: i64, clock: Clock) -> Engine {
        Engine {
            cache,
            series: series.to_string(),
            zone,
            interval,
            offset,
            clock,
            slot_cache: Mutex::default(),
            boards: Mutex::default(),
            day_locks: Mutex::default(),
            address_locks: Mutex::default(),
            address_cache: Mutex::default(),
            top_cache: Mutex::default(),
            totals_cache: Mutex::default(),
            rounds_cache: Mutex::default(),
            people_cache: Mutex::default(),
            recent_people_cache: Mutex::default(),
            active_cache: Mutex::default(),
            recent_lock: Mutex::default(),
            recent_cache: Mutex::default(),
            brief_cache: Mutex::default(),
        }
    }

    pub fn now(&self) -> f64 {
        (self.clock)()
    }

    // -- 时间 --------------------------------------------------------------- //
    pub fn today(&self) -> Date {
        self.zone.date_of(micros_of(self.now()))
    }

    pub fn day_of(&self, start: i64) -> Date {
        self.zone.date_of(start.saturating_mul(1_000_000))
    }

    pub fn slots(&self, day: Date) -> Out<Arc<Vec<i64>>> {
        if let Some(slots) = lru_get(&mut locked(&self.slot_cache), &day) {
            return Ok(slots);
        }
        let slots = Arc::new(day_slots(day, &self.zone, self.interval, self.offset)?);
        lru_put(&mut locked(&self.slot_cache), day, slots.clone(), 400);
        Ok(slots)
    }

    /// 这一天零点时, 本地时间比 UTC 快多少秒。
    pub fn utc_offset(&self, day: Date) -> i64 {
        let civil = jiff::tz::TimeZone::UTC
            .to_ambiguous_zoned_datetime(day.at(0, 0, 0, 0))
            .compatible()
            .map(|zoned| zoned.timestamp().as_second())
            .unwrap_or(0);
        match self.zone.day_start_plus(day, 0) {
            Some(start) => civil - start.div_euclid(1_000_000),
            None => 0,
        }
    }

    /// when 这一刻正在进行的那一轮的开始时间。
    pub fn round_start(&self, when: f64) -> i64 {
        py::floor_div(when - self.offset as f64, self.interval as f64) as i64 * self.interval + self.offset
    }

    // -- 每天的概况 --------------------------------------------------------- //
    pub fn day_info(&self, day: Date) -> Out<DayInfo> {
        let slots = self.slots(day)?;
        let (settled, missing, newest, serial) = match (slots.first(), slots.last()) {
            (Some(first), Some(last)) => self.cache.span_stats(&self.series, *first, *last)?,
            _ => (0, 0, 0, 0),
        };
        let now = self.now();
        Ok(DayInfo {
            date: day,
            total: slots.len(),
            settled,
            missing,
            ended: slots.iter().filter(|start| (**start + self.interval) as f64 <= now).count(),
            complete: !slots.is_empty() && settled + missing == slots.len() as i64,
            signature: signature(settled, missing, newest, serial),
        })
    }

    /// 一次查询多天的概况(底层只查一次 SQLite)。
    pub fn day_infos(&self, days: &[Date]) -> Out<Vec<DayInfo>> {
        let mut slot_lists = Vec::with_capacity(days.len());
        let mut spans = Vec::with_capacity(days.len());
        for &day in days {
            let slots = self.slots(day)?;
            let span = match (slots.first(), slots.last()) {
                (Some(&first), Some(&last)) => (first, last),
                _ => (1, 0),
            };
            spans.push(span);
            slot_lists.push(slots);
        }
        let stats = self.cache.span_stats_batch(&self.series, &spans)?;
        let now = self.now();
        Ok(days
            .iter()
            .zip(slot_lists)
            .zip(stats)
            .map(|((&day, slots), (settled, missing, newest, serial))| DayInfo {
                date: day,
                total: slots.len(),
                settled,
                missing,
                ended: slots.iter().filter(|start| (**start + self.interval) as f64 <= now).count(),
                complete: !slots.is_empty() && settled + missing == slots.len() as i64,
                signature: signature(settled, missing, newest, serial),
            })
            .collect())
    }

    /// 缓存里有数据的日期(从最早有数据的那天到今天, 最多 limit 天), 从早到晚。
    pub fn available_days(&self, limit: i64) -> Out<Vec<Date>> {
        let today = self.today();
        let mut first = today;
        if let Some((earliest, _)) = self.cache.settled_span(&self.series)? {
            first = first.min(self.day_of(earliest));
        }
        if let Some(floor) = shift_date(today, -(limit - 1)) {
            first = first.max(floor);
        }
        let mut days = Vec::new();
        let mut day = first;
        while day <= today {
            days.push(day);
            match shift_date(day, 1) {
                Some(next) => day = next,
                None => break,
            }
        }
        Ok(days)
    }

    // -- 按天汇总 ----------------------------------------------------------- //
    fn day_lock(&self, day: Date) -> Shared<()> {
        let mut locks = locked(&self.day_locks);
        if let Some(lock) = locks.get(&day) {
            return lock.clone();
        }
        if locks.len() > 400 {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        locks.entry(day).or_default().clone()
    }

    /// 某一天的全部看板数据: (数据签名, gzip 压缩的 JSON)。
    ///
    /// 收齐的日期算一次就存进缓存库, 以后直接取; 没收齐的日期合计留在内存里, 新结算一轮加一轮。
    pub fn day_payload(&self, day: Date) -> Out<Payload> {
        let slots = self.slots(day)?;
        let (Some(&first), Some(&last)) = (slots.first(), slots.last()) else {
            return Err(Fail::not_found("这一天没有轮次"));
        };
        let day_lock = self.day_lock(day);
        let _one_at_a_time = locked(&day_lock);
        let (settled, missing, newest, serial) = self.cache.span_stats(&self.series, first, last)?;
        let current = signature(settled, missing, newest, serial);
        let mut shared = locked(&self.boards).get(&day).cloned();
        if let Some(board) = &shared {
            if let Some(rendered) = locked(board).rendered.as_ref().filter(|rendered| rendered.0 == current) {
                return Ok(rendered.clone()); // 没有新数据
            }
        }
        if settled + missing == slots.len() as i64 {
            if let Some((stored, payload)) = self.cache.get_day(&self.series, first, last)? {
                if stored == current {
                    locked(&self.boards).shift_remove(&day);
                    return Ok((stored, Arc::new(payload)));
                }
            }
        }
        let mut finished: Option<(Shared<DayBoard>, Payload, bool)> = None;
        for _ in 0..5 {
            // 汇总期间缓存可能又被改写(后台在拉新的轮次), 以实际加进来的为准
            let stamps = self.cache.round_stamps(&self.series, first, last)?;
            let reusable = shared.take().filter(|board| !stale(&locked(board).stamps, &stamps));
            // 第一次算; 或者算过的轮次后来被删掉、重拉过 —— 从头再算
            let holder = reusable.unwrap_or_default();
            shared = Some(holder.clone());
            let mut board = locked(&holder);
            let mut todo: Vec<i64> = stamps.keys().filter(|start| !board.stamps.contains_key(start)).copied().collect();
            todo.sort_unstable();
            for batch in todo.chunks(100) {
                for row in self.cache.raw_rounds(&self.series, batch, true)? {
                    if let Some(stamp) = stamps.get(&row.start) {
                        board.absorb(&row, stamp.clone(), &self.zone)?;
                    }
                }
            }
            if self.cache.round_stamps(&self.series, first, last)? == board.stamps {
                let signature = stamps_signature(&board.stamps);
                let payload = Arc::new(self.render_day(day, &slots, &board, &signature));
                let rendered = (signature, payload);
                board.rendered = Some(rendered.clone());
                let whole = board.stamps.len() == slots.len();
                drop(board);
                finished = Some((holder, rendered, whole));
                break;
            }
        }
        let Some((holder, rendered, whole)) = finished else {
            return Err(Fail::internal("缓存正在被频繁改写, 请稍后再试"));
        };
        if whole {
            self.cache.save_day(&self.series, first, last, &rendered.0, &rendered.1)?;
            locked(&self.boards).shift_remove(&day);
        } else {
            let mut boards = locked(&self.boards);
            boards.shift_remove(&day);
            boards.insert(day, holder);
            while boards.len() > 3 {
                boards.shift_remove_index(0);
            }
        }
        Ok(rendered)
    }

    fn render_day(&self, day: Date, slots: &[i64], board: &DayBoard, signature: &str) -> Vec<u8> {
        let mut text = self.day_head(day, slots, board, signature, board.rounds.values().collect());
        board.write_rows(&mut text);
        text.push('}');
        gzip(text.as_bytes(), 5)
    }

    /// 一天的概况写成 JSON, 停在最后一个键 "rows" 后面: 每个地址一行的排行榜是最大的一块, 不放进这棵树, 由调用的接着写成文本。
    fn day_head(&self, day: Date, slots: &[i64], board: &DayBoard, signature: &str, rounds: Vec<&Value>) -> String {
        let head = json!({
            "date": day.to_string(),
            "signature": signature,
            "utcOffset": self.utc_offset(day),
            "interval": self.interval,
            "first": slots[0],
            "slots": slots.len(),
            "settled": board.rounds.len(),
            "missing": board.missing.iter().collect::<Vec<_>>(),
            "complete": board.stamps.len() == slots.len(),
            "roundFields": ROUND_FIELDS,
            "rounds": rounds,
            "fields": row_fields(),
        });
        let mut text = dumps(&head, Json::COMPACT);
        text.pop(); // 去掉结尾的 "}", 接着写
        text.push_str(",\"rows\":");
        text
    }

    /// 从页面手上那一份(签名是 `since`)到现在变了的: 和整份一样的写法, 只是 `rounds`、`rows` 只有变了的那些(整行都给, 不是差多少),
    /// 多一个 `since`; 页面自己合进去(web/js/data.js 的 calc.mergeDay), 合出来的和整份一模一样。
    ///
    /// 给 None 的时候页面拿整份: 说不准变了哪些(见 [`DayBoard::changed_since`]), 或者这一天已经收齐了(合计不在内存里了)。
    pub fn day_delta(&self, day: Date, since: &str) -> Out<Option<Vec<u8>>> {
        let slots = self.slots(day)?;
        self.day_payload(day)?; // 有新结算的先加进来
        let Some(shared) = locked(&self.boards).get(&day).cloned() else {
            return Ok(None);
        };
        let board = locked(&shared);
        let Some((rounds, rows)) = board.changed_since(since) else {
            return Ok(None);
        };
        let changed = rounds.iter().filter_map(|start| board.rounds.get(start)).collect();
        let mut text = self.day_head(day, &slots, &board, &stamps_signature(&board.stamps), changed);
        write_lines(&rows, &mut text);
        text.push_str(",\"since\":");
        dumps_into(&mut text, &Value::from(since), Json::COMPACT);
        text.push('}');
        Ok(Some(gzip(text.as_bytes(), 5)))
    }

    /// 一天的汇总只给一小份: 前 `top` 名、全体地址的合计, 和 `asked` 这个地址自己的一行(见 [`brief::trim`])。
    pub fn day_brief(&self, day: Date, top: usize, asked: Option<&str>) -> Out<Payload> {
        self.brief_of(&day.to_string(), self.day_payload(day)?, top, asked)
    }

    /// 滚动近 `hours` 小时的, 同上。
    pub fn recent_brief(&self, hours: i64, top: usize, asked: Option<&str>) -> Out<Payload> {
        self.brief_of(&format!("near-{hours}"), self.recent_payload(hours)?, top, asked)
    }

    /// 截过的记着, 整份没变就直接用。整份变没变认它末尾的校验和(gzip 的最后 8 个字节): 滚动窗口往前挪了一格、
    /// 没有新结算的轮次时, 签名一样而内容不一样, 光认签名会拿错。
    fn brief_of(&self, what: &str, (signature, whole): Payload, top: usize, asked: Option<&str>) -> Out<Payload> {
        let key = format!("{what}/{top}/{}", asked.unwrap_or_default().to_lowercase());
        let sum = whole[whole.len().saturating_sub(8)..].to_vec();
        if let Some((_, known)) = lru_get(&mut locked(&self.brief_cache), &key).filter(|(made_of, _)| *made_of == sum) {
            return Ok(known);
        }
        let small = Arc::new(brief::trim(&whole, top, asked).map_err(Fail::internal)?);
        let payload = (signature, small);
        lru_put(&mut locked(&self.brief_cache), key, (sum, payload.clone()), 24);
        Ok(payload)
    }

    /// 滚动近 `hours` 小时是哪几轮: (第一轮, 最后一轮, 一共几轮)。最近刚好完整的这么多个已收盘轮次, 不含还没收盘的这一轮。
    fn recent_span(&self, hours: i64) -> (i64, i64, i64) {
        let cur = self.round_start(self.now());
        let slots = (hours.saturating_mul(3600) / self.interval.max(1)).max(1);
        (cur - slots * self.interval, cur - self.interval, slots)
    }

    /// 滚动近 `hours` 小时的起止时间: 开始时间在 [起, 止) 里的轮次, 就是 `/api/recent` 算的那几轮。
    pub fn recent_window(&self, hours: i64) -> (i64, i64) {
        let (first, last, _) = self.recent_span(hours);
        (first, last + self.interval)
    }

    /// 滚动近 `hours` 小时(默认 24H)的排行榜与轮次汇总, 输出结构与 `/api/day` 对齐。
    pub fn recent_payload(&self, hours: i64) -> Out<Payload> {
        let _one_at_a_time = locked(&self.recent_lock);
        let (first, last, slots_count) = self.recent_span(hours);
        let effective_hours = ((slots_count.saturating_mul(self.interval)) / 3600).max(1);
        let today = self.today();
        let utc_offset = self.utc_offset(today);
        let (settled, missing, newest, serial) = self.cache.span_stats(&self.series, first, last)?;
        let current = signature(settled, missing, newest, serial);
        if let Some(entry) = locked(&self.recent_cache).get(&hours) {
            if entry.first == first
                && entry.last == last
                && entry.today == today
                && entry.utc_offset == utc_offset
                && entry.payload.0 == current
            {
                return Ok(entry.payload.clone());
            }
        }
        let mut finished: Option<(DayBoard, String)> = None;
        for _ in 0..5 {
            let stamps = self.cache.round_stamps(&self.series, first, last)?;
            let mut board = DayBoard::default();
            let mut todo: Vec<i64> = stamps.keys().copied().collect();
            todo.sort_unstable();
            for batch in todo.chunks(100) {
                for row in self.cache.raw_rounds(&self.series, batch, true)? {
                    if let Some(stamp) = stamps.get(&row.start) {
                        let bucket = ((row.start - first) / 3600).clamp(0, 62);
                        board.absorb_with_hour(&row, stamp.clone(), bucket)?;
                    }
                }
            }
            if self.cache.round_stamps(&self.series, first, last)? == board.stamps {
                let sig = stamps_signature(&board.stamps);
                finished = Some((board, sig));
                break;
            }
        }
        let Some((board, sig)) = finished else {
            return Err(Fail::internal("缓存正在被频繁改写, 请稍后再试"));
        };
        let first_day = self.day_of(first);
        let last_day = self.day_of(last);
        let mut dates: Vec<String> = Vec::new();
        let mut cursor = first_day;
        while cursor <= last_day {
            dates.push(cursor.to_string());
            let Some(next) = shift_date(cursor, 1) else {
                break;
            };
            cursor = next;
        }
        let head = json!({
            "date": today.to_string(),
            "dates": dates,
            "hours": effective_hours,
            "rolling": true,
            "signature": sig,
            "utcOffset": utc_offset,
            "interval": self.interval,
            "first": first,
            "end": last + self.interval,
            "slots": slots_count,
            "settled": board.rounds.len(),
            "missing": board.missing.iter().collect::<Vec<_>>(),
            "complete": board.stamps.len() as i64 >= slots_count,
            "roundFields": ROUND_FIELDS,
            "rounds": board.rounds.values().collect::<Vec<_>>(),
            "fields": row_fields(),
        });
        let mut text = dumps(&head, Json::COMPACT);
        text.pop();
        text.push_str(",\"rows\":");
        board.write_rows(&mut text);
        text.push('}');
        let payload = (sig, Arc::new(gzip(text.as_bytes(), 5)));
        let mut cache = locked(&self.recent_cache);
        cache.shift_remove(&hours);
        cache.insert(hours, RecentEntry { first, last, today, utc_offset, payload: payload.clone() });
        while cache.len() > 8 {
            cache.shift_remove_index(0);
        }
        Ok(payload)
    }

    /// 某一天全体地址的合计(见 [`DayTotals`])。一轮都还没结算的日子直接是 0, 不去汇总。
    ///
    /// 算过的按数据签名记在内存里, 这一天没有新数据就直接用。要现算时(得先有这一天的汇总, 没存过的话要从各轮重新加,
    /// 一天零点几秒), `may_compute` 为 false 就不算, 交回 None。
    pub fn day_totals(&self, day: Date, may_compute: bool) -> Out<Option<DayTotals>> {
        let info = self.day_info(day)?;
        if info.settled == 0 {
            return Ok(Some(DayTotals::empty(&info)));
        }
        if let Some(known) = lru_get(&mut locked(&self.totals_cache), &day).filter(|known| known.signature == info.signature) {
            return Ok(Some(known));
        }
        if !may_compute {
            return Ok(None);
        }
        let (signature, payload) = self.day_payload(day)?;
        let totals = DayTotals::from_payload(&signature, &payload, &self.zone)?;
        lru_put(&mut locked(&self.totals_cache), day, totals.clone(), 400);
        Ok(Some(totals))
    }

    /// 某一天各轮的概况(策略页用), 和 day_totals 一样: 算过而且数据没变的直接拿; 要现算的, `may_compute` 为 false 时返回 None。
    pub fn day_rounds(&self, day: Date, may_compute: bool) -> Out<Option<DayRounds>> {
        let info = self.day_info(day)?;
        if info.settled == 0 {
            return Ok(Some(DayRounds::empty(&info, self.utc_offset(day), self.interval)));
        }
        if let Some(known) = lru_get(&mut locked(&self.rounds_cache), &day).filter(|known| known.signature == info.signature) {
            return Ok(Some(known));
        }
        if !may_compute {
            return Ok(None);
        }
        let (signature, payload) = self.day_payload(day)?;
        let (_, rounds) = DayRounds::from_payload(&signature, &payload)?;
        lru_put(&mut locked(&self.rounds_cache), day, rounds.clone(), 120);
        Ok(Some(rounds))
    }

    /// 滚动近 `hours` 小时各轮的概况(策略页用), 和 day_rounds 一样的几项, 前面是这一段第一轮的开始时间。
    /// 和 /api/recent 是同一份汇总, 所以算的是同样几轮。
    pub fn recent_rounds(&self, hours: i64) -> Out<(i64, DayRounds)> {
        let (signature, payload) = self.recent_payload(hours)?;
        DayRounds::from_payload(&signature, &payload)
    }

    /// 某一天每个地址一行(汇总页把各个市场的合起来), 和 day_totals 一样: 一轮都还没结算的日子直接是空的; 算过而且数据没变的
    /// 直接拿; 要现算的(得先有这一天的汇总), `may_compute` 为 false 时返回 None。
    pub fn day_people(&self, day: Date, may_compute: bool) -> Out<Option<DayPeople>> {
        let info = self.day_info(day)?;
        if info.settled == 0 {
            return Ok(Some(DayPeople { info, rows: Arc::default(), market: MarketSums::default() }));
        }
        if let Some(known) = lru_get(&mut locked(&self.people_cache), &day).filter(|known| known.info.signature == info.signature) {
            return Ok(Some(DayPeople { info, rows: known.rows, market: known.market }));
        }
        if !may_compute {
            return Ok(None);
        }
        let (signature, payload) = self.day_payload(day)?;
        let mut info = if signature == info.signature { info } else { self.day_info(day).unwrap_or(info) };
        info.signature = signature;
        let found = PeopleDay::from_payload(&payload)?.people(info);
        lru_put(&mut locked(&self.people_cache), day, found.clone(), 40);
        Ok(Some(found))
    }

    /// 滚动近 `hours` 小时这一段的概况, 和 day_info 同样的几项。签名前面带着起点: 窗口往前挪了一格就不是同一份了。
    pub fn recent_info(&self, hours: i64) -> Out<DayInfo> {
        let (first, last, slots) = self.recent_span(hours);
        let (settled, missing, newest, serial) = self.cache.span_stats(&self.series, first, last)?;
        Ok(self.recent_info_of(first, slots, settled, missing, &signature(settled, missing, newest, serial)))
    }

    fn recent_info_of(&self, first: i64, slots: i64, settled: i64, missing: i64, signature: &str) -> DayInfo {
        DayInfo {
            date: self.day_of(first + (slots - 1) * self.interval),
            total: slots as usize,
            settled,
            missing,
            ended: slots as usize, // 窗口里的都收盘了
            complete: settled + missing == slots,
            signature: format!("{first}/{signature}"),
        }
    }

    /// 滚动近 `hours` 小时里每个地址一行(和 /api/recent 是同一份汇总), 其余和 day_people 一样: 一轮都没结算的直接是空的;
    /// 算过、窗口没动、数据没变的直接拿; 要现算的, `may_compute` 为 false 时返回 None。
    pub fn recent_people(&self, hours: i64, may_compute: bool) -> Out<Option<DayPeople>> {
        let info = self.recent_info(hours)?;
        if info.settled == 0 {
            return Ok(Some(DayPeople { info, rows: Arc::default(), market: MarketSums::default() }));
        }
        if let Some(known) = lru_get(&mut locked(&self.recent_people_cache), &hours).filter(|known| known.info.signature == info.signature) {
            return Ok(Some(known));
        }
        if !may_compute {
            return Ok(None);
        }
        let parsed = PeopleDay::from_payload(&self.recent_payload(hours)?.1)?;
        // 算的这一会儿可能又结算了一轮、窗口往前挪了一格: 概况照这一份里写的来
        let (settled, missing) = (parsed.rounds.len() as i64, parsed.missing.len() as i64);
        let info = self.recent_info_of(parsed.first, parsed.slots, settled, missing, &parsed.signature);
        let found = parsed.people(info);
        lru_put(&mut locked(&self.recent_people_cache), hours, found.clone(), 4);
        Ok(Some(found))
    }

    pub fn day_data(&self, day: Date) -> Out<Value> {
        let (_, payload) = self.day_payload(day)?;
        let raw = gunzip(&payload).map_err(Fail::internal)?;
        serde_json::from_slice(&raw).map_err(|err| Fail::internal(format!("这一天的汇总读不出来: {err}")))
    }

    /// 某一天排行榜每一行的 (地址, 净盈亏, 参与轮数)。和从 day_data 里读出来的一样, 只是不把整份汇总展开成一棵树。
    fn day_slim_rows(&self, day: Date) -> Out<Vec<SlimRow>> {
        let (_, payload) = self.day_payload(day)?;
        let raw = gunzip(&payload).map_err(Fail::internal)?;
        let slim: SlimDay = serde_json::from_slice(&raw).map_err(|err| Fail::internal(format!("这一天的汇总读不出来: {err}")))?;
        Ok(slim.rows)
    }

    /// 这几天出现过的地址, 同一个地址只算一次: 小写地址 -> [`Seen`]。一轮都没结算的日子跳过;
    /// 某一天读不出来不连累别的日子, 记在第二项里(日期, 原因)。第三项是算进来了几天。
    pub fn seen_addresses(&self, days: &[Date]) -> (HashMap<String, Seen>, Vec<(Date, String)>, usize) {
        let mut seen: HashMap<String, Seen> = HashMap::new();
        let (mut failed, mut counted) = (Vec::new(), 0);
        for &day in days {
            let rows = match self.day_info(day) {
                Ok(info) if info.settled == 0 => continue,
                Ok(_) => self.day_slim_rows(day),
                Err(fail) => Err(fail),
            };
            let rows = match rows {
                Ok(rows) => rows,
                Err(fail) => {
                    failed.push((day, fail.to_string()));
                    continue;
                }
            };
            counted += 1;
            for row in rows {
                let Some(address) = row.address else {
                    continue;
                };
                let key = address.to_lowercase();
                match seen.get_mut(&key) {
                    Some(item) => {
                        item.days += 1;
                        item.rounds += row.rounds;
                        item.pnl += row.pnl;
                        item.last = item.last.max(day);
                    }
                    None => {
                        seen.insert(key, Seen { spelling: address, days: 1, rounds: row.rounds, pnl: row.pnl, last: day });
                    }
                }
            }
        }
        (seen, failed, counted)
    }

    /// 某一天排行榜里出现过的全部地址(小写)。`may_compute` 为 false 时只读内存缓存, 没算过的返回 `None`。
    fn day_active(&self, day: Date, info: &DayInfo, may_compute: bool) -> Out<Option<Arc<HashSet<String>>>> {
        if let Some((sig, set)) = lru_get(&mut locked(&self.active_cache), &day) {
            if sig == info.signature {
                return Ok(Some(set));
            }
        }
        if let Some(known) = locked(&self.people_cache).get(&day).filter(|known| known.info.signature == info.signature) {
            let set = Arc::new(known.rows.iter().map(|row| row.address.to_ascii_lowercase()).collect::<HashSet<_>>());
            lru_put(&mut locked(&self.active_cache), day, (known.info.signature.clone(), set.clone()), 150);
            return Ok(Some(set));
        }
        if !may_compute {
            return Ok(None);
        }
        let (signature, payload) = self.day_payload(day)?;
        let raw = gunzip(&payload).map_err(Fail::internal)?;
        let slim: SlimDay = serde_json::from_slice(&raw).map_err(|err| Fail::internal(format!("这一天的汇总读不出来: {err}")))?;
        let set = Arc::new(slim.rows.into_iter().filter_map(|row| row.address.map(|addr| addr.to_ascii_lowercase())).collect::<HashSet<_>>());
        lru_put(&mut locked(&self.active_cache), day, (signature, set.clone()), 150);
        Ok(Some(set))
    }

    /// 一个地址在这个市场全部本地已缓存日子(最多 `MAX_ADDRESS_DAYS` 天)里的活跃情况。
    /// 不受页面顶部选了几天(比如只看今天)的限制; 还没算过按天汇总的日子最多现算 `wait` 秒, 剩下的记在 `pending` 里。
    pub fn address_history(&self, address: &str, wait: f64) -> Out<Value> {
        let key = address.to_ascii_lowercase();
        let began = Instant::now();
        let mut computed = false;
        let days = self.available_days(MAX_ADDRESS_DAYS as i64)?;
        let infos = self.day_infos(&days)?;
        let (mut covered, mut pending, mut failed) = (0usize, 0usize, 0usize);
        let (mut from, mut to): (Option<Date>, Option<Date>) = (None, None);
        let mut dates: Vec<Date> = Vec::new();
        // 从最近往早算: 未汇总的日子多时先把近几天的算出来
        for (&day, info) in days.iter().zip(infos).rev() {
            if info.settled == 0 {
                continue;
            }
            let mut attempt = || -> Out<Option<Arc<HashSet<String>>>> {
                let found = self.day_active(day, &info, false)?;
                if found.is_some() || (computed && began.elapsed().as_secs_f64() >= wait) {
                    return Ok(found);
                }
                computed = true;
                self.day_active(day, &info, true)
            };
            match attempt() {
                Ok(Some(set)) => {
                    covered += 1;
                    from = Some(from.map_or(day, |first| first.min(day)));
                    to = Some(to.map_or(day, |last| last.max(day)));
                    if set.contains(&key) {
                        dates.push(day);
                    }
                }
                Ok(None) => pending += 1,
                Err(_) => failed += 1,
            }
        }
        dates.sort_unstable();
        Ok(json!({
            "series": self.series,
            "covered": covered,
            "total": covered + pending,
            "pending": pending,
            "failed": failed,
            "from": from.map(|day| day.to_string()),
            "to": to.map(|day| day.to_string()),
            "dates": dates.into_iter().map(|day| day.to_string()).collect::<Vec<_>>(),
        }))
    }

    // -- 地址明细 ----------------------------------------------------------- //
    /// 只查这个地址在单轮(`start`)里的排行记录(不带 `start`), 用于单轮对手方查询，避免解整天 288 轮。
    pub fn address_round(&self, start: i64, address: &str) -> Out<Option<Vec<i64>>> {
        let rows = self.cache.raw_rounds(&self.series, &[start], true)?;
        let Some(row) = rows.first().filter(|row| row.state == State::Settled.as_str()) else {
            return Ok(None);
        };
        let Some(blob) = row.data.as_deref().filter(|blob| !blob.is_empty()) else {
            return Ok(None);
        };
        let key = address.to_lowercase();
        Ok(find_records(blob, &[key.as_str()])?.swap_remove(&key))
    }

    fn address_lock(&self, day: Date, key: &str) -> Shared<()> {
        let mut locks = locked(&self.address_locks);
        let slot = (day, key.to_string());
        if let Some(lock) = locks.get(&slot) {
            return lock.clone();
        }
        if locks.len() > 2048 {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        locks.entry(slot).or_default().clone()
    }

    /// 这些地址在某一天每一轮的记录: 小写地址 -> [[开始时间, ...FIELDS], ...](按时间先后)。
    pub fn address_days(&self, day: Date, addresses: &[String]) -> Out<IndexMap<String, Vec<Vec<i64>>>> {
        let slots = self.slots(day)?;
        let mut keys: Vec<String> = Vec::new();
        for address in addresses {
            let key = address.to_lowercase();
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        let (Some(&first), Some(&last)) = (slots.first(), slots.last()) else {
            return Ok(keys.into_iter().map(|key| (key, Vec::new())).collect());
        };
        // 单地址查询(如地址页 /api/address 与 /api/versus?peek=1 并发)按 (day, key) 单飞, 避免重复解压同一天全部轮次
        let single_lock = (keys.len() == 1).then(|| self.address_lock(day, &keys[0]));
        let _single_guard = single_lock.as_ref().map(|lock| locked(lock));
        let stamps: HashMap<i64, Stamp> = self
            .cache
            .round_stamps(&self.series, first, last)?
            .into_iter()
            .filter(|(_, stamp)| stamp.1 == State::Settled.as_str())
            .collect();
        // 记着的结果先抄一份出来就放开: 下面读库、解压、找记录都在锁外面做(一天几百轮, 慢的时候要一两秒),
        // 别的地址、别的页面不用等着。同一个地址同时有两个请求在算的话, 各算各的, 存回去时留查得多的那份
        let mut entries: Vec<AddressDay> = {
            let cache = locked(&self.address_cache);
            keys.iter()
                .map(|key| {
                    // 没查过; 或者查过的轮次后来被删掉、重拉过
                    cache.get(&(day, key.clone())).filter(|entry| !stale(&entry.done, &stamps)).cloned().unwrap_or_default()
                })
                .collect()
        };
        // 若这一天的活跃地址集合已在内存(active_cache / people_cache)且签名一致, 当天 0 成交的地址直接跳过扫库
        let needs_scan = entries.iter().any(|entry| entry.done.len() < stamps.len());
        if needs_scan && !stamps.is_empty() {
            if let Ok(info) = self.day_info(day) {
                if info.settled == stamps.len() as i64 {
                    if let Ok(Some(active_set)) = self.day_active(day, &info, false) {
                        for (index, key) in keys.iter().enumerate() {
                            if entries[index].done.len() < stamps.len() && !active_set.contains(key) {
                                entries[index].done = stamps.clone();
                                entries[index].rows.clear();
                            }
                        }
                    }
                }
            }
        }
        let mut todo: BTreeSet<i64> = BTreeSet::new();
        for entry in &entries {
            todo.extend(stamps.keys().filter(|start| !entry.done.contains_key(start)));
        }
        let ordered: Vec<i64> = todo.into_iter().collect();
        let mut outcome = Ok(());
        'batches: for batch in ordered.chunks(100) {
            let rows = match self.cache.raw_rounds(&self.series, batch, true) {
                Ok(rows) => rows,
                Err(err) => {
                    outcome = Err(err);
                    break;
                }
            };
            for row in rows {
                let Some(blob) = row.data.as_deref().filter(|blob| !blob.is_empty()) else {
                    continue;
                };
                let Some(stamp) = stamps.get(&row.start).filter(|_| row.state == State::Settled.as_str()) else {
                    continue;
                };
                let wanted: Vec<usize> = (0..keys.len()).filter(|index| !entries[*index].done.contains_key(&row.start)).collect();
                let names: Vec<&str> = wanted.iter().map(|index| keys[*index].as_str()).collect();
                let mut found = match find_records(blob, &names) {
                    Ok(found) => found,
                    Err(err) => {
                        outcome = Err(err);
                        break 'batches;
                    }
                };
                for index in wanted {
                    entries[index].done.insert(row.start, stamp.clone());
                    if let Some(values) = found.swap_remove(&keys[index]) {
                        entries[index].rows.insert(row.start, values);
                    }
                }
            }
        }
        let result = keys
            .iter()
            .zip(&entries)
            .map(|(key, entry)| {
                let rows = entry
                    .rows
                    .iter()
                    .map(|(start, values)| std::iter::once(*start).chain(values.iter().copied()).collect())
                    .collect();
                (key.clone(), rows)
            })
            .collect();
        let mut cache = locked(&self.address_cache);
        for (key, entry) in keys.into_iter().zip(entries.drain(..)) {
            let slot = (day, key);
            let theirs = cache.shift_remove(&slot);
            cache.insert(slot, fuller(theirs, entry, &stamps));
        }
        while cache.len() > 2048 {
            cache.shift_remove_index(0);
        }
        drop(cache);
        outcome?;
        Ok(result)
    }

    // -- 单轮明细 ----------------------------------------------------------- //
    pub fn round_detail(&self, start: i64) -> Out<Value> {
        let rows = self.cache.raw_rounds(&self.series, &[start], true)?;
        let Some(row) = rows.first().filter(|row| row.state == State::Settled.as_str()) else {
            return Err(Fail::not_found("这一轮还没有结算, 或不在缓存里"));
        };
        let mut records: Vec<(String, Vec<i64>)> = decode_stats(row.data.as_deref())?.into_iter().collect();
        records.sort_by_cached_key(|(address, values)| (Reverse(values.first().copied().unwrap_or(0)), address.to_lowercase()));
        let day = self.day_of(start);
        let mut fields = vec!["address"];
        fields.extend(FIELDS);
        Ok(json!({
            "start": start,
            "date": day.to_string(),
            "utcOffset": self.utc_offset(day),
            "interval": self.interval,
            "marketId": row.market_id,
            "result": row.result,
            "events": row.events,
            "accounts": row.accounts,
            "meta": Value::Object(row.meta()?),
            "fields": fields,
            "rows": records
                .into_iter()
                .map(|(address, values)| {
                    let mut record = Vec::with_capacity(values.len() + 1);
                    record.push(Value::from(address));
                    record.extend(values.into_iter().map(Value::from));
                    Value::Array(record)
                })
                .collect::<Vec<_>>(),
            "partial": false,
        }))
    }

    /// 某一轮的结果(0 = 方向 a 胜, 1 = 方向 b 胜, 2 = 平局); 还没结算或不在缓存里返回 null。
    pub fn round_win(&self, start: i64) -> Out<Value> {
        let rows = self.cache.raw_rounds(&self.series, &[start], false)?;
        let Some(row) = rows.first().filter(|row| row.state == State::Settled.as_str()) else {
            return Ok(Value::Null);
        };
        Ok(row.meta()?.get("win").cloned().unwrap_or(Value::Null))
    }

    // -- 最近最赚钱的地址 --------------------------------------------------- //
    /// 这几天合计盈利最多的地址(至少参与 min_rounds 轮), 实时监控里当作"聪明钱"来盯。
    pub fn top_addresses(&self, days: &[Date], count: usize, min_rounds: i64) -> Out<Arc<Vec<Value>>> {
        let mut key = String::new();
        for (day, info) in days.iter().zip(self.day_infos(days)?) {
            let _ = write!(key, "{day}={};", info.signature);
        }
        let _ = write!(key, "{count};{min_rounds}");
        if let Some(cached) = lru_get(&mut locked(&self.top_cache), &key) {
            return Ok(cached);
        }
        let mut merged: IndexMap<String, (String, i64, i64)> = IndexMap::new();
        for day in days {
            for row in self.day_slim_rows(*day)? {
                let Some(address) = row.address else {
                    continue;
                };
                match merged.entry(address.to_lowercase()) {
                    indexmap::map::Entry::Occupied(mut entry) => {
                        let current = entry.get_mut();
                        current.1 += row.pnl;
                        current.2 += row.rounds;
                    }
                    indexmap::map::Entry::Vacant(entry) => {
                        entry.insert((address, row.pnl, row.rounds));
                    }
                }
            }
        }
        let mut best: Vec<(String, (String, i64, i64))> =
            merged.into_iter().filter(|(_, item)| item.2 >= min_rounds && item.1 > 0).collect();
        best.sort_by(|(left_key, left), (right_key, right)| (Reverse(left.1), left_key).cmp(&(Reverse(right.1), right_key)));
        let result: Arc<Vec<Value>> = Arc::new(
            best.into_iter()
                .take(count)
                .map(|(_, (address, pnl, rounds))| json!({"address": address, "pnl": pnl, "rounds": rounds}))
                .collect(),
        );
        lru_put(&mut locked(&self.top_cache), key, result.clone(), 16);
        Ok(result)
    }

    /// "聪明钱": 这几天合计盈利最多、又至少参与了 3 轮的地址。
    pub fn smart_addresses(&self, days: &[Date]) -> Out<Arc<Vec<Value>>> {
        self.top_addresses(days, SMART_COUNT, 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 查过 `starts` 这几轮(写入标记的序号是 `serial`)的一份, 每一轮的记录都是 [`mark`]。
    fn checked(starts: &[i64], serial: i64, mark: i64) -> AddressDay {
        AddressDay {
            done: starts.iter().map(|start| (*start, (serial, State::Settled.as_str().to_string(), 1))).collect(),
            rows: starts.iter().map(|start| (*start, vec![mark])).collect(),
        }
    }

    /// 同一个地址同时有两个请求在算: 存回去时留查得更全、而且还作数的那份。
    #[test]
    fn the_fuller_answer_is_kept_unless_it_is_out_of_date() {
        let stamps = checked(&[1, 2, 3], 7, 0).done;
        let mine = || checked(&[1, 2], 7, 100);
        let kept = |theirs: Option<AddressDay>| fuller(theirs, mine(), &stamps).rows.values().map(|row| row[0]).collect::<Vec<_>>();
        assert_eq!(kept(Some(checked(&[1, 2, 3], 7, 200))), [200, 200, 200], "别的请求查得更全: 留它的");
        assert_eq!(kept(Some(checked(&[2, 3], 7, 200))), [100, 100], "一样多: 留这次的");
        assert_eq!(kept(Some(checked(&[3], 7, 200))), [100, 100]);
        assert_eq!(kept(None), [100, 100]);
        // 查得更全, 但它查的时候第 1 轮还是重拉之前的那份: 不作数
        let mut outdated = checked(&[1, 2, 3], 7, 200);
        outdated.done.insert(1, (6, State::Settled.as_str().to_string(), 1));
        assert_eq!(kept(Some(outdated)), [100, 100]);
    }
}
