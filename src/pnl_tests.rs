use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex};

use super::*;
use crate::client::{Http, HttpReply};

const ME: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const ME2: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
const OTHER: &str = "0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";

/// 对照数据: 每行一个场景, 输入和标准答案(由原先的 Python 版算出)都在里面。
fn cases(packed: &[u8]) -> Vec<Value> {
    let mut text = String::new();
    flate2::read::MultiGzDecoder::new(packed).read_to_string(&mut text).expect("对照数据解不开");
    text.lines().map(|line| serde_json::from_str(line).expect("对照数据不是 JSON")).collect()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|items| items.iter().map(|item| item.as_str().unwrap_or_default().to_string()).collect()).unwrap_or_default()
}

fn date(value: &Value) -> Option<Date> {
    value.as_str().map(|text| clock::parse_date(text).unwrap())
}

/// 把一串事件喂给账本, 再核对报表的每一种输出。
fn check_ledger_case(number: usize, case: &Value) {
    let zone = clock::resolve_zone(case["tz"].as_str().unwrap()).unwrap();
    let rebate: HashMap<String, i64> =
        case["rebate"].as_object().unwrap().iter().map(|(slug, bps)| (slug.clone(), bps.as_i64().unwrap())).collect();
    let mut ledger = Ledger::new(&strings(&case["addresses"]), &strings(&case["series"]), &rebate);
    let expect = &case["expect"];

    let mut returns = Vec::new();
    let mut error = Value::Null;
    for (position, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let trust = step["trust"].as_bool().unwrap_or(true);
        let done = match step["op"].as_str().unwrap() {
            "match" => ledger.add_match(&step["event"], trust).map(|legs| json!(legs)),
            "activity" => ledger.add_activity(step["owner"].as_str().unwrap(), &step["event"], trust).map(|added| json!(added)),
            _ => {
                ledger.update_market(&step["market"]);
                Ok(Value::Null)
            }
        };
        match done {
            Ok(value) => returns.push(value),
            Err(err) => {
                error = json!({"step": position, "message": err.to_string()});
                break;
            }
        }
    }
    assert_eq!(Value::Array(returns), expect["returns"], "场景 {number}: 每一步的返回值");
    assert_eq!(error, expect["error"], "场景 {number}: 报错");
    if !error.is_null() {
        return;
    }

    let mut report =
        build_report(case["label"].as_str().unwrap(), &ledger, &zone, date(&case["start"]), date(&case["end"]));
    report.notes = strings(&case["notes"]);
    let reports = [report];
    let report = &reports[0];
    assert_eq!(dumps(&report_to_dict(report, &zone, true), Json::PRETTY), expect["json"][0].as_str().unwrap(), "场景 {number}: JSON");
    assert_eq!(render_report(report, &zone, true), expect["text"][0].as_str().unwrap(), "场景 {number}: 带明细的文字报表");
    assert_eq!(render_report(report, &zone, false), expect["plain"][0].as_str().unwrap(), "场景 {number}: 文字报表");
    assert_eq!(daily_csv(&reports), expect["daily_csv"].as_str().unwrap(), "场景 {number}: 每日 CSV");
    assert_eq!(detail_csv(&reports, &zone), expect["detail_csv"].as_str().unwrap(), "场景 {number}: 明细 CSV");
    assert_eq!(json!(ledger.unsettled_market_ids()), expect["unsettled"], "场景 {number}: 未结算的市场");
    assert_eq!(zone.label, expect["tz_label"].as_str().unwrap(), "场景 {number}: 时区名");
}

/// 按记录好的顺序回放接口的每一次问答; 网址对不上、多发或少发请求都记下来。
struct Replay {
    exchanges: Mutex<VecDeque<Value>>,
    problems: Arc<Mutex<Vec<String>>>,
}

impl Http for Replay {
    fn get(&self, url: &str, headers: &[(&str, String)], _timeout: f64) -> Result<HttpReply, String> {
        let mut problem = |text: String| self.problems.lock().unwrap().push(text);
        if !headers.iter().any(|(name, value)| *name == "x-api-key" && value == "test-key") {
            problem(format!("请求没带 API Key: {url}"));
        }
        let Some(next) = self.exchanges.lock().unwrap().pop_front() else {
            problem(format!("多发了请求: {url}"));
            return Err("没有准备这个请求".into());
        };
        if next["url"] != url {
            problem(format!("请求的网址不一样:\n  应为 {}\n  实际 {url}", next["url"]));
        }
        let mut headers: Vec<(String, String)> = next["headers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_string()))
            .collect();
        let mut body = next["body"].as_str().unwrap().as_bytes().to_vec();
        if next["gzip"] == true {
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&body).unwrap();
            body = encoder.finish().unwrap();
            headers.push(("content-encoding".into(), "gzip".into()));
        }
        Ok(HttpReply { status: next["status"].as_u64().unwrap() as u16, headers, body })
    }
}

/// 跑一遍完整的命令, 核对: 发出的每个请求、标准输出、进度和报错、退出码、写出的 CSV、等待的秒数。
fn check_run_case(number: usize, case: &Value) {
    let folder = std::env::temp_dir().join(format!("predict-pnl-test-{}-{number}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let folder_text = folder.to_string_lossy().to_string();
    let argv: Vec<String> = strings(&case["argv"]).iter().map(|arg| arg.replace("@TMP@", &folder_text)).collect();
    let expect = &case["expect"];
    let options = crate::cli::parse_pnl(&argv).unwrap_or_else(|err| panic!("场景 {number}: 参数 {argv:?} 没解析出来: {err}"));

    let problems: Arc<Mutex<Vec<String>>> = Arc::default();
    let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
    let replay = Replay {
        exchanges: Mutex::new(case["exchanges"].as_array().unwrap().iter().cloned().collect()),
        problems: problems.clone(),
    };
    let naps = sleeps.clone();
    let client = PredictClient::new("https://api.example.invalid/", Some("test-key".into()), Box::new(replay))
        .with_sleep(move |seconds| naps.lock().unwrap().push(seconds));

    let mut out: Vec<u8> = Vec::new();
    let mut logged: Vec<String> = Vec::new();
    let mut log = |message: &str| logged.push(message.to_string());
    let done = run(&options, Source::Ready(&client), case["now"].as_i64(), Io { out: &mut out, log: &mut log });
    let code = match &done {
        Ok(()) => 0,
        Err(err) => {
            logged.push(err.line());
            i64::from(err.exit_code())
        }
    };
    let stderr: String = logged.iter().map(|line| format!("{line}\n")).collect::<String>().replace(&folder_text, "@TMP@");
    let stdout = String::from_utf8(out).unwrap().replace(&folder_text, "@TMP@");

    let context = format!("场景 {number}: predict pnl {}", strings(&case["argv"]).join(" "));
    assert_eq!(*problems.lock().unwrap(), Vec::<String>::new(), "{context}");
    // 认不出时区时的建议: 原先那句"执行 pip install tzdata"是说给 Python 用户的, 这里有意换了说法
    let expected_stderr = expect["stderr"]
        .as_str()
        .unwrap()
        .replace("可改用 UTC+8 这种写法, 或执行 pip install tzdata", "可以用 Asia/Shanghai 这样的名称, 或 UTC+8 这种写法");
    assert_eq!(stderr, expected_stderr, "{context}: 进度和报错");
    assert_eq!(code, expect["code"].as_i64().unwrap(), "{context}: 退出码");
    assert_eq!(stdout, expect["stdout"].as_str().unwrap(), "{context}: 标准输出");
    assert_eq!(client.requests() as usize, case["exchanges"].as_array().unwrap().len(), "{context}: 请求次数");
    let expected_sleeps: Vec<f64> = expect["sleeps"].as_array().unwrap().iter().map(|item| item.as_f64().unwrap()).collect();
    assert_eq!(*sleeps.lock().unwrap(), expected_sleeps, "{context}: 等待的秒数");
    for name in ["daily.csv", "detail.csv"] {
        let written = std::fs::read_to_string(folder.join(name)).ok();
        assert_eq!(written.as_deref(), expect["files"][name].as_str(), "{context}: {name}");
    }
    let _ = std::fs::remove_dir_all(&folder);
}

fn check_cases(cases: &[Value]) -> (usize, usize) {
    let (mut ledgers, mut runs) = (0, 0);
    for (number, case) in cases.iter().enumerate() {
        match case["kind"].as_str() {
            Some("ledger") => {
                check_ledger_case(number, case);
                ledgers += 1;
            }
            Some("run") => {
                check_run_case(number, case);
                runs += 1;
            }
            other => panic!("场景 {number}: 不认识的类型 {other:?}"),
        }
    }
    (ledgers, runs)
}

#[test]
fn ledgers_and_whole_commands_match_the_python_version() {
    let (ledgers, runs) = check_cases(&cases(include_bytes!("testdata/pnl_cases.jsonl.gz")));
    assert!(ledgers >= 100 && runs >= 40, "对照数据太少: {ledgers} 个账本场景, {runs} 个命令场景");
}

/// 想多核对一些时: 用生成脚本另外做一份大的对照数据, 把路径放进 PNL_CASES 再跑这个测试。
#[test]
fn extra_cases_from_a_file_if_given() {
    if let Some(path) = std::env::var_os("PNL_CASES") {
        let packed = std::fs::read(&path).expect("读不了 PNL_CASES 指向的文件");
        let (ledgers, runs) = check_cases(&cases(&packed));
        println!("核对了 {ledgers} 个账本场景, {runs} 个命令场景");
    }
}

#[test]
fn addresses_are_split_validated_and_deduplicated() {
    let upper = ME.to_uppercase().replace("0X", "0x");
    let given = [format!("{ME},{ME2}"), upper, format!(" {OTHER} ")];
    assert_eq!(parse_addresses(&given).unwrap(), vec![ME, ME2, OTHER]);
    assert_eq!(parse_addresses(&["", " ; ,"]).unwrap(), Vec::<String>::new());
    assert_eq!(
        parse_addresses(&["0x1234"]).unwrap_err(),
        Error::usage("地址格式不正确: '0x1234'(应为 0x 开头的 40 位十六进制)")
    );
    assert!(parse_addresses(&[format!("{}zz", &ME[..40])]).is_err());
}

#[test]
fn ranges() {
    let today = clock::parse_date("2026-12-03").unwrap();
    let day = |text: &str| Some(clock::parse_date(text).unwrap());
    assert_eq!(resolve_range(today, 7, None, None, false).unwrap(), (day("2026-11-27"), Some(today)));
    assert_eq!(resolve_range(today, 1, None, None, false).unwrap(), (Some(today), Some(today)));
    assert_eq!(resolve_range(today, 7, Some("2026-12-01"), None, false).unwrap(), (day("2026-12-01"), Some(today)));
    assert_eq!(
        resolve_range(today, 3, None, Some("2026-11-30"), false).unwrap(),
        (day("2026-11-28"), day("2026-11-30"))
    );
    assert_eq!(resolve_range(today, 7, None, None, true).unwrap(), (None, None));
    assert_eq!(resolve_range(today, 7, Some("ignored"), Some("2026-12-01"), true).unwrap(), (None, day("2026-12-01")));
    assert_eq!(resolve_range(today, 0, None, None, false).unwrap_err(), Error::usage("--days 至少为 1"));
    assert_eq!(
        resolve_range(today, 7, Some("2026-12-05"), None, false).unwrap_err(),
        Error::usage("开始日期 2026-12-05 晚于结束日期 2026-12-03")
    );
    assert_eq!(
        resolve_range(today, 7, Some("12/01"), None, false).unwrap_err(),
        Error::usage("日期格式应为 YYYY-MM-DD: '12/01'")
    );
}

#[test]
fn fetch_windows_are_open_intervals_in_milliseconds() {
    let shanghai = clock::resolve_zone("Asia/Shanghai").unwrap();
    let day = |text: &str| Some(clock::parse_date(text).unwrap());
    const MIDNIGHT: i64 = 1_796_227_200; // 上海 2026-12-03 零点
    let (after, before) = fetch_window(day("2026-12-03"), day("2026-12-03"), &shanghai, 26.0, 6.0).unwrap();
    assert_eq!(after, Some((MIDNIGHT - 26 * 3600) * 1000 - 1));
    assert_eq!(before, Some((MIDNIGHT + 86400 + 6 * 3600) * 1000));
    assert_eq!(fetch_window(None, None, &shanghai, 26.0, 6.0).unwrap(), (None, None));
    let (after, before) = fetch_window(None, day("2026-12-03"), &shanghai, 26.0, 0.0).unwrap();
    assert_eq!((after, before), (None, Some((MIDNIGHT + 86400) * 1000)));
}

#[test]
fn missing_api_key_is_reported_before_any_request() {
    let options = Options { addresses: vec![ME.into()], ..Options::default() };
    let mut out = Vec::new();
    let mut log = |_: &str| {};
    let source = Source::Connect { base_url: MAINNET_URL.into(), api_key: Some(String::new()) };
    let failure = run(&options, source, None, Io { out: &mut out, log: &mut log }).unwrap_err();
    assert_eq!(failure.exit_code(), 2);
    assert_eq!(
        failure.line(),
        "错误: 缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请)"
    );
    // 地址没给时先报地址的问题
    let source = Source::Connect { base_url: MAINNET_URL.into(), api_key: None };
    let options = Options { addresses: vec![String::new()], ..Options::default() };
    let failure = run(&options, source, None, Io { out: &mut out, log: &mut log }).unwrap_err();
    assert_eq!(failure.line(), "错误: 请用 --address 指定 Predict 账户地址(或设置环境变量 PREDICT_ADDRESS)");
}
