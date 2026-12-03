//! 后台同步: 自动补拉今天(和昨天)新结束的轮次, 以及页面上点"拉取这一天"的任务。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::clock::shift_date;
use crate::dec::Dec;
use crate::error::{Error, Res};
use crate::rank::{self, sync_rounds};

use super::engine::Engine;
use super::{guarded, locked, Fail, Log, Out, SharedApi, Signal, RETRY_LATER, RETRY_SOON, WEB_MARGIN};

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

impl Queue {
    fn add(&mut self, day: Date, kind: &'static str) -> Job {
        self.counter += 1;
        let job = Job { id: self.counter, date: day, kind, state: "queued", done: 0, total: 0, fetched: 0, failed: 0, error: None };
        self.jobs.push(job.clone());
        let extra = self.jobs.len().saturating_sub(20);
        self.jobs.drain(..extra);
        job
    }

    fn update(&mut self, id: i64, change: impl FnOnce(&mut Job)) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            change(job);
        }
    }
}

pub struct Settings {
    pub rebate_rate: Dec,
    pub workers: usize,
    /// 自动补拉今天往前几天; -1 表示不自动拉
    pub auto_days: i64,
    pub margin: i64,
    pub pause: f64,
}

impl Settings {
    pub fn new(rebate_rate: Dec) -> Settings {
        Settings { rebate_rate, workers: rank::DEFAULT_WORKERS as usize, auto_days: 1, margin: WEB_MARGIN, pause: 8.0 }
    }
}

pub struct Syncer {
    engine: Arc<Engine>,
    api: SharedApi,
    settings: Settings,
    log: Log,
    queue: Mutex<Queue>,
    /// 轮次开始时间 -> 什么时候之后再试
    retry: Mutex<HashMap<i64, f64>>,
    halt: AtomicBool,
    signal: Signal,
}

impl Syncer {
    /// 测试里看它是照什么设置起的。
    #[cfg(test)]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn new(engine: Arc<Engine>, api: SharedApi, settings: Settings, log: Log) -> Syncer {
        Syncer {
            engine,
            api,
            settings,
            log,
            queue: Mutex::default(),
            retry: Mutex::default(),
            halt: AtomicBool::new(false),
            signal: Signal::new(),
        }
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
        if day > self.engine.today() {
            return Err(Fail::bad("这一天还没到"));
        }
        let snapshot = {
            let mut queue = locked(&self.queue);
            if let Some(job) = queue.jobs.iter().find(|job| job.date == day && matches!(job.state, "queued" | "running")) {
                return Ok(job.json());
            }
            let job = queue.add(day, "manual");
            queue.blocked = None; // 用户主动要拉, 再试一次
            job.json()
        };
        self.signal.wake();
        Ok(snapshot)
    }

    pub fn status(&self) -> Value {
        let queue = locked(&self.queue);
        let recent = queue.jobs.len().saturating_sub(6);
        json!({
            "enabled": true,
            "blocked": queue.blocked,
            "jobs": queue.jobs[recent..].iter().map(Job::json).collect::<Vec<_>>(),
        })
    }

    // -- 干活 --------------------------------------------------------------- //
    /// 做一件事: 先做排队的任务, 没有就看今天、昨天有没有新结束的轮次。返回是否做了事。
    pub fn step(&self) -> Out<bool> {
        let mut job = locked(&self.queue).jobs.iter().find(|job| job.state == "queued").cloned();
        if job.is_none() {
            if locked(&self.queue).blocked.as_deref().is_some_and(|reason| !reason.is_empty()) || self.settings.auto_days < 0 {
                return Ok(false);
            }
            let today = self.engine.today();
            for back in 0..=self.settings.auto_days {
                let Some(day) = shift_date(today, -back) else {
                    continue;
                };
                if !self.pending(day, true)?.is_empty() {
                    job = Some(locked(&self.queue).add(day, "auto"));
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

    fn run_job(&self, job: &Job) -> Out<()> {
        let engine = &self.engine;
        let (id, date) = (job.id, job.date);
        let starts = self.pending(date, job.kind != "manual")?;
        let total = starts.len();
        self.update(id, |job| {
            job.state = "running";
            job.total = total;
        });
        let outcome: Res<()> = (|| {
            if starts.is_empty() {
                self.update(id, |job| job.state = "done");
                return Ok(());
            }
            let mut progress = |done: usize, _total: usize| self.update(id, |job| job.done = done);
            let work = rank::Sync {
                cache: &engine.cache,
                api: self.api.as_ref(),
                series: &engine.series,
                interval: engine.interval,
                rebate_rate: &self.settings.rebate_rate,
                now_ts: engine.now(),
                workers: self.settings.workers,
            };
            let report = sync_rounds(&work, &starts, None, Some(&mut progress), Some(&self.halt))?;
            let now = engine.now();
            let cached = engine.cache.cached_starts(&engine.series, &starts)?;
            {
                let mut retry = locked(&self.retry);
                for start in starts.iter().filter(|start| !cached.contains(start)) {
                    let recent = (start + engine.interval + 600) as f64 > now;
                    retry.insert(*start, now + if recent { RETRY_SOON } else { RETRY_LATER });
                }
            }
            self.update(id, |job| {
                job.state = "done";
                job.fetched = report.fetched;
                job.failed = report.failed;
            });
            if report.fetched != 0 || report.failed != 0 {
                let failed = if report.failed != 0 { format!(", {} 轮失败", report.failed) } else { String::new() };
                (self.log)(&format!("{date}: 新增 {} 轮{failed}", report.fetched));
            }
            Ok(())
        })();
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
                self.signal.wait(self.settings.pause);
                self.signal.clear();
            }
        }
    }

    pub fn stop(&self) {
        self.halt.store(true, Ordering::Relaxed);
        self.signal.stop();
    }
}
