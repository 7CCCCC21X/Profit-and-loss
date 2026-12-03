//! 命令行入口: `predict pnl | rank | book …`, 以及各个子命令共用的选项。

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use crate::bookcli::{self, BookCommand};
use crate::error::Error;
use crate::{api, pnl, rank, util};

pub const HELP_TEMPLATE: &str = "{about-with-newline}\n用法: {usage}\n\n{all-args}{after-help}";
const KEY_NOTE: &str = "API Key 从环境变量 PREDICT_API_KEY 读取(也可写在当前目录的 .env 里)。";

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
    /// 市场系列
    #[arg(long, global = true, default_value = api::DEFAULT_SERIES)]
    pub series: String,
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
    /// 接口地址: `--base-url` 优先, 其次看 `--testnet`。
    pub fn base_url(&self) -> String {
        match (&self.base_url, self.testnet) {
            (Some(url), _) if !url.is_empty() => url.clone(),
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
        series: common.series.clone(),
        detail: args.detail,
        csv: args.csv.clone(),
        detail_csv: args.detail_csv.clone(),
        json: args.json,
        lookback_hours: args.lookback_hours,
        maker_rebate_bps: args.maker_rebate_bps,
        verify: args.verify,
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
        series: common.series.clone(),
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

/// 以前这个程序叫 predict-book、只有订单簿那几个命令: 用旧名字启动时照旧(等于 `predict book …`)。
fn arguments() -> Vec<OsString> {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    let old_name = args
        .first()
        .and_then(|program| std::path::Path::new(program).file_stem())
        .is_some_and(|stem| stem == "predict-book");
    if old_name {
        args.insert(1, "book".into());
    }
    args
}

pub fn main() -> ExitCode {
    util::load_dotenv(std::path::Path::new(".env"));
    let cli = Cli::parse_from(arguments());
    let done = match &cli.command {
        Command::Pnl(args) => run_pnl(&cli.common, args),
        Command::Rank(args) => run_rank(&cli.common, args),
        Command::Book { command } => return bookcli::run(&cli.common, command),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}", err.line());
            ExitCode::from(err.exit_code())
        }
    }
}
