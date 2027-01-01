//! `predict book` 各个只读命令的测试: 照存盘格式写一小份样本数据, 再把命令走一遍。
//!
//! 这里查的是加 `--json` 时的结果(在进程里直接拿到)。文字输出要把真的程序跑起来才看得到, 在 `tests/book_cli.rs` 里;
//! 它读的是仓库里存着的同一份样本(`tests/data/predict_book.sqlite3`), 那个文件就是下面的 [`write_sample`] 写出来的。

use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::api::{RoundInfo, RoundResult};
use crate::book::encode_frame;
use crate::cli;
use crate::store::tests::{book, TempDir};

const SERIES: &str = "btc-updown-5m";
/// 北京时间 2026-12-03 11:30 开始的那一轮。
pub const FIRST: i64 = 1_796_227_200 + 11 * 3600 + 1800;
/// 仓库里存着的那份样本(给跑真程序的测试用)。
const SAMPLE_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/predict_book.sqlite3");

/// 写一份样本数据, 三轮:
///
/// 1. 结果 Up。开盘前 60 秒起每 5 秒一帧; 开盘后每秒一帧, 第 200 ~ 204 秒没录到(缺口);
///    第 100 ~ 189 秒录到的帧, 来源时间都停在第 99 秒(接口一直给旧盘口): 按默认的界限(10 秒), 第 110 秒起的 80 帧算过时。
///    盘口厚: Up 买一 0.70、卖一 0.72, 每档 1000 份。
/// 2. 结果 Down。卖盘一样, 买盘很薄: 0.70 只有 30 份、0.69 只有 20 份 —— 中途卖出的话只卖得掉 50 份。
/// 3. 还没有结果。
pub fn write_sample(path: &Path) {
    let store = Store::open(path).unwrap();
    let thick = book(&[(69, 100_000), (70, 100_000)], &[(72, 100_000), (73, 100_000)]);
    let thin = book(&[(69, 2_000), (70, 3_000)], &[(72, 100_000), (73, 100_000)]);
    let rounds = [(FIRST, Some(RoundResult::Up), &thick), (FIRST + 300, Some(RoundResult::Down), &thin), (FIRST + 600, None, &thick)];
    for (index, (start, result, levels)) in rounds.into_iter().enumerate() {
        let market = 9001 + index as i64;
        let info = RoundInfo {
            slug: format!("{SERIES}-{start}"),
            start,
            end: start + 300,
            market_id: market,
            title: "样本".into(),
            precision: 2,
            fee_bps: Some(200),
            status: if result.is_some() { "RESOLVED" } else { "REGISTERED" }.into(),
            trading_status: if result.is_some() { "CLOSED" } else { "OPEN" }.into(),
            start_price: Some(56000.0),
            end_price: result.map(|_| 56010.0),
            result,
        };
        store.save_round(SERIES, &info).unwrap();
        let data = encode_frame(None, levels);
        let first = index == 0;
        let lead = if first { (-60..0).step_by(5).collect::<Vec<i64>>() } else { Vec::new() };
        for second in lead.into_iter().chain(0..=300) {
            if first && (200..=204).contains(&second) {
                continue;
            }
            let recv_ms = (start + second) * 1000 + 150;
            let upd_ms = if first && (100..=189).contains(&second) { (start + 99) * 1000 } else { recv_ms - 150 };
            store.add_frame(market, recv_ms, upd_ms, &data).unwrap();
        }
        store.finish_round(SERIES, start).unwrap();
    }
}

fn common(dir: &Path) -> Common {
    Common {
        series: Some(SERIES.into()),
        cache_dir: Some(dir.as_os_str().to_os_string()),
        tz: "UTC+08:00".into(),
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    }
}

#[test]
fn day_counts_and_a_blank_base_url() {
    let tz = util::parse_tz("UTC+08:00").unwrap();
    let days = Between { since: None, until: None };
    assert_eq!(date_window(days, "2026-12-03", 0, &tz).unwrap_err().0, "--days 至少是 1");
    assert_eq!(date_window(days, "2026-12-03", 3661, &tz).unwrap_err().0, "--days 最多是 3660(十年)"); // 以前也说"至少是 1"
    assert!(date_window(days, "2026-12-03", 3660, &tz).is_ok());
    // 直接给起止时间的不看日期和天数
    assert_eq!(date_window(Between { since: Some(100), until: Some(160) }, "不是日期", 0, &tz).ok(), Some((100, 160)));
    assert_eq!(date_window(Between { since: Some(160), until: Some(160) }, "2026-12-03", 1, &tz).unwrap_err().0, "--until 要比 --since 晚");
    // --base-url 给了个空的: 和没给一样; 没有 API Key 时照样说要 Key, 不会拿空地址去连
    let dir = TempDir::new("book-blank-url");
    let mut common = common(&dir.0);
    for blank in ["", "  "] {
        common.base_url = Some(blank.into());
        let refused = common.client().err().map(|failure| failure.0).unwrap_or_default();
        assert!(refused.starts_with("没有 API Key"), "{blank:?}: {refused}");
    }
    common.base_url = Some("http://127.0.0.1:9/v1".into()); // 自己给了地址(比如测试用的服务): 不要求 Key
    assert!(common.client().is_ok());
    // pnl、rank、web 用的那一份也一样: 留空的不算, 前后的空白去掉
    for blank in ["", "  "] {
        common.base_url = Some(blank.into());
        assert_eq!(common.base_url(), api::MAINNET_URL, "{blank:?}");
        common.testnet = true;
        assert_eq!(common.base_url(), api::TESTNET_URL, "{blank:?}");
        common.testnet = false;
    }
    common.base_url = Some(" http://127.0.0.1:9/v1 ".into());
    assert_eq!(common.base_url(), "http://127.0.0.1:9/v1");
}

/// 一个放着样本数据的临时目录。
fn sample(name: &str) -> (TempDir, Common) {
    let dir = TempDir::new(name);
    let common = common(&dir.0);
    write_sample(&common.db_path());
    (dir, common)
}

/// `predict book <command> <options…> --json` 的结果; 没成的话是命令行上会显示的那句话。
fn value(common: &Common, command: &str, options: &[&str]) -> Result<Value, String> {
    let options: Vec<String> = options.iter().map(|option| option.to_string()).collect();
    let parsed = cli::parse_book(command, &options)?;
    json_value(common, &parsed, None).map_err(|err| match err {
        JsonError::Failed(message) => message,
        JsonError::TimedOut => "超时".into(),
    })
}

fn close(left: &Value, right: f64) -> bool {
    left.as_f64().is_some_and(|left| (left - right).abs() < 1e-6)
}

const DAY: [&str; 2] = ["--date", "2026-12-03"];

#[test]
fn settings_given_in_seconds_and_days() {
    let lag = |seconds: f64| lag_ms(seconds).map_err(|Failure(message)| message);
    assert_eq!(lag(0.0), Ok(0), "0 是不检查");
    assert_eq!((lag(10.0), lag(0.5), lag(3600.0)), (Ok(10_000), Ok(500), Ok(3_600_000)));
    assert_eq!(analyze::DEFAULT_MAX_LAG_MS, 10_000);
    for wrong in [0.2, -1.0, 3600.5, f64::NAN, f64::INFINITY] {
        let message = lag(wrong).unwrap_err();
        assert!(message.contains("--max-lag") && message.contains("写 0"), "{wrong}: {message}");
    }
    assert_eq!((keep_days("30"), keep_days(" 30 "), keep_days("0")), (Ok(30), Ok(30), Ok(0)));
    for wrong in ["", "abc", "-1", "1.5", "30天"] {
        let message = keep_days(wrong).unwrap_err();
        assert!(message.contains("保留天数") && message.contains(KEEP_DAYS_ENV), "{wrong}: {message}");
    }
    assert_eq!(stale_note(0), None);
    let note = stale_note(80).unwrap();
    assert!(note.contains("有 80 帧") && note.contains("--max-lag"), "{note}");
}

#[test]
fn frames_with_an_old_source_time_are_counted_by_every_command() {
    let (_dir, common) = sample("stale");
    let round = FIRST.to_string();
    // 回放: 默认的界限是 10 秒; 可以改, 写 0 是不检查
    let shown = |extra: &[&str]| value(&common, "show", &[&["--round", &round], extra].concat()).unwrap();
    assert_eq!(shown(&[])["staleFrames"], json!(80));
    assert_eq!(shown(&["--max-lag", "30"])["staleFrames"], json!(60));
    assert_eq!(shown(&["--max-lag", "0"])["staleFrames"], json!(0));
    // 过时的那些帧当作没录到: 第 150 秒查不到订单簿; 不检查的时候查得到
    let missing = value(&common, "show", &["--round", &round, "--at", "150"]).unwrap_err();
    assert!(missing.contains("第 150 秒没有录到订单簿"), "{missing}");
    assert_eq!(shown(&["--at", "150", "--max-lag", "0"])["ladder"]["bids"][0], json!([0.7, 1000.0]));
    assert_eq!(shown(&["--at", "105"])["ladder"]["bids"][0], json!([0.7, 1000.0]), "差得不多的照常用");
    // 别的轮次没有过时的帧
    let other = (FIRST + 300).to_string();
    assert_eq!(value(&common, "show", &["--round", &other]).unwrap()["staleFrames"], json!(0));

    // 定价统计
    let analysed = |extra: &[&str]| value(&common, "analyze", &[&DAY[..], extra].concat()).unwrap();
    assert_eq!((&analysed(&[])["rounds"], &analysed(&[])["staleFrames"]), (&json!(3), &json!(80)));
    assert_eq!(analysed(&["--max-lag", "30"])["staleFrames"], json!(60));
    assert_eq!(analysed(&["--max-lag", "0"])["staleFrames"], json!(0));
    // 收盘前 150 秒这个时刻, 第一轮的盘口是过时的: 这个时刻的样本只剩另外两轮里已经结算的那一轮(两个方向各一个)
    let cells = |body: &Value| body["calibration"][0]["cells"].as_array().unwrap().iter().map(|cell| cell["n"].as_u64().unwrap()).sum::<u64>();
    assert_eq!(cells(&analysed(&["--at", "150", "--buckets", "5"])), 2);
    assert_eq!(cells(&analysed(&["--at", "150", "--buckets", "5", "--max-lag", "0"])), 4);

    // 回测: 单个策略和批量比较都报
    let tested = |extra: &[&str]| value(&common, "backtest", &[&DAY[..], &["--side", "up", "--from", "60", "--to", "5"], extra].concat()).unwrap();
    assert_eq!((&tested(&[])["rounds"], &tested(&[])["staleFrames"]), (&json!(3), &json!(80)));
    assert_eq!(tested(&["--max-lag", "0"])["staleFrames"], json!(0));
    let grid = value(&common, "backtest", &[&DAY[..], &["--side", "up,down", "--from", "60", "--to", "5"]].concat()).unwrap();
    assert_eq!((&grid["combinations"], &grid["staleFrames"]), (&json!(2), &json!(80)));
    // 进场窗口落在过时的那一段里(收盘前 180 ~ 120 秒 = 开盘后第 120 ~ 180 秒): 第一轮没有盘口可看, 不进场
    let inside = |extra: &[&str]| {
        let body = value(&common, "backtest", &[&DAY[..], &["--side", "up", "--from", "180", "--to", "120"], extra].concat()).unwrap();
        body["trades"].as_array().unwrap().iter().map(|trade| trade["round"].as_i64().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(inside(&[]), vec![FIRST + 300]);
    assert_eq!(inside(&["--max-lag", "0"]), vec![FIRST, FIRST + 300]);

    // 界限写得不对: 说清楚
    for command in ["show", "analyze", "backtest"] {
        let options: Vec<&str> = if command == "show" { vec!["--round", &round, "--max-lag", "0.2"] } else { vec!["--date", "2026-12-03", "--max-lag", "0.2"] };
        let message = value(&common, command, &options).unwrap_err();
        assert!(message.contains("--max-lag") && message.contains("写 0"), "{command}: {message}");
    }
}

#[test]
fn a_partly_filled_sell_is_reported_as_such() {
    let (dir, common) = sample("sold");
    // 收盘前 60 ~ 30 秒买 Up(100 USDT, 卖一 0.72), 收盘前 20 秒卖掉
    let rule = ["--side", "up", "--from", "60", "--to", "30", "--exit-at", "20"];
    let body = value(&common, "backtest", &[&DAY[..], &rule].concat()).unwrap();
    // 第三轮还没有结果, 但买到的在收盘前全卖掉了, 盈亏已经定了: 也算一笔
    assert_eq!((&body["rounds"], &body["entries"], &body["unresolved"]), (&json!(3), &json!(3), &json!(0)));
    let trades = body["trades"].as_array().unwrap();
    assert!(close(&trades[2]["sold"], 100.0 / 0.72 * (1.0 - 0.02 * 0.28 / 0.72)) && trades[2]["result"].is_null(), "{}", trades[2]);
    // 拿到结算的规则: 没有结果的那一轮算不了
    let held = value(&common, "backtest", &[&DAY[..], &["--side", "up", "--from", "60", "--to", "30"]].concat()).unwrap();
    assert_eq!((&held["entries"], &held["unresolved"]), (&json!(2), &json!(1)));
    assert!(held["trades"].as_array().unwrap().iter().all(|trade| close(&trade["sold"], 0.0) && trade["exit"] == "settle"), "{}", held["trades"]);
    let shares = 100.0 / 0.72 * (1.0 - 0.02 * 0.28 / 0.72);
    // 第一轮买盘厚: 全卖掉了
    assert!(close(&trades[0]["shares"], shares) && close(&trades[0]["sold"], shares), "{}", trades[0]);
    assert!(close(&trades[0]["back"], shares * 0.70 * (1.0 - 0.02 * 0.30 / 0.70)), "{}", trades[0]);
    // 第二轮买盘只有 50 份: 卖掉 50 份(30 份 0.70 + 20 份 0.69), 剩下的拿到结算; 这一轮是 Down, 剩下的归零
    assert!(close(&trades[1]["shares"], shares) && close(&trades[1]["sold"], 50.0), "{}", trades[1]);
    let back = 30.0 * 0.70 - 0.02 * 0.30 * 30.0 + 20.0 * 0.69 - 0.02 * 0.31 * 20.0;
    assert!(close(&trades[1]["back"], back) && close(&trades[1]["pnl"], back - 100.0), "{}", trades[1]);
    assert_eq!((&trades[1]["exit"], &trades[1]["result"]), (&json!("timed"), &json!("down")));

    // 每笔交易的 CSV: 最后一列是实际卖掉的份数
    let file = dir.0.join("trades.csv");
    let options: Vec<String> = DAY.iter().chain(&rule).map(|option| option.to_string()).chain(["--csv".to_string(), file.to_string_lossy().into_owned()]).collect();
    assert_eq!(run(&common, &cli::parse_book("backtest", &options).unwrap()), ExitCode::SUCCESS);
    let text = std::fs::read_to_string(&file).unwrap();
    let rows: Vec<Vec<&str>> = text.lines().map(|line| line.split(',').collect()).collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][..8], ["round_start", "round_time", "side", "decided_ms", "entry_ms", "entry_price", "cost", "shares"]);
    assert_eq!((rows[0][15], rows[0].len()), ("sold_shares", 16), "新加的列在最后, 前面各列的位置不变");
    assert_eq!((rows[1][7], rows[1][15]), (format!("{shares:.6}").as_str(), format!("{shares:.6}").as_str()));
    assert_eq!((rows[2][7], rows[2][15]), (format!("{shares:.6}").as_str(), "50.000000"));
}

/// 仓库里存着的那份样本和现在写出来的是一回事: 读得出来(存盘格式没有悄悄变), 内容也一样。
/// 改了 [`write_sample`] 之后, 用 `cargo test -- --ignored rewrite_the_sample_file` 重新写一遍那个文件。
/// 在不在录看录制程序的锁: 拿着锁就是在录(帧再旧也是: 可能暂停了); 一放开马上就不算在录(以前看最近半分钟有没有新帧,
/// 刚停的半分钟里还说在录)。从来没录过(没有锁文件)的不算, 也不会因为查状态凭空建一个锁文件。
#[test]
fn recording_follows_the_recorder_lock() {
    let (_dir, common) = sample("book-status-lock");
    let lock_file = common.db_path().with_file_name(store::LOCK_FILE);
    assert_eq!(value(&common, "status", &[]).unwrap()["recording"], json!(false));
    assert!(!lock_file.exists(), "查状态不建锁文件");
    let held = RecorderLock::acquire(&common.db_path()).unwrap();
    assert_eq!(RecorderLock::held(&common.db_path()), Some(true));
    // 样本里的帧都是很久以前的: 照样算在录(拿着锁)
    assert_eq!(value(&common, "status", &[]).unwrap()["recording"], json!(true));
    drop(held);
    assert_eq!(RecorderLock::held(&common.db_path()), Some(false));
    assert_eq!(value(&common, "status", &[]).unwrap()["recording"], json!(false));
}

#[test]
fn the_status_mentions_rounds_without_a_result_and_the_disk() {
    let (_dir, common) = sample("book-status-extra");
    // 第三轮收盘很久了(样本是 2026-12-03 的)还没有结果
    let status = value(&common, "status", &[]).unwrap();
    assert_eq!((&status["unresolved"], &status["oldestUnresolved"]), (&json!(1), &json!(FIRST + 600)));
    // 磁盘: 读得出来(临时目录所在的盘), 数对得上
    let disk = status["disk"].as_object().expect("磁盘的情况读得出来");
    let number = |key: &str| disk[key].as_u64().unwrap();
    assert!(number("total") > 0 && number("free") <= number("total"));
    assert_eq!(number("room"), number("free") + number("spare"));
    assert!(disk["low"].is_boolean() && disk["full"].is_boolean());

    // 文字: 没有没结果的轮次就不说
    let tz = util::parse_tz("UTC+08:00").unwrap();
    let mut totals = store::Totals { unresolved: 2, oldest_unresolved: Some(FIRST), ..store::Totals::default() };
    assert_eq!(
        unresolved_line(&totals, &tz).unwrap(),
        "结算结果: 有 2 轮收盘很久了还没拿到(最早的是 2026-12-03 11:30 那一轮); 录制器开着的时候会慢慢补收盘 30 天以内的"
    );
    totals.unresolved = 0;
    assert_eq!(unresolved_line(&totals, &tz), None);
    assert_eq!(unresolved_line(&store::Totals::default(), &tz), None);
}

/// 录制器被杀掉时留下的、还没统计过帧数的轮次: 列轮次时现算一份(只是看, 不改库)。
/// 状态里"收盘很久了还没结果"的按秒算: 还没收盘的轮次不算。
#[test]
fn rounds_left_unfinished_are_counted_when_listed() {
    let (_dir, common) = sample("book-unfinished");
    let store = Store::open(&common.db_path()).unwrap();
    let killed = FIRST + 900;
    let later = util::now_ms() / 1000 + 3600; // 一个小时以后才开始的一轮
    for (start, market) in [(killed, 9004), (later, 9005)] {
        let info = RoundInfo {
            slug: format!("{SERIES}-{start}"),
            start,
            end: start + 300,
            market_id: market,
            title: "样本".into(),
            precision: 2,
            fee_bps: Some(200),
            status: "REGISTERED".into(),
            trading_status: "OPEN".into(),
            start_price: None,
            end_price: None,
            result: None,
        };
        store.save_round(SERIES, &info).unwrap();
    }
    let data = encode_frame(None, &book(&[(70, 1000)], &[(72, 1000)]));
    for second in [0, 1, 5] {
        store.add_frame(9004, (killed + second) * 1000 + 150, (killed + second) * 1000, &data).unwrap();
    }
    drop(store);

    let listed = value(&common, "rounds", &DAY).unwrap();
    let found = listed["rounds"].as_array().unwrap().iter().find(|round| round["start"] == json!(killed)).cloned().expect("列出来了");
    assert_eq!(found["frames"], json!(3));
    assert_eq!(Store::open(&common.db_path()).unwrap().round(SERIES, killed).unwrap().unwrap().frames, None, "库没有改");

    let status = value(&common, "status", &[]).unwrap();
    assert_eq!((&status["unresolved"], &status["oldestUnresolved"]), (&json!(2), &json!(FIRST + 600)));
}

#[test]
fn the_disk_is_described_with_a_warning_only_when_space_is_short() {
    const MB: u64 = 1024 * 1024;
    let space = |free: u64, spare: u64| Space { total: 5120 * MB, free: free * MB, spare: spare * MB };
    assert_eq!(disk_lines(&space(3000, 0)), ["磁盘: 一共 5.00 GB, 还剩 2.93 GB"]);
    // 文件里空着的不到 1 MB 不提
    assert_eq!(disk_lines(&Space { spare: MB - 1, ..space(3000, 0) }), ["磁盘: 一共 5.00 GB, 还剩 2.93 GB"]);
    assert_eq!(
        disk_lines(&space(3000, 120)),
        ["磁盘: 一共 5.00 GB, 还剩 2.93 GB; 数据文件里另有 120.0 MB 是清理旧数据空出来的, 新的订单簿先用这部分"]
    );
    // 紧张: 提醒怎么办
    assert_eq!(
        disk_lines(&space(300, 0))[1],
        "[注意] 磁盘快满了: 订单簿还能写 300.0 MB。可以用 --keep-days(或环境变量 PREDICT_BOOK_KEEP_DAYS)只保留最近几天的订单簿, 或者换一块大一点的盘"
    );
    // 见底: 说清楚录制器这时候在做什么
    let full = disk_lines(&space(30, 10));
    assert_eq!(full.len(), 2);
    assert_eq!(
        full[1],
        "[注意] 能写的空间只剩 40.0 MB 了: 这时候录制器不存新的订单簿(每一轮的结算结果照常记), 腾出空间以后自动接着存"
    );
    // 盘满了, 但文件里腾出来的地方够用: 不提醒
    assert_eq!(disk_lines(&space(30, 3000)).len(), 1);
}

#[test]
fn the_sample_file_in_the_repository_is_current() {
    let (dir, common) = sample("current");
    let fresh = Store::open(&common.db_path()).unwrap();
    // 抄一份再打开: 打开会在旁边留下日志文件, 不要动仓库里的那一份
    let copy = dir.0.join("kept.sqlite3");
    std::fs::copy(SAMPLE_FILE, &copy).expect("tests/data/predict_book.sqlite3 不见了");
    let kept = Store::open(&copy).unwrap();
    let rounds = |store: &Store| store.rounds(SERIES, 0, i64::MAX).unwrap();
    assert_eq!(format!("{:?}", rounds(&kept)), format!("{:?}", rounds(&fresh)));
    assert_eq!(rounds(&kept).len(), 3);
    for round in rounds(&fresh) {
        assert_eq!(kept.snapshots(round.market_id).unwrap(), fresh.snapshots(round.market_id).unwrap(), "{}", round.start);
    }
}

#[test]
#[ignore = "只在改了样本数据之后手动跑: 重新写 tests/data/predict_book.sqlite3"]
fn rewrite_the_sample_file() {
    let path = Path::new(SAMPLE_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{SAMPLE_FILE}{suffix}"));
    }
    write_sample(path);
}
