//! `predict web`: 按命令行参数把看板搭起来, 然后启动服务(或者导出一份离线快照)。

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};

use jiff::civil::Date;

use crate::api::{self, ApiError};
use crate::cache::{self, Cache};
use crate::cli::Common;
use crate::clock::{self, shift_date};
use crate::dec::Dec;
use crate::error::{Error, Res};
use crate::rank;

use super::app::{App, MarketParts, Parts};
use super::assets::Assets;
use super::engine::Engine;
use super::http::{Listening, Refusal, Server, NO_PASSWORD_ENV, PASSWORD_ENV};
use super::lab::Lab;
use super::remarks::Remarks;
use super::watch::Watchlist;
use super::{system_clock, Clock, Fail, Log, SharedApi};

#[derive(Clone, Debug)]
pub struct Options {
    pub host: String,
    pub port: u16,
    /// --public-url 和环境变量 PREDICT_PUBLIC_URL 里写的地址
    pub public_urls: Vec<String>,
    /// 启动后自动用浏览器打开
    pub open: bool,
    pub tz: String,
    pub series: String,
    pub cache_dir: PathBuf,
    pub watchlist: PathBuf,
    /// 备注名保存在哪个文件; 没给就和观察列表放在同一个目录, 叫 remarks.json
    pub remarks: Option<PathBuf>,
    pub offline: bool,
    pub no_api_check: bool,
    /// 自动补拉今天往前几天; 0 只拉今天, -1 不自动拉
    pub backfill: i64,
    pub workers: i64,
    /// 排行缓存只保留最近几天; 0 表示一直留着
    pub cache_keep_days: u32,
    /// 要不要顺带在后台录订单簿
    pub record: bool,
    /// 不启动服务, 把看板和数据导出成一个离线网页文件
    pub export: Option<PathBuf>,
    /// 配合 export: 快照的最后一天
    pub date: String,
    /// 配合 export: 快照包含几天
    pub days: i64,
    /// 配合 export: 每天盈亏最多的前后各多少个地址带逐轮明细
    pub detail_top: i64,
    /// 配合 export: 快照里不带观察列表、备注名和备注
    pub no_watchlist: bool,
    pub api_key: Option<String>,
    pub testnet: bool,
    pub base_url: Option<String>,
    pub maker_rebate_bps: Option<i64>,
    /// 显示每一个网页请求
    pub verbose: bool,
    /// 页面文件从这个目录读, 而不是用打进程序里的那一份
    pub web_dir: Option<PathBuf>,
    /// 访问密码(环境变量 PREDICT_WEB_PASSWORD)
    pub password: Option<String>,
    /// 对外开放又没设访问密码时也照样启动(前面另有访问控制)
    pub no_password: bool,
    /// 平局 Telegram 提醒 Bot Token(环境变量 PREDICT_TG_BOT_TOKEN)
    pub tg_bot_token: Option<String>,
    /// 平局 Telegram 提醒接收会话 ID(环境变量 PREDICT_TG_CHAT_ID)
    pub tg_chat_id: Option<String>,
    /// 平局 Telegram 提醒范围: crypto / all(环境变量 PREDICT_TG_TIE_SCOPE)
    pub tg_tie_scope: Option<String>,
    /// 自定义 Telegram Bot API 地址(环境变量 PREDICT_TG_API_BASE)
    pub tg_api_base: Option<String>,
    /// Telegram 消息附带的看板跳转基准地址(取 --public-url 第一项或环境变量 RAILWAY_PUBLIC_DOMAIN)
    pub tg_board_url: Option<String>,
    /// 启动时自动从接口发现更多短周期涨跌市场(环境变量 PREDICT_DISCOVER_SERIES=1)
    pub discover_series: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            host: super::DEFAULT_HOST.into(),
            port: super::DEFAULT_PORT,
            public_urls: Vec::new(),
            open: false,
            tz: clock::DEFAULT_TZ.into(),
            series: api::DEFAULT_SERIES.into(),
            cache_dir: PathBuf::from("cache"),
            watchlist: PathBuf::from("watchlist.json"),
            remarks: None,
            offline: false,
            no_api_check: false,
            backfill: 1,
            workers: rank::DEFAULT_WORKERS,
            cache_keep_days: 0,
            record: false,
            export: None,
            date: "today".into(),
            days: 1,
            detail_top: 20,
            no_watchlist: false,
            api_key: None,
            testnet: false,
            base_url: None,
            maker_rebate_bps: None,
            verbose: false,
            web_dir: None,
            password: None,
            no_password: false,
            tg_bot_token: None,
            tg_chat_id: None,
            tg_tie_scope: None,
            tg_api_base: None,
            tg_board_url: None,
            discover_series: false,
        }
    }
}

impl Options {
    fn base_url(&self) -> String {
        match (&self.base_url, self.testnet) {
            (Some(url), _) if !url.is_empty() => url.clone(),
            (_, true) => api::TESTNET_URL.to_string(),
            (_, false) => api::MAINNET_URL.to_string(),
        }
    }

    /// 备注名文件: 给了 --remarks 就用它, 没给就和观察列表放在同一个目录, 叫 remarks.json。
    pub fn remarks_path(&self) -> PathBuf {
        self.remarks.clone().unwrap_or_else(|| self.watchlist.with_file_name(REMARKS_FILE))
    }

    /// Telegram 提醒的运行设置文件(开关与监控范围): 和观察列表放在同一个目录, 叫 telegram.json。
    pub fn telegram_settings_path(&self) -> PathBuf {
        let candidate = self.watchlist.with_file_name(TELEGRAM_SETTINGS_FILE);
        if same_file(&candidate, &self.watchlist) || same_file(&candidate, &self.remarks_path()) {
            self.cache_dir.join(TELEGRAM_SETTINGS_FILE)
        } else {
            candidate
        }
    }

    /// 能不能录订单簿: 离线模式、导出快照时不录; 主网没有 API Key 也录不了。
    fn can_record(&self) -> bool {
        let filled = |text: &Option<String>| text.as_deref().is_some_and(|text| !text.is_empty());
        !self.offline && self.export.is_none() && (filled(&self.api_key) || self.testnet || filled(&self.base_url))
    }
}

/// 没给 --remarks 时备注名文件的名字(放在观察列表旁边)
pub const REMARKS_FILE: &str = "remarks.json";
/// Telegram 提醒运行设置的文件名(放在观察列表旁边, 重新部署/重启后保持开关与监控范围)
pub const TELEGRAM_SETTINGS_FILE: &str = "telegram.json";

/// 没写 --series 时看板也可以从这个环境变量读管哪几个市场(容器里改启动命令不方便)
pub const SERIES_ENV: &str = "PREDICT_SERIES";
/// 没写 --series、也没设 PREDICT_SERIES 时看板管的市场: Predict 上能开盘前预挂的全部市场(和 huice 的预挂卡片一样)。
/// 常用的 BTC 5 分钟(页面默认看的)、BTC 15 分钟、ETH 5 分钟排在前面(后台同步优先, 见 app::MAIN_MARKETS), 然后是
/// 别的加密货币(15 分钟、5 分钟、1 小时、日涨跌), 黄金和原油, 亚洲个股, 美股和 ETF(这些只在开市的时候有轮次)。
pub const DEFAULT_MARKETS: [&str; 29] = [
    "btc-updown-5m",
    "btc-updown-15m",
    "eth-updown-5m",
    "eth-updown-15m",
    "bnb-updown-5m",
    "bnb-updown-15m",
    "btc-updown-1h",
    "eth-updown-1h",
    "bnb-updown-1h",
    "btc-updown-1d",
    "eth-updown-1d",
    "bnb-updown-1d",
    "xau-updown-15m",
    "cl-updown-15m",
    "unitree-updown-15m",
    "skhynix-updown-15m",
    "zhipu-updown-15m",
    "nvda-updown-15m",
    "msft-updown-15m",
    "googl-updown-15m",
    "meta-updown-15m",
    "amzn-updown-15m",
    "avgo-updown-15m",
    "mu-updown-15m",
    "sndk-updown-15m",
    "tsm-updown-15m",
    "spcx-updown-15m",
    "qqq-updown-15m",
    "spy-updown-15m",
];
/// 环境变量开启启动自动发现短周期涨跌市场
pub const DISCOVER_SERIES_ENV: &str = "PREDICT_DISCOVER_SERIES";
/// 一个看板最多手写几个市场(每个市场都有自己的后台同步, 要占接口额度; 排在前面三个以外的会让一让, 见 app::MAIN_MARKETS)
pub const MAX_MARKETS: usize = 40;
/// 开启 `--discover-series` 时自动发现并追加的短周期市场总上限
pub const MAX_DISCOVERED_MARKETS: usize = 60;

/// --series 里写的市场: 逗号或空格隔开, 去掉重复的, 先后照写的(第一个是页面默认看的)。
pub fn market_list(text: &str) -> Res<Vec<String>> {
    let mut list: Vec<String> = Vec::new();
    for item in text.split(|c: char| c == ',' || crate::py::is_space(c)).map(crate::py::strip).filter(|item| !item.is_empty()) {
        let fine = item.len() <= 60 && item.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-') && !item.starts_with('-');
        if !fine {
            return Err(Error::usage(format!("--series 里的 \"{item}\" 不像系列名(小写字母、数字和连字符, 比如 btc-updown-5m)")));
        }
        if !list.iter().any(|known| known == item) {
            list.push(item.to_string());
        }
    }
    if list.is_empty() {
        return Err(Error::usage("--series 至少要写一个系列"));
    }
    if list.len() > MAX_MARKETS {
        return Err(Error::usage(format!("--series 最多写 {MAX_MARKETS} 个市场")));
    }
    Ok(list)
}

/// 两个路径是不是同一个文件(还不存在的文件按写法比)。
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => match (std::path::absolute(a), std::path::absolute(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => a == b,
        },
    }
}

/// 命令没办成: 给用户看的一行话, 和退出码。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Halt {
    pub line: String,
    pub code: u8,
}

impl From<Error> for Halt {
    fn from(err: Error) -> Halt {
        Halt { line: err.line(), code: err.exit_code() }
    }
}

impl From<Fail> for Halt {
    fn from(fail: Fail) -> Halt {
        match fail {
            Fail::Api(err) => Error::Api(err).into(),
            Fail::Bad(message) => Error::Usage(message).into(),
            other => Halt { line: format!("错误: {other}"), code: 1 },
        }
    }
}

impl From<std::io::Error> for Halt {
    fn from(err: std::io::Error) -> Halt {
        Halt { line: format!("错误: {err}"), code: 1 }
    }
}

fn internal(fail: Fail) -> Error {
    match fail {
        Fail::Api(err) => Error::Api(err),
        other => Error::usage(other.to_string()),
    }
}

/// 启动时最多等接口几秒(市场的设置、自动发现市场): 接口连不上时客户端要重试好一阵, 不能让看板跟着一直起不来。
pub const MARKET_WAIT: f64 = 8.0;

/// 一个市场的设置: (一轮多少秒, 对齐偏移, 返佣万分比)。
pub type MarketInfo = (i64, i64, i64);

/// 一个市场的设置: 缓存里有而且没过期就直接用, 不然去接口问(问到了存进缓存); 接口没问到时, 缓存里有旧的也先用,
/// 这时把没问到的原因一起给出来。
fn market_settings(cache: &Cache, series: &str, api: Option<&SharedApi>, now: f64) -> Res<(MarketInfo, Option<Error>)> {
    let mut connect = || -> Res<()> { Ok(()) };
    let mut load = || -> Res<MarketInfo> {
        match api {
            Some(api) => rank::load_series_info(api.as_ref(), series),
            None => Err(Error::Api(ApiError::network("接口客户端没有建好"))),
        }
    };
    let online: Option<&mut dyn FnMut() -> Res<()>> = if api.is_some() { Some(&mut connect) } else { None };
    match rank::series_settings(cache, series, now, online, &mut load, false) {
        Ok(found) => Ok((found, None)),
        Err(err) => match saved_settings(cache, series) {
            Some(saved) => Ok((saved, Some(err))),
            None => Err(err),
        },
    }
}

/// 缓存里上次存的设置, 旧的也行; 从来没存过是 `None`。
fn saved_settings(cache: &Cache, series: &str) -> Option<MarketInfo> {
    cache.get_series_info(series).ok().flatten().map(|info| (info.0, info.1, info.2))
}

/// 启动时各个市场的设置, 先后照 --series 写的, 第一个是看板默认的市场。一起去问, 最多等 `wait` 秒。
///
/// 接口报错、连不上、到时间还没回的, 用缓存里上次存的(旧的也行), 在运行窗口里说一声: 接口出问题时重启, 看板照样起得来,
/// 存下来的数据照常能看。到时间没回的后台照样问着, 问到了存下来, 下次启动用。
///
/// 从来没存过的: 第一个市场非有不可, 一直等到有结果, 还是没有就把原因报出去; 别的市场这次先不显示。
pub fn markets_at_start(
    listed: &[String],
    cache: &Arc<Cache>,
    api: Option<&SharedApi>,
    now: &Clock,
    log: &Log,
    wait: f64,
) -> Res<Vec<(String, MarketInfo)>> {
    // 第一个市场从来没存过设置: 没有它就没东西可看, 到了时间也接着等
    let must = listed.first().filter(|first| saved_settings(cache, first).is_none());
    let (sender, answers) = mpsc::channel::<(String, Res<(MarketInfo, Option<Error>)>)>();
    for series in listed {
        let (sender, cache, api, now, series) = (sender.clone(), cache.clone(), api.cloned(), now.clone(), series.clone());
        let ask = move || {
            let found = market_settings(&cache, &series, api.as_ref(), now());
            let _ = sender.send((series, found));
        };
        if let Err(err) = super::spawn("predict-market", ask) {
            log(&format!("[注意] 问市场设置的线程启动不了: {err}"));
        }
    }
    drop(sender);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(wait);
    let mut found = std::collections::HashMap::new();
    while found.len() < listed.len() {
        let answer = if must.is_some_and(|first| !found.contains_key(first)) {
            answers.recv().ok()
        } else {
            answers.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).ok()
        };
        let Some((series, settings)) = answer else {
            break; // 到时间了, 或者问的线程都结束了
        };
        found.insert(series, settings);
    }
    let mut kept = Vec::new();
    let mut old: Vec<(&String, String)> = Vec::new(); // 用了上次存的设置的市场, 和没问到的原因
    for (index, series) in listed.iter().enumerate() {
        let (settings, problem) = match found.remove(series) {
            Some(Ok((settings, problem))) => (settings, problem.map(|err| err.line())),
            Some(Err(err)) if index == 0 => return Err(err),
            Some(Err(err)) => {
                log(&format!("[注意] 市场 {series} 的设置读不出来({}), 这次先不显示它; 接口能连上以后重启看板就有了", err.line()));
                continue;
            }
            None => match saved_settings(cache, series) {
                Some(saved) => (saved, Some(format!("等了 {wait:.0} 秒没等到, 接口可能连不上"))),
                None if index == 0 => return Err(Error::Api(ApiError::network(format!("市场 {series} 的设置没问到")))),
                None => {
                    log(&format!(
                        "[注意] 市场 {series} 的设置 {wait:.0} 秒内没问到(接口可能连不上), 这次先不显示它; 问到以后会存下来, 重启看板就有了"
                    ));
                    continue;
                }
            },
        };
        if let Some(problem) = problem {
            old.push((series, problem));
        }
        kept.push((series.clone(), settings));
    }
    if let Some((series, problem)) = old.first() {
        let which = if old.len() == 1 { format!("市场 {series} ") } else { format!("{} 个市场", old.len()) };
        log(&format!(
            "[注意] {which}的设置(一轮多长、返佣比例)这次没问到({problem}), 先用上次存的; 存下来的数据照常能看, 接口恢复以后自己接着更新"
        ));
    }
    Ok(kept)
}

/// 可选自动发现: 问接口 `/series` 把尚未列入的短周期涨跌系列(`*-updown-5m/15m/1h`)补进来, 上限 `MAX_DISCOVERED_MARKETS`。
/// 最多等 `wait` 秒, 没问到就只用 --series 里写的。
pub fn discover_updown_series(api: &SharedApi, markets: &mut Vec<String>, log: &Log, wait: f64) {
    let (sender, answer) = mpsc::channel();
    let api = api.clone();
    let asking = super::spawn("predict-discover", move || {
        let _ = sender.send(api.get("/series", &crate::client::Query::new().with("first", 100)));
    });
    let payload = match asking.map(|_| answer.recv_timeout(std::time::Duration::from_secs_f64(wait))) {
        Ok(Ok(Ok(payload))) => payload,
        _ => {
            log("[注意] 没问到平台上还有哪些涨跌市场(接口可能连不上), 这次只显示 --series 里写的; 接口能连上以后重启看板再找");
            return;
        }
    };
    let Some(items) = payload["data"].as_array() else {
        return;
    };
    let mut added = 0usize;
    for item in items {
        if markets.len() >= MAX_DISCOVERED_MARKETS {
            break;
        }
        let Some(slug) = item["slug"].as_str().map(str::trim) else {
            continue;
        };
        let is_short_updown = slug.contains("-updown-")
            && (slug.ends_with("-5m") || slug.ends_with("-15m") || slug.ends_with("-1h"))
            && slug.len() <= 60
            && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if is_short_updown && !markets.iter().any(|known| known == slug) {
            markets.push(slug.to_string());
            added += 1;
        }
    }
    if added > 0 {
        log(&format!("自动发现了 {added} 个短周期涨跌市场(当前共 {} 个)", markets.len()));
    }
}

/// 按命令行参数把看板搭起来。`api` 可以传入现成的接口客户端(测试用)。
pub fn make_app(options: &Options, cache: Arc<Cache>, api: Option<SharedApi>, now: Clock, log: Log) -> Res<App> {
    let zone = clock::resolve_zone(&options.tz).map_err(Error::usage)?;
    let mut markets = market_list(&options.series)?;
    if options.workers < 1 {
        return Err(Error::usage("--workers 至少为 1"));
    }
    let workers = usize::try_from(options.workers).unwrap_or(usize::MAX);
    let mut api = api;
    let mut no_key: Option<Error> = None;
    if api.is_none() && !options.offline {
        match rank::build_web_client(&options.base_url(), options.api_key.clone(), options.workers) {
            Ok(client) => api = Some(Arc::new(client)),
            Err(err @ Error::Usage(_)) => no_key = Some(err), // 没有 API Key: 只看缓存
            Err(other) => return Err(other),
        }
    }
    if options.discover_series {
        if let Some(client) = &api {
            discover_updown_series(client, &mut markets, &log, MARKET_WAIT);
        }
    }
    let mut others = match (markets_at_start(&markets, &cache, api.as_ref(), &now, &log, MARKET_WAIT), no_key) {
        (Ok(found), _) => found,
        // 缓存还是空的, 又没有 Key: 该提示的是去配 Key
        (Err(Error::Usage(_)), Some(no_key)) => return Err(no_key),
        (Err(err), _) => return Err(err),
    };
    // 头一个就是第一个市场(没有它的话上面已经报错了), 剩下的是别的市场
    let (series, (interval, offset, mut rebate_bps)) = others.remove(0);
    let series = series.as_str();
    if let Some(bps) = options.maker_rebate_bps {
        rebate_bps = bps;
    }
    let rate = |bps: i64| Dec::from(bps.max(0)) / Dec::from(10000);
    let rebate_rate = rate(rebate_bps);
    let engine = Arc::new(Engine::new(cache.clone(), series, zone.clone(), interval, offset, now.clone()));
    let watchlist = Watchlist::open(Some(&options.watchlist)).map_err(Error::usage)?;
    let remarks_path = options.remarks_path();
    if same_file(&remarks_path, &options.watchlist) {
        return Err(Error::usage(format!("备注名和观察列表不能存在同一个文件里({}), 用 --remarks 给备注名换一个文件", remarks_path.display())));
    }
    let remarks = Remarks::open(Some(&remarks_path)).map_err(Error::usage)?;
    // 头一回用有备注名的版本: 观察列表里旧的标签抄成备注名(以后在哪里改名字, 改的都是备注名)
    match remarks.adopt(&watchlist.get()) {
        Ok(0) => {}
        Ok(count) => log(&format!("观察列表里的 {count} 个标签已经抄成备注名, 存在 {}", remarks_path.display())),
        Err(err) => log(&format!("[注意] 观察列表里的标签抄成了备注名, 但没能存下来({err}); 这次照样显示, 下次启动再抄一遍")),
    }
    // 订单簿录制和策略分析: 和看板用同一个数据目录、同一个时区。只录第一个市场(录制每秒都要问一次接口)
    let common = |series: &str| Common {
        series: Some(series.to_string()),
        cache_dir: Some(options.cache_dir.clone().into_os_string()),
        tz: zone.label.clone(),
        api_key: options.api_key.clone(),
        testnet: options.testnet,
        base_url: options.base_url.clone().filter(|url| !url.is_empty()),
        help: None,
    };
    let lab = Arc::new(Lab::new(common(series), options.record && options.can_record(), log.clone()));
    let more = others
        .into_iter()
        .map(|(other, (interval, offset, rebate_bps))| MarketParts {
            engine: Arc::new(Engine::new(cache.clone(), &other, zone.clone(), interval, offset, now.clone())),
            lab: Arc::new(Lab::new(common(&other), false, log.clone())),
            rebate_rate: rate(options.maker_rebate_bps.unwrap_or(rebate_bps)),
        })
        .collect();
    let assets = match &options.web_dir {
        Some(folder) => Assets::Folder(folder.clone()),
        None => Assets::Embedded,
    };
    let telegram = if options.offline || options.export.is_some() {
        None
    } else {
        super::telegram::TelegramConfig::from_inputs(
            options.tg_bot_token.as_deref(),
            options.tg_chat_id.as_deref(),
            options.tg_tie_scope.as_deref(),
            options.tg_api_base.as_deref(),
            options.public_urls.first().map(String::as_str).or(options.tg_board_url.as_deref()),
        )
        .map_err(Error::usage)?
        .map(|cfg| cfg.with_settings_path(options.telegram_settings_path()))
    };
    Ok(App::new(Parts {
        engine,
        watchlist,
        remarks,
        api,
        rebate_rate,
        workers,
        auto_days: options.backfill,
        keep_days: i64::from(options.cache_keep_days),
        assets,
        log,
        api_check: !options.no_api_check,
        poster: None,
        lab,
        more,
        telegram,
        tg_poster: None,
    }))
}

/// 导出快照: 先把这几天还没缓存的轮次补齐, 再把页面和数据写成一个文件。只导出第一个市场(--series 写的第一个)。
pub fn export_snapshot(options: &Options, app: &App, log: &Log) -> Result<(), Halt> {
    let Some(path) = &options.export else {
        return Ok(());
    };
    let market = app.primary();
    let engine = &market.engine;
    if !(1..=14).contains(&options.days) {
        return Err(Error::usage("--days 应当在 1 到 14 之间").into());
    }
    let last = rank::parse_day(&options.date, engine.today())?;
    let days: Option<Vec<Date>> = (0..options.days).rev().map(|back| shift_date(last, -back)).collect();
    let days = days.ok_or_else(|| Error::usage("日期超出了能表示的范围"))?;
    if let (Some(syncer), Some(api)) = (&market.syncer, &app.api) {
        for day in &days {
            let todo = syncer.pending(*day, false).map_err(internal)?;
            if todo.is_empty() {
                continue;
            }
            log(&format!("{day}: 需要拉取 {} 轮…", todo.len()));
            let job = rank::Sync {
                cache: &engine.cache,
                api: api.as_ref(),
                series: &engine.series,
                interval: engine.interval,
                rebate_rate: &market.rebate_rate,
                now_ts: engine.now(),
                workers: app.workers,
            };
            let mut say = |message: &str| log(message);
            rank::sync_rounds(&job, &todo, Some(&mut say), None, None)?;
        }
    }
    let detail_top = usize::try_from(options.detail_top.max(0)).unwrap_or(0);
    let page = app.snapshot(market, &days, detail_top, !options.no_watchlist)?;
    std::fs::write(path, &page)?;
    log(&format!(
        "快照已写入 {}({:.1} MB), 用浏览器直接打开即可",
        path.display(),
        page.len() as f64 / 1024.0 / 1024.0
    ));
    Ok(())
}

/// 用系统默认的浏览器打开一个地址(打不开就算了)。地址作为单独的参数交给系统的打开命令, 不经过 shell。
fn open_browser(url: &str) {
    let (program, lead): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(target_os = "windows") {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let _ = std::process::Command::new(program)
        .args(lead)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// 启动选项里说的"怎么监听"。
pub fn listening(options: &Options) -> Listening {
    Listening {
        host: options.host.clone(),
        port: options.port,
        public_urls: options.public_urls.clone(),
        password: options.password.clone(),
        no_password: options.no_password,
        verbose: options.verbose,
    }
}

/// 要在后台录订单簿的话, 先看一眼录制的设置读不读得出来(保留天数是从环境变量 PREDICT_BOOK_KEEP_DAYS 来的)。
/// 写错了现在就说、不启动: 不然看板照常打开, 后台的录制却一遍遍地启动不了, 可能很久之后才发现什么也没录下来。
fn check_recorder(options: &Options) -> Result<(), Halt> {
    if options.record && options.can_record() {
        crate::cli::parse_book("record", &[]).map_err(|message| {
            let message = message.strip_prefix("参数不对: ").unwrap_or(&message);
            Halt::from(Error::usage(format!("后台录订单簿的设置不对: {message}")))
        })?;
    }
    Ok(())
}

pub fn run(options: &Options) -> Result<(), Halt> {
    let log: Log = Arc::new(|message: &str| eprintln!("{message}"));
    check_recorder(options)?;
    let cache_path = options.cache_dir.join(cache::DB_FILE);
    let cache = Arc::new(Cache::open(&cache_path)?);
    let app = Arc::new(make_app(options, cache, None, system_clock(), log.clone())?);
    if options.export.is_some() {
        return export_snapshot(options, &app, &log);
    }
    let server = Server::open(&listening(options), app.clone()).map_err(|refusal| match refusal {
        Refusal::Usage(message) => Halt::from(Error::Usage(message)),
        Refusal::Io(err) => Halt::from(err),
    })?;
    let url = server.url();
    log(&format!("看板已启动: {url}   (按 Ctrl+C 退出)"));
    log(&format!("版本 {}", crate::version::build().line()));
    if app.markets.len() == 1 {
        log(&format!("系列 {} · 按 {} 划分每一天 · 缓存 {}", app.engine.series, app.engine.zone.label, cache_path.display()));
    } else {
        let listed: Vec<String> = app.markets.iter().map(|market| format!("{}({})", market.label, market.series())).collect();
        log(&format!("市场 {}(页面默认看第一个) · 按 {} 划分每一天 · 缓存 {}", listed.join("、"), app.engine.zone.label, cache_path.display()));
    }
    if app.api.is_none() {
        log("[注意] 没有 API Key 或处于离线模式: 只能看已经缓存的日期, 没有实时监控");
    } else if options.backfill >= 0 {
        let span = if options.backfill == 0 { "今天".to_string() } else { format!("今天和之前 {} 天", options.backfill) };
        log(&format!("后台会自动补拉{span}还没缓存的轮次"));
    }
    if let Some(syncer) = app.primary().syncer.as_ref().filter(|syncer| syncer.settings().keep_days > 0) {
        // 保留天数比自动补拉的还短时按自动补拉的算(见 Syncer::tidy)
        let keep = syncer.settings().keep_days.max(options.backfill + 1);
        log(&format!("排行缓存只保留最近 {keep} 天(含今天), 更早的每小时清理一次; 想再看的话在页面上重新拉"));
    }
    let primary = app.primary();
    if primary.lab.record {
        let which = if app.markets.len() > 1 { format!(" {} 的", primary.label) } else { String::new() };
        log(&format!("后台在录{which}订单簿(相当于 predict book record), 存到 {}; \"策略\"页面里看", primary.lab.store_path().display()));
    } else if options.record {
        log("[注意] 要求了录订单簿, 但没法录: 没有 API Key 或处于离线模式");
    }
    if app.telegram.is_configured() {
        let tg = app.telegram.status();
        let chats = tg["chats"].as_u64().unwrap_or(0);
        let enabled = tg["enabled"].as_bool().unwrap_or(true);
        let scope_label = if tg["scope"].as_str() == Some("all") { "全部市场" } else { "加密货币市场" };
        if app.api.is_some() {
            if enabled {
                log(&format!("平局 Telegram 机器人提醒已开启: 监控{scope_label} · {chats} 个接收会话(可在网页设置里暂停或发测试消息)"));
            } else {
                log(&format!("平局 Telegram 机器人提醒已暂停(按已保存设置): 监控{scope_label} · {chats} 个接收会话(可在网页设置里重新开启)"));
            }
            log(&app.digest.intro());
        } else {
            log("[注意] 已配置 Telegram 平局提醒, 但看板处于离线模式/无 API Key: 不会自动推送新平局");
        }
    }
    let gate = &server.site.gate;
    if !gate.allowed_origins.is_empty() {
        let shown: Vec<String> = gate.allowed_origins.iter().map(|origin| format!("{origin}/")).collect();
        log(&format!("对外的地址(经反向代理): {}", shown.join("、")));
    }
    if gate.password_digest.is_some() {
        log(&format!(
            "已设置访问密码({PASSWORD_ENV}): 打开页面先要在登录页输入它(只有密码, 没有用户名), 之后这个浏览器记住 30 天。\
             密码是明文传的, 只应该在 HTTPS 后面用"
        ));
    } else if gate.allowed_hosts.is_none() || !gate.allowed_origins.is_empty() {
        // 到得了这里, 是启动时明说了不要密码(--no-password / {NO_PASSWORD_ENV})
        log(&format!(
            "[注意] 看板对外开放了, 而且没有设访问密码(启动时说了不要): 能连上的人都能打开它、修改观察列表、触发数据拉取。\
             前面要是没有别的访问控制(反向代理的密码、IP 白名单、VPN), 请改成设置环境变量 {PASSWORD_ENV}, 去掉 --no-password / {NO_PASSWORD_ENV}"
        ));
    }

    // Ctrl-C(或者容器要停了)时, 主线程从这里醒过来收尾
    let (interrupted, interrupts) = mpsc::channel::<()>();
    {
        let interrupted = interrupted.clone();
        // 装不上就算了: 那样 Ctrl-C 按系统默认的办, 直接结束进程
        let _ = ctrlc::set_handler(move || {
            let _ = interrupted.send(());
        });
    }
    app.start();
    if options.open {
        open_browser(&url);
    }
    let server = Arc::new(server);
    {
        let server = server.clone();
        super::spawn("predict-accept", move || server.serve())?;
    }
    let _ = interrupts.recv();
    drop(interrupted);
    log("正在退出…");
    (server.stopper())();
    app.stop();
    Ok(())
}
