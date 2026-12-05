//! 测试共用的东西: 虚构的地址、市场和成交事件, 以及一个按路径回答的假接口。全部是编出来的, 不访问网络。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::api::ApiError;
use crate::client::{Api, Query, PAGE_SIZE};
use crate::clock::{self, Zone};
use crate::dec::{Dec, Rounding};
use crate::rounds::{micro, FIELDS};

pub const ME: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
pub const ME2: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
pub const OTHER: &str = "0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
pub const OTHER2: &str = "0xd4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4";
pub const SERIES: &str = "btc-updown-5m";
/// 2026-12-02 16:00:00 UTC = 北京时间 12 月 3 日 00:00
pub const MIDNIGHT: i64 = 1_796_227_200;
pub const UP: i64 = 1;
pub const DOWN: i64 = 2;
/// 成交事件默认的成交时间: 开盘后第 60 秒
pub const AT: &str = "2026-12-02T16:01:00.000Z";

static COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn serial() -> u64 {
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

pub fn d(text: &str) -> Dec {
    Dec::parse(text).unwrap_or_else(|| panic!("写法不对: {text}"))
}

/// 十进制数 -> 18 位小数的整数串(多出来的小数截掉)。
pub fn wei(value: &Dec) -> String {
    let scaled = value * Dec::pow10(18);
    let mut whole = scaled.quantize(0, Rounding::HalfEven);
    if whole > scaled {
        whole -= Dec::one();
    }
    whole.to_string()
}

/// 金额写法 -> 缓存里的整数(百万分之一)。
pub fn usd(text: &str) -> i64 {
    micro(&d(text)).unwrap()
}

/// 同一个地址的另一种大小写写法。
pub fn recased(address: &str) -> String {
    address.to_uppercase().replace("0X", "0x")
}

pub fn slug_of(start: i64) -> String {
    format!("{SERIES}-{start}")
}

/// 开盘后第几秒 -> 接口里的时间串。
pub fn at(second: i64) -> String {
    Zone::utc().format((MIDNIGHT + second) * 1_000_000, "%Y-%m-%dT%H:%M:%S.000Z")
}

pub fn shanghai() -> Zone {
    clock::resolve_zone("Asia/Shanghai").unwrap()
}

/// 按字段名拼一条缓存记录(FIELDS 的顺序), 没给的字段都是 0。
pub fn rec(pnl: i64, fields: &[(&str, i64)]) -> Vec<i64> {
    let mut values = vec![0; FIELDS.len()];
    values[0] = pnl;
    for (name, value) in fields {
        let position = FIELDS.iter().position(|field| field == name).unwrap_or_else(|| panic!("没有这个字段: {name}"));
        values[position] = *value;
    }
    values
}

/// 把一条记录变回 (字段名, 数值), 只留非零的, 断言时一眼能看出差在哪。
pub fn named(values: &[i64]) -> Vec<(&'static str, i64)> {
    assert_eq!(values.len(), FIELDS.len(), "记录的项数不对");
    FIELDS.iter().copied().zip(values.iter().copied()).filter(|(_, value)| *value != 0).collect()
}

/// 记录里某个字段的值。
pub fn field(values: &[i64], name: &str) -> i64 {
    values[FIELDS.iter().position(|field| *field == name).unwrap_or_else(|| panic!("没有这个字段: {name}"))]
}

#[derive(Clone, Copy)]
pub struct MarketSpec {
    pub id: i64,
    pub start: i64,
    pub winner: Option<&'static str>,
    pub series: &'static str,
    pub status: Option<&'static str>,
}

pub fn spec() -> MarketSpec {
    MarketSpec { id: 1001, start: MIDNIGHT, winner: None, series: SERIES, status: None }
}

pub fn won(winner: &'static str) -> MarketSpec {
    MarketSpec { winner: Some(winner), ..spec() }
}

/// `winner`: None(未结算) / "Up" / "Down" / "tie"。
pub fn market(spec: MarketSpec) -> Value {
    let states = match spec.winner {
        None => (None, None),
        Some("Up") => (Some("WON"), Some("LOST")),
        Some("Down") => (Some("LOST"), Some("WON")),
        _ => (Some("WON"), Some("WON")),
    };
    json!({
        "id": spec.id,
        "title": "BTC Up or Down",
        "status": spec.status.unwrap_or(if spec.winner.is_some() { "RESOLVED" } else { "REGISTERED" }),
        "categorySlug": format!("{}-{}", spec.series, spec.start),
        "seriesSlug": spec.series,
        "feeRateBps": 200,
        "outcomes": [
            {"name": "Up", "indexSet": UP, "status": states.0},
            {"name": "Down", "indexSet": DOWN, "status": states.1},
        ],
        "variantData": {"startPrice": 100000.5, "endPrice": 100100.5},
        "description": "接口里还有很多用不到的字段",
    })
}

/// 某一轮的市场; `winner` 同 [`market`]。
pub fn make_market(id: i64, start: i64, winner: Option<&'static str>) -> Value {
    market(MarketSpec { id, start, winner, ..spec() })
}

pub fn leg(signer: &str, side: &str, outcome: i64, amount: &str, price: &str, fee: &Dec) -> Value {
    json!({
        "quoteType": if side == "buy" { "Bid" } else { "Ask" },
        "amount": wei(&d(amount)),
        "price": wei(&d(price)),
        "outcome": {"name": if outcome == UP { "Up" } else { "Down" }, "indexSet": outcome, "status": null},
        "signer": signer,
        "hash": format!("0xhash{}", serial()),
        "fee": {"amount": wei(fee), "type": if side == "buy" { "SHARES" } else { "COLLATERAL" }},
    })
}

/// 不收手续费的一腿(挂单方)。
pub fn free(signer: &str, side: &str, outcome: i64, amount: &str, price: &str) -> Value {
    leg(signer, side, outcome, amount, price, &Dec::zero())
}

pub fn make_match_at(market: Value, taker: Value, makers: Vec<Value>, at: &str) -> Value {
    let number = serial();
    json!({
        "market": market,
        "amountFilled": taker["amount"],
        "priceExecuted": taker["price"],
        "taker": taker,
        "makers": makers,
        "transactionHash": format!("0xtx{number}"),
        "settlementId": number.to_string(),
        "executedAt": at,
    })
}

pub fn make_match(market: Value, taker: Value, makers: Vec<Value>) -> Value {
    make_match_at(market, taker, makers, AT)
}

pub fn make_activity(name: &str, market: Value, amount: &str) -> Value {
    json!({
        "name": name,
        "createdAt": "2026-12-02T16:02:00.000Z",
        "transactionHash": format!("0xact{}", serial()),
        "amountFilled": wei(&d(amount)),
        "market": market,
        "outcome": null,
    })
}

/// 吃单买入: 手续费 2% 以份额扣, 对手 `maker` 是同方向的卖单。
pub fn taker_buy_from(market: Value, signer: &str, outcome: i64, amount: &str, price: &str, maker: &str, at: &str) -> Value {
    let price_d = d(price);
    let fee = d("0.02") * price_d.clone().min(Dec::one() - &price_d) * d(amount) / &price_d;
    make_match_at(market, leg(signer, "buy", outcome, amount, price, &fee), vec![free(maker, "sell", outcome, amount, price)], at)
}

/// 吃单买入, 对手是 OTHER, 开盘后第 60 秒成交。
pub fn taker_buy(market: Value, signer: &str, outcome: i64, amount: &str, price: &str) -> Value {
    taker_buy_from(market, signer, outcome, amount, price, OTHER, AT)
}

/// 吃单买入, 对手是 OTHER, 指定成交时间。
pub fn taker_buy_at(market: Value, signer: &str, outcome: i64, amount: &str, price: &str, at: &str) -> Value {
    taker_buy_from(market, signer, outcome, amount, price, OTHER, at)
}

/// ME 吃单买 100 份 Up @0.50(手续费 2 份), 对手 OTHER 挂单卖出。
pub fn simple_round(start: i64, winner: Option<&'static str>, market_id: i64) -> Vec<Value> {
    vec![taker_buy(make_market(market_id, start, winner), ME, UP, "100", "0.5")]
}

type Call = (String, Vec<(String, String)>);

/// 按排行榜和看板用到的接口伪造的客户端(线程安全)。
pub struct FakeApi {
    /// 轮次的 slug -> 成交事件列表
    pub rounds: Mutex<HashMap<String, Vec<Value>>>,
    /// slug -> 分类(没有成交的轮次用)
    pub categories: HashMap<String, Value>,
    /// 市场 id -> 订单簿(接口 data 里的内容)
    pub books: HashMap<i64, Value>,
    pub names: HashMap<String, String>,
    pub interval: i64,
    pub rebate_bps: i64,
    /// 轮次的 slug(或市场 id) -> 要报的 HTTP 状态码
    pub fail: HashMap<String, u16>,
    /// 成交列表每页最多给几条(设小一点可以测翻页)
    pub page: usize,
    /// 小写地址 -> 它所有成交的时间(Unix 毫秒): 按地址查成交、不带 categoryId 的请求(找第一笔成交)用
    pub trades: HashMap<String, Vec<i64>>,
    /// 每一次请求: (路径, 参数)。成交列表翻页时只记第一页, 也不记每页条数;
    /// 只问最新几笔的(看板刚收盘时先问一下结算了没有)记着条数, 和拉全的分得开。
    pub calls: Mutex<Vec<Call>>,
}

impl FakeApi {
    pub fn new() -> FakeApi {
        FakeApi {
            rounds: Mutex::default(),
            categories: HashMap::new(),
            books: HashMap::new(),
            names: HashMap::new(),
            interval: 300,
            rebate_bps: 2500,
            fail: HashMap::new(),
            page: 150,
            trades: HashMap::new(),
            calls: Mutex::default(),
        }
    }

    /// 某个地址的成交时间(Unix 毫秒, 顺序随意)。
    pub fn trades(mut self, address: &str, times: &[i64]) -> FakeApi {
        self.trades.insert(address.to_lowercase(), times.to_vec());
        self
    }

    /// 某一轮(按开始时间)的成交。
    pub fn round(self, start: i64, events: Vec<Value>) -> FakeApi {
        self.set_round(start, events);
        self
    }

    pub fn set_round(&self, start: i64, events: Vec<Value>) {
        self.rounds.lock().unwrap().insert(slug_of(start), events);
    }

    pub fn category(mut self, start: i64, markets: Vec<Value>) -> FakeApi {
        let slug = slug_of(start);
        self.categories.insert(slug.clone(), json!({"slug": slug, "markets": markets}));
        self
    }

    pub fn name(mut self, address: &str, name: &str) -> FakeApi {
        self.names.insert(address.to_string(), name.to_string());
        self
    }

    pub fn failing(mut self, key: impl ToString, status: u16) -> FakeApi {
        self.fail.insert(key.to_string(), status);
        self
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// 路径以 `prefix` 开头的请求有几次。
    pub fn count(&self, prefix: &str) -> usize {
        self.calls.lock().unwrap().iter().filter(|(path, _)| path.starts_with(prefix)).count()
    }

    /// 拉过成交的轮次(slug), 按请求的先后。只问最新几笔的不算(见 [`FakeApi::peeked_rounds`])。
    pub fn asked_rounds(&self) -> Vec<String> {
        self.rounds_asked(false)
    }

    /// 只问过最新几笔成交的轮次(slug), 按请求的先后。
    pub fn peeked_rounds(&self) -> Vec<String> {
        self.rounds_asked(true)
    }

    fn rounds_asked(&self, peeks: bool) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        let param = |params: &[(String, String)], name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
        let slugs = calls.iter().filter(|(path, params)| {
            path == "/orders/matches" && param(params, "categoryId").is_some() && param(params, "first").is_some() == peeks
        });
        slugs.map(|(_, params)| param(params, "categoryId").unwrap_or_default()).collect()
    }

    /// 按地址查成交、不分轮次(找第一笔成交用): 时间边界是开区间, 新的在前, 每条只带成交时间。
    fn signed_trades(&self, query: &Query) -> Result<Value, ApiError> {
        let signer = query.get("signerAddress").expect("不带 categoryId 的成交查询必须带 signerAddress").to_lowercase();
        if let Some(status) = self.fail.get(&signer) {
            return Err(failure(*status, "boom"));
        }
        let bound = |key: &str| query.get(key).map(|value| value.parse::<i64>().expect("时间边界应该是毫秒"));
        let (after, before) = (bound("executedAfter"), bound("executedBefore"));
        assert!(after.is_none_or(|after| after >= 0) && before.is_none_or(|before| before >= 0), "时间边界不该是负数: {after:?} {before:?}");
        let mut times: Vec<i64> = self.trades.get(&signer).cloned().unwrap_or_default();
        times.retain(|at| after.is_none_or(|after| *at > after) && before.is_none_or(|before| *at < before));
        times.sort_unstable_by(|a, b| b.cmp(a));
        let size = query.get("first").and_then(|first| first.parse::<usize>().ok()).unwrap_or(self.page).min(self.page).max(1);
        let cursor = if times.len() > size { Value::from(size.to_string()) } else { Value::Null };
        let data: Vec<Value> = times.iter().take(size).map(|at| json!({"executedAt": Zone::utc().format(at * 1000, "%Y-%m-%dT%H:%M:%S%.3fZ")})).collect();
        Ok(json!({"success": true, "cursor": cursor, "data": data}))
    }

    fn matches(&self, query: &Query) -> Result<Value, ApiError> {
        if query.get("categoryId").is_none() {
            return self.signed_trades(query);
        }
        let slug = query.get("categoryId").expect("拉成交必须带 categoryId");
        if let Some(status) = self.fail.get(slug) {
            return Err(failure(*status, "boom"));
        }
        let mut events = self.rounds.lock().unwrap().get(slug).cloned().unwrap_or_default();
        if let Some(signer) = query.get("signerAddress").map(str::to_lowercase).filter(|signer| !signer.is_empty()) {
            // 真的接口: 这个地址当吃单方或挂单方的成交都算
            let signed = |part: &Value| part["signer"].as_str().is_some_and(|other| other.to_lowercase() == signer);
            events.retain(|event| signed(&event["taker"]) || event["makers"].as_array().is_some_and(|makers| makers.iter().any(signed)));
        }
        let from = query.get("after").map_or(0, |cursor| cursor.parse::<usize>().expect("游标应该是上一页给的"));
        let size = query.get("first").and_then(|first| first.parse::<usize>().ok()).unwrap_or(self.page).min(self.page).max(1);
        let until = (from + size).min(events.len());
        let cursor = if until < events.len() { Value::from(until.to_string()) } else { Value::Null };
        Ok(json!({"success": true, "cursor": cursor, "data": events[from.min(until)..until]}))
    }
}

fn failure(status: u16, message: &str) -> ApiError {
    ApiError { status, message: message.to_string(), reset: None }
}

impl Api for FakeApi {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        if path != "/orders/matches" || query.get("after").is_none() {
            let paged = path == "/orders/matches" && query.get("first") == Some(PAGE_SIZE.to_string().as_str());
            let params = query.pairs().iter().filter(|(key, _)| key != "first" || !paged).cloned().collect();
            self.calls.lock().unwrap().push((path.to_string(), params));
        }
        if path == "/orders/matches" {
            return self.matches(query);
        }
        if path == format!("/series/{SERIES}") {
            return Ok(json!({"data": {"intervalSeconds": self.interval, "slug": SERIES}}));
        }
        if path == format!("/series/{SERIES}/rounds") {
            return Ok(json!({"data": [{"slug": slug_of(MIDNIGHT), "tags": [{"makerRebateBps": self.rebate_bps}, {"name": "x"}]}]}));
        }
        if path.starts_with("/series/") {
            return Err(failure(404, "series not found"));
        }
        if let Some(slug) = path.strip_prefix("/categories/") {
            return match self.categories.get(slug) {
                Some(category) => Ok(json!({"data": category})),
                None => Err(failure(404, "category not found")),
            };
        }
        if let Some(address) = path.strip_prefix("/account/") {
            return match self.names.get(address) {
                Some(name) => Ok(json!({"data": {"address": address, "name": name}})),
                None => Err(failure(404, "account not found")),
            };
        }
        if let Some(id) = path.strip_prefix("/markets/").and_then(|rest| rest.strip_suffix("/orderbook")) {
            if let Some(status) = self.fail.get(id) {
                return Err(failure(*status, "boom"));
            }
            return match id.parse::<i64>().ok().and_then(|id| self.books.get(&id)) {
                Some(book) => Ok(json!({"data": book})),
                None => Err(failure(404, "market not found")),
            };
        }
        panic!("没料到的请求: {path}");
    }
}

/// 对照数据: 每行一个场景, 输入和标准答案(由原先的 Python 版算出)都在里面。
pub fn cases(packed: &[u8]) -> Vec<Value> {
    use std::io::Read as _;
    let mut text = String::new();
    flate2::read::MultiGzDecoder::new(packed).read_to_string(&mut text).expect("对照数据解不开");
    text.lines().map(|line| serde_json::from_str(line).expect("对照数据不是 JSON")).collect()
}
