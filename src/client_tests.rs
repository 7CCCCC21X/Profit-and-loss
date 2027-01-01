use std::io::Write as _;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::*;

const ME: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const SERIES: &str = "btc-updown-5m";

type Sent = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;

/// 假的传输层: 按顺序给出事先准备好的回答, 并记下每次请求的网址和请求头。
struct FakeHttp {
    responses: Mutex<VecDeque<Result<HttpReply, String>>>,
    sent: Sent,
}

impl Http for FakeHttp {
    fn get(&self, url: &str, headers: &[(&str, String)], _timeout: f64) -> Result<HttpReply, String> {
        let headers = headers.iter().map(|(name, value)| (name.to_string(), value.clone())).collect();
        self.sent.lock().unwrap().push((url.to_string(), headers));
        self.responses.lock().unwrap().pop_front().expect("请求次数比准备的回答多")
    }
}

fn reply(status: u16, headers: &[(&str, &str)], body: Value) -> Result<HttpReply, String> {
    let headers = headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
    Ok(HttpReply { status, headers, body: body.to_string().into_bytes() })
}

fn ok(data: Value, cursor: Option<&str>) -> Result<HttpReply, String> {
    reply(200, &[], json!({"success": true, "cursor": cursor, "data": data}))
}

struct Harness {
    client: PredictClient,
    sent: Sent,
    sleeps: Arc<Mutex<Vec<f64>>>,
}

impl Harness {
    fn urls(&self) -> Vec<String> {
        self.sent.lock().unwrap().iter().map(|(url, _)| url.clone()).collect()
    }

    fn sleeps(&self) -> Vec<f64> {
        self.sleeps.lock().unwrap().clone()
    }
}

fn harness_with(responses: Vec<Result<HttpReply, String>>, api_key: Option<&str>, max_retries: u32) -> Harness {
    let sent: Sent = Arc::default();
    let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
    let http = FakeHttp { responses: Mutex::new(responses.into()), sent: sent.clone() };
    let log = sleeps.clone();
    let client = PredictClient::new("https://api.example.invalid/", api_key.map(str::to_string), Box::new(http))
        .with_sleep(move |seconds| log.lock().unwrap().push(seconds))
        .with_retries(max_retries);
    Harness { client, sent, sleeps }
}

fn harness(responses: Vec<Result<HttpReply, String>>) -> Harness {
    harness_with(responses, Some("test-key"), 5)
}

fn collect(pages: impl Iterator<Item = Result<Value, ApiError>>) -> Result<Vec<Value>, ApiError> {
    pages.collect()
}

#[test]
fn url_and_headers() {
    let h = harness(vec![ok(json!([]), None)]);
    let query = Query::new().with("signerAddress", ME).with("first", 150).opt("after", None::<String>);
    h.client.get("/orders/matches", &query).unwrap();
    let (url, headers) = h.sent.lock().unwrap()[0].clone();
    assert_eq!(url, format!("https://api.example.invalid/v1/orders/matches?signerAddress={ME}&first=150"));
    let header = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    assert_eq!(header("x-api-key").as_deref(), Some("test-key"));
    assert_eq!(header("Accept-Encoding").as_deref(), Some("gzip"));
    assert_eq!(header("Accept").as_deref(), Some("application/json"));
    assert_eq!(header("User-Agent").as_deref(), Some("predict-pnl/1.0"));
}

#[test]
fn the_key_is_sent_without_surrounding_blanks() {
    let h = harness_with(vec![ok(json!([]), None)], Some(" test-key \r\n"), 5);
    h.client.get("/series", &Query::new()).unwrap();
    let (_, headers) = h.sent.lock().unwrap()[0].clone();
    assert_eq!(headers.iter().find(|(name, _)| name == "x-api-key").map(|(_, value)| value.as_str()), Some("test-key"));
}

#[test]
fn no_key_header_without_key() {
    for key in [None, Some(""), Some(" \t\r\n")] {
        let h = harness_with(vec![ok(json!([]), None)], key, 5);
        h.client.get("/series", &Query::new()).unwrap();
        let (url, headers) = h.sent.lock().unwrap()[0].clone();
        assert_eq!(url, "https://api.example.invalid/v1/series");
        assert!(headers.iter().all(|(name, _)| name != "x-api-key"));
    }
}

#[test]
fn query_strings_are_encoded_like_urlencode() {
    let query = Query::new().with("a", "x y").with("b", "1,2").with("c", "中").with("d", "a_b.c-d~e").with("e", "&=/?");
    assert_eq!(query.encode(), "a=x+y&b=1%2C2&c=%E4%B8%AD&d=a_b.c-d~e&e=%26%3D%2F%3F");
    let mut query = Query::new().with("first", 10).with("status", "ENDED");
    query.set("first", 20);
    query.set("after", "c1");
    assert_eq!(query.encode(), "first=20&status=ENDED&after=c1", "同名参数原地覆盖, 新参数排在后面");
    assert_eq!(query.get("status"), Some("ENDED"));
    assert_eq!(query.get("none"), None);
}

#[test]
fn pagination_follows_cursor_and_resends_filters() {
    let h = harness(vec![ok(json!([1, 2]), Some("c1")), ok(json!([3]), None)]);
    let mut pages = Vec::new();
    let items = collect(iter_matches(&h.client, ME, Some(111), Some(222)).on_page(|page, size| pages.push((page, size))));
    assert_eq!(items.unwrap(), vec![json!(1), json!(2), json!(3)]);
    assert_eq!(pages, vec![(1, 2), (2, 1)]);
    let urls = h.urls();
    assert!(urls[0].contains("executedAfter=111&executedBefore=222&first=150"));
    assert!(!urls[0].contains("after=c1"));
    assert!(urls[1].contains("executedAfter=111&executedBefore=222&first=150&after=c1"));
}

#[test]
fn pages_are_fetched_only_when_needed() {
    let h = harness(vec![ok(json!([1, 2]), Some("c1")), ok(json!([3]), None)]);
    let mut pages = paginate(&h.client, "/x", Query::new(), PAGE_SIZE);
    assert_eq!(pages.next().unwrap().unwrap(), json!(1));
    assert_eq!(pages.next().unwrap().unwrap(), json!(2));
    assert_eq!(h.client.requests(), 1, "第一页还没用完时不去拿第二页");
    assert_eq!(pages.next().unwrap().unwrap(), json!(3));
    assert!(pages.next().is_none());
    assert_eq!(h.client.requests(), 2);
}

#[test]
fn pagination_stops_on_empty_page_and_detects_cursor_loop() {
    let h = harness(vec![ok(json!([]), Some("c1"))]);
    assert_eq!(collect(paginate(&h.client, "/x", Query::new(), PAGE_SIZE)).unwrap(), Vec::<Value>::new());
    let h = harness(vec![ok(json!([1]), Some("c1")), ok(json!([2]), Some("c1"))]);
    let mut seen = Vec::new();
    let mut failure = None;
    for item in paginate(&h.client, "/x", Query::new(), PAGE_SIZE) {
        match item {
            Ok(item) => seen.push(item),
            Err(err) => failure = Some(err),
        }
    }
    assert_eq!(seen, vec![json!(1), json!(2)], "出错之前的数据照常给出");
    let failure = failure.expect("游标重复应当报错");
    assert_eq!(failure.status, 0);
    assert_eq!(failure.message, "翻页游标重复, 已中止: /x");
}

#[test]
fn activity_request() {
    let h = harness(vec![ok(json!([]), None)]);
    collect(iter_activity(&h.client, ME, Some(5), None, &ACTIVITY_TYPES)).unwrap();
    let expected = format!("/v1/account/{ME}/activity?eventTypes=SPLIT%2CMERGE%2CREFUND%2CCONVERT&occurredAfter=5&first=150");
    assert!(h.urls()[0].contains(&expected), "{}", h.urls()[0]);
}

#[test]
fn rate_limit_retry_honours_retry_after() {
    let h = harness(vec![reply(429, &[("retry-after", "2")], json!({})), ok(json!([7]), None)]);
    assert_eq!(h.client.get("/x", &Query::new()).unwrap()["data"], json!([7]));
    assert_eq!(h.sleeps(), vec![3.0]);
    assert_eq!(h.client.requests(), 2);
    // 没有 retry-after 时看 ratelimit-reset; 都没有就按 1、2、4 秒退避
    let h = harness(vec![
        reply(429, &[("ratelimit-reset", "100")], json!({})),
        reply(429, &[], json!({})),
        reply(429, &[("retry-after", "soon")], json!({})),
        ok(json!([]), None),
    ]);
    h.client.get("/x", &Query::new()).unwrap();
    assert_eq!(h.sleeps(), vec![65.0, 2.0, 4.0]);
}

#[test]
fn server_errors_are_retried_then_raised() {
    let responses = (0..3).map(|_| reply(500, &[], json!({"message": "boom"}))).collect();
    let h = harness_with(responses, Some("test-key"), 2);
    let failure = h.client.get("/x", &Query::new()).unwrap_err();
    assert_eq!(failure.status, 500);
    assert_eq!(failure.message, "HTTP 500: 接口请求失败 — boom");
    assert_eq!(h.sleeps(), vec![1.0, 2.0]);
}

#[test]
fn backoff_is_capped_at_thirty_seconds() {
    let responses = (0..8).map(|_| reply(503, &[], json!({}))).collect();
    let h = harness_with(responses, None, 7);
    assert_eq!(h.client.get("/x", &Query::new()).unwrap_err().status, 503);
    assert_eq!(h.sleeps(), vec![1.0, 2.0, 4.0, 8.0, 16.0, 30.0, 30.0]);
}

#[test]
fn auth_error_is_not_retried() {
    let h = harness(vec![reply(401, &[], json!({"message": "Invalid API key"}))]);
    let failure = h.client.get("/x", &Query::new()).unwrap_err();
    assert_eq!(failure.status, 401);
    assert_eq!(failure.message, "HTTP 401: API Key 无效或缺失(主网每个请求都需要 x-api-key) — Invalid API key");
    assert_eq!(h.sleeps(), Vec::<f64>::new());
}

#[test]
fn error_details_come_from_the_body() {
    let message = |status: u16, body: &[u8]| {
        let h = harness_with(vec![Ok(HttpReply { status, headers: Vec::new(), body: body.to_vec() })], None, 0);
        h.client.get("/x", &Query::new()).unwrap_err().message
    };
    assert_eq!(message(404, b"{\"error\": \"no such market\"}"), "HTTP 404: 资源不存在 — no such market");
    assert_eq!(message(404, b"{\"message\": \"\", \"error\": \"gone\"}"), "HTTP 404: 资源不存在 — gone");
    assert_eq!(message(403, b"[1, 2]"), "HTTP 403: 没有权限访问该接口");
    assert_eq!(message(502, b"  <html>Bad Gateway</html>\n"), "HTTP 502: 接口请求失败 — <html>Bad Gateway</html>");
    assert_eq!(message(429, b""), "HTTP 429: 请求过于频繁, 已超出限流额度");
    let long = "x".repeat(500);
    assert_eq!(message(500, long.as_bytes()), format!("HTTP 500: 接口请求失败 — {}", "x".repeat(200)));
}

#[test]
fn gzip_body() {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(json!({"success": true, "data": {"id": 5}}).to_string().as_bytes()).unwrap();
    let body = encoder.finish().unwrap();
    let packed = HttpReply { status: 200, headers: vec![("content-encoding".into(), "gzip".into())], body };
    let h = harness(vec![Ok(packed)]);
    assert_eq!(get_market(&h.client, 5).unwrap(), json!({"id": 5}));
    assert_eq!(h.urls(), vec!["https://api.example.invalid/v1/markets/5"]);
    // 压缩包是坏的: 重试, 最后一次还坏就报错
    let broken = || Ok(HttpReply { status: 200, headers: vec![("content-encoding".into(), "GZIP".into())], body: b"junk".to_vec() });
    let h = harness_with(vec![broken(), broken()], None, 1);
    let failure = h.client.get("/x", &Query::new()).unwrap_err();
    assert_eq!(failure.status, 200);
    assert!(failure.message.starts_with("响应解压失败: "), "{}", failure.message);
    assert_eq!(h.sleeps(), vec![1.0]);
}

#[test]
fn network_errors() {
    let h = harness_with(vec![Err("down".into()), Err("slow".into()), ok(json!([1]), None)], Some("k"), 2);
    assert_eq!(h.client.get("/x", &Query::new()).unwrap()["data"], json!([1]));
    assert_eq!(h.sleeps(), vec![1.0, 2.0]);
    let h = harness_with(vec![Err("down".into()), Err("down".into())], Some("k"), 1);
    let failure = h.client.get("/x", &Query::new()).unwrap_err();
    assert_eq!(failure.status, 0);
    assert_eq!(failure.message, "网络请求失败: down");
}

#[test]
fn success_false_and_bad_json() {
    let h = harness(vec![reply(200, &[], json!({"success": false, "message": "nope"}))]);
    let failure = h.client.get("/x", &Query::new()).unwrap_err();
    assert_eq!((failure.status, failure.message.as_str()), (200, "HTTP 200: 接口请求失败 — nope"));
    assert_eq!(h.client.requests(), 1, "接口明确说失败了就不重试");
    let html = Ok(HttpReply { status: 200, headers: Vec::new(), body: b"<html>".to_vec() });
    let h = harness(vec![html.clone(), ok(json!([2]), None)]);
    assert_eq!(h.client.get("/x", &Query::new()).unwrap()["data"], json!([2]));
    let h = harness_with(vec![html.clone(), html], None, 1);
    assert_eq!(h.client.get("/x", &Query::new()).unwrap_err().message, "接口返回的不是合法 JSON");
}

#[test]
fn slows_down_when_quota_is_nearly_used() {
    let h = harness(vec![
        reply(200, &[("ratelimit-remaining", "0"), ("ratelimit-reset", "3")], json!({"success": true, "data": []})),
        reply(200, &[("ratelimit-remaining", "500"), ("ratelimit-reset", "3")], json!({"success": true, "data": []})),
        reply(200, &[("ratelimit-remaining", "1")], json!({"success": true, "data": []})),
        reply(200, &[("ratelimit-remaining", "1"), ("ratelimit-reset", "900")], json!({"success": true, "data": []})),
    ]);
    for _ in 0..4 {
        h.client.get("/x", &Query::new()).unwrap();
    }
    assert_eq!(h.sleeps(), vec![3.5, 1.5, 65.0]);
}

#[test]
fn maker_rebate_bps() {
    let tags = json!([{"name": "Crypto", "makerRebateBps": 2500}, {"name": "BTC", "makerRebateBps": 0}, {"name": "x"}]);
    let h = harness(vec![ok(json!([]), None), ok(json!([{"slug": "r", "tags": tags}]), None)]);
    assert_eq!(get_maker_rebate_bps(&h.client, SERIES).unwrap(), Some(2500));
    assert!(h.urls()[0].contains("/v1/series/btc-updown-5m/rounds?status=ACTIVE&first=1"));
    assert!(h.urls()[1].contains("status=ENDED"));
    let h = harness(vec![ok(json!([]), None), ok(json!([]), None)]);
    assert_eq!(get_maker_rebate_bps(&h.client, SERIES).unwrap(), None);
    let h = harness(vec![ok(json!([{"slug": "r", "tags": []}]), None)]);
    assert_eq!(get_maker_rebate_bps(&h.client, SERIES).unwrap(), Some(0));
    let h = harness(vec![ok(json!([{"slug": "r"}]), None)]);
    assert_eq!(get_maker_rebate_bps(&h.client, SERIES).unwrap(), Some(0));
}

#[test]
fn positions_are_requested_in_chunks_of_100() {
    let h = harness(vec![ok(json!([{"n": 1}]), None), ok(json!([{"n": 2}]), None)]);
    let ids: Vec<i64> = (0..150).collect();
    assert_eq!(collect(iter_positions(&h.client, ME, &ids)).unwrap(), vec![json!({"n": 1}), json!({"n": 2})]);
    let urls = h.urls();
    let joined = |range: std::ops::Range<i64>| range.map(|id| id.to_string()).collect::<Vec<_>>().join("%2C");
    assert!(urls[0].contains(&format!("marketIds={}&", joined(0..100))));
    assert!(urls[1].contains(&format!("marketIds={}&", joined(100..150))));
    assert!(urls[0].contains("includeLost=true&first=100"));
}

// --------------------------------------------------------------------------- //
// 限流
// --------------------------------------------------------------------------- //
const ORDERS_URL: &str = "https://api.example.invalid/v1/orders/matches?first=150";
const OTHER_URL: &str = "https://api.example.invalid/v1/account/0xabc";

/// 一个假时钟: "等待"只是把时间往前拨, 并记下等了多久。
fn fake_throttle(reserve: i64) -> (Arc<Throttle>, Arc<Mutex<Vec<f64>>>) {
    let now = Arc::new(Mutex::new(100.0f64));
    let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
    let (clock_now, sleep_now, log) = (now.clone(), now.clone(), sleeps.clone());
    let throttle = Throttle::new(reserve).with_clock(
        move || *clock_now.lock().unwrap(),
        move |seconds| {
            log.lock().unwrap().push((seconds * 1000.0).round() / 1000.0);
            *sleep_now.lock().unwrap() += seconds;
        },
    );
    (Arc::new(throttle), sleeps)
}

fn limits(status: u16, headers: &[(&str, &str)]) -> HttpReply {
    reply(status, headers, json!({})).unwrap()
}

#[test]
fn throttle_waits_for_the_next_window_when_budget_is_low() {
    let (throttle, sleeps) = fake_throttle(5);
    throttle.before(ORDERS_URL);
    assert!(sleeps.lock().unwrap().is_empty());
    throttle.after(ORDERS_URL, &limits(200, &[("ratelimit-remaining", "400"), ("ratelimit-reset", "30")]));
    throttle.before(ORDERS_URL);
    assert!(sleeps.lock().unwrap().is_empty());
    throttle.after(ORDERS_URL, &limits(200, &[("ratelimit-remaining", "5"), ("ratelimit-reset", "30")]));
    throttle.before(OTHER_URL); // 其他接口的额度是另算的
    assert!(sleeps.lock().unwrap().is_empty());
    throttle.before(ORDERS_URL);
    assert_eq!(*sleeps.lock().unwrap(), vec![30.5]);
    throttle.before(ORDERS_URL); // 窗口已过, 不再等
    assert_eq!(*sleeps.lock().unwrap(), vec![30.5]);
}

/// 排在后面的市场的后台补拉(yielding 里发的请求): 额度剩到 300 以下时等到下一个窗口(重新计数的秒数从 RateLimit 头的 t= 读),
/// 别的请求照常发; 额度的两份各算各的; 过了重新计数的时刻就不等了; 出了 yielding 恢复成照常发。
#[test]
fn background_requests_yield_when_the_budget_runs_low() {
    let (throttle, sleeps) = fake_throttle(5);
    throttle.after(ORDERS_URL, &limits(200, &[("ratelimit-remaining", "250"), ("ratelimit", "\"rpm\";r=250;t=18")]));
    throttle.before(ORDERS_URL); // 常用的市场、页面上的操作: 照常发
    assert!(sleeps.lock().unwrap().is_empty());
    crate::client::yielding(|| throttle.before(OTHER_URL)); // 其他接口的额度还没见过: 照常发
    assert!(sleeps.lock().unwrap().is_empty());
    crate::client::yielding(|| throttle.before(ORDERS_URL));
    assert_eq!(*sleeps.lock().unwrap(), vec![18.5], "剩 250 次, 等 18 秒以后重新计数");
    crate::client::yielding(|| throttle.before(ORDERS_URL)); // 已经过了重新计数的时刻
    assert_eq!(*sleeps.lock().unwrap(), vec![18.5]);
    throttle.after(ORDERS_URL, &limits(200, &[("ratelimit-remaining", "800"), ("ratelimit-reset", "40")]));
    crate::client::yielding(|| throttle.before(ORDERS_URL)); // 剩得多: 不用让
    assert_eq!(*sleeps.lock().unwrap(), vec![18.5]);
    throttle.after(ORDERS_URL, &limits(200, &[("ratelimit-remaining", "100"), ("ratelimit-reset", "40")]));
    throttle.before(ORDERS_URL); // 出了 yielding: 照常发
    assert_eq!(*sleeps.lock().unwrap(), vec![18.5]);
    assert_eq!(crate::client::yielding(|| 7), 7);
}

#[test]
fn throttle_handles_429_and_missing_headers() {
    let (throttle, sleeps) = fake_throttle(5);
    throttle.after(OTHER_URL, &limits(429, &[])); // 没有头信息时保守地等 5 秒
    throttle.before(OTHER_URL);
    assert_eq!(*sleeps.lock().unwrap(), vec![5.5]);
    throttle.after(OTHER_URL, &limits(200, &[])); // 正常响应没有头信息 -> 不限速
    throttle.after(OTHER_URL, &limits(200, &[("ratelimit-remaining", "abc")]));
    throttle.before(OTHER_URL);
    assert_eq!(*sleeps.lock().unwrap(), vec![5.5]);
    // 等待时间有上下限: 负数当 0, 最多 60 秒
    throttle.after(OTHER_URL, &limits(200, &[("ratelimit-remaining", "0"), ("ratelimit-reset", "-3")]));
    throttle.before(OTHER_URL);
    throttle.after(OTHER_URL, &limits(200, &[("ratelimit-remaining", "0"), ("ratelimit-reset", "900")]));
    throttle.before(OTHER_URL);
    assert_eq!(*sleeps.lock().unwrap(), vec![5.5, 0.5, 60.5]);
    assert_eq!((Throttle::bucket(ORDERS_URL), Throttle::bucket(OTHER_URL)), (0, 1));
}

#[test]
fn throttled_transport_paces_every_request() {
    let (throttle, sleeps) = fake_throttle(5);
    let sent: Sent = Arc::default();
    let low = || reply(200, &[("ratelimit-remaining", "0"), ("ratelimit-reset", "2")], json!({}));
    let inner = FakeHttp { responses: Mutex::new(vec![low(), low(), Err("断了".to_string())].into()), sent: sent.clone() };
    let http = Throttled { inner, throttle };
    assert_eq!(http.get(ORDERS_URL, &[], 5.0).unwrap().status, 200);
    http.get(ORDERS_URL, &[], 5.0).unwrap();
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert_eq!(*sleeps.lock().unwrap(), vec![2.5]);
    // 连不上的请求原样报错(之前那次回答留下的等待照旧)
    assert_eq!(http.get(ORDERS_URL, &[], 5.0).unwrap_err(), "断了");
    assert_eq!(*sleeps.lock().unwrap(), vec![2.5, 2.5]);
}

// --------------------------------------------------------------------------- //
// 一页只留原文, 一条一条解析
// --------------------------------------------------------------------------- //
fn raw(body: &str) -> Result<HttpReply, String> {
    Ok(HttpReply { status: 200, headers: Vec::new(), body: body.as_bytes().to_vec() })
}

/// 整页解析的做法(改成逐条解析之前就是这样): "data" 是数组就取它, 不是就当作没有。
fn whole_page_items(body: &str) -> Vec<Value> {
    let mut payload: Value = serde_json::from_str(body.strip_prefix('\u{feff}').unwrap_or(body)).unwrap();
    match payload.get_mut("data").map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn first_page(h: &Harness) -> Result<Vec<Value>, ApiError> {
    collect(paginate(&h.client, "/x", Query::new(), PAGE_SIZE))
}

#[test]
fn items_parsed_one_by_one_equal_the_whole_page_parse() {
    let bodies = [
        // 平常的样子: 嵌套的对象、各种数字、转义和非 ASCII 字符、记号之间的空白
        concat!(
            "{\"success\": true, \"cursor\": null,\n \"data\": [ {\"id\": 7, \"market\": {\"title\": \"涨\\u8dcc \\ud83d\\ude00 \\\"q\\\" \\\\\", ",
            "\"variantData\": {\"startPrice\": 97123.45, \"x\": [1, [2, {\"y\": null}]]}}, \"amount\": \"1000000000000000000\"},\n",
            "  2, -0.0, 1.5e3, 0.1, 18446744073709551615, -9223372036854775808, 123456789012345678901234567890, ",
            "\"x\", \"\", null, true, false, [1, 2], [], {} ] }"
        ),
        "\u{feff}{\"data\":[{\"a\":1},{\"a\":2}]}",
        "{\"data\":[]}",
        "{\"success\":true}",
        "{\"data\":null}",
        "{\"data\":{\"not\":[\"a\",\"list\"]}}",
        "{\"data\":\"text\"}",
        "{\"data\":12}",
        "{\"data\":false}",
        // 同名的键以后一个为准
        "{\"data\":[1],\"data\":[2,3]}",
        "{\"data\":[1],\"data\":\"x\"}",
        "{\"data\":{},\"data\":[4]}",
        // 只认最外层的 "data"
        "{\"other\":{\"data\":[9]},\"data\":[{\"data\":[8]}]}",
        // 最外层不是对象
        "[1,2,3]",
        "[{\"data\":[1]}]",
        "\"text\"",
        "12.5",
        "null",
        "true",
    ];
    for body in bodies {
        let expected = whole_page_items(body);
        let h = harness(vec![raw(body)]);
        assert_eq!(first_page(&h).unwrap(), expected, "{body}");
        assert_eq!(h.client.requests(), 1, "{body}");
        // 先拿原文、过后再解析, 也是一样的
        let h = harness(vec![raw(body)]);
        let mut sizes = Vec::new();
        let texts: Vec<Box<RawValue>> = paginate(&h.client, "/x", Query::new(), PAGE_SIZE)
            .on_page(|_, size| sizes.push(size))
            .raw()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(texts.iter().map(|text| parse_item(text).unwrap()).collect::<Vec<_>>(), expected, "{body}");
        assert_eq!(sizes, vec![expected.len()], "{body}");
    }
}

#[test]
fn the_text_of_each_item_is_kept_as_sent() {
    let h = harness(vec![raw("{\"data\": [ {\"a\" : 1.50,\n\"b\":\"\\u6da8\"} , 2 ], \"cursor\": \"c1\"}"), raw("{\"data\":[\"three\"]}")]);
    let texts: Vec<String> =
        paginate(&h.client, "/x", Query::new(), PAGE_SIZE).raw().map(|text| text.unwrap().get().to_string()).collect();
    assert_eq!(texts, vec!["{\"a\" : 1.50,\n\"b\":\"\\u6da8\"}", "2", "\"three\""]);
    assert_eq!(h.client.requests(), 2);
}

#[test]
fn cursor_of_a_page() {
    // 有游标(不管写成字符串还是数字)就接着翻; 空的、0、false、null 都算到头了
    for (cursor, after) in [("\"c1\"", Some("after=c1")), ("7", Some("after=7")), ("\"\"", None), ("0", None), ("false", None), ("null", None)] {
        let first = format!("{{\"cursor\":{cursor},\"data\":[1]}}");
        let h = harness(vec![raw(&first), raw("{\"data\":[2]}")]);
        let items = first_page(&h).unwrap();
        match after {
            Some(after) => {
                assert_eq!(items, vec![json!(1), json!(2)], "{cursor}");
                assert!(h.urls()[1].ends_with(after), "{cursor}: {}", h.urls()[1]);
            }
            None => {
                assert_eq!(items, vec![json!(1)], "{cursor}");
                assert_eq!(h.client.requests(), 1, "{cursor}");
            }
        }
    }
    // 同名的键以后一个为准
    let h = harness(vec![raw("{\"cursor\":\"c1\",\"data\":[1],\"cursor\":null}"), raw("{\"data\":[2]}")]);
    assert_eq!(first_page(&h).unwrap(), vec![json!(1)]);
    let h = harness(vec![raw("{\"cursor\":null,\"data\":[1],\"cursor\":\"c2\"}"), raw("{\"data\":[2]}")]);
    assert_eq!(first_page(&h).unwrap(), vec![json!(1), json!(2)]);
    assert!(h.urls()[1].ends_with("after=c2"));
    // 这一页没有数据, 有游标也不翻了
    let h = harness(vec![raw("{\"cursor\":\"c1\",\"data\":{}}"), raw("{\"data\":[2]}")]);
    assert_eq!(first_page(&h).unwrap(), Vec::<Value>::new());
    assert_eq!(h.client.requests(), 1);
}

#[test]
fn a_page_the_api_refuses_or_garbles() {
    // 接口明说失败了: 报它给的原因, 不重试
    let h = harness(vec![raw("{\"success\":false,\"message\":\"nope\",\"data\":[1]}")]);
    let failure = first_page(&h).unwrap_err();
    assert_eq!((failure.status, failure.message.as_str()), (200, "HTTP 200: 接口请求失败 — nope"));
    assert_eq!(h.client.requests(), 1);
    // "success" 写的不是 false 就不算失败; 同名的键以后一个为准
    for body in [
        "{\"success\":null,\"data\":[1]}",
        "{\"success\":0,\"data\":[1]}",
        "{\"success\":\"false\",\"data\":[1]}",
        "{\"success\":false,\"data\":[1],\"success\":true}",
    ] {
        let h = harness(vec![raw(body)]);
        assert_eq!(first_page(&h).unwrap(), vec![json!(1)], "{body}");
    }
    let h = harness(vec![raw("{\"success\":true,\"data\":[1],\"success\":false}")]);
    assert_eq!(first_page(&h).unwrap_err().status, 200);
    // 回答不是合法的 JSON(网页、半截的、多了少了东西的、空的): 等一等再试, 一直不行才报错
    for bad in [
        "<html>",
        "",
        "{\"data\":[{\"a\":1},{\"b\":",
        "{\"data\":[1,]}",
        "{\"data\":[1 2]}",
        "{\"data\":[1]} x",
        "{\"data\":[\"\\q\"]}",
        "{\"data\":[{\"a\":01}]}",
        "{\"data\":[1],\"more\":tru}",
        "{\"data\":{\"a\":}}",
    ] {
        assert!(serde_json::from_str::<Value>(bad).is_err(), "{bad}");
        let h = harness(vec![raw(bad), raw("{\"data\":[2]}")]);
        assert_eq!(first_page(&h).unwrap(), vec![json!(2)], "{bad}");
        assert_eq!((h.client.requests(), h.sleeps()), (2, vec![1.0]), "{bad}");
        let h = harness_with(vec![raw(bad), raw(bad)], None, 1);
        let failure = first_page(&h).unwrap_err();
        assert_eq!((failure.status, failure.message.as_str()), (200, "接口返回的不是合法 JSON"), "{bad}");
        assert_eq!(h.client.requests(), 2, "{bad}");
    }
}

#[test]
fn an_item_that_cannot_be_read_ends_the_listing() {
    // 写法没问题, 只是数字大得存不下: 检查整页的写法时看不出来, 轮到这一条才知道
    let body = "{\"cursor\":\"c1\",\"data\":[1,{\"n\":1e999},3]}";
    assert!(serde_json::from_str::<Value>(body).is_err());
    let h = harness(vec![raw(body), raw("{\"data\":[4]}")]);
    let mut pages = paginate(&h.client, "/x", Query::new(), PAGE_SIZE);
    assert_eq!(pages.next().unwrap().unwrap(), json!(1));
    let failure = pages.next().unwrap().unwrap_err();
    assert_eq!((failure.status, failure.message.as_str()), (200, "接口返回的不是合法 JSON"));
    assert!(pages.next().is_none(), "出错以后不再往下给, 也不去拿下一页");
    assert_eq!(h.client.requests(), 1);
}

#[test]
fn any_api_can_be_listed_page_by_page() {
    /// 只会 `get` 的接口(测试里假的接口都是这样)。
    struct Canned;
    impl Api for Canned {
        fn get(&self, _path: &str, query: &Query) -> Result<Value, ApiError> {
            Ok(match query.get("after") {
                None => json!({"success": true, "cursor": "c1", "data": [{"n": 1.5, "big": 18446744073709551615u64, "s": "涨\"\\\n"}, 2]}),
                Some(_) => json!({"data": [[3]], "cursor": null}),
            })
        }
    }
    let mut pages = Vec::new();
    let items = collect(paginate(&Canned, "/x", Query::new(), PAGE_SIZE).on_page(|page, size| pages.push((page, size))));
    assert_eq!(items.unwrap(), vec![json!({"n": 1.5, "big": 18446744073709551615u64, "s": "涨\"\\\n"}), json!(2), json!([3])]);
    assert_eq!(pages, vec![(1, 2), (2, 1)]);
}

/// 启动以后接口通没通过: 没通的时候说得出多久了、为什么, 第一次重试之前就知道; 通过一次以后就不再说了。
#[test]
fn the_first_answer_ends_the_silence() {
    let why = |client: &PredictClient| client.silent().map(|silence| silence.reason.unwrap_or_else(|| "没有回应".into()));
    // 连不上、服务器报错、限流、超时、回的不是 JSON、明说失败: 都不算通
    let answers = vec![
        Err("连接被拒绝".into()),
        reply(502, &[], json!({"message": "boom"})),
        reply(429, &[], json!({})),
        reply(408, &[], json!({})),
        raw("<html>"),
        raw("{\"success\":false,\"message\":\"维护中\"}"),
    ];
    let times = answers.len();
    let h = harness_with(answers, None, 0);
    assert_eq!(h.client.silent(), None, "还没问过");
    let ask = |_| {
        h.client.get("/x", &Query::new()).unwrap_err();
        why(&h.client).unwrap()
    };
    let said: Vec<String> = (0..times).map(ask).collect();
    assert!(said[0] == "网络请求失败: 连接被拒绝" && said[1].contains("502") && said[2].contains("429") && said[3].contains("408"), "{said:?}");
    assert!(said[4] == "接口返回的不是合法 JSON" && said[5].contains("维护中"), "{said:?}");

    // 报 4xx 的是通了(没有这一轮、Key 被拒绝, 另外有人管); 正常回答也是。以后再出错不算"启动以后没连上"
    for answer in [reply(404, &[], json!({})), reply(401, &[], json!({})), ok(json!([]), None)] {
        let h = harness_with(vec![Err("连接被拒绝".into()), answer], None, 1);
        let _ = h.client.get("/x", &Query::new());
        assert_eq!(why(&h.client), None);
    }
    let h = harness_with(vec![ok(json!([]), None), Err("断了".into())], None, 0);
    h.client.get("/x", &Query::new()).unwrap();
    h.client.get("/x", &Query::new()).unwrap_err();
    assert_eq!(why(&h.client), None);
}

/// 只坏了成交接口: 别的接口通了也照样说得出来, 成交接口通了才算完; 还没问过成交的不算。
#[test]
fn trades_can_be_silent_alone() {
    let down = || reply(500, &[], json!({"message": "boom"}));
    let h = harness_with(vec![down(), ok(json!([]), None), down(), ok(json!([]), None)], None, 0);
    let ask = |path: &str| {
        let _ = h.client.get(path, &Query::new());
        h.client.silent().map(|silence| (silence.trades_only, silence.reason.is_some()))
    };
    assert_eq!(ask("/orders/matches"), Some((false, true)), "别的接口还没问过: 不知道是不是只坏了成交接口");
    assert_eq!(ask("/categories/x"), Some((true, true)));
    assert_eq!(ask("/orders/matches"), Some((true, true)));
    assert_eq!(ask("/orders/matches"), None);
}

/// 请求发出去一直没有回应: 也说得出来(还没有原因), 不用等它超时。
#[test]
fn silence_is_known_while_the_first_request_hangs() {
    struct Hanging(Mutex<std::sync::mpsc::Receiver<()>>, std::sync::mpsc::Sender<()>);
    impl Http for Hanging {
        fn get(&self, _url: &str, _headers: &[(&str, String)], _timeout: f64) -> Result<HttpReply, String> {
            self.1.send(()).unwrap();
            self.0.lock().unwrap().recv().unwrap();
            ok(json!([]), None)
        }
    }
    let ((release, held), (arrived, arrival)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
    let client = PredictClient::new("https://api.example.invalid", None, Box::new(Hanging(Mutex::new(held), arrived)));
    std::thread::scope(|scope| {
        let asking = scope.spawn(|| client.get("/x", &Query::new()).unwrap());
        arrival.recv().unwrap();
        let silence = client.silent().unwrap();
        assert!(silence.reason.is_none() && silence.lasted < 60.0);
        release.send(()).unwrap();
        asking.join().unwrap();
    });
    assert_eq!(client.silent(), None);
}

#[test]
fn throttled_get_aborts_without_http_call_when_stopped() {
    let sent: Sent = Arc::default();
    let http = FakeHttp { responses: Mutex::new(vec![ok(json!([]), None)].into()), sent: sent.clone() };
    let throttle = Arc::new(Throttle::new(5).with_clock(|| 0.0, |_| {}));
    throttle.stop();
    let throttled = Throttled { inner: http, throttle };
    let err = throttled.get("https://api.example.invalid/v1/orders/matches", &[], 5.0).unwrap_err();
    assert_eq!(err, "请求已取消");
    assert!(sent.lock().unwrap().is_empty(), "停止后不应再触发真实 HTTP 请求");
}
