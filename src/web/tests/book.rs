//! 订单簿的测试: 盘口怎么清洗和排序; 只在有页面看着的时候才去拉; 市场还没建出来、接口报错时页面看到什么;
//! 以及页面第一次来问时会把后台线程叫醒。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::support::*;
use crate::api::ApiError;
use crate::client::{Api, Query};
use crate::py::round_places;
use crate::web::orderbook::{book_levels, BookTracker};
use crate::web::{spawn, BOOK_LEVELS, BOOK_LINGER};

/// 每个测试的开场: 第一轮进行到第 100 秒, 这一轮的市场是 41 号, 它的盘口两边各有三档。
struct Desk {
    bench: Bench,
    api: Arc<Remote>,
    tracker: BookTracker,
}

impl Desk {
    fn new(name: &str) -> Desk {
        let bench = Bench::new(name);
        bench.clock.set((MIDNIGHT + 100) as f64);
        let mut fake = FakeApi::new().category(MIDNIGHT, vec![make_market(41, MIDNIGHT, None)]);
        let book = json!({
            "marketId": 41,
            "updateTimestampMs": (MIDNIGHT + 99) * 1000 + 500,
            "lastOrderSettled": null,
            "bids": [[0.48, 100], [0.5, 20.129], [0.49, 5]],
            "asks": [[0.55, 7], [0.52, 30], [0.53, 1]],
        });
        fake.books.insert(41, book);
        let api = Arc::new(Remote(RwLock::new(fake)));
        let tracker = BookTracker::new(bench.engine(), api.clone());
        Desk { bench, api, tracker }
    }

    /// 假接口收到的每一次请求: (路径, 参数)。
    fn calls(&self) -> Vec<(String, Vec<(String, String)>)> {
        self.api.0.read().unwrap().calls()
    }

    /// 路径以 prefix 开头的请求有几次。
    fn count(&self, prefix: &str) -> usize {
        self.api.0.read().unwrap().count(prefix)
    }

    /// 从现在起, 拉这个市场的盘口一律报错。
    fn fail(&self, market: i64, status: u16) {
        self.api.0.write().unwrap().fail.insert(market.to_string(), status);
    }

    /// 另起一个订单簿放到后台线程里跑(和看板启动时一样), 每 pause 秒轮一次。
    fn start(&self, pause: f64) -> Running {
        let mut tracker = BookTracker::new(self.bench.engine(), self.api.clone());
        tracker.pause = pause;
        let tracker = Arc::new(tracker);
        let thread = {
            let tracker = tracker.clone();
            spawn("predict-book", move || tracker.run()).unwrap()
        };
        Running { tracker, thread }
    }
}

/// 在后台线程里跑着的订单簿。测试结束时(哪怕是断言没过)让它停下。
struct Running {
    tracker: Arc<BookTracker>,
    thread: JoinHandle<()>,
}

impl Running {
    /// 线程有没有在 seconds 秒之内结束。
    fn ends_within(&self, seconds: f64) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds);
        while !self.thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.thread.is_finished()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.tracker.stop();
    }
}

/// 页面看到的出错原因(没有就是空的)。
fn reason(view: &Value) -> &str {
    view["error"].as_str().unwrap_or_default()
}

/// 页面拿到的盘口里买盘有几档。
fn bids(view: &Value) -> usize {
    view["book"]["bids"].as_array().map_or(0, Vec::len)
}

#[test]
fn levels_are_cleaned_and_put_best_first() {
    // JSON 里写不出 NaN: 换成它的字符串写法, 读出来一样是 NaN
    let raw = json!([
        [0.48, 100], ["0.5", "20.129"], [0.49, 5], [0, 5], [1, 5], [1.2, 5], [0.3, 0], [0.3, -4], ["x", 1], [0.4],
        null, "ab", [0.123456, 1e16], [0.2, "inf"], ["nan", 3], [0.123456, 7]
    ]);
    assert_eq!(book_levels(&raw, true), [[0.5, 20.13], [0.49, 5.0], [0.48, 100.0], [0.1235, 7.0]]);
    assert_eq!(book_levels(&raw, false), [[0.1235, 7.0], [0.48, 100.0], [0.49, 5.0], [0.5, 20.13]]);
    for junk in [json!(null), json!({}), json!("text"), json!(5)] {
        assert!(book_levels(&junk, true).is_empty(), "{junk}");
    }
    let many: Value = (1..400).map(|step| json!([round_places(0.001 * f64::from(step), 3), 1])).collect();
    assert_eq!(book_levels(&many, false).len(), BOOK_LEVELS);
    assert_eq!(book_levels(&many, true)[0], [0.399, 1.0]); // 太深的档位丢掉, 留下的是靠近盘口的
}

#[test]
fn book_of_the_running_round() {
    let desk = Desk::new("book-running");
    assert_eq!(desk.tracker.view(0, 0.0)["book"], Value::Null);
    desk.tracker.poll();
    assert!(desk.calls().is_empty()); // 没有页面在看: 不请求接口
    desk.tracker.touch(0);
    desk.tracker.poll();
    let view = desk.tracker.view(0, 0.0);
    assert_eq!(
        json!([view["enabled"], view["now"], view["ahead"], view["start"], view["end"], view["marketId"], view["error"]]),
        json!([true, (MIDNIGHT + 100) as f64, 0, MIDNIGHT, MIDNIGHT + 300, 41, null])
    );
    assert_eq!(json!([view["title"], view["outcomes"]]), json!(["BTC Up or Down", ["Up", "Down"]]));
    let expected = json!({
        "bids": [[0.5, 20.13], [0.49, 5.0], [0.48, 100.0]], // 买盘: 出价最高的在前
        "asks": [[0.52, 30.0], [0.53, 1.0], [0.55, 7.0]],   // 卖盘: 要价最低的在前
        "updatedAt": MIDNIGHT as f64 + 99.5,
        "fetchedAt": (MIDNIGHT + 100) as f64,
    });
    assert_eq!(view["book"], expected);
    desk.tracker.poll();
    desk.tracker.poll();
    assert_eq!(desk.count("/categories/"), 1); // 这一轮是哪个市场只查一次
    assert_eq!(desk.count("/markets/41/orderbook"), 3);
    desk.bench.clock.advance(BOOK_LINGER + 1.0); // 页面不看了: 停止轮询
    desk.tracker.poll();
    assert_eq!(desk.count("/markets/41/orderbook"), 3);
}

#[test]
fn next_round_and_markets_that_do_not_exist_yet() {
    let desk = Desk::new("book-next-round");
    desk.tracker.touch(1);
    desk.tracker.poll();
    let view = desk.tracker.view(1, 0.0);
    assert_eq!(
        json!([view["ahead"], view["start"], view["marketId"], view["book"], view["outcomes"]]),
        json!([1, MIDNIGHT + 300, null, null, []])
    );
    assert!(reason(&view).contains("还没有建出来"), "{view}");
    desk.tracker.poll();
    assert_eq!(desk.count("/categories/"), 1); // 刚查过还没有: 过几秒再查, 不是每秒都查
    assert_eq!(desk.tracker.view(0, 0.0)["error"], Value::Null); // 这一轮没人问, 也就没有它的事
    {
        let mut api = desk.api.0.write().unwrap();
        api.categories.insert(slug_of(MIDNIGHT + 300), json!({"markets": [make_market(42, MIDNIGHT + 300, None)]}));
        api.books.insert(42, json!({"bids": [[0.5, 10]], "asks": [], "updateTimestampMs": null}));
    }
    desk.bench.clock.advance(5.0);
    desk.tracker.poll();
    let view = desk.tracker.view(1, 0.0);
    assert_eq!(json!([view["marketId"], view["error"]]), json!([42, null]));
    assert_eq!(json!([view["book"]["bids"], view["book"]["asks"], view["book"]["updatedAt"]]), json!([[[0.5, 10.0]], [], null]));
    assert_eq!(desk.count("/markets/41/orderbook"), 0);
    desk.bench.clock.set((MIDNIGHT + 300 + 2) as f64); // 换轮: 刚才的"下一轮"成了"这一轮", 拉好的盘口接着用
    assert_eq!(desk.tracker.view(0, 0.0)["book"]["bids"], json!([[0.5, 10.0]]));
}

#[test]
fn old_rounds_are_dropped() {
    let desk = Desk::new("book-old-rounds");
    // 盘口、市场、出错原因这三张表是私有的: 从给页面的数据里看每一轮还留着什么(上一轮用 ahead = -1 问)
    let kept = |ahead: i64| {
        let view = desk.tracker.view(ahead, 0.0);
        json!([!view["book"].is_null(), view["marketId"], view["error"]])
    };
    desk.tracker.touch(0);
    desk.tracker.poll();
    assert_eq!(json!([kept(0), kept(1)]), json!([[true, 41, null], [false, null, null]]));
    desk.bench.clock.set((MIDNIGHT + 300 + 2) as f64);
    assert_eq!(kept(-1), json!([true, 41, null])); // 换轮以后还没轮询过: 上一轮的还在
    desk.tracker.touch(0);
    desk.tracker.poll(); // 新一轮的市场还没建出来
    assert_eq!(kept(-1), json!([false, null, null]));
    let view = desk.tracker.view(0, 0.0);
    assert_eq!(json!([view["book"], view["marketId"]]), json!([null, null]));
    assert!(reason(&view).contains("还没有建出来"), "{view}");
    assert_eq!(desk.count("/categories/"), 2); // 新一轮的市场查过了, 记着"还没有"
}

#[test]
fn errors_are_shown_next_to_the_last_good_book() {
    let desk = Desk::new("book-errors");
    desk.fail(41, 502);
    desk.tracker.touch(0);
    desk.tracker.poll();
    let began = Instant::now();
    let view = desk.tracker.view(0, 30.0); // 已经知道出错了: 不用等
    assert!(began.elapsed() < Duration::from_secs(5));
    assert_eq!(json!([view["book"], view["marketId"]]), json!([null, 41]));
    assert!(reason(&view).contains("boom"), "{view}");
    desk.api.0.write().unwrap().fail.clear();
    desk.tracker.poll();
    let view = desk.tracker.view(0, 0.0);
    assert_eq!(json!([view["error"], bids(&view)]), json!([null, 3]));
    desk.fail(41, 500); // 之后又出错: 留着上一份盘口, 同时把错误告诉页面
    desk.bench.clock.advance(1.0);
    desk.tracker.poll();
    let view = desk.tracker.view(0, 0.0);
    assert!(reason(&view).contains("boom"), "{view}");
    assert_eq!(json!([bids(&view), view["book"]["fetchedAt"]]), json!([3, (MIDNIGHT + 100) as f64]));
}

#[test]
fn market_lookup_errors_are_shown_too() {
    /// 查分类时好时坏的接口: 开关开着的时候查分类一律报错, 别的请求照常。
    struct Broken {
        api: Arc<Remote>,
        broken: AtomicBool,
    }

    impl Api for Broken {
        fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
            if path.starts_with("/categories/") && self.broken.load(Ordering::SeqCst) {
                return Err(ApiError { status: 500, message: "分类接口坏了".into(), reset: None });
            }
            self.api.get(path, query)
        }
    }

    let desk = Desk::new("book-lookup-errors");
    // 在假接口外面再包一层(可以让它一问就出错), 另起一个订单簿去用它
    let api = Arc::new(Broken { api: desk.api.clone(), broken: AtomicBool::new(true) });
    let tracker = BookTracker::new(desk.bench.engine(), api.clone());
    tracker.touch(0);
    tracker.poll();
    assert_eq!(tracker.view(0, 0.0)["error"], json!("分类接口坏了"));
    api.broken.store(false, Ordering::SeqCst);
    tracker.poll();
    assert_eq!(tracker.view(0, 0.0)["error"], Value::Null);
}

#[test]
fn first_request_wakes_the_thread_and_waits_for_the_first_book() {
    let desk = Desk::new("book-wakes");
    let running = desk.start(30.0); // 30 秒才轮一次: 很快就有盘口只可能是被叫醒的
    std::thread::sleep(Duration::from_millis(100));
    assert!(desk.calls().is_empty());
    let began = Instant::now();
    assert_eq!(running.tracker.view(0, 0.2)["book"], Value::Null); // 没人说要看: 等一小会儿就回话, 不会一直等
    assert!(began.elapsed() >= Duration::from_millis(150));
    running.tracker.touch(0);
    let view = running.tracker.view(0, 10.0);
    assert_eq!(view["book"]["asks"][0], json!([0.52, 30.0]));
    running.tracker.stop();
    assert!(running.ends_within(5.0));
}

#[test]
fn an_unexpected_crash_is_shown_and_the_thread_goes_on() {
    let desk = Desk::new("book-crash");
    let wire = Tripwire::new(desk.api.clone());
    let mut tracker = BookTracker::new(desk.bench.engine(), wire.clone());
    tracker.pause = 0.01;
    let tracker = Arc::new(tracker);
    let thread = {
        let tracker = tracker.clone();
        spawn("predict-book", move || tracker.run()).unwrap()
    };
    let running = Running { tracker, thread };
    running.tracker.touch(0);
    let view = running.tracker.view(0, 5.0);
    assert!(reason(&view).starts_with("订单簿出错") && reason(&view).contains("意料之外"), "{view}");
    // 毛病过去以后, 线程还在, 接着干
    wire.disarm();
    let recovered = || {
        let view = running.tracker.view(0, 0.0);
        bids(&view) == 3 && reason(&view).is_empty()
    };
    assert!(eventually(recovered), "{}", running.tracker.view(0, 0.0));
}
