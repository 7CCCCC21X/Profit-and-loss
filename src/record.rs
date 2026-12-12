//! 录制器: 盯着一个系列, 把每一轮的订单簿按固定间隔录下来, 收盘后记下结算结果。
//!
//! 每一轮由一个线程负责(开盘前慢慢录, 开盘后按设定的间隔录, 收盘后再录几秒),
//! 主循环负责发现接下来的轮次、查结算结果、清理过期数据。

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use jiff::tz::TimeZone;

use crate::api::{self, RoundInfo, Transport};
use crate::book::{encode_frame, Book};
use crate::space::{self, Space};
use crate::store::Store;
use crate::util::{format_time, human_bytes};

/// 每隔多少帧存一份完整的订单簿(其余是增量)。
const KEY_EVERY: u32 = 30;
/// 订单簿没变化时, 也至少每隔这么久记一帧, 表示"这段时间在录, 只是没变"。
const HEARTBEAT_MS: i64 = 2000;
/// 多久重新查一次接下来有哪些轮次。
const DISCOVERY_MS: i64 = 60_000;
/// 刚收盘的轮次, 多久查一次结算结果; 收盘超过两分钟还没结果的, 放慢。
const RESOLVE_FAST_MS: i64 = 2000;
const RESOLVE_SLOW_MS: i64 = 60_000;
/// 收盘一天以内还没有结果的, 每分钟都问; 更早的转到"慢慢补"(见 [`Recorder::chase_backlog`])。
const RESOLVE_RECENT_S: i64 = 86_400;
/// 收盘超过这么久还没有结果就不再追了。
const RESOLVE_GIVE_UP_S: i64 = 30 * 86_400;
/// 结果不在"最近结束的轮次"那一页里的, 要按轮次一个个单独去问: 一次最多问几轮、每个请求最多等多久、
/// 总共花了这么久就先停下(剩下的下一次接着问)。这些请求是在主循环里发的, 拖久了会耽误别的事。
const LOOKUPS_PER_PASS: usize = 5;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(6);
const LOOKUP_BUDGET_MS: i64 = 6000;
/// 收盘超过一天还没有结果的轮次(录制停了一天以上, 或者接口很久才给结果): 隔这么久问一轮。
/// 问到了结果就接着问下一轮; 没问到的话歇久一点再问 —— 可能是永远不会有结果的轮次, 不值得一直占着请求的额度。
const BACKLOG_MS: i64 = 60_000;
const BACKLOG_IDLE_MS: i64 = 600_000;
const PRUNE_MS: i64 = 3_600_000;
/// 清理过期的订单簿时一批清多少轮(一批是一个事务); 没清完的下一拍接着清。
const PRUNE_BATCH: usize = 12;
/// 一轮到点之前这么久就把它的线程开好(线程自己等到点再开始录): 接口慢的时候, 主循环会被一个请求卡住十几二十秒
/// (一拍里最多这么久, 见 [`Recorder::tick`]); 提前开好, 到点的那一刻就不依赖主循环了。
const LAUNCH_AHEAD_MS: i64 = 60_000;
/// 多久看一次磁盘空间; 空间紧张(还没到要停的地步)时, 多久在运行窗口里提醒一次。
const SPACE_MS: i64 = 10_000;
const SPACE_REMIND_MS: i64 = 6 * 3_600_000;
const META_TIMEOUT: Duration = Duration::from_secs(15);

/// 拿到库。别的线程拿着它的时候出了岔子(panic)的话, 锁会被标成"坏的"; 库本身(一个 SQLite 连接)并不会因此坏掉,
/// 没写完的事务会自己撤销 —— 所以照常接着用, 不让一个线程的意外把整个录制都带停。
fn locked(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub series: String,
    /// 开盘后每隔多久拿一次订单簿(毫秒)
    pub interval_ms: i64,
    /// 开盘前多久开始录(毫秒); 0 表示开盘才开始
    pub lead_ms: i64,
    /// 开盘前每隔多久拿一次(毫秒)
    pub lead_interval_ms: i64,
    /// 收盘后再录多久(毫秒)
    pub tail_ms: i64,
    /// 订单簿只保留最近多少天; 0 表示一直留着
    pub keep_days: u32,
    pub tz: TimeZone,
}

/// 时间从哪来、怎么等。测试里换成假的, 不用真的等。
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
    /// 等到指定时刻。被要求停止时提前返回 false。
    fn sleep_until(&self, deadline_ms: i64) -> bool;
    fn stopped(&self) -> bool;
}

pub struct SystemClock {
    pub stop: Arc<AtomicBool>,
}

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        crate::util::now_ms()
    }

    fn sleep_until(&self, deadline_ms: i64) -> bool {
        loop {
            if self.stopped() {
                return false;
            }
            let left = deadline_ms - self.now_ms();
            if left <= 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(left.min(100) as u64));
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

pub type Logger = Arc<dyn Fn(&str) + Send + Sync>;

/// 日志里的一行: 前面带上现在的时间。
pub fn stamped(tz: &TimeZone, message: &str) -> String {
    format!("[{}] {message}", format_time(crate::util::now_ms(), tz, "%m-%d %H:%M:%S"))
}

/// 带时间的日志, 写到标准错误。
pub fn stderr_logger(tz: TimeZone) -> Logger {
    Arc::new(move |message: &str| eprintln!("{}", stamped(&tz, message)))
}

/// 一轮录完之后的小结。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoundSummary {
    pub start: i64,
    /// 存了多少帧
    pub frames: u32,
    /// 成功拿到订单簿的次数
    pub polls: u32,
    /// 失败的次数
    pub failures: u32,
    /// 拿到的盘口比已经录到的还旧(来源时间倒退了)、没有存的次数
    pub late: u32,
    /// 磁盘空间不够、没有存的次数(拿到了盘口, 库不收)
    pub unsaved: u32,
    /// 市场不存在了(接口回 404)
    pub gone: bool,
}

fn seconds(ms: i64) -> String {
    let value = ms as f64 / 1000.0;
    if value >= 10.0 || value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// 录一轮: 从开盘前 `lead_ms`(已经过了的话从现在)起, 录到收盘后 `tail_ms`。
pub fn record_round(
    transport: &dyn Transport,
    store: &Mutex<Store>,
    clock: &dyn Clock,
    settings: &Settings,
    round: &RoundInfo,
    log: &Logger,
) -> RoundSummary {
    let start_ms = round.start * 1000;
    let stop_ms = round.end * 1000 + settings.tail_ms;
    let timeout = Duration::from_millis((settings.interval_ms * 3).clamp(2000, 5000) as u64);
    let label = format_time(start_ms, &settings.tz, "%H:%M");
    let mut summary = RoundSummary { start: round.start, ..RoundSummary::default() };

    // 存进库里的最后一帧对应的订单簿; 增量帧以它为基准
    let mut stored: Option<Book> = None;
    let mut since_key = 0u32;
    let mut last_stored_ms = i64::MIN / 2;
    let mut last_recv_ms = i64::MIN / 2;
    // 见过的最新的来源时间(交易所标的"盘口最后更新的时间")
    let mut newest_upd_ms = 0i64;
    let mut failing = false;
    // 存不上(磁盘出了问题)的时候只说第一次, 存得上了再说一声: 不然每秒一行
    let mut unsavable = false;
    // slot 是时间格子上该拿订单簿的时刻; 被限流时会晚一些才真的去拿, 但格子不跟着挪。
    // 线程是提前开好的(见 LAUNCH_AHEAD_MS): 还没到该开始录的时刻就先等着
    let mut slot = clock.now_ms().max(start_ms - settings.lead_ms);
    let mut wait_until = i64::MIN;
    loop {
        if !clock.sleep_until(slot.max(wait_until)) || clock.now_ms() >= stop_ms {
            break;
        }
        wait_until = i64::MIN;
        match api::fetch_book(transport, round.market_id, round.precision, timeout) {
            Ok(reply) => {
                let recv_ms = clock.now_ms().max(last_recv_ms + 1);
                summary.polls += 1;
                if failing {
                    failing = false;
                    log(&format!("{label} 轮的订单簿恢复正常"));
                }
                // 来源时间比已经见过的还早: 这是一份迟到的旧盘口(接口后面不止一台机器, 其中一台慢了)。
                // 不存 —— 存了的话, 录下来的盘口会在这一帧"倒着走"。没带来源时间的没法比, 照常存
                let late = reply.updated_ms > 0 && reply.updated_ms < newest_upd_ms;
                if late {
                    summary.late += 1;
                }
                newest_upd_ms = newest_upd_ms.max(reply.updated_ms);
                let key = stored.is_none() || since_key >= KEY_EVERY;
                let changed = stored.as_ref() != Some(&reply.book);
                if !late && (key || changed || recv_ms - last_stored_ms >= HEARTBEAT_MS) {
                    let data = encode_frame(if key { None } else { stored.as_ref() }, &reply.book);
                    let saved = locked(store).add_frame(round.market_id, recv_ms, reply.updated_ms, &data);
                    match saved {
                        Ok(true) => {
                            if unsavable {
                                unsavable = false;
                                log(&format!("{label} 轮的订单簿又存得上了"));
                            }
                            summary.frames += 1;
                            since_key = if key { 1 } else { since_key + 1 };
                            last_stored_ms = recv_ms;
                            last_recv_ms = recv_ms;
                            stored = Some(reply.book);
                        }
                        Ok(false) => {
                            // 磁盘空间不够, 库先不收新的帧(主循环会在运行窗口里说明, 这里不用每一帧都说)
                            summary.unsaved += 1;
                            stored = None; // 恢复以后存的第一帧必须是完整的
                        }
                        Err(err) => {
                            summary.failures += 1;
                            stored = None; // 这一帧没存上, 下一帧必须是完整的
                            if !unsavable {
                                unsavable = true;
                                log(&format!("{label} 轮有一帧没存上(每一帧都会再试; 一直存不上的话不重复说): {err}"));
                            }
                        }
                    }
                }
                if reply.remaining.is_some_and(|remaining| remaining <= 2) {
                    // 额度快用完了(同一个 Key 可能还有别的程序在用), 等到下一个限流窗口
                    wait_until = recv_ms + (reply.reset.unwrap_or(1.0).min(65.0) * 1000.0) as i64 + 500;
                }
            }
            Err(err) => {
                summary.failures += 1;
                if err.status == 404 {
                    summary.gone = true;
                    log(&format!("{label} 轮的市场不存在了, 停止录制这一轮"));
                    break;
                }
                if !failing {
                    failing = true;
                    log(&format!("{label} 轮拿订单簿失败(会继续重试): {err}"));
                }
                let now = clock.now_ms();
                wait_until = match err.status {
                    429 => now + (err.reset.unwrap_or(1.0).min(65.0) * 1000.0) as i64 + 500,
                    401 | 403 => now + 30_000,
                    _ => i64::MIN,
                };
            }
        }
        // 下一次: 落在固定的时间格子上, 错过的格子直接跳过
        let now = clock.now_ms();
        slot = if slot < start_ms {
            let step = settings.lead_interval_ms.max(1);
            let next = slot + ((now - slot).max(0) / step + 1) * step;
            next.min(start_ms) // 开盘那一刻一定拿一次
        } else {
            // 开盘后的格子从开盘那一刻算起
            let step = settings.interval_ms.max(1);
            start_ms + ((now - start_ms).max(0) / step + 1) * step
        };
    }
    summary
}

/// 启动一轮的录制。Ok(None) 表示不占线程(测试用); Err 是线程开不起来的原因(系统的线程数到了上限、内存不够)。
pub type Launcher = Box<dyn FnMut(RoundInfo) -> Result<Option<JoinHandle<RoundSummary>>, String> + Send>;

pub struct Recorder {
    transport: Arc<dyn Transport>,
    store: Arc<Mutex<Store>>,
    clock: Arc<dyn Clock>,
    settings: Arc<Settings>,
    log: Logger,
    launch: Launcher,
    /// 系列的每轮时长(秒)
    interval: i64,
    /// 已经知道的、还没录完的轮次, 按开始时间
    known: BTreeMap<i64, RoundInfo>,
    launched: HashSet<i64>,
    /// 线程没开起来、已经说过一次的轮次(每一拍都会再试, 但不重复说)
    launch_failed: HashSet<i64>,
    running: Vec<(RoundInfo, JoinHandle<RoundSummary>)>,
    next_discovery_ms: i64,
    next_resolve_ms: i64,
    next_backlog_ms: i64,
    next_prune_ms: i64,
    discovery_failing: bool,
    resolve_failing: bool,
    /// 按轮次单独问结果时, 上一次问到了哪一轮(下一次从它后面接着问, 轮着来)
    lookup_cursor: i64,
    backlog_cursor: i64,
    /// 这一次清理到现在为止清了多少帧(分批清, 清完了一起说)
    pruned_frames: usize,
    /// 库眼下的空间怎么看(测试里换成假的)
    space: SpaceProbe,
    next_space_ms: i64,
    next_space_reminder_ms: i64,
}

/// 看库眼下还有多少空间。
pub type SpaceProbe = Box<dyn FnMut(&Store) -> Option<Space> + Send>;

/// 录制器没法继续(比如 API Key 不对)。
#[derive(Debug, PartialEq)]
pub struct Fatal(pub String);

impl std::fmt::Display for Fatal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Recorder {
    pub fn new(
        transport: Arc<dyn Transport>,
        store: Arc<Mutex<Store>>,
        clock: Arc<dyn Clock>,
        settings: Settings,
        log: Logger,
        launch: Option<Launcher>,
    ) -> Recorder {
        let settings = Arc::new(settings);
        let launch = launch.unwrap_or_else(|| {
            let (transport, store, clock, settings, log) =
                (transport.clone(), store.clone(), clock.clone(), settings.clone(), log.clone());
            Box::new(move |round: RoundInfo| {
                let (transport, store, clock, settings, log) =
                    (transport.clone(), store.clone(), clock.clone(), settings.clone(), log.clone());
                std::thread::Builder::new()
                    .name(format!("round-{}", round.start))
                    .spawn(move || record_round(transport.as_ref(), &store, clock.as_ref(), &settings, &round, &log))
                    .map(Some)
                    .map_err(|err| err.to_string())
            })
        });
        Recorder {
            transport,
            store,
            clock,
            settings,
            log,
            launch,
            interval: 0,
            known: BTreeMap::new(),
            launched: HashSet::new(),
            launch_failed: HashSet::new(),
            running: Vec::new(),
            next_discovery_ms: i64::MIN,
            next_resolve_ms: i64::MIN,
            next_backlog_ms: i64::MIN,
            next_prune_ms: i64::MIN,
            discovery_failing: false,
            resolve_failing: false,
            lookup_cursor: i64::MIN,
            backlog_cursor: i64::MIN,
            pruned_frames: 0,
            space: Box::new(|store: &Store| store.space()),
            next_space_ms: i64::MIN,
            next_space_reminder_ms: i64::MIN,
        }
    }

    /// 换一个看空间的办法(测试用)。
    #[cfg(test)]
    pub fn with_space(mut self, probe: SpaceProbe) -> Recorder {
        self.space = probe;
        self
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        locked(&self.store)
    }

    fn say(&self, message: &str) {
        (self.log)(message);
    }

    fn round_label(&self, start: i64) -> String {
        format_time(start * 1000, &self.settings.tz, "%H:%M")
    }

    /// 启动时先问清楚这个系列每轮多长。Key 不对、系列不存在这类错误直接报出来, 网络问题则一直重试。
    pub fn prepare(&mut self) -> Result<(), Fatal> {
        let mut told = false;
        loop {
            match api::fetch_interval(self.transport.as_ref(), &self.settings.series, META_TIMEOUT) {
                Ok(interval) => {
                    self.interval = interval;
                    break;
                }
                Err(err) if err.is_transient() => {
                    if !told {
                        told = true;
                        self.say(&format!("暂时连不上接口(会一直重试): {err}"));
                    }
                    if !self.clock.sleep_until(self.clock.now_ms() + 5000) {
                        return Err(Fatal("已停止".into()));
                    }
                }
                Err(err) if err.status == 404 => {
                    return Err(Fatal(format!("没有 {} 这个系列: {err}", self.settings.series)));
                }
                Err(err) => return Err(Fatal(err.to_string())),
            }
        }
        let now_s = self.clock.now_ms() / 1000;
        let tidied = self.store().finish_stale_rounds(&self.settings.series, now_s - 60);
        if let Err(err) = tidied {
            self.say(&format!("整理上次留下的数据时出错: {err}"));
        }
        Ok(())
    }

    /// 查接下来的轮次, 记进库里。
    fn discover(&mut self, now_ms: i64) {
        let series = self.settings.series.clone();
        let mut found = match api::fetch_upcoming(self.transport.as_ref(), &series, self.interval, 4, META_TIMEOUT) {
            Ok(rounds) => rounds,
            Err(err) => {
                if !self.discovery_failing {
                    self.discovery_failing = true;
                    self.say(&format!("查不到接下来的轮次(会继续重试): {err}"));
                }
                self.next_discovery_ms = now_ms + if matches!(err.status, 401 | 403) { 30_000 } else { 5000 };
                return;
            }
        };
        // 列表里没有正在进行的那一轮时, 按时间格子直接去问
        let now_s = now_ms / 1000;
        if self.interval > 0 && !found.iter().any(|round| round.start <= now_s && now_s < round.end) {
            let start = now_s - now_s.rem_euclid(self.interval);
            let slug = crate::clock::round_slug(&series, start);
            if let Ok(Some(round)) = api::fetch_round(self.transport.as_ref(), &slug, self.interval, LOOKUP_TIMEOUT) {
                found.push(round);
            }
        }
        if self.discovery_failing {
            self.discovery_failing = false;
            self.say("又能查到轮次了");
        }
        self.next_discovery_ms = now_ms + DISCOVERY_MS;
        let store = locked(&self.store);
        for round in found {
            if round.end * 1000 + self.settings.tail_ms <= now_ms {
                continue;
            }
            if let Err(err) = store.save_round(&series, &round) {
                (self.log)(&format!("记不下 {} 轮: {err}", format_time(round.start * 1000, &self.settings.tz, "%H:%M")));
                continue;
            }
            self.known.insert(round.start, round);
        }
    }

    /// 快到点的轮次把线程开好(线程自己等到点再开始录); 录完的做小结。
    fn launch_and_reap(&mut self, now_ms: i64) {
        let due: Vec<RoundInfo> = self
            .known
            .values()
            .filter(|round| {
                now_ms >= round.start * 1000 - self.settings.lead_ms - LAUNCH_AHEAD_MS
                    && now_ms < round.end * 1000 + self.settings.tail_ms
                    && !self.launched.contains(&round.start)
            })
            .cloned()
            .collect();
        for round in due {
            match (self.launch)(round.clone()) {
                Ok(handle) => {
                    self.launched.insert(round.start);
                    // 这一轮以前录过一段(录到一半重启了)的话, 上面记着那一次的统计: 清掉, 表示还在录
                    let reopened = self.store().reopen_round(&self.settings.series, round.start);
                    if let Err(err) = reopened {
                        self.say(&format!("{} 轮的统计没清掉: {err}", self.round_label(round.start)));
                    }
                    if self.launch_failed.remove(&round.start) {
                        self.say(&format!("{} 轮的录制线程开起来了", self.round_label(round.start)));
                    }
                    if let Some(handle) = handle {
                        self.running.push((round, handle));
                    }
                }
                // 这一拍没开起来: 不记成"已经开始", 下一拍(四分之一秒后)再试; 同一轮只说一次
                Err(reason) => {
                    if self.launch_failed.insert(round.start) {
                        self.say(&format!("{} 轮的录制线程开不起来(会一直重试): {reason}", self.round_label(round.start)));
                    }
                }
            }
        }
        let tail_ms = self.settings.tail_ms;
        self.known.retain(|_, round| round.end * 1000 + tail_ms > now_ms);
        self.launched.retain(|start| self.known.contains_key(start));
        self.launch_failed.retain(|start| self.known.contains_key(start));

        let mut still = Vec::new();
        for (round, handle) in std::mem::take(&mut self.running) {
            if handle.is_finished() {
                self.reap(&round, handle);
            } else {
                still.push((round, handle));
            }
        }
        self.running = still;
    }

    fn reap(&self, round: &RoundInfo, handle: JoinHandle<RoundSummary>) {
        let label = self.round_label(round.start);
        let Ok(summary) = handle.join() else {
            self.say(&format!("{label} 轮的录制线程异常退出了"));
            return;
        };
        let store = self.store();
        if let Err(err) = store.finish_round(&self.settings.series, round.start) {
            self.say(&format!("{label} 轮的统计没记上: {err}"));
        }
        let saved = store.round(&self.settings.series, round.start).ok().flatten();
        drop(store);
        let gap = saved.as_ref().and_then(|saved| saved.gap_ms).unwrap_or(0);
        let mut line = format!("{label} 轮录完: {} 帧, 最长缺口 {} 秒", summary.frames, seconds(gap));
        if summary.failures > 0 {
            line.push_str(&format!(", 失败 {} 次", summary.failures));
        }
        if summary.late > 0 {
            line.push_str(&format!(", 有 {} 次拿到的是比已经录到的还旧的盘口(没有存)", summary.late));
        }
        if summary.unsaved > 0 {
            line.push_str(&format!(", 有 {} 次拿到的盘口因为磁盘空间不够没有存", summary.unsaved));
        }
        if let Some(result) = saved.as_ref().and_then(|saved| saved.result) {
            line.push_str(&format!(", 结果 {}", result.label()));
        }
        self.say(&line);
    }

    /// 给已经收盘的轮次查结算结果(收盘一天以内的; 更早的见 [`Recorder::chase_backlog`])。
    fn resolve(&mut self, now_ms: i64) {
        let series = self.settings.series.clone();
        let now_s = now_ms / 1000;
        let unresolved = self.store().unresolved(&series, now_s - RESOLVE_RECENT_S, now_s);
        let pending = match unresolved {
            Ok(pending) => pending,
            Err(err) => {
                self.say(&format!("读不了待结算的轮次: {err}"));
                self.next_resolve_ms = now_ms + RESOLVE_SLOW_MS;
                return;
            }
        };
        if pending.is_empty() {
            self.next_resolve_ms = now_ms + 1000;
            return;
        }
        // 刚收盘的那几秒结果还没出来, 不用急着问
        let newest_end_ms = pending.iter().map(|round| round.end).max().unwrap_or(0) * 1000;
        if pending.len() == 1 && now_ms < newest_end_ms + RESOLVE_FAST_MS {
            self.next_resolve_ms = newest_end_ms + RESOLVE_FAST_MS;
            return;
        }
        let count = (pending.len() + 2).clamp(3, 100);
        let ended = match api::fetch_ended(self.transport.as_ref(), &series, self.interval, count, META_TIMEOUT) {
            Ok(ended) => ended,
            Err(err) => {
                if !self.resolve_failing {
                    self.resolve_failing = true;
                    self.say(&format!("查不到结算结果(会继续重试): {err}"));
                }
                self.next_resolve_ms = now_ms + 5000;
                return;
            }
        };
        self.resolve_failing = false;
        // 还没有结果的轮次的收盘时间
        let mut left = Vec::new();
        // 不在这一页里的(比这一页更早, 或者列表里就是没有它): 要按轮次单独去问
        let mut absent = Vec::new();
        for round in &pending {
            match ended.iter().find(|info| info.start == round.start) {
                Some(info) if info.result.is_some() => self.record_result(info),
                Some(_) => left.push(round.end),
                None => absent.push((round.start, round.end)),
            }
        }
        // 单独问的这些: 一次只问几轮、只花几秒, 从上次问到的那一轮后面接着问。
        // 以前是每次都从最早的问起、凑满 5 轮没结果就不问了: 有 5 轮一直没结果的话, 排在它们后面的永远轮不到
        let from = absent.partition_point(|(start, _)| *start <= self.lookup_cursor);
        absent.rotate_left(from);
        for (index, (start, end)) in absent.iter().enumerate() {
            let fresh = if index < LOOKUPS_PER_PASS && self.unhurried(now_ms) {
                self.lookup_cursor = *start;
                self.lookup(&series, *start)
            } else {
                None
            };
            match fresh {
                Some(info) => self.record_result(&info),
                None => left.push(*end),
            }
        }
        // 问的过程中时间在走(测试里的钟也是): 下一次从"现在"算起
        let now_ms = self.clock.now_ms().max(now_ms);
        self.next_resolve_ms = match left.iter().max() {
            None => now_ms + 1000,
            Some(end) if now_s - end < 120 => now_ms + RESOLVE_FAST_MS,
            Some(_) => now_ms + RESOLVE_SLOW_MS,
        };
    }

    /// 按轮次单独问一轮: 有结果了才算数。
    fn lookup(&self, series: &str, start: i64) -> Option<RoundInfo> {
        let slug = crate::clock::round_slug(series, start);
        let found = api::fetch_round(self.transport.as_ref(), &slug, self.interval, LOOKUP_TIMEOUT);
        found.ok().flatten().filter(|info| info.start == start && info.result.is_some())
    }

    /// 收盘超过一天还没有结果的轮次, 慢慢补: 一次只问一轮, 轮着来。
    ///
    /// 这样的轮次是录制停了一天以上(停之前正在录、马上要录的那几轮)、或者接口过了很久才给结果留下的。以前超过一天就再也
    /// 不问了, 它们在回测里永远是"没有结果"。订单簿已经清掉的轮次不补(没有可分析的数据了)。
    fn chase_backlog(&mut self, now_ms: i64) {
        self.next_backlog_ms = now_ms + BACKLOG_IDLE_MS;
        let series = self.settings.series.clone();
        let now_s = now_ms / 1000;
        let waiting = self.store().backlog(&series, now_s - RESOLVE_GIVE_UP_S, now_s - RESOLVE_RECENT_S);
        let starts = match waiting {
            Ok(starts) => starts,
            Err(err) => {
                self.say(&format!("读不了待结算的轮次: {err}"));
                return;
            }
        };
        let Some(start) = starts.iter().find(|start| **start > self.backlog_cursor).or(starts.first()).copied() else {
            return;
        };
        self.backlog_cursor = start;
        if let Some(info) = self.lookup(&series, start) {
            self.record_result(&info);
            // 问到了: 还有别的在等的话, 一分钟后接着问下一轮
            if starts.len() > 1 {
                self.next_backlog_ms = self.clock.now_ms().max(now_ms) + BACKLOG_MS;
            }
        }
    }

    fn record_result(&self, info: &RoundInfo) {
        let label = self.round_label(info.start);
        let saved = self.store().save_round(&self.settings.series, info);
        if let Err(err) = saved {
            self.say(&format!("{label} 轮的结果没记上: {err}"));
            return;
        }
        let result = info.result.map(|result| result.label()).unwrap_or("?");
        match (info.start_price, info.end_price) {
            (Some(from), Some(to)) => self.say(&format!("{label} 轮结果: {result} ({from:.2} → {to:.2})")),
            _ => self.say(&format!("{label} 轮结果: {result}")),
        }
    }

    /// 清理过期的订单簿: 一拍清一批, 清完了下一个小时再看。
    fn prune(&mut self, now_ms: i64) {
        self.next_prune_ms = now_ms + PRUNE_MS;
        if self.settings.keep_days == 0 {
            return;
        }
        let before = now_ms / 1000 - self.settings.keep_days as i64 * 86_400;
        let pruned = self.store().prune_frames(&self.settings.series, before, PRUNE_BATCH);
        match pruned {
            Ok(batch) => {
                self.pruned_frames += batch.frames;
                if batch.more {
                    self.next_prune_ms = now_ms; // 还有: 下一拍接着清
                    return;
                }
                if self.pruned_frames > 0 {
                    self.say(&format!("清理了 {} 天以前的订单簿: {} 帧", self.settings.keep_days, self.pruned_frames));
                }
            }
            Err(err) => self.say(&format!("清理旧数据出错: {err}")),
        }
        self.pruned_frames = 0;
    }

    /// 主循环的一步。
    ///
    /// 查轮次、查结果都是在这里直接发请求、等回答的; 接口慢的时候, 一拍里最多做其中一样(前面一样已经花掉好几秒的话,
    /// 后面的留到下一拍), 中间回来看一眼有没有该开线程的轮次。这样一拍最长也就是一个请求等到超时的时间。
    pub fn tick(&mut self) {
        let now_ms = self.clock.now_ms();
        if now_ms >= self.next_space_ms {
            self.watch_space(now_ms);
        }
        if now_ms >= self.next_discovery_ms {
            self.discover(now_ms);
        }
        self.launch_and_reap(now_ms);
        if now_ms >= self.next_resolve_ms && self.unhurried(now_ms) {
            self.resolve(now_ms);
        }
        if now_ms >= self.next_backlog_ms && self.unhurried(now_ms) {
            self.chase_backlog(now_ms);
        }
        if now_ms >= self.next_prune_ms {
            self.prune(now_ms);
        }
    }

    /// 看一眼磁盘空间: 快见底了就让库先不收新的帧, 有空间了再放开; 只是紧张的话隔一阵提醒一次。
    fn watch_space(&mut self, now_ms: i64) {
        self.next_space_ms = now_ms + SPACE_MS;
        let (space, was, held) = {
            let store = locked(&self.store);
            let space = (self.space)(&store);
            let was = store.holding();
            let held = space::hold(was, space);
            store.hold_frames(held);
            (space, was, held)
        };
        let Some(space) = space else {
            return;
        };
        let advice = if self.settings.keep_days == 0 {
            "可以设 PREDICT_BOOK_KEEP_DAYS(只保留最近几天的订单簿), 或者换一块大一点的盘"
        } else {
            "可以把 PREDICT_BOOK_KEEP_DAYS(保留天数)调小, 或者换一块大一点的盘"
        };
        if held && !was {
            self.say(&format!(
                "[注意] 磁盘能写的空间只剩 {} 了: 先不存新的订单簿(每一轮的结算结果照常记), 腾出空间以后自动接着存。{advice}",
                human_bytes(space.room())
            ));
        } else if was && !held {
            self.say(&format!("磁盘有空间了(能写 {}), 接着存订单簿", human_bytes(space.room())));
        } else if !held && space.low() && now_ms >= self.next_space_reminder_ms {
            self.next_space_reminder_ms = now_ms + SPACE_REMIND_MS;
            self.say(&format!(
                "[注意] 磁盘快满了: 订单簿还能写 {}(整块盘 {})。{advice}",
                human_bytes(space.room()),
                human_bytes(space.total)
            ));
        }
    }

    /// 这一拍(从 `began_ms` 开始)到现在还没花掉多少时间。
    fn unhurried(&self, began_ms: i64) -> bool {
        self.clock.now_ms() - began_ms < LOOKUP_BUDGET_MS
    }

    /// 一直录, 直到被要求停止。
    pub fn run(&mut self) -> Result<(), Fatal> {
        self.prepare()?;
        loop {
            self.tick();
            if !self.clock.sleep_until(self.clock.now_ms() + 250) {
                break;
            }
        }
        // 等各轮的线程收尾, 把已经录到的部分做好统计
        for (round, handle) in std::mem::take(&mut self.running) {
            self.reap(&round, handle);
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn launched(&self) -> Vec<i64> {
        let mut starts: Vec<i64> = self.launched.iter().copied().collect();
        starts.sort();
        starts
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::api::{ApiError, Reply, RoundResult};
    use crate::store::tests::{info, TempDir};
    use serde_json::{json, Value};
    use std::sync::atomic::AtomicI64;

    /// 假的钟: 等待就是把时间拨过去。
    pub struct FakeClock {
        pub now: AtomicI64,
        pub stop_at: AtomicI64,
    }

    impl FakeClock {
        pub fn at(ms: i64) -> Arc<FakeClock> {
            Arc::new(FakeClock { now: AtomicI64::new(ms), stop_at: AtomicI64::new(i64::MAX) })
        }

        pub fn advance(&self, ms: i64) {
            self.now.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }

        fn sleep_until(&self, deadline_ms: i64) -> bool {
            if self.stopped() {
                return false;
            }
            let stop_at = self.stop_at.load(Ordering::SeqCst);
            if deadline_ms >= stop_at {
                self.now.fetch_max(stop_at, Ordering::SeqCst);
                return false;
            }
            self.now.fetch_max(deadline_ms, Ordering::SeqCst);
            true
        }

        fn stopped(&self) -> bool {
            self.now_ms() >= self.stop_at.load(Ordering::SeqCst)
        }
    }

    type Handler = Box<dyn Fn(&str, i64) -> Result<Reply, ApiError> + Send + Sync>;

    /// 假的接口: 每个请求花 `latency` 毫秒(拨钟), 回答由闭包决定。
    pub struct FakeApi {
        pub clock: Arc<FakeClock>,
        pub latency: i64,
        pub handler: Handler,
        pub calls: Mutex<Vec<(i64, String)>>,
    }

    impl FakeApi {
        pub fn new(clock: Arc<FakeClock>, latency: i64, handler: Handler) -> Arc<FakeApi> {
            Arc::new(FakeApi { clock, latency, handler, calls: Mutex::new(Vec::new()) })
        }

        pub fn calls_to(&self, needle: &str) -> Vec<i64> {
            self.calls.lock().unwrap().iter().filter(|(_, path)| path.contains(needle)).map(|(at, _)| *at).collect()
        }
    }

    impl Transport for FakeApi {
        fn get(&self, path: &str, _timeout: Duration) -> Result<Reply, ApiError> {
            let sent = self.clock.now_ms();
            self.calls.lock().unwrap().push((sent, path.to_string()));
            self.clock.advance(self.latency);
            (self.handler)(path, sent)
        }
    }

    pub fn ok(body: Value) -> Result<Reply, ApiError> {
        Ok(Reply { body, remaining: Some(1000), reset: Some(30.0) })
    }

    pub fn book_body(bid: u16, ask: u16, size: f64, updated_ms: i64) -> Value {
        json!({"success": true, "data": {
            "updateTimestampMs": updated_ms,
            "bids": [[bid as f64 / 100.0, size], [(bid - 1) as f64 / 100.0, 50]],
            "asks": [[ask as f64 / 100.0, size], [(ask + 1) as f64 / 100.0, 70]],
        }})
    }

    pub fn settings() -> Settings {
        Settings {
            series: "btc-updown-5m".into(),
            interval_ms: 1000,
            lead_ms: 20_000,
            lead_interval_ms: 5000,
            tail_ms: 3000,
            keep_days: 0,
            tz: TimeZone::UTC,
        }
    }

    pub fn collecting_logger() -> (Logger, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        (Arc::new(move |message: &str| sink.lock().unwrap().push(message.to_string())), lines)
    }

    const START: i64 = 1_796_286_900;

    #[test]
    fn a_round_is_recorded_on_a_fixed_grid() {
        let dir = TempDir::new("grid");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let clock = FakeClock::at(START * 1000 - 12_300);
        // 价格每秒变一次
        let api = FakeApi::new(clock.clone(), 180, Box::new(|_path, sent| ok(book_body(50 + (sent / 1000 % 7) as u16, 60, 100.0, sent - 20))));
        let (log, lines) = collecting_logger();
        let round = info(START, 11);
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &round, &log);

        let calls = api.calls_to("/markets/11/orderbook");
        let offsets: Vec<i64> = calls.iter().map(|at| at - START * 1000).collect();
        // 开盘前每 5 秒一次, 开盘那一刻一次, 之后每秒一次, 收盘后再录 3 秒
        assert_eq!(&offsets[..5], &[-12_300, -7300, -2300, 0, 1000]);
        assert_eq!(*offsets.last().unwrap(), 302_000);
        assert_eq!(offsets.len(), 3 + 303);
        assert_eq!(summary, RoundSummary { start: START, frames: 306, polls: 306, failures: 0, late: 0, unsaved: 0, gone: false });
        assert!(lines.lock().unwrap().is_empty());

        let store = store.lock().unwrap();
        let rows = store.frame_rows(11).unwrap();
        assert_eq!(rows.len(), 306);
        assert_eq!(rows[0].recv_ms, START * 1000 - 12_300 + 180, "记的是收到回答的时刻");
        assert_eq!(rows[0].upd_ms, START * 1000 - 12_300 - 20);
        let keys = rows.iter().filter(|row| crate::book::is_key_frame(&row.data)).count();
        assert_eq!(keys, 11, "每 30 帧一份完整的订单簿");
        let snapshots = store.snapshots(11).unwrap();
        assert_eq!(snapshots.len(), 306);
        for snapshot in &snapshots {
            let sent = snapshot.recv_ms - 180;
            assert_eq!(snapshot.book.best_bid().unwrap().tick, 50 + (sent / 1000 % 7) as u16);
        }
    }

    #[test]
    fn unchanged_books_are_only_stored_as_heartbeats() {
        let dir = TempDir::new("heartbeat");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let clock = FakeClock::at(START * 1000 + 290_000);
        let api = FakeApi::new(clock.clone(), 100, Box::new(|_path, _sent| ok(book_body(50, 60, 100.0, 5))));
        let (log, _lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert_eq!(summary.polls, 13);
        // 第一帧是完整的, 之后没变化, 每 2 秒记一帧空的增量
        let rows = store.lock().unwrap().frame_rows(11).unwrap();
        let offsets: Vec<i64> = rows.iter().map(|row| row.recv_ms - START * 1000 - 290_000).collect();
        assert_eq!(offsets, vec![100, 2100, 4100, 6100, 8100, 10_100, 12_100]);
        assert!(rows[1..].iter().all(|row| row.data == vec![0, 0, 0]));
    }

    #[test]
    fn replies_older_than_what_was_already_recorded_are_not_stored() {
        let dir = TempDir::new("late");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let base = START * 1000 + 290_000;
        let clock = FakeClock::at(base);
        // 每秒一份新盘口, 来源时间是发出请求之前 20 毫秒。第 3、4 秒那两次, 接口给的是第 1 秒的旧盘口(连来源时间一起);
        // 第 7 秒那一次没带来源时间
        let api = FakeApi::new(
            clock.clone(),
            100,
            Box::new(move |_path, sent| {
                let second = (sent - base) / 1000;
                match second {
                    3 | 4 => ok(book_body(51, 60, 100.0, base + 1000 - 20)),
                    7 => ok(book_body(57, 60, 100.0, 0)),
                    _ => ok(book_body(50 + second as u16, 60, 100.0, sent - 20)),
                }
            }),
        );
        let (log, _lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert_eq!((summary.polls, summary.late, summary.failures), (13, 2, 0));
        assert_eq!(summary.frames, 11);
        let store = store.lock().unwrap();
        let snapshots = store.snapshots(11).unwrap();
        let seen: Vec<(i64, u16)> = snapshots.iter().map(|snap| ((snap.recv_ms - base) / 1000, snap.book.best_bid().unwrap().tick)).collect();
        // 第 3、4 秒没有帧(那两份旧盘口没存); 其余每秒一帧, 买一价只增不减
        assert_eq!(seen, [(0, 50), (1, 51), (2, 52), (5, 55), (6, 56), (7, 57), (8, 58), (9, 59), (10, 60), (11, 61), (12, 62)]);
        let stamps: Vec<i64> = snapshots.iter().map(|snap| snap.upd_ms).filter(|upd| *upd > 0).collect();
        assert!(stamps.windows(2).all(|pair| pair[0] < pair[1]), "来源时间不倒退: {stamps:?}");
        assert_eq!(snapshots[5].upd_ms, 0, "没带来源时间的照常存");
    }

    #[test]
    fn failures_are_skipped_and_reported_once() {
        let dir = TempDir::new("failures");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let clock = FakeClock::at(START * 1000 + 280_000);
        let base = START * 1000 + 280_000;
        let api = FakeApi::new(
            clock.clone(),
            200,
            Box::new(move |_path, sent| match sent - base {
                3000..=5999 => Err(ApiError::network("网络请求失败: timeout")),
                9000 => Err(ApiError { status: 429, message: "HTTP 429".into(), reset: Some(4.0) }),
                _ => ok(book_body(50 + ((sent - base) / 1000) as u16 % 9, 60, 100.0, sent)),
            }),
        );
        let (log, lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        let offsets: Vec<i64> = api.calls_to("orderbook").iter().map(|at| at - base).collect();
        // 9 秒那次被限流: 等 4 秒 + 0.5 秒再继续
        assert_eq!(
            offsets,
            vec![0, 1000, 2000, 3000, 4000, 5000, 6000, 7000, 8000, 9000, 13_700, 14_000, 15_000, 16_000, 17_000, 18_000, 19_000, 20_000, 21_000, 22_000]
        );
        assert_eq!(summary.failures, 4);
        assert_eq!(summary.polls, 16);
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].contains("拿订单簿失败") && lines[0].contains("timeout"));
        assert!(lines[1].contains("恢复正常"));
        assert!(lines[2].contains("HTTP 429"));
        // 断了几秒之后的增量帧仍然接得上
        let snapshots = store.lock().unwrap().snapshots(11).unwrap();
        assert_eq!(snapshots.len(), 16);
        assert_eq!(snapshots.last().unwrap().book.best_bid().unwrap().tick, 50 + 22 % 9);
    }

    #[test]
    fn a_missing_market_ends_the_round_early() {
        let dir = TempDir::new("gone");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let clock = FakeClock::at(START * 1000);
        let api = FakeApi::new(clock.clone(), 50, Box::new(|_path, _sent| Err(ApiError { status: 404, message: "HTTP 404".into(), reset: None })));
        let (log, lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert!(summary.gone);
        assert_eq!(api.calls_to("orderbook").len(), 1);
        assert!(lines.lock().unwrap()[0].contains("市场不存在"));
    }

    #[test]
    fn low_budget_pauses_until_the_window_resets() {
        let dir = TempDir::new("budget");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let base = START * 1000 + 295_000;
        let clock = FakeClock::at(base);
        let api = FakeApi::new(
            clock.clone(),
            100,
            Box::new(move |_path, sent| {
                let mut reply = ok(book_body(50, 60, (sent - base) as f64 + 1.0, sent)).unwrap();
                if sent == base + 1000 {
                    reply.remaining = Some(1);
                    reply.reset = Some(3.0);
                }
                Ok(reply)
            }),
        );
        let (log, _lines) = collecting_logger();
        record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        let offsets: Vec<i64> = api.calls_to("orderbook").iter().map(|at| at - base).collect();
        assert_eq!(offsets, vec![0, 1000, 4600, 5000, 6000, 7000]);
    }

    #[test]
    fn stopping_ends_the_round_at_once() {
        let dir = TempDir::new("stop");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let clock = FakeClock::at(START * 1000);
        clock.stop_at.store(START * 1000 + 2500, Ordering::SeqCst);
        let api = FakeApi::new(clock.clone(), 100, Box::new(|_path, sent| ok(book_body(50, 60, sent as f64, sent))));
        let (log, _lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert_eq!(summary.frames, 3);
    }

    #[test]
    fn books_are_not_stored_while_space_is_short_and_recording_picks_up_cleanly() {
        let dir = TempDir::new("held");
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let base = START * 1000 + 288_000;
        let clock = FakeClock::at(base);
        // 价格每秒都变。第 3 秒起空间不够了(库不收新的帧), 第 8 秒有空间了
        let keeper = store.clone();
        let api = FakeApi::new(
            clock.clone(),
            100,
            Box::new(move |_path, sent| {
                let second = (sent - base) / 1000;
                match second {
                    3 => keeper.lock().unwrap().hold_frames(true),
                    8 => keeper.lock().unwrap().hold_frames(false),
                    _ => {}
                }
                ok(book_body(50 + second as u16, 80, 100.0, sent - 20))
            }),
        );
        let (log, lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert_eq!((summary.polls, summary.frames, summary.unsaved, summary.failures), (15, 10, 5, 0));
        assert!(lines.lock().unwrap().is_empty(), "没存的那几次不用一条条说(主循环说过一次了)");
        let store = store.lock().unwrap();
        let rows = store.frame_rows(11).unwrap();
        let seconds: Vec<i64> = rows.iter().map(|row| (row.recv_ms - base) / 1000).collect();
        assert_eq!(seconds, [0, 1, 2, 8, 9, 10, 11, 12, 13, 14]);
        // 恢复以后的第一帧是完整的(不是接着第 2 秒那一帧算的增量), 所以回放出来每一帧都对得上
        let keys: Vec<bool> = rows.iter().map(|row| crate::book::is_key_frame(&row.data)).collect();
        assert_eq!(keys, [true, false, false, true, false, false, false, false, false, false]);
        let bids: Vec<u16> = store.snapshots(11).unwrap().iter().map(|snap| snap.book.best_bid().unwrap().tick).collect();
        assert_eq!(bids, [50, 51, 52, 58, 59, 60, 61, 62, 63, 64]);
    }

    #[test]
    fn a_store_that_cannot_be_written_is_reported_once_and_again_when_it_recovers() {
        let dir = TempDir::new("unsavable");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        let base = START * 1000 + 290_000;
        let clock = FakeClock::at(base);
        // 第 3 秒起库写不进去(这里是把表挪走; 真出这种事多半是磁盘满了、盘掉了), 第 7 秒好了
        let path = dir.db();
        let api = FakeApi::new(
            clock.clone(),
            100,
            Box::new(move |_path, sent| {
                let second = (sent - base) / 1000;
                let other = rusqlite::Connection::open(&path).unwrap();
                match second {
                    3 => other.execute_batch("ALTER TABLE frames RENAME TO frames_away").unwrap(),
                    7 => other.execute_batch("ALTER TABLE frames_away RENAME TO frames").unwrap(),
                    _ => {}
                }
                ok(book_body(50 + second as u16, 80, 100.0, sent - 20))
            }),
        );
        let (log, lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert_eq!((summary.polls, summary.frames, summary.failures, summary.unsaved), (13, 9, 4, 0));
        // 每秒都在试, 但只在第一次存不上、和又存得上的时候各说一句
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("08:35 轮有一帧没存上(每一帧都会再试; 一直存不上的话不重复说): ") && lines[0].contains("frames"), "{}", lines[0]);
        assert_eq!(lines[1], "08:35 轮的订单簿又存得上了");
        let store = store.lock().unwrap();
        let rows = store.frame_rows(11).unwrap();
        let seconds: Vec<i64> = rows.iter().map(|row| (row.recv_ms - base) / 1000).collect();
        assert_eq!(seconds, [0, 1, 2, 7, 8, 9, 10, 11, 12]);
        assert!(crate::book::is_key_frame(&rows[3].data), "没存上之后的第一帧是完整的");
        assert_eq!(store.snapshots(11).unwrap()[3].book.best_bid().unwrap().tick, 57);
    }

    fn category(start: i64, market_id: i64, resolved: Option<&str>) -> Value {
        let (status, up, down) = match resolved {
            Some("up") => ("RESOLVED", json!("WON"), json!("LOST")),
            Some("down") => ("RESOLVED", json!("LOST"), json!("WON")),
            _ => ("REGISTERED", Value::Null, Value::Null),
        };
        json!({
            "slug": format!("btc-updown-5m-{start}"),
            "markets": [{
                "id": market_id, "title": "t", "decimalPrecision": 2, "feeRateBps": 200,
                "status": status, "tradingStatus": "OPEN",
                "outcomes": [{"indexSet": 1, "status": up}, {"indexSet": 2, "status": down}],
                "variantData": {"startPrice": 56000.5, "endPrice": if resolved.is_some() { json!(56010.25) } else { Value::Null }},
            }],
        })
    }

    /// 一个会按时间滚动轮次、收盘 4 秒后给出结果的假接口。
    fn rolling_api(clock: Arc<FakeClock>) -> Arc<FakeApi> {
        rolling_api_with(clock, 50, |_start, _sent| None)
    }

    /// 同上; 每个请求花 `latency` 毫秒; 按轮次单独问(/categories/系列-开始时间)时的回答由 `by_slug` 给(None 是 404)。
    fn rolling_api_with(
        clock: Arc<FakeClock>,
        latency: i64,
        by_slug: impl Fn(i64, i64) -> Option<Value> + Send + Sync + 'static,
    ) -> Arc<FakeApi> {
        FakeApi::new(
            clock,
            latency,
            Box::new(move |path, sent| {
                let now_s = sent / 1000;
                let live = now_s - now_s.rem_euclid(300);
                let market = |start: i64| start / 300;
                if path == "/series/btc-updown-5m" {
                    return ok(json!({"success": true, "data": {"intervalSeconds": 300, "slug": "btc-updown-5m"}}));
                }
                if path.starts_with("/series/btc-updown-5m/rounds?status=ENDED") {
                    let rounds: Vec<Value> = (1..=3)
                        .map(|back| {
                            let start = live - back * 300;
                            let resolved = sent >= (start + 300) * 1000 + 4000;
                            category(start, market(start), resolved.then_some(if start % 600 == 0 { "up" } else { "down" }))
                        })
                        .collect();
                    return ok(json!({"success": true, "data": rounds}));
                }
                if path.starts_with("/series/btc-updown-5m/rounds") {
                    let rounds: Vec<Value> = (0..4).map(|ahead| category(live + ahead * 300, market(live + ahead * 300), None)).collect();
                    return ok(json!({"success": true, "data": rounds}));
                }
                let asked = path.strip_prefix("/categories/btc-updown-5m-").and_then(|start| start.parse::<i64>().ok());
                if let Some(data) = asked.and_then(|start| by_slug(start, sent)) {
                    return ok(json!({"success": true, "data": data}));
                }
                Err(ApiError { status: 404, message: format!("HTTP 404: {path}"), reset: None })
            }),
        )
    }

    /// 往库里放一轮早先的、还没有结果的轮次, 带一帧订单簿。
    fn unresolved_round(store: &Mutex<Store>, start: i64, market_id: i64) {
        let store = store.lock().unwrap();
        store.save_round("btc-updown-5m", &info(start, market_id)).unwrap();
        store.add_frame(market_id, start * 1000 + 5, start * 1000, &encode_frame(None, &Book::default())).unwrap();
    }

    fn result_of(store: &Mutex<Store>, start: i64) -> Option<RoundResult> {
        store.lock().unwrap().round("btc-updown-5m", start).unwrap().unwrap().result
    }

    /// 按轮次单独问过的: (发出的时刻 - `base`, 问的是哪一轮 - `first`)。
    fn lookups(api: &FakeApi, base: i64, first: i64) -> Vec<(i64, i64)> {
        let calls = api.calls.lock().unwrap();
        calls
            .iter()
            .filter_map(|(at, path)| Some((at - base, path.strip_prefix("/categories/btc-updown-5m-")?.parse::<i64>().ok()? - first)))
            .collect()
    }

    type TestRecorder = (Recorder, Arc<Mutex<Store>>, Arc<Mutex<Vec<String>>>);

    fn recorder(clock: Arc<FakeClock>, api: Arc<FakeApi>, dir: &TempDir, settings: Settings) -> TestRecorder {
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let (log, lines) = collecting_logger();
        let launch: Launcher = Box::new(|_round| Ok(None));
        // 不看真的磁盘: 不然在一台盘快满的机器上, 每个测试的日志里都会多出一行提醒
        let recorder = Recorder::new(api, store.clone(), clock, settings, log, Some(launch)).with_space(Box::new(|_store| None));
        (recorder, store, lines)
    }

    #[test]
    fn rounds_are_discovered_launched_and_resolved() {
        let dir = TempDir::new("recorder");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let api = rolling_api(clock.clone());
        let (mut recorder, store, lines) = recorder(clock.clone(), api.clone(), &dir, settings());
        recorder.prepare().unwrap();
        recorder.tick();
        // 正在进行的一轮马上开始录; 下一轮是开盘前 20 秒开始录, 它的线程再提前一分钟开好
        assert_eq!(recorder.launched(), vec![START]);
        assert_eq!(store.lock().unwrap().rounds("btc-updown-5m", 0, i64::MAX).unwrap().len(), 4);
        while clock.now_ms() < (START + 300) * 1000 - 20_000 - LAUNCH_AHEAD_MS - 250 {
            clock.advance(250);
            recorder.tick();
        }
        assert_eq!(recorder.launched(), vec![START]);
        clock.advance(250);
        recorder.tick();
        assert_eq!(recorder.launched(), vec![START, START + 300]);

        // 走到收盘后 10 秒: 结果应该已经记下
        while clock.now_ms() < (START + 300) * 1000 + 10_000 {
            clock.advance(250);
            recorder.tick();
        }
        let saved = store.lock().unwrap().round("btc-updown-5m", START).unwrap().unwrap();
        assert_eq!(saved.result, Some(RoundResult::Down));
        assert_eq!((saved.start_price, saved.end_price), (Some(56000.5), Some(56010.25)));
        let lines = lines.lock().unwrap().clone();
        assert!(lines.iter().any(|line| line.contains("08:35 轮结果: Down (56000.50 → 56010.25)")), "{lines:?}");
        // 结果是收盘后 2 秒开始问、每 2 秒问一次, 问到为止
        let asked: Vec<i64> = api.calls_to("status=ENDED").iter().map(|at| at - (START + 300) * 1000).collect();
        assert!(asked.len() >= 2 && asked.len() <= 4, "{asked:?}");
        assert!(asked[0] >= 2000 && asked[0] < 3000, "{asked:?}");
        // 每分钟查一次接下来的轮次
        let discoveries = api.calls_to("/rounds?first=4").len();
        assert!((3..=5).contains(&discoveries), "{discoveries}");
        // 已经录完的轮次不再留在内存里
        assert_eq!(recorder.launched(), vec![START + 300]);
    }

    #[test]
    fn the_line_for_a_finished_round_says_how_many_books_were_stale() {
        let dir = TempDir::new("late-line");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let api = rolling_api(clock.clone());
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let (log, lines) = collecting_logger();
        // 录制线程换成马上交差的: 第一轮说有 2 次拿到的盘口比已经录到的还旧、3 次因为磁盘空间不够没有存, 下一轮一次也没有
        let launch: Launcher = Box::new(|round| {
            let (late, unsaved) = if round.start == START { (2, 3) } else { (0, 0) };
            Ok(Some(std::thread::spawn(move || RoundSummary { start: round.start, frames: 5, polls: 7, late, unsaved, ..RoundSummary::default() })))
        });
        let mut recorder = Recorder::new(api, store, clock.clone(), settings(), log, Some(launch));
        recorder.prepare().unwrap();
        // 线程交差要一点点真实的时间: 多走几拍, 直到看见 `count` 条"录完"
        let finished = |recorder: &mut Recorder, count: usize| -> Vec<String> {
            for _ in 0..400 {
                recorder.tick();
                let done: Vec<String> = lines.lock().unwrap().iter().filter(|line| line.contains("轮录完")).cloned().collect();
                if done.len() >= count {
                    return done;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("等不到第 {count} 条\"录完\": {:?}", lines.lock().unwrap());
        };
        let done = finished(&mut recorder, 1);
        // (假线程一帧也没往库里存, 所以整轮都算缺口)
        assert_eq!(
            done,
            vec!["08:35 轮录完: 5 帧, 最长缺口 300 秒, 有 2 次拿到的是比已经录到的还旧的盘口(没有存), 有 3 次拿到的盘口因为磁盘空间不够没有存".to_string()]
        );
        clock.advance(300_000 - 100_000 - 20_000); // 下一轮开盘前 20 秒: 它的录制线程这时肯定开了
        let done = finished(&mut recorder, 2);
        assert_eq!(done[1], "08:40 轮录完: 5 帧, 最长缺口 300 秒");
    }

    #[test]
    fn bad_keys_and_unknown_series_stop_at_startup() {
        let dir = TempDir::new("fatal");
        let clock = FakeClock::at(START * 1000);
        let api = FakeApi::new(clock.clone(), 50, Box::new(|_path, _sent| {
            Err(ApiError { status: 401, message: crate::api::error_message(401, "invalid api key"), reset: None })
        }));
        let (mut recorder, _store, _lines) = recorder(clock.clone(), api, &dir, settings());
        let err = recorder.prepare().unwrap_err();
        assert!(err.0.contains("API Key 无效或缺失"), "{err}");

        let api = FakeApi::new(clock.clone(), 50, Box::new(|_path, _sent| {
            Err(ApiError { status: 404, message: crate::api::error_message(404, ""), reset: None })
        }));
        let dir = TempDir::new("fatal2");
        let (mut recorder, _store, _lines) = self::recorder(clock.clone(), api, &dir, settings());
        assert!(recorder.prepare().unwrap_err().0.contains("没有 btc-updown-5m 这个系列"));
    }

    #[test]
    fn startup_waits_out_network_trouble() {
        let dir = TempDir::new("retry");
        let clock = FakeClock::at(START * 1000);
        let api = FakeApi::new(clock.clone(), 50, Box::new(|path, sent| {
            if sent < START * 1000 + 12_000 {
                return Err(ApiError::network("网络请求失败: connection refused"));
            }
            if path == "/series/btc-updown-5m" {
                return ok(json!({"success": true, "data": {"intervalSeconds": 300}}));
            }
            ok(json!({"success": true, "data": []}))
        }));
        let (mut recorder, _store, lines) = recorder(clock.clone(), api.clone(), &dir, settings());
        recorder.prepare().unwrap();
        assert_eq!(api.calls_to("/series/btc-updown-5m").len(), 4);
        assert_eq!(lines.lock().unwrap().len(), 1, "只说一次");
    }

    #[test]
    fn discovery_falls_back_to_the_time_grid() {
        let dir = TempDir::new("fallback");
        let clock = FakeClock::at(START * 1000 + 30_000);
        let api = FakeApi::new(clock.clone(), 50, Box::new(|path, _sent| {
            if path == "/series/btc-updown-5m" {
                return ok(json!({"success": true, "data": {"intervalSeconds": 300}}));
            }
            if path == format!("/categories/btc-updown-5m-{START}") {
                return ok(json!({"success": true, "data": category(START, 77, None)}));
            }
            ok(json!({"success": true, "data": []}))
        }));
        let (mut recorder, store, _lines) = recorder(clock.clone(), api, &dir, settings());
        recorder.prepare().unwrap();
        recorder.tick();
        assert_eq!(recorder.launched(), vec![START]);
        assert_eq!(store.lock().unwrap().round("btc-updown-5m", START).unwrap().unwrap().market_id, 77);
    }

    #[test]
    fn old_frames_are_pruned_when_asked() {
        let dir = TempDir::new("keep");
        let clock = FakeClock::at(START * 1000 + 30_000);
        let api = rolling_api(clock.clone());
        let mut wanted = settings();
        wanted.keep_days = 2;
        let (mut recorder, store, lines) = recorder(clock.clone(), api, &dir, wanted);
        {
            let store = store.lock().unwrap();
            for (age_days, market_id) in [(3, 1), (1, 2)] {
                let mut old = info(START - age_days * 86_400, market_id);
                old.result = Some(RoundResult::Up);
                store.save_round("btc-updown-5m", &old).unwrap();
                store.add_frame(market_id, old.start * 1000 + 5, old.start * 1000, &encode_frame(None, &Book::default())).unwrap();
            }
        }
        recorder.prepare().unwrap();
        recorder.tick();
        let store = store.lock().unwrap();
        assert!(store.frame_rows(1).unwrap().is_empty());
        assert_eq!(store.frame_rows(2).unwrap().len(), 1);
        assert!(lines.lock().unwrap().iter().any(|line| line.contains("清理了 2 天以前的订单簿: 1 帧")));
    }

    #[test]
    fn a_big_cleanup_is_done_a_batch_at_a_time() {
        let dir = TempDir::new("keep-batches");
        let clock = FakeClock::at(START * 1000 + 30_000);
        let api = rolling_api(clock.clone());
        let mut wanted = settings();
        wanted.keep_days = 2;
        let (mut recorder, store, lines) = recorder(clock.clone(), api, &dir, wanted);
        // 30 轮三天前的(各一帧), 1 轮昨天的
        for index in 0..31 {
            let start = if index < 30 { START - 3 * 86_400 + index * 300 } else { START - 86_400 };
            unresolved_round(&store, start, 1000 + index);
            let mut settled = info(start, 1000 + index);
            settled.result = Some(RoundResult::Up);
            store.lock().unwrap().save_round("btc-updown-5m", &settled).unwrap();
        }
        let left = || (0..30).filter(|index| !store.lock().unwrap().frame_rows(1000 + index).unwrap().is_empty()).count();
        let said = || lines.lock().unwrap().iter().filter(|line| line.contains("清理了")).cloned().collect::<Vec<_>>();
        recorder.prepare().unwrap();
        // 一拍清一批(12 轮), 中间不出声; 清完了一起说
        recorder.tick();
        assert_eq!((left(), said().len()), (18, 0));
        clock.advance(250);
        recorder.tick();
        assert_eq!((left(), said().len()), (6, 0));
        clock.advance(250);
        recorder.tick();
        assert_eq!(left(), 0);
        assert_eq!(said(), ["清理了 2 天以前的订单簿: 30 帧"]);
        assert_eq!(store.lock().unwrap().frame_rows(1030).unwrap().len(), 1, "昨天的还在");
        // 清完之后一个小时内不再看; 到点再清的时候, 数是从头算的
        unresolved_round(&store, START - 4 * 86_400, 2000);
        for _ in 0..8 {
            clock.advance(250);
            recorder.tick();
        }
        assert_eq!(store.lock().unwrap().frame_rows(2000).unwrap().len(), 1);
        clock.advance(PRUNE_MS);
        recorder.tick();
        assert!(store.lock().unwrap().frame_rows(2000).unwrap().is_empty());
        assert_eq!(said(), ["清理了 2 天以前的订单簿: 30 帧", "清理了 2 天以前的订单簿: 1 帧"]);
    }

    #[test]
    fn books_stop_being_stored_when_the_disk_is_nearly_full_and_this_is_said_once() {
        const MB: u64 = 1024 * 1024;
        let dir = TempDir::new("space");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let api = rolling_api(clock.clone());
        let (recorder, store, lines) = recorder(clock.clone(), api, &dir, settings());
        // 假的磁盘: 一共 5 GB; 还剩多少、库文件里空着多少由测试说了算。顺便数一数被看了几次
        let seen = Arc::new(Mutex::new((Some(Space { total: 5120 * MB, free: 3000 * MB, spare: 0 }), 0u32)));
        let probe = seen.clone();
        let mut recorder = recorder.with_space(Box::new(move |_store| {
            let mut seen = probe.lock().unwrap();
            seen.1 += 1;
            seen.0
        }));
        let set = |free: u64, spare: u64| seen.lock().unwrap().0 = Some(Space { total: 5120 * MB, free: free * MB, spare: spare * MB });
        let said = || lines.lock().unwrap().iter().filter(|line| line.contains("磁盘")).cloned().collect::<Vec<_>>();
        let holding = || store.lock().unwrap().holding();
        let pass = |recorder: &mut Recorder, ms: i64| {
            let until = clock.now_ms() + ms;
            while clock.now_ms() < until {
                clock.advance(250);
                recorder.tick();
            }
        };
        let advice = "可以设 PREDICT_BOOK_KEEP_DAYS(只保留最近几天的订单簿), 或者换一块大一点的盘";
        recorder.prepare().unwrap();
        recorder.tick();
        // 空间充裕: 什么都不说; 十秒看一次, 不是每一拍都看
        pass(&mut recorder, 30_000);
        assert!(said().is_empty() && !holding());
        let looks = seen.lock().unwrap().1;
        assert!((3..=4).contains(&looks), "{looks}");

        // 能写的地方不到盘的一成了(还没到要停的地步): 提醒一次, 照常存
        set(300, 0);
        pass(&mut recorder, 11_000);
        assert_eq!(said(), [format!("[注意] 磁盘快满了: 订单簿还能写 300.0 MB(整块盘 5.00 GB)。{advice}")]);
        assert!(!holding());
        pass(&mut recorder, 60_000);
        assert_eq!(said().len(), 1, "六小时内不重复提醒");

        // 快见底了: 先不存新的订单簿, 说一次
        set(40, 0);
        pass(&mut recorder, 11_000);
        assert_eq!(
            said()[1..],
            [format!("[注意] 磁盘能写的空间只剩 40.0 MB 了: 先不存新的订单簿(每一轮的结算结果照常记), 腾出空间以后自动接着存。{advice}")]
        );
        assert!(holding());
        pass(&mut recorder, 60_000);
        assert_eq!(said().len(), 2);
        // 刚过底线一点: 还不恢复(免得在界限上来回跳); 盘的情况读不出来: 维持原样
        set(80, 0);
        pass(&mut recorder, 11_000);
        seen.lock().unwrap().0 = None;
        pass(&mut recorder, 11_000);
        assert!(holding());
        assert_eq!(said().len(), 2);

        // 清理旧数据在库文件里腾出了地方(盘本身还是满的): 接着存
        set(40, 70);
        pass(&mut recorder, 11_000);
        assert_eq!(said()[2..], ["磁盘有空间了(能写 110.0 MB), 接着存订单簿"]);
        assert!(!holding());
        // 还是紧张: 离上一次提醒满六小时再提醒一次
        pass(&mut recorder, 30_000);
        assert_eq!(said().len(), 3);
        clock.advance(SPACE_REMIND_MS);
        recorder.tick();
        assert_eq!(said()[3..], [format!("[注意] 磁盘快满了: 订单簿还能写 110.0 MB(整块盘 5.00 GB)。{advice}")]);
        // 空间回来了: 不再提醒
        set(3000, 0);
        clock.advance(SPACE_REMIND_MS);
        recorder.tick();
        assert_eq!(said().len(), 4);
    }

    #[test]
    fn the_advice_about_a_full_disk_depends_on_whether_old_books_are_already_cleared() {
        const MB: u64 = 1024 * 1024;
        let dir = TempDir::new("space-advice");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let mut wanted = settings();
        wanted.keep_days = 30;
        let (recorder, store, lines) = recorder(clock.clone(), rolling_api(clock.clone()), &dir, wanted);
        let mut recorder = recorder.with_space(Box::new(|_store| Some(Space { total: 5120 * MB, free: 20 * MB, spare: 0 })));
        recorder.prepare().unwrap();
        recorder.tick();
        assert!(store.lock().unwrap().holding(), "启动时就没有空间: 第一拍就停");
        let lines = lines.lock().unwrap().clone();
        let said: Vec<&String> = lines.iter().filter(|line| line.contains("磁盘")).collect();
        assert_eq!(said.len(), 1, "{lines:?}");
        assert!(said[0].ends_with("腾出空间以后自动接着存。可以把 PREDICT_BOOK_KEEP_DAYS(保留天数)调小, 或者换一块大一点的盘"), "{}", said[0]);
    }

    /// 十小时前的 8 轮没有结果, 都不在"最近结束的轮次"那一页里; 单独去问时前 5 轮一直没有结果, 后 3 轮有。
    fn stuck_then_settled(clock: Arc<FakeClock>, latency: i64, dir: &TempDir) -> (Recorder, Arc<Mutex<Store>>, Arc<FakeApi>, i64) {
        let old = START - 36_000;
        let api = rolling_api_with(clock.clone(), latency, move |start, _sent| {
            let index = (start - old) / 300;
            (0..8).contains(&index).then(|| category(start, 500 + index, (index >= 5).then_some("down")))
        });
        let (recorder, store, _lines) = recorder(clock, api.clone(), dir, settings());
        for index in 0..8 {
            unresolved_round(&store, old + index * 300, 500 + index);
        }
        (recorder, store, api, old)
    }

    #[test]
    fn rounds_asked_about_one_by_one_take_turns() {
        let dir = TempDir::new("turns");
        let base = START * 1000 + 100_000;
        let clock = FakeClock::at(base);
        let (mut recorder, store, api, old) = stuck_then_settled(clock.clone(), 50, &dir);
        let asked = |api: &FakeApi| lookups(api, base, old).iter().map(|(_, start)| start / 300).collect::<Vec<_>>();
        recorder.prepare().unwrap();
        recorder.tick();
        // 第一次: 问最早的 5 轮, 都没有结果
        assert_eq!(asked(&api), [0, 1, 2, 3, 4]);
        // 一分钟后第二次: 从上次问到的后面接着问 —— 轮到后 3 轮, 它们有结果; 再绕回去问前面的
        // (以前每次都从最早的问起, 凑满 5 轮没结果就不问了: 后 3 轮永远轮不到)
        while clock.now_ms() < base + 61_000 {
            clock.advance(250);
            recorder.tick();
        }
        assert_eq!(asked(&api), [0, 1, 2, 3, 4, 5, 6, 7, 0, 1]);
        for index in 0..8 {
            assert_eq!(result_of(&store, old + index * 300), (index >= 5).then_some(RoundResult::Down), "第 {index} 轮");
        }
        // 第三次: 剩下的 5 轮接着轮(从第 2 轮起)
        while clock.now_ms() < base + 122_000 {
            clock.advance(250);
            recorder.tick();
        }
        assert_eq!(asked(&api)[10..], [2, 3, 4, 0, 1]);
    }

    #[test]
    fn a_slow_interface_gets_only_one_slow_thing_per_beat() {
        let dir = TempDir::new("slow");
        let base = START * 1000 + 100_000;
        let clock = FakeClock::at(base);
        // 接口每个请求要 4 秒
        let (mut recorder, _store, api, _old) = stuck_then_settled(clock.clone(), 4000, &dir);
        recorder.prepare().unwrap();
        let mut longest = 0;
        let mut beats = Vec::new();
        while clock.now_ms() < base + 200_000 {
            clock.advance(250);
            let (began, calls) = (clock.now_ms(), api.calls.lock().unwrap().len());
            recorder.tick();
            longest = longest.max(clock.now_ms() - began);
            let made: Vec<String> = api.calls.lock().unwrap()[calls..].iter().map(|(_, path)| path.clone()).collect();
            if !made.is_empty() {
                beats.push(made);
            }
        }
        // 一拍里最多两个请求(8 秒): 花掉 6 秒以后就不再发新的, 剩下的留到后面的拍子。
        // 以前一拍里会把"查轮次 + 查结果 + 单独问 5 轮"全做完: 7 个请求, 28 秒, 这期间到点的轮次开始不了
        assert_eq!(longest, 8000);
        assert!(beats.iter().all(|made| made.len() <= 2), "{beats:?}");
        // 单独问的照样在问, 只是一次只问得了一轮
        let asked = beats.iter().flatten().filter(|path| path.starts_with("/categories/")).count();
        assert!(asked >= 2, "{beats:?}");
        // 查轮次那一拍花了 4 秒(没到 6 秒), 同一拍里还可以去查结果; 查完结果已经 8 秒了, 就不再单独问
        assert_eq!(beats[0].len(), 2);
        assert!(beats[0][0].contains("/rounds?first=4") && beats[0][1].contains("status=ENDED"), "{beats:?}");
    }

    /// 接口慢到一个请求就要 7 秒(超过一拍的预算 6 秒): 一拍只发一个请求 —— 查轮次、查结果、补旧结果各在各的拍子里。
    #[test]
    fn a_very_slow_interface_gets_one_request_per_beat() {
        let dir = TempDir::new("very-slow");
        let base = START * 1000 + 100_000;
        let clock = FakeClock::at(base);
        let (mut recorder, store, api, _old) = stuck_then_settled(clock.clone(), 7000, &dir);
        unresolved_round(&store, START - 2 * 86_400, 600); // 两天前的一轮没有结果: 要慢慢补
        recorder.prepare().unwrap();
        let mut beats = Vec::new();
        while clock.now_ms() < base + 300_000 {
            clock.advance(250);
            let calls = api.calls.lock().unwrap().len();
            recorder.tick();
            let made: Vec<String> = api.calls.lock().unwrap()[calls..].iter().map(|(_, path)| path.clone()).collect();
            if !made.is_empty() {
                beats.push(made);
            }
        }
        assert!(beats.iter().all(|made| made.len() == 1), "{beats:?}");
        let all: Vec<&String> = beats.iter().flatten().collect();
        let backlog = format!("/categories/btc-updown-5m-{}", START - 2 * 86_400);
        assert!(all.iter().any(|path| path.contains("/rounds?first=4")), "{all:?}");
        assert!(all.iter().any(|path| path.contains("status=ENDED")), "{all:?}");
        assert!(all.iter().any(|path| **path == backlog), "{all:?}");
    }

    /// 按轮次单独问的时候, 接口回答的是另一轮(哪怕有结果): 不算问到了, 也不把它的结果记下来。
    #[test]
    fn a_lookup_answered_with_another_round_is_not_taken() {
        let dir = TempDir::new("wrong-round");
        let base = START * 1000 + 100_000;
        let clock = FakeClock::at(base);
        let old = START - 36_000;
        // 问第 0 轮, 回答的是第 1 轮(有结果); 问别的都是 404
        let api = rolling_api_with(clock.clone(), 50, move |start, _sent| (start == old).then(|| category(old + 300, 501, Some("up"))));
        let (mut recorder, store, _lines) = recorder(clock.clone(), api.clone(), &dir, settings());
        unresolved_round(&store, old, 500);
        unresolved_round(&store, old + 300, 501);
        recorder.prepare().unwrap();
        recorder.tick();
        assert_eq!(lookups(&api, base, old).iter().map(|(_, start)| start / 300).collect::<Vec<_>>(), [0, 1]);
        assert_eq!((result_of(&store, old), result_of(&store, old + 300)), (None, None));
    }

    #[test]
    fn a_stalled_main_loop_does_not_delay_the_start_of_a_round() {
        let dir = TempDir::new("stalled");
        let base = START * 1000 + 100_000;
        let clock = FakeClock::at(base);
        // 接口每个请求要 9 秒: 主循环大部分时间都卡在等回答上
        let api = rolling_api_with(clock.clone(), 9000, |_start, _sent| None);
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let (log, _lines) = collecting_logger();
        let launches: Arc<Mutex<Vec<(i64, i64)>>> = Arc::default();
        let launch: Launcher = {
            let (launches, clock) = (launches.clone(), clock.clone());
            Box::new(move |round| {
                launches.lock().unwrap().push((round.start, clock.now_ms()));
                Ok(None)
            })
        };
        let mut recorder = Recorder::new(api, store, clock.clone(), settings(), log, Some(launch));
        recorder.prepare().unwrap();
        while clock.now_ms() < (START + 1500) * 1000 {
            clock.advance(250);
            recorder.tick();
        }
        let launches = launches.lock().unwrap().clone();
        let later: Vec<&(i64, i64)> = launches.iter().filter(|(start, _)| *start > START).collect();
        assert_eq!(later.iter().map(|(start, _)| (start - START) / 300).collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
        for (start, at) in later {
            // 每一轮的线程都在该开始录的时刻(开盘前 20 秒)之前开好了
            assert!(*at <= start * 1000 - 20_000, "{} 轮晚了 {} 毫秒", (start - START) / 300, at - (start * 1000 - 20_000));
        }
    }

    #[test]
    fn a_round_started_early_waits_for_its_time() {
        let dir = TempDir::new("early");
        let store = Mutex::new(Store::open(&dir.db()).unwrap());
        // 线程在开盘前 80 秒就开好了; 设置是开盘前 20 秒开始录
        let clock = FakeClock::at(START * 1000 - 80_000);
        let api = FakeApi::new(clock.clone(), 100, Box::new(|_path, sent| ok(book_body(50, 60, (sent / 1000 % 1000) as f64 + 1.0, sent))));
        let (log, _lines) = collecting_logger();
        record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        let offsets: Vec<i64> = api.calls_to("orderbook").iter().map(|at| at - START * 1000).collect();
        assert_eq!(&offsets[..6], &[-20_000, -15_000, -10_000, -5000, 0, 1000]);
        // 不提前录(lead 是 0)的话, 等到开盘
        let clock = FakeClock::at(START * 1000 - 80_000);
        let api = FakeApi::new(clock.clone(), 100, Box::new(|_path, sent| ok(book_body(50, 60, 1.0, sent))));
        let mut plain = settings();
        plain.lead_ms = 0;
        record_round(api.as_ref(), &store, clock.as_ref(), &plain, &info(START, 12), &log);
        assert_eq!(api.calls_to("orderbook")[0], START * 1000);
        // 等的时候被叫停: 一帧都不录
        let clock = FakeClock::at(START * 1000 - 80_000);
        clock.stop_at.store(START * 1000 - 50_000, Ordering::SeqCst);
        let api = FakeApi::new(clock.clone(), 100, Box::new(|_path, sent| ok(book_body(50, 60, 1.0, sent))));
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 13), &log);
        assert_eq!((summary.polls, summary.frames), (0, 0));
    }

    #[test]
    fn results_are_still_fetched_for_rounds_older_than_a_day() {
        let dir = TempDir::new("backlog");
        let base = START * 1000 + 100_000;
        let clock = FakeClock::at(base);
        let old = START - 3 * 86_400;
        // 三天前的三轮没有结果(录制停过): 单独去问, 第 0、2 轮有结果, 第 1 轮一直没有
        let api = rolling_api_with(clock.clone(), 50, move |start, _sent| {
            let index = (start - old) / 300;
            Some(category(start, 700 + index, (index != 1).then_some("up")))
        });
        let (mut recorder, store, _lines) = recorder(clock.clone(), api.clone(), &dir, settings());
        // 不该去问的: 订单簿已经清掉的一轮(没有可分析的数据了), 四十天前的一轮(太久, 不追了)
        unresolved_round(&store, old - 300, 703);
        store.lock().unwrap().prune_frames("btc-updown-5m", old, 100).unwrap();
        unresolved_round(&store, START - 40 * 86_400, 704);
        for index in 0..3 {
            unresolved_round(&store, old + index * 300, 700 + index);
        }
        recorder.prepare().unwrap();
        let run_until = |recorder: &mut Recorder, until: i64| {
            while clock.now_ms() < until {
                clock.advance(250);
                recorder.tick();
            }
        };
        // 一次只问一轮。问到了结果: 一分钟后接着问下一轮; 没问到: 歇十分钟
        recorder.tick();
        run_until(&mut recorder, base + 59_000);
        assert_eq!(lookups(&api, base, old).iter().map(|(_, start)| start / 300).collect::<Vec<_>>(), [0]);
        assert_eq!(result_of(&store, old), Some(RoundResult::Up));
        run_until(&mut recorder, base + 62_000);
        assert_eq!(lookups(&api, base, old).iter().map(|(_, start)| start / 300).collect::<Vec<_>>(), [0, 1]);
        run_until(&mut recorder, base + 62_000 + 9 * 60_000);
        assert_eq!(lookups(&api, base, old).len(), 2);
        // 十分钟后接着轮到第 2 轮(不是又回去问第 1 轮)
        run_until(&mut recorder, base + 62_000 + 10 * 60_000);
        assert_eq!(lookups(&api, base, old).iter().map(|(_, start)| start / 300).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(result_of(&store, old + 600), Some(RoundResult::Up));
        // 只剩一直没结果的那一轮: 问到第 2 轮的结果之后一分钟问它一次, 之后每十分钟问一次
        run_until(&mut recorder, base + 62_000 + 45 * 60_000);
        let asked = lookups(&api, base, old);
        assert!(asked[3..].iter().all(|(_, start)| *start == 300), "{asked:?}");
        let gaps: Vec<i64> = asked[2..].windows(2).map(|pair| (pair[1].0 - pair[0].0 + 500) / 1000).collect();
        assert_eq!(gaps, [60, 600, 600, 600], "{asked:?}");
        assert_eq!((result_of(&store, old + 300), result_of(&store, old - 300), result_of(&store, START - 40 * 86_400)), (None, None, None));
    }

    #[test]
    fn a_thread_that_cannot_be_started_is_tried_again() {
        let dir = TempDir::new("spawn");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let api = rolling_api(clock.clone());
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let (log, lines) = collecting_logger();
        let mut attempts = 0;
        let launch: Launcher = Box::new(move |_round| {
            attempts += 1;
            if attempts <= 2 {
                return Err("Resource temporarily unavailable (os error 11)".into());
            }
            Ok(None)
        });
        let mut recorder = Recorder::new(api, store, clock.clone(), settings(), log, Some(launch));
        recorder.prepare().unwrap();
        let about = |lines: &Mutex<Vec<String>>| lines.lock().unwrap().iter().filter(|line| line.contains("录制线程")).cloned().collect::<Vec<_>>();
        // 开不起来: 不算"已经开始", 下一拍再试; 同一轮只说一次
        recorder.tick();
        assert!(recorder.launched().is_empty());
        assert_eq!(about(&lines), ["08:35 轮的录制线程开不起来(会一直重试): Resource temporarily unavailable (os error 11)"]);
        clock.advance(250);
        recorder.tick();
        assert!(recorder.launched().is_empty());
        assert_eq!(about(&lines).len(), 1);
        clock.advance(250);
        recorder.tick();
        assert_eq!(recorder.launched(), vec![START]);
        assert_eq!(about(&lines)[1], "08:35 轮的录制线程开起来了");
    }

    #[test]
    fn a_poisoned_lock_does_not_stop_the_recording() {
        let dir = TempDir::new("poison");
        let clock = FakeClock::at(START * 1000 + 295_000);
        let api = FakeApi::new(clock.clone(), 100, Box::new(|path, sent| {
            if path == "/series/btc-updown-5m" {
                return ok(json!({"success": true, "data": {"intervalSeconds": 300}}));
            }
            if path.starts_with("/series/") {
                return ok(json!({"success": true, "data": [category(START, 11, None)]}));
            }
            ok(book_body(50, 60, (sent % 1000) as f64 + 1.0, sent))
        }));
        let (mut recorder, store, _lines) = recorder(clock.clone(), api.clone(), &dir, settings());
        // 别的线程拿着库的时候出了意外: 锁被标成"坏的"
        let holder = store.clone();
        let crashed = std::thread::spawn(move || {
            let _guard = holder.lock().unwrap();
            panic!("这是测试里故意的");
        });
        assert!(crashed.join().is_err());
        assert!(store.is_poisoned());
        // 主循环和录制线程都照常干活(以前会跟着一起崩掉)
        recorder.prepare().unwrap();
        recorder.tick();
        assert_eq!(recorder.launched(), vec![START]);
        let (log, _lines) = collecting_logger();
        let summary = record_round(api.as_ref(), &store, clock.as_ref(), &settings(), &info(START, 11), &log);
        assert!(summary.frames >= 5, "{summary:?}");
        let saved = store.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).frame_rows(11).unwrap().len();
        assert_eq!(saved as u32, summary.frames);
    }

    #[test]
    fn a_round_picked_up_again_after_a_restart_is_open_again() {
        let dir = TempDir::new("resume");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let api = rolling_api(clock.clone());
        let (mut recorder, store, _lines) = recorder(clock.clone(), api, &dir, settings());
        // 上一次运行录了这一轮的前一段, 退出时记了统计
        unresolved_round(&store, START, START / 300);
        store.lock().unwrap().finish_round("btc-updown-5m", START).unwrap();
        assert_eq!(store.lock().unwrap().round("btc-updown-5m", START).unwrap().unwrap().frames, Some(1));
        recorder.prepare().unwrap();
        recorder.tick();
        assert_eq!(recorder.launched(), vec![START]);
        // 接着录的时候它算"还在录": 新录进来的帧在概况里才看得到
        assert_eq!(store.lock().unwrap().round("btc-updown-5m", START).unwrap().unwrap().frames, None);
        store.lock().unwrap().add_frame(START / 300, START * 1000 + 101_000, START * 1000 + 101_000, &encode_frame(None, &Book::default())).unwrap();
        let totals = store.lock().unwrap().totals("btc-updown-5m", START + 100).unwrap();
        assert_eq!((totals.frames, totals.last_frame_ms), (2, Some(START * 1000 + 101_000)));
    }

    #[test]
    fn real_threads_record_and_stop_cleanly() {
        // 真的钟、真的线程, 假的接口: 录两秒就停
        let dir = TempDir::new("threads");
        let stop = Arc::new(AtomicBool::new(false));
        let clock: Arc<dyn Clock> = Arc::new(SystemClock { stop: stop.clone() });
        struct LiveApi;
        impl Transport for LiveApi {
            fn get(&self, path: &str, _timeout: Duration) -> Result<Reply, ApiError> {
                let now_ms = crate::util::now_ms();
                let now_s = now_ms / 1000;
                let live = now_s - now_s.rem_euclid(300);
                if path == "/series/btc-updown-5m" {
                    return ok(json!({"success": true, "data": {"intervalSeconds": 300}}));
                }
                if path.contains("status=ENDED") {
                    return ok(json!({"success": true, "data": []}));
                }
                if path.starts_with("/series/") {
                    return ok(json!({"success": true, "data": [category(live, 5, None), category(live + 300, 6, None)]}));
                }
                ok(book_body(50 + (now_ms / 100 % 5) as u16, 60, 10.0, now_ms))
            }
        }
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let (log, lines) = collecting_logger();
        let mut fast = settings();
        fast.interval_ms = 100;
        fast.lead_ms = 0;
        let mut recorder = Recorder::new(Arc::new(LiveApi), store.clone(), clock, fast, log, None);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            stop.store(true, Ordering::SeqCst);
        });
        let started_ms = crate::util::now_ms();
        recorder.run().unwrap();
        stopper.join().unwrap();
        let store = store.lock().unwrap();
        let frames = store.frame_rows(5).unwrap().len() + store.frame_rows(6).unwrap().len();
        // 平时只有正在进行的那一轮在录, 一秒半是十几帧。测试正好跨过 5 分钟整点的话, 刚结束的和新开的两轮都在录,
        // 帧数会多出一倍
        let crossed = started_ms.div_euclid(300_000) != crate::util::now_ms().div_euclid(300_000);
        let most = if crossed { 40 } else { 20 };
        assert!((5..=most).contains(&frames), "{frames}");
        let lines = lines.lock().unwrap().clone();
        assert!(lines.iter().any(|line| line.contains("轮录完")), "{lines:?}");
        let finished = store.rounds("btc-updown-5m", 0, i64::MAX).unwrap().iter().filter(|round| round.frames.is_some()).count();
        assert!(finished >= 1);
    }
}
