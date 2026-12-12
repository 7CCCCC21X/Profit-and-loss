//! 后台同步: 自动补拉今天(和昨天)新结束的轮次, 以及页面上点"拉取这一天"的任务。
//! 任务一段一段地拉, 每段之前先补今天(和昨天)刚结束的轮次: 补拉很多天的时候, 今天的排行榜照常更新。
//! 刚收盘的轮次先只问最新几笔成交, 平台结算了马上拉全(收盘后十几秒), 没结算的几秒后再问;
//! 收盘后一分半再核对一次, 有晚到的成交就重拉这一轮。
//! 顺带: 设了保留天数的话, 每小时清理一次过期的缓存; 磁盘快满时先不拉新的轮次。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::cache::Pruned;
use crate::clock::shift_date;
use crate::dec::Dec;
use crate::error::{Error, Res};
use crate::rank::{self, sync_rounds, sync_rounds_tracking};
use crate::rounds::peek_round;
use crate::space::{self, Space};
use crate::util::human_bytes;

use super::engine::Engine;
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

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    /// API Key 有问题等无法继续的原因
    blocked: Option<String>,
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
        }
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

    /// API Key 有问题之类的原因让同步停下了(等用户处理)。
    fn blocked(&self) -> bool {
        locked(&self.queue).blocked.as_deref().is_some_and(|reason| !reason.is_empty())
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
    pub fn pending(&self, day: Date, patient: bool) -> Out<Vec<i64>> {
        let engine = &self.engine;
        let now = engine.now();
        let ended: Vec<i64> =
            engine.slots(day)?.iter().copied().filter(|start| (start + engine.interval + self.settings.margin) as f64 <= now).collect();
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
            queue.blocked = None; // 用户主动要拉, 再试一次
            job.json()
        };
        self.signal.wake();
        Ok(snapshot)
    }

    /// 给页面看的: 排着的和正在做的全部, 加上最近做完的 6 个(都按排进来的先后)。
    pub fn status(&self) -> Value {
        let queue = locked(&self.queue);
        let finished = queue.jobs.iter().filter(|job| !job.unfinished()).count();
        let mut skip = finished.saturating_sub(6);
        let shown = queue.jobs.iter().filter(|job| {
            let hide = skip > 0 && !job.unfinished();
            skip -= usize::from(hide);
            !hide
        });
        json!({
            "enabled": true,
            "blocked": queue.blocked,
            // 磁盘快满了, 暂时不拉新的轮次
            "held": self.held(),
            "jobs": shown.map(Job::json).collect::<Vec<_>>(),
        })
    }

    // -- 干活 --------------------------------------------------------------- //
    /// 做一件事: 先做排队的任务(每拉一段之前先补今天、昨天刚结束的轮次), 没有就看今天、昨天有没有新结束的轮次。
    /// 返回是否做了事。
    pub fn step(&self) -> Out<bool> {
        self.watch_space();
        if self.held() {
            return Ok(false);
        }
        self.verify();
        let mut job = locked(&self.queue).jobs.iter().find(|job| job.state == "queued").cloned();
        if job.is_none() {
            if self.blocked() || self.settings.auto_days < 0 {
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

    /// 把一个任务的这些轮次一段一段地拉下来, 每段之前先补今天(和昨天)刚结束的轮次。
    /// 返回(新拉到的轮数, 失败的轮数, 尚不存在的轮次集合)。
    fn fetch_in_parts(&self, id: i64, date: Date, starts: &[i64], manual: bool) -> Res<(i64, i64, HashSet<i64>)> {
        let engine = &self.engine;
        let (mut fetched, mut failed, mut absent) = (0, 0, HashSet::new());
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
                let mut progress = |done: usize, _total: usize| self.update(id, |job| job.done = before + done);
                if self.yield_backfill && !manual && !has_fresh {
                    crate::client::yielding(|| sync_rounds_tracking(&self.work(), part, None, Some(&mut progress), Some(&self.halt), Some(&mut absent)))?
                } else {
                    sync_rounds_tracking(&self.work(), part, None, Some(&mut progress), Some(&self.halt), Some(&mut absent))?
                }
            };
            fetched += report.fetched;
            failed += report.failed;
            if report.fetched > 0 {
                if let Some(hook) = &self.on_settled {
                    hook();
                }
            }
        }
        Ok((fetched, failed, absent))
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
            match peek_round(self.api.as_ref(), &engine.series, start) {
                Ok(peek) => {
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
    /// 接口出错就过一会儿再试, 最多再试 VERIFY_TRIES 次; Key 有问题时先不核对, 和拉取一样等用户处理。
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
            let failure = match self.verify_one(start, &check) {
                Ok(true) => {
                    self.forget_check(start);
                    continue;
                }
                Ok(false) => "重拉的时候接口出错".to_string(),
                Err(Error::Cancelled(_)) => {
                    locked(&self.checks).insert(start, check);
                    continue;
                }
                Err(Error::Api(err)) => {
                    if matches!(err.status, 401 | 403) {
                        locked(&self.queue).blocked = Some(err.to_string());
                    }
                    err.to_string()
                }
                Err(err) => err.to_string(),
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
    fn verify_one(&self, start: i64, check: &Check) -> Res<bool> {
        let peek = peek_round(self.api.as_ref(), &self.engine.series, start)?;
        if peek.newest == check.newest {
            return Ok(true);
        }
        let report = sync_rounds(&self.work(), &[start], None, None, Some(&self.halt))?;
        if report.fetched > 0 {
            if let Some(hook) = &self.on_settled {
                hook();
            }
            (self.log)(&format!("{} 这一轮收盘后又冒出来新的成交, 重拉了一遍", self.label(start)));
        }
        Ok(report.failed == 0)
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
            let (fetched, failed, absent) = self.fetch_in_parts(id, date, &ready, manual)?;
            let now = engine.now();
            let cached = engine.cache.cached_starts(&engine.series, &starts)?;
            let fetching: HashSet<i64> = ready.iter().copied().collect();
            {
                let mut retry = locked(&self.retry);
                for start in &starts {
                    if cached.contains(start) {
                        retry.remove(start);
                        continue;
                    }
                    let closed = self.closed(*start);
                    // 休市/分类 404 的轮次按 RETRY_LATER 退避; 刚收盘、平台还没结算的, 几秒后再问(问一次只要几 KB); 其余隔久一点
                    let wait = if absent.contains(start) {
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
                {
                    let mut queue = locked(&self.queue);
                    queue.update(id, |job| {
                        job.state = "error";
                        job.error = Some(message.clone());
                    });
                    if matches!(err.status, 401 | 403) {
                        queue.blocked = Some(message.clone());
                    }
                }
                (self.log)(&format!("[注意] 同步 {date} 失败: {message}"));
                let mut retry = locked(&self.retry);
                for start in &starts {
                    retry.insert(*start, engine.now() + RETRY_SOON);
                }
            }
            Err(Error::Usage(message)) => {
                {
                    let mut queue = locked(&self.queue);
                    queue.update(id, |job| {
                        job.state = "error";
                        job.error = Some(message.clone());
                    });
                    queue.blocked = Some(message.clone());
                }
                (self.log)(&format!("[注意] 同步 {date} 失败: {message}"));
            }
        }
        let mut retry = locked(&self.retry);
        if retry.len() > 5000 {
            let now = engine.now();
            retry.retain(|_, until| *until > now);
        }
        Ok(())
    }

    /// 后台线程的主循环: 一直干到被要求停下。
    pub fn run(&self) {
        while !self.halt.load(Ordering::Relaxed) {
            // 后台线程不能因为一次意外就停掉
            if let Err(detail) = guarded(|| self.tidy_if_due()) {
                (self.log)(&format!("[注意] 清理过期的缓存出错: {detail}"));
            }
            let busy = match guarded(|| self.step()) {
                Ok(Ok(busy)) => busy,
                Ok(Err(err)) => {
                    (self.log)(&format!("[注意] 后台同步出错: {err}"));
                    false
                }
                Err(detail) => {
                    (self.log)(&format!("[注意] 后台同步出错: {detail}"));
                    false
                }
            };
            if !busy {
                self.signal.wait(self.idle_wait());
                self.signal.clear();
            }
        }
    }

    /// 闲着的时候睡多久(秒): 睡到下一件该做的事 —— 下一轮收盘后 margin 秒、某一轮该再问了、某一轮该核对了 ——
    /// 最多 pause 秒(页面上点了"拉取"会马上叫醒)。这样一轮收盘后到点就去问, 不用多等一个 pause。
    pub fn idle_wait(&self) -> f64 {
        let engine = &self.engine;
        let now = engine.now();
        let margin = self.settings.margin as f64;
        let next = (engine.round_start(now - margin) + engine.interval) as f64 + margin;
        let soonest = |at: f64, best: f64| if at > now { best.min(at) } else { best };
        let retry = locked(&self.retry).values().fold(next, |best, at| soonest(*at, best));
        let due = locked(&self.checks).values().fold(retry, |best, check| soonest(check.due, best));
        // 多睡一点点, 醒来时一定已经到点了
        (due - now + 0.02).min(self.settings.pause).max(0.01)
    }

    pub fn stop(&self) {
        self.halt.store(true, Ordering::Relaxed);
        self.signal.stop();
    }
}
