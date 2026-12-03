//! 和原先的 Python 版逐项对照。
//!
//! 对照数据是迁移时用原先的 predict_rank.py 算出来的, 每行一个场景:
//! - `round`: 一轮的全部成交 -> 这一轮的结算结果、某个地址的对手方, 分别按 28 位和 60 位精度各算一遍
//!   (排行榜在工作线程里结算, 用的是 28 位; 账户盈亏在主线程里, 用的是 60 位);
//! - `run`: 在同一份缓存上接连跑几次命令 -> 标准输出、进度和报错、退出码、CSV、等待的秒数、
//!   发出的请求, 以及缓存里存下的每一行。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::*;
use crate::client::{Http, HttpReply};
use crate::fixtures::{cases, d};
use crate::rounds::{fetch_pairs, PairResult};

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map(|items| items.iter().map(|item| item.as_str().unwrap_or_default().to_string()).collect()).unwrap_or_default()
}

// --------------------------------------------------------------------------- //
// 单轮
// --------------------------------------------------------------------------- //
/// 只认这一轮的假接口: 成交按页给, 带 signerAddress 时只给这个地址参与的。
struct RoundApi<'a> {
    case: &'a Value,
    slug: String,
}

impl Api for RoundApi<'_> {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        let failure = |status: u64| ApiError { status: status as u16, message: "boom".to_string(), reset: None };
        if path == "/orders/matches" {
            assert_eq!(query.get("categoryId"), Some(self.slug.as_str()), "拉成交时带的轮次不对");
            if let Some(status) = self.case["fail"].as_u64() {
                return Err(failure(status));
            }
            let signer = query.get("signerAddress").map(str::to_lowercase).unwrap_or_default();
            let signed = |part: &Value| part["signer"].as_str().is_some_and(|other| other.to_lowercase() == signer);
            let events: Vec<&Value> = self.case["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| {
                    signer.is_empty()
                        || signed(&event["taker"])
                        || event["makers"].as_array().is_some_and(|makers| makers.iter().any(signed))
                })
                .collect();
            let page = self.case["page"].as_u64().unwrap() as usize;
            let from = query.get("after").map_or(0, |cursor| cursor.parse::<usize>().expect("游标应该是上一页给的"));
            let size = query.get("first").and_then(|first| first.parse::<usize>().ok()).unwrap_or(page).min(page).max(1);
            let until = (from + size).min(events.len());
            let cursor = if until < events.len() { Value::from(until.to_string()) } else { Value::Null };
            return Ok(json!({"success": true, "cursor": cursor, "data": events[from.min(until)..until]}));
        }
        if path == format!("/categories/{}", self.slug) {
            return match &self.case["category"] {
                Value::Number(status) => Err(failure(status.as_u64().unwrap())),
                other => Ok(json!({"data": other})),
            };
        }
        panic!("没料到的请求: {path}");
    }
}

fn failure_answer(err: Error) -> Value {
    match err {
        Error::Usage(message) => json!({"error": message}),
        Error::Api(err) => json!({"api_error": err.status}),
        Error::Cancelled(_) => json!({"cancelled": true}),
    }
}

fn round_answer(done: Res<RoundResult>) -> Value {
    match done {
        Ok(result) => json!({
            "state": result.state.as_str(),
            "market_id": result.market_id,
            "result": result.result,
            "events": result.events,
            "stats": cache::stats_json(&result.stats),
            "meta": dumps(&Value::Object(result.meta), Json::COMPACT),
        }),
        Err(err) => failure_answer(err),
    }
}

fn pair_answer(done: Res<PairResult>) -> Value {
    match done {
        Ok(result) => json!({
            "pairs": cache::stats_json(&result.pairs),
            "events": result.events,
            "record": result.record,
            "settled": result.settled,
        }),
        Err(err) => failure_answer(err),
    }
}

/// 两边的答案不一样时, 指出是哪一项。
fn first_difference(ours: &Value, theirs: &Value) -> String {
    match (ours, theirs) {
        (Value::Object(ours), Value::Object(theirs)) => {
            for (key, value) in theirs {
                match ours.get(key) {
                    Some(mine) if mine == value => {}
                    Some(mine) => return format!("{key}:\n  应为 {}\n  实际 {}", shorten(value), shorten(mine)),
                    None => return format!("少了 {key}; 实际是 {}", shorten(&Value::Object(ours.clone()))),
                }
            }
            format!("多了: {}", ours.keys().filter(|key| !theirs.contains_key(*key)).cloned().collect::<Vec<_>>().join(", "))
        }
        _ => format!("应为 {}\n  实际 {}", shorten(theirs), shorten(ours)),
    }
}

/// 很长的两段文字只显示开始不一样的那一小段。
fn shorten(value: &Value) -> String {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.chars().count() <= 600 {
        return text;
    }
    text.chars().take(600).collect::<String>() + " …"
}

fn check_round_case(number: usize, case: &Value) -> bool {
    let (series, start) = (case["series"].as_str().unwrap(), case["start"].as_i64().unwrap());
    let interval = case["interval"].as_i64().unwrap();
    let api = RoundApi { case, slug: format!("{series}-{start}") };
    let mut answers = Vec::new();
    for digits in [28u64, 60] {
        let expect = &case["expect"][digits.to_string()];
        let (round, pairs) = dec::with_precision(digits, || {
            let rebate = d(case["rebate"].as_str().unwrap());
            let round = round_answer(fetch_round(&api, series, start, &rebate, None, interval));
            let pairs: Vec<Value> = strings(&case["pairs_for"])
                .iter()
                .map(|address| pair_answer(fetch_pairs(&api, series, start, address, interval, None)))
                .collect();
            (round, pairs)
        });
        let context = format!("场景 {number}({series}-{start}, {digits} 位精度)");
        assert!(round == expect["round"], "{context}: 结算结果不一样\n{}", first_difference(&round, &expect["round"]));
        for (position, pair) in pairs.iter().enumerate() {
            let wanted = &expect["pairs"][position];
            assert!(pair == wanted, "{context}: 第 {} 个地址的对手方不一样\n{}", position + 1, first_difference(pair, wanted));
        }
        assert_eq!(pairs.len(), expect["pairs"].as_array().unwrap().len(), "{context}");
        answers.push((round, pairs));
    }
    answers[0] != answers[1]
}

// --------------------------------------------------------------------------- //
// 完整命令
// --------------------------------------------------------------------------- //
/// 按网址回放接口的回答: 同一个网址第几次请求回什么都是记录好的, 和请求的先后无关(多线程时先后本来就不固定)。
struct UrlReplay {
    replies: HashMap<String, Vec<Value>>,
    asked: Arc<Mutex<HashMap<String, usize>>>,
    problems: Arc<Mutex<Vec<String>>>,
}

impl Http for UrlReplay {
    fn get(&self, url: &str, headers: &[(&str, String)], _timeout: f64) -> Result<HttpReply, String> {
        if !headers.iter().any(|(name, value)| *name == "x-api-key" && value == "test-key") {
            self.problems.lock().unwrap().push(format!("请求没带 API Key: {url}"));
        }
        let number = {
            let mut asked = self.asked.lock().unwrap();
            let count = asked.entry(url.to_string()).or_insert(0);
            *count += 1;
            *count - 1
        };
        let Some(reply) = self.replies.get(url).and_then(|replies| replies.get(number)) else {
            self.problems.lock().unwrap().push(format!("多发了请求(第 {} 次): {url}", number + 1));
            return Err("没有准备这个请求".into());
        };
        let headers = reply["headers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_string()))
            .collect();
        Ok(HttpReply {
            status: reply["status"].as_u64().unwrap() as u16,
            headers,
            body: reply["body"].as_str().unwrap().as_bytes().to_vec(),
        })
    }
}

/// 进度里的"用时、预计还需"取决于真实的时钟, 两边都换成星号再比。
fn mask_progress(line: &str) -> String {
    match line.find("用时 ") {
        Some(position) if line.contains("预计还需") => format!("{}用时 * 秒, 预计还需 * 秒", &line[..position]),
        _ => line.to_string(),
    }
}

fn dump_cache(cache: &Cache) -> Value {
    json!({
        "rounds": cache.dump(
            "SELECT series, start, version, state, market_id, result, events, accounts, fetched_at, data, meta
             FROM rounds ORDER BY series, start"
        ),
        "series_info": cache.dump("SELECT series, interval, offset, rebate_bps, fetched_at FROM series_info ORDER BY series"),
        "names": cache.dump("SELECT address, name, fetched_at FROM names ORDER BY address"),
    })
}

fn check_tables(context: &str, ours: &Value, theirs: &Value) {
    for table in ["rounds", "series_info", "names"] {
        let (mine, wanted) = (ours[table].as_array().unwrap(), theirs[table].as_array().unwrap());
        for (position, row) in wanted.iter().enumerate() {
            let Some(found) = mine.get(position) else {
                panic!("{context}: 缓存的 {table} 表少了第 {} 行: {}", position + 1, shorten(row));
            };
            if found != row {
                let width = row.as_array().unwrap().len();
                let column = (0..width).find(|index| found[index] != row[index]).unwrap();
                panic!(
                    "{context}: 缓存的 {table} 表第 {} 行({} {})的第 {} 列不一样\n  应为 {}\n  实际 {}",
                    position + 1,
                    row[0],
                    row[1],
                    column + 1,
                    shorten(&row[column]),
                    shorten(&found[column])
                );
            }
        }
        assert_eq!(mine.len(), wanted.len(), "{context}: 缓存的 {table} 表多了几行");
    }
}

fn check_run_case(number: usize, case: &Value) -> usize {
    let cache = Cache::memory().unwrap();
    let steps = case["steps"].as_array().unwrap();
    for (position, step) in steps.iter().enumerate() {
        let folder = std::env::temp_dir().join(format!("predict-rank-test-{}-{number}-{position}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let folder_text = folder.to_string_lossy().to_string();
        let argv: Vec<String> = strings(&step["argv"]).iter().map(|arg| arg.replace("@TMP@", &folder_text)).collect();
        let context = format!("场景 {number} 第 {} 步: predict rank {}", position + 1, strings(&step["argv"]).join(" "));
        let expect = &step["expect"];
        let options = crate::cli::parse_rank(&argv).unwrap_or_else(|err| panic!("{context}: 参数没解析出来: {err}"));

        let replies: HashMap<String, Vec<Value>> =
            step["replies"].as_object().unwrap().iter().map(|(url, list)| (url.clone(), list.as_array().unwrap().clone())).collect();
        // 拉到一半出错停下时(认证失败、市场不是两个方向…), 后台线程已经走到哪了并不固定, 这种场景不核对请求和等待
        let aborted = step["aborted"] == true;
        let wanted_requests: HashMap<String, usize> = replies.iter().map(|(url, list)| (url.clone(), list.len())).collect();
        let problems: Arc<Mutex<Vec<String>>> = Arc::default();
        let asked: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
        let naps = sleeps.clone();
        let replay = UrlReplay { replies, asked: asked.clone(), problems: problems.clone() };
        let client = PredictClient::new("https://api.example.invalid/", Some("test-key".into()), Box::new(replay))
            .with_sleep(move |seconds| naps.lock().unwrap().push(seconds));

        let mut out: Vec<u8> = Vec::new();
        let mut logged: Vec<String> = Vec::new();
        let mut log = |message: &str| logged.push(message.to_string());
        let done = run(&options, Source::Ready(&client), step["now"].as_i64(), Some(&cache), None, Io { out: &mut out, log: &mut log });
        let code = match &done {
            Ok(()) => 0,
            Err(err) => {
                logged.push(err.line());
                i64::from(err.exit_code())
            }
        };
        let text: String = logged.iter().map(|line| format!("{line}\n")).collect::<String>().replace(&folder_text, "@TMP@");
        let mut stderr: Vec<String> = text.lines().map(mask_progress).collect();
        // 认不出时区时的建议: 原先那句"执行 pip install tzdata"是说给 Python 用户的, 这里有意换了说法
        let mut expected_stderr: Vec<String> = expect["stderr"]
            .as_str()
            .unwrap()
            .replace("可改用 UTC+8 这种写法, 或执行 pip install tzdata", "可以用 Asia/Shanghai 这样的名称, 或 UTC+8 这种写法")
            .lines()
            .map(str::to_string)
            .collect();
        let mut waited = sleeps.lock().unwrap().clone();
        let mut expected_waits: Vec<f64> = expect["sleeps"].as_array().unwrap().iter().map(|item| item.as_f64().unwrap()).collect();
        if step["workers"].as_i64() != Some(1) {
            // 几个线程一起拉: 各轮完成的先后不固定, 只比有哪些行
            stderr.sort();
            expected_stderr.sort();
            waited.sort_by(f64::total_cmp);
            expected_waits.sort_by(f64::total_cmp);
        }
        let stdout = String::from_utf8(out).unwrap().replace(&folder_text, "@TMP@");

        assert_eq!(stderr, expected_stderr, "{context}: 进度和报错");
        assert_eq!(code, expect["code"].as_i64().unwrap(), "{context}: 退出码");
        assert!(
            stdout == expect["stdout"].as_str().unwrap(),
            "{context}: 标准输出不一样\n{}",
            first_text_difference(&stdout, expect["stdout"].as_str().unwrap())
        );
        let written = std::fs::read_to_string(folder.join("rank.csv")).ok();
        assert_eq!(written.as_deref(), expect["files"]["rank.csv"].as_str(), "{context}: rank.csv");
        check_tables(&context, &dump_cache(&cache), &expect["cache"]);
        if !aborted {
            assert_eq!(*problems.lock().unwrap(), Vec::<String>::new(), "{context}");
            let asked = asked.lock().unwrap();
            let mut wrong: Vec<String> = wanted_requests
                .iter()
                .filter(|(url, count)| asked.get(*url) != Some(*count))
                .map(|(url, count)| format!("应该请求 {count} 次, 实际 {} 次: {url}", asked.get(url).copied().unwrap_or(0)))
                .collect();
            wrong.sort();
            assert_eq!(wrong, Vec::<String>::new(), "{context}: 发出的请求");
            assert_eq!(waited, expected_waits, "{context}: 等待的秒数");
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
    steps.len()
}

/// 两段长文字从哪一行开始不一样。
fn first_text_difference(ours: &str, theirs: &str) -> String {
    let (mine, wanted): (Vec<&str>, Vec<&str>) = (ours.lines().collect(), theirs.lines().collect());
    let line = (0..mine.len().max(wanted.len())).find(|index| mine.get(*index) != wanted.get(*index)).unwrap_or(0);
    let show = |lines: &[&str]| lines.get(line).map_or("(没有这一行)".to_string(), |text| shorten(&Value::from(*text)));
    format!("第 {} 行:\n  应为 {}\n  实际 {}", line + 1, show(&wanted), show(&mine))
}

#[derive(Default, Debug)]
struct Checked {
    rounds: usize,
    /// 两种精度下答案不同的单轮场景
    precise: usize,
    runs: usize,
    steps: usize,
}

fn check_cases(cases: &[Value]) -> Checked {
    let mut checked = Checked::default();
    for (number, case) in cases.iter().enumerate() {
        match case["kind"].as_str() {
            Some("round") => {
                checked.rounds += 1;
                checked.precise += usize::from(check_round_case(number, case));
            }
            Some("run") => {
                checked.runs += 1;
                checked.steps += check_run_case(number, case);
            }
            other => panic!("场景 {number}: 不认识的类型 {other:?}"),
        }
    }
    checked
}

#[test]
fn rounds_and_whole_commands_match_the_python_version() {
    let checked = check_cases(&cases(include_bytes!("testdata/rank_cases.jsonl.gz")));
    assert!(
        checked.rounds >= 100 && checked.precise >= 3 && checked.runs >= 30,
        "对照数据太少: {checked:?}"
    );
}

/// 手头另有一份更大的对照数据(同样的格式)时, 把路径放进 RANK_CASES 再跑这个测试。
#[test]
fn extra_cases_from_a_file_if_given() {
    if let Some(path) = std::env::var_os("RANK_CASES") {
        let packed = std::fs::read(&path).expect("读不了 RANK_CASES 指向的文件");
        println!("核对了 {:?}", check_cases(&cases(&packed)));
    }
}
