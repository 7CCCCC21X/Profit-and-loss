//! Predict REST API 的只读客户端: 轮次、订单簿、结算结果。
//!
//! 每个请求只发一次, 重试和限流等待交给调用方决定(订单簿过时了就没有再拿的意义)。

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::book::{Book, Outcome};

pub const MAINNET_URL: &str = "https://api.predict.fun";
pub const TESTNET_URL: &str = "https://api-testnet.predict.fun";
pub const DEFAULT_SERIES: &str = "btc-updown-5m";
pub const USER_AGENT: &str = "predict-pnl/1.0";

/// 接口报错, 或者请求没发出去。
#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    /// HTTP 状态码; 0 表示网络层面的失败(连不上、超时、回的不是 JSON)
    pub status: u16,
    pub message: String,
    /// 限流时接口说的"多少秒后额度恢复"
    pub reset: Option<f64>,
}

impl ApiError {
    pub fn network(message: impl Into<String>) -> ApiError {
        ApiError { status: 0, message: message.into(), reset: None }
    }

    /// 等一等再试有没有用。401/403/404 这些再试也一样。
    pub fn is_transient(&self) -> bool {
        matches!(self.status, 0 | 429 | 500 | 502 | 503 | 504)
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

/// 一次成功的回答: JSON 正文, 加上响应头里的限流额度。
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub body: Value,
    /// 这个限流窗口里还剩几次
    pub remaining: Option<u32>,
    /// 多少秒后窗口重置
    pub reset: Option<f64>,
}

/// 发请求的那一层。录制器只认这个接口, 测试里换成假的。
pub trait Transport: Send + Sync {
    /// `path` 是 /v1 之后的部分, 带查询串, 例如 `/markets/123/orderbook`。
    fn get(&self, path: &str, timeout: Duration) -> Result<Reply, ApiError>;
}

/// 真正走 HTTPS 的客户端。
pub struct Client {
    agent: ureq::Agent,
    base: String,
    api_key: Option<String>,
}

/// 建一个发 HTTPS 请求用的 ureq 客户端。`use_env_proxy`: 是否按 HTTPS_PROXY 等环境变量走代理。
pub fn build_agent(use_env_proxy: bool) -> Result<ureq::Agent, String> {
    let mut tls = ureq::tls::TlsConfig::builder();
    // 设了 SSL_CERT_FILE 就只信那个文件里的根证书(公司代理、抓包工具之类), 否则用内置的根证书
    if let Some(path) = std::env::var_os("SSL_CERT_FILE").filter(|path| !path.is_empty()) {
        let pem = std::fs::read(&path)
            .map_err(|err| format!("读不了 SSL_CERT_FILE 指向的证书文件 {}: {err}", path.to_string_lossy()))?;
        let certs: Vec<_> = ureq::tls::parse_pem(&pem)
            .filter_map(|item| match item {
                Ok(ureq::tls::PemItem::Certificate(cert)) => Some(cert),
                _ => None,
            })
            .collect();
        if certs.is_empty() {
            return Err(format!("SSL_CERT_FILE 指向的文件里没有证书: {}", path.to_string_lossy()));
        }
        tls = tls.root_certs(ureq::tls::RootCerts::Specific(Arc::new(certs)));
    }
    let mut config = ureq::Agent::config_builder()
        .tls_config(tls.build())
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .max_idle_connections_per_host(24);
    if !use_env_proxy {
        config = config.proxy(None);
    }
    Ok(config.build().into())
}

impl Client {
    /// `use_env_proxy`: 是否按 HTTPS_PROXY 等环境变量走代理。
    pub fn new(base_url: &str, api_key: Option<String>, use_env_proxy: bool) -> Result<Client, String> {
        Ok(Client {
            agent: build_agent(use_env_proxy)?,
            base: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.map(|key| key.trim().to_string()).filter(|key| !key.is_empty()),
        })
    }
}

fn header_number(headers: &ureq::http::HeaderMap, name: &str) -> Option<f64> {
    headers.get(name)?.to_str().ok()?.trim().parse::<f64>().ok().filter(|value| value.is_finite())
}

/// 把 HTTP 错误说成人话。`detail` 是接口自己给的说明。
pub fn error_message(status: u16, detail: &str) -> String {
    let hint = match status {
        401 => "API Key 无效或缺失(主网每个请求都需要 x-api-key)",
        403 => "没有权限访问该接口",
        404 => "资源不存在",
        429 => "请求过于频繁, 已超出限流额度",
        _ => "接口请求失败",
    };
    if detail.is_empty() {
        format!("HTTP {status}: {hint}")
    } else {
        format!("HTTP {status}: {hint} — {detail}")
    }
}

impl Transport for Client {
    fn get(&self, path: &str, timeout: Duration) -> Result<Reply, ApiError> {
        let url = format!("{}/v1{}", self.base, path);
        let mut request = self
            .agent
            .get(&url)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("accept", "application/json");
        if let Some(key) = &self.api_key {
            request = request.header("x-api-key", key);
        }
        let mut response = request.call().map_err(|err| ApiError::network(format!("网络请求失败: {err}")))?;
        let status = response.status().as_u16();
        let remaining = header_number(response.headers(), "ratelimit-remaining").map(|value| value.max(0.0) as u32);
        let reset = header_number(response.headers(), "ratelimit-reset").map(|value| value.max(0.0));
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|err| ApiError { status: 0, message: format!("响应没读完: {err}"), reset })?;
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        if status != 200 {
            let detail = match &parsed {
                Some(body) => body["message"].as_str().or_else(|| body["error"].as_str()).unwrap_or("").to_string(),
                None => text.chars().take(200).collect::<String>().trim().to_string(),
            };
            return Err(ApiError { status, message: error_message(status, &detail), reset });
        }
        let body = parsed.ok_or_else(|| ApiError { status: 0, message: "接口返回的不是合法 JSON".into(), reset })?;
        if body["success"].as_bool() == Some(false) {
            let detail = body["message"].as_str().or_else(|| body["error"].as_str()).unwrap_or("");
            return Err(ApiError { status, message: error_message(status, detail), reset });
        }
        Ok(Reply { body, remaining, reset })
    }
}

/// 一轮的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoundResult {
    Up,
    Down,
    /// 开始价与结束价相同, 两个方向各兑 0.5
    Tie,
}

impl RoundResult {
    pub fn code(self) -> &'static str {
        match self {
            RoundResult::Up => "up",
            RoundResult::Down => "down",
            RoundResult::Tie => "tie",
        }
    }

    pub fn from_code(code: &str) -> Option<RoundResult> {
        match code {
            "up" => Some(RoundResult::Up),
            "down" => Some(RoundResult::Down),
            "tie" => Some(RoundResult::Tie),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RoundResult::Up => "Up",
            RoundResult::Down => "Down",
            RoundResult::Tie => "平局",
        }
    }

    /// 结算后某个方向每份能兑回多少 USDT。
    pub fn payout(self, outcome: Outcome) -> f64 {
        match (self, outcome) {
            (RoundResult::Tie, _) => 0.5,
            (RoundResult::Up, Outcome::Up) | (RoundResult::Down, Outcome::Down) => 1.0,
            _ => 0.0,
        }
    }
}

/// 一轮(系列里的一个分类)里录制和分析要用到的信息。
#[derive(Clone, Debug, PartialEq)]
pub struct RoundInfo {
    pub slug: String,
    /// 开始、结束时间(Unix 秒)
    pub start: i64,
    pub end: i64,
    pub market_id: i64,
    pub title: String,
    /// 价格的小数位数
    pub precision: u8,
    /// 吃单手续费(万分比); 接口没给(或者给的不是数)是 `None` —— 和明确给了 0 不一样
    pub fee_bps: Option<u32>,
    pub status: String,
    pub trading_status: String,
    /// 标的在开始、结束时的价格
    pub start_price: Option<f64>,
    pub end_price: Option<f64>,
    pub result: Option<RoundResult>,
}

/// `2026-12-03T08:40:00.000Z` 这样的时间串 -> Unix 秒。
pub fn parse_time(text: &str) -> Option<i64> {
    text.trim().parse::<jiff::Timestamp>().ok().map(|moment| moment.as_second())
}

/// 轮次的 slug 形如 btc-updown-5m-1796263800, 末尾是开始时间。
pub fn start_from_slug(slug: &str) -> Option<i64> {
    let digits = slug.rsplit('-').next()?;
    if !(9..=11).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok().filter(|stamp| (1_500_000_000..4_102_444_800).contains(stamp))
}

fn market_result(market: &Value) -> Option<RoundResult> {
    if !market["status"].as_str().is_some_and(|status| status.eq_ignore_ascii_case("RESOLVED")) {
        return None;
    }
    let won = |index: i64| {
        market["outcomes"].as_array().is_some_and(|outcomes| {
            outcomes.iter().any(|outcome| {
                outcome["indexSet"].as_i64() == Some(index)
                    && outcome["status"].as_str().is_some_and(|status| status.eq_ignore_ascii_case("WON"))
            })
        })
    };
    // 平局时接口把两个方向都标成 WON, 链上每份各兑 0.5
    match (won(1), won(2)) {
        (true, true) => Some(RoundResult::Tie),
        (true, false) => Some(RoundResult::Up),
        (false, true) => Some(RoundResult::Down),
        (false, false) => None,
    }
}

impl RoundInfo {
    /// 从接口的分类对象(带 markets)里取。`interval` 是系列的每轮时长, 接口没给结束时间时用它推。
    pub fn from_category(category: &Value, interval: i64) -> Option<RoundInfo> {
        let slug = category["slug"].as_str()?.to_string();
        let market = category["markets"].as_array()?.first()?;
        let market_id = market["id"].as_i64()?;
        let start = category["startsAt"].as_str().and_then(parse_time).or_else(|| start_from_slug(&slug))?;
        let end = category["endsAt"].as_str().and_then(parse_time).filter(|end| *end > start).unwrap_or(start + interval);
        let variant = &market["variantData"];
        let price = |name: &str| variant[name].as_f64().or_else(|| market[name].as_f64()).filter(|value| value.is_finite());
        Some(RoundInfo {
            slug,
            start,
            end,
            market_id,
            title: market["title"].as_str().or_else(|| market["question"].as_str()).unwrap_or("").to_string(),
            precision: market["decimalPrecision"].as_u64().filter(|digits| (1..=4).contains(digits)).unwrap_or(2) as u8,
            fee_bps: fee_rate(&market["feeRateBps"]),
            status: market["status"].as_str().unwrap_or("").to_string(),
            trading_status: market["tradingStatus"].as_str().unwrap_or("").to_string(),
            start_price: price("startPrice"),
            end_price: price("endPrice"),
            result: market_result(market),
        })
    }
}

/// 市场的吃单费率(万分比): 数(200、200.0)和写成数的字("200")都认, 超过 10000 的按 10000; 没给、null、负数、
/// 认不出来的是 `None`(不知道), 不当成 0 —— 当成 0 的话回测就把手续费算没了。
pub fn fee_rate(value: &Value) -> Option<u32> {
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    (number.is_finite() && number >= 0.0).then(|| number.round().min(10_000.0) as u32)
}

/// 订单簿接口的一次回答。
#[derive(Clone, Debug, PartialEq)]
pub struct BookReply {
    pub book: Book,
    /// 订单簿最后一次变动的时间(毫秒, 服务器的钟)
    pub updated_ms: i64,
    pub remaining: Option<u32>,
    pub reset: Option<f64>,
}

/// 系列的每轮时长(秒)。
pub fn fetch_interval(transport: &dyn Transport, series: &str, timeout: Duration) -> Result<i64, ApiError> {
    let reply = transport.get(&format!("/series/{series}"), timeout)?;
    reply.body["data"]["intervalSeconds"]
        .as_i64()
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| ApiError::network(format!("系列 {series} 没有给出每轮的时长")))
}

/// 还没结束的轮次, 按开始时间排: 第一个是正在进行的, 后面是接下来的几轮。
pub fn fetch_upcoming(
    transport: &dyn Transport,
    series: &str,
    interval: i64,
    count: usize,
    timeout: Duration,
) -> Result<Vec<RoundInfo>, ApiError> {
    let reply = transport.get(&format!("/series/{series}/rounds?first={count}"), timeout)?;
    Ok(rounds_of(&reply.body, interval))
}

/// 已经结束的轮次, 新的在前(带结算结果)。
pub fn fetch_ended(
    transport: &dyn Transport,
    series: &str,
    interval: i64,
    count: usize,
    timeout: Duration,
) -> Result<Vec<RoundInfo>, ApiError> {
    let reply = transport.get(&format!("/series/{series}/rounds?status=ENDED&first={count}"), timeout)?;
    Ok(rounds_of(&reply.body, interval))
}

fn rounds_of(body: &Value, interval: i64) -> Vec<RoundInfo> {
    body["data"]
        .as_array()
        .map(|items| items.iter().filter_map(|item| RoundInfo::from_category(item, interval)).collect())
        .unwrap_or_default()
}

/// 按 slug 查某一轮。
pub fn fetch_round(
    transport: &dyn Transport,
    slug: &str,
    interval: i64,
    timeout: Duration,
) -> Result<Option<RoundInfo>, ApiError> {
    match transport.get(&format!("/categories/{slug}"), timeout) {
        Ok(reply) => Ok(RoundInfo::from_category(&reply.body["data"], interval)),
        Err(err) if err.status == 404 => Ok(None),
        Err(err) => Err(err),
    }
}

/// 某个市场此刻的订单簿。
pub fn fetch_book(
    transport: &dyn Transport,
    market_id: i64,
    precision: u8,
    timeout: Duration,
) -> Result<BookReply, ApiError> {
    let reply = transport.get(&format!("/markets/{market_id}/orderbook"), timeout)?;
    let data = &reply.body["data"];
    let book = Book::from_json(data, precision).map_err(|err| ApiError::network(err.to_string()))?;
    Ok(BookReply {
        book,
        updated_ms: data["updateTimestampMs"].as_i64().unwrap_or(0),
        remaining: reply.remaining,
        reset: reply.reset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn category(status: &str, outcomes: [Option<&str>; 2]) -> Value {
        json!({
            "id": 867676,
            "slug": "btc-updown-5m-1796286900",
            "startsAt": "2026-12-03T08:35:00.000Z",
            "endsAt": "2026-12-03T08:40:00.000Z",
            "status": "OPEN",
            "markets": [{
                "id": 4982180,
                "title": "Bitcoin Up or Down - December 3, 3:35AM-3:40AM ET",
                "decimalPrecision": 2,
                "feeRateBps": 200,
                "status": status,
                "tradingStatus": "OPEN",
                "outcomes": [
                    {"indexSet": 1, "name": "Up", "status": outcomes[0]},
                    {"indexSet": 2, "name": "Down", "status": outcomes[1]},
                ],
                "variantData": {"startPrice": 56029.205, "endPrice": null},
            }],
        })
    }

    #[test]
    fn reads_a_round_from_a_category() {
        let info = RoundInfo::from_category(&category("REGISTERED", [None, None]), 300).unwrap();
        assert_eq!(info.slug, "btc-updown-5m-1796286900");
        assert_eq!((info.start, info.end), (1796286900, 1796287200));
        assert_eq!((info.market_id, info.precision, info.fee_bps), (4982180, 2, Some(200)));
        assert_eq!(info.start_price, Some(56029.205));
        assert_eq!(info.end_price, None);
        assert_eq!(info.result, None);
        assert_eq!(info.status, "REGISTERED");
    }

    #[test]
    fn a_missing_fee_is_unknown_not_zero() {
        // 数和写成数的字都认; 明确给了 0 就是 0
        for (raw, expected) in [(json!(200), Some(200)), (json!(200.0), Some(200)), (json!("200"), Some(200)), (json!(" 150 "), Some(150)), (json!(0), Some(0))] {
            assert_eq!(fee_rate(&raw), expected, "{raw}");
        }
        assert_eq!(fee_rate(&json!(20_000)), Some(10_000), "超过 100% 的按 100%");
        // 没给、null、负数、认不出来的: 不知道
        for raw in [Value::Null, json!(-1), json!("x"), json!(""), json!([200]), json!({"bps": 200}), json!(true)] {
            assert_eq!(fee_rate(&raw), None, "{raw}");
        }
        let mut raw = category("REGISTERED", [None, None]);
        raw["markets"][0].as_object_mut().unwrap().remove("feeRateBps");
        assert_eq!(RoundInfo::from_category(&raw, 300).unwrap().fee_bps, None);
        raw["markets"][0]["feeRateBps"] = json!("200");
        assert_eq!(RoundInfo::from_category(&raw, 300).unwrap().fee_bps, Some(200));
    }

    #[test]
    fn falls_back_to_the_slug_for_times() {
        let mut raw = category("REGISTERED", [None, None]);
        raw.as_object_mut().unwrap().remove("startsAt");
        raw.as_object_mut().unwrap().remove("endsAt");
        let info = RoundInfo::from_category(&raw, 300).unwrap();
        assert_eq!((info.start, info.end), (1796286900, 1796287200));
        raw["slug"] = json!("something-else");
        assert_eq!(RoundInfo::from_category(&raw, 300), None);
        assert_eq!(RoundInfo::from_category(&json!({"slug": "btc-updown-5m-1796286900", "markets": []}), 300), None);
    }

    #[test]
    fn results_come_from_the_outcomes() {
        let result = |status, outcomes| RoundInfo::from_category(&category(status, outcomes), 300).unwrap().result;
        assert_eq!(result("RESOLVED", [Some("WON"), Some("LOST")]), Some(RoundResult::Up));
        assert_eq!(result("RESOLVED", [Some("LOST"), Some("WON")]), Some(RoundResult::Down));
        assert_eq!(result("RESOLVED", [Some("WON"), Some("WON")]), Some(RoundResult::Tie));
        assert_eq!(result("RESOLVED", [None, None]), None);
        assert_eq!(result("REGISTERED", [Some("WON"), Some("LOST")]), None, "没结算就不算数");
        assert_eq!(RoundResult::Up.payout(Outcome::Up), 1.0);
        assert_eq!(RoundResult::Up.payout(Outcome::Down), 0.0);
        assert_eq!(RoundResult::Tie.payout(Outcome::Down), 0.5);
        for result in [RoundResult::Up, RoundResult::Down, RoundResult::Tie] {
            assert_eq!(RoundResult::from_code(result.code()), Some(result));
        }
    }

    #[test]
    fn slug_times() {
        assert_eq!(start_from_slug("btc-updown-5m-1796263800"), Some(1796263800));
        assert_eq!(start_from_slug("btc-updown-5m"), None);
        assert_eq!(start_from_slug("abc-123"), None);
        assert_eq!(start_from_slug("abc-99999999999"), None);
        assert_eq!(parse_time("2026-12-03T08:40:00.000Z"), Some(1796287200));
        assert_eq!(parse_time("2026-12-03T16:40:00+08:00"), Some(1796287200));
        assert_eq!(parse_time("nonsense"), None);
    }

    /// 只回一次话的本地 HTTP 服务, 把收到的请求头交回来。
    fn serve_once(status_line: &'static str, headers: &'static str, body: &'static str) -> (String, mpsc::Receiver<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                lines.push(line.trim_end().to_string());
            }
            let _ = sender.send(lines);
            let reply = format!(
                "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        });
        (address, receiver)
    }

    #[test]
    fn client_sends_the_key_and_reads_the_budget() {
        let (address, seen) = serve_once(
            "200 OK",
            "RateLimit-Remaining: 1898\r\nRateLimit-Reset: 25\r\n",
            r#"{"success":true,"data":{"marketId":7,"updateTimestampMs":1796286995832,"bids":[[0.62,928.88]],"asks":[[0.63,320]]}}"#,
        );
        let client = Client::new(&format!("{address}/"), Some(" secret-key ".into()), false).unwrap();
        let reply = fetch_book(&client, 7, 2, Duration::from_secs(5)).unwrap();
        assert_eq!(reply.updated_ms, 1796286995832);
        assert_eq!(reply.book.best_bid().unwrap().tick, 62);
        assert_eq!((reply.remaining, reply.reset), (Some(1898), Some(25.0)));
        let lines = seen.recv().unwrap();
        assert_eq!(lines[0], "GET /v1/markets/7/orderbook HTTP/1.1");
        let header = |name: &str| {
            lines.iter().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim().to_string())
            })
        };
        assert_eq!(header("x-api-key").as_deref(), Some("secret-key"));
        assert_eq!(header("user-agent").as_deref(), Some(USER_AGENT));
    }

    #[test]
    fn client_explains_errors() {
        let (address, _seen) = serve_once(
            "429 Too Many Requests",
            "RateLimit-Remaining: 0\r\nRateLimit-Reset: 17\r\n",
            r#"{"success":false,"code":429,"error":"too_many_requests","message":"Rate limit exceeded"}"#,
        );
        let client = Client::new(&address, None, false).unwrap();
        let err = client.get("/markets/7/orderbook", Duration::from_secs(5)).unwrap_err();
        assert_eq!((err.status, err.reset), (429, Some(17.0)));
        assert!(err.message.contains("请求过于频繁") && err.message.contains("Rate limit exceeded"), "{}", err.message);
        assert!(err.is_transient());

        let (address, _seen) = serve_once("401 Unauthorized", "", r#"{"success":false,"message":"invalid api key"}"#);
        let err = Client::new(&address, None, false).unwrap().get("/x", Duration::from_secs(5)).unwrap_err();
        assert_eq!(err.status, 401);
        assert!(err.message.contains("API Key 无效或缺失"));
        assert!(!err.is_transient());

        let (address, _seen) = serve_once("200 OK", "", "<html>not json</html>");
        let err = Client::new(&address, None, false).unwrap().get("/x", Duration::from_secs(5)).unwrap_err();
        assert_eq!(err.status, 0);

        let (address, _seen) = serve_once("200 OK", "", r#"{"success":false,"message":"nope"}"#);
        let err = Client::new(&address, None, false).unwrap().get("/x", Duration::from_secs(5)).unwrap_err();
        assert!(err.message.contains("nope"));

        // 连不上
        let err = Client::new("http://127.0.0.1:9", None, false).unwrap().get("/x", Duration::from_secs(2)).unwrap_err();
        assert_eq!(err.status, 0);
        assert!(err.is_transient());
    }

    #[test]
    fn missing_round_is_not_an_error() {
        let (address, _seen) = serve_once("404 Not Found", "", r#"{"success":false,"message":"not found"}"#);
        let client = Client::new(&address, None, false).unwrap();
        assert_eq!(fetch_round(&client, "btc-updown-5m-1796286900", 300, Duration::from_secs(5)), Ok(None));
    }
}
