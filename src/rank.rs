//! 每日盈利地址排行榜。
//!
//! 把某一天每一轮市场的**全部成交**拉下来, 算出每个地址在每一轮的真实盈亏(手续费、挂单返佣、
//! 平局都算在内), 再按天汇总排名。已经结算的轮次不会再变, 算完就存进本地缓存, 以后再看当天
//! 或昨天的排名都直接读缓存, 只需要补拉新结束的轮次。

use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{Map, Value};

use crate::api::{self, ApiError};
use crate::cache::{self, Cache};
use crate::client::{self, Api, PredictClient, Query, Throttle, Throttled, UreqHttp};
use crate::clock::{self, Zone};
use crate::dec::{self, Dec};
use crate::error::{Error, Res};
use crate::ledger::{fmt_money, fmt_pct};
use crate::pnl::{parse_addresses, Io};
use crate::py::{self, csv_cell, csv_line, dumps, group_int, int_of, render_table, repr, repr_str, truthy, Json};
#[cfg(test)]
use crate::rounds::fetch_round;
use crate::rounds::{add_record, fetch_round_with_signals, from_micro, s, total_buy, total_sell, RoundResult, State, SUM_FIELDS};

pub const DEFAULT_TOP: i64 = 20;
pub const DEFAULT_WORKERS: i64 = 8;
/// 一轮结束后至少过这么多秒才去拉, 等结算和接口入库
pub const SETTLE_MARGIN: i64 = 120;
/// 结束这么久之后还查不到的轮次, 认定为不存在并记入缓存
pub const MISSING_AFTER: i64 = 3600;
/// 系列信息(轮长、返佣比例)缓存多久
pub const SERIES_INFO_TTL: i64 = 86400;

// --------------------------------------------------------------------------- //
// 按天汇总与排名
// --------------------------------------------------------------------------- //
/// 排行榜的一行。金额均为百万分之一 USDT。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trader {
    pub address: String,
    pub pnl: i64,
    /// 成交额 = 买入额 + 卖出额
    pub volume: i64,
    /// 买入额: 买入花掉的 USDT
    pub buy: i64,
    /// 卖出额: 卖出的成交金额(未扣手续费)
    pub sell: i64,
    pub maker_volume: i64,
    pub fees: i64,
    pub rebates: i64,
    pub fills: i64,
    /// 参与并已结算的轮数
    pub rounds: i64,
    pub wins: i64,
    pub losses: i64,
}

fn ratio(part: i64, whole: i64) -> Option<Dec> {
    (whole != 0).then(|| Dec::from(part) / Dec::from(whole))
}

impl Trader {
    pub fn win_rate(&self) -> Option<Dec> {
        ratio(self.wins, self.rounds)
    }

    /// 利润率 = 净盈亏 ÷ 成交额。
    pub fn margin(&self) -> Option<Dec> {
        ratio(self.pnl, self.volume)
    }

    pub fn maker_share(&self) -> Option<Dec> {
        ratio(self.maker_volume, self.volume)
    }
}

/// 小写地址 -> SUM_FIELDS 合计, 按第一次出现的先后排。
pub type Totals = IndexMap<String, Vec<i64>>;

/// 把一轮的结果按地址(不区分大小写)加进合计; 没结算的轮次不计。
///
/// `spelling` 记下每个地址第一次出现时的写法。可以往已有的合计里接着加: 网页看板就是这样在
/// 新的一轮结算后只加这一轮, 而不用把当天重算一遍。
pub fn sum_round(result: &RoundResult, totals: &mut Totals, spelling: &mut HashMap<String, String>) {
    if result.state != State::Settled {
        return;
    }
    let win = result.win();
    for (address, values) in &result.stats {
        let key = address.to_lowercase();
        let total = match totals.get_index_of(&key) {
            Some(position) => &mut totals[position],
            None => {
                spelling.insert(key.clone(), address.clone());
                totals.entry(key).or_insert_with(|| vec![0; SUM_FIELDS.len()])
            }
        };
        add_record(total, values, win);
    }
}

#[cfg(test)]
pub fn sum_rounds<'a>(results: impl IntoIterator<Item = &'a RoundResult>) -> (Totals, HashMap<String, String>) {
    let (mut totals, mut spelling) = (Totals::new(), HashMap::new());
    for result in results {
        sum_round(result, &mut totals, &mut spelling);
    }
    (totals, spelling)
}

pub fn trader_from_total(address: &str, total: &[i64]) -> Trader {
    let (buy, sell) = (total_buy(total), total_sell(total));
    Trader {
        address: address.to_string(),
        pnl: total[s::PNL],
        volume: buy + sell,
        buy,
        sell,
        maker_volume: total[s::MAKER_VOLUME],
        fees: total[s::FEES],
        rebates: total[s::REBATES],
        fills: total[s::FILLS],
        rounds: total[s::ROUNDS],
        wins: total[s::WINS],
        losses: total[s::LOSSES],
    }
}

/// 合计 -> 排行榜的各行(还没排序)。
pub fn traders_of(totals: &Totals, spelling: &HashMap<String, String>) -> Vec<Trader> {
    totals
        .iter()
        .map(|(key, total)| trader_from_total(spelling.get(key).map_or(key.as_str(), String::as_str), total))
        .collect()
}

/// 把若干轮的结果按地址(不区分大小写)加总成排行榜的各行。
#[cfg(test)]
pub fn aggregate<'a>(results: impl IntoIterator<Item = &'a RoundResult>) -> Vec<Trader> {
    let (totals, spelling) = sum_rounds(results);
    traders_of(&totals, &spelling)
}

/// 按净盈亏从高到低排序; 盈亏相同时成交额大的在前。
pub fn rank_traders(mut traders: Vec<Trader>) -> Vec<Trader> {
    traders.sort_by_cached_key(|trader| (Reverse(trader.pnl), Reverse(trader.volume), trader.address.to_lowercase()));
    traders
}

#[derive(Clone, Debug)]
pub struct Board {
    pub series: String,
    pub days: Vec<Date>,
    /// 时区的名字
    pub timezone: String,
    pub ranking: Vec<Trader>,
    /// 所选日期一共有多少轮
    pub total_rounds: i64,
    pub settled_rounds: i64,
    /// 还没结束或还没结算
    pub waiting_rounds: i64,
    /// 拉取失败
    pub failed_rounds: i64,
    /// 离线模式下没有缓存的
    pub uncached_rounds: i64,
    /// 在平台的新协议上成交、这一版读不了的(见 [`State::Foreign`])
    pub foreign_rounds: i64,
    /// 已统计的最后一轮的开始时间
    pub last_start: Option<i64>,
    /// 小写地址 -> 昵称
    pub names: HashMap<String, String>,
}

impl Board {
    /// 市场成交额: 每笔成交只按吃单一侧计一次。
    pub fn market_volume(&self) -> i64 {
        self.ranking.iter().map(|trader| trader.volume - trader.maker_volume).sum()
    }

    pub fn total_fees(&self) -> i64 {
        self.ranking.iter().map(|trader| trader.fees).sum()
    }

    /// 这个地址排第几(从 1 数起); 不在榜上是 `None`。
    pub fn position_of(&self, address: &str) -> Option<usize> {
        let key = address.to_lowercase();
        self.ranking.iter().position(|trader| trader.address.to_lowercase() == key).map(|index| index + 1)
    }

    fn name_of(&self, trader: &Trader) -> Option<&str> {
        self.names.get(&trader.address.to_lowercase()).map(String::as_str).filter(|name| !name.is_empty())
    }
}

/// 某一天(按给定时区)里每一轮的开始时间。轮次对齐到 offset + n × interval。
pub fn day_slots(day: Date, zone: &Zone, interval: i64, offset: i64) -> Res<Vec<i64>> {
    let out_of_range = || Error::usage(format!("日期超出了能表示的范围: {day}"));
    let begin = zone.day_start_plus(day, 0).ok_or_else(out_of_range)?.div_euclid(1_000_000);
    let next = clock::shift_date(day, 1).ok_or_else(out_of_range)?;
    let end = zone.day_start_plus(next, 0).ok_or_else(out_of_range)?.div_euclid(1_000_000);
    let interval = interval.max(1);
    let first = begin + (offset - begin).rem_euclid(interval);
    Ok((first..end).step_by(interval as usize).collect())
}

/// today / yesterday / 今天 / 昨天 / 前天 / -N(N 天前) / YYYY-MM-DD。
pub fn parse_day(text: &str, today: Date) -> Res<Date> {
    let value = text.trim().to_lowercase();
    let back = match value.as_str() {
        "today" | "今天" => Some(0),
        "yesterday" | "昨天" => Some(1),
        "前天" => Some(2),
        other => match other.strip_prefix('-') {
            Some(digits) if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) => {
                Some(digits.parse::<i64>().map_err(|_| Error::usage(format!("往前数的天数太大: {}", repr_str(&value))))?)
            }
            _ => None,
        },
    };
    match back {
        Some(back) => back
            .checked_neg()
            .and_then(|shift| clock::shift_date(today, shift))
            .ok_or_else(|| Error::usage(format!("日期超出了能表示的范围: {}", repr_str(&value)))),
        None => clock::parse_date(&value).map_err(Error::usage),
    }
}

// --------------------------------------------------------------------------- //
// 输出
// --------------------------------------------------------------------------- //
pub fn fmt_usd(value: i64, signed: bool) -> String {
    fmt_money(&from_micro(value), signed)
}

pub const HEADERS: [&str; 13] =
    ["排名", "地址", "昵称", "净盈亏", "轮数", "胜率", "成交额", "买入额", "卖出额", "利润率", "挂单占比", "手续费", "返佣"];

fn row(position: usize, trader: &Trader, board: &Board) -> Vec<String> {
    vec![
        position.to_string(),
        trader.address.clone(),
        board.name_of(trader).unwrap_or("-").to_string(),
        fmt_usd(trader.pnl, true),
        trader.rounds.to_string(),
        fmt_pct(trader.win_rate().as_ref()),
        fmt_usd(trader.volume, false),
        fmt_usd(trader.buy, false),
        fmt_usd(trader.sell, false),
        fmt_pct(trader.margin().as_ref()),
        fmt_pct(trader.maker_share().as_ref()),
        fmt_usd(trader.fees, false),
        fmt_usd(trader.rebates, false),
    ]
}

fn render_rows(rows: &[(usize, &Trader)], board: &Board) -> String {
    let rows: Vec<Option<Vec<String>>> = rows.iter().map(|(position, trader)| Some(row(*position, trader, board))).collect();
    render_table(&HEADERS, &rows, &[1, 2])
}

pub fn describe_days(days: &[Date]) -> String {
    match days {
        [] => String::new(),
        [day] => day.to_string(),
        [first, .., last] => format!("{first} ~ {last}({} 天合计)", days.len()),
    }
}

pub fn render_board(board: &Board, zone: &Zone, top: usize, losers: bool, addresses: &[String]) -> String {
    let ranking = &board.ranking;
    let mut lines = vec![
        format!("Predict.fun {} 盈利地址排行榜(单位 USDT)", board.series),
        format!("日期: {}   时区: {}   按每轮开始时间归属日期", describe_days(&board.days), board.timezone),
    ];
    let mut coverage = format!("已结算 {} / {} 轮", board.settled_rounds, board.total_rounds);
    if let Some(last) = board.last_start {
        coverage.push_str(&format!("(统计到 {} 开始的那一轮)", zone.format(last * 1_000_000, "%m-%d %H:%M")));
    }
    lines.push(coverage);
    if ranking.is_empty() {
        lines.push("所选日期还没有已结算的轮次。".into());
    } else {
        let winners = ranking.iter().filter(|trader| trader.pnl > 0).count();
        let losing = ranking.iter().filter(|trader| trader.pnl < 0).count();
        lines.push(format!(
            "参与地址 {} 个: 盈利 {} / 亏损 {}   市场成交额 {}   手续费合计 {}",
            group_int(ranking.len() as i64),
            group_int(winners as i64),
            group_int(losing as i64),
            fmt_usd(board.market_volume(), false),
            fmt_usd(board.total_fees(), false),
        ));
        let leaders: Vec<(usize, &Trader)> = ranking.iter().take(top).enumerate().map(|(index, trader)| (index + 1, trader)).collect();
        lines.extend([String::new(), format!("盈利榜 Top {}", top.min(ranking.len())), render_rows(&leaders, board)]);
        if losers {
            let losing: Vec<(usize, &Trader)> =
                ranking.iter().enumerate().filter(|(_, trader)| trader.pnl < 0).map(|(index, trader)| (index + 1, trader)).collect();
            let tail: Vec<(usize, &Trader)> = losing[losing.len().saturating_sub(top)..].iter().rev().copied().collect();
            if !tail.is_empty() {
                lines.extend([String::new(), format!("亏损榜 Top {}", tail.len()), render_rows(&tail, board)]);
            }
        }
        if !addresses.is_empty() {
            let mut rows = Vec::new();
            let mut absent = Vec::new();
            for address in addresses {
                match board.position_of(address) {
                    Some(position) => rows.push((position, &ranking[position - 1])),
                    None => absent.push(address),
                }
            }
            if !rows.is_empty() {
                lines.extend([String::new(), "指定地址".to_string(), render_rows(&rows, board)]);
            }
            for address in absent {
                lines.push(format!("{address}: 所选日期在已结算的轮次里没有成交"));
            }
        }
    }
    if board.waiting_rounds != 0 {
        lines.push(format!("[注意] 有 {} 轮还没结束或尚未结算, 未计入", board.waiting_rounds));
    }
    if board.failed_rounds != 0 {
        lines.push(format!("[注意] 有 {} 轮拉取失败, 未计入, 重新运行会再试", board.failed_rounds));
    }
    if board.uncached_rounds != 0 {
        lines.push(format!("[注意] 有 {} 轮不在缓存里(离线模式), 未计入", board.uncached_rounds));
    }
    if board.foreign_rounds != 0 {
        lines.push(format!("[注意] 有 {} 轮在 Predict 的新协议上成交, 这一版还读不了它们的成交, 未计入", board.foreign_rounds));
    }
    lines.join("\n")
}

/// 缓存里的整数金额 -> JSON 里的浮点数。
fn usd_number(value: i64) -> Value {
    Value::from(from_micro(value).to_f64())
}

/// 比例 -> JSON 里的浮点数(六位小数); 没有就是 null。
fn ratio_number(value: Option<Dec>) -> Value {
    value.map_or(Value::Null, |value| Value::from(value.round_dp(6).to_f64()))
}

pub fn trader_to_dict(position: usize, trader: &Trader, name: Option<&str>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("rank".into(), Value::from(position));
    out.insert("address".into(), Value::from(trader.address.as_str()));
    out.insert("name".into(), name.filter(|name| !name.is_empty()).map_or(Value::Null, Value::from));
    out.insert("pnl".into(), usd_number(trader.pnl));
    out.insert("rounds".into(), Value::from(trader.rounds));
    out.insert("wins".into(), Value::from(trader.wins));
    out.insert("losses".into(), Value::from(trader.losses));
    out.insert("winRate".into(), ratio_number(trader.win_rate()));
    out.insert("volume".into(), usd_number(trader.volume));
    out.insert("buyVolume".into(), usd_number(trader.buy));
    out.insert("sellVolume".into(), usd_number(trader.sell));
    out.insert("makerVolume".into(), usd_number(trader.maker_volume));
    out.insert("margin".into(), ratio_number(trader.margin()));
    out.insert("fees".into(), usd_number(trader.fees));
    out.insert("rebates".into(), usd_number(trader.rebates));
    out.insert("fills".into(), Value::from(trader.fills));
    out
}

fn ranking_dicts(board: &Board, limit: Option<usize>) -> Vec<Map<String, Value>> {
    let shown = limit.map_or(board.ranking.len(), |limit| limit.min(board.ranking.len()));
    board.ranking[..shown]
        .iter()
        .enumerate()
        .map(|(index, trader)| trader_to_dict(index + 1, trader, board.name_of(trader)))
        .collect()
}

pub fn board_to_dict(board: &Board, limit: Option<usize>) -> Value {
    let mut out = Map::new();
    out.insert("series".into(), Value::from(board.series.as_str()));
    out.insert("days".into(), Value::from(board.days.iter().map(Date::to_string).collect::<Vec<_>>()));
    out.insert("timezone".into(), Value::from(board.timezone.as_str()));
    out.insert("totalRounds".into(), Value::from(board.total_rounds));
    out.insert("settledRounds".into(), Value::from(board.settled_rounds));
    out.insert("waitingRounds".into(), Value::from(board.waiting_rounds));
    out.insert("failedRounds".into(), Value::from(board.failed_rounds));
    out.insert("uncachedRounds".into(), Value::from(board.uncached_rounds));
    // 平台把市场换到新协议以前一直是 0: 有了才写, 平时的输出和以前一样
    if board.foreign_rounds != 0 {
        out.insert("foreignRounds".into(), Value::from(board.foreign_rounds));
    }
    out.insert("accounts".into(), Value::from(board.ranking.len()));
    out.insert("marketVolume".into(), usd_number(board.market_volume()));
    out.insert("totalFees".into(), usd_number(board.total_fees()));
    out.insert("ranking".into(), Value::from(ranking_dicts(board, limit).into_iter().map(Value::Object).collect::<Vec<_>>()));
    Value::Object(out)
}

/// 完整排名(所有地址)的 CSV 文本。带 BOM, Excel 打开中文不乱码。
pub fn board_csv(board: &Board) -> String {
    let fields: Vec<String> = trader_to_dict(1, &Trader::default(), None).keys().cloned().collect();
    let mut text = String::from("\u{feff}");
    text.push_str(&csv_line(&fields));
    for entry in ranking_dicts(board, None) {
        let cells: Vec<String> = fields.iter().map(|field| csv_cell(&entry[field])).collect();
        text.push_str(&csv_line(&cells));
    }
    text
}

// --------------------------------------------------------------------------- //
// 拉取
// --------------------------------------------------------------------------- //
/// 从接口读出 (每轮秒数, 轮次对齐偏移, 挂单返佣万分比)。
pub fn load_series_info(api: &dyn Api, series: &str) -> Res<(i64, i64, i64)> {
    let info = match api.get(&format!("/series/{series}"), &Query::new()) {
        Ok(mut payload) => payload["data"].take(),
        Err(err) if err.status == 404 => {
            return Err(Error::usage(format!(
                "找不到市场系列 {}(BTC 5 分钟是 {})",
                repr_str(series),
                api::DEFAULT_SERIES
            )));
        }
        Err(err) => return Err(err.into()),
    };
    let seconds = &info["intervalSeconds"];
    let interval = match truthy(seconds) {
        true => int_of(seconds).ok_or_else(|| Error::usage(format!("系列 {series} 的轮次间隔不是整数: {}", repr(seconds))))?,
        false => 0,
    };
    if interval <= 0 {
        return Err(Error::usage(format!("系列 {series} 没有固定的轮次间隔, 无法按天排名")));
    }
    let (mut offset, mut rebate_bps) = (0, 0);
    for status in ["ENDED", "ACTIVE"] {
        let query = Query::new().with("status", status).with("first", 1);
        let payload = api.get(&format!("/series/{series}/rounds"), &query)?;
        if let Some(first) = payload["data"].as_array().and_then(|rounds| rounds.first()) {
            if let Some(started) = first["slug"].as_str().and_then(clock::round_start_of) {
                offset = started.rem_euclid(interval);
            }
            rebate_bps = client::round_rebate_bps(first);
            break;
        }
    }
    Ok((interval, offset, rebate_bps))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// 新算出并存进缓存的轮数
    pub fetched: i64,
    /// 拉取失败的轮数(下次再试)
    pub failed: i64,
    /// 已结束但平台还没结算的轮数
    pub open: i64,
    /// 查不到、但还没到认定"不存在"时限的轮数
    pub absent: i64,
    /// 在平台的新协议上成交、现在读不了的轮数(见 [`State::Foreign`])
    pub foreign: i64,
}

/// 网页后台同步要知道的细节: 哪些轮次没存下来、各是为什么(见 [`sync_rounds_tracking`])。
#[derive(Default)]
pub struct Tracked<'a> {
    /// 刚收盘不到 [`MISSING_AFTER`] 秒、平台上还没有这一轮的(休市的市场): 隔久一点再问
    pub absent: HashSet<i64>,
    /// 接口出错没拉下来的: (开始时间, 原因)
    pub failed: Vec<(i64, String)>,
    /// 成交读不懂的(接口改了格式、数据有错): (开始时间, 原因)
    pub broken: Vec<(i64, String)>,
    /// 在新协议上成交的: (开始时间, 协议的名字)
    pub foreign: Vec<(i64, String)>,
    /// 一笔成交都没有、照 `doubt` 说的先不存的
    pub hollow: Vec<i64>,
    /// 一轮结算了却一笔成交都没有时, 要不要先存疑(多半是接口没给, 不是真的没人交易)。不给就照存
    pub doubt: Option<&'a dyn Fn(i64) -> bool>,
}

/// 一次拉取要用到的东西。
pub struct Sync<'a> {
    pub cache: &'a Cache,
    pub api: &'a dyn Api,
    pub series: &'a str,
    pub interval: i64,
    pub rebate_rate: &'a Dec,
    /// 现在的时刻(Unix 秒)
    pub now_ts: f64,
    /// 同时拉取几轮
    pub workers: usize,
}

/// 拉取这些轮次并存进缓存, 算完一轮存一轮(中途中断也不会白拉)。
///
/// `progress` 每完成一轮调用一次: (已完成几轮, 一共几轮)。`stop` 被置位时尽快停下并返回
/// [`Error::Cancelled`]; 401/403 说明 Key 有问题, 直接返回这个错误。
pub fn sync_rounds(
    job: &Sync,
    starts: &[i64],
    log: Option<&mut dyn FnMut(&str)>,
    progress: Option<&mut dyn FnMut(usize, usize)>,
    stop: Option<&AtomicBool>,
) -> Res<SyncReport> {
    sync_rounds_tracking(job, starts, log, progress, stop, None)
}

/// 同 [`sync_rounds`], 另外把没存下来的轮次和原因记进 `tracked`, 网页后台同步据此安排什么时候再试、该不该提醒。
///
/// 给了 `tracked` 时, 一轮的成交读不懂(接口改了格式、数据有错)只算这一轮失败, 别的照拉;
/// 不给(命令行)时和以前一样整个停下报错, 让用户马上看到。缓存写不进去时不管给没给都停下。
pub fn sync_rounds_tracking(
    job: &Sync,
    starts: &[i64],
    mut log: Option<&mut dyn FnMut(&str)>,
    mut progress: Option<&mut dyn FnMut(usize, usize)>,
    stop: Option<&AtomicBool>,
    mut tracked: Option<&mut Tracked<'_>>,
) -> Res<SyncReport> {
    let mut report = SyncReport::default();
    let total = starts.len();
    if total == 0 {
        return Ok(report);
    }
    let began = Instant::now();
    let halt = AtomicBool::new(false); // 让还在跑的线程停下: 出错、中断或外面要求停止时置位
    let next = AtomicUsize::new(0);
    let stopped = || stop.is_some_and(|stop| stop.load(Ordering::Relaxed));
    let yield_mode = crate::client::is_yielding();
    let (sender, receiver) = mpsc::channel();

    std::thread::scope(|scope| {
        for _ in 0..job.workers.clamp(1, total) {
            let sender = sender.clone();
            let (halt, next) = (&halt, &next);
            scope.spawn(move || {
                let run = || {
                    // 和原先 Python版的线程池一样用 28 位精度算, 存进缓存的数才会逐位相同(见 dec::THREAD_PREC)
                    dec::set_precision(dec::THREAD_PREC);
                    while !halt.load(Ordering::Relaxed) {
                        let Some(&start) = starts.get(next.fetch_add(1, Ordering::Relaxed)) else {
                            break;
                        };
                        let result = fetch_round_with_signals(job.api, job.series, start, job.rebate_rate, Some(halt), job.interval);
                        if sender.send((start, result)).is_err() {
                            break;
                        }
                    }
                };
                if yield_mode { crate::client::yielding(run) } else { run() }
            });
        }
        drop(sender);

        let mut collect = || -> Res<()> {
            let mut done = 0;
            while done < total {
                let (start, result) = match receiver.recv_timeout(Duration::from_millis(200)) {
                    Ok(finished) => finished,
                    Err(mpsc::RecvTimeoutError::Timeout) if stopped() => return Err(Error::Cancelled(job.series.to_string())),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                done += 1;
                match result {
                    Err(Error::Api(err)) if matches!(err.status, 401 | 403) => return Err(Error::Api(err)),
                    Err(Error::Api(err)) => {
                        report.failed += 1;
                        if let Some(log) = log.as_mut() {
                            log(&format!("[注意] {}-{start} 拉取失败: {err}", job.series));
                        }
                        if let Some(tracked) = tracked.as_deref_mut() {
                            tracked.failed.push((start, err.to_string()));
                        }
                    }
                    Err(Error::Usage(message)) if tracked.is_some() => {
                        report.failed += 1;
                        if let Some(tracked) = tracked.as_deref_mut() {
                            tracked.broken.push((start, message));
                        }
                    }
                    Err(other) => return Err(other),
                    Ok((result, signals)) => match result.state {
                        // 一笔成交都没有, 又不像真的没人交易: 先不存(存了就一直是空的), 过一会儿再问
                        State::Settled
                            if result.events == 0
                                && tracked.as_deref().and_then(|tracked| tracked.doubt).is_some_and(|doubt| doubt(start)) =>
                        {
                            if let Some(tracked) = tracked.as_deref_mut() {
                                tracked.hollow.push(start);
                            }
                        }
                        State::Settled => {
                            job.cache.save_round(&result, job.now_ts)?;
                            let _ = job.cache.save_round_signals(&result.series, result.start, &signals);
                            report.fetched += 1;
                        }
                        State::Open => report.open += 1,
                        // 确定不存在, 记下来以后不用再查
                        State::Missing if (start + job.interval + MISSING_AFTER) as f64 <= job.now_ts => {
                            job.cache.save_round(&result, job.now_ts)?;
                        }
                        State::Missing => {
                            report.absent += 1;
                            if let Some(tracked) = tracked.as_deref_mut() {
                                tracked.absent.insert(start);
                            }
                        }
                        State::Foreign => {
                            report.foreign += 1;
                            if let Some(tracked) = tracked.as_deref_mut() {
                                tracked.foreign.push((start, result.result));
                            }
                        }
                    },
                }
                if let Some(progress) = progress.as_mut() {
                    progress(done, total);
                }
                if let Some(log) = log.as_mut() {
                    if done % 10 == 0 || done == total {
                        let elapsed = began.elapsed().as_secs_f64();
                        let remaining = elapsed / done as f64 * (total - done) as f64;
                        log(&format!("  已完成 {done}/{total} 轮, 用时 {elapsed:.0} 秒, 预计还需 {remaining:.0} 秒"));
                    }
                }
                if stopped() {
                    return Err(Error::Cancelled(job.series.to_string()));
                }
            }
            Ok(())
        };
        let outcome = collect();
        halt.store(true, Ordering::Relaxed);
        outcome
    })?;
    Ok(report)
}

/// 查询地址的昵称: (地址, 昵称), 顺序和给的一样。查不到账户或没有昵称的记为空字符串(同样缓存,
/// 免得反复查); 请求失败的不在结果里。
pub fn fetch_names(api: &dyn Api, addresses: &[String], workers: usize) -> Vec<(String, String)> {
    let lookup = |address: &str| -> Option<String> {
        match api.get(&format!("/account/{address}"), &Query::new()) {
            Ok(payload) => Some(py::text_or_empty(&payload["data"]["name"])),
            Err(err) if err.status == 404 => Some(String::new()),
            Err(_) => None,
        }
    };
    let found: Mutex<Vec<Option<String>>> = Mutex::new(vec![None; addresses.len()]);
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers.clamp(1, addresses.len().max(1)) {
            scope.spawn(|| {
                while let Some((index, address)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|index| Some((index, addresses.get(index)?))) {
                    let name = lookup(address);
                    found.lock().unwrap_or_else(|poisoned| poisoned.into_inner())[index] = name;
                }
            });
        }
    });
    let found = found.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner());
    addresses.iter().zip(found).filter_map(|(address, name)| Some((address.clone(), name?))).collect()
}

/// (每轮秒数, 对齐偏移, 返佣万分比)。一天内用缓存; `api` 为 `None` 表示只用缓存(离线)。
pub fn series_settings(
    cache: &Cache,
    series: &str,
    now_ts: f64,
    api: Option<&mut dyn FnMut() -> Res<()>>,
    load: &mut dyn FnMut() -> Res<(i64, i64, i64)>,
    refresh: bool,
) -> Res<(i64, i64, i64)> {
    let info = cache.get_series_info(series)?;
    match (api, info) {
        (None, None) => Err(Error::usage(format!("缓存里没有系列 {series} 的信息, 请先联网运行一次"))),
        (None, Some(info)) => Ok((info.0, info.1, info.2)),
        (Some(_), Some(info)) if !(now_ts - info.3 as f64 > SERIES_INFO_TTL as f64 || refresh) => Ok((info.0, info.1, info.2)),
        (Some(connect), _) => {
            connect()?;
            let (interval, offset, rebate_bps) = load()?;
            cache.save_series_info(series, interval, offset, rebate_bps, now_ts)?;
            Ok((interval, offset, rebate_bps))
        }
    }
}

// --------------------------------------------------------------------------- //
// 命令行
// --------------------------------------------------------------------------- //
#[derive(Clone, Debug)]
pub struct Options {
    /// 看哪一天: today、yesterday、YYYY-MM-DD, 或 -N 表示 N 天前
    pub date: String,
    /// 连续统计几天(以 date 为最后一天)
    pub days: i64,
    pub top: i64,
    pub losers: bool,
    pub addresses: Vec<String>,
    pub tz: String,
    pub series: String,
    pub cache_dir: PathBuf,
    pub refresh: bool,
    pub offline: bool,
    pub no_names: bool,
    pub workers: i64,
    pub csv: Option<PathBuf>,
    pub json: bool,
    pub all: bool,
    pub maker_rebate_bps: Option<i64>,
    pub quiet: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            date: "today".into(),
            days: 1,
            top: DEFAULT_TOP,
            losers: false,
            addresses: Vec::new(),
            tz: clock::DEFAULT_TZ.into(),
            series: api::DEFAULT_SERIES.into(),
            cache_dir: PathBuf::from("cache"),
            refresh: false,
            offline: false,
            no_names: false,
            workers: DEFAULT_WORKERS,
            csv: None,
            json: false,
            all: false,
            maker_rebate_bps: None,
            quiet: false,
        }
    }
}

/// 接口从哪来: 现成的(测试), 或者按地址和 Key 现连。
pub enum Source<'a> {
    #[cfg_attr(not(test), allow(dead_code))] // 只有测试里才给现成的
    Ready(&'a dyn Api),
    Connect { base_url: String, api_key: Option<String> },
}

/// 建一个带限流的接口客户端; 主网没有 API Key 时报错。
pub fn build_client(base_url: &str, api_key: Option<String>, workers: i64) -> Res<PredictClient> {
    build_client_with_reserve(base_url, api_key, workers + 2)
}

/// 网页看板多市场共用: 预留更充裕的限流安全余量, 避免并发请求撞上 429。
pub fn build_web_client(base_url: &str, api_key: Option<String>, workers: i64) -> Res<PredictClient> {
    build_client_with_reserve(base_url, api_key, (workers + 24).max(32))
}

fn build_client_with_reserve(base_url: &str, api_key: Option<String>, reserve: i64) -> Res<PredictClient> {
    let api_key = api_key.filter(|key| !key.is_empty());
    if api_key.is_none() && base_url == api::MAINNET_URL {
        return Err(Error::usage(
            "缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请); \
             只看已缓存的日期可以加 --offline",
        ));
    }
    let http = Throttled { inner: UreqHttp::new().map_err(Error::usage)?, throttle: Arc::new(Throttle::new(reserve)) };
    let mut client = PredictClient::new(base_url, api_key, Box::new(http));
    // 外层已经套了 Throttled, 剩余额度不足时的等待推迟到下一次发请求前, 不把已经拿到的 200 结果压着睡 65 秒再交给业务层
    client.pace_after = false;
    Ok(client)
}

/// 用到时才去连接口: 只看已缓存的日期就一个请求也不用发, 也不需要 API Key。
struct Lazy<'a> {
    source: Source<'a>,
    workers: i64,
    built: OnceCell<PredictClient>,
}

impl Lazy<'_> {
    fn get(&self) -> Res<&dyn Api> {
        match &self.source {
            Source::Ready(api) => Ok(*api),
            Source::Connect { base_url, api_key } => {
                if self.built.get().is_none() {
                    let _ = self.built.set(build_client(base_url, api_key.clone(), self.workers)?);
                }
                match self.built.get() {
                    Some(client) => Ok(client),
                    None => Err(Error::Api(ApiError::network("接口客户端没有建好"))),
                }
            }
        }
    }
}

/// `now`: 测试时传入固定的时刻(微秒); `cache`: 测试时传入现成的缓存, 否则打开数据目录里的那个。
/// `stop` 被置位(用户按了 Ctrl-C)时尽快停下。
pub fn run(
    options: &Options,
    source: Source,
    now: Option<i64>,
    cache: Option<&Cache>,
    stop: Option<&AtomicBool>,
    io: Io,
) -> Res<()> {
    let Io { out, log: sink } = io;
    let mut log = |message: &str| {
        if !options.quiet {
            sink(message);
        }
    };

    let zone = clock::resolve_zone(&options.tz).map_err(Error::usage)?;
    let series = options.series.trim();
    if series.is_empty() || series.contains(',') {
        return Err(Error::usage("--series 只能指定一个系列"));
    }
    if options.days < 1 {
        return Err(Error::usage("--days 至少为 1"));
    }
    if options.top < 1 {
        return Err(Error::usage("--top 至少为 1"));
    }
    if options.workers < 1 {
        return Err(Error::usage("--workers 至少为 1"));
    }
    let top = usize::try_from(options.top).unwrap_or(usize::MAX);
    let workers = usize::try_from(options.workers).unwrap_or(usize::MAX);
    let addresses = parse_addresses(&options.addresses)?;

    let now = now.unwrap_or_else(clock::now_micros);
    let now_ts = now as f64 / 1e6;
    let last_day = parse_day(&options.date, zone.date_of(now))?;
    let mut days = Vec::new();
    for back in (0..options.days).rev() {
        let day = back.checked_neg().and_then(|shift| clock::shift_date(last_day, shift));
        days.push(day.ok_or_else(|| Error::usage("--days 太大, 日期超出了能表示的范围"))?);
    }

    let opened;
    let cache = match cache {
        Some(cache) => cache,
        None => {
            opened = Cache::open(&options.cache_dir.join(cache::DB_FILE))?;
            &opened
        }
    };
    let client = Lazy { source, workers: options.workers, built: OnceCell::new() };

    // 1. 系列信息: 每轮多长、返佣比例。一天内用缓存, 这样看已缓存的日期不用发任何请求。
    let mut connect = || client.get().map(|_| ());
    let mut load = || load_series_info(client.get()?, series);
    let online: Option<&mut dyn FnMut() -> Res<()>> = if options.offline { None } else { Some(&mut connect) };
    let (interval, offset, mut rebate_bps) = series_settings(cache, series, now_ts, online, &mut load, options.refresh)?;
    if let Some(bps) = options.maker_rebate_bps {
        rebate_bps = bps;
    }
    let rebate_rate = Dec::from(rebate_bps.max(0)) / Dec::from(10000);

    // 2. 所选日期的全部轮次, 分成: 已缓存 / 可以拉取 / 还没结束
    let mut slots = Vec::new();
    for day in &days {
        slots.extend(day_slots(*day, &zone, interval, offset)?);
    }
    if options.refresh && !options.offline {
        cache.delete_rounds(series, &slots)?;
    }
    let cached = cache.cached_starts(series, &slots)?;
    let ended: Vec<i64> = slots.iter().copied().filter(|start| (start + interval + SETTLE_MARGIN) as f64 <= now_ts).collect();
    let todo: Vec<i64> = ended.iter().copied().filter(|start| !cached.contains(start)).collect();
    let mut waiting = (slots.len() - ended.len()) as i64;
    let (mut uncached, mut failed, mut foreign) = (0, 0, 0);
    let mut absent = 0; // 本次发现不存在、但还没到写入缓存时限的轮次

    // 3. 拉取还没缓存的轮次, 算完一轮存一轮(中途中断也不会白拉)
    if !todo.is_empty() && options.offline {
        uncached = todo.len() as i64;
    } else if !todo.is_empty() {
        let api = client.get()?;
        log(&format!("需要拉取 {} 轮(已缓存 {} 轮), {} 路并行…", todo.len(), cached.len(), options.workers));
        let job = Sync { cache, api, series, interval, rebate_rate: &rebate_rate, now_ts, workers };
        let report = sync_rounds(&job, &todo, Some(&mut log), None, stop)?;
        (failed, absent, foreign) = (report.failed, report.absent, report.foreign);
        waiting += report.open;
    }

    // 4. 从缓存读出所选日期的结果并排名
    let mut settled_starts: Vec<i64> = Vec::new();
    let (mut totals, mut spelling) = (Totals::new(), HashMap::new());
    cache.each_round(series, &slots, |result| {
        match result.state {
            State::Missing => absent += 1,
            State::Settled => {
                settled_starts.push(result.start);
                sum_round(&result, &mut totals, &mut spelling);
            }
            State::Open | State::Foreign => {}
        }
        Ok(())
    })?;
    let mut board = Board {
        series: series.to_string(),
        days,
        timezone: zone.label.clone(),
        ranking: rank_traders(traders_of(&totals, &spelling)),
        total_rounds: slots.len() as i64 - absent,
        settled_rounds: settled_starts.len() as i64,
        waiting_rounds: waiting,
        failed_rounds: failed,
        uncached_rounds: uncached,
        foreign_rounds: foreign,
        last_start: settled_starts.iter().copied().max(),
        names: HashMap::new(),
    };

    // 5. 给要显示的地址查昵称(只查榜上有名的, 结果缓存一周)
    let ranking = &board.ranking;
    let mut shown: Vec<String> = ranking.iter().take(top).map(|trader| trader.address.clone()).collect();
    if options.losers {
        shown.extend(ranking[ranking.len().saturating_sub(top)..].iter().map(|trader| trader.address.clone()));
    }
    shown.extend(addresses.iter().filter(|address| board.position_of(address).is_some()).cloned());
    if !options.no_names && !shown.is_empty() {
        let mut names = cache.get_names(&shown, now_ts)?;
        let mut seen = HashSet::new();
        let unknown: Vec<String> = shown
            .iter()
            .filter(|address| seen.insert(address.as_str()) && !names.contains_key(&address.to_lowercase()))
            .cloned()
            .collect();
        if !unknown.is_empty() && !options.offline {
            // 没有 API Key 时只显示地址
            if let Ok(api) = client.get() {
                let found = fetch_names(api, &unknown, workers);
                cache.save_names(&found, now_ts)?;
                names.extend(found.into_iter().map(|(address, name)| (address.to_lowercase(), name)));
            }
        }
        board.names = names;
    }
    // 导出完整排名(CSV, 或者 --json --all)时, 榜上其余的地址也填上本地缓存里已经有的昵称(看板上也是这样显示的);
    // 不为它们去接口查 —— 一次问几千个地址太多了
    let exporting_all = options.csv.is_some() || (options.json && options.all);
    if exporting_all && !options.no_names {
        let ranked: HashSet<String> = board.ranking.iter().map(|trader| trader.address.to_lowercase()).collect();
        for (address, name) in cache.all_names()? {
            let key = address.to_lowercase();
            if ranked.contains(&key) {
                board.names.entry(key).or_insert(name);
            }
        }
    }

    if let Some(path) = &options.csv {
        std::fs::write(path, board_csv(&board))
            .map_err(|err| Error::usage(format!("写不了文件 {}: {err}", path.display())))?;
        log(&format!("完整排名已写入 {}", path.display()));
    }
    let text = if options.json {
        dumps(&board_to_dict(&board, if options.all { None } else { Some(top) }), Json::PRETTY)
    } else {
        render_board(&board, &zone, top, options.losers, &addresses)
    };
    writeln!(out, "{text}").map_err(|err| Error::usage(format!("输出写不出去: {err}")))
}

#[cfg(test)]
#[path = "rank_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "rank_golden.rs"]
mod golden;
