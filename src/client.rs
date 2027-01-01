//! Predict REST API 的只读客户端: 自动翻页、限流等待、失败重试。
//!
//! 和 `api.rs` 里"每个请求只发一次"的录制用客户端不同, 这里是给统计用的: 宁可多等, 也要把数据拿全。

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::Value;

use crate::api::{self, ApiError, USER_AGENT};
use crate::py::{parse_float, text_of, truthy};

/// /orders/matches 与 /account/{address}/activity 的单页上限
pub const PAGE_SIZE: usize = 150;
const RETRY_STATUS: [u16; 5] = [429, 500, 502, 503, 504];
const BAD_JSON: &str = "接口返回的不是合法 JSON";
/// 持仓变动里会影响盈亏判断的几种事件
pub const ACTIVITY_TYPES: [&str; 4] = ["SPLIT", "MERGE", "REFUND", "CONVERT"];

/// 查询参数: 保持加入的顺序, 同名的后一次覆盖前一次。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn new() -> Query {
        Query(Vec::new())
    }

    pub fn set(&mut self, key: &str, value: impl ToString) {
        let value = value.to_string();
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    pub fn with(mut self, key: &str, value: impl ToString) -> Query {
        self.set(key, value);
        self
    }

    /// 值是 `None` 的参数不发。
    pub fn opt(self, key: &str, value: Option<impl ToString>) -> Query {
        match value {
            Some(value) => self.with(key, value),
            None => self,
        }
    }

    #[cfg(test)]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }

    /// 全部参数, 按加入的顺序。
    #[cfg(test)]
    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }

    /// 拼成 `a=1&b=x+y` 这样的查询串: 字母、数字和 `_.-~` 原样, 空格写成 `+`, 其余按 UTF-8 逐字节写成 %XX。
    pub fn encode(&self) -> String {
        fn quote(text: &str, out: &mut String) {
            for byte in text.bytes() {
                match byte {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => out.push(byte as char),
                    b' ' => out.push('+'),
                    other => out.push_str(&format!("%{other:02X}")),
                }
            }
        }
        let mut out = String::new();
        for (index, (key, value)) in self.0.iter().enumerate() {
            if index > 0 {
                out.push('&');
            }
            quote(key, &mut out);
            out.push('=');
            quote(value, &mut out);
        }
        out
    }
}

/// 传输层的一次回答。HTTP 错误(4xx/5xx)也算回答, 不算失败。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HttpReply {
    pub status: u16,
    /// 响应头, 名字一律小写
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpReply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    fn seconds(&self, name: &str) -> Option<f64> {
        self.header(name)?.trim().parse::<f64>().ok().filter(|value| value.is_finite())
    }
}

/// 发 HTTP 请求的那一层: 给完整的网址和请求头, 拿回状态码、响应头、响应体。连不上、超时返回 `Err(原因)`。
pub trait Http: Send + Sync {
    fn get(&self, url: &str, headers: &[(&str, String)], timeout: f64) -> Result<HttpReply, String>;

    fn stop(&self) {}
}

/// 停止开关: 正在等限流重置或失败退避的线程收到通知后立刻醒来退出。
#[derive(Default)]
pub struct StopGate {
    stopped: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl StopGate {
    pub fn new() -> StopGate {
        StopGate::default()
    }

    pub fn trigger(&self) {
        *self.stopped.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        self.changed.notify_all();
    }

    pub fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 最多等 `seconds` 秒; 若已要求停止则立刻返回 `true`。
    pub fn sleep(&self, seconds: f64) -> bool {
        if !seconds.is_finite() || seconds <= 0.0 {
            return self.is_stopped();
        }
        let deadline = Instant::now() + Duration::from_secs_f64(seconds.min(3600.0));
        let mut guard = self.stopped.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*guard {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            guard = self.changed.wait_timeout(guard, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        *guard
    }
}

/// 真正走 HTTPS 的传输层。
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl UreqHttp {
    pub fn new() -> Result<UreqHttp, String> {
        Ok(UreqHttp { agent: api::build_agent(true)? })
    }
}

impl Http for UreqHttp {
    fn get(&self, url: &str, headers: &[(&str, String)], timeout: f64) -> Result<HttpReply, String> {
        let wait = Duration::from_secs_f64(timeout.clamp(1.0, 600.0));
        let mut request = self
            .agent
            .get(url)
            .config()
            .timeout_connect(Some(wait))
            .timeout_recv_response(Some(wait))
            .timeout_recv_body(Some(wait * 4))
            .build();
        for (name, value) in headers {
            // 压缩由 ureq 自己协商和解开(解开后会去掉 content-encoding 响应头)
            if !name.eq_ignore_ascii_case("accept-encoding") {
                request = request.header(*name, value);
            }
        }
        let mut response = request.call().map_err(|err| err.to_string())?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.as_str().to_ascii_lowercase(), value.to_str().ok()?.to_string())))
            .collect();
        let body = response
            .body_mut()
            .with_config()
            .limit(256 * 1024 * 1024)
            .read_to_vec()
            .map_err(|err| format!("响应没读完: {err}"))?;
        Ok(HttpReply { status, headers, body })
    }
}

// --------------------------------------------------------------------------- //
// 限流: 多个线程共用一份额度
// --------------------------------------------------------------------------- //
type Clock = Box<dyn Fn() -> f64 + Send + Sync>;

/// 按响应头里的剩余额度控制请求节奏。
///
/// Predict 的限流是固定窗口(每分钟 N 次), 成交接口和其他接口各算各的额度。额度快用完时,
/// 让所有线程一起等到下一个窗口, 而不是各自撞上 429 再重试。
pub struct Throttle {
    /// 留出的余量, 应不小于同时在途的请求数
    reserve: f64,
    /// "可以让一让"的请求(见 [`yielding`])在额度剩到这么多以下时, 等到下一个窗口再发
    yield_below: f64,
    clock: Clock,
    sleep: Sleep,
    custom_sleep: bool,
    jitter: bool,
    stop: Arc<StopGate>,
    /// 两份额度各自要等到什么时候: [成交接口, 其他接口]
    resume: Mutex<[f64; 2]>,
    /// 两份额度最近一次看到的 (还剩多少, 什么时候重新计数)
    seen: Mutex<[(f64, f64); 2]>,
}

/// 额度(每分钟 1000 次)剩到这么多以下时, "可以让一让"的请求先等下一个窗口: 留给常用的市场和页面上的操作
pub const YIELD_BELOW: f64 = 300.0;

thread_local! {
    static YIELDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static THREAD_JITTER: f64 = {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        (NEXT.fetch_add(1, Ordering::Relaxed) % 20) as f64 * 0.1
    };
}

/// 在 `work` 里发的请求是"可以让一让"的(排在后面的那些市场的后台补拉): 限流额度剩得不多时等到下一个窗口再发,
/// 把额度留给常用的市场和页面上的操作。请求照样是同一个线程发的, 所以记在线程上; 出来时恢复原样。
pub fn yielding<T>(work: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            YIELDING.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(YIELDING.with(|flag| flag.replace(true)));
    work()
}

pub fn is_yielding() -> bool {
    YIELDING.with(std::cell::Cell::get)
}

/// 进程启动以来过了多少秒(只用来算间隔)。
fn monotonic() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

fn real_sleep(seconds: f64) {
    if seconds.is_finite() && seconds > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(seconds.min(3600.0)));
    }
}

impl Throttle {
    pub fn new(reserve: i64) -> Throttle {
        Throttle {
            reserve: reserve as f64,
            yield_below: YIELD_BELOW,
            clock: Box::new(monotonic),
            sleep: Box::new(real_sleep),
            custom_sleep: false,
            jitter: true,
            stop: Arc::new(StopGate::new()),
            resume: Mutex::new([0.0; 2]),
            seen: Mutex::new([(f64::INFINITY, 0.0); 2]),
        }
    }

    pub fn stop(&self) {
        self.stop.trigger();
    }

    /// 换掉时钟和"等待"的做法(测试用)。
    #[cfg(test)]
    pub fn with_clock(
        mut self,
        clock: impl Fn() -> f64 + Send + Sync + 'static,
        sleep: impl Fn(f64) + Send + Sync + 'static,
    ) -> Throttle {
        self.clock = Box::new(clock);
        self.sleep = Box::new(sleep);
        self.custom_sleep = true;
        self.jitter = false;
        self
    }

    /// 这个网址算哪一份额度: 0 = 成交接口, 1 = 其他。
    pub fn bucket(url: &str) -> usize {
        usize::from(!url.contains("/v1/orders"))
    }

    /// 发请求之前: 这份额度还在等下一个窗口的话, 先等。"可以让一让"的请求(见 [`yielding`])在额度剩得不多时也等到下一个窗口。
    pub fn before(&self, url: &str) {
        let bucket = Throttle::bucket(url);
        let yields = YIELDING.with(std::cell::Cell::get);
        let spread = if yields && self.jitter { THREAD_JITTER.with(|j| *j) } else { 0.0 };
        loop {
            if self.stop.is_stopped() {
                return;
            }
            let now = (self.clock)();
            let mut delay = self.resume.lock().unwrap_or_else(|poisoned| poisoned.into_inner())[bucket] - now;
            if yields {
                let (left, reset_at) = self.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner())[bucket];
                if left < self.yield_below && reset_at > now && reset_at + spread - now > delay {
                    delay = reset_at + spread - now;
                }
            }
            if delay <= 0.0 || delay.is_nan() {
                return;
            }
            if self.custom_sleep {
                (self.sleep)(delay);
            } else if self.stop.sleep(delay) {
                return;
            }
        }
    }

    /// 收到回答之后: 额度见底(或者已经被限流)就记下要等到什么时候。
    pub fn after(&self, url: &str, reply: &HttpReply) {
        let number = |name: &str| reply.header(name).and_then(parse_float);
        // 下面两个取大取小和 Python 的 max / min 一样: 后一个数明确更大(更小)才换成它
        let larger = |a: f64, b: f64| if b > a { b } else { a };
        let smaller = |a: f64, b: f64| if b < a { b } else { a };
        let remaining = number("ratelimit-remaining");
        // 还剩多少、多久以后重新计数: 重新计数的秒数在 RateLimit-Reset 里, 或者 RateLimit 头里的 t=(比如 "rpm";r=999;t=18)
        let reset = number("ratelimit-reset").or_else(|| {
            reply.header("ratelimit")?.split(';').find_map(|part| part.trim().strip_prefix("t=")).and_then(parse_float)
        });
        if let Some(left) = remaining {
            let until = (self.clock)() + smaller(larger(reset.unwrap_or(60.0), 0.0), 60.0) + 0.5;
            self.seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner())[Throttle::bucket(url)] = (left, until);
        }
        if reply.status != 429 && remaining.is_none_or(|remaining| remaining > self.reserve) {
            return;
        }
        let wait = smaller(larger(reset.unwrap_or(5.0), 0.0), 60.0) + 0.5;
        let bucket = Throttle::bucket(url);
        let mut resume = self.resume.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        resume[bucket] = larger(resume[bucket], (self.clock)() + wait);
    }
}

/// 套了限流的传输层: 多个线程共用同一个 [`Throttle`]。
pub struct Throttled<H: Http> {
    pub inner: H,
    pub throttle: Arc<Throttle>,
}

impl<H: Http> Http for Throttled<H> {
    fn get(&self, url: &str, headers: &[(&str, String)], timeout: f64) -> Result<HttpReply, String> {
        self.throttle.before(url);
        if self.throttle.stop.is_stopped() {
            return Err("请求已取消".into());
        }
        let reply = self.inner.get(url, headers, timeout)?;
        self.throttle.after(url, &reply);
        Ok(reply)
    }

    fn stop(&self) {
        self.throttle.stop();
        self.inner.stop();
    }
}

/// 统计用到的接口只有"按路径和参数取一个 JSON"这一种; 测试里换成假的。
pub trait Api: Sync {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError>;

    /// 通知客户端立刻中断限流等待与重试睡眠(退出看板时用)。
    fn stop(&self) {}

    /// 从发出第一个请求起, 接口一次都没好好答应过: 多久了、为什么。答应过一次、还没问过的是 `None`(不记这个的也是)。
    /// 成交接口和别的接口分开算: 只有成交接口一直没通的也算。
    ///
    /// 网页看板靠它认出"重启正好赶上接口出问题": 一个请求要重试半分钟(不回应的三分多钟)才算失败, 缺的轮次又要一批一批地试,
    /// 不用等到那时候才说。
    fn silent(&self) -> Option<Silence> {
        None
    }

    /// 取列表接口的一页, 里面的每一条先只留着原文(见 [`Page`])。
    ///
    /// 默认的做法是把 [`Api::get`] 取回来的整页再写成文本去拆(测试里假的接口都走这里);
    /// [`PredictClient`] 直接拆接口返回的原文, 不经过整页的那棵树。
    fn get_page(&self, path: &str, query: &Query) -> Result<Page, ApiError> {
        let payload = self.get(path, query)?;
        match Page::parse(payload.to_string().as_bytes()) {
            Some((page, _)) => Ok(page),
            None => Err(bad_json(200)),
        }
    }

    /// 到现在一共发了多少次请求(含重试; 测试里核对用)。
    #[cfg(test)]
    fn requests(&self) -> u64 {
        0
    }
}

/// 接口一直没答应(见 [`Api::silent`])。
#[derive(Clone, Debug, PartialEq)]
pub struct Silence {
    /// 从发出第一个请求到现在多少秒了
    pub lasted: f64,
    /// 最近一次没通是为什么; 一直没有回应的没有
    pub reason: Option<String>,
    /// 别的接口通了, 只有成交接口没通
    pub trades_only: bool,
}

/// (第一个请求是什么时候发的, 最近一次没通是为什么); 还没发过请求的是 `None`
type Waiting = Option<(Instant, Option<String>)>;

/// 一路接口(成交的, 或者别的, 见 [`Throttle::bucket`])通没通过: 只管第一次通以前的事, 通过一次就不再记了。
#[derive(Default)]
struct Contact {
    reached: AtomicBool,
    waiting: Mutex<Waiting>,
}

impl Contact {
    /// 已经通过的是 `None`。
    fn waiting(&self) -> Option<std::sync::MutexGuard<'_, Waiting>> {
        (!self.reached.load(Ordering::Relaxed)).then(|| self.waiting.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    /// 要发请求了。
    fn asking(&self) {
        if let Some(mut waiting) = self.waiting() {
            waiting.get_or_insert_with(|| (Instant::now(), None));
        }
    }

    /// 这一次没通。
    fn failed(&self, reason: impl FnOnce() -> String) {
        if let Some((_, last)) = self.waiting().as_deref_mut().and_then(Option::as_mut) {
            *last = Some(reason());
        }
    }

    /// 通了。
    fn answered(&self) {
        self.reached.store(true, Ordering::Relaxed);
    }

    fn silent(&self, trades_only: bool) -> Option<Silence> {
        let waiting = self.waiting()?;
        let (since, reason) = waiting.as_ref()?;
        Some(Silence { lasted: since.elapsed().as_secs_f64(), reason: reason.clone(), trades_only })
    }
}

type Sleep = Box<dyn Fn(f64) + Send + Sync>;

pub struct PredictClient {
    base_url: String,
    api_key: Option<String>,
    pub timeout: f64,
    pub max_retries: u32,
    /// 200 返回后剩余额度见底时是否立刻在返回前睡完窗口; 外层已经套了 [`Throttled`] 时可关闭, 把等待挪到下一次发请求前
    pub pace_after: bool,
    http: Box<dyn Http>,
    sleep: Sleep,
    custom_sleep: bool,
    stop: Arc<StopGate>,
    requests: AtomicU64,
    /// 通没通过: [成交接口, 别的接口]。坏的时候可能只坏一边
    contact: [Contact; 2],
}

impl PredictClient {
    pub fn new(base_url: &str, api_key: Option<String>, http: Box<dyn Http>) -> PredictClient {
        PredictClient {
            base_url: base_url.trim_end_matches('/').to_string(),
            // 和 api::Client 一样去掉首尾的空白(.env 里多出来的空格、Windows 的回车), 只剩空白就当没给
            api_key: api_key.map(|key| key.trim().to_string()).filter(|key| !key.is_empty()),
            timeout: 30.0,
            max_retries: 5,
            pace_after: true,
            http,
            sleep: Box::new(|seconds| std::thread::sleep(Duration::from_secs_f64(seconds.max(0.0)))),
            custom_sleep: false,
            stop: Arc::new(StopGate::new()),
            requests: AtomicU64::new(0),
            contact: Default::default(),
        }
    }

    /// 连真实的接口。
    pub fn connect(base_url: &str, api_key: Option<String>) -> Result<PredictClient, String> {
        Ok(PredictClient::new(base_url, api_key, Box::new(UreqHttp::new()?)))
    }

    /// 换掉"等待"的做法(测试里用来记下等了多久而不真的等)。
    #[cfg(test)]
    pub fn with_sleep(mut self, sleep: impl Fn(f64) + Send + Sync + 'static) -> PredictClient {
        self.sleep = Box::new(sleep);
        self.custom_sleep = true;
        self
    }

    #[cfg(test)]
    pub fn with_retries(mut self, max_retries: u32) -> PredictClient {
        self.max_retries = max_retries;
        self
    }

    fn pause(&self, seconds: f64) -> bool {
        if self.custom_sleep {
            (self.sleep)(seconds);
            self.stop.is_stopped()
        } else {
            self.stop.sleep(seconds)
        }
    }

    fn retry_wait(reply: &HttpReply, delay: f64) -> f64 {
        if reply.status == 429 {
            if let Some(hinted) = reply.seconds("retry-after").or_else(|| reply.seconds("ratelimit-reset")) {
                return (hinted.max(0.0) + 1.0).min(65.0);
            }
        }
        delay
    }

    /// 额度快用完时主动等到下一个限流窗口, 避免触发 429。
    fn pace(&self, reply: &HttpReply) {
        if self.pace_after && reply.seconds("ratelimit-remaining").is_some_and(|remaining| remaining <= 1.0) {
            let reset = reply.seconds("ratelimit-reset").unwrap_or(1.0);
            let _ = self.pause((reset.max(0.0) + 0.5).min(65.0));
        }
    }
}

fn bad_json(status: u16) -> ApiError {
    ApiError { status, message: BAD_JSON.into(), reset: None }
}

/// 把接口的报错说成人话。
fn error_message(status: u16, body: &[u8]) -> String {
    let detail = match parse_json(body) {
        Some(Value::Object(payload)) => {
            let pick = |name: &str| payload.get(name).filter(|value| truthy(value)).map(text_of);
            pick("message").or_else(|| pick("error")).unwrap_or_default()
        }
        Some(_) => String::new(),
        None => String::from_utf8_lossy(&body[..body.len().min(200)]).trim().to_string(),
    };
    api::error_message(status, &detail)
}

fn parse_json(body: &[u8]) -> Option<Value> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    serde_json::from_slice(body).ok()
}

fn gunzip(body: &[u8]) -> Result<Vec<u8>, String> {
    let mut plain = Vec::new();
    flate2::read::MultiGzDecoder::new(body).read_to_end(&mut plain).map_err(|err| err.to_string())?;
    Ok(plain)
}

impl PredictClient {
    /// 发一个请求, 把回答交给 `parse` 去读; 限流、出错、回答读不出来时等一等再试。
    ///
    /// `parse` 给出 (读出来的结果, 接口有没有明说失败); 回答不是合法的 JSON 时给 `None`。
    fn fetch<T>(&self, path: &str, query: &Query, parse: impl Fn(&[u8]) -> Option<(T, bool)>) -> Result<T, ApiError> {
        let encoded = query.encode();
        let mut url = format!("{}/v1{path}", self.base_url);
        if !encoded.is_empty() {
            url.push('?');
            url.push_str(&encoded);
        }
        let mut headers = vec![
            ("Accept", "application/json".to_string()),
            ("Accept-Encoding", "gzip".to_string()),
            ("User-Agent", USER_AGENT.to_string()),
        ];
        if let Some(key) = &self.api_key {
            headers.push(("x-api-key", key.clone()));
        }

        let fail = |status: u16, message: String| ApiError { status, message, reset: None };
        let contact = &self.contact[Throttle::bucket(&url)];
        let mut delay = 1.0f64;
        for attempt in 0..=self.max_retries {
            if self.stop.is_stopped() {
                return Err(fail(0, "请求已取消".into()));
            }
            let last_attempt = attempt == self.max_retries;
            let retry = |wait: f64, delay: &mut f64| -> bool {
                let stopped = self.pause(wait);
                *delay = (*delay * 2.0).min(30.0);
                stopped
            };
            self.requests.fetch_add(1, Ordering::Relaxed);
            contact.asking();
            let mut reply = match self.http.get(&url, &headers, self.timeout) {
                Ok(reply) => reply,
                Err(reason) => {
                    contact.failed(|| format!("网络请求失败: {reason}"));
                    if last_attempt || self.stop.is_stopped() {
                        return Err(fail(0, format!("网络请求失败: {reason}")));
                    }
                    if retry(delay, &mut delay) {
                        return Err(fail(0, "请求已取消".into()));
                    }
                    continue;
                }
            };
            if reply.header("content-encoding").is_some_and(|encoding| encoding.eq_ignore_ascii_case("gzip")) {
                match gunzip(&reply.body) {
                    Ok(plain) => reply.body = plain,
                    Err(reason) => {
                        contact.failed(|| format!("响应解压失败: {reason}"));
                        if last_attempt {
                            return Err(fail(reply.status, format!("响应解压失败: {reason}")));
                        }
                        if retry(delay, &mut delay) {
                            return Err(fail(0, "请求已取消".into()));
                        }
                        continue;
                    }
                }
            }
            if reply.status == 200 {
                let Some((payload, refused)) = parse(&reply.body) else {
                    contact.failed(|| BAD_JSON.into());
                    if last_attempt {
                        return Err(bad_json(reply.status));
                    }
                    if retry(delay, &mut delay) {
                        return Err(fail(0, "请求已取消".into()));
                    }
                    continue;
                };
                if refused {
                    contact.failed(|| error_message(reply.status, &reply.body));
                    return Err(fail(reply.status, error_message(reply.status, &reply.body)));
                }
                contact.answered();
                self.pace(&reply);
                return Ok(payload);
            }
            // 报 4xx 的(没有这一轮、Key 被拒绝)也是通了: 接口好好地在答; 超时和限流的不算
            if (400..500).contains(&reply.status) && !matches!(reply.status, 408 | 429) {
                contact.answered();
            } else {
                contact.failed(|| error_message(reply.status, &reply.body));
            }
            if RETRY_STATUS.contains(&reply.status) && !last_attempt {
                if retry(PredictClient::retry_wait(&reply, delay), &mut delay) {
                    return Err(fail(0, "请求已取消".into()));
                }
                continue;
            }
            return Err(fail(reply.status, error_message(reply.status, &reply.body)));
        }
        Err(fail(0, "请求失败".into()))
    }
}

impl Api for PredictClient {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        self.fetch(path, query, |body| {
            let payload = parse_json(body)?;
            let refused = payload.get("success") == Some(&Value::Bool(false));
            Some((payload, refused))
        })
    }

    fn stop(&self) {
        self.stop.trigger();
        self.http.stop();
    }

    fn silent(&self) -> Option<Silence> {
        let [trades, others] = &self.contact;
        others.silent(false).or_else(|| trades.silent(others.reached.load(Ordering::Relaxed)))
    }

    fn get_page(&self, path: &str, query: &Query) -> Result<Page, ApiError> {
        self.fetch(path, query, Page::parse)
    }

    #[cfg(test)]
    fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
}

// --------------------------------------------------------------------------- //
// 列表接口的一页
// --------------------------------------------------------------------------- //
/// 列表接口的一页: 里面的每一条只留着原文, 轮到它的时候才解析([`Pages`] 一条一条往外给)。
///
/// 成交记录每条都带着一份很大的 market 对象: 一页 150 条, 原文约 700 KB, 整页解析成 JSON 树要占近 5 MB。
/// 只留原文, 用一条解析一条, 同时拉 8 轮也只是几 MB。
#[derive(Debug, Default)]
pub struct Page {
    items: VecDeque<Box<RawValue>>,
    /// 接口给的翻页游标, 没有就是 null
    cursor: Value,
}

impl Page {
    /// 从接口返回的原文里拆出一页; 第二项是接口有没有明说失败("success": false)。原文不是合法的 JSON 时给 `None`。
    ///
    /// "data" 里的每一条在这里只检查写法、留下原文, 其余部分和整页解析是一回事:
    /// 最外层不是对象、"data" 不是数组, 都当作这一页没有数据; 同名的键以后一个为准。
    fn parse(body: &[u8]) -> Option<(Page, bool)> {
        let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
        let outline: Outline = serde_json::from_slice(body).ok()?;
        Some((Page { items: outline.items.0.into(), cursor: outline.cursor }, outline.refused))
    }
}

/// 把一条的原文解析出来。
///
/// 整页的写法在 [`Page::parse`] 里已经检查过了, 这里还会出错的只剩极少见的情况(比如一个大得存不下的数)。
pub fn parse_item(raw: &RawValue) -> Result<Value, ApiError> {
    serde_json::from_str(raw.get()).map_err(|_| bad_json(200))
}

/// 一页的骨架。
#[derive(Default)]
struct Outline {
    items: Items,
    cursor: Value,
    refused: bool,
}

/// "data" 数组里每一条的原文。
#[derive(Default)]
struct Items(Vec<Box<RawValue>>);

/// 本该是对象或数组的地方写的是数字、字符串、布尔值或 null: 当作什么都没有。
macro_rules! scalars_mean_nothing {
    () => {
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(Default::default())
        }

        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(Default::default())
        }

        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(Default::default())
        }

        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(Default::default())
        }

        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok(Default::default())
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
    };
}

impl<'de> Deserialize<'de> for Outline {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Outline, D::Error> {
        struct Top;

        impl<'de> Visitor<'de> for Top {
            type Value = Outline;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("一段 JSON")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Outline, A::Error> {
                let mut outline = Outline::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "data" => outline.items = map.next_value()?,
                        "cursor" => outline.cursor = map.next_value()?,
                        "success" => outline.refused = map.next_value::<Value>()? == Value::Bool(false),
                        _ => drop(map.next_value::<Value>()?),
                    }
                }
                Ok(outline)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Outline, A::Error> {
                while seq.next_element::<Value>()?.is_some() {}
                Ok(Outline::default())
            }

            scalars_mean_nothing!();
        }

        deserializer.deserialize_any(Top)
    }
}

impl<'de> Deserialize<'de> for Items {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Items, D::Error> {
        struct List;

        impl<'de> Visitor<'de> for List {
            type Value = Items;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("一段 JSON")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Items, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Items(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Items, A::Error> {
                while map.next_entry::<String, Value>()?.is_some() {}
                Ok(Items::default())
            }

            scalars_mean_nothing!();
        }

        deserializer.deserialize_any(List)
    }
}

type OnPage<'a> = Box<dyn FnMut(usize, usize) + 'a>;

/// 按 cursor 逐页读取列表接口, 一条一条往外给; 读到一页的末尾才去拿下一页。过滤条件每一页都会重新带上。
pub struct Pages<'a> {
    api: &'a dyn Api,
    path: String,
    query: Query,
    seen_cursors: HashSet<String>,
    page: usize,
    /// 这一页里还没给出去的, 都还是原文
    items: VecDeque<Box<RawValue>>,
    /// 这一页给完之后要做的事: 继续拿下一页 / 结束 / 报错
    next: Next,
    on_page: Option<OnPage<'a>>,
}

enum Next {
    Fetch,
    Stop,
    Fail(ApiError),
}

pub fn paginate<'a>(api: &'a dyn Api, path: &str, query: Query, page_size: usize) -> Pages<'a> {
    Pages {
        api,
        path: path.to_string(),
        query: query.with("first", page_size),
        seen_cursors: HashSet::new(),
        page: 0,
        items: VecDeque::new(),
        next: Next::Fetch,
        on_page: None,
    }
}

impl<'a> Pages<'a> {
    /// 每拿到一页就调用一次: (第几页, 这一页有几条)。
    pub fn on_page(mut self, callback: impl FnMut(usize, usize) + 'a) -> Pages<'a> {
        self.on_page = Some(Box::new(callback));
        self
    }

    /// 不解析, 一条一条给原文。要把很多条先攒起来再处理时用: 原文比解析出来的树小得多,
    /// 处理到哪一条再用 [`parse_item`] 解析哪一条。
    pub fn raw(self) -> RawPages<'a> {
        RawPages(self)
    }

    /// 下一条的原文; 这一页给完了就去拿下一页。
    fn next_raw(&mut self) -> Option<Result<Box<RawValue>, ApiError>> {
        loop {
            if let Some(item) = self.items.pop_front() {
                return Some(Ok(item));
            }
            match std::mem::replace(&mut self.next, Next::Stop) {
                Next::Stop => return None,
                Next::Fail(err) => return Some(Err(err)),
                Next::Fetch => {}
            }
            let page = match self.api.get_page(&self.path, &self.query) {
                Ok(page) => page,
                Err(err) => return Some(Err(err)),
            };
            self.page += 1;
            if let Some(callback) = self.on_page.as_mut() {
                callback(self.page, page.items.len());
            }
            let cursor = truthy(&page.cursor).then(|| text_of(&page.cursor));
            self.next = match cursor {
                Some(cursor) if !page.items.is_empty() => {
                    if self.seen_cursors.insert(cursor.clone()) {
                        self.query.set("after", cursor);
                        Next::Fetch
                    } else {
                        Next::Fail(ApiError::network(format!("翻页游标重复, 已中止: {}", self.path)))
                    }
                }
                _ => Next::Stop,
            };
            self.items = page.items;
        }
    }
}

impl Iterator for Pages<'_> {
    type Item = Result<Value, ApiError>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = match self.next_raw()? {
            Ok(raw) => parse_item(&raw),
            Err(err) => return Some(Err(err)),
        };
        if item.is_err() {
            // 这一条读不出来: 后面的也不要了
            self.items.clear();
            self.next = Next::Stop;
        }
        Some(item)
    }
}

/// [`Pages::raw`]: 和 [`Pages`] 一样翻页, 给出的是每一条的原文。
pub struct RawPages<'a>(Pages<'a>);

impl Iterator for RawPages<'_> {
    type Item = Result<Box<RawValue>, ApiError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next_raw()
    }
}

/// 某地址作为吃单方或挂单方参与的成交, 新的在前。时间边界均为开区间(毫秒)。
pub fn iter_matches<'a>(api: &'a dyn Api, address: &str, after_ms: Option<i64>, before_ms: Option<i64>) -> Pages<'a> {
    let query = Query::new()
        .with("signerAddress", address)
        .opt("executedAfter", after_ms)
        .opt("executedBefore", before_ms);
    paginate(api, "/orders/matches", query, PAGE_SIZE)
}

/// 某地址的链上持仓变动(拆分/合并/退款/转换)。成交不在这里, 在 `iter_matches`。
pub fn iter_activity<'a>(
    api: &'a dyn Api,
    address: &str,
    after_ms: Option<i64>,
    before_ms: Option<i64>,
    event_types: &[&str],
) -> Pages<'a> {
    let query = Query::new()
        .with("eventTypes", event_types.join(","))
        .opt("occurredAfter", after_ms)
        .opt("occurredBefore", before_ms);
    paginate(api, &format!("/account/{address}/activity"), query, PAGE_SIZE)
}

pub fn get_market(api: &dyn Api, market_id: i64) -> Result<Value, ApiError> {
    Ok(api.get(&format!("/markets/{market_id}"), &Query::new())?["data"].take())
}

pub fn get_account(api: &dyn Api, address: &str) -> Result<Value, ApiError> {
    Ok(api.get(&format!("/account/{address}"), &Query::new())?["data"].take())
}

/// 某个系列的挂单返佣比例(占吃单手续费的万分比); 查不到返回 `None`。
///
/// 返佣比例挂在轮次所属分类的标签上(makerRebateBps), 取其中最大的一个。
pub fn get_maker_rebate_bps(api: &dyn Api, series_slug: &str) -> Result<Option<i64>, ApiError> {
    for status in ["ACTIVE", "ENDED"] {
        let query = Query::new().with("status", status).with("first", 1);
        let payload = api.get(&format!("/series/{series_slug}/rounds"), &query)?;
        let Some(first) = payload["data"].as_array().and_then(|rounds| rounds.first()) else {
            continue;
        };
        return Ok(Some(round_rebate_bps(first)));
    }
    Ok(None)
}

/// 一轮(接口里的一个分类)的挂单返佣比例: 它的标签里 makerRebateBps 最大的那个, 没有就是 0。
pub fn round_rebate_bps(round: &Value) -> i64 {
    let rates = round["tags"].as_array().map(Vec::as_slice).unwrap_or_default();
    let best = rates
        .iter()
        .map(|tag| match &tag["makerRebateBps"] {
            Value::Number(number) => number.as_f64().unwrap_or(0.0),
            Value::String(text) => text.trim().parse::<f64>().unwrap_or(0.0),
            _ => 0.0,
        })
        .fold(None, |best: Option<f64>, rate| Some(best.map_or(rate, |best| best.max(rate))));
    best.map_or(0, |rate| rate.trunc() as i64)
}

/// 某地址在指定市场里的当前持仓(含已判负的方向)。一次最多查 100 个市场。
pub fn iter_positions<'a>(
    api: &'a dyn Api,
    address: &'a str,
    market_ids: &'a [i64],
) -> impl Iterator<Item = Result<Value, ApiError>> + 'a {
    market_ids.chunks(100).flat_map(move |chunk| {
        let ids = chunk.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let query = Query::new().with("marketIds", ids).with("includeLost", "true");
        paginate(api, &format!("/positions/{address}"), query, 100)
    })
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
