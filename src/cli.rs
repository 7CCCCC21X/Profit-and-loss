//! 命令行入口: `predict pnl | rank | web | book …`, 以及各个子命令共用的选项。

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::bookcli::{self, BookCommand};
use crate::error::Error;
use crate::{api, pnl, rank, util, version, web};

pub const HELP_TEMPLATE: &str = "{about-with-newline}\n用法: {usage}\n\n{all-args}{after-help}";
const KEY_NOTE: &str = "API Key 从环境变量 PREDICT_API_KEY 读取(也可写在当前目录的 .env 里)。";
const WEB_NOTE: &str = "API Key 从环境变量 PREDICT_API_KEY 读取(也可写在当前目录的 .env 里), 只留在本机, 不会发给浏览器。\
对外开放(--host 不是本机地址, 或者写了 --public-url)时, 必须用环境变量 PREDICT_WEB_PASSWORD 设一个访问密码(至少 8 位), 否则不启动。";

#[derive(Parser)]
#[command(
    name = "predict",
    version,
    about = "Predict.fun 涨跌市场: 账户盈亏、盈利排行榜、网页看板、订单簿录制与策略分析",
    help_template = HELP_TEMPLATE,
    subcommand_help_heading = "命令",
    next_help_heading = "通用选项",
    disable_help_subcommand = true,
    disable_help_flag = true,
    disable_version_flag = true,
    infer_long_args = true,
    args_override_self = true
)]
struct Cli {
    #[command(flatten)]
    common: Common,
    /// 显示版本号
    #[arg(short = 'V', long, action = clap::ArgAction::Version)]
    version: Option<bool>,
    #[command(subcommand)]
    command: Command,
}

/// 每个子命令都认的选项。
#[derive(Args, Clone)]
pub struct Common {
    /// 市场系列, 默认 btc-updown-5m。predict web 可以用逗号写几个(第一个是页面默认看的); 不写时看板管
    /// BTC 5 分钟、BTC 15 分钟、ETH 5 分钟三个市场(容器里也可以设环境变量 PREDICT_SERIES)
    #[arg(long, global = true, value_name = "SERIES")]
    pub series: Option<String>,
    /// 数据目录, 默认是当前目录下的 cache/(排行榜、看板、订单簿录制共用)
    #[arg(long, global = true, env = "PREDICT_CACHE_DIR", value_name = "DIR")]
    pub cache_dir: Option<OsString>,
    /// 按哪个时区显示时间、划分每一天; 也可写 UTC、UTC+8
    #[arg(long, global = true, env = "PREDICT_TZ", default_value = util::DEFAULT_TZ, value_name = "TZ")]
    pub tz: String,
    /// API Key; 建议改用环境变量 PREDICT_API_KEY 或 .env, 避免留在命令历史里
    #[arg(long, global = true, env = "PREDICT_API_KEY", hide_env_values = true, value_name = "KEY")]
    pub api_key: Option<String>,
    /// 使用测试网(不需要 API Key)
    #[arg(long, global = true)]
    pub testnet: bool,
    /// 自定义接口地址
    #[arg(long, global = true, value_name = "URL")]
    pub base_url: Option<String>,
    /// 显示这份说明
    #[arg(short = 'h', long, global = true, action = clap::ArgAction::Help)]
    pub help: Option<bool>,
}

impl Common {
    /// 要看的系列: 没写就是 btc-updown-5m(写了空白的照样交下去, 由各个命令说"系列不对")。
    pub fn series(&self) -> &str {
        self.series.as_deref().map(crate::py::strip).unwrap_or(api::DEFAULT_SERIES)
    }

    /// 接口地址: `--base-url` 优先, 其次看 `--testnet`。
    pub fn base_url(&self) -> String {
        match (&self.base_url, self.testnet) {
            (Some(url), _) if !url.trim().is_empty() => url.trim().to_string(),
            (_, true) => api::TESTNET_URL.to_string(),
            (_, false) => api::MAINNET_URL.to_string(),
        }
    }

    /// 数据目录: 没给(或者给的是空的)就是当前目录下的 cache/。
    pub fn data_dir(&self) -> PathBuf {
        match &self.cache_dir {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => PathBuf::from("cache"),
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// 统计账户在涨跌市场的每日盈亏
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项", after_help = KEY_NOTE)]
    Pnl(PnlArgs),
    /// 每日盈利地址排行榜(已结算的轮次会缓存到本地)
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项", after_help = KEY_NOTE)]
    Rank(RankArgs),
    /// 网页看板: 排行榜复盘、地址画像、观察列表、轮次复盘、实时监控、策略分析
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项", after_help = WEB_NOTE)]
    Web(WebArgs),
    /// 录订单簿, 在录下来的数据上做策略分析
    #[command(
        help_template = HELP_TEMPLATE,
        subcommand_help_heading = "命令",
        disable_help_subcommand = true
    )]
    Book {
        #[command(subcommand)]
        command: BookCommand,
    },
    /// 全站异常盈利钱包检测与历史回测
    #[command(
        help_template = HELP_TEMPLATE,
        subcommand_help_heading = "命令",
        disable_help_subcommand = true
    )]
    Anomaly {
        #[command(subcommand)]
        command: AnomalyCommand,
    },
}

#[derive(Subcommand)]
enum AnomalyCommand {
    /// 严格按时间轴回放历史已结算轮次, 验证预警触发时刻、误报与报警后 1h/6h/24h 新增盈亏
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Backtest(AnomalyBacktestArgs),
}

#[derive(Args)]
struct AnomalyBacktestArgs {
    /// 可选: 重点输出某一个完整钱包地址(0x...)的各级预警触发时间线
    #[arg(short = 'a', long = "address", value_name = "0x...")]
    address: Option<String>,
    /// 回测起始日期(YYYY-MM-DD, 含)
    #[arg(long, value_name = "YYYY-MM-DD")]
    from: Option<String>,
    /// 回测结束日期(YYYY-MM-DD, 含, 默认今天)
    #[arg(long, value_name = "YYYY-MM-DD")]
    to: Option<String>,
    /// 未指定 --from 时默认回看最近 N 天(含结束日)
    #[arg(long, default_value_t = 7, value_name = "N")]
    days: i64,
    /// 以 JSON 格式输出完整回测报表
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
struct PnlArgs {
    /// Predict 账户地址, 可重复或用逗号分隔多个; 缺省读 PREDICT_ADDRESS
    #[arg(short = 'a', long = "address", value_name = "0x...")]
    address: Vec<String>,
    /// 统计最近 N 天(含今天)
    #[arg(long, default_value_t = pnl::DEFAULT_DAYS, value_name = "N", allow_negative_numbers = true)]
    days: i64,
    /// 开始日期(含)
    #[arg(long, value_name = "YYYY-MM-DD")]
    start: Option<String>,
    /// 结束日期(含), 默认今天
    #[arg(long, value_name = "YYYY-MM-DD")]
    end: Option<String>,
    /// 统计全部历史(成交多的账户会比较慢)
    #[arg(long)]
    all: bool,
    /// 同时输出逐轮明细
    #[arg(long)]
    detail: bool,
    /// 把每日汇总写入 CSV
    #[arg(long, value_name = "FILE")]
    csv: Option<PathBuf>,
    /// 把逐轮明细写入 CSV
    #[arg(long, value_name = "FILE")]
    detail_csv: Option<PathBuf>,
    /// 以 JSON 输出(加 --detail 时包含逐轮明细)
    #[arg(long)]
    json: bool,
    /// 开始日期之前多拉多少小时的成交
    #[arg(long, default_value_t = pnl::DEFAULT_LOOKBACK_HOURS, value_name = "小时", allow_negative_numbers = true)]
    lookback_hours: f64,
    /// 挂单返佣占吃单手续费的万分比; 默认从接口读取(目前为 2500 即 25%), 填 0 则不计返佣
    #[arg(long, value_name = "BPS", allow_negative_numbers = true)]
    maker_rebate_bps: Option<i64>,
    /// 用平台的持仓和赎回记录核对算出的份额(会多几次请求)
    #[arg(long)]
    verify: bool,
    /// 有轮次的最新结算状态没查到时(接口出错, 或者未结算的太多没查), 照常输出, 但以失败退出(给自动对账的脚本用)
    #[arg(long)]
    strict: bool,
    /// 不显示拉取进度
    #[arg(long)]
    quiet: bool,
}

fn pnl_options(common: &Common, args: &PnlArgs) -> pnl::Options {
    let addresses = if args.address.is_empty() {
        vec![std::env::var("PREDICT_ADDRESS").unwrap_or_default()]
    } else {
        args.address.clone()
    };
    pnl::Options {
        addresses,
        days: args.days,
        start: args.start.clone(),
        end: args.end.clone(),
        all: args.all,
        tz: common.tz.clone(),
        series: common.series().to_string(),
        detail: args.detail,
        csv: args.csv.clone(),
        detail_csv: args.detail_csv.clone(),
        json: args.json,
        lookback_hours: args.lookback_hours,
        maker_rebate_bps: args.maker_rebate_bps,
        verify: args.verify,
        strict: args.strict,
        quiet: args.quiet,
    }
}

fn run_pnl(common: &Common, args: &PnlArgs) -> Result<(), Error> {
    let options = pnl_options(common, args);
    on_interrupt("已中断", Duration::ZERO);
    let source = pnl::Source::Connect { base_url: common.base_url(), api_key: common.api_key.clone() };
    let mut out = std::io::stdout().lock();
    let mut log = |message: &str| eprintln!("{message}");
    pnl::run(&options, source, None, pnl::Io { out: &mut out, log: &mut log })
}

/// 测试用: 把 `predict pnl` 后面的参数解析成选项。
#[cfg(test)]
pub fn parse_pnl(argv: &[String]) -> Result<pnl::Options, String> {
    let full = ["predict", "pnl"].into_iter().map(String::from).chain(argv.iter().cloned());
    let cli = Cli::try_parse_from(full).map_err(|err| err.to_string())?;
    match &cli.command {
        Command::Pnl(args) => Ok(pnl_options(&cli.common, args)),
        _ => Err("不是 pnl 命令".into()),
    }
}

#[derive(Args)]
struct RankArgs {
    /// 看哪一天: today(默认)、yesterday、YYYY-MM-DD, 或 -N 表示 N 天前
    #[arg(long, default_value = "today", hide_default_value = true, value_name = "DAY", allow_hyphen_values = true)]
    date: String,
    /// 连续统计几天(以 --date 为最后一天)
    #[arg(long, default_value_t = 1, value_name = "N", allow_negative_numbers = true)]
    days: i64,
    /// 显示前多少名
    #[arg(long, default_value_t = rank::DEFAULT_TOP, value_name = "N", allow_negative_numbers = true)]
    top: i64,
    /// 同时显示亏损最多的地址
    #[arg(long)]
    losers: bool,
    /// 额外显示这些地址的名次, 可重复或用逗号分隔
    #[arg(short = 'a', long = "address", value_name = "0x...")]
    address: Vec<String>,
    /// 忽略所选日期的缓存, 全部重新拉取
    #[arg(long)]
    refresh: bool,
    /// 只用缓存, 不请求接口
    #[arg(long)]
    offline: bool,
    /// 不查询地址的昵称
    #[arg(long)]
    no_names: bool,
    /// 同时拉取几轮
    #[arg(long, default_value_t = rank::DEFAULT_WORKERS, value_name = "N", allow_negative_numbers = true)]
    workers: i64,
    /// 把完整排名(所有地址)写入 CSV
    #[arg(long, value_name = "FILE")]
    csv: Option<PathBuf>,
    /// 以 JSON 输出(包含前 --top 名; 加 --all 输出全部)
    #[arg(long)]
    json: bool,
    /// 配合 --json: 输出全部地址
    #[arg(long)]
    all: bool,
    /// 挂单返佣占吃单手续费的万分比; 默认从接口读取
    #[arg(long, value_name = "BPS", allow_negative_numbers = true)]
    maker_rebate_bps: Option<i64>,
    /// 不显示拉取进度
    #[arg(long)]
    quiet: bool,
}

fn rank_options(common: &Common, args: &RankArgs) -> rank::Options {
    rank::Options {
        date: args.date.clone(),
        days: args.days,
        top: args.top,
        losers: args.losers,
        addresses: args.address.clone(),
        tz: common.tz.clone(),
        series: common.series().to_string(),
        cache_dir: common.data_dir(),
        refresh: args.refresh,
        offline: args.offline,
        no_names: args.no_names,
        workers: args.workers,
        csv: args.csv.clone(),
        json: args.json,
        all: args.all,
        maker_rebate_bps: args.maker_rebate_bps,
        quiet: args.quiet,
    }
}

fn run_rank(common: &Common, args: &RankArgs) -> Result<(), Error> {
    let options = rank_options(common, args);
    let source = rank::Source::Connect { base_url: common.base_url(), api_key: common.api_key.clone() };
    let stop = on_interrupt(Error::Cancelled(String::new()).line(), Duration::from_secs(3));
    let mut out = std::io::stdout().lock();
    let mut log = |message: &str| eprintln!("{message}");
    rank::run(&options, source, None, None, Some(&stop), pnl::Io { out: &mut out, log: &mut log })
}

/// 测试用: 把 `predict rank` 后面的参数解析成选项。
#[cfg(test)]
pub fn parse_rank(argv: &[String]) -> Result<rank::Options, String> {
    let full = ["predict", "rank"].into_iter().map(String::from).chain(argv.iter().cloned());
    let cli = Cli::try_parse_from(full).map_err(|err| err.to_string())?;
    match &cli.command {
        Command::Rank(args) => Ok(rank_options(&cli.common, args)),
        _ => Err("不是 rank 命令".into()),
    }
}

#[derive(Args)]
struct WebArgs {
    /// 监听地址, 默认 127.0.0.1(只有本机能访问)。改成 0.0.0.0 后别的机器也能连上, 这时必须设访问密码
    #[arg(long, default_value = web::DEFAULT_HOST, hide_default_value = true, value_name = "HOST")]
    host: String,
    /// 端口
    #[arg(long, default_value_t = web::DEFAULT_PORT, value_name = "PORT")]
    port: u16,
    /// 放在反向代理(域名、HTTPS)后面时, 网页实际打开的地址, 例如 https://board.example.com; 可以写多次,
    /// 也可以写在环境变量 PREDICT_PUBLIC_URL 里(多个用逗号隔开)
    #[arg(long = "public-url", value_name = "URL")]
    public_url: Vec<String>,
    /// 对外开放却不设访问密码: 只在前面已经另有访问控制(反向代理的密码、IP 白名单、VPN)时用;
    /// 也可以设环境变量 PREDICT_WEB_NO_PASSWORD=1
    #[arg(long)]
    no_password: bool,
    /// 启动后自动用浏览器打开
    #[arg(long)]
    open: bool,
    /// 观察列表保存在哪个文件
    #[arg(long, default_value = "watchlist.json", value_name = "FILE")]
    watchlist: PathBuf,
    /// 备注名(给地址起的名字)保存在哪个文件; 默认和观察列表放在同一个目录, 叫 remarks.json
    #[arg(long, value_name = "FILE")]
    remarks: Option<PathBuf>,
    /// 只用缓存, 不请求接口(没有实时监控)
    #[arg(long)]
    offline: bool,
    /// 不自动查"是不是 API 用户"(这个标记查的是 predict.fun 网站自己的接口); 仍然可以手动导入
    #[arg(long)]
    no_api_check: bool,
    /// 自动补拉今天往前 N 天还没缓存的轮次; 0 只拉今天, -1 不自动拉
    #[arg(long, default_value_t = 1, value_name = "N", allow_negative_numbers = true)]
    backfill: i64,
    /// 同时拉取几轮
    #[arg(long, default_value_t = rank::DEFAULT_WORKERS, value_name = "N", allow_negative_numbers = true)]
    workers: i64,
    /// 排行缓存只保留最近多少天(含今天; 0 表示一直留着), 更早的每小时清理一次, 想看时在页面上重新拉;
    /// 也可以设环境变量 PREDICT_CACHE_KEEP_DAYS
    #[arg(long, env = web::sync::KEEP_DAYS_ENV, default_value_t = 0, value_name = "天", value_parser = cache_keep_days, allow_negative_numbers = true)]
    cache_keep_days: u32,
    /// 顺带在后台录订单簿(给"策略"页面用), 也可以设环境变量 PREDICT_RECORD=1
    #[arg(long)]
    record: bool,
    /// 以前用来指明另一个负责录订单簿的程序在哪; 现在录制和分析都在这个程序里, 用不着了(留着是为了旧的启动命令还能用)
    #[arg(long, value_name = "FILE", hide = true)]
    book_bin: Option<String>,
    /// 不启动服务, 把看板和数据导出成一个离线网页文件
    #[arg(long, value_name = "FILE")]
    export: Option<PathBuf>,
    /// 配合 --export: 快照的最后一天, today(默认)、yesterday、YYYY-MM-DD 或 -N
    #[arg(long, default_value = "today", hide_default_value = true, value_name = "DAY", allow_hyphen_values = true)]
    date: String,
    /// 配合 --export: 快照包含几天
    #[arg(long, default_value_t = 1, value_name = "N", allow_negative_numbers = true)]
    days: i64,
    /// 配合 --export: 每天盈亏最多的前后各 K 个地址带逐轮明细
    #[arg(long, default_value_t = 20, value_name = "K", allow_negative_numbers = true)]
    detail_top: i64,
    /// 配合 --export: 快照里不带观察列表、备注名和备注
    #[arg(long)]
    no_watchlist: bool,
    /// 挂单返佣占吃单手续费的万分比; 默认从接口读取
    #[arg(long, value_name = "BPS", allow_negative_numbers = true)]
    maker_rebate_bps: Option<i64>,
    /// 显示每一个网页请求
    #[arg(long)]
    verbose: bool,
    /// 页面文件(HTML / CSS / JS)从这个目录读, 而不是用打进程序里的那一份; 改页面的时候用
    #[arg(long, value_name = "DIR")]
    web_dir: Option<PathBuf>,
    /// 平局提醒 Telegram Bot Token; 建议改用环境变量 PREDICT_TG_BOT_TOKEN 或 .env, 避免留在命令历史里
    #[arg(long = "tg-bot-token", value_name = "TOKEN")]
    tg_bot_token: Option<String>,
    /// 平局提醒 Telegram 接收会话 ID(多个用逗号分隔, 群话题用 chat_id:thread_id), 也可设环境变量 PREDICT_TG_CHAT_ID
    #[arg(long = "tg-chat-id", value_name = "ID", allow_hyphen_values = true)]
    tg_chat_id: Option<String>,
    /// 平局 Telegram 提醒监控范围: crypto(默认, 仅加密货币) 或 all(全部市场), 也可设环境变量 PREDICT_TG_TIE_SCOPE
    #[arg(long = "tg-tie-scope", value_name = "SCOPE")]
    tg_tie_scope: Option<String>,
    /// 自定义 Telegram Bot API 地址(默认 https://api.telegram.org), 也可设环境变量 PREDICT_TG_API_BASE
    #[arg(long = "tg-api-base", value_name = "URL", hide = true)]
    tg_api_base: Option<String>,
    /// 启动时自动发现 Predict.fun 更多短周期涨跌市场(5m/15m/1h), 也可设环境变量 PREDICT_DISCOVER_SERIES=1
    #[arg(long)]
    discover_series: bool,
}

/// 读一个环境变量(测试里换成假的)。
type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn real_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// --cache-keep-days(或者环境变量 PREDICT_CACHE_KEEP_DAYS)的值: 一个不小于 0 的整数。
fn cache_keep_days(text: &str) -> Result<u32, String> {
    text.trim().parse::<u32>().map_err(|_| {
        format!(
            "排行缓存的保留天数要写成一个不小于 0 的整数(比如 60; 0 是一直留着), 用 --cache-keep-days 或者环境变量 {} 给",
            web::sync::KEEP_DAYS_ENV
        )
    })
}

/// 环境变量是不是设成了"开": 1 / true / yes / on。
fn switched_on(value: Option<String>) -> bool {
    matches!(crate::py::strip(&value.unwrap_or_default()).to_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

/// 看板管哪几个市场: --series 写了就照它(可以用逗号写几个), 没写看环境变量 PREDICT_SERIES, 都没有就是默认的三个。
fn web_series(common: &Common, env: Env) -> String {
    let given = |text: Option<String>| text.map(|text| crate::py::strip(&text).to_string()).filter(|text| !text.is_empty());
    given(common.series.clone()).or_else(|| given(env(web::run::SERIES_ENV))).unwrap_or_else(|| web::run::DEFAULT_MARKETS.join(","))
}

fn web_options(common: &Common, args: &WebArgs, env: Env) -> web::run::Options {
    // --public-url 和环境变量 PREDICT_PUBLIC_URL(容器里改启动命令不方便, 多个用逗号或空格隔开)合在一起
    let listed = env(web::http::PUBLIC_URL_ENV).unwrap_or_default().replace(',', " ");
    let mut public_urls = args.public_url.clone();
    public_urls.extend(listed.split(crate::py::is_space).filter(|url| !url.is_empty()).map(String::from));
    let given = |text: Option<String>| text.map(|text| crate::py::strip(&text).to_string()).filter(|text| !text.is_empty());
    let tg_board_url = public_urls.first().cloned().or_else(|| {
        given(env("RAILWAY_PUBLIC_DOMAIN")).map(|domain| {
            if domain.starts_with("https://") || domain.starts_with("http://") {
                domain
            } else {
                format!("https://{domain}")
            }
        })
    });
    web::run::Options {
        host: args.host.clone(),
        port: args.port,
        public_urls,
        open: args.open,
        tz: common.tz.clone(),
        series: web_series(common, env),
        cache_dir: common.data_dir(),
        watchlist: args.watchlist.clone(),
        remarks: args.remarks.clone(),
        offline: args.offline,
        no_api_check: args.no_api_check,
        backfill: args.backfill,
        workers: args.workers,
        cache_keep_days: args.cache_keep_days,
        record: args.record || switched_on(env("PREDICT_RECORD")),
        export: args.export.clone(),
        date: args.date.clone(),
        days: args.days,
        detail_top: args.detail_top,
        no_watchlist: args.no_watchlist,
        api_key: common.api_key.clone(),
        testnet: common.testnet,
        base_url: common.base_url.clone(),
        maker_rebate_bps: args.maker_rebate_bps,
        verbose: args.verbose,
        web_dir: args.web_dir.clone(),
        // 密码只从环境变量里读: 不做成命令行选项, 免得留在命令历史和进程列表里
        password: env(web::http::PASSWORD_ENV),
        no_password: args.no_password || switched_on(env(web::http::NO_PASSWORD_ENV)),
        tg_bot_token: given(args.tg_bot_token.clone()).or_else(|| given(env(web::telegram::TG_TOKEN_ENV))),
        tg_chat_id: given(args.tg_chat_id.clone()).or_else(|| given(env(web::telegram::TG_CHAT_ID_ENV))),
        tg_tie_scope: given(args.tg_tie_scope.clone()).or_else(|| given(env(web::telegram::TG_SCOPE_ENV))),
        tg_api_base: given(args.tg_api_base.clone()).or_else(|| given(env(web::telegram::TG_API_BASE_ENV))),
        tg_board_url,
        discover_series: args.discover_series || switched_on(env(web::run::DISCOVER_SERIES_ENV)),
    }
}

fn run_web(common: &Common, args: &WebArgs) -> ExitCode {
    match web::run::run(&web_options(common, args, &real_env)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(halt) => {
            eprintln!("{}", halt.line);
            ExitCode::from(halt.code)
        }
    }
}

fn run_anomaly(common: &Common, command: &AnomalyCommand) -> crate::error::Res<()> {
    match command {
        AnomalyCommand::Backtest(args) => {
            let zone = crate::clock::resolve_zone(&common.tz).map_err(Error::usage)?;
            let cache = crate::cache::Cache::open(&common.data_dir().join(crate::cache::DB_FILE))?;
            let now_us = (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64)
                * 1_000_000;
            let today = zone.date_of(now_us);
            let to_day = match &args.to {
                Some(text) => text.trim().parse::<jiff::civil::Date>().map_err(|_| Error::usage(format!("日期格式不对: {text}(应为 YYYY-MM-DD)")))?,
                None => today,
            };
            let from_day = match &args.from {
                Some(text) => text.trim().parse::<jiff::civil::Date>().map_err(|_| Error::usage(format!("日期格式不对: {text}(应为 YYYY-MM-DD)")))?,
                None => {
                    let span = args.days.clamp(1, 90) - 1;
                    crate::clock::shift_date(to_day, -span).unwrap_or(to_day)
                }
            };
            if from_day > to_day {
                return Err(Error::usage("--from 不能晚于 --to"));
            }
            if let Some(addr) = &args.address {
                if !web::is_address(addr.trim()) {
                    return Err(Error::usage(format!("钱包地址格式不对: {addr}")));
                }
            }
            let series_raw = web_series(common, &real_env);
            let series_names = web::run::market_list(&series_raw)?;
            let mut series_intervals = Vec::new();
            for s in series_names {
                let iv = cache
                    .get_series_info(&s)
                    .ok()
                    .flatten()
                    .map(|info| info.0)
                    .unwrap_or_else(|| {
                        if s.ends_with("-5m") { 300 }
                        else if s.ends_with("-15m") { 900 }
                        else if s.ends_with("-1h") { 3600 }
                        else if s.ends_with("-1d") { 86400 }
                        else { 300 }
                    });
                series_intervals.push((s, iv));
            }
            let settings_path = common.data_dir().join("anomaly.json");
            let settings = web::anomaly::AnomalySettings::load(&settings_path).unwrap_or_default();
            let (from_ts, to_ts) = crate::anomaly_backtest::day_bounds_ts(&zone, from_day, to_day);
            let report = crate::anomaly_backtest::replay_from_cache(
                &cache,
                &series_intervals,
                &zone,
                from_ts,
                to_ts,
                args.address.as_deref().map(str::trim),
                &settings,
            )?;
            if args.json {
                println!("{}", crate::py::dumps(&report.to_json(), crate::py::Json::PRETTY));
            } else {
                println!("{}", report.render_text());
            }
            Ok(())
        }
    }
}

/// 测试用: 把 `predict web` 后面的参数解析成选项。`env`: 这次运行"看到"的环境变量(只管看板自己读的那几个;
/// API Key、数据目录、时区是命令行解析那一层读的, 测试里用选项给)。
#[cfg(test)]
pub fn parse_web(argv: &[&str], env: &[(&str, &str)]) -> Result<web::run::Options, String> {
    let full = ["predict", "web"].into_iter().chain(argv.iter().copied());
    let cli = Cli::try_parse_from(full).map_err(|err| err.to_string())?;
    let lookup = |name: &str| env.iter().find(|(key, _)| *key == name).map(|(_, value)| value.to_string());
    match &cli.command {
        Command::Web(args) => Ok(web_options(&cli.common, args, &lookup)),
        _ => Err("不是 web 命令".into()),
    }
}

/// 把 `predict book <命令> <选项…>` 解析成命令。网页看板在自己的进程里调订单簿的命令时用:
/// 选项的写法、默认值都和命令行上完全一样。
pub fn parse_book(command: &str, options: &[String]) -> Result<BookCommand, String> {
    let full = ["predict", "book", command].into_iter().map(String::from).chain(options.iter().cloned());
    let cli = Cli::try_parse_from(full).map_err(|err| {
        let text = err.to_string();
        let first = text.lines().next().unwrap_or_default();
        format!("参数不对: {}", first.strip_prefix("error: ").unwrap_or(first))
    })?;
    match cli.command {
        Command::Book { command } => Ok(command),
        _ => Err("不是订单簿的命令".into()),
    }
}

/// 按下 Ctrl-C 之后怎么办: 把返回的标志置位, 让正在做的事自己收尾、报"已中断"、以 130 退出;
/// 过了 `grace` 还没退出, 或者又按了一次, 就直接说这句话并退出。
fn on_interrupt(message: impl Into<String>, grace: Duration) -> Arc<AtomicBool> {
    let message: Arc<str> = Arc::from(message.into());
    let flag = Arc::new(AtomicBool::new(false));
    let seen = flag.clone();
    let quit = move |message: &str| -> ! {
        eprintln!("{message}");
        std::process::exit(130)
    };
    // 装不上(比如已经装过)就算了: 那样 Ctrl-C 按系统默认的办, 直接结束进程
    let _ = ctrlc::set_handler(move || {
        if seen.swap(true, Ordering::SeqCst) || grace.is_zero() {
            quit(&message);
        }
        let message = message.clone();
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            quit(&message)
        });
    });
    flag
}

pub fn main() -> ExitCode {
    util::limit_memory_pools();
    util::prepare_env(std::path::Path::new(".env"));
    // -V 也写上提交号和构建时间(运行时才定得下来: 编译时没拿到提交号的, 要看环境变量)
    let version: &'static str = Box::leak(version::build().line().into_boxed_str());
    let cli = Cli::from_arg_matches(&Cli::command().version(version).get_matches()).unwrap_or_else(|err| err.exit());
    let done = match &cli.command {
        Command::Pnl(args) => run_pnl(&cli.common, args),
        Command::Rank(args) => run_rank(&cli.common, args),
        Command::Web(args) => return run_web(&cli.common, args),
        Command::Book { command } => return bookcli::run(&cli.common, command),
        Command::Anomaly { command } => run_anomaly(&cli.common, command),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}", err.line());
            ExitCode::from(err.exit_code())
        }
    }
}
