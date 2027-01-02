//! 应用: 把数据引擎、后台同步、实时监控、策略实验室这些拼起来, 给 HTTP 那一层用。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{json, Value};

use crate::dec::Dec;
use crate::py::{dumps, Json};
use crate::{clock, rank};

use super::account::Accounts;
use super::anomaly::AnomalyEngine;
use super::assets::Assets;
use super::digest::Digest;
use super::engine::{DayPeople, DayRounds, DayTotals, Engine, MarketSums, Seen, PATTERN_FIELDS};
use super::flags::{ApiUsers, Poster, UreqPoster, FLAG_NO, FLAG_NONE, FLAG_YES, GRAPHQL_URL};
use super::health::{self, Health};
use super::lab::{Lab, BOOK_MAX_DAYS, BOOK_MAX_GRID};
use super::live::LiveTracker;
use super::orderbook::BookTracker;
use super::overall::{Edition, Top, Trail};
use super::sync::{Settings, Syncer};
use super::telegram::{TelegramConfig, TelegramNotifier};
use super::ties::{TieSource, TieSpan, Ties};
use super::remarks::Remarks;
use super::versus::Versus;
use super::watch::Watchlist;
use super::{
    locked, record_fields, release_memory, row_fields, Fail, Log, Out, SharedApi, Signal, APP_VERSION, BIG_FILL, BOOK_FIRST_WAIT, HOUR_FIELDS,
    ROUND_FIELDS, TIDY_EVERY,
};

/// 一个市场(系列, 比如 BTC 5 分钟)要用到的东西。
pub struct MarketParts {
    pub engine: Arc<Engine>,
    /// 订单簿录制与策略分析(只读这个市场的录制)
    pub lab: Arc<Lab>,
    /// 挂单返佣的比例(各个市场可以不一样)
    pub rebate_rate: Dec,
}

/// 搭一个看板要用到的东西。`engine`、`lab`、`rebate_rate` 是第一个(默认的)市场的, 别的市场在 `more` 里。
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
    /// 别的市场(看板同时管几个市场时), 按页面上排的先后
    pub more: Vec<MarketParts>,
    /// Telegram 平局提醒配置(未配置时为 `None`)
    pub telegram: Option<TelegramConfig>,
    /// Telegram 推送用的 HTTP 客户端(测试里换成假的)
    pub tg_poster: Option<Arc<dyn Poster>>,
}

/// 认得的标的: 系列名开头那一段 -> (页面上的名字, 分组)。币种照写, 别的写中文(和 huice 的预挂卡片一样)。
/// 分组是页面上市场下拉框里的: crypto 加密、commodity 黄金和原油、asia 亚洲个股、us 美股和 ETF; 不认得的是 other。
const ASSETS: [(&str, &str, &str); 20] = [
    ("btc", "BTC", "crypto"),
    ("eth", "ETH", "crypto"),
    ("bnb", "BNB", "crypto"),
    ("xau", "黄金", "commodity"),
    ("cl", "原油", "commodity"),
    ("unitree", "宇树", "asia"),
    ("skhynix", "SK海力士", "asia"),
    ("zhipu", "智谱", "asia"),
    ("nvda", "英伟达", "us"),
    ("msft", "微软", "us"),
    ("googl", "谷歌", "us"),
    ("meta", "Meta", "us"),
    ("amzn", "亚马逊", "us"),
    ("avgo", "博通", "us"),
    ("mu", "美光", "us"),
    ("sndk", "闪迪", "us"),
    ("tsm", "台积电", "us"),
    ("spcx", "SPCX", "us"),
    ("qqq", "纳指ETF", "us"),
    ("spy", "标普ETF", "us"),
];

/// 这个市场押的标的在页面上叫什么、归哪一组(见 [`ASSETS`]); 不认得的用系列名开头那一段的大写(见 [`market_symbol`])。
pub fn market_asset(series: &str) -> (String, &'static str) {
    let head = series.split('-').next().unwrap_or("");
    match ASSETS.iter().find(|(key, _, _)| *key == head) {
        Some((_, name, group)) => ((*name).to_string(), group),
        None => (market_symbol(series), "other"),
    }
}

/// 页面上市场的名字: 标的 + 一轮多长, 比如 btc-updown-5m(一轮 300 秒)是"BTC 5 分钟", xau-updown-15m 是"黄金 15 分钟",
/// 一天一轮的是"日涨跌"(btc-updown-1d 是"BTC 日涨跌")。
pub fn market_label(series: &str, interval: i64) -> String {
    let span = match interval {
        86400 => "日涨跌".to_string(),
        seconds if seconds > 0 && seconds % 3600 == 0 => format!("{} 小时", seconds / 3600),
        seconds if seconds > 0 && seconds % 60 == 0 => format!("{} 分钟", seconds / 60),
        seconds => format!("{seconds} 秒"),
    };
    format!("{} {span}", market_asset(series).0)
}

/// 文件名里的市场: 币种 + 一轮多长的短写法, 比如 BTC-5m、BTC-15m、ETH-5m、BTC-1d(页面导出的文件也是这样写)。
pub fn market_tag(series: &str, interval: i64) -> String {
    let span = match interval {
        86400 => "1d".to_string(),
        seconds if seconds > 0 && seconds % 3600 == 0 => format!("{}h", seconds / 3600),
        seconds if seconds > 0 && seconds % 60 == 0 => format!("{}m", seconds / 60),
        seconds => format!("{seconds}s"),
    };
    format!("{}-{span}", market_symbol(series))
}

/// 这个市场押的是哪个币的价格: 系列名开头那一段(btc-updown-5m 是 BTC); 看不出来就用整个系列名。
pub fn market_symbol(series: &str) -> String {
    match series.split('-').next() {
        Some(head) if (2..=8).contains(&head.len()) && head.bytes().all(|byte| byte.is_ascii_alphanumeric()) => head.to_ascii_uppercase(),
        _ => series.to_string(),
    }
}

/// 汇总页每个地址一行的各列(markets 是它在各个市场的, 见 OVERALL_MARKET_FIELDS; invested 是投入, 算 ROI 用: 买入花掉的钱,
/// 卖出的份额比买入多的把铸造的本金也算上, 各个市场每天各算各的再加; last 是最后一次成交的 Unix 秒)
pub const OVERALL_FIELDS: [&str; 12] = ["address", "pnl", "volume", "rounds", "wins", "losses", "fees", "rebates", "fills", "markets", "invested", "last"];
/// 汇总页只要一个地址时, 它每一天一行的各列(markets 是它那天在各个市场的, 各列同 OVERALL_MARKET_FIELDS)
pub const OVERALL_DAILY_FIELDS: [&str; 11] = ["date", "pnl", "volume", "rounds", "wins", "losses", "fees", "rebates", "fills", "markets", "invested"];
/// 汇总页里一个地址在一个市场的各列(market 是看板管的第几个市场, 从 0 数; last 是该市场最后一次成交的 Unix 秒)
pub const OVERALL_MARKET_FIELDS: [&str; 11] = ["market", "pnl", "volume", "rounds", "wins", "losses", "fees", "rebates", "fills", "invested", "last"];

/// 排在前面的几个市场是常用的(BTC 5 分钟、BTC 15 分钟、ETH 5 分钟): 后台同步照常拉; 后面的自动历史补拉可以让一让(见 [`Market::new`])
pub const MAIN_MARKETS: usize = 3;
/// 后面那些市场的后台同步同时拉几轮
pub const BACKGROUND_WORKERS: usize = 2;

/// 运行窗口里的话前面写上是哪个市场的(看板同时管几个市场时才写)。
fn tagged(log: &Log, label: &str) -> Log {
    let log = log.clone();
    let tag = format!("[{label}] ");
    Arc::new(move |message: &str| log(&format!("{tag}{message}")))
}

type StatusCache = Arc<Mutex<Option<(Instant, Arc<Value>)>>>;
type LateDayMap = Arc<HashMap<String, super::suspicious::LateRoundWallet>>;
type LateDayCache = Mutex<HashMap<(jiff::civil::Date, String), LateDayMap>>;
type EarlyTieHook = Arc<dyn Fn(&str, i64, i64, Option<f64>, Option<f64>) + Send + Sync>;

/// 一个市场: 它自己的数据引擎、后台同步、实时监控、订单簿、对手方和策略实验室。缓存、观察列表、备注名、昵称、
/// API 用户标记这些和市场无关的, 各个市场共用(在 `App` 上)。
pub struct Market {
    pub engine: Arc<Engine>,
    /// 页面上的名字, 比如"BTC 5 分钟"
    pub label: String,
    pub rebate_rate: Dec,
    pub lab: Arc<Lab>,
    pub syncer: Option<Arc<Syncer>>,
    pub live: Option<Arc<LiveTracker>>,
    pub book: Option<Arc<BookTracker>>,
    pub versus: Versus,
    log: Log,
    /// (算的时间, /api/status 的结果): 页面问得勤, 一两秒内不用重算
    status_cache: StatusCache,
    /// 各个市场有没有停更(全部市场共用一份, 见 health.rs)
    health: Arc<Health>,
    /// 按 (日期, 当日签名) 缓存单日尾盘大额扫描结果，避免 /api/suspicious 重复解压整月轮次 BLOB
    pub(crate) late_day_cache: LateDayCache,
}

impl Market {
    /// `main`: 排在前面的常用市场(见 [`MAIN_MARKETS`])。别的市场的自动历史补拉可以让一让: 限流额度剩得不多时等下一个窗口
    /// (见 [`client::yielding`](crate::client::yielding)), 同时只拉 [`BACKGROUND_WORKERS`] 轮 —— 十几个市场一起补拉时,
    /// 常用的那几个和所有刚收盘的轮次照样一收盘就有结果。页面上点的(实时监控、对手方、拉取某一天)和刚收盘探测照常发。
    #[allow(clippy::too_many_arguments)]
    fn new(
        parts: MarketParts,
        api: &Option<SharedApi>,
        settings: &Settings,
        log: Log,
        main: bool,
        ties: &Arc<Ties>,
        telegram: &Arc<TelegramNotifier>,
        anomaly: &Arc<AnomalyEngine>,
        health: &Arc<Health>,
        key_ok: &Arc<Mutex<f64>>,
    ) -> Market {
        let MarketParts { engine, lab, rebate_rate } = parts;
        let label = market_label(&engine.series, engine.interval);
        let status_cache: StatusCache = Arc::new(Mutex::new(None));
        let syncer = api.as_ref().map(|api| {
            let workers = if main { settings.workers } else { settings.workers.min(BACKGROUND_WORKERS) };
            let settings = Settings { rebate_rate: rebate_rate.clone(), workers, ..settings.clone() };
            let settled_cache = Arc::clone(&status_cache);
            let settled_ties = Arc::clone(ties);
            let settled_tg = Arc::clone(telegram);
            let settled_anomaly = Arc::clone(anomaly);
            let on_settled: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                *locked(&settled_cache) = None;
                settled_ties.invalidate();
                settled_tg.notify_settled();
                settled_anomaly.notify_settled();
            });
            let early_tg = Arc::clone(telegram);
            let on_early_tie: EarlyTieHook = Arc::new(move |series, start, interval, sp, ep| {
                early_tg.note_early_tie(series, start, interval, sp, ep);
            });
            Arc::new(
                Syncer::new(engine.clone(), api.clone(), settings, log.clone())
                    .with_yield_backfill(!main)
                    .with_key_ok(key_ok.clone())
                    .with_hooks(Some(on_settled), Some(on_early_tie)),
            )
        });
        let live = api.as_ref().map(|api| Arc::new(LiveTracker::new(engine.clone(), api.clone(), rebate_rate.clone())));
        let book = api.as_ref().map(|api| Arc::new(BookTracker::new(engine.clone(), api.clone())));
        let versus = Versus::new(engine.clone(), api.clone(), settings.workers, log.clone());
        let late_day_cache = Mutex::new(HashMap::new());
        Market { engine, label, rebate_rate, lab, syncer, live, book, versus, log, status_cache, health: health.clone(), late_day_cache }
    }

    pub fn series(&self) -> &str {
        &self.engine.series
    }

    /// 页面上介绍这个市场用的: 系列名、名字、币种、一轮多长, 标的的名字和分组(下拉框按它分组)。
    pub fn json(&self) -> Value {
        let (name, group) = market_asset(&self.engine.series);
        json!({"series": self.engine.series, "label": self.label, "symbol": market_symbol(&self.engine.series), "interval": self.engine.interval,
               "name": name, "group": group})
    }

    fn stop(&self) {
        if let Some(syncer) = &self.syncer {
            syncer.stop();
        }
        if let Some(live) = &self.live {
            live.stop();
        }
        if let Some(book) = &self.book {
            book.stop();
        }
        self.versus.stop();
        self.lab.stop();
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
        let available = engine.available_days(120)?;
        let days: Vec<Value> = engine.day_infos(&available)?.into_iter().map(|info| info.json()).collect();
        let sync = match &self.syncer {
            Some(syncer) => syncer.status(),
            None => idle_sync(),
        };
        // 缓存所在的盘还剩多少(读不出来是 null): 快满了页面上会提醒
        let disk = engine.cache.space().map(|space| space.json());
        let build = crate::version::build().id();
        // 每个市场更新到几点、有没有停更、要不要换到新协议(没有后台同步时是 null)
        let health = self.health.json();
        let data = Arc::new(
            json!({"now": now, "today": today.to_string(), "days": days, "sync": sync, "disk": disk, "build": build, "health": health}),
        );
        *locked(&self.status_cache) = Some((began, data.clone()));
        Ok(data)
    }

    /// 让下一次 `status()` 重新算(排上了新的拉取任务以后; 测试里也用)。
    pub fn forget_status(&self) {
        *locked(&self.status_cache) = None;
    }
    /// 到 `end` 为止 `count` 天, 每天全体地址的合计(看板上"平台每天净收的手续费"用), 从早到晚。
    /// 每一天还带着市场成交额里开盘前成交的(`pre`, 是 `preRounds` 轮的)和每个钟点的合计(`hours`, 各列见回答里的 `hourFields`):
    /// 轮次复盘页看近几天的"每小时成交额"用。
    ///
    /// 没算过的日子要现算(一天零点几秒, 看板刚启动时 30 天都没算过): 从最近的一天往前算, 一次请求最多算 `wait` 秒
    /// (至少算完一天), 剩下的日子标上 `"pending": true`, 页面过一会儿再来要。`pending` 是还差几天。
    /// 某一天读不出来(缓存里的数据坏了之类)不连累别的日子: 那一天标上 `"error"`, 细节只记在运行窗口里。
    pub fn totals(&self, end: Date, count: usize, wait: f64) -> Out<Value> {
        let began = Instant::now();
        let mut days = Vec::with_capacity(count);
        let (mut computed, mut pending) = (false, 0);
        let mut broken: Vec<(Date, String)> = Vec::new();
        for back in 0..count as i64 {
            let Some(day) = clock::shift_date(end, -back) else {
                break;
            };
            // 不用现算的(没有数据的日子、算过而且没变的)直接拿; 要现算的, 时间还够(或者这次一天都还没算)才算
            let mut attempt = || -> Out<Option<DayTotals>> {
                let found = self.engine.day_totals(day, false)?;
                if found.is_some() || (computed && began.elapsed().as_secs_f64() >= wait) {
                    return Ok(found);
                }
                computed = true;
                self.engine.day_totals(day, true)
            };
            match attempt() {
                Ok(Some(totals)) => days.push(totals.json(day)),
                Ok(None) => {
                    pending += 1;
                    days.push(json!({"date": day.to_string(), "pending": true}));
                }
                Err(fail) => {
                    broken.push((day, fail.to_string()));
                    days.push(json!({"date": day.to_string(), "error": "这一天的数据读不出来, 详情见运行窗口"}));
                }
            }
        }
        if let Some((day, detail)) = broken.last() {
            (self.log)(&format!("[注意] 有 {} 天的合计算不出来, 比如 {day}: {detail}", broken.len()));
        }
        days.reverse();
        Ok(json!({"end": end.to_string(), "days": days, "pending": pending, "hourFields": HOUR_FIELDS}))
    }

    /// 策略页用的: 到 `end` 为止 `count` 天里每一天各轮的概况(见 PATTERN_FIELDS), 从早到晚。和 totals 一样, 要现算的日子
    /// 这次时间不够就先标 pending(页面过一会儿再来要); 某一天读不出来不连累别的日子。
    ///
    /// 回答是写好的 JSON 文本(各轮已经是文本, 直接拼): `{"end", "fields", "pending", "days": [...]}`,
    /// days 每一天是 `{"date", "utcOffset", "interval", "slots", "settled", "complete", "rounds"}`, 或者 `{"date", "pending": true}` / `{"date", "error"}`。
    pub fn round_days(&self, end: Date, count: usize, wait: f64) -> Out<Vec<u8>> {
        let began = Instant::now();
        let mut pieces: Vec<String> = Vec::with_capacity(count);
        let (mut computed, mut pending) = (false, 0);
        let mut broken: Vec<(Date, String)> = Vec::new();
        for back in 0..count as i64 {
            let Some(day) = clock::shift_date(end, -back) else {
                break;
            };
            let mut attempt = || -> Out<Option<DayRounds>> {
                let found = self.engine.day_rounds(day, false)?;
                if found.is_some() || (computed && began.elapsed().as_secs_f64() >= wait) {
                    return Ok(found);
                }
                computed = true;
                self.engine.day_rounds(day, true)
            };
            match attempt() {
                Ok(Some(rounds)) => pieces.push(rounds.json_text(day)),
                Ok(None) => {
                    pending += 1;
                    pieces.push(dumps(&json!({"date": day.to_string(), "pending": true}), Json::COMPACT));
                }
                Err(fail) => {
                    broken.push((day, fail.to_string()));
                    pieces.push(dumps(&json!({"date": day.to_string(), "error": "这一天的数据读不出来, 详情见运行窗口"}), Json::COMPACT));
                }
            }
        }
        if let Some((day, detail)) = broken.last() {
            (self.log)(&format!("[注意] 有 {} 天的轮次概况读不出来, 比如 {day}: {detail}", broken.len()));
        }
        pieces.reverse();
        Ok(Self::rounds_text(json!({"end": end.to_string(), "fields": PATTERN_FIELDS, "pending": pending}), &pieces))
    }

    /// 策略页选"近 24H"时用的: 滚动近 `hours` 小时各轮的概况, 算哪几轮和排行榜的近 24H 一样。
    ///
    /// 回答: `{"hours", "first", "until", "fields", "pending": 0, "days": [一份]}`。first / until 是这一段的起止(开始时间在 [first, until) 里的轮次);
    /// 这一段不分天, days 里只有一份, 各项和 [`Market::round_days`] 的一天一样(slots 是这一段里的, 日期写今天)。
    pub fn round_recent(&self, hours: i64) -> Out<Vec<u8>> {
        let (first, rounds) = self.engine.recent_rounds(hours)?;
        let until = first + rounds.slots * rounds.interval;
        let head = json!({"hours": hours, "first": first, "until": until, "fields": PATTERN_FIELDS, "pending": 0});
        Ok(Self::rounds_text(head, &[rounds.json_text(self.engine.today())]))
    }

    /// 各天的概况已经是写好的文本: 接在 `head` 后面, 写成一份回答。
    fn rounds_text(head: Value, pieces: &[String]) -> Vec<u8> {
        let mut text = dumps(&head, Json::COMPACT);
        text.pop(); // 去掉结尾的 "}", 接着写 days
        text.push_str(",\"days\":[");
        text.push_str(&pieces.join(","));
        text.push_str("]}");
        text.into_bytes()
    }

    /// "聪明钱": 昨天和今天合计盈利最多的地址。
    pub fn smart(&self) -> Out<Arc<Vec<Value>>> {
        let today = self.engine.today();
        let yesterday = clock::shift_date(today, -1).ok_or_else(|| Fail::internal("日期超出了能表示的范围"))?;
        self.engine.smart_addresses(&[yesterday, today])
    }

    /// 实时监控: 这一轮、上一轮的持仓和成交; `watch` 是观察列表里的地址。
    pub fn live_view(&self, watch: &[String]) -> Out<Value> {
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
        live.view(watch, &self.smart()?)
    }

    /// 实时监控的"对手方": 一个地址在这一轮(`prev`: 上一轮)里和每个对手的往来。
    pub fn live_peers(&self, address: &str, prev: bool) -> Out<Value> {
        let Some(live) = &self.live else {
            return Ok(json!({"enabled": false, "now": self.engine.now(), "round": null}));
        };
        live.touch(); // 开着"对手方"的时候, 实时数据照样往下拉
        live.peers(address, prev)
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
            Some(syncer) => {
                let job = syncer.request(day)?;
                // 页面排完马上就刷新状态, 要看得到刚排上的任务(状态平时缓存 1.5 秒; 看不到的话页面以为没在拉, 9 秒后才再问)
                self.forget_status();
                Ok(job)
            }
            None => Err(Fail::bad("没有 API Key 或处于离线模式, 无法拉取数据")),
        }
    }
}

/// 盈亏、成交额、轮数、胜、负、手续费、返佣、笔数、投入
pub(super) type OverallSums = [i64; 9];
/// 一个地址在一个市场的: (第几个市场, 九格, 最后交易)
pub(super) type MarketEntry = (usize, OverallSums, i64);
type OverallDaySums = (OverallSums, Vec<MarketEntry>);

pub(super) struct OverallPerson {
    pub(super) address: String,
    pub(super) total: OverallSums,
    last: i64,
    /// 已按 |pnl| 降序、市场下标升序排好
    pub(super) markets: Vec<MarketEntry>,
    rank: usize,
    volume_rank: usize,
    /// 这一行是哪几步动过的(见 [`OverallIndex::follow`])
    pub(super) trail: Trail,
}

impl OverallPerson {
    /// 回答里的一行(各列见 OVERALL_FIELDS)。
    pub(super) fn line(&self) -> Value {
        overall_line_cells(self.address.clone(), &self.total, &self.markets, Some(self.last))
    }
}

/// 汇总页算哪一段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverallSpan {
    /// 到 `end` 为止的几个自然日
    Days { end: Date, dates: Vec<Date> },
    /// 滚动近几个小时: 每个市场算哪几轮, 和它自己的近 N 小时榜(/api/recent)一样
    Recent(i64),
}

impl OverallSpan {
    /// 到 `end` 为止 `count` 天。
    pub fn days(end: Date, count: usize) -> OverallSpan {
        OverallSpan::Days { end, dates: (0..count as i64).rev().filter_map(|back| clock::shift_date(end, -back)).collect() }
    }

    fn key(&self) -> String {
        match self {
            OverallSpan::Days { end, dates } => format!("{end}:{}", dates.len()),
            OverallSpan::Recent(hours) => format!("{hours}h"),
        }
    }

    /// 一个市场要算几份: 几天就是几份, 滚动的是一份。
    fn parts(&self) -> usize {
        match self {
            OverallSpan::Days { dates, .. } => dates.len(),
            OverallSpan::Recent(_) => 1,
        }
    }

    /// 第几份叫什么(读不出来时写在运行窗口里)。
    fn part_name(&self, part: usize) -> String {
        match self {
            OverallSpan::Days { dates, .. } => dates[part].to_string(),
            OverallSpan::Recent(hours) => format!("近 {hours} 小时"),
        }
    }

    /// 一个市场的第几份: 每个地址一行。
    fn people(&self, engine: &Engine, part: usize, may_compute: bool) -> Out<Option<DayPeople>> {
        match self {
            OverallSpan::Days { dates, .. } => engine.day_people(dates[part], may_compute),
            OverallSpan::Recent(hours) => engine.recent_people(*hours, may_compute),
        }
    }

    /// 一个市场各份现在的数据签名: 算过的那些还能不能用。
    fn signatures(&self, engine: &Engine) -> Out<Vec<String>> {
        match self {
            OverallSpan::Days { dates, .. } => Ok(engine.day_infos(dates)?.into_iter().map(|info| info.signature).collect()),
            OverallSpan::Recent(hours) => Ok(vec![engine.recent_info(*hours)?.signature]),
        }
    }
}

pub(super) struct OverallIndex {
    span: OverallSpan,
    pub(super) summaries: Vec<Value>,
    count_all: usize,
    /// 按总盈亏降序、成交额降序、地址升序排好的小写键列表
    pub(super) order: Vec<String>,
    pub(super) by_key: HashMap<String, OverallPerson>,
    /// 第几版; 没算全的(不记着)没有
    pub(super) edition: Option<Edition>,
    /// 这一串里上过榜、现在不在了的地址(小写): 哪一步走的
    pub(super) gone: HashMap<String, u32>,
}

struct CachedOverall {
    sigs: Arc<Vec<Vec<String>>>,
    index: Arc<OverallIndex>,
    /// 写好、压好的整份: 不带版本的, 带版本的(见 [`App::overall_packed`])
    packed: [Option<Arc<Vec<u8>>>; 2],
}

/// 汇总页只要一部分时的回答(见 [`App::overall_part`])。
pub enum OverallPart {
    /// 压缩好的整份(带着版本)
    Whole(Arc<Vec<u8>>),
    /// 前几名, 或者变了的
    Piece(Value),
}

pub(super) fn overall_market_cells(markets: &[(usize, OverallSums, i64)]) -> Value {
    Value::from(
        markets
            .iter()
            .map(|(at, own, last)| {
                std::iter::once(Value::from(*at))
                    .chain(own.iter().map(|cell| Value::from(*cell)))
                    .chain(std::iter::once(Value::from(*last)))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>(),
    )
}

fn overall_line_cells(head: String, total: &OverallSums, markets: &[(usize, OverallSums, i64)], last: Option<i64>) -> Value {
    let mut cells: Vec<Value> = vec![Value::from(head)];
    cells.extend(total[..8].iter().map(|cell| Value::from(*cell)));
    cells.push(overall_market_cells(markets));
    cells.push(Value::from(total[8]));
    if let Some(last) = last {
        cells.push(Value::from(last));
    }
    Value::from(cells)
}

pub struct App {
    /// 第一个(默认的)市场的数据引擎。缓存、时钟这些各个市场共用的东西也从这里拿
    pub engine: Arc<Engine>,
    /// 看板管的市场, 第一个是默认的(页面没说看哪个市场时就是它)。至少有一个
    pub markets: Vec<Market>,
    pub watchlist: Arc<Watchlist>,
    pub remarks: Arc<Remarks>,
    pub api: Option<SharedApi>,
    pub workers: usize,
    pub assets: Assets,
    pub log: Log,
    pub flags: Arc<ApiUsers>,
    /// 各个地址在 Predict 上的第一笔成交(地址页的"账号与活跃")
    pub accounts: Arc<Accounts>,
    /// 导出全部地址一次只算一份(见 address_list)
    address_lock: Mutex<()>,
    /// 总览页缓存与按区间分的单飞锁(见 overall / overall_gzip)
    overall_cache: Mutex<IndexMap<String, CachedOverall>>,
    overall_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// 各个市场最近判了平局的轮次(平局提醒用, 见 [`App::recent_ties`])
    pub ties: Arc<Ties>,
    /// 平局 Telegram 机器人提醒
    pub telegram: Arc<TelegramNotifier>,
    /// 各个市场有没有停更、要不要换到新协议: 页面横幅和 Telegram 提醒
    pub health: Arc<Health>,
    /// 每天早上往 Telegram 发一条昨天的小结
    pub digest: Arc<Digest>,
    /// 全站异常盈利钱包检测、策略分析与持续追踪引擎
    pub anomaly: Arc<AnomalyEngine>,
    /// 钱包研究配置持久化与阶段 2–4 研究引擎存储
    pub research: Arc<super::research::ResearchStore>,
    /// 钱包研究这类重计算接口的结果缓存(见 memo.rs)
    pub memo: super::memo::Memo,
    /// 页面上改过东西的次数(观察列表、备注名、研究设置、复核、链上资金查询等): 结果缓存据此作废
    pub edits: std::sync::atomic::AtomicU64,
    /// 上一次联网自检的时间和结果(见 selfcheck.rs)
    pub selfcheck: Mutex<Option<(f64, Value)>>,
    started: AtomicBool,
    /// 叫"隔一阵子把用完的内存还给系统"的那个线程停下
    tidy: Arc<Signal>,
}

impl App {
    pub fn new(parts: Parts) -> App {
        let Parts { engine, watchlist, remarks, api, rebate_rate, workers, auto_days, keep_days, assets, log, api_check, poster, lab, more, telegram, tg_poster } = parts;
        let settings = Settings { workers, auto_days, keep_days, ..Settings::new(rebate_rate.clone()) };
        let several = !more.is_empty();
        let market_count = 1 + more.len();
        let ties = Arc::new(Ties::default());
        let telegram = Arc::new(TelegramNotifier::new(
            telegram,
            tg_poster,
            api.clone(),
            engine.zone.clone(),
            engine.series.clone(),
            market_count,
            log.clone(),
        ));
        let accounts = Arc::new(Accounts::new(engine.clone(), api.clone()));
        let anomaly_path = watchlist.path().map(|p| p.with_file_name("anomaly.json"));
        let research_path = watchlist.path().map(|p| p.with_file_name("research.json"));
        let anomaly = Arc::new(AnomalyEngine::new(
            engine.cache.clone(),
            api.clone(),
            accounts.clone(),
            telegram.clone(),
            engine.zone.clone(),
            anomaly_path,
            log.clone(),
        ));
        let research = Arc::new(super::research::ResearchStore::open(research_path, log.clone()));
        let health = Arc::new(Health::new(telegram.clone(), engine.zone.clone(), engine.clock.clone(), log.clone()));
        let key_ok = Arc::new(Mutex::new(f64::MIN));
        let mut markets = Vec::with_capacity(market_count);
        for (index, parts) in std::iter::once(MarketParts { engine: engine.clone(), lab, rebate_rate }).chain(more).enumerate() {
            // 同时管几个市场时, 运行窗口里的话前面写上是哪个市场的
            let label = market_label(&parts.engine.series, parts.engine.interval);
            let market_log = if several { tagged(&log, &label) } else { log.clone() };
            markets.push(Market::new(parts, &api, &settings, market_log, index < MAIN_MARKETS, &ties, &telegram, &anomaly, &health, &key_ok));
        }
        health.bind(
            markets
                .iter()
                .filter_map(|market| {
                    let syncer = market.syncer.clone()?;
                    Some(health::Source { series: market.engine.series.clone(), label: market.label.clone(), interval: market.engine.interval, syncer })
                })
                .collect(),
        );
        anomaly.bind_markets(&markets);
        let (watchlist, remarks) = (Arc::new(watchlist), Arc::new(remarks));
        let digest = Arc::new(Digest::new(
            telegram.clone(),
            health.clone(),
            markets.iter().map(TieSource::from_market).collect(),
            watchlist.clone(),
            remarks.clone(),
            engine.zone.clone(),
            engine.clock.clone(),
            log.clone(),
        ));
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
            markets,
            watchlist,
            remarks,
            api,
            workers,
            assets,
            log,
            flags,
            accounts,
            address_lock: Mutex::new(()),
            overall_cache: Mutex::new(IndexMap::new()),
            overall_locks: Mutex::new(HashMap::new()),
            ties,
            telegram,
            health,
            digest,
            anomaly,
            research,
            memo: super::memo::Memo::default(),
            edits: std::sync::atomic::AtomicU64::new(0),
            selfcheck: Mutex::new(None),
            started: AtomicBool::new(false),
            tidy: Arc::new(Signal::new()),
        }
    }

    /// 平局提醒和平局记录: `span` 这一段里, 各个市场判了平局的轮次和每天结算了几轮、平了几轮(见 [`Ties::recent`])。
    pub fn recent_ties(&self, span: TieSpan) -> Out<Arc<Value>> {
        self.ties.recent(&self.markets, span)
    }

    /// 钱包研究结果缓存用的数据版本(见 memo.rs)。
    pub fn memo_version(&self) -> super::memo::MemoVersion {
        let cache = &self.engine.cache;
        super::memo::MemoVersion {
            rounds: cache.rounds_version(),
            alerts: cache.alerts_version(),
            edits: self.edits.load(std::sync::atomic::Ordering::Acquire),
            flags: cache.flags_version(),
        }
    }

    /// 页面上改了东西(观察列表、备注名、研究设置等): 记着的研究结果都作废。
    pub fn note_edit(&self) {
        self.edits.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// 第一个(默认的)市场。
    pub fn primary(&self) -> &Market {
        &self.markets[0]
    }

    /// 汇总页: `span` 这一段(到某天为止的几天, 或者滚动近几个小时)里, 全部市场合起来每个地址一行 —— 总盈亏、成交额、轮数、胜负、
    /// 手续费、返佣、笔数, 和它在每个市场里各是多少(玩过哪几个市场)。`address` 给了就只要这一个地址(连同它按总盈亏排第几)。
    ///
    /// 回答: `{"end", "days", "dates", "pending", "markets": [...], "fields", "marketFields", "rows", "count"}`; 只要一个地址时
    /// 还有 `"rank"`(按总盈亏排第几)、`"volumeRank"`(按成交额排第几) 和 `"daily"`(它每一天的合计和各市场的, 各列见 dailyFields,
    /// 看每天的成交额用)。滚动近几个小时的没有 end、days、dates、daily, 换成一个 `"hours"`。
    /// markets 按看板管的先后, 每个是 `{"series", "label", "name", "group", "interval", "settled", "total", "ended", "missing",
    /// "addresses", "volume", "pnl", "fees", "rebates", "pending", "failed", "market", "pre", "preRounds", "preBase", "up", "down", "tie"}`
    /// (几天加起来; 还没算出来的天数、读不出来的天数)。volume 是各地址的成交额加起来(一笔成交买卖两边各算一次);
    /// market 是市场成交额(每笔成交只算吃单一侧, 和排行榜的"市场成交额"一样), pre 是其中开盘前成交的、preRounds 是有分段
    /// 成交额的轮数、preBase 是这几轮的市场成交额, up / down / tie 是涨、跌、平局各几轮(见 [`MarketSums`]);
    /// rows 每行的 markets 一格是 `[[第几个市场, 盈亏, 成交额, 轮数, 胜, 负, 手续费, 返佣, 笔数, 投入, 最后交易], ...]`(各列见 marketFields),
    /// 后面的 invested 是投入(算 ROI 用, 见 [`PersonDay::invested`](super::engine::PersonDay)), last 是最后交易秒。
    /// 总盈亏多的在前。和每天的合计一样: 要现算的(还没算过那一天的汇总)这次时间不够就先记成 pending, 页面过一会儿再来要。
    pub fn overall(&self, span: &OverallSpan, address: Option<&str>, wait: f64) -> Out<Value> {
        let wanted = address.map(str::to_ascii_lowercase);
        let (index, pending, daily) = self.overall_index(span, wanted.as_deref(), wait)?;
        match (wanted.as_deref(), daily) {
            (Some(addr), Some(daily)) => Ok(Self::overall_single_with_daily(&index, addr, pending, &daily)),
            (Some(addr), None) => self.overall_single_from_index(&index, addr, pending),
            (None, _) => Ok(Self::overall_all_from_index(&index, pending)),
        }
    }

    /// 只要这几个地址的(观察列表用: 整份有一万多个地址, 压缩以后还有 2 MB 左右): rows 里是有成交的那几个, 每一行和整份里的一样、
    /// 也是总盈亏多的在前; 不带 rank、volumeRank 和 daily。别的同 [`App::overall`]。
    pub fn overall_some(&self, span: &OverallSpan, addresses: &[String], wait: f64) -> Out<Value> {
        let (index, pending, _) = self.overall_index(span, None, wait)?;
        let mut found: Vec<&OverallPerson> = addresses.iter().filter_map(|address| index.by_key.get(&address.to_ascii_lowercase())).collect();
        found.sort_by_key(|person| person.rank);
        let mut reply = Self::overall_head(&index, pending);
        reply["rows"] = found.into_iter().map(OverallPerson::line).collect();
        Ok(reply)
    }

    /// 算好的那一份和还有几个市场没算完: 各市场的签名没变就用记着的, 不然现算(同一段日期一次只算一遍, 算全了才记着)。
    /// 现算的时候给了 `wanted`, 顺便要这个地址每一天的。
    fn overall_index(&self, span: &OverallSpan, wanted: Option<&str>, wait: f64) -> Out<(Arc<OverallIndex>, usize, Option<Vec<OverallDaySums>>)> {
        let key = span.key();
        if let Some(index) = self.cached_overall(&key, span) {
            return Ok((index, 0, None));
        }
        let lock = self.overall_lock(&key);
        let _flight = locked(&lock);
        if let Some(index) = self.cached_overall(&key, span) {
            return Ok((index, 0, None));
        }
        let sigs_before = self.overall_sigs(span);
        let (mut index, pending, complete, daily) = self.compute_overall(span, wanted, wait)?;
        // 算全了、算的这一会儿各市场的数据也没变, 才记着, 接在上一份后面
        let sigs = sigs_before.filter(|before| complete && before.len() == self.markets.len() && self.overall_sigs(span).as_ref() == Some(before));
        let Some(sigs) = sigs else {
            return Ok((Arc::new(index), pending, daily));
        };
        let before = locked(&self.overall_cache).get(&key).map(|entry| entry.index.clone());
        index.follow(before.as_deref());
        let index = Arc::new(index);
        self.put_overall_cache(key, CachedOverall { sigs: Arc::new(sigs), index: index.clone(), packed: [None, None] });
        Ok((index, pending, daily))
    }

    #[allow(clippy::type_complexity)]
    fn compute_overall(
        &self,
        span: &OverallSpan,
        wanted: Option<&str>,
        wait: f64,
    ) -> Out<(OverallIndex, usize, bool, Option<Vec<(OverallSums, Vec<(usize, OverallSums, i64)>)>>)> {
        struct RawPerson {
            address: String,
            total: OverallSums,
            last: i64,
            markets: Vec<(usize, OverallSums, i64)>,
            last_market: usize,
        }
        type DaySlot = Option<Out<Option<DayPeople>>>;
        let began = Instant::now();
        let parts_each = span.parts();
        let mut grid: Vec<Vec<DaySlot>> = (0..self.markets.len()).map(|_| (0..parts_each).map(|_| None).collect()).collect();
        let mut cold: Vec<(usize, usize)> = Vec::new();
        for (m_idx, (market, slots)) in self.markets.iter().zip(&mut grid).enumerate() {
            for (day_at, slot) in slots.iter_mut().enumerate() {
                match span.people(&market.engine, day_at, false) {
                    Ok(Some(found)) => *slot = Some(Ok(Some(found))),
                    Ok(None) => cold.push((m_idx, day_at)),
                    Err(fail) => *slot = Some(Err(fail)),
                }
            }
        }
        if !cold.is_empty() {
            let cores = std::thread::available_parallelism().map(usize::from).unwrap_or(2);
            let workers = if wait <= 0.0 { 1 } else { self.workers.min(cores).clamp(1, 4).min(cold.len()) };
            if workers <= 1 {
                for (pos, &(m_idx, day_at)) in cold.iter().enumerate() {
                    if pos > 0 && began.elapsed().as_secs_f64() >= wait {
                        break;
                    }
                    grid[m_idx][day_at] = Some(span.people(&self.markets[m_idx].engine, day_at, true));
                }
            } else {
                let cursor = AtomicUsize::new(0);
                let markets = &self.markets;
                let cold_ref = &cold;
                let parts: Vec<Vec<(usize, usize, Out<Option<DayPeople>>)>> = std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(workers);
                    for _ in 0..workers {
                        handles.push(scope.spawn(|| {
                            let mut out = Vec::new();
                            loop {
                                let pos = cursor.fetch_add(1, Ordering::Relaxed);
                                if pos >= cold_ref.len() {
                                    break;
                                }
                                if pos > 0 && began.elapsed().as_secs_f64() >= wait {
                                    break;
                                }
                                let (m_idx, day_at) = cold_ref[pos];
                                out.push((m_idx, day_at, span.people(&markets[m_idx].engine, day_at, true)));
                            }
                            out
                        }));
                    }
                    handles.into_iter().map(|handle| handle.join().unwrap_or_default()).collect()
                });
                for part in parts {
                    for (m_idx, day_at, res) in part {
                        grid[m_idx][day_at] = Some(res);
                    }
                }
            }
        }
        let mut people: IndexMap<String, RawPerson> = IndexMap::new();
        type DaySums = (OverallSums, Vec<(usize, OverallSums, i64)>);
        let mut daily: Option<Vec<DaySums>> = wanted.map(|_| vec![([0; 9], Vec::new()); parts_each]);
        let (mut pending, mut any_failed, mut broken) = (0usize, false, Vec::<String>::new());
        let mut summaries = Vec::with_capacity(self.markets.len());
        let mut buf = [0u8; 64];
        for (index, (market, row_slots)) in self.markets.iter().zip(grid).enumerate() {
            let engine = &market.engine;
            let mut sums: OverallSums = [0; 9];
            let mut flows = MarketSums::default();
            let (mut settled, mut total, mut ended, mut missing, mut waiting, mut failed) = (0i64, 0usize, 0usize, 0i64, 0usize, 0usize);
            let mut addresses = 0usize;
            for (day_at, slot) in row_slots.into_iter().enumerate() {
                let found = match slot.unwrap_or(Ok(None)) {
                    Ok(Some(found)) => found,
                    Ok(None) => {
                        waiting += 1;
                        continue;
                    }
                    Err(fail) => {
                        failed += 1;
                        any_failed = true;
                        broken.push(format!("{} {}: {fail}", market.label, span.part_name(day_at)));
                        continue;
                    }
                };
                settled += found.info.settled;
                total += found.info.total;
                ended += found.info.ended;
                missing += found.info.missing;
                flows.add(found.market);
                for row in found.rows.iter() {
                    let owned;
                    let key_ref: &str = if row.address.is_ascii() && row.address.len() <= buf.len() {
                        let bytes = row.address.as_bytes();
                        buf[..bytes.len()].copy_from_slice(bytes);
                        buf[..bytes.len()].make_ascii_lowercase();
                        std::str::from_utf8(&buf[..bytes.len()]).expect("ascii")
                    } else {
                        owned = row.address.to_ascii_lowercase();
                        &owned
                    };
                    let cells: OverallSums = [row.pnl, row.volume, row.rounds, row.wins, row.losses, row.fees, row.rebates, row.fills, row.invested];
                    for (sum, cell) in sums.iter_mut().zip(cells) {
                        *sum += cell;
                    }
                    if let (Some(wanted_key), Some(daily_vec)) = (wanted, daily.as_mut()) {
                        if wanted_key == key_ref {
                            let (day_total, markets) = &mut daily_vec[day_at];
                            day_total.iter_mut().zip(cells).for_each(|(sum, cell)| *sum += cell);
                            markets.push((index, cells, row.last));
                        }
                    }
                    let person = if let Some(person) = people.get_mut(key_ref) {
                        person
                    } else {
                        people.entry(key_ref.to_string()).or_insert_with(|| RawPerson {
                            address: row.address.clone(),
                            total: [0; 9],
                            last: 0,
                            markets: Vec::new(),
                            last_market: usize::MAX,
                        })
                    };
                    if person.last_market != index {
                        person.last_market = index;
                        addresses += 1;
                    }
                    for (sum, cell) in person.total.iter_mut().zip(cells) {
                        *sum += cell;
                    }
                    if row.last > person.last {
                        person.last = row.last;
                    }
                    match person.markets.iter_mut().find(|(at, _, _)| *at == index) {
                        Some((_, own, own_last)) => {
                            own.iter_mut().zip(cells).for_each(|(sum, cell)| *sum += cell);
                            if row.last > *own_last {
                                *own_last = row.last;
                            }
                        }
                        None => person.markets.push((index, cells, row.last)),
                    }
                }
            }
            pending += waiting;
            let (name, group) = market_asset(engine.series.as_str());
            summaries.push(json!({
                "series": engine.series, "label": market.label, "name": name, "group": group, "interval": engine.interval,
                "settled": settled, "total": total, "ended": ended, "missing": missing, "addresses": addresses,
                "pnl": sums[0], "volume": sums[1], "fees": sums[5], "rebates": sums[6], "invested": sums[8], "pending": waiting, "failed": failed,
                "market": flows.market, "pre": flows.pre, "preRounds": flows.pre_rounds, "preBase": flows.pre_base,
                "up": flows.up, "down": flows.down, "tie": flows.tie,
            }));
        }
        if let Some(first) = broken.first() {
            (self.log)(&format!("[注意] 汇总页有 {} 个市场的日子读不出来, 比如 {first}", broken.len()));
        }
        let count_all = people.len();
        let entries: Vec<(String, RawPerson)> = people.into_iter().collect();
        let mut pnl_idx: Vec<usize> = (0..entries.len()).collect();
        pnl_idx.sort_by(|&a, &b| {
            let (pa, pb) = (&entries[a].1, &entries[b].1);
            pb.total[0].cmp(&pa.total[0]).then(pb.total[1].cmp(&pa.total[1])).then_with(|| pa.address.cmp(&pb.address))
        });
        let mut vol_idx: Vec<usize> = (0..entries.len()).collect();
        vol_idx.sort_by(|&a, &b| {
            let (pa, pb) = (&entries[a].1, &entries[b].1);
            pb.total[1].cmp(&pa.total[1]).then(pb.total[0].cmp(&pa.total[0])).then_with(|| pa.address.cmp(&pb.address))
        });
        let mut ranks = vec![0usize; entries.len()];
        let mut vol_ranks = vec![0usize; entries.len()];
        let mut order = Vec::with_capacity(entries.len());
        for (pos, &idx) in pnl_idx.iter().enumerate() {
            ranks[idx] = pos + 1;
            order.push(entries[idx].0.clone());
        }
        for (pos, &idx) in vol_idx.iter().enumerate() {
            vol_ranks[idx] = pos + 1;
        }
        let mut by_key = HashMap::with_capacity(entries.len());
        for (idx, (key, mut raw)) in entries.into_iter().enumerate() {
            raw.markets.sort_by(|a, b| b.1[0].abs().cmp(&a.1[0].abs()).then(a.0.cmp(&b.0)));
            by_key.insert(
                key,
                OverallPerson {
                    address: raw.address,
                    total: raw.total,
                    last: raw.last,
                    markets: raw.markets,
                    rank: ranks[idx],
                    volume_rank: vol_ranks[idx],
                    trail: Trail::default(),
                },
            );
        }
        let complete = pending == 0 && !any_failed;
        Ok((
            OverallIndex { span: span.clone(), summaries, count_all, order, by_key, edition: None, gone: HashMap::new() },
            pending,
            complete,
            daily,
        ))
    }

    /// 回答里不分地址的那几项: 是哪一段、还有几份没算出来、各市场的概况、各列叫什么、一共几个地址。
    fn overall_head(index: &OverallIndex, pending: usize) -> Value {
        let mut head = match &index.span {
            OverallSpan::Days { end, dates } => {
                json!({"end": end.to_string(), "days": dates.len(), "dates": dates.iter().map(Date::to_string).collect::<Vec<_>>()})
            }
            OverallSpan::Recent(hours) => json!({"hours": hours}),
        };
        head["pending"] = json!(pending);
        head["markets"] = json!(index.summaries);
        head["fields"] = json!(OVERALL_FIELDS);
        head["marketFields"] = json!(OVERALL_MARKET_FIELDS);
        head["count"] = json!(index.count_all);
        head
    }

    fn overall_all_from_index(index: &OverallIndex, pending: usize) -> Value {
        let rows: Vec<Value> = index
            .order
            .iter()
            .filter_map(|key| index.by_key.get(key))
            .map(OverallPerson::line)
            .collect();
        let mut reply = Self::overall_head(index, pending);
        reply["rows"] = Value::from(rows);
        reply
    }

    fn overall_single_with_daily(
        index: &OverallIndex,
        wanted: &str,
        pending: usize,
        daily: &[OverallDaySums],
    ) -> Value {
        let mut reply = Self::overall_head(index, pending);
        if let Some(me) = index.by_key.get(wanted) {
            reply["rows"] = Value::from(vec![me.line()]);
            reply["rank"] = Value::from(me.rank);
            reply["volumeRank"] = Value::from(me.volume_rank);
        } else {
            reply["rows"] = Value::from(Vec::<Value>::new());
            reply["rank"] = Value::Null;
            reply["volumeRank"] = Value::Null;
        }
        let OverallSpan::Days { dates, .. } = &index.span else {
            return reply; // 滚动近几个小时的只有一份, 不分天
        };
        reply["daily"] = Value::from(
            dates
                .iter()
                .zip(daily)
                .map(|(day, (total, markets))| {
                    let mut markets = markets.clone();
                    markets.sort_by(|a, b| b.1[1].cmp(&a.1[1]).then(a.0.cmp(&b.0)));
                    overall_line_cells(day.to_string(), total, &markets, None)
                })
                .collect::<Vec<_>>(),
        );
        reply["dailyFields"] = json!(OVERALL_DAILY_FIELDS);
        reply
    }

    fn overall_single_from_index(&self, index: &OverallIndex, addr: &str, pending: usize) -> Out<Value> {
        let wanted = addr.to_ascii_lowercase();
        let parts = index.span.parts();
        let mut daily: Vec<OverallDaySums> = vec![([0; 9], Vec::new()); parts];
        if let Some(me) = index.by_key.get(&wanted) {
            if parts == 1 {
                daily[0] = (me.total, me.markets.clone());
            } else {
                for &(mkt_idx, _, _) in &me.markets {
                    let Some(market) = self.markets.get(mkt_idx) else {
                        continue;
                    };
                    for (day_at, (day_total, markets)) in daily.iter_mut().enumerate() {
                        let Ok(Some(found)) = index.span.people(&market.engine, day_at, true) else {
                            continue;
                        };
                        if let Some(row) = found.rows.iter().find(|row| row.address.eq_ignore_ascii_case(&wanted)) {
                            let cells: OverallSums =
                                [row.pnl, row.volume, row.rounds, row.wins, row.losses, row.fees, row.rebates, row.fills, row.invested];
                            day_total.iter_mut().zip(cells).for_each(|(sum, cell)| *sum += cell);
                            markets.push((mkt_idx, cells, row.last));
                        }
                    }
                }
            }
        }
        Ok(Self::overall_single_with_daily(index, &wanted, pending, &daily))
    }

    fn put_overall_cache(&self, key: String, entry: CachedOverall) {
        let mut cache = locked(&self.overall_cache);
        cache.shift_remove(&key);
        if cache.len() >= 8 {
            cache.shift_remove_index(0);
        }
        cache.insert(key, entry);
    }

    fn cached_overall(&self, key: &str, span: &OverallSpan) -> Option<Arc<OverallIndex>> {
        let (sigs, index) = {
            let mut cache = locked(&self.overall_cache);
            let found = cache.shift_remove(key)?;
            let entry = (found.sigs.clone(), found.index.clone());
            cache.insert(key.to_string(), found);
            entry
        };
        if sigs.len() != self.markets.len() {
            return None;
        }
        let still_valid = self.markets.iter().zip(sigs.iter()).all(|(market, expected)| span.signatures(&market.engine).is_ok_and(|now| now == *expected));
        still_valid.then_some(index)
    }

    fn overall_sigs(&self, span: &OverallSpan) -> Option<Vec<Vec<String>>> {
        self.markets.iter().map(|market| span.signatures(&market.engine).ok()).collect()
    }

    fn overall_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut locks = locked(&self.overall_locks);
        if let Some(lock) = locks.get(key) {
            return lock.clone();
        }
        if locks.len() >= 64 {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(key.to_string(), lock.clone());
        lock
    }

    /// 汇总页整份响应(无单一地址过滤): 用各市场日期签名校验缓存, 并单飞压缩成 gzip 字节流。
    pub fn overall_gzip(&self, span: &OverallSpan, wait: f64) -> Out<Arc<Vec<u8>>> {
        let (index, pending, _) = self.overall_index(span, None, wait)?;
        Ok(self.overall_packed(&index, pending, false))
    }

    /// 算好的一份整个写出来、压好。记着的那一份只压一次; `stamped`: 带上版本(页面以后凭它只要变了的)。
    fn overall_packed(&self, index: &Arc<OverallIndex>, pending: usize, stamped: bool) -> Arc<Vec<u8>> {
        let (key, slot) = (index.span.key(), usize::from(stamped));
        let lock = self.overall_lock(&key);
        let _flight = locked(&lock);
        let kept = locked(&self.overall_cache).get(&key).filter(|entry| Arc::ptr_eq(&entry.index, index)).and_then(|entry| entry.packed[slot].clone());
        if let Some(packed) = kept {
            return packed;
        }
        let mut data = Self::overall_all_from_index(index, pending);
        if let Some(edition) = index.edition.filter(|_| stamped) {
            data["version"] = json!(edition.to_string());
        }
        let packed = Arc::new(super::gzip(dumps(&data, Json::COMPACT).as_bytes(), 5));
        if let Some(entry) = locked(&self.overall_cache).get_mut(&key).filter(|entry| Arc::ptr_eq(&entry.index, index)) {
            entry.packed[slot] = Some(packed.clone());
        }
        packed
    }

    /// 汇总页不要整份的时候(整份有一万多个地址, 压缩以后还有 2 MB 左右)。回答里除了 rows 别的都和整份一样, 另外多几项:
    /// - 没给 `since`: 照 `want` 只给前几名, 合计和顺便要的那个地址在 `"brief"` 里(见 [`OverallIndex::brief`])。
    /// - 给了 `since`(页面手上那一份整份的 version): 只给从那以后变了的(见 [`OverallIndex::changes`]; 多 `"since"`、`"gone"`);
    ///   说不清变了哪些就给整份。还有市场没算完(pending)的时候先照 `want` 给前几名, 过一会儿再来要。
    ///
    /// 带着 `"version"` 的才能拿来当下一次的 `since`; 有市场还没算完、读不出来的没有。
    pub fn overall_part(&self, span: &OverallSpan, want: &Top, since: Option<&str>, wait: f64) -> Out<OverallPart> {
        let (index, pending, _) = self.overall_index(span, None, wait)?;
        let mut reply = Self::overall_head(&index, pending);
        if let Some(edition) = index.edition {
            reply["version"] = json!(edition.to_string());
        }
        let Some(since) = since.filter(|_| pending == 0) else {
            let (brief, rows) = index.brief(want);
            reply["brief"] = brief;
            reply["rows"] = Value::from(rows);
            return Ok(OverallPart::Piece(reply));
        };
        let Some((rows, gone)) = index.changes(since) else {
            return Ok(OverallPart::Whole(self.overall_packed(&index, 0, true)));
        };
        reply["since"] = json!(since);
        reply["rows"] = Value::from(rows);
        reply["gone"] = json!(gone);
        Ok(OverallPart::Piece(reply))
    }

    /// 页面要看的市场: `series` 是系列名, 空的是第一个(默认的)市场; 看板没管这个市场的不认。
    pub fn market(&self, series: &str) -> Out<&Market> {
        let wanted = crate::py::strip(series);
        if wanted.is_empty() {
            return Ok(self.primary());
        }
        self.markets.iter().find(|market| market.engine.series == wanted).ok_or_else(|| {
            let shown = wanted.len() <= 60 && wanted.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
            Fail::bad(if shown { format!("看板没有管这个市场: {wanted}") } else { "看板没有管这个市场".to_string() })
        })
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
        for market in &self.markets {
            if let Some(syncer) = market.syncer.clone() {
                launch("predict-sync", Box::new(move || syncer.run()));
            }
            if let Some(live) = market.live.clone() {
                launch("predict-live", Box::new(move || live.run()));
            }
            if let Some(book) = market.book.clone() {
                launch("predict-book", Box::new(move || book.run()));
            }
            market.lab.start();
        }
        self.flags.start();
        if self.api.is_some() && self.telegram.is_configured() {
            let sources: Vec<TieSource> = self.markets.iter().map(TieSource::from_market).collect();
            self.telegram.start(sources);
        }
        if self.api.is_some() {
            let health = self.health.clone();
            launch("predict-health", Box::new(move || health.run()));
        }
        if self.api.is_some() && self.telegram.is_configured() {
            let digest = self.digest.clone();
            launch("predict-digest", Box::new(move || digest.run()));
        }
        self.anomaly.start(self.engine.clock.clone());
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
        if let Some(api) = &self.api {
            api.stop();
        }
        for market in &self.markets {
            market.stop();
        }
        self.flags.stop();
        self.telegram.stop();
        self.health.stop();
        self.digest.stop();
        self.anomaly.stop();
        self.tidy.stop();
    }

    // -- 各个接口的数据 ----------------------------------------------------- //
    /// 第一个(默认的)市场的 meta。
    pub fn meta(&self) -> Value {
        self.meta_for(self.primary())
    }

    /// 页面启动时要的: 版本、时区、各列的名字, 和这个市场的系列、一轮多长; `markets` 是看板管的全部市场(页面上切换用)。
    pub fn meta_for(&self, market: &Market) -> Value {
        let engine = &market.engine;
        let today = engine.today();
        json!({
            "version": APP_VERSION,
            // 这一版的来历: 版本号、提交号(前 7 位)、构建时间、比较用的 id(/api/status 里也带着 id, 页面发现变了就提示刷新)
            "build": crate::version::build().json(),
            "snapshot": false,
            "series": engine.series,
            "interval": engine.interval,
            // 轮次的开始时间对齐到哪: 开始时间 = interval 的整数倍 + roundOffset(页面算每一轮什么时候收盘)
            "roundOffset": engine.offset,
            "market": market.json(),
            "markets": self.markets.iter().map(Market::json).collect::<Vec<_>>(),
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
            "lab": {"managed": market.lab.record, "hasBook": market.lab.store_path().exists(), "maxDays": BOOK_MAX_DAYS, "maxGrid": BOOK_MAX_GRID},
            "telegram": self.telegram.status(),
            "anomaly": self.anomaly.status_summary(),
        })
    }

    /// 第一个市场每天的合计(见 `Market::totals`)。
    #[cfg(test)]
    pub fn totals(&self, end: Date, count: usize, wait: f64) -> Out<Value> {
        self.primary().totals(end, count, wait)
    }

    /// 第一个市场每天各轮的概况(见 `Market::round_days`)。
    #[cfg(test)]
    pub fn round_days(&self, end: Date, count: usize, wait: f64) -> Out<Vec<u8>> {
        self.primary().round_days(end, count, wait)
    }

    /// 到 `end` 为止 `count` 天里出现过的地址, 同一个地址只算一次, 带着各自的 API 用户标记(导出、拿去 predict.fun 查用)。
    ///
    /// 回答是写好的 JSON 文本(几十天的地址能有十几万个: 不先搭一棵 serde_json 的树, 直接写):
    /// `{"end", "days", "counted"(算进来了几天), "failed": [{"date", "error"}], "total", "api", "human", "none", "unknown", "fields", "rows"}`。
    /// rows 一个地址一行(各列见 fields), 参与轮数多的在前(一样多的, 最近出现的在前, 再按地址);
    /// 标记: 1 是 API 用户、0 不是、2 平台上查不到这个账户、null 还没查过。
    /// 一次只算一份: 同时来的几个请求排着队(要把好几十天的汇总都展开, 一起算只会更慢、更占内存)。
    pub fn address_list(&self, market: &Market, end: Date, count: usize) -> Out<Vec<u8>> {
        use std::fmt::Write as _;
        let _one_at_a_time = locked(&self.address_lock);
        let days: Vec<Date> = (0..count as i64).filter_map(|back| clock::shift_date(end, -back)).collect();
        let (seen, failed, counted) = market.engine.seen_addresses(&days);
        if let Some((day, detail)) = failed.last() {
            (self.log)(&format!("[注意] 导出地址时有 {} 天的数据读不出来, 比如 {day}: {detail}", failed.len()));
        }
        let flags = self.engine.cache.get_flags::<&str>(None)?;
        let mut rows: Vec<(&String, &Seen, Option<i64>)> = seen.iter().map(|(key, item)| (key, item, flags.get(key).map(|entry| entry.0))).collect();
        rows.sort_unstable_by(|left, right| {
            (std::cmp::Reverse(left.1.rounds), std::cmp::Reverse(left.1.last), left.0).cmp(&(std::cmp::Reverse(right.1.rounds), std::cmp::Reverse(right.1.last), right.0))
        });
        let tally = |flag: Option<i64>| rows.iter().filter(|row| row.2 == flag).count();
        let broken: Vec<Value> = failed.iter().map(|(day, _)| json!({"date": day.to_string(), "error": "这一天的数据读不出来, 详情见运行窗口"})).collect();
        let head = json!({
            "end": end.to_string(), "days": count, "counted": counted, "failed": broken,
            "total": rows.len(), "api": tally(Some(FLAG_YES)), "human": tally(Some(FLAG_NO)), "none": tally(Some(FLAG_NONE)), "unknown": tally(None),
            "fields": ["address", "flag", "days", "rounds", "pnl", "last"],
        });
        let mut text = dumps(&head, Json::COMPACT);
        text.pop(); // 去掉结尾的 "}", 接着写 rows
        text.reserve(rows.len() * 80);
        text.push_str(",\"rows\":[");
        for (index, (_, item, flag)) in rows.iter().enumerate() {
            if index > 0 {
                text.push(',');
            }
            text.push('[');
            text.push_str(&dumps(&Value::from(item.spelling.as_str()), Json::COMPACT));
            let _ = match flag {
                Some(flag) => write!(text, ",{flag}"),
                None => write!(text, ",null"),
            };
            let _ = write!(text, ",{},{},{},\"{}\"]", item.days, item.rounds, item.pnl, item.last);
        }
        text.push_str("]}");
        Ok(text.into_bytes())
    }

    /// 让下一次 `status()` 重新算(各个市场都是; 测试里用)。
    #[cfg(test)]
    pub fn forget_status(&self) {
        for market in &self.markets {
            market.forget_status();
        }
    }

    /// 这些地址的昵称(小写地址 -> 昵称, 没有昵称的是空字符串); 缓存里没有的去接口查。
    pub fn names(&self, addresses: &[String]) -> Out<IndexMap<String, String>> {
        self.names_limited(addresses, usize::MAX)
    }

    /// 同 [`App::names`], 但这一次最多去网上查 `max_fetch` 个(按给的先后): 钱包研究这些一次列几百个地址的接口用,
    /// 不然几百个新地址要在这个请求里查上二三十秒(接口出问题时每次都重查)。没查的照旧用缓存里有的, 下一次再补。
    pub fn names_limited(&self, addresses: &[String], max_fetch: usize) -> Out<IndexMap<String, String>> {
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
        if unknown.len() > max_fetch {
            // 这次不去查的: 缓存里有旧昵称(过期了)的照样先用着
            let rest = unknown.split_off(max_fetch);
            for (key, name) in cache.names_of(&rest)? {
                known.entry(key).or_insert(name);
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

    /// 把页面和这个市场这几天的数据打成一个可以离线打开的 HTML 文件。
    pub fn snapshot(&self, market: &Market, days: &[Date], detail_top: usize, with_watchlist: bool) -> Out<String> {
        super::snapshot::build_snapshot(self, market, days, detail_top, with_watchlist)
    }
}

/// 没有后台同步时, /api/status 里 sync 那一项的样子。
pub fn idle_sync() -> Value {
    json!({"enabled": false, "blocked": null, "held": false, "jobs": []})
}
