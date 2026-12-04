use std::collections::VecDeque;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::client::{Http, HttpReply};
use crate::fixtures::cases;

const ME: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const ME2: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
const OTHER: &str = "0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";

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
        let problem = |text: String| self.problems.lock().unwrap().push(text);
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

/// 跑了一遍完整命令之后看到的东西。
struct Played {
    code: i64,
    stdout: String,
    stderr: String,
    problems: Vec<String>,
    requests: usize,
    sleeps: Vec<f64>,
    files: Vec<(&'static str, Option<String>)>,
}

/// 重放过几次: 每次重放用自己的临时文件夹, 几个测试并行重放同一个场景时, 先做完的删掉文件夹不会碰到别人的。
static PLAYS: AtomicUsize = AtomicUsize::new(0);

/// 按场景里记录的接口问答跑一遍 `predict pnl <argv>`。
fn play(number: usize, case: &Value, argv: &[String]) -> Played {
    let serial = PLAYS.fetch_add(1, Ordering::Relaxed);
    let folder = std::env::temp_dir().join(format!("predict-pnl-test-{}-{number}-{serial}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let folder_text = folder.to_string_lossy().to_string();
    let argv: Vec<String> = argv.iter().map(|arg| arg.replace("@TMP@", &folder_text)).collect();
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
    let files = ["daily.csv", "detail.csv"].map(|name| (name, std::fs::read_to_string(folder.join(name)).ok())).to_vec();
    let _ = std::fs::remove_dir_all(&folder);
    let played = Played {
        code,
        stdout,
        stderr,
        problems: problems.lock().unwrap().clone(),
        requests: client.requests() as usize,
        sleeps: sleeps.lock().unwrap().clone(),
        files,
    };
    played
}

/// 进度里有几次"查询市场 … 的最新状态失败"。
fn failed_refreshes(stderr: &str) -> usize {
    stderr.lines().filter(|line| line.starts_with("[注意] 查询市场 ") && line.contains(" 的最新状态失败: ")).count()
}

/// 对照数据是照原先的 Python 版录的。这一项是后来有意加的: 结算状态没查到的轮次, 报表里现在会提醒
/// (原先只在进度里说一句), JSON 里多了 settlementRefresh。对照时把新加的这些拿掉, 剩下的仍然要一字不差;
/// 返回拿掉了几条提醒, 和 JSON 里的 settlementRefresh(不是 JSON 输出时是 Null)。
fn without_refresh_notes(stdout: &str, json: bool) -> (String, usize, Value) {
    let is_note = |text: &str| text.contains("轮的最新状态没有查到(接口出错)");
    if !json {
        let kept: Vec<&str> = stdout.split('\n').filter(|line| !(line.starts_with("[注意] ") && is_note(line))).collect();
        return (kept.join("\n"), stdout.split('\n').count() - kept.len(), Value::Null);
    }
    let Ok(mut payload) = serde_json::from_str::<Value>(stdout) else {
        return (stdout.to_string(), 0, Value::Null);
    };
    let refresh = payload.as_object_mut().and_then(|body| body.shift_remove("settlementRefresh")).unwrap_or(Value::Null);
    let mut removed = 0;
    for report in payload["reports"].as_array_mut().into_iter().flatten() {
        if let Some(warnings) = report["warnings"].as_array_mut() {
            let before = warnings.len();
            warnings.retain(|warning| !warning.as_str().is_some_and(is_note));
            removed += before - warnings.len();
        }
    }
    (dumps(&payload, Json::PRETTY) + "\n", removed, refresh)
}

/// 跑一遍完整的命令, 核对: 发出的每个请求、标准输出、进度和报错、退出码、写出的 CSV、等待的秒数。
fn check_run_case(number: usize, case: &Value) {
    let argv = strings(&case["argv"]);
    let expect = &case["expect"];
    let played = play(number, case, &argv);
    let context = format!("场景 {number}: predict pnl {}", argv.join(" "));
    assert_eq!(played.problems, Vec::<String>::new(), "{context}");
    // 认不出时区时的建议: 原先那句"执行 pip install tzdata"是说给 Python 用户的, 这里有意换了说法
    let expected_stderr = expect["stderr"]
        .as_str()
        .unwrap()
        .replace("可改用 UTC+8 这种写法, 或执行 pip install tzdata", "可以用 Asia/Shanghai 这样的名称, 或 UTC+8 这种写法");
    assert_eq!(played.stderr, expected_stderr, "{context}: 进度和报错");
    assert_eq!(played.code, expect["code"].as_i64().unwrap(), "{context}: 退出码");
    let json = argv.iter().any(|arg| arg == "--json") && played.code == 0;
    let (stdout, notes, refresh) = without_refresh_notes(&played.stdout, json);
    assert_eq!(stdout, expect["stdout"].as_str().unwrap(), "{context}: 标准输出");
    // 新加的提醒: 没有查询失败时一条也不该有; JSON 里的计数要和进度里说的对得上
    let failed = failed_refreshes(&played.stderr);
    assert!(notes == 0 || failed > 0, "{context}: 没有查询失败, 却有 {notes} 条提醒");
    if json {
        assert_eq!(refresh["failed"], failed, "{context}: {refresh}");
        assert_eq!(refresh["complete"], json!(failed == 0 && refresh["skipped"] == 0), "{context}: {refresh}");
        assert_eq!(
            refresh["pending"].as_u64().unwrap(),
            refresh["refreshed"].as_u64().unwrap() + refresh["failed"].as_u64().unwrap() + refresh["skipped"].as_u64().unwrap(),
            "{context}: {refresh}"
        );
    }
    assert_eq!(played.requests, case["exchanges"].as_array().unwrap().len(), "{context}: 请求次数");
    let expected_sleeps: Vec<f64> = expect["sleeps"].as_array().unwrap().iter().map(|item| item.as_f64().unwrap()).collect();
    assert_eq!(played.sleeps, expected_sleeps, "{context}: 等待的秒数");
    for (name, written) in &played.files {
        assert_eq!(written.as_deref(), expect["files"][*name].as_str(), "{context}: {name}");
    }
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

/// 对照数据里"查询市场的最新状态失败"的那几个场景(按进度里的那句话找)。
fn cases_with_failed_refreshes() -> Vec<(usize, Value)> {
    let all = cases(include_bytes!("testdata/pnl_cases.jsonl.gz"));
    let found: Vec<(usize, Value)> = all
        .into_iter()
        .enumerate()
        .filter(|(_, case)| case["kind"] == "run" && case["expect"]["code"] == 0 && failed_refreshes(case["expect"]["stderr"].as_str().unwrap_or_default()) > 0)
        .collect();
    assert!(found.len() >= 3, "对照数据里应当有几个查询失败的场景, 只找到 {}", found.len());
    found
}

#[test]
fn rounds_whose_status_could_not_be_checked_are_flagged_in_the_report() {
    let (mut json_seen, mut text_seen, mut flagged) = (0, 0, 0);
    for (number, case) in cases_with_failed_refreshes() {
        let argv = strings(&case["argv"]);
        let played = play(number, &case, &argv);
        let failed = failed_refreshes(&played.stderr);
        assert!(played.code == 0 && failed > 0, "场景 {number}");
        if argv.iter().any(|arg| arg == "--json") {
            json_seen += 1;
            let payload: Value = serde_json::from_str(&played.stdout).unwrap();
            let refresh = &payload["settlementRefresh"];
            assert_eq!((refresh["failed"].as_u64(), refresh["complete"].as_bool()), (Some(failed as u64), Some(false)), "场景 {number}: {refresh}");
            // 哪一份报表里有没查到的轮次, 提醒就写在哪一份里, 说的轮数不超过查询失败的次数
            for report in payload["reports"].as_array().unwrap() {
                for warning in strings(&report["warnings"]).iter().filter(|warning| warning.contains("最新状态没有查到")) {
                    flagged += 1;
                    let missed: usize = warning.trim_start_matches("有 ").split(' ').next().unwrap().parse().unwrap();
                    assert!((1..=failed).contains(&missed), "场景 {number}: {warning}");
                    assert_eq!(*warning, refresh_warning(missed));
                }
            }
        } else {
            text_seen += 1;
            flagged += played.stdout.lines().filter(|line| line.starts_with("[注意] 有 ") && line.contains("最新状态没有查到")).count();
        }
        // --strict: 报表照常给出(一字不差), 另外以失败退出并说明原因
        let strict: Vec<String> = argv.iter().cloned().chain(["--strict".to_string()]).collect();
        let again = play(number, &case, &strict);
        assert_eq!(again.stdout, played.stdout, "场景 {number}: --strict 不改变报表");
        assert_eq!(again.code, 1, "场景 {number}");
        let last = again.stderr.lines().last().unwrap_or_default();
        assert!(last.starts_with("接口错误: 有 ") && last.contains("轮的最新结算状态没有查到") && last.contains("--strict"), "场景 {number}: {last}");
        assert_eq!(again.stderr.lines().count(), played.stderr.lines().count() + 1, "场景 {number}");
    }
    assert!(json_seen >= 2 && text_seen >= 1 && flagged >= 2, "JSON {json_seen} 个, 文字 {text_seen} 个, 提醒 {flagged} 条");
}

#[test]
fn strict_changes_nothing_when_every_status_was_checked() {
    let all = cases(include_bytes!("testdata/pnl_cases.jsonl.gz"));
    let mut seen = 0;
    for (number, case) in all.iter().enumerate() {
        let stderr = case["expect"]["stderr"].as_str().unwrap_or_default();
        if case["kind"] != "run" || case["expect"]["code"] != 0 || failed_refreshes(stderr) > 0 || seen >= 12 {
            continue;
        }
        let argv = strings(&case["argv"]);
        let plain = play(number, case, &argv);
        if plain.stdout.contains("没有刷新最新状态") {
            continue; // 未结算的太多、有没去查的: 这也算不完整, 不在这里看
        }
        seen += 1;
        let strict: Vec<String> = argv.iter().cloned().chain(["--strict".to_string()]).collect();
        let again = play(number, case, &strict);
        assert_eq!((again.code, &again.stdout, &again.stderr), (0, &plain.stdout, &plain.stderr), "场景 {number}");
        if argv.iter().any(|arg| arg == "--json") {
            let payload: Value = serde_json::from_str(&plain.stdout).unwrap();
            assert_eq!(payload["settlementRefresh"]["complete"], true, "场景 {number}");
        }
    }
    assert!(seen >= 10, "只看了 {seen} 个场景");
}

/// 按网址现编回答的假接口: 对照数据里没有的情形用它。
struct Scripted<F>(F);

impl<F: Fn(&str) -> (u16, Value) + Send + Sync> Http for Scripted<F> {
    fn get(&self, url: &str, _headers: &[(&str, String)], _timeout: f64) -> Result<HttpReply, String> {
        let (status, body) = (self.0)(url);
        Ok(HttpReply { status, headers: Vec::new(), body: body.to_string().into_bytes() })
    }
}

/// 一个假接口: `trades` 是每个地址的成交, `market` 回答"查某个市场的最新状态"(None 就是 404)。
fn scripted(trades: Vec<(&'static str, Vec<Value>)>, market: impl Fn(i64) -> Option<Value> + Send + Sync + 'static) -> impl Http {
    Scripted(move |url: &str| {
        let ok = |data: Value| (200, json!({"success": true, "data": data}));
        let path = url.trim_start_matches("https://api.example.invalid/v1");
        if let Some(rest) = path.strip_prefix("/orders/matches?signerAddress=") {
            let events = trades.iter().find(|(address, _)| rest.starts_with(address)).map(|(_, events)| events.clone());
            return ok(Value::Array(events.unwrap_or_default()));
        }
        if let Some(id) = path.strip_prefix("/markets/") {
            return match market(id.parse().unwrap()) {
                Some(found) => ok(found),
                None => (404, json!({"message": "Market not found"})),
            };
        }
        if path.contains("/activity?") {
            return ok(json!([]));
        }
        match path.strip_prefix("/account/") {
            Some(address) => ok(json!({"address": address, "name": null})),
            None => panic!("没想到会请求 {url}"),
        }
    })
}

/// 用假接口跑一遍 `predict pnl <argv>`(时刻固定在 `now` 秒): 退出码、标准输出、进度和报错。
fn play_scripted(argv: &[&str], now: i64, http: impl Http + 'static) -> (i64, String, Vec<String>) {
    let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
    let options = crate::cli::parse_pnl(&argv).unwrap();
    let client = PredictClient::new("https://api.example.invalid/", Some("test-key".into()), Box::new(http)).with_sleep(|_| {});
    let mut out: Vec<u8> = Vec::new();
    let mut logged: Vec<String> = Vec::new();
    let mut log = |message: &str| logged.push(message.to_string());
    let done = run(&options, Source::Ready(&client), Some(now * 1_000_000), Io { out: &mut out, log: &mut log });
    let code = match &done {
        Ok(()) => 0,
        Err(err) => {
            logged.push(err.line());
            i64::from(err.exit_code())
        }
    };
    (code, String::from_utf8(out).unwrap(), logged)
}

/// 某个地址在第 `index` 轮(市场 3000 + index)吃单买了 100 份 Up; 成交里带的市场状态是"还没结算"。
fn bought(address: &str, index: i64) -> Value {
    use crate::fixtures::{at, make_market, taker_buy_at, MIDNIGHT, UP};
    taker_buy_at(make_market(3000 + index, MIDNIGHT + index * 300, None), address, UP, "100", "0.5", &at(index * 300 + 60))
}

#[test]
fn each_report_counts_its_own_unchecked_rounds() {
    use crate::fixtures::{make_market, MIDNIGHT};
    // ME 做了第 0、1 轮, ME2 做了第 2、3 轮; 查最新状态时只有第 3 轮查到了(已经结算, Up 赢)
    let trades = vec![(ME, vec![bought(ME, 1), bought(ME, 0)]), (ME2, vec![bought(ME2, 3), bought(ME2, 2)])];
    let http = scripted(trades, |id| (id == 3003).then(|| make_market(3003, MIDNIGHT + 900, Some("Up"))));
    let argv = ["-a", ME, "-a", ME2, "--all", "--json", "--maker-rebate-bps", "0"];
    let (code, stdout, logged) = play_scripted(&argv, MIDNIGHT + 3600, http);
    assert_eq!(code, 0, "{logged:?}");
    assert_eq!(failed_refreshes(&logged.join("\n")), 3, "{logged:?}");
    let payload: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        payload["settlementRefresh"],
        json!({"pending": 4, "refreshed": 1, "failed": 3, "skipped": 0, "complete": false})
    );
    // 三份报表(两个账户 + 合计), 各说各的: ME 有 2 轮没查到, ME2 只有 1 轮, 合起来 3 轮
    let reports = payload["reports"].as_array().unwrap();
    let warned: Vec<Vec<String>> = reports.iter().map(|report| strings(&report["warnings"])).collect();
    assert_eq!(warned, vec![vec![refresh_warning(2)], vec![refresh_warning(1)], vec![refresh_warning(3)]]);
    // 查到的那一轮算进了已结算的盈亏: 98 份(扣掉 2 份手续费) × 1 − 50; 没查到的仍然算未结算
    let counted: Vec<Value> = reports.iter().map(|report| json!([report["total"]["rounds"], report["total"]["openRounds"], report["total"]["pnl"]])).collect();
    assert_eq!(counted, vec![json!([0, 2, 0.0]), json!([1, 1, 48.0]), json!([1, 3, 48.0])]);
}

#[test]
fn rounds_left_unrefreshed_because_there_were_too_many_also_count_as_incomplete() {
    use crate::fixtures::{make_market, MIDNIGHT};
    // 一个地址有 82 轮看着还没结算: 只去查最新的 80 轮, 最早的两轮没有查
    let rounds = MAX_MARKET_REFRESH as i64 + 2;
    let trades = vec![(ME, (0..rounds).rev().map(|index| bought(ME, index)).collect::<Vec<_>>())];
    let asked: Arc<Mutex<Vec<i64>>> = Arc::default();
    let seen = asked.clone();
    let http = move || {
        let seen = seen.clone();
        scripted(trades.clone(), move |id| {
            seen.lock().unwrap().push(id);
            Some(make_market(id, MIDNIGHT + (id - 3000) * 300, Some("Up")))
        })
    };
    let now = MIDNIGHT + rounds * 300 + 3600;
    let argv = ["-a", ME, "--all", "--json", "--maker-rebate-bps", "0"];
    let (code, stdout, logged) = play_scripted(&argv, now, http());
    assert_eq!(code, 0, "{logged:?}");
    let payload: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        payload["settlementRefresh"],
        json!({"pending": 82, "refreshed": 80, "failed": 0, "skipped": 2, "complete": false})
    );
    let mut checked = std::mem::take(&mut *asked.lock().unwrap());
    checked.sort_unstable();
    assert_eq!(checked, (3002..3000 + rounds).collect::<Vec<i64>>(), "没查的应当是最早的两轮");
    let report = &payload["reports"][0];
    assert_eq!(strings(&report["warnings"]), vec!["未结算的轮次过多, 有 2 轮没有刷新最新状态".to_string()]);
    assert_eq!((&report["total"]["rounds"], &report["total"]["openRounds"]), (&json!(80), &json!(2)), "{}", report["total"]);

    // --strict: 报表一字不差, 但以失败退出 —— 没去查的和没查到的一样, 都可能是已经结算了的
    let strict: Vec<&str> = argv.iter().copied().chain(["--strict"]).collect();
    let (code, again, logged) = play_scripted(&strict, now, http());
    assert_eq!((code, &again), (1, &stdout));
    assert_eq!(logged.last().map(String::as_str), Some("接口错误: 有 2 轮的最新结算状态没有查到, 上面的结果可能不完整(--strict)"));
}

/// 手头另有一份更大的对照数据(同样的格式)时, 把路径放进 PNL_CASES 再跑这个测试。
#[test]
fn extra_cases_from_a_file_if_given() {
    if let Some(path) = std::env::var_os("PNL_CASES") {
        let packed = std::fs::read(&path).expect("读不了 PNL_CASES 指向的文件");
        let (ledgers, runs) = check_cases(&cases(&packed));
        println!("核对了 {ledgers} 个账本场景, {runs} 个命令场景");
    }
}

#[test]
fn csv_cells_that_look_like_formulas_are_kept_as_text() {
    // 第一列是报表的名字(命令行上给的), 后面是各列的值: 公式样子的文字前面加 ', 负数照旧
    let rows = [("=1+1".to_string(), json!({"title": "@SUM(A1)", "pnl": -1.5})), (ME.to_string(), json!({"title": "BTC", "pnl": 2}))];
    let text = csv_text(&["title", "pnl"], &rows);
    assert_eq!(text, format!("\u{feff}account,title,pnl\r\n'=1+1,'@SUM(A1),-1.5\r\n{ME},BTC,2\r\n"));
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
