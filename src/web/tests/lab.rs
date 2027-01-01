//! 策略实验室(订单簿录制与策略分析)的测试: 页面的请求怎么变成 `predict book` 的选项、出错时怎么说、
//! 后台录制怎么被看着, 以及读一份照存盘格式写出来的数据走一遍页面会发的请求。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::site::each;
use super::support::*;
use crate::api::{RoundInfo, RoundResult};
use crate::book::encode_frame;
use crate::bookcli::RecordEnd;
use crate::cli::{self, Common};
use crate::store::tests::book;
use crate::store::{RecorderLock, Store};
use crate::web::app::{App, Parts};
use crate::web::assets::Assets;
use crate::web::http::{split_target, Exchange, Gate, Request, Site};
use crate::web::lab::{book_request, BookRequest, Lab, Session, BOOK_JOBS, BOOK_MAX_DAYS, BOOK_MAX_GRID};
use crate::web::routes::respond;
use crate::web::remarks::Remarks;
use crate::web::watch::Watchlist;
use crate::web::{gunzip, Fail};

/// 录制和分析用的那几个公共选项: 数据放在测试自己的临时目录里。
fn common(bench: &Bench) -> Common {
    Common {
        series: Some(SERIES.into()),
        cache_dir: Some(bench.dir.0.clone().into_os_string()),
        tz: "UTC+08:00".into(),
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    }
}

/// 一个不联网的看板, 带着给定的实验室。
fn site(bench: &Bench, lab: Arc<Lab>) -> Site {
    let app = App::new(Parts {
        engine: bench.engine(),
        watchlist: Watchlist::open(None).unwrap(),
        remarks: Remarks::open(None).unwrap(),
        api: None,
        rebate_rate: rate(),
        workers: 2,
        auto_days: -1,
        keep_days: 0,
        assets: Assets::Embedded,
        log: Lines::default().log(),
        api_check: false,
        poster: None,
        lab,
        more: Vec::new(),
        telegram: None,
        tg_poster: None,
    });
    Site::new(Arc::new(app), Gate::open(), false)
}

/// 不经过网络, 直接把一个 GET 请求交给路由, 返回(状态码, 应答的 JSON)。
fn ask(site: &Site, target: &str) -> (u16, Value) {
    let request = Request::new("GET", target, &[("host", "board.test")]);
    let mut nothing = std::io::empty();
    let mut exchange = Exchange::new(&request, &mut nothing);
    let reply = respond(site, &mut exchange).expect("应当有应答");
    let body = if reply.gzipped { gunzip(reply.body.bytes()).unwrap() } else { reply.body.bytes().to_vec() };
    (reply.status, serde_json::from_slice(&body).unwrap_or_else(|_| panic!("应答不是 JSON: {target}")))
}

fn ok(site: &Site, target: &str) -> Value {
    let (status, data) = ask(site, target);
    assert_eq!(status, 200, "{target}: {data}");
    data
}

/// 被拒绝的请求: 返回说明原因的那句话。
fn refused(site: &Site, target: &str) -> String {
    let (status, data) = ask(site, target);
    assert_eq!(status, 400, "{target}: {data}");
    data["error"].as_str().unwrap_or_else(|| panic!("{target}: 没有说明原因")).to_string()
}

/// 滚动近几个小时的起止时间: 现在是 12 月 3 日中午。
fn last_hours(hours: i64) -> Result<(i64, i64), Fail> {
    Ok((MIDNIGHT + 12 * 3600 - hours * 3600, MIDNIGHT + 12 * 3600))
}

/// 页面的请求 -> 命令和选项(今天是 12 月 3 日)。
fn request(target: &str) -> Result<BookRequest, Fail> {
    let (path, query) = split_target(target);
    book_request(path.strip_prefix("/api/").unwrap(), &query, day(), last_hours).map(|found| found.expect("应当是策略页面的接口"))
}

fn options(target: &str) -> Vec<String> {
    request(target).unwrap_or_else(|fail| panic!("{target}: {fail}")).options
}

/// 照录制的存盘格式写一小份数据。rounds: (开始时间, 结果, 买一档, 卖一档); 每轮每秒一帧, 每档两层、各 1000 份。
fn write_book(common: &Common, rounds: &[(i64, RoundResult, u16, u16)]) {
    let store = Store::open(&common.db_path()).unwrap();
    for (index, &(start, result, bid, ask)) in rounds.iter().enumerate() {
        let market = 9000 + index as i64;
        let info = RoundInfo {
            slug: slug_of(start),
            start,
            end: start + 300,
            market_id: market,
            title: "测试轮".into(),
            precision: 2,
            fee_bps: Some(200),
            status: "RESOLVED".into(),
            trading_status: "CLOSED".into(),
            start_price: Some(56000.0),
            end_price: Some(56010.0),
            result: Some(result),
        };
        store.save_round(SERIES, &info).unwrap();
        let data = encode_frame(None, &book(&[(bid - 1, 100_000), (bid, 100_000)], &[(ask, 100_000), (ask + 1, 100_000)]));
        for second in 0..=300 {
            store.add_frame(market, (start + second) * 1000 + 150, (start + second) * 1000, &data).unwrap();
        }
        store.finish_round(SERIES, start).unwrap();
    }
}

/// 北京时间 12 月 3 日 11:30 起的三轮: Up 一直报 0.70 / 0.72, 结果是 up、up、down。
fn three_rounds(common: &Common) -> [i64; 3] {
    let first = MIDNIGHT + 11 * 3600 + 1800;
    let starts = [first, first + 300, first + 600];
    write_book(common, &[(starts[0], RoundResult::Up, 70, 72), (starts[1], RoundResult::Up, 70, 72), (starts[2], RoundResult::Down, 70, 72)]);
    starts
}

fn close(left: &Value, right: f64) -> bool {
    left.as_f64().is_some_and(|left| (left - right).abs() < 1e-7)
}

// --------------------------------------------------------------------------- //
// 页面的请求 -> 命令的选项
// --------------------------------------------------------------------------- //
#[test]
fn page_requests_become_checked_arguments() {
    let bench = Bench::new("lab-arguments");
    let common = common(&bench);
    three_rounds(&common);
    let site = site(&bench, Arc::new(Lab::new(common, false, Lines::default().log())));
    assert_eq!(
        ok(&site, "/api/meta")["lab"],
        json!({"managed": false, "hasBook": true, "maxDays": BOOK_MAX_DAYS, "maxGrid": BOOK_MAX_GRID})
    );
    let status = ok(&site, "/api/recorder");
    let store = status["store"].as_object().unwrap();
    assert_eq!((&store["exists"], &store["rounds"]), (&json!(true), &json!(3)));
    assert!(!store.contains_key("path")); // 服务器上的路径不给页面
    assert_eq!(
        (&status["managed"], &status["running"], &status["error"]),
        (&json!(false), &json!(false), &Value::Null)
    );

    let listed = request("/api/recorded").unwrap();
    assert_eq!(listed, BookRequest { command: "rounds", options: vec!["--date=2026-12-03".into(), "--days=1".into()], heavy: false });
    assert_eq!(options("/api/recorded?date=2026-12-02&days=2"), ["--date=2026-12-02", "--days=2"]);

    let analysis = request("/api/calibration?days=7&at=120,60&buckets=5&budgets=100,500&stale=4").unwrap();
    assert_eq!((analysis.command, analysis.heavy), ("analyze", true));
    assert_eq!(analysis.options, ["--date=2026-12-03", "--days=7", "--at=120,60", "--buckets=5", "--budgets=100,500", "--max-stale=4"]);
    // 分几档: 和命令一样是 2 到 100(100 以前不让用)
    assert_eq!(options("/api/calibration?buckets=100")[2], "--buckets=100");
    assert_eq!(options("/api/calibration?buckets=2")[2], "--buckets=2");
    for wrong in ["1", "101", "500", "0", "-5", "abc"] {
        let refused = request(&format!("/api/calibration?buckets={wrong}"));
        assert!(matches!(&refused, Err(Fail::Bad(message)) if message == "参数 buckets 要在 2 到 100 之间"), "{wrong}: {refused:?}");
    }

    let test = request(
        "/api/backtest?side=Favorite,underdog&from=240,120&to=5&min=0.5&max=0.9,1&lookback=30&move=0.05\
         &tp=none,0.05&sl=0.1&exit=none&spread=0.02&stake=50&latency=0.25&sort=roi&top=10&entries=5",
    )
    .unwrap();
    assert_eq!((test.command, test.heavy), ("backtest", true));
    assert_eq!(test.options, [
        "--date=2026-12-03", "--days=1",
        "--side=favorite,underdog", "--from=240,120", "--to=5", "--min-price=0.5", "--max-price=0.9,1", "--lookback=30",
        "--min-move=0.05", "--take-profit=none,0.05", "--stop-loss=0.1", "--exit-at=none",
        "--max-spread=0.02", "--stake=50", "--latency=0.25", "--sort=roi", "--top=10", "--min-entries=5",
    ]);
    // 什么都不给: 用 predict book 自己的默认值
    assert_eq!(options("/api/backtest"), ["--date=2026-12-03", "--days=1"]);

    let replay = request("/api/replay?start=1796270400&at=-5").unwrap();
    assert_eq!(replay, BookRequest { command: "show", options: vec!["--round=1796270400".into(), "--at=-5".into()], heavy: false });
    assert_eq!(options("/api/replay?start=1796270400"), ["--round=1796270400"]);
    assert_eq!(book_request("meta", &split_target("/api/meta").1, day(), last_hours).unwrap(), None); // 别的接口不归这里管

    // 放行的选项, 命令行那一套解析都认
    for found in [listed, analysis, test, replay] {
        assert!(cli::parse_book(found.command, &found.options).is_ok(), "{found:?}");
    }
}

/// 近 24 小时(策略页选"近 24H"): 换成起止时间交给命令, 不看日期和天数; 已录的轮次、定价校准、回测都只用开始时间在这一段里的。
#[test]
fn the_last_24_hours_become_a_time_window() {
    let (noon, day_long) = (MIDNIGHT + 12 * 3600, 24 * 3600);
    let window = [format!("--since={}", noon - day_long), format!("--until={noon}")];
    let listed = request("/api/recorded?hours=24").unwrap();
    assert_eq!(listed, BookRequest { command: "rounds", options: window.to_vec(), heavy: false });
    assert_eq!(options("/api/recorded?hours=24&date=2026-12-01&days=7"), window, "给了小时数就不看日期");
    assert_eq!(options("/api/recorded?hours=1"), [format!("--since={}", noon - 3600), window[1].clone()]);
    let analysis = request("/api/calibration?hours=24&buckets=5").unwrap();
    assert_eq!(analysis.options, [window[0].as_str(), &window[1], "--buckets=5"]);
    // 回测自己的 from / to 是进场窗口(距收盘多少秒), 和这一段的起止是两回事
    let test = request("/api/backtest?hours=24&side=up&from=240,120&to=5").unwrap();
    assert_eq!(test.options, [window[0].as_str(), &window[1], "--side=up", "--from=240,120", "--to=5"]);
    for found in [listed, analysis, test] {
        assert!(cli::parse_book(found.command, &found.options).is_ok(), "{found:?}");
    }
    for wrong in ["0", "49", "-1", "x"] {
        let refused = request(&format!("/api/recorded?hours={wrong}"));
        assert!(matches!(&refused, Err(Fail::Bad(message)) if message == "hours 应当是 1 ~ 48 小时"), "{wrong}: {refused:?}");
    }
    // 起止要一起给, 而且止要比起晚
    for half in [&window[..1], &window[1..]] {
        assert!(cli::parse_book("rounds", half).is_err(), "{half:?}");
    }

    // 真的算一遍: 昨天中午前一轮、昨天中午那一轮、零点前后各一轮、今天中午(还没收盘)那一轮
    let bench = Bench::new("lab-hours");
    let common = common(&bench);
    let starts = [noon - day_long - 300, noon - day_long, MIDNIGHT - 300, MIDNIGHT, noon];
    write_book(&common, &starts.map(|start| (start, RoundResult::Up, 70, 72)));
    let site = site(&bench, Arc::new(Lab::new(common, false, Lines::default().log())));
    let recorded = |target: &str| each(&ok(&site, target)["rounds"], |round| round["start"].clone());
    assert_eq!(recorded("/api/recorded?hours=24"), json!(starts[1..4]));
    assert_eq!(recorded("/api/recorded"), json!(starts[3..]), "看今天的只有今天的");
    assert_eq!(ok(&site, "/api/calibration?hours=24")["resolved"], json!(3));
    assert_eq!(ok(&site, "/api/calibration?days=1")["resolved"], json!(2));
    let tested = ok(&site, "/api/backtest?hours=24&side=up");
    assert_eq!((&tested["from"], &tested["to"], &tested["rounds"]), (&json!(noon - day_long), &json!(noon), &json!(3)));
    let grid = ok(&site, "/api/backtest?hours=24&side=up,down");
    assert_eq!((&grid["from"], &grid["to"], &grid["rounds"]), (&json!(noon - day_long), &json!(noon), &json!(3)));
    // 时间往前走, 算的那一段跟着走
    bench.clock.advance(300.0);
    assert_eq!(recorded("/api/recorded?hours=24"), json!(starts[2..]));
}

#[test]
fn anything_unexpected_is_refused_before_the_program_runs() {
    let bench = Bench::new("lab-refused");
    let common = common(&bench);
    let site = site(&bench, Arc::new(Lab::new(common.clone(), false, Lines::default().log())));
    let many = vec!["60"; 30].join(",");
    let paths = [
        "/api/backtest?side=favorite%7Crm".to_string(),
        "/api/backtest?side=--help".into(),
        "/api/backtest?from=--version".into(),
        "/api/backtest?from=60&to=5%20--csv%3D/tmp/x".into(),
        "/api/backtest?stake=1e9".into(),
        "/api/backtest?stake=100,200".into(),
        "/api/backtest?tp=nope".into(),
        "/api/backtest?sort=name".into(),
        "/api/backtest?days=99".into(),
        "/api/backtest?days=two".into(),
        "/api/backtest?date=2026-13-40".into(),
        "/api/calibration?buckets=500".into(),
        format!("/api/calibration?at={many}"),
        "/api/calibration?budgets=-5".into(),
        "/api/replay".into(),
        "/api/replay?start=abc".into(),
        "/api/replay?start=12".into(),
        "/api/replay?start=1796270400&at=999999".into(),
        "/api/replay?start=1796270400&at=1.5".into(),
        "/api/recorded?days=0".into(),
    ];
    for path in &paths {
        assert!(matches!(request(path), Err(Fail::Bad(_))), "{path}");
        assert!(!refused(&site, path).is_empty(), "{path}");
    }

    // 批量比较的组数有上限; 追涨 / 抄底才用得上的两个参数, 只在选了它们时才算进组数
    let tens = (1..=10).map(|step| (step * 10).to_string()).collect::<Vec<_>>().join(",");
    let grid = format!("/api/backtest?from={tens}&to=1,2,3,4,5&lookback={tens}&move=0.01,0.02");
    assert!(refused(&site, &format!("{grid}&side=momentum")).contains("太多"));
    let allowed = request(&format!("{grid}&side=favorite")).unwrap();
    assert!(cli::parse_book(allowed.command, &allowed.options).is_ok());
    // 方向前后带空白、大小写不同, 命令那边照样认作追涨 / 抄底: 这里也要照样算, 不能靠这个绕过上限
    for (side, groups) in [
        ("%20momentum%20", "1000 组"),
        ("+reversal+", "1000 组"),
        ("%09Momentum%0A", "1000 组"),
        ("MOMENTUM", "1000 组"),
        ("up,Reversal%20", "2000 组"),
        ("%20favorite,momentum", "2000 组"),
    ] {
        assert!(refused(&site, &format!("{grid}&side={side}")).contains(groups), "{side}");
    }
    // 里面夹着空白的, 命令行那边认, 页面这边干脆不放行(不是"少算了然后放行")
    assert!(refused(&site, &format!("{grid}&side=favorite,%20reversal")).contains("写法不对"));
    // 候选值前后的空白也一样: 数的是交给命令的那个值
    assert!(refused(&site, &format!("/api/backtest?side=momentum&from=%20{tens}%20&to=1,2,3,4,5&lookback=%20{tens}&move=0.01,0.02%20")).contains("1000 组"));
    // 正好到上限的放行, 过了一点的不放行
    let dozen = (1..=12).map(|step| (step * 5).to_string()).collect::<Vec<_>>().join(",");
    let full = request(&format!("/api/backtest?side=%20reversal&from={tens}&to=1,2,3,4,5&lookback={dozen}")).unwrap();
    assert_eq!(BOOK_MAX_GRID, 600);
    assert!(full.options.contains(&"--side=reversal".to_string()) && cli::parse_book(full.command, &full.options).is_ok());
    let eleven = (1..=11).map(|step| (step * 10).to_string()).collect::<Vec<_>>().join(",");
    assert!(refused(&site, &format!("/api/backtest?from={eleven}&to=1,2,3,4,5&tp={eleven}")).contains("605 组"));
    assert!(refused(&site, &format!("/api/backtest?side=up,down&from={tens}&to=1,2,3,4,5&sl=none,{}", "0.1,0.2,0.3,0.4,0.5,0.6")).contains("700 组"));
    assert!(request(&format!("/api/backtest?side=up,down&from={tens}&to=1,2,3,4,5&sl=none,{}", "0.1,0.2,0.3,0.4,0.5")).is_ok());
    // 被拒绝的请求什么也没碰: 数据文件没有被建出来
    assert!(!common.db_path().exists());
}

#[test]
fn failures_of_the_program_are_explained() {
    let bench = Bench::new("lab-failures");
    let common = common(&bench);
    let quick = |pace: f64| {
        let mut lab = Lab::new(common.clone(), false, Lines::default().log());
        lab.pace = pace;
        Arc::new(lab)
    };
    // 还没有录过: 命令行上的那句话去掉"错误: "给页面
    let empty = site(&bench, quick(1.0));
    assert!(refused(&empty, "/api/calibration").starts_with("还没有录制数据"));
    assert!(refused(&empty, "/api/recorded").starts_with("还没有录制数据"));
    assert!(refused(&empty, "/api/replay?start=1796270400").starts_with("还没有录制数据"));

    // 限定的时间里没算完(这里把时限调成 0)
    let starts = three_rounds(&common);
    let hurried = site(&bench, quick(0.0));
    assert!(refused(&hurried, "/api/backtest").contains("没算完"));
    assert!(refused(&hurried, "/api/calibration").contains("没算完"));
    assert_eq!(ok(&hurried, &format!("/api/replay?start={}", starts[0]))["round"]["start"], json!(starts[0])); // 不费时的照常

    // 出了错也要把"同时只算几个"的名额还回去; 名额占满时排不上, 看状态不用排队
    let lab = quick(0.001);
    let busy = site(&bench, lab.clone());
    for _ in 0..BOOK_JOBS + 1 {
        ok(&busy, "/api/backtest?side=up");
        assert!(refused(&busy, "/api/backtest?date=2026-12-40").contains("日期"));
    }
    let held: Vec<_> = (0..BOOK_JOBS).map(|_| lab.slot().unwrap()).collect();
    assert!(refused(&busy, "/api/backtest?side=up").contains("没算完"));
    assert_eq!(ok(&busy, "/api/recorder")["error"], Value::Null);
    drop(held);
    ok(&busy, "/api/backtest?side=up");

    // 录制状态查不出来: 页面照样能打开, 原因写在里面
    std::fs::write(common.db_path(), "这不是一个数据库").unwrap();
    let broken = site(&bench, quick(1.0));
    let status = ok(&broken, "/api/recorder");
    assert_eq!(status["store"], Value::Null);
    assert!(status["error"].as_str().is_some_and(|reason| !reason.is_empty() && !reason.starts_with("错误")), "{status}");
}

#[test]
fn the_lab_is_built_in() {
    // 以前要另外编译一个 predict-book 程序, 找不到它时页面要说明怎么办; 现在录制和分析都在这个程序里
    let bench = Bench::new("lab-built-in");
    let common = common(&bench);
    let lab = Arc::new(Lab::new(common.clone(), false, Lines::default().log()));
    let site = site(&bench, lab.clone());
    assert_eq!(site.app.meta()["lab"]["managed"], json!(false));
    let status = lab.status();
    assert_eq!((&status["managed"], &status["running"]), (&json!(false), &json!(false)));
    assert_eq!(status["store"], json!({"exists": false, "series": SERIES}));
    assert_eq!(status["error"], Value::Null);
    assert_eq!(lab.store_path(), common.db_path());
    lab.start(); // 没让它录: 什么也不启动
    assert_eq!(lab.status()["running"], json!(false));
    lab.stop();
}

// --------------------------------------------------------------------------- //
// 后台录制
// --------------------------------------------------------------------------- //
/// 假的录制每一次开始时照着做的事。
enum Step {
    /// 说一句话, 然后出错退出
    Fail(&'static str),
    /// 已经有别的程序在录
    Busy,
    /// 说一句话, 然后一直录到让它停为止
    Run(&'static str),
    /// 说一句话, 然后不理会"停下"
    Stubborn(&'static str),
}

#[derive(Default)]
struct Script {
    steps: Mutex<VecDeque<Step>>,
    started: AtomicUsize,
    /// 录制是被"停下"的信号叫停的
    closed: AtomicBool,
    /// 放不听话的那一次走
    release: AtomicBool,
}

impl Script {
    fn new(steps: Vec<Step>) -> Arc<Script> {
        Arc::new(Script { steps: Mutex::new(steps.into()), ..Script::default() })
    }

    fn session(self: &Arc<Script>) -> Session {
        let script = self.clone();
        Box::new(move |stop, log| {
            script.started.fetch_add(1, Ordering::SeqCst);
            let step = script.steps.lock().unwrap().pop_front().expect("录制被启动的次数比预想的多");
            let until = |flag: &AtomicBool| {
                while !flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            match step {
                Step::Fail(says) => {
                    log(says);
                    Err("boom".into())
                }
                Step::Busy => Ok(RecordEnd::Busy),
                Step::Run(says) => {
                    log(says);
                    until(&stop);
                    script.closed.store(true, Ordering::SeqCst);
                    Ok(RecordEnd::Stopped)
                }
                Step::Stubborn(says) => {
                    log(says);
                    until(&script.release);
                    Ok(RecordEnd::Stopped)
                }
            }
        })
    }
}

/// 由看板负责录的实验室: 录制换成照剧本演的, 各种等待按 `pace` 缩短。
fn recording_lab(bench: &Bench, script: &Arc<Script>, lines: &Lines, pace: f64) -> Arc<Lab> {
    let mut lab = Lab::with_session(common(bench), true, lines.log(), script.session());
    lab.pace = pace;
    Arc::new(lab)
}

fn log_of(status: &Value) -> Vec<String> {
    status["log"].as_array().unwrap().iter().map(|line| line.as_str().unwrap().to_string()).collect()
}

#[test]
fn the_recorder_is_started_watched_restarted_and_stopped() {
    let bench = Bench::new("lab-recorder");
    let script = Script::new(vec![Step::Fail("first try"), Step::Run("开始录制")]);
    let lines = Lines::default();
    let lab = recording_lab(&bench, &script, &lines, 0.001);
    lab.start();
    lab.start(); // 再叫一次也只有一个在看着
    wait_until("第二次录制开始", || lines.all().iter().any(|line| line.contains("开始录制")));
    assert_eq!(script.started.load(Ordering::SeqCst), 2, "{}", lines.joined()); // 第一次出错退出后重新开始了一次
    let status = lab.status();
    // 录制在同一个进程里: 出错退出相当于命令行上的退出码 1
    assert_eq!((&status["managed"], &status["running"], &status["exit"]), (&json!(true), &json!(true), &json!(1)));
    let log = log_of(&status);
    assert!(log[0].starts_with('[') && log[0].ends_with("] first try"), "{log:?}"); // 每行前面带着时间
    assert!(log.iter().any(|line| line.ends_with("] 开始录制")));
    assert!(log.iter().any(|line| line.contains("错误: boom")));
    assert!(log.iter().any(|line| line.contains("退出了(代码 1)")));
    assert!(lines.all().iter().any(|line| line.starts_with("[录制] [") && line.ends_with("] first try")));
    lab.stop();
    assert!(script.closed.load(Ordering::SeqCst)); // 是让它自己收尾的
    assert_eq!(script.started.load(Ordering::SeqCst), 2); // 看板自己退出时不再重新开始
    assert_eq!(lab.status()["running"], json!(false));
}

#[test]
fn the_dashboard_yields_to_another_recorder_and_takes_over_later() {
    let bench = Bench::new("lab-yield");
    let script = Script::new(vec![Step::Busy, Step::Busy, Step::Run("开始录制")]);
    let lines = Lines::default();
    let lab = recording_lab(&bench, &script, &lines, 0.0005);
    lab.start();
    wait_until("接手录制", || lines.all().iter().any(|line| line.contains("开始录制")));
    assert_eq!(script.started.load(Ordering::SeqCst), 3, "{}", lines.joined()); // 对方停了以后, 第三次接手成功
    let said = lines.all();
    assert_eq!(said.iter().filter(|line| line.contains("已经有另一个录制程序")).count(), 1, "{said:?}"); // 只说一次, 不刷屏
    assert!(!said.iter().any(|line| line.contains("退出了")), "{said:?}"); // "已经有人在录"不算出错
    let status = lab.status();
    assert_eq!((&status["running"], &status["exit"]), (&json!(true), &json!(RecordEnd::Busy.exit_code())));
    lab.stop();
    assert!(script.closed.load(Ordering::SeqCst));
}

#[test]
fn a_recorder_that_will_not_stop_is_not_waited_for_forever() {
    // 录制在同一个进程里, 没法像以前对子进程那样强行结束: 等一小会儿等不到就不等了, 不拖着看板退出
    let bench = Bench::new("lab-stubborn");
    let script = Script::new(vec![Step::Stubborn("hello")]);
    let lines = Lines::default();
    let lab = recording_lab(&bench, &script, &lines, 0.01);
    lab.start();
    wait_until("录制开始", || lines.all().iter().any(|line| line.ends_with("] hello")));
    let began = Instant::now();
    lab.stop();
    assert!(began.elapsed() < Duration::from_secs(5), "等了 {:?}", began.elapsed());
    assert!(!script.closed.load(Ordering::SeqCst));
    script.release.store(true, Ordering::SeqCst);
    wait_until("录制结束", || lab.status()["running"] == json!(false));
    assert_eq!(script.started.load(Ordering::SeqCst), 1); // 看板已经在退出: 不再重新开始
}

#[test]
fn a_second_recorder_on_the_same_data_is_refused() {
    let bench = Bench::new("lab-second");
    let mut common = common(&bench);
    three_rounds(&common);
    // 接口地址指向一个连不上的端口: 被拒绝应当发生在联网之前
    common.base_url = Some("http://127.0.0.1:9".into());
    // 另一个录制程序拿着锁(这里由测试自己拿着)
    let holder = RecorderLock::acquire(&common.db_path()).unwrap();
    let lines = Lines::default();
    let mut lab = Lab::new(common.clone(), true, lines.log());
    lab.pace = 0.001;
    let lab = Arc::new(lab);
    lab.start();
    wait_until("看板让着另一个录制程序", || lines.all().iter().any(|line| line.contains("已经有另一个录制程序")));
    lab.stop();
    wait_until("录制结束", || lab.status()["running"] == json!(false));
    let said = lines.all();
    assert!(said.iter().all(|line| line.contains("已经有另一个录制程序")), "{said:?}"); // 由看板启动的: 录制自己不出声, 看板来说明
    assert_eq!(lab.status()["exit"], json!(RecordEnd::Busy.exit_code()));
    drop(holder);
    let store = Store::open(&common.db_path()).unwrap();
    assert_eq!(store.totals(SERIES, crate::util::now_ms() / 1000).unwrap().frames, 903); // 被拒绝的那几次什么也没写
}

// --------------------------------------------------------------------------- //
// 读一份录下来的数据
// --------------------------------------------------------------------------- //
#[test]
fn recorded_books_are_read_analysed_and_backtested() {
    let bench = Bench::new("lab-recorded");
    let common = common(&bench);
    let starts = three_rounds(&common);
    let site = site(&bench, Arc::new(Lab::new(common, false, Lines::default().log())));

    let status = ok(&site, "/api/recorder");
    let store = status["store"].as_object().unwrap();
    assert_eq!(status["error"], Value::Null);
    assert_eq!(
        (&store["exists"], &store["rounds"], &store["resolved"], &store["frames"], &store["recording"]),
        (&json!(true), &json!(3), &json!(3), &json!(903), &json!(false))
    );
    assert!(!store.contains_key("path"));

    let rounds = ok(&site, "/api/recorded?date=2026-12-03")["rounds"].clone();
    let rounds = rounds.as_array().unwrap();
    assert_eq!(rounds.iter().map(|item| item["start"].as_i64().unwrap()).collect::<Vec<_>>(), starts);
    assert_eq!(rounds.iter().map(|item| item["result"].as_str().unwrap()).collect::<Vec<_>>(), ["up", "up", "down"]);
    assert_eq!(rounds[0]["time"], json!("2026-12-03 11:30"));
    assert_eq!(ok(&site, "/api/recorded?date=2026-12-02")["rounds"], json!([]));

    let analysis = ok(&site, "/api/calibration?date=2026-12-03&at=60&buckets=10");
    assert_eq!(
        (&analysis["rounds"], &analysis["resolved"], &analysis["up"], &analysis["down"]),
        (&json!(3), &json!(3), &json!(2), &json!(1))
    );
    let cells = &analysis["calibration"][0]["cells"];
    let (up, down) = (&cells[7], &cells[3]); // Down 的卖一价是 1 - 0.70 = 0.30
    assert_eq!((&up["n"], &up["wins"], &down["n"], &down["wins"]), (&json!(3), &json!(2.0), &json!(3), &json!(1.0)));
    assert!(close(&up["avgPrice"], 0.72));
    assert!(close(&analysis["liquidity"][0]["spread"], 0.02));

    // 买热门方: 三轮都以 0.72 买到 Up, 赢两轮。手续费 = 2% × min(0.72, 0.28) × 份数, 从到手的份数里扣
    let shares = 100.0 / 0.72 * (1.0 - 0.02 * 0.28 / 0.72);
    let back = ok(&site, "/api/backtest?date=2026-12-03&from=60&to=5&stake=100&latency=0.5");
    assert_eq!((&back["rounds"], &back["entries"], &back["wins"]), (&json!(3), &json!(3), &json!(2)));
    assert!((back["pnl"].as_f64().unwrap() - (2.0 * (shares - 100.0) - 100.0)).abs() < 0.05, "{}", back["pnl"]);
    let trades = back["trades"].as_array().unwrap();
    assert_eq!(trades.iter().map(|trade| trade["side"].as_str().unwrap()).collect::<Vec<_>>(), ["Up", "Up", "Up"]);
    assert_eq!(trades.iter().map(|trade| trade["round"].as_i64().unwrap()).collect::<Vec<_>>(), starts);
    assert_eq!(back["days"][0]["day"], json!("2026-12-03"));

    let grid = ok(&site, "/api/backtest?date=2026-12-03&side=favorite,underdog&from=120,60&to=5");
    let results = grid["results"].as_array().unwrap();
    assert_eq!((&grid["combinations"], results.len()), (&json!(4), 4));
    assert_eq!(results[0]["strategy"]["side"], json!("underdog")); // 0.30 买 Down, 三轮赢一轮, 是赚的
    assert!(results[0]["pnl"].as_f64().unwrap() > 0.0);
    assert!(results[3]["pnl"].as_f64().unwrap() < 0.0);

    let replay = ok(&site, &format!("/api/replay?start={}&at=150", starts[1]));
    assert_eq!(replay["round"]["start"], json!(starts[1]));
    assert_eq!(replay["ladder"], json!({"bids": [[0.7, 1000.0], [0.69, 1000.0]], "asks": [[0.72, 1000.0], [0.73, 1000.0]]}));
    let first = &replay["series"][0];
    assert_eq!((&first["t"], &first["bid"], &first["ask"]), (&json!(1), &json!(0.7), &json!(0.72)));
    assert!(refused(&site, "/api/replay?start=1796000100").contains("没有录到"));
    assert!(refused(&site, &format!("/api/replay?start={}&at=900", starts[1])).contains("没有录到"));
}
