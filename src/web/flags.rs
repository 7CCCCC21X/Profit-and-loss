//! 查地址是不是"API 用户"(在 Predict 开通了程序化下单的账户, 多半是机器人或做市程序)。
//!
//! 这个标记只有 predict.fun 网站自己用的接口能查, 那不是官方开放接口: 网站可能限流, 也可能干脆
//! 不让网页以外的程序查。所以这里查得很慢(同时最多两个请求, 每个请求前都先歇一下), 查到的存进缓存,
//! 很久才重新查一次; 一旦被拒绝就停手, 歇上半小时再试, 不会换着花样硬闯。被拒绝期间页面会改由
//! 浏览器自己去查, 再不行就请用户把在 predict.fun 页面上查到的结果导入进来(见 store)。
//!
//! 发给网站的请求里不带 API Key。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::{json, Value};

use crate::api::{self, ApiError};
use crate::cache::Cache;
use crate::client::HttpReply;
use crate::py::{self, dumps, Json};

use super::{guarded, is_address, locked, Clock, Fail, Log, Out, Signal, MAX_FLAG_ITEMS};

/// predict.fun 网站自己用的查询接口。页面上也会用到(浏览器直接去查), 所以放在这里统一管。
pub const GRAPHQL_URL: &str = "https://graphql.predict.fun/graphql";
pub const ACCOUNT_QUERY: &str = "query GetPredictAccount($address: Address!) { account(address: $address) { address name } }";
pub const API_USER_QUERY: &str = "query GetIsApiUser($address: Address!) { isApiUser(address: $address) }";
pub const FLAG_YES: i64 = 1;
pub const FLAG_NO: i64 = 0;
/// 平台上查不到这个账户
pub const FLAG_NONE: i64 = 2;
/// 每次请求之前先歇多久
pub const FLAG_PAUSE: f64 = 0.3;
pub const FLAG_TIMEOUT: f64 = 15.0;
/// 限流或服务端出错时, 一个请求最多试几次
pub const FLAG_ATTEMPTS: u32 = 3;
/// 同时最多几个请求
pub const FLAG_WORKERS: usize = 2;
/// 最多排多少个地址, 再多就把最早排的挤掉
pub const FLAG_QUEUE: usize = 600;
/// 网站拒绝查询以后, 歇多少秒再试
pub const FLAG_REST: f64 = 1800.0;
/// 一直被限流时歇多少秒
pub const FLAG_COOL: f64 = 120.0;
/// 某个地址查失败了, 过多少秒再试
pub const FLAG_SKIP: f64 = 300.0;

/// 查到的结果多久之后重新查。
fn flag_ttl(flag: i64) -> f64 {
    match flag {
        FLAG_YES => 30.0 * 86400.0,
        FLAG_NO | FLAG_NONE => 3.0 * 86400.0,
        _ => 0.0,
    }
}

/// 发一个 POST, 返回状态码、小写响应头、响应体。HTTP 错误也算回答; 连不上、超时返回 `Err(原因)`。
pub trait Poster: Send + Sync {
    fn post(&self, url: &str, body: &[u8], headers: &[(&str, &str)], timeout: f64) -> Result<HttpReply, String>;

    /// 是否支持并发 POST(真实 HTTP 支持; 顺序队列假测试保留 false)。
    fn supports_concurrent(&self) -> bool {
        false
    }
}

/// 真正走 HTTPS 的那一个。
pub struct UreqPoster {
    agent: ureq::Agent,
}

impl UreqPoster {
    pub fn new() -> Result<UreqPoster, String> {
        Ok(UreqPoster { agent: api::build_agent(true)? })
    }
}

impl Poster for UreqPoster {
    fn post(&self, url: &str, body: &[u8], headers: &[(&str, &str)], timeout: f64) -> Result<HttpReply, String> {
        let wait = Duration::from_secs_f64(timeout.clamp(1.0, 600.0));
        let mut request = self.agent.post(url).config().timeout_global(Some(wait)).build();
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut response = request.send(body).map_err(|err| err.to_string())?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| Some((name.as_str().to_ascii_lowercase(), value.to_str().ok()?.to_string())))
            .collect();
        let mut body = Vec::new();
        // 响应体读不到不影响错误处理
        let _ = response.body_mut().as_reader().take(1 << 20).read_to_end(&mut body);
        Ok(HttpReply { status, headers, body })
    }

    fn supports_concurrent(&self) -> bool {
        true
    }
}

/// 一次查询没成的几种情形。
#[derive(Debug)]
enum Trouble {
    /// 网站不让查(防护页、401/403)。和限流不是一回事: 限流歇一会儿就好, 这个不是等一等能解决的。
    Refused(String),
    /// 看板正在退出。
    Stopped,
    Api(ApiError),
}

fn api_error(status: u16, message: impl Into<String>) -> Trouble {
    Trouble::Api(ApiError { status, message: message.into(), reset: None })
}

/// 文字里有没有"限流"的意思: RATE LIMIT、TOO MANY REQUESTS(词之间可以隔着空白、下划线、连字符; 不分大小写)。
fn mentions_rate_limit(text: &str) -> bool {
    let letters: Vec<char> = text.chars().map(|ch| ch.to_ascii_uppercase()).collect();
    let matches_at = |begin: usize, words: &[&str]| {
        let mut position = begin;
        for (index, word) in words.iter().enumerate() {
            if index > 0 {
                while letters.get(position).is_some_and(|ch| py::is_space(*ch) || matches!(ch, '_' | '-')) {
                    position += 1;
                }
            }
            for wanted in word.chars() {
                if letters.get(position) != Some(&wanted) {
                    return false;
                }
                position += 1;
            }
        }
        true
    };
    (0..letters.len()).any(|begin| matches_at(begin, &["RATE", "LIMIT"]) || matches_at(begin, &["TOO", "MANY", "REQUESTS"]))
}

#[derive(Default)]
struct State {
    /// 排着队的小写地址, 最新问的在最前面
    queue: VecDeque<String>,
    queued: HashSet<String>,
    active: HashSet<String>,
    spelling: HashMap<String, String>,
    /// 查失败了的地址 -> 什么时候可以再试
    skip: HashMap<String, f64>,
    /// 歇到什么时候、为什么
    resting: (f64, String),
    /// 连续几个地址没查成
    strikes: u32,
    started: bool,
}

#[derive(Clone)]
struct SummaryData {
    known: usize,
    api: Arc<Vec<String>>,
    human: Arc<Vec<String>>,
    imported: Option<(i64, i64)>,
}

pub struct ApiUsers {
    cache: Arc<Cache>,
    clock: Clock,
    pub enabled: bool,
    poster: Option<Box<dyn Poster>>,
    pub pause: f64,
    log: Log,
    state: Mutex<State>,
    summary_cache: Mutex<Option<(u64, std::time::Instant, SummaryData)>>,
    ready: Condvar,
    halt: Signal,
    /// 测试用: 设成 `Some` 以后不真的等, 只把每次想歇几秒记在里面。
    #[cfg(test)]
    pub naps: Mutex<Option<Vec<f64>>>,
}

impl ApiUsers {
    /// `poster` 为 `None`, 或者 `enabled` 为假: 不去网站查, 只用缓存里已有的和导入的结果。
    pub fn new(cache: Arc<Cache>, clock: Clock, enabled: bool, poster: Option<Box<dyn Poster>>, log: Log) -> ApiUsers {
        ApiUsers {
            cache,
            clock,
            enabled: enabled && poster.is_some(),
            poster,
            pause: FLAG_PAUSE,
            log,
            state: Mutex::default(),
            summary_cache: Mutex::default(),
            ready: Condvar::new(),
            halt: Signal::new(),
            #[cfg(test)]
            naps: Mutex::new(None),
        }
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    // -- 状态 --------------------------------------------------------------- //
    /// ("ok" 正常 / "blocked" 网站不让查或正在限流 / "off" 没开, 说明)。
    pub fn state(&self) -> (&'static str, String) {
        if !self.enabled {
            return ("off", "没有联网或者关掉了自动查询".into());
        }
        let state = locked(&self.state);
        if state.resting.0 > self.now() {
            return ("blocked", state.resting.1.clone());
        }
        ("ok", String::new())
    }

    /// 页面打开时要的: 状态、查明了多少个、其中是 API 用户的(api)和不是的(human)地址。两样都给, 页面一打开就认得,
    /// 排行榜"只看 API 用户 / 只看非 API"刷新以后照样筛得出来; 查不到账户的不列(页面上当没查明)。
    /// imported: 用户导入的结果, 最近一次是什么时候导入的(秒)、现在有几个地址的标记是导入来的; 没导入过是 null
    pub fn summary(&self) -> Out<Value> {
        let ver = self.cache.flags_version();
        let cached = if let Some((cached_ver, at, cached)) = &*locked(&self.summary_cache) {
            if *cached_ver == ver && at.elapsed() < Duration::from_secs(5) {
                Some(cached.clone())
            } else {
                None
            }
        } else {
            None
        };
        let cached = if let Some(cached) = cached {
            cached
        } else {
            let known = self.cache.get_flags::<&str>(None)?;
            let mut api = Vec::new();
            let mut human = Vec::new();
            let mut import_latest: Option<i64> = None;
            let mut import_count: i64 = 0;
            for (address, (flag, source, fetched_at)) in &known {
                if *flag == FLAG_YES {
                    api.push(address.clone());
                } else if *flag == FLAG_NO {
                    human.push(address.clone());
                }
                if source == "import" {
                    import_latest = Some(import_latest.map_or(*fetched_at, |cur| cur.max(*fetched_at)));
                    import_count += 1;
                }
            }
            api.sort();
            human.sort();
            let data = SummaryData {
                known: known.len(),
                api: Arc::new(api),
                human: Arc::new(human),
                imported: import_latest.map(|at| (at, import_count)),
            };
            let ver_after = self.cache.flags_version();
            *locked(&self.summary_cache) = Some((ver_after, std::time::Instant::now(), data.clone()));
            data
        };
        let (state, reason) = self.state();
        let imported = cached.imported.map(|(at, count)| json!({"at": at, "count": count}));
        Ok(json!({
            "state": state,
            "reason": reason,
            "known": cached.known,
            "api": &*cached.api,
            "human": &*cached.human,
            "imported": imported,
        }))
    }

    pub fn start(self: &Arc<Self>) {
        if !self.enabled || std::mem::replace(&mut locked(&self.state).started, true) {
            return;
        }
        for number in 0..FLAG_WORKERS {
            let users = self.clone();
            let _ = super::spawn(&format!("predict-flags-{}", number + 1), move || users.work());
        }
    }

    pub fn stop(&self) {
        self.halt.stop();
        let _state = locked(&self.state);
        self.ready.notify_all();
    }

    // -- 页面来问 ----------------------------------------------------------- //
    /// 这些地址里已经知道的标记(小写地址 -> 1 / 0 / 2); 不知道的和该重新查的排进队里慢慢查。
    pub fn lookup(&self, addresses: &[String]) -> Out<Value> {
        let now = self.now();
        let known = self.cache.get_flags(Some(addresses))?;
        let mut flags: IndexMap<String, i64> = IndexMap::new();
        let mut todo: Vec<&String> = Vec::new();
        for address in addresses {
            let key = address.to_lowercase();
            if let Some(entry) = known.get(&key) {
                flags.insert(key, entry.0);
                if now - (entry.2 as f64) < flag_ttl(entry.0) {
                    continue;
                }
            }
            todo.push(address);
        }
        let (state, reason) = self.state();
        let mut pending = 0;
        if !todo.is_empty() && state == "ok" {
            let mut queue = locked(&self.state);
            for address in todo.into_iter().rev() {
                // 倒着往队首放, 这样排在前面的地址先查
                let key = address.to_lowercase();
                if queue.skip.get(&key).copied().unwrap_or(0.0) > now {
                    continue;
                }
                pending += 1;
                if queue.queued.contains(&key) || queue.active.contains(&key) {
                    continue;
                }
                queue.spelling.insert(key.clone(), address.clone());
                queue.queue.push_front(key.clone());
                queue.queued.insert(key);
            }
            while queue.queue.len() > FLAG_QUEUE {
                if let Some(dropped) = queue.queue.pop_back() {
                    queue.queued.remove(&dropped);
                    queue.spelling.remove(&dropped);
                }
            }
            self.ready.notify_all();
        }
        Ok(json!({"flags": flags, "pending": pending, "state": state, "reason": reason}))
    }

    /// 存一批别处查来的结果(浏览器直接查的、用户导入的): 地址 -> true / false / null(平台上查不到这个账户)。
    pub fn store(&self, results: &Value, source: &str) -> Out<usize> {
        let Some(results) = results.as_object() else {
            return Err(Fail::bad("results 应当是 地址 -> true / false 的对象"));
        };
        if results.len() > MAX_FLAG_ITEMS {
            return Err(Fail::bad(format!("一次最多 {MAX_FLAG_ITEMS} 条")));
        }
        let mut flags: IndexMap<String, i64> = IndexMap::new();
        for (address, value) in results {
            if !is_address(address) {
                return Err(Fail::bad(format!("不是合法的地址: {}", py::head(address, 60))));
            }
            let flag = match value {
                Value::Bool(true) => FLAG_YES,
                Value::Bool(false) => FLAG_NO,
                Value::Null => FLAG_NONE,
                _ => return Err(Fail::bad("每个地址的结果只能是 true、false 或 null")),
            };
            flags.insert(address.to_lowercase(), flag);
        }
        if !flags.is_empty() {
            let pairs: Vec<(&String, i64)> = flags.iter().map(|(address, flag)| (address, *flag)).collect();
            self.cache.save_flags(&pairs, source, self.now())?;
            *locked(&self.summary_cache) = None;
            let removed: HashSet<&String> = flags.keys().collect();
            let mut queue = locked(&self.state); // 已经知道了的就不用再排队去查
            let mut dropped = false;
            for key in &removed {
                if queue.queued.remove(*key) {
                    queue.spelling.remove(*key);
                    dropped = true;
                }
            }
            if dropped {
                queue.queue.retain(|queued| !removed.contains(queued));
            }
        }
        Ok(flags.len())
    }

    // -- 去网站查 ----------------------------------------------------------- //
    fn nap(&self, seconds: f64) -> Result<(), Trouble> {
        #[cfg(test)]
        {
            if let Some(naps) = locked(&self.naps).as_mut() {
                naps.push(seconds);
                return Ok(());
            }
        }
        if seconds > 0.0 && self.halt.pause(seconds) {
            return Err(Trouble::Stopped);
        }
        Ok(())
    }

    /// 停手: 清空队列, 过 seconds 秒再试。
    fn rest(&self, seconds: f64, reason: String) {
        let fresh = {
            let mut state = locked(&self.state);
            let fresh = state.resting.0 <= self.now();
            state.resting = (self.now() + seconds, reason.clone());
            // 歇完了重新数: 不然歇完以后头一回偶然出错, 就又要歇半小时
            state.strikes = 0;
            state.queue.clear();
            state.queued.clear();
            state.spelling.clear();
            fresh
        };
        if fresh {
            (self.log)(&format!("[注意] 查不了 API 用户标记: {reason}; {} 分钟后再试", py::floor_div(seconds, 60.0) as i64));
        }
    }

    /// 发一个查询, 返回响应里的 data。限流和服务端出错会重试几次; 被拒绝返回 Refused, 其余失败返回 Api。
    fn query(&self, query: &str, address: &str, operation: &str) -> Result<Value, Trouble> {
        let Some(poster) = &self.poster else {
            return Err(api_error(0, "请求失败"));
        };
        let body = dumps(&json!({"query": query, "variables": {"address": address}, "operationName": operation}), Json::SPACED_ASCII);
        let headers = [("Content-Type", "application/json"), ("Accept", "application/json"), ("User-Agent", api::USER_AGENT)];
        let (mut status, mut message) = (0u16, String::from("请求失败"));
        for attempt in 0..FLAG_ATTEMPTS {
            self.nap(self.pause)?;
            let mut wait = f64::from(1u32 << attempt);
            let retry = match poster.post(GRAPHQL_URL, body.as_bytes(), &headers, FLAG_TIMEOUT) {
                Err(reason) => {
                    status = 0;
                    message = format!("网络请求失败: {reason}");
                    true
                }
                Ok(reply) => {
                    status = reply.status;
                    let mut again = status == 429 || (500..600).contains(&status);
                    let after = match reply.header("retry-after").filter(|text| !text.is_empty()) {
                        Some(text) => py::parse_float(text),
                        None => Some(0.0),
                    };
                    if let Some(after) = after {
                        let capped = if 60.0 < after { 60.0 } else { after };
                        if capped > wait {
                            wait = capped;
                        }
                    }
                    let payload: Option<Value> = serde_json::from_slice(&reply.body).ok();
                    if matches!(status, 401 | 403) {
                        return Err(Trouble::Refused(format!("HTTP {status}")));
                    }
                    match payload.as_ref().and_then(Value::as_object) {
                        None => {
                            if !again {
                                // 没报错却不是 JSON: 多半是网站的防护页
                                return Err(Trouble::Refused(format!("HTTP {status}, 返回的不是 JSON")));
                            }
                            message = format!("HTTP {status}");
                        }
                        Some(payload) => {
                            let errors: &[Value] = payload.get("errors").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                            let texts: Vec<String> = errors
                                .iter()
                                .filter(|item| item.is_object())
                                .map(|item| format!("{} {}", py::text_or_empty(&item["message"]), py::text_or_empty(&item["extensions"]["code"])))
                                .collect();
                            if texts.iter().any(|text| mentions_rate_limit(text)) {
                                if status == 200 {
                                    status = 429;
                                }
                                again = true;
                            }
                            if status == 200 && errors.is_empty() {
                                if let Some(data) = payload.get("data").filter(|data| data.is_object()) {
                                    return Ok(data.clone());
                                }
                            }
                            let joined = texts.iter().map(|text| py::strip(text)).collect::<Vec<_>>().join("; ");
                            let detail = py::head(&joined, 200);
                            message = format!("HTTP {status}: {}", if detail.is_empty() { "请求失败" } else { detail });
                        }
                    }
                    again
                }
            };
            if !retry || attempt == FLAG_ATTEMPTS - 1 {
                return Err(api_error(status, message));
            }
            self.nap(wait)?;
        }
        Err(api_error(status, message)) // 理论上走不到这里
    }

    /// 问网站这个地址是不是 API 用户, 返回 FLAG_YES / FLAG_NO / FLAG_NONE。
    fn ask(&self, address: &str) -> Result<i64, Trouble> {
        let account = self.query(ACCOUNT_QUERY, address, "GetPredictAccount")?;
        let Some(canonical) = account["account"]["address"].as_str().filter(|canonical| is_address(canonical)) else {
            return Ok(FLAG_NONE);
        };
        match self.query(API_USER_QUERY, canonical, "GetIsApiUser")?["isApiUser"] {
            Value::Bool(true) => Ok(FLAG_YES),
            Value::Bool(false) => Ok(FLAG_NO),
            _ => Err(api_error(0, "接口没有返回明确的 true / false")),
        }
    }

    /// 查一个地址并存下结果; 查不了(被拒绝、限流、出错)返回 None。
    fn resolve(&self, address: &str) -> Result<Option<i64>, Trouble> {
        let key = address.to_lowercase();
        if self.state().0 != "ok" {
            return Ok(None);
        }
        let flag = match self.ask(address) {
            Ok(flag) => flag,
            Err(Trouble::Stopped) => return Err(Trouble::Stopped),
            Err(Trouble::Refused(reason)) => {
                self.rest(FLAG_REST, format!("predict.fun 拒绝了看板服务的查询({reason})"));
                return Ok(None);
            }
            Err(Trouble::Api(err)) => {
                let strikes = {
                    let mut state = locked(&self.state);
                    state.strikes += 1;
                    let retry_at = self.now() + FLAG_SKIP;
                    state.skip.insert(key, retry_at);
                    if state.skip.len() > 5000 {
                        state.skip.clear();
                    }
                    state.strikes
                };
                if err.status == 429 {
                    self.rest(FLAG_COOL, "predict.fun 在限流".into());
                } else if strikes >= 5 {
                    // 一个接一个地失败: 多半是接口变了或者网络不通, 别再一个个去试
                    self.rest(FLAG_REST, format!("查询接连失败({err})"));
                }
                return Ok(None);
            }
        };
        locked(&self.state).strikes = 0;
        if let Err(err) = self.cache.save_flags(&[(key.as_str(), flag)], "auto", self.now()) {
            (self.log)(&format!("[注意] 查 API 用户标记时出错: {err}"));
        } else {
            *locked(&self.summary_cache) = None;
        }
        Ok(Some(flag))
    }

    fn work(&self) {
        while !self.halt.stopped() {
            let (key, address) = {
                let mut state = locked(&self.state);
                while state.queue.is_empty() && !self.halt.stopped() {
                    state = self.ready.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                if self.halt.stopped() {
                    return;
                }
                let Some(key) = state.queue.pop_front() else {
                    continue;
                };
                state.queued.remove(&key);
                let address = state.spelling.remove(&key).unwrap_or_else(|| key.clone());
                state.active.insert(key.clone());
                (key, address)
            };
            let outcome = guarded(|| self.resolve(&address));
            locked(&self.state).active.remove(&key);
            match outcome {
                Ok(Err(Trouble::Stopped)) => return,
                Ok(_) => {}
                Err(detail) => (self.log)(&format!("[注意] 查 API 用户标记时出错: {detail}")),
            }
        }
    }

    /// 测试用: 直接去网站问这个地址(不存); 没问成返回 `None`。
    #[cfg(test)]
    pub fn ask_now(&self, address: &str) -> Option<i64> {
        self.ask(address).ok()
    }

    /// 测试用: 不经过队列, 直接查这个地址并存下结果; 查不了返回 `None`。
    #[cfg(test)]
    pub fn resolve_now(&self, address: &str) -> Option<i64> {
        self.resolve(address).ok().flatten()
    }

    /// 测试用: 队列此刻的样子(各抄一份): 排着队的地址(队首在前)、queued、spelling、active。
    #[cfg(test)]
    pub fn peek(&self) -> (Vec<String>, HashSet<String>, HashMap<String, String>, HashSet<String>) {
        let state = locked(&self.state);
        (state.queue.iter().cloned().collect(), state.queued.clone(), state.spelling.clone(), state.active.clone())
    }
}
