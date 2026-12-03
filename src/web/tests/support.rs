//! 看板测试共用的东西: 临时目录里的缓存、可以拨的钟、把一轮"结算"进缓存。全部是编出来的数据, 不访问网络。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use jiff::civil::Date;
use serde_json::{json, Value};

pub use crate::fixtures::*;
pub use crate::store::tests::TempDir;

use crate::api::ApiError;
use crate::cache::Cache;
use crate::client::{Api, HttpReply, Query};
use crate::clock::Zone;
use crate::dec::Dec;
use crate::py::{dumps, Json};
use crate::rounds::{fetch_round, RoundResult};
use crate::web::engine::Engine;
use crate::web::flags::Poster;
use crate::web::{record_fields, row_fields, versus_fields, Clock, Log, SharedApi, ROUND_FIELDS};

pub const STRANGER: &str = "0xe5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5";

/// 挂单返佣比例。
pub fn rate() -> Dec {
    d("0.25")
}

/// `MIDNIGHT` 是北京时间这一天的 00:00。
pub fn day() -> Date {
    jiff::civil::date(2026, 12, 3)
}

/// Unix 秒 -> 接口里的时间串。
pub fn iso(moment: i64) -> String {
    Zone::utc().format(moment * 1_000_000, "%Y-%m-%dT%H:%M:%S.000Z")
}

/// 榜单一行里某一列的位置(`/api/day` 的 rows)。
pub fn row(name: &str) -> usize {
    row_fields().iter().position(|field| *field == name).unwrap_or_else(|| panic!("榜单里没有这一列: {name}"))
}

/// 轮次列表里某一列的位置(`/api/day` 的 rounds)。
pub fn round(name: &str) -> usize {
    ROUND_FIELDS.iter().position(|field| *field == name).unwrap_or_else(|| panic!("轮次里没有这一列: {name}"))
}

/// 逐轮记录里某一列的位置(`/api/address`)。
pub fn record(name: &str) -> usize {
    record_fields().iter().position(|field| *field == name).unwrap_or_else(|| panic!("逐轮记录里没有这一列: {name}"))
}

/// 对手方表里某一列的位置(`/api/versus`)。
pub fn versus(name: &str) -> usize {
    versus_fields().iter().position(|field| *field == name).unwrap_or_else(|| panic!("对手方表里没有这一列: {name}"))
}

/// 可以拨的钟: 测试里的"现在"。
#[derive(Clone)]
pub struct FakeClock(Arc<Mutex<f64>>);

impl FakeClock {
    pub fn new(now: f64) -> FakeClock {
        FakeClock(Arc::new(Mutex::new(now)))
    }

    pub fn get(&self) -> f64 {
        *self.0.lock().unwrap()
    }

    pub fn set(&self, now: f64) {
        *self.0.lock().unwrap() = now;
    }

    pub fn advance(&self, seconds: f64) {
        *self.0.lock().unwrap() += seconds;
    }

    /// 交给被测代码的钟。
    pub fn clock(&self) -> Clock {
        let shared = self.0.clone();
        Arc::new(move || *shared.lock().unwrap())
    }
}

/// 假接口外面套一把锁: 交给被测代码以后, 测试里还能接着改它(比如让原先报错的请求恢复正常)。
pub struct Remote(pub RwLock<FakeApi>);

impl Api for Remote {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        self.0.read().unwrap().get(path, query)
    }
}

/// 套在一个接口外面: 开关开着的时候一问就中断(panic), 像代码里出了意料之外的毛病; 关上以后照常回答。
pub struct Tripwire {
    api: SharedApi,
    armed: AtomicBool,
}

impl Tripwire {
    /// 一开始开关是开着的。
    pub fn new(api: SharedApi) -> Arc<Tripwire> {
        Arc::new(Tripwire { api, armed: AtomicBool::new(true) })
    }

    /// 毛病过去了: 以后照常回答。
    pub fn disarm(&self) {
        self.armed.store(false, Ordering::SeqCst);
    }
}

impl Api for Tripwire {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        if self.armed.load(Ordering::SeqCst) {
            panic!("意料之外");
        }
        self.api.get(path, query)
    }
}

/// 一次请求: (url, 请求体, 请求头, 超时)。
pub type Request = (String, Value, Vec<(String, String)>, f64);

#[derive(Default)]
struct Graph {
    /// 小写地址 -> true / false; 不在里面 = 平台上没有这个账户
    users: HashMap<String, bool>,
    /// 排好的回答: 一个应答, 或者要报的网络错误
    script: VecDeque<Result<HttpReply, String>>,
    /// (operationName, 地址)
    calls: Vec<(String, String)>,
    requests: Vec<Request>,
}

/// 假的 predict.fun 网站接口: 记下每个请求; 先按 script 里排好的回答, 排完了按 users 回答。
/// 抄一份交给被测的代码, 自己留着的这份照样能排回答、看请求。
#[derive(Clone, Default)]
pub struct FakeGraph(Arc<Mutex<Graph>>);

impl FakeGraph {
    pub fn new(users: &[(&str, bool)]) -> FakeGraph {
        let graph = FakeGraph::default();
        for (address, flag) in users {
            graph.set_user(address, *flag);
        }
        graph
    }

    /// 平台上有这个账户, 它是(或不是)API 用户。
    pub fn set_user(&self, address: &str, api_user: bool) {
        self.0.lock().unwrap().users.insert(address.to_lowercase(), api_user);
    }

    /// 往 script 里再排一个回答。
    pub fn push(&self, canned: Result<HttpReply, String>) {
        self.0.lock().unwrap().script.push_back(canned);
    }

    pub fn calls(&self) -> Vec<(String, String)> {
        self.0.lock().unwrap().calls.clone()
    }

    pub fn requests(&self) -> Vec<Request> {
        self.0.lock().unwrap().requests.clone()
    }

    /// 把记下的 calls 清掉。
    pub fn forget(&self) {
        self.0.lock().unwrap().calls.clear();
    }
}

impl Poster for FakeGraph {
    fn post(&self, url: &str, body: &[u8], headers: &[(&str, &str)], timeout: f64) -> Result<HttpReply, String> {
        let request: Value = serde_json::from_slice(body).expect("请求体应当是 JSON");
        let operation = request["operationName"].as_str().expect("请求里应当有 operationName").to_string();
        let address = request["variables"]["address"].as_str().expect("请求里应当有地址").to_string();
        let mut graph = self.0.lock().unwrap();
        graph.calls.push((operation.clone(), address.clone()));
        let headers = headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        graph.requests.push((url.to_string(), request, headers, timeout));
        if let Some(canned) = graph.script.pop_front() {
            return canned;
        }
        let user = graph.users.get(&address.to_lowercase());
        if operation == "GetPredictAccount" {
            let account = if user.is_some() { json!({"address": canonical(&address), "name": "某人"}) } else { Value::Null };
            return answer(json!({"data": {"account": account}}));
        }
        answer(json!({"data": {"isApiUser": user.expect("没料到会问这个地址是不是 API 用户")}}))
    }
}

/// 平台返回的地址写法(和页面上问的不一定一样)。
pub fn canonical(address: &str) -> String {
    format!("0x{}", address[2..].to_uppercase())
}

/// 网站的一个应答: 状态码、响应头、响应体。
pub fn reply(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Result<HttpReply, String> {
    let headers = headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
    Ok(HttpReply { status, headers, body: body.to_vec() })
}

/// 网站正常应答时的样子: 200, JSON。
pub fn answer(data: Value) -> Result<HttpReply, String> {
    reply(200, &[("content-type", "application/json")], dumps(&data, Json::SPACED_ASCII).as_bytes())
}

/// 最多等 seconds 秒, 返回 check 有没有成立(一成立就返回)。
pub fn wait_up_to(seconds: f64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// 后台线程干的事要等一等才看得到: 最多等 10 秒, 返回等到了没有。
pub fn eventually(check: impl FnMut() -> bool) -> bool {
    wait_up_to(10.0, check)
}

/// 同上, 没等到就算错; `what` 说的是在等什么。
pub fn wait_until(what: &str, check: impl FnMut() -> bool) {
    assert!(eventually(check), "等了 10 秒还没等到: {what}");
}

/// 把运行窗口里的话收集起来的记录器。
#[derive(Clone, Default)]
pub struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    pub fn log(&self) -> Log {
        let shared = self.0.clone();
        Arc::new(move |line: &str| shared.lock().unwrap().push(line.to_string()))
    }

    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    pub fn joined(&self) -> String {
        self.all().join("\n")
    }
}

/// 一轮里唯一的那笔成交长什么样: `buyer` 吃单买入, 对手 OTHER 挂单卖出。
#[derive(Clone)]
pub struct Trade {
    /// None(未结算) / "Up" / "Down" / "tie"
    pub winner: Option<&'static str>,
    pub buyer: &'static str,
    pub outcome: i64,
    pub shares: &'static str,
    pub price: &'static str,
    /// 不给就按开始时间编一个: 1000 + 当天第几轮
    pub market_id: Option<i64>,
    /// 开盘后第几秒成交
    pub second: i64,
}

impl Default for Trade {
    fn default() -> Trade {
        Trade { winner: Some("Up"), buyer: ME, outcome: UP, shares: "100", price: "0.5", market_id: None, second: 60 }
    }
}

/// 某一轮默认的市场编号。
pub fn market_id_of(start: i64) -> i64 {
    1000 + (start - MIDNIGHT) / 300
}

/// 一轮里只有一笔成交: `trade.buyer` 吃单买入, 对手 OTHER 挂单卖出。
pub fn round_events(start: i64, trade: &Trade) -> Vec<Value> {
    let market = make_market(trade.market_id.unwrap_or_else(|| market_id_of(start)), start, trade.winner);
    vec![taker_buy_at(market, trade.buyer, trade.outcome, trade.shares, trade.price, &iso(start + trade.second))]
}

/// 像真的拉取那样把一轮算出来存进缓存(一轮 300 秒)。
pub fn settle_events(cache: &Cache, start: i64, events: Vec<Value>) -> RoundResult {
    settle_events_every(cache, start, events, 300)
}

/// 同上, 轮长自己给。
pub fn settle_events_every(cache: &Cache, start: i64, events: Vec<Value>, interval: i64) -> RoundResult {
    let api = FakeApi::new().round(start, events);
    let result = fetch_round(&api, SERIES, start, &rate(), None, interval).unwrap();
    cache.save_round(&result, (start + interval + 60) as f64).unwrap();
    result
}

/// 结算一轮只有一笔成交的轮次。
pub fn settle(cache: &Cache, start: i64, trade: &Trade) -> RoundResult {
    settle_events(cache, start, round_events(start, trade))
}

/// 每个测试自己的一套: 临时目录、缓存、钟(北京时间 12 月 3 日中午)。
pub struct Bench {
    pub dir: TempDir,
    pub cache: Arc<Cache>,
    pub clock: FakeClock,
}

impl Bench {
    pub fn new(name: &str) -> Bench {
        let dir = TempDir::new(name);
        let cache = Arc::new(Cache::open(&dir.0.join("cache.sqlite3")).unwrap());
        Bench { dir, cache, clock: FakeClock::new((MIDNIGHT + 12 * 3600) as f64) }
    }

    pub fn engine(&self) -> Arc<Engine> {
        self.engine_every(300)
    }

    pub fn engine_every(&self, interval: i64) -> Arc<Engine> {
        Arc::new(Engine::new(self.cache.clone(), SERIES, shanghai(), interval, 0, self.clock.clock()))
    }

    /// 这一天(12 月 3 日)的榜单数据。
    pub fn day_data(&self, engine: &Engine) -> Value {
        engine.day_data(day()).unwrap()
    }
}
