//! `predict book …`: 订单簿录制与策略分析的各个子命令。

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use clap::{Args, Subcommand};
use jiff::tz::TimeZone;
use serde_json::{json, Value};

use crate::analyze::{self, Analysis, Replay};
use crate::backtest::{self, Grid, Report, SideRule, Strategy};
use crate::space::Space;
use crate::store::{RecorderLock, Store, StoredRound};
use crate::util::{format_time, human_bytes, render_table};
use crate::cli::{Common, HELP_TEMPLATE};
use crate::{api, record, store, util};

#[derive(Subcommand)]
pub enum BookCommand {
    /// 持续录制订单簿(一直运行, Ctrl+C 停止)
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Record(RecordArgs),
    /// 看看已经录了多少数据、录制器是不是还在跑
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Status(OutputArgs),
    /// 列出某一天录到的轮次
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Rounds(RoundsArgs),
    /// 回放某一轮的盘口走势, 或者看某一秒的完整订单簿
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Show(ShowArgs),
    /// 统计市场定价准不准、盘口有多厚
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Analyze(AnalyzeArgs),
    /// 按规则在录下来的订单簿上回测吃单策略(参数给多个值就是批量比较)
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Backtest(Box<BacktestArgs>),
    /// 把录下来的订单簿导出成 CSV 或 JSON Lines, 自己拿去分析
    #[command(help_template = HELP_TEMPLATE, next_help_heading = "选项")]
    Export(ExportArgs),
}

/// 录下来的订单簿保留几天, 也可以用这个环境变量给(容器里改启动命令不方便)。
pub const KEEP_DAYS_ENV: &str = "PREDICT_BOOK_KEEP_DAYS";

/// --keep-days(或者上面那个环境变量)的值: 一个不小于 0 的整数。
fn keep_days(text: &str) -> Result<u32, String> {
    text.trim().parse::<u32>().map_err(|_| {
        format!("保留天数要写成一个不小于 0 的整数(比如 30; 0 是一直留着), 用 --keep-days 或者环境变量 {KEEP_DAYS_ENV} 给")
    })
}

#[derive(Args)]
pub struct RecordArgs {
    /// 开盘后每隔几秒拿一次订单簿(0.2 ~ 60)
    #[arg(long, default_value_t = 1.0, value_name = "秒")]
    interval: f64,
    /// 开盘前多少秒开始录下一轮(0 表示开盘才开始)
    #[arg(long, default_value_t = 300.0, value_name = "秒")]
    lead: f64,
    /// 开盘前每隔几秒拿一次
    #[arg(long, default_value_t = 5.0, value_name = "秒")]
    lead_interval: f64,
    /// 收盘后再录几秒
    #[arg(long, default_value_t = 6.0, value_name = "秒")]
    tail: f64,
    /// 订单簿只保留最近多少天(0 表示一直留着; 结算结果始终保留)
    #[arg(long, env = KEEP_DAYS_ENV, default_value_t = 0, value_name = "天", value_parser = keep_days)]
    keep_days: u32,
    /// 由别的程序(比如网页看板)启动时用: 标准输入一关闭(启动它的程序退出了)就停止录制
    #[arg(long, hide = true)]
    stop_with_stdin: bool,
}

#[derive(Args)]
pub struct OutputArgs {
    /// 以 JSON 输出
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct RoundsArgs {
    /// 哪一天: today、yesterday 或 YYYY-MM-DD
    #[arg(long, default_value = "today", value_name = "DAY")]
    date: String,
    /// 连续几天(以 --date 为最后一天)
    #[arg(long, default_value_t = 1, value_name = "N")]
    days: u32,
    #[command(flatten)]
    between: Between,
    /// 以 JSON 输出
    #[arg(long)]
    json: bool,
}

/// 不按天, 直接给起止时间(看板的"近 24H"用的就是这个)。
#[derive(Args, Clone, Copy)]
pub struct Between {
    /// 只看从这一刻起开始的轮次(Unix 秒); 和 --until 一起给, 给了就不看 --date / --days
    #[arg(long, value_name = "时刻", requires = "until")]
    since: Option<i64>,
    /// 只看在这一刻之前开始的轮次(Unix 秒); 和 --since 一起给
    #[arg(long, value_name = "时刻", requires = "since")]
    until: Option<i64>,
}

#[derive(Args, Clone)]
pub struct Window {
    /// 哪一天: today、yesterday 或 YYYY-MM-DD
    #[arg(long, default_value = "today", value_name = "DAY")]
    date: String,
    /// 连续几天(以 --date 为最后一天)
    #[arg(long, default_value_t = 1, value_name = "N")]
    days: u32,
    #[command(flatten)]
    between: Between,
    /// 订单簿超过几秒没更新就当作那一刻没录到
    #[arg(long, default_value_t = 3.0, value_name = "秒")]
    max_stale: f64,
    /// 开盘后的订单簿, 交易所标的更新时间比录到它的时间早了几秒以上, 就当作接口给的是旧盘口、不用那一帧(0 表示不检查)
    #[arg(long, default_value_t = analyze::DEFAULT_MAX_LAG_MS as f64 / 1000.0, value_name = "秒")]
    max_lag: f64,
}

#[derive(Args)]
pub struct ShowArgs {
    /// 哪一轮: latest(最近录完的一轮)、开始时间(HH:MM 或 "YYYY-MM-DD HH:MM")或 Unix 秒
    #[arg(long, default_value = "latest", value_name = "ROUND")]
    round: String,
    /// 看开盘后第几秒的完整订单簿(负数是开盘前)
    #[arg(long, value_name = "秒", allow_hyphen_values = true)]
    at: Option<i64>,
    /// 走势每隔几秒显示一行
    #[arg(long, default_value_t = 10, value_name = "秒")]
    step: i64,
    /// 订单簿超过几秒没更新就当作那一刻没录到
    #[arg(long, default_value_t = 3.0, value_name = "秒")]
    max_stale: f64,
    /// 开盘后的订单簿, 交易所标的更新时间比录到它的时间早了几秒以上, 就当作接口给的是旧盘口、不用那一帧(0 表示不检查)
    #[arg(long, default_value_t = analyze::DEFAULT_MAX_LAG_MS as f64 / 1000.0, value_name = "秒")]
    max_lag: f64,
    /// 以 JSON 输出(每秒一个点)
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct AnalyzeArgs {
    #[command(flatten)]
    window: Window,
    /// 收盘前多少秒各看一眼, 逗号分隔
    #[arg(long, default_value = "240,180,120,60,30,10,5", value_name = "秒,秒,...")]
    at: String,
    /// 价格分几档(10 就是每 0.10 一档)
    #[arg(long, default_value_t = 10, value_name = "N")]
    buckets: usize,
    /// 流动性统计里试着吃多大的单(USDT), 逗号分隔
    #[arg(long, default_value = "100,500,2000", value_name = "U,U,...")]
    budgets: String,
    /// 以 JSON 输出
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct BacktestArgs {
    #[command(flatten)]
    window: Window,
    /// 买哪一边: favorite(热门方) underdog(冷门方) up down momentum(追涨) reversal(抄底)
    #[arg(long, default_value = "favorite", value_name = "SIDE")]
    side: String,
    /// 进场窗口从收盘前多少秒开始
    #[arg(long, default_value = "60", value_name = "秒")]
    from: String,
    /// 进场窗口到收盘前多少秒为止
    #[arg(long, default_value = "5", value_name = "秒")]
    to: String,
    /// 要买的那一边的卖一价不低于多少
    #[arg(long, default_value = "0", value_name = "价格")]
    min_price: String,
    /// 卖一价不高于多少(同时是下单的限价)
    #[arg(long, default_value = "1", value_name = "价格")]
    max_price: String,
    /// 追涨/抄底: 和多少秒之前比
    #[arg(long, default_value = "30", value_name = "秒")]
    lookback: String,
    /// 追涨/抄底: 中间价至少变了多少
    #[arg(long, default_value = "0.05", value_name = "价格")]
    min_move: String,
    /// 买卖价差超过多少就不进场
    #[arg(long, value_name = "价格")]
    max_spread: Option<f64>,
    /// 每次投入多少 USDT
    #[arg(long, default_value_t = 100.0, value_name = "USDT")]
    stake: f64,
    /// 决定下单到订单到达交易所的延迟
    #[arg(long, default_value_t = 0.5, value_name = "秒")]
    latency: f64,
    /// 止盈: 买一价比买入均价高出多少就卖掉(none 表示不设)
    #[arg(long, default_value = "none", value_name = "价格")]
    take_profit: String,
    /// 止损: 买一价比买入均价低出多少就卖掉(none 表示不设)
    #[arg(long, default_value = "none", value_name = "价格")]
    stop_loss: String,
    /// 收盘前多少秒无论如何卖掉(none 表示持有到结算)
    #[arg(long, default_value = "none", value_name = "秒")]
    exit_at: String,
    /// 批量比较时按什么排: pnl(盈亏)或 roi(收益率)
    #[arg(long, default_value = "pnl", value_name = "KEY")]
    sort: String,
    /// 批量比较时显示前多少个
    #[arg(long, default_value_t = 20, value_name = "N")]
    top: usize,
    /// 批量比较时, 进场次数少于这个数的组合不显示
    #[arg(long, default_value_t = 1, value_name = "N")]
    min_entries: u64,
    /// 列出每一笔交易
    #[arg(long)]
    trades: bool,
    /// 把每一笔交易写入 CSV(只在单个策略时可用)
    #[arg(long, value_name = "FILE")]
    csv: Option<PathBuf>,
    /// 以 JSON 输出
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct ExportArgs {
    #[command(flatten)]
    window: Window,
    /// 只导出某一轮(写法同 show --round); 不给就导出 --date 那几天
    #[arg(long, value_name = "ROUND")]
    round: Option<String>,
    /// 写到哪个文件
    #[arg(long, value_name = "FILE")]
    out: PathBuf,
    /// csv(每帧一行, 每边前几档)或 jsonl(每帧一个 JSON, 带完整订单簿)
    #[arg(long, default_value = "csv", value_name = "FORMAT")]
    format: String,
    /// 每边导出几档(csv 默认 5; jsonl 默认全部)
    #[arg(long, value_name = "N")]
    depth: Option<usize>,
}

/// 命令执行失败时给用户看的话。
struct Failure(String);

impl<E: std::fmt::Display> From<E> for Failure {
    fn from(err: E) -> Failure {
        Failure(err.to_string())
    }
}

type Outcome<T> = Result<T, Failure>;

impl Common {
    fn tz(&self) -> Outcome<TimeZone> {
        Ok(util::parse_tz(&self.tz)?)
    }

    /// 录下来的订单簿存在哪个文件里。
    pub fn db_path(&self) -> PathBuf {
        self.data_dir().join(store::DB_FILE)
    }

    fn open_store(&self) -> Outcome<Store> {
        Ok(Store::open(&self.db_path())?)
    }

    /// 只读的命令: 数据文件还不存在时, 不要顺手建一个空的。
    fn open_existing_store(&self) -> Outcome<Store> {
        let path = self.db_path();
        if !path.exists() {
            return Err(Failure(format!(
                "还没有录制数据({} 不存在)。先运行 predict book record 录一段时间。",
                path.display()
            )));
        }
        self.open_store()
    }

    fn client(&self) -> Outcome<api::Client> {
        // --base-url 给了个空的, 和没给一样(和别的命令一样): 不能拿空串去连
        let given = self.base_url.as_deref().map(str::trim).filter(|url| !url.is_empty());
        let base = match (given, self.testnet) {
            (Some(url), _) => url.to_string(),
            (None, true) => api::TESTNET_URL.to_string(),
            (None, false) => api::MAINNET_URL.to_string(),
        };
        let key = self.api_key.clone().filter(|key| !key.trim().is_empty());
        if key.is_none() && !self.testnet && given.is_none() {
            return Err(Failure(
                "没有 API Key: 请设置环境变量 PREDICT_API_KEY(或写进当前目录的 .env), 在 https://developers.predict.fun 创建".into(),
            ));
        }
        Ok(api::Client::new(&base, key, true)?)
    }
}

fn milliseconds(seconds: f64, name: &str, min: f64, max: f64) -> Outcome<i64> {
    if !seconds.is_finite() || seconds < min || seconds > max {
        return Err(Failure(format!("{name} 要在 {min} 到 {max} 秒之间")));
    }
    Ok((seconds * 1000.0).round() as i64)
}

/// `record` 发现已经有别的录制程序在录同一份数据时的退出码(网页看板据此知道不用重启, 等着接手就行)。
const EXIT_ALREADY_RECORDING: u8 = 3;

/// 一次录制是怎么结束的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordEnd {
    /// 被要求停下, 正常收尾了
    Stopped,
    /// 已经有别的录制程序在录同一份数据
    Busy,
}

impl RecordEnd {
    /// 命令行上对应的退出码(网页看板据此知道不用重启, 等着接手就行)。
    pub fn exit_code(self) -> u8 {
        match self {
            RecordEnd::Stopped => 0,
            RecordEnd::Busy => EXIT_ALREADY_RECORDING,
        }
    }
}

/// 录制的主体: 一直录到 `stop` 被置位。日志一行行交给 `log`。看板在后台录的时候就是在自己的进程里调这个。
///
/// `quiet_busy`: 发现已经有别的录制程序时不用多说(调用方自己会说明)。
pub fn record_until(
    common: &Common,
    args: &RecordArgs,
    stop: Arc<AtomicBool>,
    log: record::Logger,
    quiet_busy: bool,
) -> Result<RecordEnd, String> {
    record_session(common, args, stop, log, quiet_busy, || Ok(())).map_err(|Failure(message)| message)
}

/// `locked`: 确认没有别的录制程序、真要开始录了的时候调一下(命令行在这时才去接停止信号)。
fn record_session(
    common: &Common,
    args: &RecordArgs,
    stop: Arc<AtomicBool>,
    log: record::Logger,
    quiet_busy: bool,
    locked: impl FnOnce() -> Outcome<()>,
) -> Outcome<RecordEnd> {
    let tz = common.tz()?;
    let settings = record::Settings {
        series: common.series().to_string(),
        interval_ms: milliseconds(args.interval, "--interval", 0.2, 60.0)?,
        lead_ms: milliseconds(args.lead, "--lead", 0.0, 3600.0)?,
        lead_interval_ms: milliseconds(args.lead_interval, "--lead-interval", 0.2, 600.0)?,
        tail_ms: milliseconds(args.tail, "--tail", 0.0, 120.0)?,
        keep_days: args.keep_days,
        tz,
    };
    let client = common.client()?;
    let store = common.open_store()?;
    let _lock = match store::RecorderLock::acquire(store.path()) {
        Ok(lock) => Some(lock),
        Err(store::LockError::Busy) => {
            if !quiet_busy {
                eprintln!(
                    "错误: 已经有一个录制程序在往 {} 里录了。同一份数据同时只能有一个在录; 想另外录一份, 用 --cache-dir 换个目录。",
                    store.path().display()
                );
            }
            return Ok(RecordEnd::Busy);
        }
        Err(store::LockError::Unavailable(reason)) => {
            log(&format!("[注意] {reason}。录制照常进行, 但请自己确保这个目录只开着一个录制程序"));
            None
        }
    };
    locked()?;
    log(&format!(
        "开始录制 {} 的订单簿: 开盘后每 {} 秒一次, 存到 {}",
        settings.series,
        args.interval,
        store.path().display()
    ));
    let clock = Arc::new(record::SystemClock { stop });
    let mut recorder = record::Recorder::new(Arc::new(client), Arc::new(Mutex::new(store)), clock, settings, log.clone(), None);
    recorder.run().map_err(|err| Failure(err.0))?;
    log("已停止");
    Ok(RecordEnd::Stopped)
}

fn run_record(common: &Common, args: &RecordArgs) -> Outcome<ExitCode> {
    let log = record::stderr_logger(common.tz()?);
    let stop = Arc::new(AtomicBool::new(false));
    let watch = {
        let (stop, log, with_stdin) = (stop.clone(), log.clone(), args.stop_with_stdin);
        move || -> Outcome<()> {
            {
                let (stop, log) = (stop.clone(), log.clone());
                ctrlc::set_handler(move || {
                    if !stop.swap(true, Ordering::SeqCst) {
                        log("收到停止信号, 正在收尾…");
                    }
                })?;
            }
            if with_stdin {
                std::thread::spawn(move || {
                    use std::io::Read as _;
                    let mut sink = [0u8; 256];
                    let mut input = std::io::stdin().lock();
                    while matches!(input.read(&mut sink), Ok(count) if count > 0) {}
                    if !stop.swap(true, Ordering::SeqCst) {
                        log("启动录制的程序退出了, 正在收尾…");
                    }
                });
            }
            Ok(())
        }
    };
    // 由别的程序启动的(--stop-with-stdin)发现已经有人在录时不用多说: 对方认得这个退出码, 自己会说明
    let end = record_session(common, args, stop, log, args.stop_with_stdin, watch)?;
    Ok(ExitCode::from(end.exit_code()))
}

fn round_json(round: &StoredRound, tz: &TimeZone) -> serde_json::Value {
    json!({
        "start": round.start,
        "end": round.end,
        "time": format_time(round.start * 1000, tz, "%Y-%m-%d %H:%M"),
        "marketId": round.market_id,
        "title": round.title,
        "precision": round.precision,
        "feeBps": round.fee_bps,
        "feeKnown": round.fee_known,
        "status": round.status,
        "startPrice": round.start_price,
        "endPrice": round.end_price,
        "result": round.result.map(|result| result.code()),
        "frames": round.frames,
        "firstMs": round.first_ms,
        "lastMs": round.last_ms,
        "gapMs": round.gap_ms,
    })
}

/// 录了多少数据、录制器是不是还在跑: (有没有数据文件时的 JSON, 没有数据文件时为 None 的统计)。
struct StoreStatus {
    totals: store::Totals,
    age_ms: Option<i64>,
    recording: bool,
    /// 数据文件所在的盘还剩多少、文件里空着多少(读不出来就没有)
    space: Option<Space>,
}

fn store_status(common: &Common) -> Outcome<Option<StoreStatus>> {
    if !common.db_path().exists() {
        return Ok(None);
    }
    let store = common.open_store()?;
    let now_ms = util::now_ms();
    let totals = store.totals(common.series(), now_ms / 1000)?;
    let age_ms = totals.last_frame_ms.map(|last| now_ms - last);
    // 在不在录, 看有没有录制程序拿着这份数据的锁(录制程序一退出锁就放开了, 不会像只看新帧那样, 刚停的半分钟里还说在录);
    // 锁看不出来(文件系统不支持)时才退回去看: 录制器每隔几秒至少写一帧, 半分钟没有新帧就当它没在跑
    let recording = match RecorderLock::held(&common.db_path()) {
        Some(held) => held,
        None => age_ms.is_some_and(|age| age < 30_000),
    };
    Ok(Some(StoreStatus { totals, age_ms, recording, space: store.space() }))
}

/// 数据文件里空着的地方多到这个数, 才值得在状态里提一句。
const SPARE_WORTH_SAYING: u64 = 1024 * 1024;

/// 状态里说磁盘的那几行: 一共多大、还剩多少; 紧张的时候加一行提醒。
fn disk_lines(space: &Space) -> Vec<String> {
    let mut first = format!("磁盘: 一共 {}, 还剩 {}", human_bytes(space.total), human_bytes(space.free));
    if space.spare >= SPARE_WORTH_SAYING {
        first.push_str(&format!("; 数据文件里另有 {} 是清理旧数据空出来的, 新的订单簿先用这部分", human_bytes(space.spare)));
    }
    let mut lines = vec![first];
    if space.full() {
        lines.push(format!(
            "[注意] 能写的空间只剩 {} 了: 这时候录制器不存新的订单簿(每一轮的结算结果照常记), 腾出空间以后自动接着存",
            human_bytes(space.room())
        ));
    } else if space.low() {
        lines.push(format!(
            "[注意] 磁盘快满了: 订单簿还能写 {}。可以用 --keep-days(或环境变量 {KEEP_DAYS_ENV})只保留最近几天的订单簿, 或者换一块大一点的盘",
            human_bytes(space.room())
        ));
    }
    lines
}

/// 状态里说"结果还没拿到"的那一行; 没有这样的轮次就不说。
fn unresolved_line(totals: &store::Totals, tz: &TimeZone) -> Option<String> {
    let oldest = totals.oldest_unresolved.filter(|_| totals.unresolved > 0)?;
    Some(format!(
        "结算结果: 有 {} 轮收盘很久了还没拿到(最早的是 {} 那一轮); 录制器开着的时候会慢慢补收盘 30 天以内的",
        totals.unresolved,
        format_time(oldest * 1000, tz, "%Y-%m-%d %H:%M"),
    ))
}

fn status_value(common: &Common) -> Outcome<Value> {
    let path = common.db_path();
    let Some(StoreStatus { totals, age_ms, recording, space }) = store_status(common)? else {
        return Ok(json!({"exists": false, "path": path.display().to_string(), "series": common.series()}));
    };
    Ok(json!({
        "exists": true,
        "path": path.display().to_string(),
        "series": common.series(),
        "rounds": totals.rounds,
        "resolved": totals.resolved,
        "frames": totals.frames,
        "firstStart": totals.first_start,
        "lastStart": totals.last_start,
        "lastFrameMs": totals.last_frame_ms,
        "lastFrameAgeMs": age_ms,
        "recording": recording,
        "fileBytes": totals.file_bytes,
        // 收盘很久了还没拿到结果的轮次(录制器会慢慢补)
        "unresolved": totals.unresolved,
        "oldestUnresolved": totals.oldest_unresolved,
        // 磁盘的情况; 读不出来是 null
        "disk": space.map(|space| space.json()),
    }))
}

fn run_status(common: &Common, args: &OutputArgs) -> Outcome<()> {
    if args.json {
        println!("{}", status_value(common)?);
        return Ok(());
    }
    let tz = common.tz()?;
    let path = common.db_path();
    let Some(StoreStatus { totals, age_ms, recording, space }) = store_status(common)? else {
        println!("还没有录制数据({} 不存在)。运行 predict book record 开始录制。", path.display());
        return Ok(());
    };
    println!("数据文件: {}({})", path.display(), human_bytes(totals.file_bytes));
    for line in space.iter().flat_map(disk_lines) {
        println!("{line}");
    }
    println!("系列: {}", common.series());
    match (totals.first_start, totals.last_start) {
        (Some(first), Some(last)) => println!(
            "轮次: {} 轮(已结算 {}), {} ~ {}",
            totals.rounds,
            totals.resolved,
            format_time(first * 1000, &tz, "%Y-%m-%d %H:%M"),
            format_time(last * 1000, &tz, "%Y-%m-%d %H:%M"),
        ),
        _ => println!("轮次: 还没有"),
    }
    println!("订单簿: {} 帧", totals.frames);
    match (totals.last_frame_ms, age_ms) {
        // 在跑, 但半分钟以上没写新帧: 多半是暂停了(磁盘快满了先不存帧、接口一直出错), 原因见录制的运行窗口
        (Some(last), Some(age)) if recording && age >= 30_000 => println!(
            "录制器: 在运行, 但 {:.0} 秒没有录到新的一帧(最新一帧 {}); 可能暂停了, 原因见录制的运行窗口",
            age as f64 / 1000.0,
            format_time(last, &tz, "%H:%M:%S")
        ),
        (Some(last), Some(age)) if recording => {
            println!("录制器: 正在录(最新一帧 {}, {:.1} 秒前)", format_time(last, &tz, "%H:%M:%S"), age as f64 / 1000.0)
        }
        (None, _) if recording => println!("录制器: 在运行, 还没有录到订单簿"),
        (Some(last), _) => println!("录制器: 没在跑(最新一帧是 {})", format_time(last, &tz, "%Y-%m-%d %H:%M:%S")),
        _ => println!("录制器: 还没有录到订单簿"),
    }
    if let Some(line) = unresolved_line(&totals, &tz) {
        println!("{line}");
    }
    Ok(())
}

/// `--since` / `--until` 给的时间范围, 没给就是 `--date` 和 `--days` 圈出的(Unix 秒, 左闭右开)。
fn date_window(between: Between, date: &str, days: u32, tz: &TimeZone) -> Outcome<(i64, i64)> {
    if let (Some(since), Some(until)) = (between.since, between.until) {
        if until <= since {
            return Err(Failure("--until 要比 --since 晚".into()));
        }
        return Ok((since, until));
    }
    if days == 0 {
        return Err(Failure("--days 至少是 1".into()));
    }
    if days > 3660 {
        return Err(Failure("--days 最多是 3660(十年)".into()));
    }
    let last = util::resolve_day(date, util::now_ms() / 1000, tz)?;
    let first = util::shift_day(&last, -(days as i64 - 1))?;
    Ok((util::day_range(&first, tz)?.0, util::day_range(&last, tz)?.1))
}

/// 某几天录到的轮次: (时区, 起, 止, 轮次)。
fn recorded_rounds(common: &Common, args: &RoundsArgs) -> Outcome<(TimeZone, i64, i64, Vec<StoredRound>)> {
    let tz = common.tz()?;
    let store = common.open_existing_store()?;
    let (from, to) = date_window(args.between, &args.date, args.days, &tz)?;
    // 只是来看的, 不改库: 录制器被杀掉时留下的、还没统计过帧数的轮次, 现算一份
    let rounds = store.with_stats(store.rounds(common.series(), from, to)?, util::now_ms() / 1000 - 60)?;
    Ok((tz, from, to, rounds))
}

fn rounds_value(common: &Common, args: &RoundsArgs) -> Outcome<Value> {
    let (tz, from, to, rounds) = recorded_rounds(common, args)?;
    let items: Vec<_> = rounds.iter().map(|round| round_json(round, &tz)).collect();
    Ok(json!({"series": common.series(), "from": from, "to": to, "rounds": items}))
}

fn run_rounds(common: &Common, args: &RoundsArgs) -> Outcome<()> {
    if args.json {
        println!("{}", rounds_value(common, args)?);
        return Ok(());
    }
    let (tz, _, _, rounds) = recorded_rounds(common, args)?;
    if rounds.is_empty() {
        println!("这段时间没有录到轮次。");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = rounds
        .iter()
        .map(|round| {
            vec![
                format_time(round.start * 1000, &tz, "%m-%d %H:%M"),
                round.frames.map(|frames| frames.to_string()).unwrap_or_else(|| "录制中".into()),
                round.gap_ms.map(|gap| format!("{:.1}", gap as f64 / 1000.0)).unwrap_or_default(),
                round.result.map(|result| result.label().to_string()).unwrap_or_else(|| "未结算".into()),
                round.start_price.map(|price| format!("{price:.2}")).unwrap_or_default(),
                round.end_price.map(|price| format!("{price:.2}")).unwrap_or_default(),
            ]
        })
        .collect();
    print!("{}", render_table(&["轮次", "帧数", "最长缺口(秒)", "结果", "开始价", "结束价"], &rows, &[1, 2, 4, 5]));
    let complete = rounds.iter().filter(|round| round.gap_ms.is_some_and(|gap| gap <= 5000)).count();
    println!("\n共 {} 轮, 其中 {} 轮从头到尾都录到了(缺口不超过 5 秒)。", rounds.len(), complete);
    Ok(())
}

/// 逗号分隔的一串值。
fn parse_list<T: std::str::FromStr>(text: &str, name: &str) -> Outcome<Vec<T>> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        out.push(part.parse::<T>().map_err(|_| Failure(format!("{name} 里的 {part:?} 不是合法的数")))?);
    }
    if out.is_empty() {
        return Err(Failure(format!("{name} 至少要给一个值")));
    }
    Ok(out)
}

/// 逗号分隔的一串值, 其中 none 表示"不设"。
fn parse_optional_list<T: std::str::FromStr>(text: &str, name: &str) -> Outcome<Vec<Option<T>>> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        if matches!(part.to_ascii_lowercase().as_str(), "none" | "no" | "off" | "无" | "不设") {
            out.push(None);
        } else {
            out.push(Some(part.parse::<T>().map_err(|_| Failure(format!("{name} 里的 {part:?} 不是合法的数")))?));
        }
    }
    if out.is_empty() {
        return Err(Failure(format!("{name} 至少要给一个值(不设就写 none)")));
    }
    Ok(out)
}

fn stale_ms(seconds: f64) -> Outcome<i64> {
    milliseconds(seconds, "--max-stale", 0.2, 600.0)
}

/// `--max-lag`: 0 是不检查。
fn lag_ms(seconds: f64) -> Outcome<i64> {
    if seconds == 0.0 {
        return Ok(0);
    }
    milliseconds(seconds, "--max-lag", 0.5, 3600.0).map_err(|Failure(message)| Failure(format!("{message}(或者写 0, 表示不检查)")))
}

/// 有帧因为来源时间太旧没有用的时候, 提醒一句。
fn stale_note(frames: u64) -> Option<String> {
    (frames > 0).then(|| {
        format!(
            "注意: 有 {frames} 帧订单簿在交易所那边的更新时间比录到它的时间早了很多(接口给的可能是旧盘口), 已经当作没录到; \
             --max-lag 可以调这个界限, 写 0 是不检查。"
        )
    })
}

impl Window {
    fn range(&self, tz: &TimeZone) -> Outcome<(i64, i64)> {
        date_window(self.between, &self.date, self.days, tz)
    }
}

/// `--round` 的几种写法 -> 那一轮。
fn find_round(store: &Store, series: &str, text: &str, tz: &TimeZone) -> Outcome<StoredRound> {
    let text = text.trim();
    let now = util::now_ms() / 1000;
    let missing = || Failure(format!("没有录到 {text} 这一轮。用 predict book rounds 看看录了哪些。"));
    if matches!(text.to_ascii_lowercase().as_str(), "latest" | "last" | "最新") {
        // 最近一轮已经收盘、而且录到了订单簿的
        let rounds = store.rounds(series, now - 7 * 86_400, now)?;
        return rounds
            .into_iter()
            .rev()
            .find(|round| round.end <= now && round.frames != Some(0))
            .ok_or_else(|| Failure("最近 7 天没有录完的轮次。".into()));
    }
    if text.len() >= 9 && text.bytes().all(|byte| byte.is_ascii_digit()) {
        let start: i64 = text.parse().map_err(|_| missing())?;
        return store.round(series, start)?.ok_or_else(missing);
    }
    // HH:MM(今天)或 YYYY-MM-DD HH:MM
    let (day, clock) = match text.rsplit_once([' ', 'T']) {
        Some((day, clock)) => (day.trim().to_string(), clock.trim()),
        None => (util::day_of(now, tz), text),
    };
    let wanted = format!("{day} {clock}");
    let (from, to) = util::day_range(&day, tz).map_err(|_| {
        Failure(format!("看不懂 --round {text:?}: 可以写 latest、16:35、\"2026-12-03 16:35\" 或开始时间的 Unix 秒"))
    })?;
    store
        .rounds(series, from, to)?
        .into_iter()
        .find(|round| format_time(round.start * 1000, tz, "%Y-%m-%d %H:%M") == wanted || format_time(round.start * 1000, tz, "%Y-%m-%d %-H:%M") == wanted)
        .ok_or_else(missing)
}

fn load_replay(store: &Store, round: StoredRound, max_lag: i64) -> Outcome<Replay> {
    let snaps = store.snapshots(round.market_id)?;
    if snaps.is_empty() {
        return Err(Failure("这一轮没有录到订单簿(可能已经被清理掉了)。".into()));
    }
    // 按来源时间筛过以后不会一帧都不剩: 比的是和这一轮里最小的那个差相比多出多少, 差最小的那一帧总是留着的
    Ok(Replay::with_max_lag(round, snaps, max_lag))
}

fn opt<T>(value: Option<T>, show: impl Fn(T) -> String) -> String {
    value.map(show).unwrap_or_else(|| "-".into())
}

/// 要回放的那一轮, 连同回放要用的几个数。
struct Shown {
    tz: TimeZone,
    replay: Replay,
    max_stale: i64,
    /// 开盘前多少秒就开始录了
    lead: i64,
}

fn load_shown(common: &Common, args: &ShowArgs) -> Outcome<Shown> {
    let tz = common.tz()?;
    let store = common.open_existing_store()?;
    let max_stale = stale_ms(args.max_stale)?;
    let round = find_round(&store, common.series(), &args.round, &tz)?;
    let replay = load_replay(&store, round, lag_ms(args.max_lag)?)?;
    let lead = ((replay.start_ms() - replay.snaps[0].recv_ms) / 1000).clamp(0, 3600);
    Ok(Shown { tz, replay, max_stale, lead })
}

/// `--at`: 开盘后第几秒的那一份完整订单簿。
fn ladder_at(shown: &Shown, at: Option<i64>) -> Outcome<Option<&store::Snapshot>> {
    match at {
        Some(second) => Ok(Some(
            shown
                .replay
                .at(shown.replay.start_ms() + second * 1000, shown.max_stale)
                .ok_or_else(|| Failure(format!("开盘后第 {second} 秒没有录到订单簿。")))?,
        )),
        None => Ok(None),
    }
}

fn show_value(common: &Common, args: &ShowArgs) -> Outcome<Value> {
    let shown = load_shown(common, args)?;
    let ladder = ladder_at(&shown, args.at)?;
    let mut body = json!({
        "round": round_json(&shown.replay.round, &shown.tz),
        "series": analyze::series_json(&shown.replay, shown.max_stale, shown.lead, 10),
        "staleFrames": shown.replay.stale_frames,
    });
    if let (Some(second), Some(snap)) = (args.at, ladder) {
        body["at"] = json!(second);
        body["ladder"] = analyze::ladder_json(&snap.book, shown.replay.scale());
        body["ladderMs"] = json!(snap.recv_ms);
    }
    Ok(body)
}

fn run_show(common: &Common, args: &ShowArgs) -> Outcome<()> {
    if args.json {
        println!("{}", show_value(common, args)?);
        return Ok(());
    }
    let shown = load_shown(common, args)?;
    let ladder = ladder_at(&shown, args.at)?;
    let Shown { tz, replay, max_stale, lead } = &shown;
    let (max_stale, lead) = (*max_stale, *lead);
    let scale = replay.scale();
    let length = replay.round.end - replay.round.start;
    println!(
        "{} 轮  {}  结果: {}  {} 帧",
        format_time(replay.start_ms(), tz, "%Y-%m-%d %H:%M"),
        replay.round.title,
        opt(replay.round.result, |result| result.label().to_string()),
        replay.snaps.len(),
    );
    if let (Some(from), Some(to)) = (replay.round.start_price, replay.round.end_price) {
        println!("标的价格: {from:.2} → {to:.2}");
    }
    if let Some(note) = stale_note(replay.stale_frames as u64) {
        println!("{note}");
    }
    if let (Some(second), Some(snap)) = (args.at, ladder) {
        println!("\n开盘后第 {second} 秒的订单簿(Up 的报价; 买 Down 的价格 = 1 - Up 买价):");
        let depth = snap.book.asks.len().max(snap.book.bids.len());
        let mut rows = Vec::new();
        for index in 0..depth {
            let bid = snap.book.bids.iter().rev().nth(index);
            let ask = snap.book.asks.get(index);
            rows.push(vec![
                opt(bid, |level| format!("{:.2}", level.shares())),
                opt(bid, |level| format!("{:.*}", replay.round.precision as usize, level.tick as f64 / scale as f64)),
                opt(ask, |level| format!("{:.*}", replay.round.precision as usize, level.tick as f64 / scale as f64)),
                opt(ask, |level| format!("{:.2}", level.shares())),
            ]);
        }
        print!("{}", render_table(&["买量(份)", "买价", "卖价", "卖量(份)"], &rows, &[0, 1, 3]));
        return Ok(());
    }
    let step = args.step.max(1);
    let mut rows = Vec::new();
    let mut second = -(lead / step) * step;
    while second <= length {
        if let Some(snap) = replay.at(replay.start_ms() + second * 1000, max_stale) {
            let (bid, ask) = (snap.book.best_bid(), snap.book.best_ask());
            let price = |level: crate::book::Level| format!("{:.*}", replay.round.precision as usize, level.tick as f64 / scale as f64);
            rows.push(vec![
                second.to_string(),
                opt(bid, price),
                opt(ask, price),
                opt(bid, |level| format!("{:.0}", level.shares())),
                opt(ask, |level| format!("{:.0}", level.shares())),
                format!("{}/{}", snap.book.bids.len(), snap.book.asks.len()),
            ]);
        } else {
            rows.push(vec![second.to_string(), "没录到".into()]);
        }
        second += step;
    }
    print!("{}", render_table(&["秒", "Up买一", "Up卖一", "买一量", "卖一量", "档数(买/卖)"], &rows, &[0, 1, 2, 3, 4]));
    Ok(())
}

fn percent(value: f64) -> String {
    format!("{:+.1}%", value * 100.0)
}

fn time_span(first: Option<i64>, last: Option<i64>, tz: &TimeZone) -> String {
    match (first, last) {
        (Some(first), Some(last)) => format!(
            "{} ~ {}",
            format_time(first * 1000, tz, "%Y-%m-%d %H:%M"),
            format_time(last * 1000, tz, "%Y-%m-%d %H:%M")
        ),
        _ => "-".into(),
    }
}

/// 给了期限又没在期限内算完时报的错(只有看板在进程内调用时才会给期限)。
const TIMED_OUT: &str = "没在限定的时间里算完";

/// 逐轮过一遍录制数据; 过了 `deadline` 还没过完就报 [`TIMED_OUT`]。
fn visit_rounds(
    store: &Store,
    series: &str,
    span: (i64, i64),
    max_lag: i64,
    deadline: Option<Instant>,
    visit: impl FnMut(Replay),
) -> Outcome<()> {
    let in_time = || deadline.is_none_or(|deadline| Instant::now() < deadline);
    match analyze::for_each_round_while(store, series, span, max_lag, in_time, visit)? {
        Some(_) => Ok(()),
        None => Err(Failure(TIMED_OUT.into())),
    }
}

/// 定价统计: (时区, 起, 止, 统计结果)。
fn analysis_of(common: &Common, args: &AnalyzeArgs, deadline: Option<Instant>) -> Outcome<(TimeZone, i64, i64, Analysis)> {
    let tz = common.tz()?;
    let store = common.open_existing_store()?;
    let (from, to) = args.window.range(&tz)?;
    let mut checkpoints: Vec<i64> = parse_list(&args.at, "--at")?;
    checkpoints.retain(|seconds| *seconds > 0);
    checkpoints.sort_by(|a, b| b.cmp(a));
    checkpoints.dedup();
    if checkpoints.is_empty() || checkpoints.len() > 60 {
        return Err(Failure("--at 要给 1 到 60 个大于 0 的秒数".into()));
    }
    if !(2..=100).contains(&args.buckets) {
        return Err(Failure("--buckets 要在 2 到 100 之间".into()));
    }
    let budgets: Vec<f64> = parse_list(&args.budgets, "--budgets")?;
    if budgets.len() > 8 || budgets.iter().any(|budget| !(*budget > 0.0 && budget.is_finite())) {
        return Err(Failure("--budgets 要给 1 到 8 个大于 0 的金额".into()));
    }
    let spec = analyze::Spec { checkpoints, buckets: args.buckets, max_stale_ms: stale_ms(args.window.max_stale)?, budgets };
    let mut analysis = Analysis::new(spec);
    visit_rounds(&store, common.series(), (from, to), lag_ms(args.window.max_lag)?, deadline, |replay| analysis.add(&replay))?;
    Ok((tz, from, to, analysis))
}

fn analyze_value(common: &Common, args: &AnalyzeArgs, deadline: Option<Instant>) -> Outcome<Value> {
    let (_, from, to, analysis) = analysis_of(common, args, deadline)?;
    let mut body = analysis.to_json();
    body["series"] = json!(common.series());
    body["from"] = json!(from);
    body["to"] = json!(to);
    Ok(body)
}

fn run_analyze(common: &Common, args: &AnalyzeArgs) -> Outcome<()> {
    if args.json {
        println!("{}", analyze_value(common, args, None)?);
        return Ok(());
    }
    let (tz, _, _, analysis) = analysis_of(common, args, None)?;
    if analysis.rounds == 0 {
        println!("这段时间没有录到订单簿。");
        return Ok(());
    }
    println!(
        "数据: {}, 共 {} 轮(已结算 {}: Up {} / Down {}{})",
        time_span(analysis.first_start, analysis.last_start, &tz),
        analysis.rounds,
        analysis.resolved,
        analysis.up,
        analysis.down,
        if analysis.ties > 0 { format!(" / 平局 {}", analysis.ties) } else { String::new() },
    );
    let spec = &analysis.spec;
    let mut header: Vec<String> = vec!["卖一价".into()];
    header.extend(spec.checkpoints.iter().map(|seconds| format!("前{seconds}秒")));
    let header_refs: Vec<&str> = header.iter().map(String::as_str).collect();
    let right: Vec<usize> = (1..header.len()).collect();
    let band = |bucket: usize| format!("{:.2}~{:.2}", analysis.bucket_floor(bucket), analysis.bucket_floor(bucket + 1));

    println!("\n一、买了之后拿到结算, 每投入 1 USDT 平均赚多少(已扣吃单手续费; 括号里是样本数)");
    println!("    按\"收盘前多少秒\"和\"当时的卖一价\"分组。一轮里每个方向只算一次。\n");
    let mut rows = Vec::new();
    for bucket in (0..spec.buckets).rev() {
        let mut row = vec![band(bucket)];
        for cells in &analysis.cells {
            let cell = &cells[bucket];
            row.push(match cell.ret.mean() {
                Some(mean) => format!("{} ({})", percent(mean), cell.n),
                None => "-".into(),
            });
        }
        rows.push(row);
    }
    print!("{}", render_table(&header_refs, &rows, &right));

    println!("\n二、实际胜率 / 平均买入价(胜率明显高于买入价的格子才有便宜可占)\n");
    let mut rows = Vec::new();
    for bucket in (0..spec.buckets).rev() {
        let mut row = vec![band(bucket)];
        for cells in &analysis.cells {
            let cell = &cells[bucket];
            row.push(match (cell.win_rate(), cell.avg_price()) {
                (Some(rate), Some(price)) => format!("{:.0}% / {:.2}", rate * 100.0, price),
                _ => "-".into(),
            });
        }
        rows.push(row);
    }
    print!("{}", render_table(&header_refs, &rows, &right));

    println!("\n三、盘口有多厚(各时刻的中位数; 两个方向都算)\n");
    let mut header: Vec<String> = ["收盘前", "价差", "卖一量", "0.02内", "0.05内"].iter().map(|text| text.to_string()).collect();
    header.extend(spec.budgets.iter().map(|budget| format!("吃{}U多付", backtest::trim_number(*budget))));
    header.push("没卖盘".into());
    let header_refs: Vec<&str> = header.iter().map(String::as_str).collect();
    let right: Vec<usize> = (1..header.len()).collect();
    let rows: Vec<Vec<String>> = analysis
        .liquidity()
        .iter()
        .map(|row| {
            let mut cells = vec![
                format!("{}秒", row.checkpoint),
                opt(row.spread, |spread| format!("{spread:.3}")),
                opt(row.top, |shares| format!("{shares:.0}")),
                opt(row.depth_2c, |shares| format!("{shares:.0}")),
                opt(row.depth_5c, |shares| format!("{shares:.0}")),
            ];
            for (slip, short) in &row.slip {
                let mut text = opt(*slip, |slip| format!("{slip:.4}"));
                if *short >= 0.005 {
                    text.push_str(&format!(" (吃不满 {:.0}%)", short * 100.0));
                }
                cells.push(text);
            }
            cells.push(format!("{:.0}%", row.no_ask * 100.0));
            cells
        })
        .collect();
    print!("{}", render_table(&header_refs, &rows, &right));
    println!("\n\"吃 N U 多付\": 一次吃单买 N USDT, 成交均价比卖一价高出多少(只算能吃满的时候)。");
    if analysis.resolved < 200 {
        println!("\n注意: 只有 {} 轮已结算的数据, 上面的盈亏和胜率波动会很大, 多录几天再下结论。", analysis.resolved);
    }
    if let Some(note) = stale_note(analysis.stale_frames) {
        println!("\n{note}");
    }
    Ok(())
}

fn build_grid(args: &BacktestArgs) -> Outcome<Grid> {
    let mut sides = Vec::new();
    for part in args.side.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        sides.push(SideRule::parse(part).ok_or_else(|| {
            Failure(format!("--side 不认识 {part:?}: 可以是 favorite underdog up down momentum reversal"))
        })?);
    }
    Ok(Grid {
        sides,
        from_s: parse_list(&args.from, "--from")?,
        to_s: parse_list(&args.to, "--to")?,
        min_price: parse_list(&args.min_price, "--min-price")?,
        max_price: parse_list(&args.max_price, "--max-price")?,
        lookback_s: parse_list(&args.lookback, "--lookback")?,
        min_move: parse_list(&args.min_move, "--min-move")?,
        take_profit: parse_optional_list(&args.take_profit, "--take-profit")?,
        stop_loss: parse_optional_list(&args.stop_loss, "--stop-loss")?,
        exit_at_s: parse_optional_list(&args.exit_at, "--exit-at")?,
        max_spread: args.max_spread,
        stake: args.stake,
        latency_ms: milliseconds(args.latency, "--latency", 0.0, 60.0)?,
    })
}

/// 在一段时间的录制数据上把所有策略跑一遍。策略多的时候分给几个线程。
fn run_strategies(
    store: &Store,
    series: &str,
    (from, to): (i64, i64),
    strategies: Vec<Strategy>,
    (max_stale, max_lag): (i64, i64),
    deadline: Option<Instant>,
) -> Outcome<(Vec<Report>, u64)> {
    // 只有一个策略时才留着每一笔交易(要列明细); 批量比较只要汇总数字
    let make = if strategies.len() == 1 { Report::new } else { Report::summary_only };
    let mut reports: Vec<Report> = strategies.into_iter().map(make).collect();
    let workers = std::thread::available_parallelism().map(|count| count.get()).unwrap_or(1).min(8);
    let chunk = reports.len().div_ceil(workers).max(1);
    let mut stale_frames = 0u64;
    if reports.len() < 16 || workers == 1 {
        visit_rounds(store, series, (from, to), max_lag, deadline, |replay| {
            stale_frames += replay.stale_frames as u64;
            for report in reports.iter_mut() {
                report.add(&replay, max_stale);
            }
        })?;
        return Ok((reports, stale_frames));
    }
    std::thread::scope(|scope| -> Outcome<()> {
        let mut senders = Vec::with_capacity(workers);
        let mut handles = Vec::with_capacity(workers);
        for part in reports.chunks_mut(chunk) {
            let (tx, rx) = std::sync::mpsc::sync_channel::<std::sync::Arc<crate::analyze::Replay>>(2);
            senders.push(tx);
            handles.push(scope.spawn(move || {
                while let Ok(replay) = rx.recv() {
                    for report in part.iter_mut() {
                        report.add(&replay, max_stale);
                    }
                }
            }));
        }
        let visit_res = visit_rounds(store, series, (from, to), max_lag, deadline, |replay| {
            stale_frames += replay.stale_frames as u64;
            let replay = std::sync::Arc::new(replay);
            for tx in &senders {
                let _ = tx.send(std::sync::Arc::clone(&replay));
            }
        });
        drop(senders);
        let mut panicked = false;
        for handle in handles {
            if handle.join().is_err() {
                panicked = true;
            }
        }
        visit_res?;
        if panicked {
            return Err(Failure("策略计算线程意外中断".into()));
        }
        Ok(())
    })?;
    Ok((reports, stale_frames))
}

fn money(value: f64) -> String {
    format!("{value:+.2}")
}

/// 一次回测的结果。
struct Tested {
    tz: TimeZone,
    from: i64,
    to: i64,
    /// 有录制的轮数
    rounds: u64,
    /// 这些轮次里, 因为来源时间太旧没有用的帧数
    stale_frames: u64,
    /// 一共比较了多少组参数
    total: usize,
    by_roi: bool,
    /// 只有一组参数时就是它那一份(带每笔交易); 批量比较时是有成交的那些, 从好到差
    reports: Vec<Report>,
}

impl Tested {
    fn single(&self) -> bool {
        self.total == 1
    }

    /// 批量比较时显示的那几组。
    fn shown(&self, args: &BacktestArgs) -> &[Report] {
        &self.reports[..self.reports.len().min(args.top.max(1))]
    }

    fn json(&self, common: &Common, args: &BacktestArgs) -> Value {
        if let (true, Some(report)) = (self.single(), self.reports.first()) {
            let mut body = report.summary_json();
            body["series"] = json!(common.series());
            body["from"] = json!(self.from);
            body["to"] = json!(self.to);
            body["staleFrames"] = json!(self.stale_frames);
            body["trades"] = report.trades.iter().map(backtest::trade_json).collect();
            body["days"] = days_json(report, &self.tz);
            return body;
        }
        let items: Vec<_> = self.shown(args).iter().map(Report::summary_json).collect();
        json!({
            "series": common.series(),
            "from": self.from,
            "to": self.to,
            "rounds": self.rounds,
            "staleFrames": self.stale_frames,
            "combinations": self.total,
            "qualified": self.reports.len(),
            "results": items,
        })
    }
}

fn backtest_of(common: &Common, args: &BacktestArgs, deadline: Option<Instant>) -> Outcome<Tested> {
    let tz = common.tz()?;
    let store = common.open_existing_store()?;
    let (from, to) = args.window.range(&tz)?;
    let max_stale = stale_ms(args.window.max_stale)?;
    let max_lag = lag_ms(args.window.max_lag)?;
    let strategies = build_grid(args)?.expand()?;
    let by_roi = match args.sort.trim().to_ascii_lowercase().as_str() {
        "pnl" => false,
        "roi" => true,
        other => return Err(Failure(format!("--sort 不认识 {other:?}: 可以是 pnl 或 roi"))),
    };
    let total = strategies.len();
    if args.csv.is_some() && total != 1 {
        return Err(Failure("--csv 只在单个策略时可用(每个参数只给一个值)".into()));
    }
    let (mut reports, stale_frames) = run_strategies(&store, common.series(), (from, to), strategies, (max_stale, max_lag), deadline)?;
    let rounds = reports.first().map(|report| report.rounds).unwrap_or(0);
    if total != 1 {
        reports.retain(|report| report.entries() >= args.min_entries.max(1));
        let key = |report: &Report| {
            let metrics = report.metrics();
            if by_roi { metrics.roi().unwrap_or(f64::MIN) } else { metrics.pnl }
        };
        let mut ranked: Vec<(f64, Report)> = reports.into_iter().map(|report| (key(&report), report)).collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        reports = ranked.into_iter().map(|(_, report)| report).collect();
    }
    Ok(Tested { tz, from, to, rounds, stale_frames, total, by_roi, reports })
}

fn run_backtest(common: &Common, args: &BacktestArgs) -> Outcome<()> {
    let tested = backtest_of(common, args, None)?;
    let (tz, rounds, total, by_roi) = (&tested.tz, tested.rounds, tested.total, tested.by_roi);
    if let (true, Some(report)) = (tested.single(), tested.reports.first()) {
        if let Some(path) = &args.csv {
            write_trades_csv(path, report, tz)?;
        }
        if args.json {
            println!("{}", tested.json(common, args));
            return Ok(());
        }
        print_report(report, tz, args.trades);
        if let Some(note) = stale_note(tested.stale_frames) {
            println!("\n{note}");
        }
        if let Some(path) = &args.csv {
            println!("\n每笔交易已写入 {}", path.display());
        }
        return Ok(());
    }
    if args.json {
        println!("{}", tested.json(common, args));
        return Ok(());
    }
    let reports = &tested.reports;
    let shown = tested.shown(args);
    println!("数据: {} 轮; 比较了 {} 组参数, 其中 {} 组有成交, 按{}从高到低显示前 {} 组\n", rounds, total, reports.len(), if by_roi { "收益率" } else { "盈亏" }, shown.len());
    let rows: Vec<Vec<String>> = shown
        .iter()
        .enumerate()
        .map(|(index, report)| {
            let metrics = report.metrics();
            let strategy = &report.strategy;
            let mut exit = Vec::new();
            if let Some(profit) = strategy.take_profit {
                exit.push(format!("盈{profit:.2}"));
            }
            if let Some(loss) = strategy.stop_loss {
                exit.push(format!("损{loss:.2}"));
            }
            if let Some(at) = strategy.exit_at_s {
                exit.push(format!("前{at}秒平"));
            }
            vec![
                (index + 1).to_string(),
                strategy.side.label().to_string(),
                format!("{}~{}", strategy.from_s, strategy.to_s),
                format!("{:.2}~{:.2}", strategy.min_price, strategy.max_price),
                if matches!(strategy.side, SideRule::Momentum | SideRule::Reversal) {
                    format!("{}秒/{:.2}", strategy.lookback_s, strategy.min_move)
                } else {
                    String::new()
                },
                if exit.is_empty() { "结算".into() } else { exit.join(" ") },
                metrics.entries.to_string(),
                opt(metrics.win_rate(), |rate| format!("{:.0}%", rate * 100.0)),
                money(metrics.pnl),
                opt(metrics.roi(), percent),
                format!("{:.2}", metrics.max_drawdown),
                money(metrics.first_half),
                money(metrics.second_half),
            ]
        })
        .collect();
    print!(
        "{}",
        render_table(
            &["#", "方向", "进场(秒)", "卖一价", "变动", "出场", "次数", "胜率", "盈亏", "收益率", "最大回撤", "前半段", "后半段"],
            &rows,
            &[0, 6, 7, 8, 9, 10, 11, 12],
        )
    );
    println!("\n提醒: 从很多组参数里挑出来的最好成绩, 多半有运气成分。\"前半段/后半段\"两段都赚、次数也够多的才值得再看。");
    if let Some(note) = stale_note(tested.stale_frames) {
        println!("\n{note}");
    }
    Ok(())
}

/// 按天汇总一份回测的交易。
fn days_of(report: &Report, tz: &TimeZone) -> Vec<(String, backtest::Metrics)> {
    let mut days: Vec<(String, Vec<backtest::Trade>)> = Vec::new();
    for trade in &report.trades {
        let day = util::day_of(trade.round_start, tz);
        match days.last_mut() {
            Some((last, trades)) if *last == day => trades.push(trade.clone()),
            _ => days.push((day, vec![trade.clone()])),
        }
    }
    days.into_iter().map(|(day, trades)| (day, backtest::metrics_of(&trades))).collect()
}

fn days_json(report: &Report, tz: &TimeZone) -> serde_json::Value {
    days_of(report, tz)
        .iter()
        .map(|(day, metrics)| {
            json!({"day": day, "entries": metrics.entries, "wins": metrics.wins, "cost": metrics.cost, "pnl": metrics.pnl, "roi": metrics.roi()})
        })
        .collect()
}

fn print_report(report: &Report, tz: &TimeZone, list_trades: bool) {
    let metrics = report.metrics();
    println!("策略: {}", report.strategy.describe());
    println!(
        "数据: {} 轮有录制; 其中 {} 轮没出现信号, {} 轮有信号但没成交, {} 轮还没结算算不了",
        report.rounds, report.no_signal, report.unfilled, report.unresolved
    );
    if metrics.entries == 0 {
        println!("\n一笔都没成交。可以放宽价格区间或进场窗口再试。");
        return;
    }
    println!();
    println!("进场 {} 次, 赚钱 {} 次(胜率 {:.1}%)", metrics.entries, metrics.wins, metrics.win_rate().unwrap_or(0.0) * 100.0);
    println!(
        "投入 {:.2}  盈亏 {}  收益率 {}  手续费 {:.2}",
        metrics.cost,
        money(metrics.pnl),
        opt(metrics.roi(), percent),
        metrics.fees
    );
    println!(
        "平均买入价 {:.3}  单笔平均 {}{}",
        metrics.avg_price,
        money(metrics.mean),
        metrics.std_err.map(|err| format!(" ± {err:.2}(标准误)")).unwrap_or_default()
    );
    println!("最大回撤 {:.2}  最好 {}  最差 {}", metrics.max_drawdown, money(metrics.best), money(metrics.worst));
    println!("按时间对半分: 前半段 {}  后半段 {}", money(metrics.first_half), money(metrics.second_half));
    let days = days_of(report, tz);
    if days.len() > 1 {
        println!();
        let rows: Vec<Vec<String>> = days
            .iter()
            .map(|(day, metrics)| {
                vec![
                    day.clone(),
                    metrics.entries.to_string(),
                    opt(metrics.win_rate(), |rate| format!("{:.0}%", rate * 100.0)),
                    format!("{:.2}", metrics.cost),
                    money(metrics.pnl),
                    opt(metrics.roi(), percent),
                ]
            })
            .collect();
        print!("{}", render_table(&["日期", "次数", "胜率", "投入", "盈亏", "收益率"], &rows, &[1, 2, 3, 4, 5]));
    }
    if list_trades {
        println!();
        let rows: Vec<Vec<String>> = report
            .trades
            .iter()
            .map(|trade| {
                vec![
                    format_time(trade.round_start * 1000, tz, "%m-%d %H:%M"),
                    trade.side.label().to_string(),
                    format_time(trade.entry_ms, tz, "%H:%M:%S"),
                    format!("{:.3}", trade.entry_price),
                    format!("{:.2}", trade.cost),
                    format!("{:.2}", trade.shares),
                    match trade.exit_price {
                        // 买盘不够厚、只卖掉一部分的, 标出来(剩下的是拿到结算的)
                        Some(price) if trade.sold < trade.shares - 1e-9 => {
                            format!("{} {:.3}(只卖出 {:.2} 份)", trade.exit.label(), price, trade.sold)
                        }
                        Some(price) => format!("{} {:.3}", trade.exit.label(), price),
                        None => trade.exit.label().to_string(),
                    },
                    opt(trade.result, |result| result.label().to_string()),
                    money(trade.pnl),
                ]
            })
            .collect();
        print!("{}", render_table(&["轮次", "方向", "成交时刻", "均价", "投入", "份数", "出场", "结果", "盈亏"], &rows, &[3, 4, 5, 8]));
    }
    if metrics.entries < 30 {
        println!("\n注意: 只有 {} 笔交易, 结果很可能只是运气。多录几天再看。", metrics.entries);
    }
}

fn write_trades_csv(path: &std::path::Path, report: &Report, tz: &TimeZone) -> Outcome<()> {
    // sold_shares(中途卖掉的份数)是后来加的, 放在最后一列: 按位置读前面各列的不受影响
    let mut out =
        String::from("round_start,round_time,side,decided_ms,entry_ms,entry_price,cost,shares,fee,exit,exit_ms,exit_price,back,pnl,result,sold_shares\n");
    for trade in &report.trades {
        out.push_str(&format!(
            "{},{},{},{},{},{:.6},{:.6},{:.6},{:.6},{},{},{},{:.6},{:.6},{},{:.6}\n",
            trade.round_start,
            format_time(trade.round_start * 1000, tz, "%Y-%m-%d %H:%M"),
            trade.side.label(),
            trade.decided_ms,
            trade.entry_ms,
            trade.entry_price,
            trade.cost,
            trade.shares,
            trade.fee,
            trade.exit.code(),
            trade.exit_ms.map(|ms| ms.to_string()).unwrap_or_default(),
            trade.exit_price.map(|price| format!("{price:.6}")).unwrap_or_default(),
            trade.back,
            trade.pnl,
            trade.result.map(|result| result.code()).unwrap_or_default(),
            trade.sold,
        ));
    }
    std::fs::write(path, out).map_err(|err| Failure(format!("写不了 {}: {err}", path.display())))
}

fn run_export(common: &Common, args: &ExportArgs) -> Outcome<()> {
    let tz = common.tz()?;
    let store = common.open_existing_store()?;
    let jsonl = match args.format.trim().to_ascii_lowercase().as_str() {
        "csv" => false,
        "jsonl" | "ndjson" => true,
        other => return Err(Failure(format!("--format 不认识 {other:?}: 可以是 csv 或 jsonl"))),
    };
    let depth = args.depth.unwrap_or(if jsonl { usize::MAX } else { 5 });
    if depth == 0 || (!jsonl && depth > 50) {
        return Err(Failure("--depth 要在 1 到 50 之间(jsonl 可以更大)".into()));
    }
    let replays: Vec<StoredRound> = match &args.round {
        Some(text) => vec![find_round(&store, common.series(), text, &tz)?],
        None => {
            let (from, to) = args.window.range(&tz)?;
            store.rounds(common.series(), from, to)?
        }
    };
    let file = std::fs::File::create(&args.out).map_err(|err| Failure(format!("写不了 {}: {err}", args.out.display())))?;
    let mut out = std::io::BufWriter::new(file);
    if !jsonl {
        let mut header = String::from("round_start,recv_ms,update_ms,seconds,result");
        for side in ["bid", "ask"] {
            for level in 1..=depth {
                header.push_str(&format!(",{side}{level}_price,{side}{level}_size"));
            }
        }
        writeln!(out, "{header}")?;
    }
    let (mut rounds, mut frames) = (0u64, 0u64);
    for round in replays {
        let snaps = store.snapshots(round.market_id)?;
        if snaps.is_empty() {
            continue;
        }
        rounds += 1;
        let scale = round.scale();
        let result = round.result.map(|result| result.code()).unwrap_or("");
        for snap in &snaps {
            frames += 1;
            let seconds = (snap.recv_ms - round.start * 1000) as f64 / 1000.0;
            let bids: Vec<_> = snap.book.bids.iter().rev().take(depth).collect();
            let asks: Vec<_> = snap.book.asks.iter().take(depth).collect();
            if jsonl {
                let level = |level: &&crate::book::Level| json!([level.tick as f64 / scale as f64, level.shares()]);
                writeln!(
                    out,
                    "{}",
                    json!({
                        "round": round.start,
                        "recvMs": snap.recv_ms,
                        "updateMs": snap.upd_ms,
                        "seconds": seconds,
                        "result": round.result.map(|result| result.code()),
                        "bids": bids.iter().map(level).collect::<Vec<_>>(),
                        "asks": asks.iter().map(level).collect::<Vec<_>>(),
                    })
                )?;
            } else {
                let mut line = format!("{},{},{},{:.3},{}", round.start, snap.recv_ms, snap.upd_ms, seconds, result);
                for side in [&bids, &asks] {
                    for index in 0..depth {
                        match side.get(index) {
                            Some(level) => line.push_str(&format!(",{},{}", level.tick as f64 / scale as f64, level.shares())),
                            None => line.push_str(",,"),
                        }
                    }
                }
                writeln!(out, "{line}")?;
            }
        }
    }
    out.flush()?;
    println!("导出了 {rounds} 轮、{frames} 帧到 {}", args.out.display());
    Ok(())
}

/// 进程内调用只读命令没成的两种情形。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonError {
    /// 命令行上会显示成"错误: ..."的那句话
    Failed(String),
    /// 给了期限, 没在期限内算完
    TimedOut,
}

/// 只读命令(status / rounds / show / analyze / backtest)加 `--json` 时输出的那份 JSON, 不打印, 直接返回。
///
/// 网页看板在自己的进程里调这个。`deadline`: 费时的分析最晚算到什么时候。
pub fn json_value(common: &Common, command: &BookCommand, deadline: Option<Instant>) -> Result<Value, JsonError> {
    let done = match command {
        BookCommand::Status(_) => status_value(common),
        BookCommand::Rounds(args) => rounds_value(common, args),
        BookCommand::Show(args) => show_value(common, args),
        BookCommand::Analyze(args) => analyze_value(common, args, deadline),
        BookCommand::Backtest(args) => backtest_of(common, args, deadline).map(|tested| tested.json(common, args)),
        BookCommand::Record(_) | BookCommand::Export(_) => Err(Failure("这个命令没有 JSON 结果".into())),
    };
    done.map_err(|Failure(message)| if message == TIMED_OUT { JsonError::TimedOut } else { JsonError::Failed(message) })
}

pub fn run(common: &Common, command: &BookCommand) -> ExitCode {
    let fine = |()| ExitCode::SUCCESS;
    let done = match command {
        BookCommand::Record(args) => run_record(common, args),
        BookCommand::Status(args) => run_status(common, args).map(fine),
        BookCommand::Rounds(args) => run_rounds(common, args).map(fine),
        BookCommand::Show(args) => run_show(common, args).map(fine),
        BookCommand::Analyze(args) => run_analyze(common, args).map(fine),
        BookCommand::Backtest(args) => run_backtest(common, args).map(fine),
        BookCommand::Export(args) => run_export(common, args).map(fine),
    };
    match done {
        Ok(code) => code,
        Err(Failure(message)) => {
            eprintln!("错误: {message}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
#[path = "bookcli_tests.rs"]
pub mod tests;
