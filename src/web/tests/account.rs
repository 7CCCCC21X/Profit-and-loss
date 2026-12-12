//! 账号的测试: 二分着找一个地址在 Predict 上的第一笔成交(刚开始就成交得很密也找到真正的第一笔), 查到的存进缓存
//! 以后只读缓存; 以前的版本存的(可能晚了不到一小时)核实一次; 一笔成交都没有的过一天再查; 离线只读缓存;
//! 没查成的过一会儿再查(从失败的时候算起); 同时查的地址有上限; 查到一半出了毛病也不会一直显示"在查"。
//! 地址和成交时间都是虚构的。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use serde_json::{json, Value};

use super::site::*;
use super::support::*;
use crate::api::ApiError;
use crate::cache::FirstTrade;
use crate::client::{Api, Query};
use crate::clock::{resolve_zone, shift_date};
use crate::web::account::{active_days_between, first_trade, recheck_first_trade, Accounts};
use crate::web::{SharedApi, ACCOUNT_FLOOR_MS, ACCOUNT_LAST_PAGE, ACCOUNT_LOOKUPS, ACCOUNT_NONE_TTL, ACCOUNT_RETRY, ACCOUNT_TODAY_TTL};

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
    // 从 1970 年找起的时候, 最后要一段成交时不带下限(不传负数; 假接口收到负数会直接报错)
    let ancient = FakeApi::new().trades(ME, &[0, 5, 3_600_000, ACCOUNT_FLOOR_MS + DAY_MS]);
    assert_eq!(first_trade(&ancient, ME, now_ms()).unwrap(), Some(0));
}

/// 成交密的地址: 头一段时间里每 `gap` 毫秒一笔(一共 `count` 笔), 以后每天一笔。
fn busy_start(gap: i64, count: i64) -> Vec<i64> {
    let mut times: Vec<i64> = (0..count).map(|n| OPENED + n * gap).collect();
    times.extend(every(OPENED + DAY_MS, DAY_MS, now_ms()));
    times
}

#[test]
fn a_busy_start_still_gives_the_very_first_trade() {
    // 头一个小时每秒一笔、头一分钟每 0.1 秒一笔、头一秒每 10 毫秒一笔、同一毫秒里 80 笔: 最早那一段一页都装不下,
    // 接着往前细分, 报的还是真正的第一笔
    for (gap, count) in [(1000, 3600), (100, 600), (10, 100), (0, 80)] {
        let api = FakeApi::new().trades(ME, &busy_start(gap, count));
        assert_eq!(first_trade(&api, ME, now_ms()).unwrap(), Some(OPENED), "每 {gap} 毫秒一笔");
        assert!(asked(&api) <= 50, "每 {gap} 毫秒一笔: 问了 {} 次", asked(&api));
    }
    // 不密的地址: 跟以前一样, 最后只要一页
    let calm = FakeApi::new().trades(ME, &busy_start(60_000, 30));
    assert_eq!(first_trade(&calm, ME, now_ms()).unwrap(), Some(OPENED));
    let pages = calm.calls().iter().filter(|(_, params)| params.iter().any(|(name, value)| name == "first" && *value != "1")).count();
    assert_eq!(pages, 1);
}

#[test]
fn an_old_rough_answer_is_checked_again() {
    // 以前的版本: 最后那一小时一页装不下就停了, 报的是这一页里最旧的(比真正的第一笔晚, 差不到一小时)
    let times = busy_start(1000, 3600);
    let rough = OPENED + 3_000_000;
    let api = FakeApi::new().trades(ME, &times);
    assert_eq!(recheck_first_trade(&api, ME, rough).unwrap(), OPENED);
    // 本来就是准的: 一页就核实完
    let calm = FakeApi::new().trades(ME, &busy_start(60_000, 30));
    assert_eq!(recheck_first_trade(&calm, ME, OPENED).unwrap(), OPENED);
    assert_eq!(asked(&calm), 1);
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
    assert_eq!(desk.bench.cache.get_first_trade(ME).unwrap(), Some(FirstTrade { first: Some(OPENED), checked, exact: true }));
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
fn a_first_trade_saved_by_an_older_version_is_checked_once() {
    let times = busy_start(1000, 3600);
    let desk = Desk::new("account-rough", FakeApi::new().trades(ME, &times).trades(OTHER, &[OPENED, OPENED + DAY_MS]));
    let saved = desk.bench.clock.get() - 30.0 * 86400.0;
    desk.bench.cache.save_old_first_trade(ME, OPENED + 3_000_000, saved);
    desk.bench.cache.save_old_first_trade(OTHER, OPENED, saved);
    let rough = json!({"address": ME, "state": "done", "firstTrade": (OPENED + 3_000_000) / 1000, "checked": saved as i64, "rough": true});
    // 离线: 只能先答旧的, 标着还没核实
    let offline = Accounts::new(desk.bench.engine(), None);
    assert_eq!(offline.lookup(ME).unwrap(), rough);
    // 接口出错: 也先答旧的; 一分钟以内再问不去接口
    desk.api.0.write().unwrap().fail.insert(ME.to_lowercase(), 503);
    assert_eq!(desk.lookup(ME), rough);
    let asked = desk.asked();
    desk.bench.clock.advance(10.0);
    assert_eq!(desk.lookup(ME), rough);
    assert_eq!(desk.asked(), asked);
    // 接口好了、过了一分钟: 核实, 改成真正的第一笔, 以后只读缓存
    desk.api.0.write().unwrap().fail.clear();
    desk.bench.clock.advance(ACCOUNT_RETRY);
    let now = desk.bench.clock.get() as i64;
    let fixed = json!({"address": ME, "state": "done", "firstTrade": OPENED / 1000, "checked": now});
    assert_eq!(desk.lookup(ME), fixed);
    assert_eq!(desk.bench.cache.get_first_trade(ME).unwrap(), Some(FirstTrade { first: Some(OPENED), checked: now, exact: true }));
    let asked = desk.asked();
    assert_eq!(desk.lookup(ME), fixed);
    assert_eq!(desk.asked(), asked);
    // 本来就是准的旧结果: 一个请求核实完, 日期不变
    assert_eq!(desk.lookup(OTHER), json!({"address": OTHER, "state": "done", "firstTrade": OPENED / 1000, "checked": now}));
    assert_eq!(desk.asked(), asked + 1);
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

/// 每个请求都要花 `seconds` 秒(拨看板的假钟), 然后照假接口回答。
struct Slow {
    api: FakeApi,
    clock: FakeClock,
    seconds: f64,
}

impl Api for Slow {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        self.clock.advance(self.seconds);
        self.api.get(path, query)
    }
}

#[test]
fn the_minute_to_wait_starts_when_the_lookup_failed() {
    let bench = Bench::new("account-slow");
    let slow = Slow { api: FakeApi::new().trades(ME, &[OPENED]).failing(ME.to_lowercase(), 504), clock: bench.clock.clone(), seconds: 25.0 };
    let accounts = Accounts::new(bench.engine(), Some(Arc::new(slow) as SharedApi));
    assert_eq!(pick(&accounts.lookup(ME).unwrap(), &["state", "retry"]), json!(["failed", ACCOUNT_RETRY]));
    // 查了 25 秒才失败: 失败以后还要等满一分钟, 不是只剩 35 秒
    assert_eq!(pick(&accounts.lookup(ME).unwrap(), &["state", "retry"]), json!(["failed", ACCOUNT_RETRY]));
    bench.clock.advance(ACCOUNT_RETRY - 1.0);
    assert_eq!(pick(&accounts.lookup(ME).unwrap(), &["state", "retry"]), json!(["failed", 1.0]));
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

#[test]
fn active_days_scans_sparse_and_busy_accounts_across_timezones() {
    let zone = resolve_zone("Asia/Shanghai").unwrap();
    let today = day(); // 2026-12-03
    let from = shift_date(today, -29).unwrap(); // 2026-11-04
    let ms = |back_days: i64, offset_ms: i64| (MIDNIGHT - back_days * 86400) * 1000 + offset_ms;

    // 稀疏地址(30 天内只成交 5 笔, 落在 3 天): 一个请求直接查完
    let sparse = FakeApi::new().trades(
        ME,
        &[
            ms(0, 3_600_000),  // 12-03 01:00
            ms(0, 7_200_000),  // 12-03 02:00
            ms(5, 1_000_000),  // 11-28
            ms(20, 5_000_000), // 11-13
            ms(29, 0),         // 11-04 00:00:00.000 (窗口起点边界)
        ],
    );
    let got = active_days_between(&sparse, ME, &zone, from, today, today, now_ms()).unwrap();
    let active: Vec<String> = got.iter().filter(|(_, ok)| *ok).map(|(d, _)| d.to_string()).collect();
    assert_eq!(got.len(), 30);
    assert_eq!(active, vec!["2026-11-04", "2026-11-13", "2026-11-28", "2026-12-03"]);
    assert_eq!(asked(&sparse), 1);

    // 高频机器人(10 个交易日每天 80 笔, 共 800 笔): 命中单日满页后切到 first=1 按天跳过, 请求数 <= 12
    let mut busy_times = Vec::new();
    for back in [0, 1, 2, 4, 7, 10, 15, 20, 25, 28] {
        for n in 0..80 {
            busy_times.push(ms(back, 60_000 + n * 1000));
        }
    }
    let busy = FakeApi::new().trades(ME, &busy_times);
    let got = active_days_between(&busy, ME, &zone, from, today, today, now_ms()).unwrap();
    let active: Vec<String> = got.iter().filter(|(_, ok)| *ok).map(|(d, _)| d.to_string()).collect();
    assert_eq!(active.len(), 10);
    assert!(asked(&busy) <= 12, "高频地址问了 {} 次", asked(&busy));

    // 跨北京时间午夜边界: 12-02 23:59:59.999 (+08) 和 12-03 00:00:00.000 (+08) 分属两天
    let midnight_ms = MIDNIGHT * 1000;
    let edge = FakeApi::new().trades(ME, &[midnight_ms - 1, midnight_ms]);
    let got = active_days_between(&edge, ME, &zone, shift_date(today, -2).unwrap(), today, today, now_ms()).unwrap();
    let active: Vec<String> = got.iter().filter(|(_, ok)| *ok).map(|(d, _)| d.to_string()).collect();
    assert_eq!(active, vec!["2026-12-02", "2026-12-03"]);
}

#[test]
fn activity_caches_past_days_incrementally_and_respects_first_trade() {
    let ms = |back_days: i64, offset_ms: i64| (MIDNIGHT - back_days * 86400) * 1000 + offset_ms;
    // ME: 过去 90 天里分散在多天成交(含今天); OTHER: 今天没成交、过去有成交; ME2: 刚建号 5 天
    let me_trades = vec![ms(75, 1000), ms(45, 1000), ms(12, 1000), ms(2, 1000), ms(1, 1000), ms(0, 3_600_000)];
    let other_trades = vec![ms(10, 1000), ms(3, 1000)];
    let new_trades = vec![ms(5, 1000), ms(2, 1000), ms(0, 3_600_000)];
    let desk = Desk::new(
        "activity-cache",
        FakeApi::new().trades(ME, &me_trades).trades(OTHER, &other_trades).trades(ME2, &new_trades),
    );

    // 首次查近 30 天: 拿到 4 个活跃日, 再查直接读缓存(0 次新请求)
    let first = desk.accounts.activity(ME, 30).unwrap();
    assert_eq!(first["state"], "done");
    assert_eq!(first["covered"], 30);
    assert_eq!(first["dates"], json!(["2026-11-21", "2026-12-01", "2026-12-02", "2026-12-03"]));
    let asked_30 = desk.asked();
    assert_eq!(asked_30, 1);
    assert_eq!(desk.accounts.activity(ME, 30).unwrap()["dates"], first["dates"]);
    assert_eq!(desk.asked(), asked_30);

    // 展开查近 90 天: 只补查更早的 60 天, 不重复问已缓存的 30 天
    let expanded = desk.accounts.activity(ME, 90).unwrap();
    assert_eq!(expanded["state"], "done");
    assert_eq!(expanded["covered"], 90);
    assert_eq!(expanded["dates"].as_array().unwrap().len(), 6);
    assert_eq!(desk.asked(), asked_30 + 1);

    // 今天没成交的地址: TTL 内读缓存, 过 TTL 后只用 1 次请求刷新今天
    let idle = desk.accounts.activity(OTHER, 30).unwrap();
    assert_eq!(idle["dates"], json!(["2026-11-23", "2026-11-30"]));
    let before_ttl = desk.asked();
    desk.bench.clock.advance((ACCOUNT_TODAY_TTL - 5) as f64);
    assert_eq!(desk.accounts.activity(OTHER, 30).unwrap()["dates"], idle["dates"]);
    assert_eq!(desk.asked(), before_ttl);
    desk.bench.clock.advance(10.0);
    // 今天新增了一笔成交
    desk.api.0.write().unwrap().trades.get_mut(&OTHER.to_lowercase()).unwrap().push(ms(0, 7_200_000));
    let refreshed = desk.accounts.activity(OTHER, 30).unwrap();
    assert_eq!(refreshed["dates"], json!(["2026-11-23", "2026-11-30", "2026-12-03"]));
    assert_eq!(desk.asked(), before_ttl + 1);

    // 已知精确首次交易在 5 天前的年轻账号: allTime = true, 有效区间 6 天, 离线只读缓存
    desk.lookup(ME2);
    let before_new = desk.asked();
    let young = desk.accounts.activity(ME2, 30).unwrap();
    assert_eq!(young["state"], "done");
    assert_eq!(young["allTime"], true);
    assert_eq!(young["since"], "2026-11-28");
    assert_eq!(young["covered"], 6);
    assert_eq!(young["dates"], json!(["2026-11-28", "2026-12-01", "2026-12-03"]));
    assert_eq!(desk.asked(), before_new + 1);

    // 推进到次日: 只查新的一天(1 次请求), 历史日子全命中缓存
    desk.bench.clock.advance(86400.0);
    let before_next_day = desk.asked();
    let next_day = desk.accounts.activity(ME, 30).unwrap();
    assert_eq!(next_day["until"], "2026-12-04");
    assert_eq!(desk.asked(), before_next_day + 1);

    // 离线读缓存: 已核对的 ME2 保留缓存日期, 没查过的地址返回 offline + covered=0
    let offline = Accounts::new(desk.bench.engine(), None);
    let off_young = offline.activity(ME2, 30).unwrap();
    assert_eq!(off_young["state"], "offline");
    assert_eq!(off_young["dates"], json!(["2026-11-28", "2026-12-01", "2026-12-03"]));
    let off_unknown = offline.activity("0x9999999999999999999999999999999999999999", 30).unwrap();
    assert_eq!(pick(&off_unknown, &["state", "covered"]), json!(["offline", 0]));
}

/// 前 `allow` 次请求放行, 之后返回 503(可切换开关恢复): 测试中途失败保留部分进度与冷却。
struct Flaky {
    api: FakeApi,
    allow: AtomicUsize,
    calls: AtomicUsize,
    fail: Mutex<bool>,
}

impl Api for Flaky {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if *self.fail.lock().unwrap() && n >= self.allow.load(Ordering::SeqCst) {
            return Err(ApiError { status: 503, message: "临时故障".into(), reset: None });
        }
        self.api.get(path, query)
    }
}

#[test]
fn activity_saves_partial_progress_on_failure_and_respects_cooldown() {
    let bench = Bench::new("activity-partial");
    let ms = |back_days: i64, offset_ms: i64| (MIDNIGHT - back_days * 86400) * 1000 + offset_ms;
    // 连续 4 天每天 60 笔, 需要多次请求才能扫完
    let mut times = Vec::new();
    for back in 0..4 {
        for n in 0..60 {
            times.push(ms(back, 60_000 + n * 1000));
        }
    }
    let flaky = Arc::new(Flaky {
        api: FakeApi::new().trades(ME, &times),
        allow: AtomicUsize::new(2),
        calls: AtomicUsize::new(0),
        fail: Mutex::new(true),
    });
    let accounts = Accounts::new(bench.engine(), Some(flaky.clone() as SharedApi));
    let failed = accounts.activity(ME, 10).unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["retry"], json!(ACCOUNT_RETRY));
    // 前 2 次成功扫出的 12-03 和 12-02 已经落盘保存
    assert_eq!(failed["dates"], json!(["2026-12-02", "2026-12-03"]));
    assert_eq!(failed["covered"], 2);

    // 冷却期内不再发请求, 照样带上已核对的 2 天
    let calls = flaky.calls.load(Ordering::SeqCst);
    bench.clock.advance(20.0);
    let cooling = accounts.activity(ME, 10).unwrap();
    assert_eq!(cooling["state"], "failed");
    assert_eq!(cooling["dates"], json!(["2026-12-02", "2026-12-03"]));
    assert_eq!(flaky.calls.load(Ordering::SeqCst), calls);

    // 过冷却期恢复后, 补完剩余日子(不再重查 12-03、12-02)
    *flaky.fail.lock().unwrap() = false;
    bench.clock.advance(ACCOUNT_RETRY);
    let recovered = accounts.activity(ME, 10).unwrap();
    assert_eq!(recovered["state"], "done");
    assert_eq!(recovered["covered"], 10);
    assert_eq!(recovered["dates"], json!(["2026-11-30", "2026-12-01", "2026-12-02", "2026-12-03"]));
}

#[test]
fn the_activity_endpoint_returns_platform_and_multi_day_local_history() {
    let ms = |back_days: i64, offset_ms: i64| (MIDNIGHT - back_days * 86400) * 1000 + offset_ms;
    // Predict 全平台最近 30 天有 6 天活跃(含别的市场)
    let api = FakeApi::new().trades(
        ME,
        &[ms(20, 1000), ms(14, 1000), ms(8, 1000), ms(4, 1000), ms(2, 1000), ms(0, 3_600_000)],
    );
    let board = Board::online("activity-http", api);
    // 本地当前市场缓存了 5 天(11-29 ~ 12-03): ME 在其中 3 天有成交(今天、2 天前、4 天前), 另外 2 天是 OTHER 成交
    for back in 0..5 {
        let start = MIDNIGHT - back * 86400 + 3600;
        let buyer = if back == 0 || back == 2 || back == 4 { ME } else { OTHER };
        settle_events(&board.bench.cache, start, round_events(start, &Trade { buyer, ..Trade::default() }));
    }

    let answer = board.get_json(&format!("/api/activity?address={}", recased(ME)));
    assert_eq!(answer["address"], ME);
    assert_eq!(answer["days"], 30);
    assert_eq!(answer["platform"]["state"], "done");
    assert_eq!(answer["platform"]["covered"], 30);
    assert_eq!(
        answer["platform"]["dates"],
        json!(["2026-11-13", "2026-11-19", "2026-11-25", "2026-11-29", "2026-12-01", "2026-12-03"])
    );
    // 本地活跃天数涵盖全部 5 天缓存, 不是只算今天的 1 天
    assert_eq!(answer["local"]["covered"], 5);
    assert_eq!(answer["local"]["pending"], 0);
    assert_eq!(answer["local"]["from"], "2026-11-29");
    assert_eq!(answer["local"]["to"], "2026-12-03");
    assert_eq!(answer["local"]["dates"], json!(["2026-11-29", "2026-12-01", "2026-12-03"]));

    // 参数校验
    for bad in [
        "/api/activity",
        "/api/activity?address=0x123",
        &format!("/api/activity?address={ME}&days=0"),
        &format!("/api/activity?address={ME}&days=91"),
        &format!("/api/activity?address={ME}&days=abc"),
    ] {
        board.ask("GET", bad).expect(400);
    }

    // 离线模式下 platform 标 offline, 但 local 仍准确返回本地多天缓存
    let offline = Board::offline("activity-http-offline");
    for back in 0..4 {
        let start = MIDNIGHT - back * 86400 + 3600;
        let buyer = if back == 0 || back == 3 { ME } else { OTHER };
        settle_events(&offline.bench.cache, start, round_events(start, &Trade { buyer, ..Trade::default() }));
    }
    let off = offline.get_json(&format!("/api/activity?address={ME}"));
    assert_eq!(off["platform"]["state"], "offline");
    assert_eq!(off["local"]["covered"], 4);
    assert_eq!(off["local"]["dates"], json!(["2026-11-30", "2026-12-03"]));
}

#[test]
fn zero_trade_cached_account_is_not_all_time_and_contiguous_gap_honors_budget() {
    use std::time::{Duration, Instant};

    let bench = Bench::new("activity-zero-and-budget");
    let ms = |back_days: i64, offset_ms: i64| (MIDNIGHT - back_days * 86400) * 1000 + offset_ms;

    // 1) 从未成交地址走 24h 负缓存时, allTime 必须为 false, firstDate 为 null
    let mut times = Vec::new();
    for back in 0..6 {
        for n in 0..60 {
            times.push(ms(back, 60_000 + n * 1000));
        }
    }
    struct SlowGapApi {
        api: FakeApi,
        delay: Mutex<Duration>,
        calls: AtomicUsize,
    }
    impl Api for SlowGapApi {
        fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let wait = *self.delay.lock().unwrap();
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            self.api.get(path, query)
        }
    }
    let slow = Arc::new(SlowGapApi {
        api: FakeApi::new().trades(OTHER, &times),
        delay: Mutex::new(Duration::ZERO),
        calls: AtomicUsize::new(0),
    });
    let accounts = Accounts::new(bench.engine(), Some(slow.clone() as SharedApi));
    let _ = accounts.lookup(ME).unwrap();
    let zero = accounts.activity(ME, 30).unwrap();
    assert_eq!(zero["state"], "done");
    assert_eq!(zero["allTime"], false);
    assert_eq!(zero["firstDate"], Value::Null);
    assert_eq!(zero["covered"], 30);
    assert_eq!(zero["dates"], json!([]));

    // 2) 单个连续缺口里若多次翻页超过 2.5s 预算, 立即交回 pending 并保存已核实完的天数
    *slow.delay.lock().unwrap() = Duration::from_millis(750);
    slow.calls.store(0, Ordering::SeqCst);
    let started = Instant::now();
    let partial = accounts.activity(OTHER, 10).unwrap();
    let elapsed = started.elapsed();
    let covered = partial["covered"].as_u64().unwrap();
    assert_eq!(partial["state"], "pending");
    assert!((3..10).contains(&covered), "应保存部分连续天数而不是全部跑完: {partial}");
    assert!(slow.calls.load(Ordering::SeqCst) <= 5 && elapsed < Duration::from_secs(5), "calls/elapsed exceeded budget: {elapsed:?}");

    *slow.delay.lock().unwrap() = Duration::ZERO;
    let done = accounts.activity(OTHER, 10).unwrap();
    assert_eq!(done["state"], "done");
    assert_eq!(done["covered"], 10);
    assert_eq!(done["dates"].as_array().unwrap().len(), 6);
}
