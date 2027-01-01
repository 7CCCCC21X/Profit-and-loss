//! 策略实验室: 订单簿录制和策略分析。
//!
//! 活是 `predict book` 那几个命令干的。看板在自己的进程里调它们: 把页面的请求转成命令的选项
//! (先按白名单检查过写法, 再交给命令行那一套解析), 并且看着后台的录制 —— 它意外停了就过一会儿重新开始。
//! API Key 只在内存里交给录制, 不出现在任何命令行上。

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde_json::{json, Value};

use crate::bookcli::{self, BookCommand, JsonError, RecordEnd};
use crate::cli::{self, Common};
use crate::{py, record, util};

use super::{locked, parse_hours, parse_iso_day, Fail, Log, Out, Params, Signal};

/// 一次分析 / 回测最多算多久
pub const BOOK_TIMEOUT: f64 = 60.0;
/// 同时最多算几个
pub const BOOK_JOBS: usize = 2;
/// 都在忙时, 新来的请求最多排多久
pub const BOOK_BUSY_WAIT: f64 = 20.0;
/// 一次最多分析多少天
pub const BOOK_MAX_DAYS: i64 = 31;
/// 页面上一次批量回测最多比较多少组参数
pub const BOOK_MAX_GRID: u64 = 600;
/// 录制意外停下后, 过多少秒重新开始(一次比一次久)
pub const BOOK_RESTART: [u32; 3] = [5, 15, 60];
/// 留着录制最近的多少行输出给页面看
pub const BOOK_LOG_LINES: usize = 30;
/// 看板退出时, 最多等录制几秒让它自己收尾
pub const BOOK_STOP_WAIT: f64 = 8.0;
/// 已经有别的录制程序在录同一份数据时, 每隔多少秒再看一次(对方停了就接手)
pub const BOOK_BUSY_RETRY: u32 = 60;
/// 录了多少数据这件事, 隔多久重新查一次
const STORE_FRESH: f64 = 1.5;

/// 一次录制: 一直录到第一个参数被置位为止, 日志一行行交给第二个参数。测试里换成假的。
pub type Session = Box<dyn Fn(Arc<AtomicBool>, record::Logger) -> Result<RecordEnd, String> + Send + Sync>;

#[derive(Default)]
struct State {
    /// 录制是不是正在进行
    running: bool,
    /// 上一次录制是怎么结束的(相当于命令行上的退出码)
    last_exit: Option<i64>,
    lines: VecDeque<String>,
    /// (查的时间, 录了多少数据, 查不了的原因)
    store: Option<(Instant, Option<Value>, Option<String>)>,
}

pub struct Lab {
    common: Common,
    tz: TimeZone,
    /// 是不是由看板负责在后台录
    pub record: bool,
    log: Log,
    session: Session,
    /// 各种等待的时间乘上这个数(测试里调小, 不用真等那么久)
    pub pace: f64,
    /// 正在算的费时分析有几个
    busy: Mutex<usize>,
    freed: Condvar,
    state: Mutex<State>,
    signal: Signal,
    /// 让正在进行的录制停下
    halt: Arc<AtomicBool>,
    /// 看着录制的那个线程退出时, 这一头会知道
    done: Mutex<Option<mpsc::Receiver<()>>>,
}

/// 占着一个"费时分析"的名额, 用完自动让出来。
pub(super) struct Slot<'a>(&'a Lab);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut busy = locked(&self.0.busy);
        *busy = busy.saturating_sub(1);
        drop(busy);
        self.0.freed.notify_one();
    }
}

impl Lab {
    /// `common`: 数据目录、系列、时区、接口地址和 API Key(后两样只有录制用得上)。
    /// `record`: 要不要由看板在后台录。
    pub fn new(common: Common, record: bool, log: Log) -> Lab {
        let session: Session = {
            let common = common.clone();
            Box::new(move |stop, log| match cli::parse_book("record", &[])? {
                BookCommand::Record(args) => bookcli::record_until(&common, &args, stop, log, true),
                _ => Err("录制命令解析不出来".into()),
            })
        };
        Lab::with_session(common, record, log, session)
    }

    pub fn with_session(common: Common, record: bool, log: Log, session: Session) -> Lab {
        let tz = util::parse_tz(&common.tz).unwrap_or(TimeZone::UTC);
        Lab {
            common,
            tz,
            record,
            log,
            session,
            pace: 1.0,
            busy: Mutex::new(0),
            freed: Condvar::new(),
            state: Mutex::default(),
            signal: Signal::new(),
            halt: Arc::new(AtomicBool::new(false)),
            done: Mutex::new(None),
        }
    }

    /// 录下来的订单簿存在哪个文件里。
    pub fn store_path(&self) -> std::path::PathBuf {
        self.common.db_path()
    }

    // -- 只读的命令 ----------------------------------------------------------- //
    /// 占一个"费时分析"的名额; 都占着就等一会儿, 等不到就算了。
    pub(super) fn slot(&self) -> Out<Slot<'_>> {
        let deadline = Instant::now() + Duration::from_secs_f64((BOOK_BUSY_WAIT * self.pace).max(0.0));
        let mut busy = locked(&self.busy);
        while *busy >= BOOK_JOBS {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Fail::bad("前面还有分析没算完, 请过一会儿再试"));
            }
            busy = self.freed.wait_timeout(busy, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        *busy += 1;
        Ok(Slot(self))
    }

    /// 跑一次 `predict book` 的只读命令, 返回它加 `--json` 时输出的那份 JSON。
    /// heavy: 费时的分析要排队, 同时只算几个。
    pub fn call(&self, command: &str, options: &[String], timeout: f64, heavy: bool) -> Out<Value> {
        let parsed = cli::parse_book(command, options).map_err(Fail::Bad)?;
        let _slot = if heavy { Some(self.slot()?) } else { None };
        let deadline = Instant::now() + Duration::from_secs_f64((timeout * self.pace).max(0.0));
        match bookcli::json_value(&self.common, &parsed, Some(deadline)) {
            Ok(value) => Ok(value),
            Err(JsonError::TimedOut) => Err(Fail::bad(format!("算了 {timeout:.0} 秒还没算完: 请缩短日期范围, 或者少给几组参数"))),
            Err(JsonError::Failed(message)) => Err(Fail::Bad(last_line(&message))),
        }
    }

    /// 录制在不在进行、已经录了多少。
    pub fn status(&self) -> Value {
        let (running, exit, lines, cached) = {
            let state = locked(&self.state);
            (state.running, state.last_exit, state.lines.iter().cloned().collect::<Vec<_>>(), state.store.clone())
        };
        let (store, error) = match cached {
            Some((stamp, store, error)) if stamp.elapsed().as_secs_f64() <= STORE_FRESH => (store, error),
            _ => {
                let (store, error) = match self.call("status", &[], 15.0, false) {
                    Ok(mut store) => {
                        // 服务器上的文件路径不必告诉页面
                        if let Some(fields) = store.as_object_mut() {
                            fields.shift_remove("path");
                        }
                        (Some(store), None)
                    }
                    Err(fail) => (None, Some(fail.to_string())),
                };
                locked(&self.state).store = Some((Instant::now(), store.clone(), error.clone()));
                (store, error)
            }
        };
        json!({
            "managed": self.record,   // 是不是由看板负责录
            "running": running,       // 看板这边的录制是不是正在进行
            "exit": exit,
            "log": lines,
            "store": store,
            "error": error,
        })
    }

    // -- 录制 ----------------------------------------------------------------- //
    pub fn start(self: &Arc<Self>) {
        if !self.record {
            return;
        }
        let mut done = locked(&self.done);
        if done.is_some() {
            return;
        }
        let (alive, gone) = mpsc::channel::<()>();
        let lab = self.clone();
        let started = super::spawn("book-recorder", move || {
            let _alive = alive;
            lab.supervise();
        });
        match started {
            Ok(_) => *done = Some(gone),
            Err(err) => self.say(&format!("启动不了录制: {err}")),
        }
    }

    /// 录一次, 返回它是怎么结束的(相当于命令行上的退出码)。
    fn record_once(self: &Arc<Self>) -> i64 {
        let logger: record::Logger = {
            let (lab, tz) = (self.clone(), self.tz.clone());
            Arc::new(move |message: &str| {
                for line in record::stamped(&tz, message).lines() {
                    lab.say(line.trim_end());
                }
            })
        };
        let halt = self.halt.clone();
        match catch_unwind(AssertUnwindSafe(|| (self.session)(halt, logger))) {
            Ok(Ok(end)) => i64::from(end.exit_code()),
            Ok(Err(message)) => {
                for line in format!("错误: {message}").lines() {
                    self.say(line.trim_end());
                }
                1
            }
            Err(_) => {
                self.say("录制出了意外, 中断了");
                101
            }
        }
    }

    /// 录制, 把它说的话转到看板的日志里; 它意外停了就过一会儿重新开始。
    fn supervise(self: &Arc<Self>) {
        let mut failures = 0usize;
        let mut yielding = false; // 已经有别的录制程序在录同一份数据, 这边先让着
        while !self.signal.stopped() {
            let began = Instant::now();
            locked(&self.state).running = true;
            let code = self.record_once();
            {
                let mut state = locked(&self.state);
                state.running = false;
                state.last_exit = Some(code);
            }
            if self.signal.pause(0.5 * self.pace) {
                return; // 是看板自己在退出: 不用重新开始
            }
            if code == i64::from(RecordEnd::Busy.exit_code()) {
                // 同一份数据只能有一个程序在录(两个一起写, 回放出来的订单簿会出错)。这不算出错: 等对方停了再接手
                if !yielding {
                    self.say(&format!("已经有另一个录制程序在录这份数据, 看板这边先不录; 每 {BOOK_BUSY_RETRY} 秒看一次, 它停了就接手"));
                }
                yielding = true;
                failures = 0;
                if self.signal.pause(f64::from(BOOK_BUSY_RETRY) * self.pace) {
                    return;
                }
                continue;
            }
            yielding = false;
            // 录了很久才停的, 不算连续失败
            failures = if began.elapsed().as_secs_f64() > 300.0 * self.pace { 1 } else { failures + 1 };
            let delay = BOOK_RESTART[failures.min(BOOK_RESTART.len()) - 1];
            self.say(&format!("录制程序退出了(代码 {code}), {delay} 秒后重新启动"));
            if self.signal.pause(f64::from(delay) * self.pace) {
                return;
            }
        }
    }

    fn say(&self, line: &str) {
        if line.is_empty() {
            return;
        }
        {
            let mut state = locked(&self.state);
            if state.lines.len() >= BOOK_LOG_LINES {
                state.lines.pop_front();
            }
            state.lines.push_back(line.to_string());
        }
        (self.log)(&format!("[录制] {line}"));
    }

    pub fn stop(&self) {
        self.signal.stop();
        self.halt.store(true, Ordering::SeqCst);
        if let Some(gone) = locked(&self.done).take() {
            // 让它把手上这一帧写完、正常收尾; 等不到也不能一直拖着不退出
            let _ = gone.recv_timeout(Duration::from_secs_f64((BOOK_STOP_WAIT * self.pace).max(0.0)));
        }
    }
}

/// 命令行上这句话会显示成"错误: ...": 页面上只要最后一行、不带前面那两个字。
fn last_line(message: &str) -> String {
    let shown = format!("错误: {message}");
    let last = shown.lines().map(py::strip).rfind(|line| !line.is_empty()).unwrap_or_default();
    last.strip_prefix("错误: ").unwrap_or(last).to_string()
}

// --------------------------------------------------------------------------- //
// 页面的请求 -> 命令的选项
// --------------------------------------------------------------------------- //
fn given<'a>(query: &'a Params, key: &str) -> &'a str {
    query.get(key).map(String::as_str).unwrap_or_default()
}

/// 页面选的日期范围 -> `--date` / `--days`; 选的是滚动近几个小时(`hours`)的话, 由 `recent` 换成起止时间 -> `--since` / `--until`。
fn book_window(query: &Params, today: Date, recent: impl Fn(i64) -> Out<(i64, i64)>) -> Out<Vec<String>> {
    if let Some(hours) = parse_hours(query)? {
        let (since, until) = recent(hours)?;
        return Ok(vec![format!("--since={since}"), format!("--until={until}")]);
    }
    let last = match given(query, "date") {
        "" => today,
        text => parse_iso_day(text)?,
    };
    let days = match given(query, "days") {
        "" => 1,
        text => py::parse_int(text).ok_or_else(|| Fail::bad("days 应当是天数"))?,
    };
    if !(1..=BOOK_MAX_DAYS).contains(&days) {
        return Err(Fail::bad(format!("一次最多分析 {BOOK_MAX_DAYS} 天")));
    }
    Ok(vec![format!("--date={last}"), format!("--days={days}")])
}

/// 一个参数允许的写法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// 一个数: 60 或 0.5
    Number,
    /// 最多 20 个数, 逗号隔开: 240,120,60
    Numbers,
    /// 同上, 但每一项也可以是 none(表示"不设")
    MaybeNumbers,
    /// 最多 6 个方向, 逗号隔开
    Sides,
    /// pnl 或 roi
    Sort,
    /// 最多这么多位的整数
    Digits(usize),
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_number(text: &str) -> bool {
    match text.split_once('.') {
        Some((whole, fraction)) => is_digits(whole) && is_digits(fraction),
        None => is_digits(text),
    }
}

fn is_list(text: &str, most: usize, item: impl Fn(&str) -> bool) -> bool {
    text.split(',').count() <= most && text.split(',').all(item)
}

const SIDES: [&str; 6] = ["favorite", "underdog", "up", "down", "momentum", "reversal"];

impl Shape {
    fn fits(self, text: &str) -> bool {
        match self {
            Shape::Number => is_number(text),
            Shape::Numbers => is_list(text, 20, is_number),
            Shape::MaybeNumbers => is_list(text, 20, |item| item == "none" || is_number(item)),
            Shape::Sides => is_list(text, 6, |item| SIDES.contains(&item)),
            Shape::Sort => matches!(text, "pnl" | "roi"),
            Shape::Digits(most) => is_digits(text) && text.len() <= most,
        }
    }
}

/// 页面传来的一个参数 -> 命令的一个选项。只放行写法完全符合预期的值; 没给就用命令自己的默认值。
fn book_option(query: &Params, key: &str, flag: &str, shape: Shape) -> Out<Vec<String>> {
    let value = py::strip(given(query, key)).to_lowercase();
    if value.is_empty() {
        return Ok(Vec::new());
    }
    if value.chars().count() > 120 || !shape.fits(&value) {
        return Err(Fail::bad(format!("参数 {key} 的写法不对")));
    }
    Ok(vec![format!("{flag}={value}")])
}

/// 可以给多个值(逗号隔开)来批量比较的参数: 页面参数名, 命令的选项, 写法
const BACKTEST_LISTS: [(&str, &str, Shape); 10] = [
    ("side", "--side", Shape::Sides),
    ("from", "--from", Shape::Numbers),
    ("to", "--to", Shape::Numbers),
    ("min", "--min-price", Shape::Numbers),
    ("max", "--max-price", Shape::Numbers),
    ("lookback", "--lookback", Shape::Numbers),
    ("move", "--min-move", Shape::Numbers),
    ("tp", "--take-profit", Shape::MaybeNumbers),
    ("sl", "--stop-loss", Shape::MaybeNumbers),
    ("exit", "--exit-at", Shape::MaybeNumbers),
];
/// 只能给一个值的
const BACKTEST_SINGLES: [(&str, &str, Shape); 7] = [
    ("spread", "--max-spread", Shape::Number),
    ("stake", "--stake", Shape::Number),
    ("latency", "--latency", Shape::Number),
    ("stale", "--max-stale", Shape::Number),
    ("sort", "--sort", Shape::Sort),
    ("top", "--top", Shape::Digits(3)),
    ("entries", "--min-entries", Shape::Digits(6)),
];

fn commas(text: &str) -> u64 {
    text.matches(',').count() as u64
}

fn backtest_options(query: &Params) -> Out<Vec<String>> {
    let mut options: Vec<String> = Vec::new();
    let mut combinations: u64 = 1;
    // 这两个参数只有追涨 / 抄底用得上: 有这两个方向时才把它们的候选值乘进去
    let mut lookbacks: u64 = 1;
    let mut uses_lookback = false;
    for (key, flag, shape) in BACKTEST_LISTS {
        let option = book_option(query, key, flag, shape)?;
        if let Some(option) = option.first() {
            // 数的、看的都是真正交给命令的那个值(已经去掉首尾空白、转成小写), 不是页面传来的原文:
            // 两处各看各的话, 写成 " momentum " 就能让这里少算、命令那边照样展开
            let value = option.split_once('=').map_or("", |(_, value)| value);
            let count = commas(value) + 1;
            match key {
                "lookback" | "move" => lookbacks = lookbacks.saturating_mul(count),
                _ => combinations = combinations.saturating_mul(count),
            }
            if key == "side" {
                uses_lookback = value.split(',').any(|side| matches!(side, "momentum" | "reversal"));
            }
        }
        options.extend(option);
    }
    if uses_lookback {
        combinations = combinations.saturating_mul(lookbacks);
    }
    if combinations > BOOK_MAX_GRID {
        return Err(Fail::bad(format!(
            "参数组合太多了({combinations} 组), 页面上一次最多比较 {BOOK_MAX_GRID} 组; 更多的请用命令行 predict book backtest"
        )));
    }
    for (key, flag, shape) in BACKTEST_SINGLES {
        options.extend(book_option(query, key, flag, shape)?);
    }
    Ok(options)
}

/// 策略页面的一个只读请求, 变成了 `predict book` 的哪个命令、带哪些选项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookRequest {
    pub command: &'static str,
    pub options: Vec<String>,
    /// 费时的分析: 要排队, 同时只算几个
    pub heavy: bool,
}

const WRONG_REPLAY: &str = "start 应当是这一轮开始的 Unix 秒, at 是开盘后的第几秒";

/// 页面的请求(接口名和查询参数) -> 命令和选项。写法不对的在这里就拒绝, 走不到命令那一步;
/// 不是策略页面的接口返回 `None`。`recent`: 这个市场滚动近几个小时的起止时间(见 `Engine::recent_window`)。
pub fn book_request(name: &str, query: &Params, today: Date, recent: impl Fn(i64) -> Out<(i64, i64)>) -> Out<Option<BookRequest>> {
    let (command, options, heavy) = match name {
        "recorded" => ("rounds", book_window(query, today, recent)?, false),
        "replay" => {
            let wrong = || Fail::bad(WRONG_REPLAY);
            let start = py::parse_int(given(query, "start")).ok_or_else(wrong)?;
            let at = match given(query, "at") {
                "" => None,
                text => Some(py::parse_int(text).ok_or_else(wrong)?),
            };
            if !(100_000_000..1i64 << 40).contains(&start) || at.is_some_and(|at| !(-3600..=86400).contains(&at)) {
                return Err(wrong());
            }
            let mut options = vec![format!("--round={start}")];
            options.extend(at.map(|at| format!("--at={at}")));
            options.extend(book_option(query, "stale", "--max-stale", Shape::Number)?);
            ("show", options, false)
        }
        "calibration" => {
            let mut options = book_window(query, today, recent)?;
            options.extend(book_option(query, "at", "--at", Shape::Numbers)?);
            // 和 predict book analyze 一样是 2 到 100(以前这里最多只认两位数, 100 反而不让用)
            let buckets = py::strip(given(query, "buckets"));
            if !buckets.is_empty() && !buckets.parse::<u32>().is_ok_and(|count| (2..=100).contains(&count)) {
                return Err(Fail::bad("参数 buckets 要在 2 到 100 之间"));
            }
            options.extend(book_option(query, "buckets", "--buckets", Shape::Digits(3))?);
            options.extend(book_option(query, "budgets", "--budgets", Shape::Numbers)?);
            options.extend(book_option(query, "stale", "--max-stale", Shape::Number)?);
            ("analyze", options, true)
        }
        "backtest" => {
            let mut options = book_window(query, today, recent)?;
            options.extend(backtest_options(query)?);
            ("backtest", options, true)
        }
        _ => return Ok(None),
    };
    Ok(Some(BookRequest { command, options, heavy }))
}
