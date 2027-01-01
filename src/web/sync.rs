//! 后台同步: 自动补拉今天(和昨天)新结束的轮次, 以及页面上点"拉取这一天"的任务。
//! 任务一段一段地拉, 每段之前先补今天(和昨天)刚结束的轮次: 补拉很多天的时候, 今天的排行榜照常更新。
//! 刚收盘的轮次先只问最新几笔成交, 平台结算了马上拉全(收盘后十几秒), 没结算的几秒后再问;
//! 收盘后一分半再核对一次, 有晚到的成交就重拉这一轮。
//! 顺带: 设了保留天数的话, 每小时清理一次过期的缓存; 磁盘快满时先不拉新的轮次。
//!
//! 出了毛病都会自己再试, 不用重启(见 [`Block`]、[`Stuck`]): Key 被拒绝、缓存写不进去时先停下, 隔一阵子自动再试,
//! 一次比一次久; 一轮的成交读不懂只跳过这一轮, 别的照拉。卡在哪、为什么、从什么时候起都记着, 给页面和 Telegram 提醒用(见 health.rs)。
//!
//! 平台把市场换到新协议上以后, 老接口读不到那些轮次的成交: 每小时往后看一天, 找到从哪一轮起换的, 那以后的不拉也不存
//! (见 [`Syncer::look_ahead`]); 平时每轮都有成交的市场突然问到 0 笔, 也先不存(见 [`Syncer::doubtful`])。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::cache::Pruned;
use crate::client::Api;
use crate::clock::shift_date;
use crate::dec::Dec;
use crate::error::{Error, Res};
use crate::rank::{self, sync_rounds_tracking, Tracked};
use crate::rounds::{peek_round, round_venue, Venue};
use crate::space::{self, Space};
use crate::util::human_bytes;

use super::engine::Engine;
use super::health::{span_text, Cause, Report, Switch, Trouble};
use super::{
    guarded, locked, Fail, Log, Out, SharedApi, Signal, FRESH_FOR, RECENT_FOR, RETRY_FRESH, RETRY_LATER, RETRY_SOON, VERIFY_AFTER, WEB_MARGIN,
};

/// 页面上要拉的任务, 同时最多有多少个在排队或进行中(页面上一次最多选 30 天; 再多的请求直接拒绝, 不会把排着的挤掉)
pub const MAX_PENDING: usize = 62;
/// 一个任务一段拉多少轮。每段之前先看看今天(和昨天)有没有刚结束的轮次, 有就先拉它们:
/// 一整天要拉好几分钟, 补拉很多天的时候今天的排行榜不用干等。24 轮是两个小时的轮次, 一段大约半分钟到一分钟
pub const CHUNK: usize = 24;
/// 做完的任务留着最近多少个(给页面看结果)
pub const KEEP_FINISHED: usize = 20;
/// 页面上最早可以要求拉多少天以前的数据(更早的没有意义: 白白去问几百次接口)
pub const MAX_DAYS_BACK: i64 = 400;
/// 排行缓存只保留最近多少天, 也可以用这个环境变量给(容器里改启动命令不方便)
pub const KEEP_DAYS_ENV: &str = "PREDICT_CACHE_KEEP_DAYS";
/// 多久看一次磁盘空间(秒)
const SPACE_EVERY: f64 = 10.0;
/// 设了保留天数的话, 多久清理一次过期的缓存(秒)
const TIDY_EVERY: f64 = 3600.0;
/// 清理时一批删多少轮(一批是一个事务; 一轮几十 KB)。删完一批歇一下, 把库让给别的线程
const TIDY_BATCH: usize = 50;
const TIDY_BREATHER: Duration = Duration::from_millis(20);
/// 核对的时候接口出错, 最多再试几次(每次隔 RETRY_SOON 秒)
const VERIFY_TRIES: u32 = 3;
/// Key 被拒绝(401 / 403)以后, 隔多久自动再试(秒), 一次比一次久。多数时候是 Key 真的有问题、要用户换;
/// 也有平台或者中间的网关临时拒绝的, 过一会儿就好了 —— 以前停下就再也不动, 要重启看板
pub const KEY_WAITS: [f64; 6] = [60.0, 120.0, 300.0, 600.0, 1200.0, 1800.0];
/// 缓存写不进去以后, 隔多久再试(秒): 到点先往库里试写一笔, 写得进去才接着拉
pub const STORE_WAITS: [f64; 4] = [30.0, 60.0, 120.0, 300.0];
/// 成交读不懂的轮次, 隔多久再试(秒)
pub const BROKEN_WAITS: [f64; 4] = [300.0, 900.0, 1800.0, 3600.0];
/// 在新协议上成交的轮次: 这一版怎么问都读不了, 隔一天再说
const FOREIGN_WAIT: f64 = 86_400.0;
/// 多久往后看一次有没有要换到新协议的轮次(秒); 轮次提前一天左右就建好了
pub const AHEAD_EVERY: f64 = 3600.0;
/// 往后看多远(秒): 从远到近, 还没建出来的换近一点的
const AHEAD: [i64; 5] = [23 * 3600, 12 * 3600, 4 * 3600, 3600, 0];
/// 已经换过去了的话, 往回找还在老协议上的一轮(秒)
const BEHIND: [i64; 6] = [3600, 4 * 3600, 12 * 3600, 86_400, 3 * 86_400, 7 * 86_400];
/// 换协议以后存下来的轮次(多半是空的), 一次最多核对、清掉多少轮
const FOREIGN_CHECKED: usize = 300;
/// 看一轮之前最近多少轮有没有成交, 判断这个市场平时热不热闹; 至少要有 HOLLOW_SEEN 轮, 每轮都有成交、中间那一轮不少于 HOLLOW_BUSY 笔
const HOLLOW_LOOK: usize = 20;
const HOLLOW_SEEN: usize = 10;
const HOLLOW_BUSY: i64 = 20;
/// 问到 0 笔的轮次, 收盘这么久(秒)以后还是 0 笔就当真的没人交易, 照存
const HOLLOW_HOLD: i64 = 86_400;
/// 后台线程这么久(秒)没动静算卡住了
const SILENT_AFTER: f64 = 900.0;
/// 看板启动以后, 接口一次都没连上满这么久(秒)就说出来: 正常的话第一个请求一两秒就有回答
pub const UNREACHED_AFTER: f64 = 5.0;
/// 没存下来的轮次最多记多少个
const MAX_STUCK: usize = 2000;
/// 读不懂的轮次在 /api/status 里最多列几个
const BROKEN_SHOWN: usize = 5;

#[derive(Clone, Debug, PartialEq)]
struct Job {
    id: i64,
    date: Date,
    kind: &'static str,
    state: &'static str,
    done: usize,
    total: usize,
    fetched: i64,
    failed: i64,
    error: Option<String>,
}

impl Job {
    /// 还没做完(在排队, 或者正在做)。
    fn unfinished(&self) -> bool {
        matches!(self.state, "queued" | "running")
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "date": self.date.to_string(),
            "kind": self.kind,
            "state": self.state,
            "done": self.done,
            "total": self.total,
            "fetched": self.fetched,
            "failed": self.failed,
            "error": self.error,
        })
    }
}

/// 同步停下了(Key 被拒绝、缓存写不进去): 为什么, 什么时候自动再试。
#[derive(Clone, Debug)]
struct Block {
    /// [`Cause::Key`] 或 [`Cause::Store`]
    cause: Cause,
    reason: String,
    /// 从什么时候起
    since: f64,
    /// 最近一次不行是什么时候
    at: f64,
    /// 到这时候自动再试
    until: f64,
    /// 连着不行几次了
    tries: u32,
}

/// 该有结果、却没存下来的一轮: 为什么、从什么时候起、连着几次了。
#[derive(Clone, Debug)]
struct Stuck {
    cause: Cause,
    since: f64,
    tries: u32,
    reason: String,
}

/// 后台线程的动静。
#[derive(Default)]
struct Pulse {
    /// 上一次有动静(转了一圈、拉完了一轮)是什么时候; 线程没跑起来过是 0
    beat: f64,
    /// 一直出错(意料之外的毛病、读不了缓存): 从什么时候起, 最近的原因, 连着几次
    crash: Option<(f64, String, u32)>,
    /// 磁盘快满了、先不拉新的, 从什么时候起
    held_since: Option<f64>,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    /// 停下了的原因(到点自动再试)
    blocked: Option<Block>,
    counter: i64,
}

/// 问过的轮次 -> 问的时候最新那笔成交(见 [`Syncer::screen`])
type Newest = HashMap<i64, Option<String>>;

/// 一轮刚收盘就拉下来了: 到 `due` 再问一次最新那笔成交, 已经不是 `newest` 了(收盘后又冒出来成交)就重拉这一轮。
#[derive(Clone, Debug)]
struct Check {
    due: f64,
    newest: Option<String>,
    /// 核对的时候接口出错, 已经又试了几次
    tries: u32,
}

impl Queue {
    /// 排一个任务。页面上要拉的(manual)排着的和正在做的已经太多时不排(返回 `None`);
    /// 自动的不受这个限制: 它们一排上就做(见 [`Syncer::step`]、[`Syncer::catch_up`]), 不会越积越多。
    /// 腾地方时只丢做完了的(最早的先丢): 排着的、正在做的一个都不能丢 —— 丢了它就永远不会被做, 页面上的进度也没了着落。
    fn add(&mut self, day: Date, kind: &'static str) -> Option<Job> {
        if kind == "manual" && self.jobs.iter().filter(|job| job.unfinished()).count() >= MAX_PENDING {
            return None;
        }
        self.counter += 1;
        let job = Job { id: self.counter, date: day, kind, state: "queued", done: 0, total: 0, fetched: 0, failed: 0, error: None };
        self.jobs.push(job.clone());
        let mut extra = self.jobs.iter().filter(|job| !job.unfinished()).count().saturating_sub(KEEP_FINISHED);
        self.jobs.retain(|job| {
            let drop = extra > 0 && !job.unfinished();
            extra -= usize::from(drop);
            !drop
        });
        Some(job)
    }

    fn update(&mut self, id: i64, change: impl FnOnce(&mut Job)) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            change(job);
        }
    }
}

/// 看板启动以后接口(或者只是成交接口)一次都没通过、已经满 [`UNREACHED_AFTER`] 秒的: (多久了, 怎么说)。
pub fn unreached(api: &dyn Api) -> Option<(f64, String)> {
    let silence = api.silent().filter(|silence| silence.lasted >= UNREACHED_AFTER)?;
    let what = if silence.trades_only { "还没从 Predict 接口拉到过成交" } else { "还没连上 Predict 接口" };
    Some((silence.lasted, format!("{what}({})", silence.reason.as_deref().unwrap_or("一直没有回应"))))
}

#[derive(Clone)]
pub struct Settings {
    pub rebate_rate: Dec,
    pub workers: usize,
    /// 自动补拉今天往前几天; -1 表示不自动拉
    pub auto_days: i64,
    /// 缓存只保留最近几天(含今天); 0 表示一直留着
    pub keep_days: i64,
    pub margin: i64,
    pub pause: f64,
}

impl Settings {
    pub fn new(rebate_rate: Dec) -> Settings {
        Settings { rebate_rate, workers: rank::DEFAULT_WORKERS as usize, auto_days: 1, keep_days: 0, margin: WEB_MARGIN, pause: 60.0 }
    }
}

/// 看缓存眼下还有多少空间(测试里换成假的)。
pub type SpaceProbe = Box<dyn Fn() -> Option<Space> + Send + Sync>;
pub type SettledHook = Arc<dyn Fn() + Send + Sync>;
pub type EarlyTieHook = Arc<dyn Fn(&str, i64, i64, Option<f64>, Option<f64>) + Send + Sync>;

pub struct Syncer {
    engine: Arc<Engine>,
    api: SharedApi,
    settings: Settings,
    log: Log,
    queue: Mutex<Queue>,
    /// 轮次开始时间 -> 什么时候之后再试
    retry: Mutex<HashMap<i64, f64>>,
    /// 轮次开始时间 -> 什么时候再核对一次(刚收盘就拉下来的轮次)
    checks: Mutex<HashMap<i64, Check>>,
    halt: AtomicBool,
    signal: Signal,
    space: SpaceProbe,
    /// 非主市场的自动历史补拉在限流额度较低时礼让主市场和刚收盘轮次
    yield_backfill: bool,
    on_settled: Option<SettledHook>,
    on_early_tie: Option<EarlyTieHook>,
    /// 磁盘快满了: 先不拉新的轮次
    held: AtomicBool,
    /// (下一次看磁盘空间的时间, 下一次清理过期缓存的时间)
    next: Mutex<(f64, f64)>,
    /// 没存下来的轮次(开始时间 -> 为什么)
    stuck: Mutex<BTreeMap<i64, Stuck>>,
    pulse: Mutex<Pulse>,
    /// 从哪一轮起换到了看板读不了的协议上
    switch: Mutex<Option<Switch>>,
    /// 换协议以后存下来的轮次核对过了没有(核对过的那一次换协议的 at)
    swept: Mutex<Option<i64>>,
    /// 下一次往后看(有没有要换协议的)是什么时候
    ahead: Mutex<f64>,
    /// 接口最近一次认这个 Key 是什么时候(各个市场共用): 一个市场的 Key 停着, 别的市场通了就不用等到点
    key_ok: Arc<Mutex<f64>>,
}

impl Syncer {
    /// 它是照什么设置起的。
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn new(engine: Arc<Engine>, api: SharedApi, settings: Settings, log: Log) -> Syncer {
        let cache = engine.cache.clone();
        // 上次运行时还没来得及核对的轮次(刚收盘就拉下来的): 接着核对, 不然重启前没等到的晚到成交就一直漏着
        let mut checks = HashMap::new();
        match cache.round_checks(&engine.series) {
            Ok(saved) => {
                for (start, due, newest, tries) in saved {
                    checks.insert(start, Check { due, newest, tries });
                }
            }
            Err(err) => log(&format!("[注意] 读不出上次还没核对的轮次(刚收盘就拉下来的那几轮可能漏了晚到的成交): {err}")),
        }
        Syncer {
            engine,
            api,
            settings,
            log,
            queue: Mutex::default(),
            retry: Mutex::default(),
            checks: Mutex::new(checks),
            halt: AtomicBool::new(false),
            signal: Signal::new(),
            space: Box::new(move || cache.space()),
            yield_backfill: false,
            on_settled: None,
            on_early_tie: None,
            held: AtomicBool::new(false),
            next: Mutex::new((f64::MIN, f64::MIN)),
            stuck: Mutex::default(),
            pulse: Mutex::default(),
            switch: Mutex::default(),
            swept: Mutex::default(),
            ahead: Mutex::new(f64::MIN),
            key_ok: Arc::new(Mutex::new(f64::MIN)),
        }
    }

    /// 和别的市场共用"接口最近一次认这个 Key 是什么时候"。
    pub fn with_key_ok(mut self, key_ok: Arc<Mutex<f64>>) -> Syncer {
        self.key_ok = key_ok;
        self
    }

    /// 非主市场的历史自动补拉是否礼让限流额度(刚收盘轮次与手动任务不受限制)。
    pub fn with_yield_backfill(mut self, yield_backfill: bool) -> Syncer {
        self.yield_backfill = yield_backfill;
        self
    }

    /// 挂接新结算与早鸟平局通知回调。
    pub fn with_hooks(mut self, on_settled: Option<SettledHook>, on_early_tie: Option<EarlyTieHook>) -> Syncer {
        self.on_settled = on_settled;
        self.on_early_tie = on_early_tie;
        self
    }

    /// 换一个看空间的办法(测试用)。
    #[cfg(test)]
    pub fn with_space(mut self, probe: SpaceProbe) -> Syncer {
        self.space = probe;
        self
    }

    /// 是不是因为磁盘快满了, 暂时不拉新的轮次。
    pub fn held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// 同步停着(Key 被拒绝、缓存写不进去), 还没到自动再试的时候。
    fn blocked(&self) -> bool {
        let now = self.engine.now();
        let key_ok = *locked(&self.key_ok);
        locked(&self.queue).blocked.as_ref().is_some_and(|block| {
            // 别的市场刚刚通了(同一个 Key): 马上再试。只有这个市场不让读的话, 试过两次以后就按自己的间隔来
            let released = block.cause == Cause::Key && block.tries <= 2 && key_ok > block.at;
            now < block.until && !released
        })
    }

    /// 先停下, 过一阵子自动再试。同一个原因连着不行的, 一次比一次隔得久, "从什么时候起"不变; 原因变了才说一声。
    fn block(&self, cause: Cause, reason: &str) {
        let now = self.engine.now();
        let waits: &[f64] = if cause == Cause::Key { &KEY_WAITS } else { &STORE_WAITS };
        let (wait, news) = {
            let mut queue = locked(&self.queue);
            let before = queue.blocked.take().filter(|block| block.cause == cause);
            let (since, tries) = before.as_ref().map_or((now, 1), |block| (block.since, block.tries.saturating_add(1)));
            let wait = waits[(tries as usize - 1).min(waits.len() - 1)];
            let news = before.is_none_or(|block| block.reason != reason);
            queue.blocked = Some(Block { cause, reason: reason.to_string(), since, at: now, until: now + wait, tries });
            (wait, news)
        };
        if news {
            let most = span_text(waits[waits.len() - 1]);
            (self.log)(&format!("[注意] 同步先停下: {reason}(过 {wait:.0} 秒自动再试, 还不行就隔久一点, 最多隔 {most})"));
        }
    }

    /// 这个毛病好了: 接着拉。
    fn unblock(&self, cause: Cause) {
        let ended = {
            let mut queue = locked(&self.queue);
            let mine = queue.blocked.as_ref().is_some_and(|block| block.cause == cause);
            if mine { queue.blocked.take() } else { None }
        };
        if let Some(block) = ended {
            (self.log)(&format!("同步恢复了(停了 {}), 接着拉缺的轮次", span_text(self.engine.now() - block.since)));
        }
    }

    /// 接口认这个 Key。
    fn accepted(&self) {
        *locked(&self.key_ok) = self.engine.now();
        self.unblock(Cause::Key);
    }

    /// 后台线程有动静。
    fn beat(&self) {
        locked(&self.pulse).beat = self.engine.now();
    }

    /// 这一轮收盘的时刻。
    fn closed(&self, start: i64) -> f64 {
        (start + self.engine.interval) as f64
    }

    /// 这一轮在运行窗口里怎么称呼: 当地的开盘时间。
    fn label(&self, start: i64) -> String {
        self.engine.zone.format(start.saturating_mul(1_000_000), "%Y-%m-%d %H:%M")
    }

    /// 拉取要用到的东西(现在的时刻每次现取)。
    fn work(&self) -> rank::Sync<'_> {
        let engine = &self.engine;
        rank::Sync {
            cache: &engine.cache,
            api: self.api.as_ref(),
            series: &engine.series,
            interval: engine.interval,
            rebate_rate: &self.settings.rebate_rate,
            now_ts: engine.now(),
            workers: self.settings.workers,
        }
    }

    fn advice(&self) -> String {
        if self.settings.keep_days > 0 {
            format!("可以把 {KEEP_DAYS_ENV}(排行缓存保留天数)调小, 或者换一块大一点的盘")
        } else {
            format!("可以设 {KEEP_DAYS_ENV}(排行缓存只保留最近几天), 或者换一块大一点的盘")
        }
    }

    /// 看一眼磁盘(最多每 10 秒一次): 快见底了就先不拉新的轮次(每一轮要存几十 KB), 有空间了再接着拉; 各说一次。
    /// 只停这一样: 观察列表、退出登录这些小的写入照常, 剩下的一点空间留给它们。
    fn watch_space(&self) {
        let now = self.engine.now();
        {
            let mut next = locked(&self.next);
            if now < next.0 {
                return;
            }
            next.0 = now + SPACE_EVERY;
        }
        let space = (self.space)();
        let was = self.held();
        let held = space::hold(was, space);
        self.held.store(held, Ordering::SeqCst);
        if held != was {
            locked(&self.pulse).held_since = held.then_some(now);
        }
        match space {
            Some(space) if held && !was => (self.log)(&format!(
                "[注意] 磁盘能写的空间只剩 {} 了: 先不拉新的轮次(已经缓存的照常能看), 腾出空间以后自动接着拉。{}",
                human_bytes(space.room()),
                self.advice()
            )),
            Some(space) if was && !held => (self.log)(&format!("磁盘有空间了(能写 {}), 接着拉新的轮次", human_bytes(space.room()))),
            _ => {}
        }
    }

    // -- 清理 --------------------------------------------------------------- //
    /// 设了保留天数的话: 到点(每小时)清理一次过期的缓存。
    pub fn tidy_if_due(&self) {
        if self.settings.keep_days <= 0 {
            return;
        }
        let now = self.engine.now();
        {
            let mut next = locked(&self.next);
            if now < next.1 {
                return;
            }
            next.1 = now + TIDY_EVERY;
        }
        if let Err(err) = self.tidy() {
            (self.log)(&format!("[注意] 清理过期的缓存出错(一小时后再试): {err}"));
        }
    }

    /// 只保留最近 `keep_days` 天(含今天)的缓存, 更早的一批批删掉; 删了东西就说一声。
    ///
    /// - 自动补拉的那几天一定留着(保留天数设得比 --backfill 还短时按 --backfill 算), 不然删了马上又拉回来;
    /// - 刚在页面上点"拉取这一天"拉回来的旧日子, 至少留一天([`Cache::prune_before`](crate::cache::Cache::prune_before));
    /// - 删掉的轮次哪天想看了, 在页面上点"拉取这一天"重新拉。
    pub fn tidy(&self) -> Out<Pruned> {
        if self.settings.keep_days <= 0 {
            return Ok(Pruned::default());
        }
        let engine = &self.engine;
        let keep = self.settings.keep_days.max(self.settings.auto_days + 1);
        let first_kept = shift_date(engine.today(), -(keep - 1)).ok_or_else(|| Fail::internal("日期超出了能表示的范围"))?;
        let before = engine.zone.day_start_plus(first_kept, 0).ok_or_else(|| Fail::internal("日期超出了能表示的范围"))?;
        let before = before.div_euclid(1_000_000);
        let fetched_before = (engine.now() - 86_400.0).floor() as i64;
        let mut total = Pruned::default();
        loop {
            let batch = engine.cache.prune_before(&engine.series, before, fetched_before, TIDY_BATCH)?;
            total.add(batch);
            if !batch.more || self.halt.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(TIDY_BREATHER);
        }
        if total.rounds > 0 || total.pairs > 0 {
            let pairs = if total.pairs > 0 { format!(", {} 条对手方数据", total.pairs) } else { String::new() };
            (self.log)(&format!("清理了 {first_kept} 以前的排行缓存: {} 轮{pairs}(保留最近 {keep} 天)", total.rounds));
        }
        Ok(total)
    }

    // -- 任务 --------------------------------------------------------------- //
    /// 这一天里已经结束、可以去拉、但还没缓存的轮次。patient 为 false 时不管"过一会儿再试"的限制。
    /// 换到新协议以后的不算: 看板读不了, 问多少次都没用。
    pub fn pending(&self, day: Date, patient: bool) -> Out<Vec<i64>> {
        let engine = &self.engine;
        let now = engine.now();
        let readable = locked(&self.switch).as_ref().map_or(i64::MAX, |switch| switch.at);
        let ended: Vec<i64> = engine
            .slots(day)?
            .iter()
            .copied()
            .filter(|start| *start < readable && (start + engine.interval + self.settings.margin) as f64 <= now)
            .collect();
        let cached = engine.cache.cached_starts(&engine.series, &ended)?;
        let retry = locked(&self.retry);
        Ok(ended
            .into_iter()
            .filter(|start| !cached.contains(start) && !(patient && retry.get(start).copied().unwrap_or(0.0) > now))
            .collect())
    }

    /// 排一个"拉取这一天"的任务; 这一天已经有任务在排队或进行中时直接返回那个任务。
    pub fn request(&self, day: Date) -> Out<Value> {
        let today = self.engine.today();
        if day > today {
            return Err(Fail::bad("这一天还没到"));
        }
        if shift_date(today, -MAX_DAYS_BACK).is_some_and(|earliest| day < earliest) {
            return Err(Fail::bad(format!("页面上最早只能拉 {MAX_DAYS_BACK} 天以前的数据; 更早的请用命令行 predict rank --date")));
        }
        if self.held() {
            return Err(Fail::bad("磁盘快满了, 先不拉新的数据; 腾出空间以后再试(看板的运行窗口里有说明)"));
        }
        let snapshot = {
            let mut queue = locked(&self.queue);
            if let Some(job) = queue.jobs.iter().find(|job| job.date == day && job.unfinished()) {
                return Ok(job.json());
            }
            let Some(job) = queue.add(day, "manual") else {
                return Err(Fail::bad(format!("已经有 {MAX_PENDING} 天在排队拉取了, 等它们做完一些再加")));
            };
            if let Some(block) = &mut queue.blocked {
                block.until = self.engine.now(); // 用户主动要拉, 马上再试一次
            }
            job.json()
        };
        self.signal.wake();
        Ok(snapshot)
    }

    /// 给页面看的: 排着的和正在做的全部, 加上最近做完的 6 个(都按排进来的先后)。
    /// `blocked` 是停下了的原因(正在再试的时候是 null), `retryAt` 是什么时候自动再试; `broken` 是读不懂的轮次。
    pub fn status(&self) -> Value {
        let now = self.engine.now();
        let (broken, broken_count) = {
            let stuck = locked(&self.stuck);
            let mine = || stuck.iter().rev().filter(|(_, item)| item.cause == Cause::Data);
            let shown: Vec<Value> = mine().take(BROKEN_SHOWN).map(|(start, item)| json!({"start": start, "reason": item.reason})).collect();
            (shown, mine().count())
        };
        let queue = locked(&self.queue);
        let waiting = queue.blocked.as_ref().filter(|block| now < block.until);
        let finished = queue.jobs.iter().filter(|job| !job.unfinished()).count();
        let mut skip = finished.saturating_sub(6);
        let shown = queue.jobs.iter().filter(|job| {
            let hide = skip > 0 && !job.unfinished();
            skip -= usize::from(hide);
            !hide
        });
        json!({
            "enabled": true,
            "blocked": waiting.map(|block| block.reason.as_str()),
            "retryAt": waiting.map(|block| block.until as i64),
            "broken": broken,
            "brokenCount": broken_count,
            // 磁盘快满了, 暂时不拉新的轮次
            "held": self.held(),
            "jobs": shown.map(Job::json).collect::<Vec<_>>(),
        })
    }

    /// 这个市场更新到哪了, 有没有卡住(给页面和 Telegram 提醒用, 见 health.rs)。
    pub fn report(&self) -> Report {
        let engine = &self.engine;
        let latest = engine.cache.last_settled(&engine.series).ok().flatten();
        Report { latest, trouble: self.trouble(latest), switch: locked(&self.switch).clone() }
    }

    /// 为什么没有新结果; 在正常走的话是 `None`。`latest`: 存下来的最新一轮。
    fn trouble(&self, latest: Option<i64>) -> Option<Trouble> {
        let now = self.engine.now();
        if let Some(block) = &locked(&self.queue).blocked {
            let retry_at = Some(block.until).filter(|until| *until > now);
            return Some(Trouble { cause: block.cause, since: block.since, reason: block.reason.clone(), retry_at });
        }
        {
            let pulse = locked(&self.pulse);
            if let Some(since) = pulse.held_since {
                let reason = "磁盘快满了, 先不拉新的轮次; 腾出空间以后自动接着拉".to_string();
                return Some(Trouble { cause: Cause::Disk, since, reason, retry_at: None });
            }
            if let Some((since, reason, tries)) = &pulse.crash {
                if *tries >= 2 {
                    return Some(Trouble { cause: Cause::Stuck, since: *since, reason: format!("后台同步一直出错: {reason}"), retry_at: None });
                }
            }
            if pulse.beat > 0.0 && now - pulse.beat >= SILENT_AFTER {
                let reason = format!("后台同步的线程 {} 没有动静了", span_text(now - pulse.beat));
                return Some(Trouble { cause: Cause::Stuck, since: pulse.beat, reason, retry_at: None });
            }
        }
        if let Some(switch) = locked(&self.switch).as_ref().filter(|switch| self.closed(switch.at) <= now) {
            let reason = format!("从 {} 开盘的一轮起换到 Predict 新协议({})上成交了, 这一版看板读不了", self.label(switch.at), switch.protocol);
            return Some(Trouble { cause: Cause::Protocol, since: self.closed(switch.at), reason, retry_at: None });
        }
        if self.settings.auto_days < 0 {
            return None; // 不自动拉: 没有"停更"这回事
        }
        // 看板启动以后接口一次都没通过: 存下来的全是以前的, 不用等缺的轮次一批批都拉失败了再说
        if let Some((lasted, what)) = unreached(self.api.as_ref()) {
            return Some(Trouble { cause: Cause::Unreached, since: now - lasted, reason: format!("看板启动以后{what}"), retry_at: None });
        }
        // 比存下来的最新一轮还新、却没存下来的: 老的某一轮读不出来不算停更
        let stuck = locked(&self.stuck);
        let ahead = || stuck.range(latest.map_or(i64::MIN, |latest| latest + 1)..).map(|(_, item)| item);
        let main = ahead().rev().find(|item| item.cause != Cause::Unsettled).or_else(|| ahead().next_back())?;
        let since = ahead().map(|item| item.since).fold(f64::INFINITY, f64::min);
        Some(Trouble { cause: main.cause, since, reason: main.reason.clone(), retry_at: None })
    }

    /// 记下(或者划掉)这一批轮次里没存下来的, 返回各轮该隔多久再试(秒)。没存下来、这里又没说的, 照原来的规矩等。
    fn note_stuck(&self, starts: &[i64], cached: &HashSet<i64>, tracked: &Tracked<'_>) -> HashMap<i64, f64> {
        let now = self.engine.now();
        let mut found: HashMap<i64, (Cause, String)> = HashMap::new();
        for (start, reason) in &tracked.failed {
            found.insert(*start, (Cause::Api, format!("接口出错: {reason}")));
        }
        for (start, reason) in &tracked.broken {
            found.insert(*start, (Cause::Data, format!("{} 开盘的一轮成交读不懂: {reason}", self.label(*start))));
        }
        for start in &tracked.hollow {
            let reason = "平时每轮都有成交, 现在一笔都没问到, 先不存(可能是接口没给, 或者换了新协议)".to_string();
            found.insert(*start, (Cause::Empty, reason));
        }
        for (start, protocol) in &tracked.foreign {
            found.insert(*start, (Cause::Protocol, format!("在 Predict 新协议({protocol})上成交, 这一版看板读不了")));
        }
        let mut waits = HashMap::new();
        let mut stuck = locked(&self.stuck);
        for start in starts {
            if cached.contains(start) || tracked.absent.contains(start) {
                stuck.remove(start);
                continue;
            }
            let (cause, reason) = found
                .remove(start)
                .unwrap_or_else(|| (Cause::Unsettled, format!("平台还没给出 {} 开盘那一轮的结果", self.label(*start))));
            let since = if cause == Cause::Unsettled { self.closed(*start) } else { now };
            let item = stuck.entry(*start).or_insert_with(|| Stuck { cause, since, tries: 0, reason: String::new() });
            if item.cause != cause {
                *item = Stuck { cause, since: item.since.min(since), tries: 0, reason: String::new() };
            }
            item.tries = item.tries.saturating_add(1);
            item.reason = reason;
            match cause {
                Cause::Data => {
                    waits.insert(*start, BROKEN_WAITS[(item.tries as usize - 1).min(BROKEN_WAITS.len() - 1)]);
                }
                Cause::Protocol => {
                    waits.insert(*start, FOREIGN_WAIT);
                }
                _ => {}
            }
        }
        while stuck.len() > MAX_STUCK {
            stuck.pop_first();
        }
        waits
    }

    // -- 干活 --------------------------------------------------------------- //
    /// 缓存写不进去停着的: 到点先往库里试写一笔, 写得进去才接着拉(不然白拉一轮, 还是存不下)。
    fn store_ready(&self) -> bool {
        if !locked(&self.queue).blocked.as_ref().is_some_and(|block| block.cause == Cause::Store) {
            return true;
        }
        if self.blocked() {
            return false;
        }
        match self.engine.cache.probe_write() {
            Ok(()) => {
                self.unblock(Cause::Store);
                true
            }
            Err(err) => {
                self.block(Cause::Store, &err.to_string());
                false
            }
        }
    }

    /// 做一件事: 先做排队的任务(每拉一段之前先补今天、昨天刚结束的轮次), 没有就看今天、昨天有没有新结束的轮次。
    /// 停着等的时候(Key 被拒绝、缓存写不进去)什么都不做, 排着的留着, 好了接着做。返回是否做了事。
    pub fn step(&self) -> Out<bool> {
        self.beat();
        self.watch_space();
        if self.held() || !self.store_ready() {
            return Ok(false);
        }
        self.verify();
        if self.blocked() {
            return Ok(false);
        }
        let mut job = locked(&self.queue).jobs.iter().find(|job| job.state == "queued").cloned();
        if job.is_none() {
            if self.settings.auto_days < 0 {
                return Ok(false);
            }
            let today = self.engine.today();
            for back in 0..=self.settings.auto_days {
                let Some(day) = shift_date(today, -back) else {
                    continue;
                };
                if !self.pending(day, true)?.is_empty() {
                    // 自动任务不占排队的名额, 一定排得进去
                    job = locked(&self.queue).add(day, "auto");
                    break;
                }
            }
        }
        let Some(job) = job else {
            return Ok(false);
        };
        self.run_job(&job)?;
        Ok(true)
    }

    fn update(&self, id: i64, change: impl FnOnce(&mut Job)) {
        locked(&self.queue).update(id, change);
    }

    /// 比 `than` 新的那一两天(今天; 自动补拉昨天的话还有昨天)有刚结束、还没拉的轮次的话, 先拉它们(今天的先拉)。
    /// 在拉一个任务的每一段之前做(见 [`Syncer::fetch_in_parts`]); 这里排的自动任务不占排队的名额, 排上就做。
    /// 和自动补拉一样: 不自动拉(--backfill -1)时不做(下面一天都不看), API Key 有问题时不做。
    /// (磁盘快满时任务根本不会开始, 见 [`Syncer::step`])
    /// 到点的核对也在这时候做(见 [`Syncer::verify`]), 不用等排着的拉完。
    fn catch_up(&self, than: Date) -> Out<()> {
        self.verify();
        let today = self.engine.today();
        for back in 0..=self.settings.auto_days.min(1) {
            if self.halt.load(Ordering::Relaxed) || self.blocked() {
                return Ok(());
            }
            let Some(day) = shift_date(today, -back).filter(|day| *day > than) else {
                continue;
            };
            if self.pending(day, true)?.is_empty() {
                continue;
            }
            let Some(job) = locked(&self.queue).add(day, "auto") else {
                continue;
            };
            self.run_job(&job)?;
        }
        Ok(())
    }

    /// 把一个任务的这些轮次一段一段地拉下来, 每段之前先补今天(和昨天)刚结束的轮次。没存下来的和原因记进 `tracked`。
    /// 返回(新拉到的轮数, 失败的轮数)。
    fn fetch_in_parts(&self, id: i64, date: Date, starts: &[i64], manual: bool, tracked: &mut Tracked<'_>) -> Res<(i64, i64)> {
        let engine = &self.engine;
        let (mut fetched, mut failed) = (0, 0);
        let mut ahead = true;
        for (index, part) in starts.chunks(CHUNK).enumerate() {
            if ahead {
                if let Err(err) = self.catch_up(date) {
                    // 这个任务剩下的段就不再先补了(免得每段都说一遍), 拉完它以后照常补
                    ahead = false;
                    (self.log)(&format!("[注意] 先拉今天新结束的轮次时出错, 等 {date} 拉完再拉: {err}"));
                }
            }
            if self.halt.load(Ordering::Relaxed) {
                return Err(Error::Cancelled(engine.series.to_string()));
            }
            let before = index * CHUNK;
            let now = engine.now();
            let has_fresh = part.iter().any(|&start| self.closed(start) + RECENT_FOR as f64 > now);
            let report = {
                let mut progress = |done: usize, _total: usize| {
                    self.beat();
                    self.update(id, |job| job.done = before + done);
                };
                let mut pull = || sync_rounds_tracking(&self.work(), part, None, Some(&mut progress), Some(&self.halt), Some(&mut *tracked));
                if self.yield_backfill && !manual && !has_fresh { crate::client::yielding(pull)? } else { pull()? }
            };
            fetched += report.fetched;
            failed += report.failed;
            if report.fetched > 0 {
                if let Some(hook) = &self.on_settled {
                    hook();
                }
            }
        }
        Ok((fetched, failed))
    }

    /// 一轮结算了、却一笔成交都没问到, 要不要先存疑: 这个市场平时每轮都有不少成交, 后面也还没有哪一轮有成交
    /// (多半是接口没给, 或者换到老接口看不到的新协议上了, 不是真的没人交易)。存下来就一直是空的, 所以先不存, 过一会儿再问;
    /// 后面的轮次有成交了, 或者收盘满一天了, 就当真的没人交易。缓存读不出来时不拦。
    fn doubtful(&self, start: i64) -> bool {
        let engine = &self.engine;
        if self.closed(start) + HOLLOW_HOLD as f64 <= engine.now() || engine.cache.traded_after(&engine.series, start).unwrap_or(true) {
            return false;
        }
        let mut before = engine.cache.events_before(&engine.series, start, HOLLOW_LOOK).unwrap_or_default();
        before.sort_unstable();
        before.len() >= HOLLOW_SEEN && before[0] > 0 && before[before.len() / 2] >= HOLLOW_BUSY
    }

    /// 刚收盘(不到 RECENT_FOR 秒)的轮次先只问最新的几笔成交([`peek_round`], 一次几 KB): 平台还没结算、
    /// 或者最新的成交挂单明细还没写全的, 这次先不拉(结算前算不出盈亏, 拉了也是白下载几千笔成交), 留给下一次。
    /// 返回 (这次要拉全的轮次, 问过的轮次 -> 问的时候最新那笔成交)。
    /// 问的时候接口出错(Key 有问题除外)就照常拉全: 和以前一样, 拉的时候还出错就算这一轮失败。
    fn screen(&self, starts: &[i64]) -> Res<(Vec<i64>, Newest)> {
        let engine = &self.engine;
        let (mut ready, mut peeked) = (Vec::with_capacity(starts.len()), Newest::new());
        for &start in starts {
            if self.closed(start) + RECENT_FOR as f64 <= engine.now() {
                ready.push(start);
                continue;
            }
            if self.halt.load(Ordering::Relaxed) {
                return Err(Error::Cancelled(engine.series.to_string()));
            }
            self.beat();
            match peek_round(self.api.as_ref(), &engine.series, start) {
                Ok(peek) => {
                    self.accepted();
                    if let Some((sp, ep)) = peek.tie {
                        if let Some(hook) = &self.on_early_tie {
                            hook(&engine.series, start, engine.interval, sp, ep);
                        }
                    }
                    if peek.ready() {
                        peeked.insert(start, peek.newest);
                        ready.push(start);
                    }
                }
                Err(Error::Api(err)) if matches!(err.status, 401 | 403) => return Err(Error::Api(err)),
                Err(_) => ready.push(start),
            }
        }
        Ok((ready, peeked))
    }

    /// 记下一轮要(再)核对: 也存进缓存, 看板重启了接着核对。
    fn keep_check(&self, start: i64, check: Check) {
        if let Err(err) = self.engine.cache.save_round_check(&self.engine.series, start, check.due, check.newest.as_deref(), check.tries) {
            (self.log)(&format!("[注意] 要再核对的轮次没能存下来(看板重启的话就不核对了): {err}"));
        }
        locked(&self.checks).insert(start, check);
    }

    /// 这一轮核对完了(或者不再核对了)。
    fn forget_check(&self, start: i64) {
        if let Err(err) = self.engine.cache.drop_round_check(&self.engine.series, start) {
            (self.log)(&format!("[注意] 核对完的轮次没能从缓存里划掉(看板重启时会再核对一次): {err}"));
        }
    }

    /// 到点的核对(见 [`Check`]): 再问一次最新那笔成交, 和拉的时候问到的不一样(收盘后又冒出来成交), 就重拉这一轮。
    /// 接口出错就过一会儿再试, 最多再试 VERIFY_TRIES 次; Key 被拒绝、缓存写不进去的时候先不核对, 等好了再说。
    fn verify(&self) {
        let now = self.engine.now();
        let due: Vec<(i64, Check)> = {
            let mut checks = locked(&self.checks);
            let starts: Vec<i64> = checks.iter().filter(|(_, check)| check.due <= now).map(|(start, _)| *start).collect();
            starts.into_iter().filter_map(|start| Some((start, checks.remove(&start)?))).collect()
        };
        for (start, check) in due {
            if self.halt.load(Ordering::Relaxed) || self.blocked() {
                locked(&self.checks).insert(start, check); // 留着, 以后再核对
                continue;
            }
            self.beat();
            let failure = match self.verify_one(start, &check) {
                Ok(true) => {
                    self.accepted();
                    self.forget_check(start);
                    continue;
                }
                Ok(false) => "重拉的时候接口出错, 或者一笔成交都没给".to_string(),
                Err(Error::Cancelled(_)) => {
                    locked(&self.checks).insert(start, check);
                    continue;
                }
                Err(Error::Api(err)) => {
                    if matches!(err.status, 401 | 403) {
                        self.block(Cause::Key, &err.to_string());
                    }
                    err.to_string()
                }
                Err(err) => {
                    // 缓存写不进去: 不是这一轮的毛病, 好了再核对
                    self.block(Cause::Store, &err.to_string());
                    locked(&self.checks).insert(start, check);
                    continue;
                }
            };
            let again = check.tries < VERIFY_TRIES;
            let next = if again { "过一会儿再试" } else { "不再核对了" };
            (self.log)(&format!("[注意] 核对 {} 这一轮时出错({next}): {failure}", self.label(start)));
            if again {
                let due = self.engine.now() + RETRY_SOON;
                self.keep_check(start, Check { due, tries: check.tries + 1, ..check });
            } else {
                self.forget_check(start);
            }
        }
    }

    /// 核对一轮: 最新那笔成交没变, 就核对完了(返回 true); 变了就重拉这一轮(覆盖缓存里的), 重拉时接口出错返回 false。
    /// 拉的时候有成交、现在一笔都没有的, 是接口没给: 不拿空的盖掉已经存好的(也返回 false, 过一会儿再问)。
    fn verify_one(&self, start: i64, check: &Check) -> Res<bool> {
        let peek = peek_round(self.api.as_ref(), &self.engine.series, start)?;
        if peek.newest == check.newest {
            return Ok(true);
        }
        let had_trades = |_: i64| check.newest.is_some();
        let mut tracked = Tracked { doubt: Some(&had_trades), ..Tracked::default() };
        let report = sync_rounds_tracking(&self.work(), &[start], None, None, Some(&self.halt), Some(&mut tracked))?;
        if report.fetched > 0 {
            if let Some(hook) = &self.on_settled {
                hook();
            }
            (self.log)(&format!("{} 这一轮收盘后又冒出来新的成交, 重拉了一遍", self.label(start)));
        }
        Ok(report.failed == 0 && tracked.hollow.is_empty())
    }

    /// 做到一半要停下来等(Key 被拒绝、缓存写不进去)的任务: 用户点的放回去接着排, 好了自己接着做, 不用再点一遍;
    /// 自动的记成出错(到时候会重新排)。
    fn set_aside(&self, id: i64, manual: bool, message: &str) {
        self.update(id, |job| {
            if manual {
                (job.state, job.done) = ("queued", 0);
            } else {
                (job.state, job.error) = ("error", Some(message.to_string()));
            }
        });
    }

    fn run_job(&self, job: &Job) -> Out<()> {
        let engine = &self.engine;
        let (id, date) = (job.id, job.date);
        let manual = job.kind == "manual";
        let starts = self.pending(date, !manual)?;
        let total = starts.len();
        self.update(id, |job| {
            job.state = "running";
            job.total = total;
        });
        let work = || -> Res<()> {
            if starts.is_empty() {
                self.update(id, |job| job.state = "done");
                return Ok(());
            }
            // 刚收盘的先问一下结算了没有: 还没结算的这次不拉, 几秒后再问
            let (ready, peeked) = self.screen(&starts)?;
            if ready.len() != total {
                self.update(id, |job| job.total = ready.len());
            }
            let doubt = |start: i64| self.doubtful(start);
            let mut tracked = Tracked { doubt: Some(&doubt), ..Tracked::default() };
            let (fetched, failed) = self.fetch_in_parts(id, date, &ready, manual, &mut tracked)?;
            if tracked.failed.len() < ready.len() {
                self.accepted(); // 至少有一轮问到了
            }
            let now = engine.now();
            let cached = engine.cache.cached_starts(&engine.series, &starts)?;
            let fetching: HashSet<i64> = ready.iter().copied().collect();
            let waits = self.note_stuck(&starts, &cached, &tracked);
            self.found_foreign(&tracked.foreign);
            {
                let mut retry = locked(&self.retry);
                for start in &starts {
                    if cached.contains(start) {
                        retry.remove(start);
                        continue;
                    }
                    let closed = self.closed(*start);
                    // 休市/分类 404 的轮次按 RETRY_LATER 退避; 刚收盘、平台还没结算的, 几秒后再问(问一次只要几 KB); 其余隔久一点
                    let wait = if let Some(wait) = waits.get(start) {
                        *wait
                    } else if tracked.absent.contains(start) {
                        RETRY_LATER
                    } else if !fetching.contains(start) && closed + FRESH_FOR as f64 > now {
                        RETRY_FRESH
                    } else if closed + RECENT_FOR as f64 > now {
                        RETRY_SOON
                    } else {
                        RETRY_LATER
                    };
                    retry.insert(*start, now + wait);
                }
                // 前面存疑的(问到 0 笔的)轮次, 后面的轮次有成交了: 马上再问一次, 这回就当真的没人交易存下来
                if let Some(newest) = ready.iter().filter(|start| cached.contains(start)).max() {
                    for (start, item) in locked(&self.stuck).range(..*newest) {
                        if item.cause == Cause::Empty {
                            retry.remove(start);
                        }
                    }
                }
            }
            {
                // 收盘后不到 VERIFY_AFTER 秒就拉下来的, 到那时候再核对一次(也存进缓存: 看板在那之前重启了, 起来以后接着核对)
                for (start, newest) in peeked {
                    let due = self.closed(start) + VERIFY_AFTER as f64;
                    if cached.contains(&start) && due > now {
                        self.keep_check(start, Check { due, newest, tries: 0 });
                    }
                }
            }
            self.update(id, |job| {
                job.state = "done";
                job.fetched = fetched;
                job.failed = failed;
            });
            if fetched != 0 || failed != 0 {
                let failed = if failed != 0 { format!(", {failed} 轮失败") } else { String::new() };
                (self.log)(&format!("{date}: 新增 {fetched} 轮{failed}"));
            }
            Ok(())
        };
        let outcome = match guarded(work) {
            Ok(outcome) => outcome,
            Err(detail) => {
                // 代码里意料之外的毛病: 这个任务算出错了(不然页面上一直显示"正在拉取"), 原因交给外面记进运行窗口
                self.update(id, |job| {
                    job.state = "error";
                    job.error = Some("意外中断了, 详情见运行窗口".into());
                });
                return Err(Fail::internal(detail));
            }
        };
        match outcome {
            Ok(()) => {}
            Err(Error::Cancelled(_)) => self.update(id, |job| job.state = "cancelled"),
            Err(Error::Api(err)) => {
                let message = err.to_string();
                if matches!(err.status, 401 | 403) {
                    self.set_aside(id, manual, &message);
                    self.block(Cause::Key, &message);
                } else {
                    self.update(id, |job| {
                        job.state = "error";
                        job.error = Some(message.clone());
                    });
                    (self.log)(&format!("[注意] 同步 {date} 失败: {message}"));
                    let mut retry = locked(&self.retry);
                    for start in &starts {
                        retry.insert(*start, engine.now() + RETRY_SOON);
                    }
                }
            }
            Err(Error::Usage(message)) => {
                // 成交读不懂的只算那一轮失败(见 sync_rounds_tracking), 走到这里的是缓存读写出错
                self.set_aside(id, manual, &message);
                self.block(Cause::Store, &message);
            }
        }
        let mut retry = locked(&self.retry);
        if retry.len() > 5000 {
            let now = engine.now();
            retry.retain(|_, until| *until > now);
        }
        Ok(())
    }

    // -- 新协议 --------------------------------------------------------------- //
    /// 到点(每小时)往后看一天, 见 [`Syncer::look_ahead`]。没问成的过几分钟再问; Key 被拒绝的按 Key 的规矩停。
    pub fn look_ahead_if_due(&self) {
        if self.settings.auto_days < 0 || self.held() || self.blocked() {
            return;
        }
        let now = self.engine.now();
        {
            let mut next = locked(&self.ahead);
            if now < *next {
                return;
            }
            *next = now + AHEAD_EVERY;
        }
        match self.look_ahead() {
            Ok(()) | Err(Error::Cancelled(_)) => {}
            Err(Error::Api(err)) if matches!(err.status, 401 | 403) => {
                *locked(&self.ahead) = now;
                self.block(Cause::Key, &err.to_string());
            }
            Err(_) => *locked(&self.ahead) = now + RETRY_LATER,
        }
    }

    /// 往后看: 有没有轮次建在看板读不了的新协议上, 有的话找到从哪一轮起。
    ///
    /// 平台提前一天左右就把轮次建好了, 分类里写着在哪个协议上成交, 所以能提前一天知道。已经换过去的话, 那以后存下来的轮次
    /// (老接口给的是空的、或者只有换之前的那几笔)逐个看一遍分类, 确实在新协议上的就删掉: 那不是"没人交易"。
    fn look_ahead(&self) -> Res<()> {
        let engine = &self.engine;
        let known = locked(&self.switch).clone();
        let found = self.find_switch(known.as_ref())?;
        self.accepted();
        let news = known != found;
        *locked(&self.switch) = found.clone();
        let Some(switch) = found else {
            if news {
                (self.log)("平台把这个市场换回老协议了, 接着拉");
            }
            return Ok(());
        };
        if news {
            let word = if switch.at as f64 > engine.now() { "要换" } else { "已经换" };
            (self.log)(&format!(
                "[注意] 从 {} 开盘的一轮起, 这个市场{word}到 Predict 新协议({})上成交: 这一版读不到那些成交, 不再拉也不存(以前的数据不受影响)",
                self.label(switch.at),
                switch.protocol
            ));
        }
        if *locked(&self.swept) == Some(switch.at) {
            return Ok(());
        }
        let mut wrong = Vec::new();
        for start in engine.cache.settled_since(&engine.series, switch.at, FOREIGN_CHECKED)? {
            if matches!(self.venue(start)?, Venue::Foreign(_)) {
                wrong.push(start);
            }
        }
        if !wrong.is_empty() {
            engine.cache.delete_rounds(&engine.series, &wrong)?;
            (self.log)(&format!("[注意] 有 {} 轮其实在新协议上成交, 之前存成了没有成交(或者不全)的样子: 已经删掉", wrong.len()));
            if let Some(hook) = &self.on_settled {
                hook();
            }
        }
        *locked(&self.swept) = Some(switch.at);
        Ok(())
    }

    /// 问一轮在哪个协议上成交。
    fn venue(&self, start: i64) -> Res<Venue> {
        if self.halt.load(Ordering::Relaxed) {
            return Err(Error::Cancelled(self.engine.series.to_string()));
        }
        self.beat();
        Ok(round_venue(self.api.as_ref(), &self.engine.series, start)?)
    }

    /// 从哪一轮起换了协议; 没换是 `None`。平时一次请求(看最远的那一轮); 换了的话往回找、再二分, 十几次。
    fn find_switch(&self, known: Option<&Switch>) -> Res<Option<Switch>> {
        let engine = &self.engine;
        let (now, step) = (engine.now(), engine.interval);
        let mut far = None;
        let mut asked = i64::MAX;
        for ahead in AHEAD {
            let start = engine.round_start(now + ahead as f64);
            if start >= asked {
                continue; // 一轮很长的市场: 和刚才问的是同一轮
            }
            asked = start;
            match self.venue(start)? {
                Venue::Missing => {}
                Venue::Legacy => return Ok(None),
                Venue::Foreign(protocol) => {
                    far = Some((start, protocol));
                    break;
                }
            }
        }
        let Some((mut first, protocol)) = far else {
            return Ok(known.cloned()); // 一轮都没建(休市): 看不出来, 照原来知道的
        };
        if let Some(known) = known.filter(|known| known.protocol == protocol && known.at <= first) {
            return Ok(Some(known.clone()));
        }
        // 往回找一轮还在老协议上的
        let mut before = None;
        for back in std::iter::once(0).chain(BEHIND) {
            let start = engine.round_start(now - back as f64);
            if start >= first {
                continue;
            }
            match self.venue(start)? {
                Venue::Foreign(_) => first = start,
                Venue::Legacy => {
                    before = Some(start);
                    break;
                }
                Venue::Missing => before = before.or(Some(start)), // 休市的时候没有这一轮: 接着往回找, 找不到再拿它凑合
            }
        }
        let mut last_legacy = before.filter(|before| *before < first).unwrap_or(first - step);
        while first - last_legacy > step {
            let middle = last_legacy + (first - last_legacy) / step / 2 * step;
            match self.venue(middle)? {
                Venue::Foreign(_) => first = middle,
                _ => last_legacy = middle,
            }
        }
        Ok(Some(Switch { at: first, protocol }))
    }

    /// 拉的时候碰上了在新协议上成交的轮次, 而且比知道的早(或者还不知道要换): 马上往后看一遍, 找到从哪一轮起换的。
    fn found_foreign(&self, rounds: &[(i64, String)]) {
        let Some(first) = rounds.iter().map(|(start, _)| *start).min() else {
            return;
        };
        let mut switch = locked(&self.switch);
        if switch.as_ref().is_none_or(|known| first < known.at) {
            *switch = None;
            *locked(&self.ahead) = f64::MIN;
        }
    }

    /// 主循环转一圈的结果: 出错的记着从什么时候起(一直出错算停更), 同样的话不每圈都说一遍。
    fn note_crash(&self, outcome: Result<bool, String>) -> bool {
        let now = self.engine.now();
        let mut pulse = locked(&self.pulse);
        pulse.beat = now;
        let reason = match outcome {
            Ok(busy) => {
                pulse.crash = None;
                return busy;
            }
            Err(reason) => reason,
        };
        let (since, news, tries) = match pulse.crash.take() {
            Some((since, before, tries)) => (since, before != reason, tries.saturating_add(1)),
            None => (now, true, 1),
        };
        pulse.crash = Some((since, reason.clone(), tries));
        drop(pulse);
        if news || tries.is_multiple_of(20) {
            (self.log)(&format!("[注意] 后台同步出错: {reason}(连着第 {tries} 次, 过一会儿自动再试)"));
        }
        false
    }

    /// 后台线程的主循环: 一直干到被要求停下。
    pub fn run(&self) {
        while !self.halt.load(Ordering::Relaxed) {
            // 后台线程不能因为一次意外就停掉
            if let Err(detail) = guarded(|| self.tidy_if_due()) {
                (self.log)(&format!("[注意] 清理过期的缓存出错: {detail}"));
            }
            // 先看有没有换协议, 再拉: 换了的话那些轮次不拉也不存
            let outcome = guarded(|| self.look_ahead_if_due()).and_then(|()| guarded(|| self.step()));
            let busy = self.note_crash(outcome.and_then(|done| done.map_err(|err| err.to_string())));
            if !busy {
                self.signal.wait(self.idle_wait());
                self.signal.clear();
            }
        }
    }

    /// 闲着的时候睡多久(秒): 睡到下一件该做的事 —— 下一轮收盘后 margin 秒、某一轮该再问了、某一轮该核对了、停下以后该再试了 ——
    /// 最多 pause 秒(页面上点了"拉取"会马上叫醒)。这样一轮收盘后到点就去问, 不用多等一个 pause。
    pub fn idle_wait(&self) -> f64 {
        let engine = &self.engine;
        let now = engine.now();
        let margin = self.settings.margin as f64;
        let next = (engine.round_start(now - margin) + engine.interval) as f64 + margin;
        let soonest = |at: f64, best: f64| if at > now { best.min(at) } else { best };
        let retry = locked(&self.retry).values().fold(next, |best, at| soonest(*at, best));
        let due = locked(&self.checks).values().fold(retry, |best, check| soonest(check.due, best));
        let due = locked(&self.queue).blocked.as_ref().map_or(due, |block| soonest(block.until, due));
        // 多睡一点点, 醒来时一定已经到点了
        (due - now + 0.02).min(self.settings.pause).max(0.01)
    }

    pub fn stop(&self) {
        self.halt.store(true, Ordering::Relaxed);
        self.signal.stop();
    }
}
