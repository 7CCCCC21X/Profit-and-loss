//! 账号的测试: 二分着找一个地址在 Predict 上的第一笔成交, 查到的存进缓存以后只读缓存; 一笔成交都没有的过一天再查;
//! 离线只读缓存; 没查成的过一会儿再查; 同时查的地址有上限; 查到一半出了毛病也不会一直显示"在查"。
//! 地址和成交时间都是虚构的。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use serde_json::{json, Value};

use super::site::*;
use super::support::*;
use crate::api::ApiError;
use crate::client::{Api, Query};
use crate::web::account::{first_trade, Accounts};
use crate::web::{SharedApi, ACCOUNT_FLOOR_MS, ACCOUNT_LAST_PAGE, ACCOUNT_LOOKUPS, ACCOUNT_NONE_TTL, ACCOUNT_RETRY, ACCOUNT_STEP_MS};

/// 应答里的那句说明(没有就是空的)。
fn error_of(answer: &Value) -> &str {
    answer["error"].as_str().unwrap_or_default()
}

/// 2025-03-14 10:17:23.456 UTC(毫秒)
const OPENED: i64 = 1_741_947_443_456;
const MINUTE: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;

/// 测试里的"现在"(毫秒): 看板的假钟(12 月 3 日中午)
fn now_ms() -> i64 {
    (MIDNIGHT + 12 * 3600) * 1000
}

/// 从 first 起每隔 every 毫秒一笔成交, 一直到 until(不含)。
fn every(first: i64, step: i64, until: i64) -> Vec<i64> {
    (0..).map(|n| first + n * step).take_while(|at| *at < until).collect()
}

/// 只问成交的请求有几次(找第一笔成交只用这一个接口)。
fn asked(api: &FakeApi) -> usize {
    api.count("/orders/matches")
}

#[test]
fn the_first_trade_is_found_to_the_millisecond_with_a_few_small_requests() {
    // 一年多来每 37 分钟一笔
    let api = FakeApi::new().trades(ME, &every(OPENED, 37 * MINUTE, now_ms()));
    assert_eq!(first_trade(&api, ME, now_ms()).unwrap(), Some(OPENED));
    let calls = api.calls();
    assert!(calls.len() <= 22, "问了 {} 次", calls.len());
    for (path, params) in &calls {
        // 每次都只按地址问; 除了最后要来一小段的那一次, 都只要一笔
        assert_eq!(path, "/orders/matches");
        let get = |key: &str| params.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str());
        assert_eq!(get("signerAddress"), Some(ME));
        assert_eq!(get("categoryId"), None);
        assert!(matches!(get("first"), Some("1")) || get("executedAfter").is_some(), "{params:?}");
    }
    let last = &calls.last().unwrap().1;
    assert!(last.iter().any(|(name, value)| name == "first" && *value == ACCOUNT_LAST_PAGE.to_string()));
}

#[test]
fn an_address_with_one_trade_or_none_at_all() {
    let lonely = FakeApi::new().trades(ME, &[OPENED]);
    assert_eq!(first_trade(&lonely, ME, now_ms()).unwrap(), Some(OPENED));
    let idle = FakeApi::new();
    assert_eq!(first_trade(&idle, ME, now_ms()).unwrap(), None);
    assert_eq!(asked(&idle), 1); // 现在以前一笔都没有, 不用再找
    // 大小写不同的地址是同一个
    let mixed = FakeApi::new().trades(ME, &[OPENED, OPENED + DAY_MS]);
    assert_eq!(first_trade(&mixed, &recased(ME), now_ms()).unwrap(), Some(OPENED));
}

#[test]
fn trades_from_before_2024_are_still_found() {
    // 2023-06-01 起, 每天一笔
    let early = 1_685_577_600_123;
    let api = FakeApi::new().trades(ME, &every(early, DAY_MS, now_ms()));
    assert_eq!(first_trade(&api, ME, now_ms()).unwrap(), Some(early));
    // 正好在假定的那一刻成交的也算
    let edge = FakeApi::new().trades(ME, &[ACCOUNT_FLOOR_MS, ACCOUNT_FLOOR_MS + DAY_MS]);
    assert_eq!(first_trade(&edge, ME, now_ms()).unwrap(), Some(ACCOUNT_FLOOR_MS));
}

#[test]
fn a_busy_first_hour_is_still_pinned_within_the_hour() {
    // 头一个小时里每秒一笔(最后那一段一次要不全), 以后每天一笔
    let mut times = every(OPENED, 1000, OPENED + 3_600_000);
    times.extend(every(OPENED + DAY_MS, DAY_MS, now_ms()));
    let api = FakeApi::new().trades(ME, &times);
    let found = first_trade(&api, ME, now_ms()).unwrap().unwrap();
    assert!(found >= OPENED && found - OPENED < ACCOUNT_STEP_MS, "差了 {} 毫秒", found - OPENED);
    assert!(times.contains(&found)); // 报的是真有的一笔成交
}

#[test]
fn a_failed_request_is_an_error() {
    let api = FakeApi::new().trades(ME, &[OPENED]).failing(ME.to_lowercase(), 500);
    assert_eq!(first_trade(&api, ME, now_ms()).unwrap_err().status, 500);
}

/// 账号查询, 和它用的看板缓存、假钟、假接口。
struct Desk {
    bench: Bench,
    api: Arc<Remote>,
    accounts: Accounts,
}

impl Desk {
    fn new(name: &str, api: FakeApi) -> Desk {
        let bench = Bench::new(name);
        let api = Arc::new(Remote(RwLock::new(api)));
        let accounts = Accounts::new(bench.engine(), Some(api.clone() as SharedApi));
        Desk { bench, api, accounts }
    }

    fn lookup(&self, address: &str) -> Value {
        self.accounts.lookup(address).unwrap()
    }

    fn asked(&self) -> usize {
        asked(&self.api.0.read().unwrap())
    }
}

#[test]
fn a_found_first_trade_is_kept_and_read_back_from_the_cache() {
    let desk = Desk::new("account-kept", FakeApi::new().trades(ME, &every(OPENED, 7 * DAY_MS, now_ms())));
    let checked = desk.bench.clock.get() as i64;
    let first = desk.lookup(&recased(ME));
    assert_eq!(first, json!({"address": ME, "state": "done", "firstTrade": OPENED / 1000, "checked": checked}));
    let asked = desk.asked();
    assert!(asked > 3);
    assert_eq!(desk.bench.cache.get_first_trade(ME).unwrap(), Some((Some(OPENED), checked)));
    // 再问只读缓存, 过多久都一样(第一笔成交不会再变)
    desk.bench.clock.advance(400.0 * 86400.0);
    assert_eq!(desk.lookup(ME), first);
    assert_eq!(desk.asked(), asked);
    // 离线的看板也读得到缓存里的
    let offline = Accounts::new(desk.bench.engine(), None);
    assert_eq!(offline.lookup(ME).unwrap(), first);
    assert_eq!(offline.lookup(OTHER).unwrap(), json!({"address": OTHER, "state": "offline"}));
}

#[test]
fn an_address_without_trades_is_asked_again_a_day_later() {
    let desk = Desk::new("account-none", FakeApi::new());
    let checked = desk.bench.clock.get() as i64;
    assert_eq!(desk.lookup(ME), json!({"address": ME, "state": "none", "checked": checked}));
    assert_eq!(desk.asked(), 1);
    desk.bench.clock.advance(ACCOUNT_NONE_TTL as f64 - 10.0);
    assert_eq!(desk.lookup(ME)["state"], "none");
    assert_eq!(desk.asked(), 1);
    // 一天以后再问: 它开始交易了
    desk.bench.clock.advance(20.0);
    desk.api.0.write().unwrap().trades.insert(ME.to_lowercase(), vec![OPENED]);
    assert_eq!(pick(&desk.lookup(ME), &["state", "firstTrade"]), json!(["done", OPENED / 1000]));
    // 离线时, 查过没有的照样答"没有", 过了一天也不说"不知道"
    let empty = Desk::new("account-none-offline", FakeApi::new());
    empty.lookup(OTHER);
    empty.bench.clock.advance(3.0 * 86400.0);
    assert_eq!(Accounts::new(empty.bench.engine(), None).lookup(OTHER).unwrap()["state"], "none");
}

#[test]
fn a_failed_lookup_waits_a_minute_before_asking_again() {
    let desk = Desk::new("account-failed", FakeApi::new().trades(ME, &[OPENED]).failing(ME.to_lowercase(), 503));
    let failed = desk.lookup(ME);
    assert_eq!(pick(&failed, &["state", "retry"]), json!(["failed", ACCOUNT_RETRY]));
    assert!(failed["error"].as_str().unwrap().starts_with("接口错误"));
    let asked = desk.asked();
    // 一分钟以内再问: 不去接口, 说还要等多久
    desk.bench.clock.advance(20.0);
    let again = desk.lookup(ME);
    assert_eq!(pick(&again, &["state", "retry", "error"]), json!(["failed", ACCOUNT_RETRY - 20.0, failed["error"]]));
    assert_eq!(desk.asked(), asked);
    assert_eq!(desk.bench.cache.get_first_trade(ME).unwrap(), None); // 没查成的不存
    // 过了一分钟、接口也好了: 查到
    desk.bench.clock.advance(ACCOUNT_RETRY);
    desk.api.0.write().unwrap().fail.clear();
    assert_eq!(desk.lookup(ME)["state"], "done");
}

#[test]
fn a_crash_while_looking_up_does_not_leave_the_address_stuck() {
    let bench = Bench::new("account-crash");
    let fake: SharedApi = Arc::new(FakeApi::new().trades(ME, &[OPENED]));
    let wire = Tripwire::new(fake);
    let accounts = Accounts::new(bench.engine(), Some(wire.clone() as SharedApi));
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| accounts.lookup(ME)));
    assert!(crashed.is_err());
    wire.disarm();
    assert_eq!(accounts.lookup(ME).unwrap()["state"], "done"); // 不是 pending
}

/// 每个请求都停在门口, 等测试放行: 用来让几个查询同时"正在查"。
struct Held {
    api: FakeApi,
    open: Mutex<bool>,
    opened: Condvar,
    waiting: AtomicUsize,
}

impl Api for Held {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
        drop(open);
        self.api.get(path, query)
    }
}

#[test]
fn only_a_couple_of_addresses_are_looked_up_at_once() {
    assert_eq!(ACCOUNT_LOOKUPS, 2);
    let bench = Bench::new("account-busy");
    let api = FakeApi::new().trades(ME, &[OPENED]).trades(ME2, &[OPENED + DAY_MS]).trades(OTHER, &[OPENED + 2 * DAY_MS]);
    let held = Arc::new(Held { api, open: Mutex::new(false), opened: Condvar::new(), waiting: AtomicUsize::new(0) });
    let accounts = Arc::new(Accounts::new(bench.engine(), Some(held.clone() as SharedApi)));
    let threads: Vec<_> = [ME, ME2]
        .into_iter()
        .map(|address| {
            let accounts = accounts.clone();
            std::thread::spawn(move || accounts.lookup(address).unwrap())
        })
        .collect();
    wait_until("两个地址都在查", || held.waiting.load(Ordering::SeqCst) >= 2);
    // 同一个地址别的请求正在查: 过一会儿再来; 别的地址: 已经有两个在查了, 也过一会儿再来
    assert_eq!(accounts.lookup(ME).unwrap(), json!({"address": ME, "state": "pending"}));
    assert_eq!(accounts.lookup(OTHER).unwrap(), json!({"address": OTHER, "state": "busy"}));
    *held.open.lock().unwrap() = true;
    held.opened.notify_all();
    let answers: Vec<Value> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
    assert_eq!(answers.iter().map(|answer| answer["firstTrade"].clone()).collect::<Vec<_>>(), [json!(OPENED / 1000), json!((OPENED + DAY_MS) / 1000)]);
    assert_eq!(pick(&accounts.lookup(OTHER).unwrap(), &["state", "firstTrade"]), json!(["done", (OPENED + 2 * DAY_MS) / 1000]));
}

#[test]
fn the_account_endpoint_checks_the_address() {
    let board = Board::online("account-http", FakeApi::new().trades(ME, &[OPENED, OPENED + DAY_MS]));
    let answer = board.get_json(&format!("/api/account?address={}", recased(ME)));
    assert_eq!(pick(&answer, &["address", "state", "firstTrade"]), json!([ME, "done", OPENED / 1000]));
    for path in ["/api/account", "/api/account?address=0x123", &format!("/api/account?address={ME},{ME2}"), &format!("/api/account?address={ME}%0A")] {
        assert!(error_of(&board.ask("GET", path).expect(400)).contains("地址"), "{path}");
    }
    let offline = Board::offline("account-http-offline");
    assert_eq!(offline.get_json(&format!("/api/account?address={ME}")), json!({"address": ME, "state": "offline"}));
}
