//! 应用: 把数据引擎、后台同步、实时监控、策略实验室这些拼起来, 给 HTTP 那一层用。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{json, Value};

use crate::dec::Dec;
use crate::{clock, rank};

use super::assets::Assets;
use super::engine::Engine;
use super::flags::{ApiUsers, Poster, UreqPoster, GRAPHQL_URL};
use super::lab::{Lab, BOOK_MAX_DAYS, BOOK_MAX_GRID};
use super::live::LiveTracker;
use super::orderbook::BookTracker;
use super::sync::{Settings, Syncer};
use super::remarks::Remarks;
use super::versus::Versus;
use super::watch::Watchlist;
use super::{
    locked, record_fields, release_memory, row_fields, Fail, Log, Out, SharedApi, Signal, APP_VERSION, BIG_FILL, BOOK_FIRST_WAIT, ROUND_FIELDS,
    TIDY_EVERY,
};

/// 搭一个看板要用到的东西。
pub struct Parts {
    pub engine: Arc<Engine>,
    pub watchlist: Watchlist,
    /// 备注名(和观察列表分开存)
    pub remarks: Remarks,
    /// 接口客户端; `None` 表示离线(或者没有 API Key): 只看缓存
    pub api: Option<SharedApi>,
    pub rebate_rate: Dec,
    /// 同时拉取几轮
    pub workers: usize,
    /// 自动补拉今天往前几天; -1 表示不自动拉
    pub auto_days: i64,
    /// 缓存只保留最近几天; 0 表示一直留着
    pub keep_days: i64,
    pub assets: Assets,
    pub log: Log,
    /// 要不要自动去查"是不是 API 用户"
    pub api_check: bool,
    /// 查"是不是 API 用户"用的那条路; `None` 表示用真的(测试里换成假的)
    pub poster: Option<Box<dyn Poster>>,
    pub lab: Arc<Lab>,
}

pub struct App {
    pub engine: Arc<Engine>,
    pub lab: Arc<Lab>,
    pub watchlist: Watchlist,
    pub remarks: Remarks,
    pub api: Option<SharedApi>,
    pub rebate_rate: Dec,
    pub workers: usize,
    pub assets: Assets,
    pub log: Log,
    pub syncer: Option<Arc<Syncer>>,
    pub live: Option<Arc<LiveTracker>>,
    pub book: Option<Arc<BookTracker>>,
    pub versus: Versus,
    pub flags: Arc<ApiUsers>,
    /// (算的时间, /api/status 的结果): 页面问得勤, 一两秒内不用重算
    status_cache: Mutex<Option<(Instant, Arc<Value>)>>,
    started: AtomicBool,
    /// 叫"隔一阵子把用完的内存还给系统"的那个线程停下
    tidy: Arc<Signal>,
}

impl App {
    pub fn new(parts: Parts) -> App {
        let Parts { engine, watchlist, remarks, api, rebate_rate, workers, auto_days, keep_days, assets, log, api_check, poster, lab } = parts;
        let syncer = api.as_ref().map(|api| {
            let settings = Settings { workers, auto_days, keep_days, ..Settings::new(rebate_rate.clone()) };
            Arc::new(Syncer::new(engine.clone(), api.clone(), settings, log.clone()))
        });
        let live = api.as_ref().map(|api| Arc::new(LiveTracker::new(engine.clone(), api.clone(), rebate_rate.clone())));
        let book = api.as_ref().map(|api| Arc::new(BookTracker::new(engine.clone(), api.clone())));
        let versus = Versus::new(engine.clone(), api.clone(), workers, log.clone());
        // 没有联网(离线模式 / 没有 API Key)时不去网站查 API 用户标记, 只用已经存下来的和导入的
        let check = api.is_some() && api_check;
        let poster = match poster {
            Some(poster) => Some(poster),
            None if check => UreqPoster::new().ok().map(|poster| Box::new(poster) as Box<dyn Poster>),
            None => None,
        };
        let flags = Arc::new(ApiUsers::new(engine.cache.clone(), engine.clock.clone(), check, poster, log.clone()));
        App {
            engine,
            lab,
            watchlist,
            remarks,
            api,
            rebate_rate,
            workers,
            assets,
            log,
            syncer,
            live,
            book,
            versus,
            flags,
            status_cache: Mutex::new(None),
            started: AtomicBool::new(false),
            tidy: Arc::new(Signal::new()),
        }
    }

    /// 把后台的几个线程跑起来。
    pub fn start(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let launch = |name: &str, work: Box<dyn FnOnce() + Send>| {
            if let Err(err) = super::spawn(name, work) {
                (self.log)(&format!("[注意] 后台线程 {name} 启动不了: {err}"));
            }
        };
        if let Some(syncer) = self.syncer.clone() {
            launch("predict-sync", Box::new(move || syncer.run()));
        }
        if let Some(live) = self.live.clone() {
            launch("predict-live", Box::new(move || live.run()));
        }
        if let Some(book) = self.book.clone() {
            launch("predict-book", Box::new(move || book.run()));
        }
        self.flags.start();
        self.lab.start();
        let tidy = self.tidy.clone();
        launch(
            "predict-tidy",
            Box::new(move || {
                while !tidy.pause(TIDY_EVERY) {
                    release_memory();
                }
            }),
        );
    }

    pub fn stop(&self) {
        if let Some(syncer) = &self.syncer {
            syncer.stop();
        }
        if let Some(live) = &self.live {
            live.stop();
        }
        if let Some(book) = &self.book {
            book.stop();
        }
        self.flags.stop();
        self.versus.stop();
        self.lab.stop();
        self.tidy.stop();
    }

    // -- 各个接口的数据 ----------------------------------------------------- //
    pub fn meta(&self) -> Value {
        let engine = &self.engine;
        let today = engine.today();
        json!({
            "version": APP_VERSION,
            "snapshot": false,
            "series": engine.series,
            "interval": engine.interval,
            "timezone": engine.zone.label,
            "today": today.to_string(),
            "now": engine.now(),
            "utcOffset": engine.utc_offset(today),
            "fields": row_fields(),
            "recordFields": record_fields(),
            "roundFields": ROUND_FIELDS,
            "online": self.api.is_some(),       // 能不能请求接口(拉取新数据、查昵称、实时监控)
            "bigFill": BIG_FILL,
            "apiCheck": self.flags.enabled,     // 会不会自动去查"是不是 API 用户"
            "graphql": GRAPHQL_URL,
            "lab": {"managed": self.lab.record, "maxDays": BOOK_MAX_DAYS, "maxGrid": BOOK_MAX_GRID},
        })
    }

    pub fn status(&self) -> Out<Arc<Value>> {
        if let Some((stamp, cached)) = &*locked(&self.status_cache) {
            if stamp.elapsed().as_secs_f64() < 1.5 {
                return Ok(cached.clone());
            }
        }
        let began = Instant::now();
        let engine = &self.engine;
        let now = engine.now();
        let today = engine.today();
        let mut days = Vec::new();
        for day in engine.available_days(120)? {
            days.push(engine.day_info(day)?.json());
        }
        let sync = match &self.syncer {
            Some(syncer) => syncer.status(),
            None => idle_sync(),
        };
        // 缓存所在的盘还剩多少(读不出来是 null): 快满了页面上会提醒
        let disk = engine.cache.space().map(|space| space.json());
        let data = Arc::new(json!({"now": now, "today": today.to_string(), "days": days, "sync": sync, "disk": disk}));
        *locked(&self.status_cache) = Some((began, data.clone()));
        Ok(data)
    }

    /// 让下一次 `status()` 重新算(测试里用)。
    #[cfg(test)]
    pub fn forget_status(&self) {
        *locked(&self.status_cache) = None;
    }

    /// 这些地址的昵称(小写地址 -> 昵称, 没有昵称的是空字符串); 缓存里没有的去接口查。
    pub fn names(&self, addresses: &[String]) -> Out<IndexMap<String, String>> {
        let cache = &self.engine.cache;
        let now = self.engine.now();
        let cached = cache.get_names(addresses, now)?;
        let mut known: IndexMap<String, String> = IndexMap::new();
        let mut unknown: Vec<String> = Vec::new();
        for address in addresses {
            let key = address.to_lowercase();
            match cached.get(&key) {
                Some(name) => {
                    known.insert(key, name.clone());
                }
                None => unknown.push(address.clone()),
            }
        }
        if let (false, Some(api)) = (unknown.is_empty(), &self.api) {
            let found = rank::fetch_names(api.as_ref(), &unknown, self.workers.min(8));
            cache.save_names(&found, now)?;
            for (address, name) in found {
                known.insert(address.to_lowercase(), name);
            }
        }
        Ok(known)
    }

    /// "聪明钱": 昨天和今天合计盈利最多的地址。
    pub fn smart(&self) -> Out<Arc<Vec<Value>>> {
        let today = self.engine.today();
        let yesterday = clock::shift_date(today, -1).ok_or_else(|| Fail::internal("日期超出了能表示的范围"))?;
        self.engine.smart_addresses(&[yesterday, today])
    }

    pub fn live_view(&self) -> Out<Value> {
        let Some(live) = &self.live else {
            return Ok(json!({
                "enabled": false,
                "now": self.engine.now(),
                "interval": self.engine.interval,
                "round": null,
                "prev": null,
                "smart": [],
                "error": null,
            }));
        };
        live.touch();
        live.view(&self.watchlist.addresses(), &self.smart()?)
    }

    pub fn book_view(&self, ahead: i64) -> Value {
        let Some(book) = &self.book else {
            return json!({"enabled": false, "now": self.engine.now(), "book": null, "error": null});
        };
        book.touch(ahead);
        book.view(ahead, BOOK_FIRST_WAIT)
    }

    pub fn sync(&self, day: Date) -> Out<Value> {
        match &self.syncer {
            Some(syncer) => syncer.request(day),
            None => Err(Fail::bad("没有 API Key 或处于离线模式, 无法拉取数据")),
        }
    }

    /// 把页面和这几天的数据打成一个可以离线打开的 HTML 文件。
    pub fn snapshot(&self, days: &[Date], detail_top: usize, with_watchlist: bool) -> Out<String> {
        super::snapshot::build_snapshot(self, days, detail_top, with_watchlist)
    }
}

/// 没有后台同步时, /api/status 里 sync 那一项的样子。
pub fn idle_sync() -> Value {
    json!({"enabled": false, "blocked": null, "held": false, "jobs": []})
}
