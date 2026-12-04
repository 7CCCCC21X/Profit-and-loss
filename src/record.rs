//! 录制器: 盯着一个系列, 把每一轮的订单簿按固定间隔录下来, 收盘后记下结算结果。
//!
//! 每一轮由一个线程负责(开盘前慢慢录, 开盘后按设定的间隔录, 收盘后再录几秒),
//! 主循环负责发现接下来的轮次、查结算结果、清理过期数据。

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use jiff::tz::TimeZone;

use crate::api::{self, RoundInfo, Transport};
use crate::book::{encode_frame, Book};
use crate::store::Store;
use crate::util::format_time;

/// 每隔多少帧存一份完整的订单簿(其余是增量)。
const KEY_EVERY: u32 = 30;
/// 订单簿没变化时, 也至少每隔这么久记一帧, 表示"这段时间在录, 只是没变"。
const HEARTBEAT_MS: i64 = 2000;
/// 多久重新查一次接下来有哪些轮次。
const DISCOVERY_MS: i64 = 60_000;
/// 刚收盘的轮次, 多久查一次结算结果; 收盘超过两分钟还没结果的, 放慢。
const RESOLVE_FAST_MS: i64 = 2000;
const RESOLVE_SLOW_MS: i64 = 60_000;
/// 收盘超过这么久还没有结果就不再追了。
const RESOLVE_GIVE_UP_S: i64 = 86_400;
const PRUNE_MS: i64 = 3_600_000;
const META_TIMEOUT: Duration = Duration::from_secs(15);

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

/// 录一轮: 从现在起录到收盘后 `tail_ms`。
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
    // slot 是时间格子上该拿订单簿的时刻; 被限流时会晚一些才真的去拿, 但格子不跟着挪
    let mut slot = clock.now_ms();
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
                    let saved = store.lock().unwrap().add_frame(round.market_id, recv_ms, reply.updated_ms, &data);
                    match saved {
                        Ok(()) => {
                            summary.frames += 1;
                            since_key = if key { 1 } else { since_key + 1 };
                            last_stored_ms = recv_ms;
                            last_recv_ms = recv_ms;
                            stored = Some(reply.book);
                        }
                        Err(err) => {
                            summary.failures += 1;
                            stored = None; // 这一帧没存上, 下一帧必须是完整的
                            log(&format!("{label} 轮有一帧没存上: {err}"));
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

/// 启动一轮的录制。返回 None 表示不占线程(测试用)。
pub type Launcher = Box<dyn FnMut(RoundInfo) -> Option<JoinHandle<RoundSummary>> + Send>;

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
    running: Vec<(RoundInfo, JoinHandle<RoundSummary>)>,
    next_discovery_ms: i64,
    next_resolve_ms: i64,
    next_prune_ms: i64,
    discovery_failing: bool,
    resolve_failing: bool,
}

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
                let handle = std::thread::Builder::new()
                    .name(format!("round-{}", round.start))
                    .spawn(move || record_round(transport.as_ref(), &store, clock.as_ref(), &settings, &round, &log))
                    .expect("开不了录制线程");
                Some(handle)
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
            running: Vec::new(),
            next_discovery_ms: i64::MIN,
            next_resolve_ms: i64::MIN,
            next_prune_ms: i64::MIN,
            discovery_failing: false,
            resolve_failing: false,
        }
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
        let store = self.store.lock().unwrap();
        let now_s = self.clock.now_ms() / 1000;
        if let Err(err) = store.finish_stale_rounds(&self.settings.series, now_s - 60) {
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
            let slug = format!("{series}-{start}");
            if let Ok(Some(round)) = api::fetch_round(self.transport.as_ref(), &slug, self.interval, META_TIMEOUT) {
                found.push(round);
            }
        }
        if self.discovery_failing {
            self.discovery_failing = false;
            self.say("又能查到轮次了");
        }
        self.next_discovery_ms = now_ms + DISCOVERY_MS;
        let store = self.store.lock().unwrap();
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

    /// 到点的轮次开始录; 录完的做小结。
    fn launch_and_reap(&mut self, now_ms: i64) {
        let due: Vec<RoundInfo> = self
            .known
            .values()
            .filter(|round| {
                now_ms >= round.start * 1000 - self.settings.lead_ms
                    && now_ms < round.end * 1000 + self.settings.tail_ms
                    && !self.launched.contains(&round.start)
            })
            .cloned()
            .collect();
        for round in due {
            self.launched.insert(round.start);
            if let Some(handle) = (self.launch)(round.clone()) {
                self.running.push((round, handle));
            }
        }
        let tail_ms = self.settings.tail_ms;
        self.known.retain(|_, round| round.end * 1000 + tail_ms > now_ms);
        self.launched.retain(|start| self.known.contains_key(start));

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
        let store = self.store.lock().unwrap();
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
        if let Some(result) = saved.as_ref().and_then(|saved| saved.result) {
            line.push_str(&format!(", 结果 {}", result.label()));
        }
        self.say(&line);
    }

    /// 给已经收盘的轮次查结算结果。
    fn resolve(&mut self, now_ms: i64) {
        let series = self.settings.series.clone();
        let now_s = now_ms / 1000;
        let pending = match self.store.lock().unwrap().unresolved(&series, now_s - RESOLVE_GIVE_UP_S, now_s) {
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
        let mut left = Vec::new();
        for round in &pending {
            let fresh = match ended.iter().find(|info| info.start == round.start) {
                Some(info) => Some(info.clone()),
                // 太早的轮次不在这一页里, 单独去问(一次最多问几个, 免得一下子发太多请求)
                None if left.len() < 5 => {
                    let slug = format!("{series}-{}", round.start);
                    api::fetch_round(self.transport.as_ref(), &slug, self.interval, META_TIMEOUT).ok().flatten()
                }
                None => None,
            };
            match fresh {
                Some(info) if info.result.is_some() => self.record_result(&info),
                _ => left.push(round.end),
            }
        }
        self.next_resolve_ms = match left.iter().max() {
            None => now_ms + 1000,
            Some(end) if now_s - end < 120 => now_ms + RESOLVE_FAST_MS,
            Some(_) => now_ms + RESOLVE_SLOW_MS,
        };
    }

    fn record_result(&self, info: &RoundInfo) {
        let label = self.round_label(info.start);
        if let Err(err) = self.store.lock().unwrap().save_round(&self.settings.series, info) {
            self.say(&format!("{label} 轮的结果没记上: {err}"));
            return;
        }
        let result = info.result.map(|result| result.label()).unwrap_or("?");
        match (info.start_price, info.end_price) {
            (Some(from), Some(to)) => self.say(&format!("{label} 轮结果: {result} ({from:.2} → {to:.2})")),
            _ => self.say(&format!("{label} 轮结果: {result}")),
        }
    }

    fn prune(&mut self, now_ms: i64) {
        self.next_prune_ms = now_ms + PRUNE_MS;
        if self.settings.keep_days == 0 {
            return;
        }
        let before = now_ms / 1000 - self.settings.keep_days as i64 * 86_400;
        match self.store.lock().unwrap().prune_frames(&self.settings.series, before) {
            Ok(0) => {}
            Ok(deleted) => self.say(&format!("清理了 {} 天以前的订单簿: {deleted} 帧", self.settings.keep_days)),
            Err(err) => self.say(&format!("清理旧数据出错: {err}")),
        }
    }

    /// 主循环的一步。
    pub fn tick(&mut self) {
        let now_ms = self.clock.now_ms();
        if now_ms >= self.next_discovery_ms {
            self.discover(now_ms);
        }
        self.launch_and_reap(now_ms);
        if now_ms >= self.next_resolve_ms {
            self.resolve(now_ms);
        }
        if now_ms >= self.next_prune_ms {
            self.prune(now_ms);
        }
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
        assert_eq!(summary, RoundSummary { start: START, frames: 306, polls: 306, failures: 0, late: 0, gone: false });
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
        FakeApi::new(
            clock,
            50,
            Box::new(|path, sent| {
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
                Err(ApiError { status: 404, message: format!("HTTP 404: {path}"), reset: None })
            }),
        )
    }

    fn recorder(clock: Arc<FakeClock>, api: Arc<FakeApi>, dir: &TempDir, settings: Settings) -> (Recorder, Arc<Mutex<Store>>, Arc<Mutex<Vec<String>>>) {
        let store = Arc::new(Mutex::new(Store::open(&dir.db()).unwrap()));
        let (log, lines) = collecting_logger();
        let launch: Launcher = Box::new(|_round| None);
        (Recorder::new(api, store.clone(), clock, settings, log, Some(launch)), store, lines)
    }

    #[test]
    fn rounds_are_discovered_launched_and_resolved() {
        let dir = TempDir::new("recorder");
        let clock = FakeClock::at(START * 1000 + 100_000);
        let api = rolling_api(clock.clone());
        let (mut recorder, store, lines) = recorder(clock.clone(), api.clone(), &dir, settings());
        recorder.prepare().unwrap();
        recorder.tick();
        // 正在进行的一轮马上开始录; 下一轮要等到开盘前 20 秒
        assert_eq!(recorder.launched(), vec![START]);
        assert_eq!(store.lock().unwrap().rounds("btc-updown-5m", 0, i64::MAX).unwrap().len(), 4);
        while clock.now_ms() < (START + 300) * 1000 - 20_000 - 250 {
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
        // 录制线程换成马上交差的: 第一轮说有 2 次拿到的盘口比已经录到的还旧, 下一轮一次也没有
        let launch: Launcher = Box::new(|round| {
            let late = if round.start == START { 2 } else { 0 };
            Some(std::thread::spawn(move || RoundSummary { start: round.start, frames: 5, polls: 7, late, ..RoundSummary::default() }))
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
        assert_eq!(done, vec!["08:35 轮录完: 5 帧, 最长缺口 300 秒, 有 2 次拿到的是比已经录到的还旧的盘口(没有存)".to_string()]);
        clock.advance(300_000 - 100_000 - 20_000); // 下一轮开盘前 20 秒: 开始录它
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
