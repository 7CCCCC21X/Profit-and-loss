//! 实时监控的测试: 正在进行的这一轮里, 观察的地址和聪明钱的持仓、资金流向、逐笔成交; 换轮时怎么交接;
//! 以及后台线程只在有页面看着的时候才去拉。

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::site::pick;
use super::support::*;
use crate::api::ApiError;
use crate::client::{Api, Query, Silence};
use crate::web::live::LiveTracker;
use crate::web::sync::UNREACHED_AFTER;
use crate::error::Error;
use crate::web::engine::Engine;
use crate::web::{spawn, Clock, LIVE_AHEAD, LIVE_BIG, LIVE_CATCH_FROM, LIVE_CATCH_UNTIL, LIVE_PATIENCE, LIVE_POLL, LIVE_RETRY, LIVE_REWIND, LIVE_SMART, LIVE_TAIL, LIVE_WATCH};

/// 第一轮的市场(还没结算)。
fn open_market() -> Value {
    make_market(1, MIDNIGHT, None)
}

/// 每个测试的开场: 第一轮进行到第 100 秒, 接口里这一轮还没有成交。
struct Desk {
    bench: Bench,
    api: Arc<Remote>,
    tracker: LiveTracker,
}

impl Desk {
    fn new(name: &str) -> Desk {
        let bench = Bench::new(name);
        bench.clock.set((MIDNIGHT + 100) as f64);
        let api = Arc::new(Remote(RwLock::new(FakeApi::new().round(MIDNIGHT, Vec::new()))));
        let tracker = LiveTracker::new(bench.engine(), api.clone(), rate());
        Desk { bench, api, tracker }
    }

    /// 第一轮又成交了这几笔(按时间先后给)。
    fn push(&self, events: Vec<Value>) {
        let api = self.api.0.read().unwrap();
        let mut rounds = api.rounds.lock().unwrap();
        rounds.entry(slug_of(MIDNIGHT)).or_default().splice(0..0, events.into_iter().rev()); // 接口是新的在前
    }

    /// 接口里某一轮的成交换成这些。
    fn set_round(&self, start: i64, events: Vec<Value>) {
        self.api.0.read().unwrap().set_round(start, events);
    }

    /// 给页面的数据: watch 是观察列表, smart 是聪明钱。
    fn view(&self, watch: &[&str], smart: &[Value]) -> Value {
        let watch: Vec<String> = watch.iter().map(|address| address.to_string()).collect();
        self.tracker.view(&watch, smart).unwrap()
    }

    /// 假接口收到的每一次请求: (路径, 参数), 按先后。
    fn calls(&self) -> Vec<(String, HashMap<String, String>)> {
        let calls = self.api.0.read().unwrap().calls();
        calls.into_iter().map(|(path, params)| (path, params.into_iter().collect())).collect()
    }

    /// 另一个监控(还没开始跑), 每 pause 秒轮一次。
    fn spare(&self, pause: f64) -> LiveTracker {
        let mut tracker = LiveTracker::new(self.bench.engine(), self.api.clone(), rate());
        tracker.pause = pause;
        tracker
    }
}

/// 在后台线程里跑着的监控。测试结束时(哪怕是断言没过)让它停下。
struct Running {
    tracker: Arc<LiveTracker>,
    thread: JoinHandle<()>,
}

impl Running {
    /// 放到后台线程里跑(和看板启动时一样)。
    fn start(tracker: LiveTracker) -> Running {
        let tracker = Arc::new(tracker);
        let thread = {
            let tracker = tracker.clone();
            spawn("predict-live", move || tracker.run()).unwrap()
        };
        Running { tracker, thread }
    }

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

/// 这一轮里某个地址的持仓。
fn position<'a>(info: &'a Value, address: &str) -> &'a Value {
    let listed = info["positions"].as_array().unwrap();
    listed.iter().find(|item| item["address"] == address).unwrap_or_else(|| panic!("没有列出 {address} 的持仓"))
}

/// 列表里每一项的这几个字段。
fn columns(items: &Value, names: &[&str]) -> Vec<Value> {
    items.as_array().unwrap().iter().map(|item| names.iter().map(|name| item[*name].clone()).collect()).collect()
}

#[test]
fn positions_flows_and_fills_of_the_running_round() {
    let desk = Desk::new("live-positions");
    desk.push(vec![
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10)), // 观察的地址买 Up
        taker_buy_from(open_market(), STRANGER, DOWN, "1500", "0.4", OTHER2, &iso(MIDNIGHT + 20)), // 路人的大单
        taker_buy_from(open_market(), ME2, DOWN, "10", "0.4", OTHER2, &iso(MIDNIGHT + 30)), // 路人的小单
    ]);
    desk.tracker.poll().unwrap();
    let view = desk.view(&[ME], &[json!({"address": OTHER2, "pnl": 5, "rounds": 3})]);
    assert_eq!(json!([view["enabled"], view["interval"], view["error"], view["prev"]]), json!([true, 300, null, null]));
    let info = &view["round"];
    assert_eq!(json!([info["start"], info["end"], info["primed"], info["win"]]), json!([MIDNIGHT, MIDNIGHT + 300, true, null]));
    assert_eq!(json!([info["events"], info["accounts"], info["startPrice"], info["endPrice"]]), json!([3, 5, 100000.5, null]));
    assert_eq!(info["outcomes"], json!(["Up", "Down"]));
    assert_eq!(info["price"], json!(0.6)); // 最近的成交是 Down @0.4, 折成 Up 的价格
    assert_eq!(info["priceAt"], json!((MIDNIGHT + 30) as f64)); // 页面会标出这个价格是多久以前的成交
    assert_eq!(info["path"], json!([[10, 0.5], [20, 0.6], [30, 0.6]]));
    assert_eq!(info["volume"], json!(usd("50") + usd("600") + usd("4")));
    assert_eq!(info["pre"], json!(0)); // 都是开盘以后成交的

    let listed: BTreeSet<&str> = info["positions"].as_array().unwrap().iter().filter_map(|item| item["address"].as_str()).collect();
    assert_eq!(listed, BTreeSet::from([ME, OTHER2])); // 只列观察的和聪明钱
    let mine = position(info, ME);
    assert_eq!(json!([mine["group"], mine["sharesA"], mine["sharesB"], mine["cash"]]), json!(["watch", usd("98"), 0, -usd("50")]));
    assert_eq!(
        json!([mine["buyA"], mine["buySharesA"], mine["fills"], mine["first"], mine["last"]]),
        json!([usd("50"), usd("100"), 1, 10, 10])
    );
    let smart = position(info, OTHER2);
    assert_eq!(json!([smart["group"], smart["sellB"], smart["fills"]]), json!(["smart", usd("604"), 2]));
    assert!(smart["sharesB"].as_i64().unwrap() < 0); // 它是卖出 Down 的一方

    assert_eq!(info["flow"]["watch"], json!([usd("50"), 0, 0, 0]));
    assert_eq!(info["flow"]["smart"], json!([0, 0, 0, usd("604")]));
    assert_eq!(info["flow"]["all"], json!([usd("50"), usd("604"), usd("50"), usd("604")]));
    assert_eq!(info["taker"], json!([usd("50"), usd("604"), 0, 0]));

    // 新的在前: 观察的、聪明钱的, 以及路人的大单
    assert_eq!(columns(&info["fills"], &["address", "group", "side", "buy", "usd", "maker"]), [
        json!([OTHER2, "smart", 1, false, usd("4"), true]),
        json!([OTHER2, "smart", 1, false, usd("600"), true]),
        json!([STRANGER, null, 1, true, usd("600"), false]),
        json!([ME, "watch", 0, true, usd("50"), false]),
    ]);
    let oldest = info["fills"].as_array().unwrap().last().unwrap();
    assert_eq!(oldest["t"], json!(10.0));
    assert_eq!(oldest["price"], json!(0.5));
    assert_eq!(oldest["shares"], json!(usd("100")));
    // 一共记了几笔(三笔成交各两腿, 路人的小单也算): 页面拿它当"看到第几笔了"
    assert_eq!(info["legs"], json!(6));
    assert_eq!(info["fills"][0]["seq"], json!(6));
}

/// 给聪明钱加了星: 它列在"观察"那一组(提醒按观察的来), 但还是聪明钱 —— 买卖、持仓、成交都照样算进聪明钱。
/// 以前加了星就只算观察的: 同一轮里给其中一个加个星, "聪明钱往哪边走"就变了。
#[test]
fn starred_smart_money_still_counts_as_smart_money() {
    let desk = Desk::new("live-starred");
    desk.push(vec![
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10)),
        taker_buy_from(open_market(), ME2, DOWN, "100", "0.4", OTHER2, &iso(MIDNIGHT + 20)),
    ]);
    desk.tracker.poll().unwrap();
    let smart = [json!({"address": ME, "pnl": 9, "rounds": 3}), json!({"address": ME2, "pnl": 5, "rounds": 3})];
    let before = desk.view(&[], &smart)["round"].clone();
    let after = desk.view(&[ME], &smart)["round"].clone(); // 给 ME 加了星(同一份数据, 也不能拿刚才算好的来用)
    assert_eq!(before["flow"]["smart"], json!([usd("50"), usd("40"), 0, 0]));
    assert_eq!(after["flow"]["smart"], before["flow"]["smart"], "聪明钱各买了多少, 不因为加了星就变");
    assert_eq!(json!([before["flow"]["watch"], after["flow"]["watch"]]), json!([[0, 0, 0, 0], [usd("50"), 0, 0, 0]]));
    let tags = |info: &Value, list: &str, address: &str| {
        let found = info[list].as_array().unwrap().iter().find(|item| item["address"] == address).unwrap().clone();
        json!([found["group"], found["smart"]])
    };
    for list in ["positions", "fills"] {
        assert_eq!(json!([tags(&before, list, ME), tags(&before, list, ME2)]), json!([["smart", true], ["smart", true]]), "{list}");
        assert_eq!(json!([tags(&after, list, ME), tags(&after, list, ME2)]), json!([["watch", true], ["smart", true]]), "{list}");
    }
    // 只在观察列表里的不是聪明钱
    let watched = desk.view(&[ME], &smart[1..])["round"].clone();
    assert_eq!(json!([tags(&watched, "positions", ME), watched["flow"]["smart"]]), json!([["watch", false], [0, usd("40"), 0, 0]]));
}

#[test]
fn selling_before_the_round_ends() {
    let desk = Desk::new("live-selling");
    desk.push(vec![
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10)), // 到手 98 份(手续费 2 份)
        // 第 50 秒把 40 份 Up 按 0.6 卖给 OTHER2 的买单: 吃单卖出, 手续费 0.02 × 0.4 × 40 = 0.32 USDT
        make_match_at(
            open_market(),
            leg(ME, "sell", UP, "40", "0.6", &d("0.32")),
            vec![free(OTHER2, "buy", UP, "40", "0.6")],
            &iso(MIDNIGHT + 50),
        ),
    ]);
    desk.tracker.poll().unwrap();
    let info = desk.view(&[ME, OTHER2], &[])["round"].clone();
    let mine = position(&info, ME);
    assert_eq!(
        json!([mine["sharesA"], mine["sharesB"], mine["buyA"], mine["sellA"], mine["fills"]]),
        json!([usd("58"), 0, usd("50"), usd("24"), 2])
    );
    assert_eq!(mine["cash"], json!(usd("24") - usd("0.32") - usd("50"))); // 页面上"若 Up 赢" = 现金流 + 手里的 Up 份额
    assert_eq!(json!([mine["first"], mine["last"]]), json!([10, 50]));
    let other = position(&info, OTHER2); // 挂单买入: 返佣是吃单手续费的 25%, 以 USDT 返
    assert_eq!(json!([other["sharesA"], other["buyA"], other["cash"]]), json!([usd("40"), usd("24"), usd("0.08") - usd("24")]));
    assert_eq!(info["taker"], json!([usd("50"), 0, usd("24"), 0])); // 主动买 Up 50, 主动卖 Up 24
    assert_eq!(info["flow"]["watch"], json!([usd("74"), 0, usd("24"), 0]));
    assert_eq!(info["volume"], json!(usd("74")));
    assert_eq!(json!([info["price"], info["path"]]), json!([0.6, [[10, 0.5], [50, 0.6]]]));
    assert_eq!(columns(&info["fills"], &["address", "buy", "maker", "usd"]), [
        json!([OTHER2, true, true, usd("24")]),
        json!([ME, false, false, usd("24")]),
        json!([ME, true, false, usd("50")]),
    ]);
}

#[test]
fn later_polls_only_ask_for_new_trades_and_never_double_count() {
    let desk = Desk::new("live-later-polls");
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    desk.tracker.poll().unwrap();
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "50", "0.6", &iso(MIDNIGHT + 40))]);
    desk.tracker.poll().unwrap(); // 假接口每次都把全部成交返回, 重复的应当被去掉
    desk.tracker.poll().unwrap();
    let requests: Vec<_> = desk.calls().into_iter().filter(|(path, _)| path == "/orders/matches").map(|(_, params)| params).collect();
    assert!(!requests[0].contains_key("executedAfter"));
    assert_eq!(requests[1]["executedAfter"], ((MIDNIGHT + 10) * 1000 - 2000).to_string());
    assert_eq!(requests[2]["executedAfter"], ((MIDNIGHT + 40) * 1000 - 2000).to_string());
    let info = desk.view(&[ME], &[])["round"].clone();
    assert_eq!(json!([info["events"], info["positions"][0]["fills"], info["positions"][0]["buyA"]]), json!([2, 2, usd("80")]));
    assert_eq!(info["fills"].as_array().unwrap().len(), 2);
}

#[test]
fn previous_round_is_kept_and_gets_its_result() {
    let desk = Desk::new("live-previous");
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    desk.tracker.poll().unwrap();
    desk.bench.clock.set((MIDNIGHT + 300 + 20) as f64); // 下一轮开始了
    desk.set_round(MIDNIGHT + 300, Vec::new());
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "10", "0.9", &iso(MIDNIGHT + 299))]); // 收盘前最后一笔, 上次没拉到
    desk.tracker.poll().unwrap();
    let view = desk.view(&[ME], &[]);
    assert_eq!(view["round"]["start"], json!(MIDNIGHT + 300));
    assert_eq!(view["round"]["positions"], json!([]));
    let previous = &view["prev"];
    assert_eq!(json!([previous["start"], previous["win"], previous["positions"][0]["fills"]]), json!([MIDNIGHT, null, 2]));
    // 上一轮不带走势; 逐笔只带观察的地址和大单的(页面拿来补报收盘前最后几秒的成交)
    assert_eq!(previous["path"], json!([]));
    assert_eq!(columns(&previous["fills"], &["seq", "t", "address", "group"]), [json!([3, 299.0, ME, "watch"]), json!([1, 10.0, ME, "watch"])]);

    settle(&desk.bench.cache, MIDNIGHT, &Trade { winner: Some("Down"), ..Trade::default() }); // 后台同步把上一轮结算进了缓存
    assert_eq!(desk.view(&[ME], &[])["prev"]["win"], json!(1));

    desk.bench.clock.set((MIDNIGHT + 900 + 5) as f64); // 隔了一轮才回来: 不把更早的那轮当成"上一轮"
    desk.set_round(MIDNIGHT + 900, Vec::new());
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[ME], &[])["prev"], Value::Null);
}

/// 收盘前最后几秒的成交要过几秒才出现在接口里, 那时候页面看的已经是下一轮了: 上一轮的逐笔也要给(观察的地址和大单的),
/// 页面才能补报。补齐以后过一阵子就不再给。
#[test]
fn the_last_trades_of_a_round_still_reach_the_page_after_it_ends() {
    let desk = Desk::new("live-tail");
    let smart = [json!({"address": OTHER2, "pnl": 5, "rounds": 3})];
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    desk.tracker.poll().unwrap();
    // 收盘前一秒的几笔, 换轮以后才拉到: 观察的地址买的; 聪明钱的一笔小单、一笔大单; 两个路人之间的小单
    desk.push(vec![
        taker_buy_at(open_market(), ME, DOWN, "40", "0.5", &iso(MIDNIGHT + 299)),
        taker_buy_from(open_market(), STRANGER, UP, "10", "0.5", OTHER2, &iso(MIDNIGHT + 299)),
        taker_buy_from(open_market(), STRANGER, UP, "2000", "0.5", OTHER2, &iso(MIDNIGHT + 299)),
        taker_buy_from(open_market(), STRANGER, UP, "20", "0.5", ME2, &iso(MIDNIGHT + 299)),
    ]);
    desk.set_round(MIDNIGHT + 300, Vec::new());
    desk.bench.clock.set((MIDNIGHT + 300 + 12) as f64);
    desk.tracker.poll().unwrap();
    let previous = desk.view(&[ME], &smart)["prev"].clone();
    let shown = columns(&previous["fills"], &["event", "t", "address", "group", "maker", "usd"]);
    assert_eq!(shown, [
        // 同一笔成交的两腿 event 一样: 页面按它去重, 一笔只报一次
        json!([4, 299.0, OTHER2, "smart", true, usd("1000")]),
        json!([4, 299.0, STRANGER, null, false, usd("1000")]),
        json!([2, 299.0, ME, "watch", false, usd("20")]),
        json!([1, 10.0, ME, "watch", false, usd("50")]),
    ]);
    // 页面在后台时可能一分钟才来问一次: 收盘后一分半以内都带着, 再往后不带(持仓、结果照样有)
    desk.bench.clock.set((MIDNIGHT + 300) as f64 + LIVE_TAIL);
    assert_eq!(desk.view(&[ME], &smart)["prev"]["fills"].as_array().unwrap().len(), 4);
    desk.bench.clock.advance(1.0);
    let later = desk.view(&[ME], &smart)["prev"].clone();
    assert_eq!((&later["fills"], &later["positions"][0]["address"]), (&Value::Null, &previous["positions"][0]["address"]));
}

/// 看板重启正好碰上换轮: 新起来的看板手上没有上一轮, 一直开着的页面就等不到它收盘前最后那几笔了。
/// 刚换轮不久的从头补拉一遍, 排在这一轮后面; 没拉到之前不给(给个空的, 页面会当成"谁都没参与")。
#[test]
fn a_board_restarted_around_a_round_change_still_brings_the_last_trades() {
    let desk = Desk::new("live-restart");
    let next = MIDNIGHT + 300;
    desk.push(vec![
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10)),
        taker_buy_at(open_market(), ME, DOWN, "40", "0.5", &iso(MIDNIGHT + 299)),
    ]);
    desk.set_round(next, vec![taker_buy_at(make_market(2, next, None), ME, UP, "10", "0.5", &iso(next + 1))]);
    let asked = || -> Vec<String> {
        let calls = desk.calls().into_iter().map(|(_, params)| params["categoryId"].clone()).collect();
        desk.api.0.read().unwrap().calls.lock().unwrap().clear();
        calls
    };
    desk.bench.clock.set((next + 2) as f64); // 上一轮最后几秒的还没出现在接口里: 先不急着拉
    desk.tracker.poll().unwrap();
    assert_eq!((asked(), &desk.view(&[ME], &[])["prev"]), (vec![slug_of(next)], &Value::Null));

    desk.bench.clock.set((next + LIVE_CATCH_FROM) as f64);
    desk.api.0.write().unwrap().fail.insert(slug_of(MIDNIGHT), 502); // 没拉成: 不耽误这一轮, 下一拍再拉
    assert!(desk.tracker.poll().is_err());
    let view = desk.view(&[ME], &[]);
    assert_eq!(json!([view["round"]["events"], view["prev"]]), json!([1, null]));
    desk.api.0.write().unwrap().fail.clear();
    asked();

    desk.tracker.poll().unwrap();
    assert_eq!(asked(), [slug_of(next), slug_of(MIDNIGHT)]);
    let previous = desk.view(&[ME], &[])["prev"].clone();
    assert_eq!(json!([previous["start"], previous["primed"], previous["legs"]]), json!([MIDNIGHT, true, 4]));
    assert_eq!(columns(&previous["fills"], &["seq", "t"]), [json!([3, 299.0]), json!([1, 10.0])]);
    desk.bench.clock.set((next + LIVE_CATCH_UNTIL) as f64); // 之后和平常一样: 只问最后几秒的(排在前面), 到点为止
    desk.tracker.poll().unwrap();
    assert_eq!(asked(), [slug_of(MIDNIGHT), slug_of(next)]);
    desk.tracker.poll().unwrap();
    assert_eq!(asked(), [slug_of(next)]);

    // 换轮早就过了才启动的: 只拉这一轮
    let late = desk.spare(1.0);
    desk.bench.clock.set(next as f64 + LIVE_REWIND);
    late.poll().unwrap();
    assert_eq!(asked(), [slug_of(next)]);
}

/// 观察的地址、聪明钱、别人的大单各留各的: 聪明钱再多, 也挤不掉观察的地址(以前两样合在一起只留 80 笔, 提醒就漏了)。
#[test]
fn smart_money_never_crowds_out_the_watched_addresses() {
    let desk = Desk::new("live-crowded");
    let smart = [json!({"address": OTHER2, "pnl": 5, "rounds": 3})];
    let mut events = vec![
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 1)),
        taker_buy_from(open_market(), STRANGER, UP, "1200", "0.5", ME2, &iso(MIDNIGHT + 2)),
    ];
    for second in 0..90 {
        events.push(taker_buy_from(open_market(), STRANGER, UP, &(second + 1).to_string(), "0.5", OTHER2, &iso(MIDNIGHT + 3 + second)));
    }
    desk.push(events);
    desk.tracker.poll().unwrap();
    let view = desk.view(&[ME], &smart);
    let count = |group: Value| view["round"]["fills"].as_array().unwrap().iter().filter(|fill| fill["group"] == group).count();
    assert_eq!((LIVE_WATCH, LIVE_SMART, LIVE_BIG), (80, 80, 40));
    assert_eq!((count(json!("watch")), count(json!("smart")), count(Value::Null)), (1, LIVE_SMART, 2));
    // 还是新的在前; 聪明钱留的是最新的那些
    let order: Vec<i64> = view["round"]["fills"].as_array().unwrap().iter().filter_map(|fill| fill["seq"].as_i64()).collect();
    assert!(order.windows(2).all(|pair| pair[0] > pair[1]), "{order:?}");
    let oldest_smart = view["round"]["fills"].as_array().unwrap().iter().rfind(|fill| fill["group"] == "smart").unwrap()["t"].clone();
    assert_eq!(oldest_smart, json!(13.0));
}

#[test]
fn settled_market_reports_the_winner() {
    let desk = Desk::new("live-settled");
    desk.push(vec![taker_buy_at(make_market(1, MIDNIGHT, Some("Up")), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    desk.tracker.poll().unwrap();
    let info = desk.view(&[ME], &[])["round"].clone();
    assert_eq!(json!([info["win"], info["endPrice"]]), json!([0, 100100.5]));
}

#[test]
fn the_newest_trade_says_whether_the_round_is_settled() {
    // 每笔成交都带着当时的市场快照: 以最新那一笔带的为准
    let desk = Desk::new("live-newest-settled");
    desk.push(vec![
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10)),
        taker_buy_at(make_market(1, MIDNIGHT, Some("Up")), ME, UP, "100", "0.5", &iso(MIDNIGHT + 20)),
    ]);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[ME], &[])["round"]["win"], json!(0));
    // 反过来: 旧的一笔带着"已结算", 最新的一笔带的还没有 —— 没结算
    let desk = Desk::new("live-newest-open");
    desk.push(vec![
        taker_buy_at(make_market(1, MIDNIGHT, Some("Up")), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10)),
        taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 20)),
    ]);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[ME], &[])["round"]["win"], Value::Null);
}

#[test]
fn tracker_only_polls_while_a_page_is_watching() {
    let desk = Desk::new("live-watching");
    let mut tracker = desk.spare(0.01);
    tracker.linger = 30.0;
    let running = Running::start(tracker);
    std::thread::sleep(Duration::from_millis(100));
    assert!(desk.calls().is_empty()); // 没有页面在看: 不请求接口
    running.tracker.touch();
    assert!(eventually(|| !desk.calls().is_empty()));
    running.tracker.stop();
    assert!(running.ends_within(5.0));
}

#[test]
fn api_errors_are_shown_not_raised() {
    let desk = Desk::new("live-errors");
    desk.api.0.write().unwrap().fail.insert(slug_of(MIDNIGHT), 502);
    let tracker = desk.spare(0.01);
    tracker.touch();
    let running = Running::start(tracker);
    // 出错原因记在私有的字段里: 从给页面的数据里看
    let error = || running.tracker.view(&[], &[]).unwrap()["error"].clone();
    eventually(|| !error().is_null());
    assert!(error().as_str().is_some_and(|reason| reason.contains("boom")), "{}", error());
}

/// 看板启动以后接口一次都没连上过: 一个请求还在重试, 实时监控就写出来了, 不用等它算失败; 连上了就不写了。
#[test]
fn a_restart_without_the_api_is_told_while_still_trying() {
    struct Cold(Mutex<Option<Silence>>);
    impl Api for Cold {
        fn get(&self, _path: &str, _query: &Query) -> Result<Value, ApiError> {
            unreachable!("这里不拉")
        }

        fn silent(&self) -> Option<Silence> {
            self.0.lock().unwrap().clone()
        }
    }
    let bench = Bench::new("live-cold");
    let api = Arc::new(Cold(Mutex::new(None)));
    let tracker = LiveTracker::new(bench.engine(), api.clone(), rate());
    let error = |silence: Option<Silence>| {
        *api.0.lock().unwrap() = silence;
        tracker.view(&[], &[]).unwrap()["error"].clone()
    };
    let silent = |lasted: f64, reason: Option<&str>, trades_only: bool| Some(Silence { lasted, reason: reason.map(str::to_string), trades_only });
    assert_eq!(error(silent(UNREACHED_AFTER - 1.0, None, false)), Value::Null, "刚启动先不说");
    assert_eq!(error(silent(UNREACHED_AFTER, None, false)), "还没连上 Predict 接口(一直没有回应)");
    assert_eq!(error(silent(UNREACHED_AFTER, Some("HTTP 500"), true)), "还没从 Predict 接口拉到过成交(HTTP 500)");
    assert_eq!(error(None), Value::Null);
}

#[test]
fn fills_say_who_was_on_the_other_side() {
    let desk = Desk::new("live-peers");
    desk.push(vec![
        // ME 一笔吃到两个人的卖单: 对手记被吃得最多的那一个, 另外说明一共几个
        make_match_at(
            open_market(),
            leg(ME, "buy", UP, "30", "0.5", &d("0.6")),
            vec![free(OTHER, "sell", UP, "10", "0.5"), free(OTHER2, "sell", UP, "20", "0.5")],
            &iso(MIDNIGHT + 10),
        ),
        taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", ME, &iso(MIDNIGHT + 20)), // ME 的挂单被路人吃掉
        make_match_at(open_market(), free(ME, "buy", UP, "5", "0.5"), vec![free(ME, "sell", UP, "5", "0.5")], &iso(MIDNIGHT + 30)), // 吃到自己的挂单
    ]);
    desk.tracker.poll().unwrap();
    let fills = desk.view(&[ME, OTHER], &[])["round"]["fills"].clone();
    assert_eq!(columns(&fills, &["t", "address", "maker", "peer", "peers"]), [
        json!([30.0, ME, true, ME, 1]),
        json!([30.0, ME, false, ME, 1]),
        json!([20.0, ME, true, STRANGER, 1]), // 挂单成交: 对手就是吃单的那个人
        json!([10.0, OTHER, true, ME, 1]),
        json!([10.0, ME, false, OTHER2, 2]),
    ]);
}

#[test]
fn next_round_is_loaded_shortly_before_it_starts() {
    let desk = Desk::new("live-ahead");
    let upcoming = MIDNIGHT + 300;
    let early = taker_buy_at(make_market(2, upcoming, None), ME, UP, "100", "0.5", &iso(upcoming - 15)); // 开盘前就有成交
    desk.set_round(upcoming, vec![early]);
    desk.tracker.poll().unwrap(); // 离收盘还远: 只拉这一轮
    assert_eq!(desk.calls().into_iter().map(|(_, params)| params["categoryId"].clone()).collect::<Vec<_>>(), [slug_of(MIDNIGHT)]);

    desk.bench.clock.set((upcoming - LIVE_AHEAD) as f64); // 快收盘了: 顺便把下一轮盘前的成交拉好
    desk.tracker.poll().unwrap();
    desk.tracker.poll().unwrap();
    let asked: Vec<_> = desk.calls().into_iter().map(|(_, params)| params).filter(|params| params["categoryId"] == slug_of(upcoming)).collect();
    assert_eq!(asked.len(), 2);
    assert!(!asked[0].contains_key("executedAfter"));
    assert_eq!(asked[1]["executedAfter"], ((upcoming - 15) * 1000 - 2000).to_string());
    assert_eq!(desk.view(&[ME], &[])["round"]["start"], json!(MIDNIGHT)); // 页面上还是这一轮

    desk.bench.clock.set((upcoming + 1) as f64); // 换轮: 预先拉好的直接接上, 不用从头拉
    desk.api.0.read().unwrap().calls.lock().unwrap().clear();
    desk.tracker.poll().unwrap();
    let view = desk.view(&[ME], &[]);
    assert_eq!(json!([view["round"]["start"], view["round"]["primed"], view["round"]["events"]]), json!([upcoming, true, 1]));
    assert_eq!(view["round"]["positions"][0]["first"], json!(-15));
    // 这一轮唯一的一笔是开盘前 15 秒成交的: 成交额全是开盘前的
    assert_eq!(json!([view["round"]["volume"], view["round"]["pre"]]), json!([usd("50"), usd("50")]));
    assert_eq!(view["prev"]["start"], json!(MIDNIGHT));
    let incremental = [("categoryId".to_string(), slug_of(upcoming)), ("executedAfter".to_string(), ((upcoming - 15) * 1000 - 2000).to_string())];
    assert_eq!(desk.calls(), [("/orders/matches".to_string(), HashMap::from(incremental))]);
    // "预先拉着的下一轮"是私有的, 看不到它清空了没有: 它是整个交给"这一轮"的(所以上面只有一次增量请求), 不会另外留着一份
}

#[test]
fn a_failed_look_ahead_does_not_disturb_the_running_round() {
    let desk = Desk::new("live-ahead-failed");
    let upcoming = MIDNIGHT + 300;
    desk.api.0.write().unwrap().fail.insert(slug_of(upcoming), 502);
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    desk.bench.clock.set((upcoming - 5) as f64);
    desk.tracker.poll().unwrap(); // 下一轮没拉成: 不报错, 这一轮照常
    assert_eq!(desk.view(&[ME], &[])["round"]["events"], json!(1));
    desk.api.0.write().unwrap().fail.clear();
    desk.set_round(upcoming, Vec::new());
    desk.bench.clock.set((upcoming + 1) as f64);
    desk.tracker.poll().unwrap();
    let info = desk.view(&[ME], &[])["round"].clone();
    assert_eq!(json!([info["start"], info["primed"], info["events"]]), json!([upcoming, true, 0]));
    assert_eq!(json!([info["price"], info["priceAt"]]), json!([null, null]));
}

/// ME 一笔吃单买 100 份 Up, 同时吃到 OTHER 的 60 份和 OTHER2 的 40 份。
/// 返回 (接口刚写出来时的样子: 挂单方只写了第一个, 写全以后的样子)。
fn slow_trade(second: i64) -> (Value, Value) {
    let taker = leg(ME, "buy", UP, "100", "0.5", &d("2"));
    let makers = vec![free(OTHER, "sell", UP, "60", "0.5"), free(OTHER2, "sell", UP, "40", "0.5")];
    let whole = make_match_at(open_market(), taker, makers, &iso(MIDNIGHT + second));
    let mut partial = whole.clone();
    partial["makers"].as_array_mut().unwrap().truncate(1);
    (partial, whole)
}

/// 各次拉成交的请求带的参数, 按先后。
fn asked(desk: &Desk) -> Vec<HashMap<String, String>> {
    desk.calls().into_iter().filter(|(path, _)| path == "/orders/matches").map(|(_, params)| params).collect()
}

#[test]
fn a_trade_still_being_written_waits_until_it_is_whole() {
    // 接口里一笔成交刚出现的那一两秒, 挂单方可能只写了一部分: 这时候就记, 后写出来的那几腿就漏了
    let desk = Desk::new("live-partial");
    let early = taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", OTHER, &iso(MIDNIGHT + 40));
    let (partial, whole) = slow_trade(50);
    let late = taker_buy_from(open_market(), ME2, UP, "20", "0.5", OTHER, &iso(MIDNIGHT + 52));
    desk.set_round(MIDNIGHT, vec![late.clone(), partial, early.clone()]); // 接口是新的在前
    desk.tracker.poll().unwrap();
    let round = desk.view(&[], &[])["round"].clone();
    assert_eq!(round["events"], 1); // 没写全的那一笔先不记; 比它新的也等着, 先后顺序不能乱
    assert_eq!(round["flow"]["all"], json!([0, usd("4"), 0, usd("4")]));

    desk.set_round(MIDNIGHT, vec![late, whole, early]); // 接口把它写全了
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap();
    // 再问的时候没有越过等着的那一笔: 还是从最早记下的那一笔往回两秒问起
    assert_eq!(asked(&desk)[1]["executedAfter"], ((MIDNIGHT + 40) * 1000 - 2000).to_string());
    let round = desk.view(&[ME], &[])["round"].clone();
    assert_eq!(round["events"], 3);
    // 买 Up: ME 50 + ME2 10; 买 Down: 路人 4; 卖 Up: OTHER 30 + 10, OTHER2 20; 卖 Down: OTHER 4
    assert_eq!(round["flow"]["all"], json!([usd("60"), usd("4"), usd("60"), usd("4")]));
    assert_eq!(position(&round, ME)["sharesA"], usd("98")); // 100 份扣掉 2 份手续费
    // 再轮一次: 都记过了, 不会重复
    desk.bench.clock.advance(4.0);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[], &[])["round"]["events"], 3);
}

#[test]
fn a_waiting_trade_is_asked_for_again_even_when_newer_ones_were_recorded() {
    // 接口给的先后和成交时间不完全一致的时候(这里差了 3 秒), 排在前头的那一笔照常记;
    // 可是再问的时候不能只从它往回两秒问起, 不然等着的那一笔就再也拿不到写全的了
    let desk = Desk::new("live-partial-order");
    let (partial, _) = slow_trade(50);
    let newer = taker_buy_from(open_market(), ME2, UP, "20", "0.5", OTHER, &iso(MIDNIGHT + 53));
    desk.set_round(MIDNIGHT, vec![partial, newer]); // 接口本该新的在前, 这里旧的那笔反倒排在前头
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[], &[])["round"]["events"], 1);
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap();
    assert_eq!(asked(&desk)[1]["executedAfter"], ((MIDNIGHT + 50) * 1000 - 2000).to_string());
}

#[test]
fn a_trade_that_never_becomes_whole_is_recorded_as_it_is_after_a_while() {
    let desk = Desk::new("live-partial-forever");
    let (partial, whole) = slow_trade(50);
    desk.set_round(MIDNIGHT, vec![partial]);
    let events = |desk: &Desk| desk.view(&[], &[])["round"]["events"].clone();
    desk.tracker.poll().unwrap();
    assert_eq!(events(&desk), 0);
    desk.bench.clock.advance(LIVE_PATIENCE - 1.0);
    desk.tracker.poll().unwrap();
    assert_eq!(events(&desk), 0); // 还在等
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap(); // 等够了: 不能因为一笔怪成交, 后面的就永远不记
    let round = desk.view(&[], &[])["round"].clone();
    assert_eq!(round["events"], 1);
    assert_eq!(round["flow"]["all"], json!([usd("50"), 0, usd("30"), 0])); // 吃单方按均价记, 挂单方只有写出来的那一个
    // 记过以后接口才补全: 不会再记一遍
    desk.set_round(MIDNIGHT, vec![whole]);
    desk.bench.clock.advance(4.0);
    desk.tracker.poll().unwrap();
    let round = desk.view(&[], &[])["round"].clone();
    assert_eq!((&round["events"], &round["flow"]["all"]), (&json!(1), &json!([usd("50"), 0, usd("30"), 0])));
}

#[test]
fn the_last_trades_of_a_round_are_caught_up_until_they_are_whole() {
    let desk = Desk::new("live-partial-end");
    let first = taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", OTHER, &iso(MIDNIGHT + 40));
    desk.set_round(MIDNIGHT, vec![first.clone()]);
    desk.tracker.poll().unwrap();
    // 收盘前最后一秒的一笔: 换轮后去补拉的时候, 接口还没把它写全
    let (partial, whole) = slow_trade(299);
    desk.set_round(MIDNIGHT, vec![partial, first.clone()]);
    desk.bench.clock.set((MIDNIGHT + 300 + 9) as f64);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[], &[])["prev"]["events"], 1);
    desk.set_round(MIDNIGHT, vec![whole, first]);
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap(); // 上一次没补齐, 这一次接着补
    let previous = desk.view(&[], &[])["prev"].clone();
    assert_eq!(previous["events"], 2);
    assert_eq!(previous["flow"]["all"], json!([usd("50"), usd("4"), usd("50"), usd("4")]));
    // 补齐了也还没到点: 接口里的成交比实际晚几秒才出现, 所以到收盘后第 24 秒为止每一拍都再问一遍
    let of_first_round = |desk: &Desk| asked(desk).iter().filter(|params| params["categoryId"] == slug_of(MIDNIGHT)).count();
    let before = of_first_round(&desk);
    desk.bench.clock.advance(4.0);
    desk.tracker.poll().unwrap();
    assert_eq!(of_first_round(&desk), before + 1);
    // 到点以后那一次问完, 就不再去拉上一轮了
    desk.bench.clock.set((MIDNIGHT + 300 + LIVE_CATCH_UNTIL) as f64);
    desk.tracker.poll().unwrap();
    assert_eq!(of_first_round(&desk), before + 2);
    for _ in 0..3 {
        desk.bench.clock.advance(4.0);
        desk.tracker.poll().unwrap();
    }
    assert_eq!(of_first_round(&desk), before + 2);
    assert_eq!(desk.view(&[], &[])["prev"]["events"], 2);
}

#[test]
fn a_trade_still_being_written_when_the_catch_up_is_due_to_end_is_waited_for() {
    let desk = Desk::new("live-partial-until");
    let first = taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", OTHER, &iso(MIDNIGHT + 40));
    desk.set_round(MIDNIGHT, vec![first.clone()]);
    desk.tracker.poll().unwrap();
    // 收盘前最后一秒的一笔, 到补拉本该结束的那一刻才出现在接口里, 而且还没写全
    let (partial, whole) = slow_trade(299);
    desk.set_round(MIDNIGHT, vec![partial, first.clone()]);
    desk.bench.clock.set((MIDNIGHT + 300 + LIVE_CATCH_UNTIL) as f64);
    desk.tracker.poll().unwrap();
    assert_eq!((desk.tracker.rest(), &desk.view(&[], &[])["prev"]["events"]), (LIVE_RETRY, &json!(1)));
    // 过了点也接着补, 直到它写全
    desk.set_round(MIDNIGHT, vec![whole, first]);
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap();
    let previous = desk.view(&[], &[])["prev"].clone();
    assert_eq!(previous["events"], 2);
    assert_eq!(previous["flow"]["all"], json!([usd("50"), usd("4"), usd("50"), usd("4")]));
    // 补齐了, 点也过了: 不再去拉上一轮
    let of_first_round = |desk: &Desk| asked(desk).iter().filter(|params| params["categoryId"] == slug_of(MIDNIGHT)).count();
    let before = of_first_round(&desk);
    assert_eq!(desk.tracker.rest(), LIVE_POLL);
    desk.bench.clock.advance(4.0);
    desk.tracker.poll().unwrap();
    assert_eq!(of_first_round(&desk), before);
}

#[test]
fn trades_that_show_up_late_are_still_caught_after_the_close() {
    assert_eq!((LIVE_CATCH_FROM, LIVE_CATCH_UNTIL), (8, 24));
    let desk = Desk::new("live-late");
    let first = taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", OTHER, &iso(MIDNIGHT + 40));
    desk.set_round(MIDNIGHT, vec![first.clone()]);
    desk.tracker.poll().unwrap();
    // 收盘后第 7 秒: 还没到开始补拉的时候
    let of_first_round = |desk: &Desk| asked(desk).iter().filter(|params| params["categoryId"] == slug_of(MIDNIGHT)).count();
    desk.bench.clock.set((MIDNIGHT + 300 + 7) as f64);
    desk.tracker.poll().unwrap();
    assert_eq!(of_first_round(&desk), 1);
    // 第 9 秒补拉了一次: 最后一秒的那笔成交接口还没给出来
    desk.bench.clock.advance(2.0);
    desk.tracker.poll().unwrap();
    assert_eq!((of_first_round(&desk), &desk.view(&[], &[])["prev"]["events"]), (2, &json!(1)));
    // 它在收盘后第 12 秒才出现在接口里: 下一拍照样拿得到
    let late = taker_buy_from(open_market(), STRANGER, UP, "20", "0.5", OTHER, &iso(MIDNIGHT + 299));
    desk.set_round(MIDNIGHT, vec![late, first]);
    desk.bench.clock.advance(4.0);
    desk.tracker.poll().unwrap();
    let previous = desk.view(&[], &[])["prev"].clone();
    assert_eq!(previous["events"], 2, "{previous}");
}

#[test]
fn a_failed_catch_up_does_not_disturb_the_running_round() {
    let desk = Desk::new("live-catch-up-failed");
    let first = taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", OTHER, &iso(MIDNIGHT + 40));
    desk.set_round(MIDNIGHT, vec![first.clone()]);
    desk.tracker.poll().unwrap();
    // 换轮以后去补拉上一轮, 接口正好出了毛病; 这一轮已经有一笔成交了
    let running = MIDNIGHT + 300;
    desk.api.0.write().unwrap().fail.insert(slug_of(MIDNIGHT), 502);
    desk.set_round(running, vec![taker_buy_at(make_market(2, running, None), ME, UP, "100", "0.5", &iso(running + 5))]);
    desk.bench.clock.set((running + LIVE_CATCH_UNTIL) as f64); // 本该是最后一次补拉
    // 毛病照样报出来(页面上会显示) ……
    match desk.tracker.poll() {
        Err(Error::Api(trouble)) => assert!(trouble.to_string().contains("boom"), "{trouble}"),
        other => panic!("补拉没成, 应当报出来: {other:?}"),
    }
    // …… 但这一轮照常拉到了, 没有被它挡住
    let view = desk.view(&[ME], &[]);
    assert_eq!(json!([view["round"]["start"], view["round"]["events"]]), json!([running, 1]));
    assert_eq!(view["prev"]["events"], 1);
    // 毛病过去以后, 下一拍接着补(没拉成的那一次不算数, 哪怕已经过了点): 收盘前最后一秒的那一笔补上了
    desk.api.0.write().unwrap().fail.clear();
    let late = taker_buy_from(open_market(), STRANGER, UP, "20", "0.5", OTHER, &iso(MIDNIGHT + 299));
    desk.set_round(MIDNIGHT, vec![late, first]);
    desk.bench.clock.advance(4.0);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.view(&[], &[])["prev"]["events"], 2);
}

#[test]
fn the_tail_of_the_previous_round_is_retried_quickly_too() {
    let desk = Desk::new("live-rest");
    let first = taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", OTHER, &iso(MIDNIGHT + 40));
    desk.set_round(MIDNIGHT, vec![first.clone()]);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.tracker.rest(), LIVE_POLL); // 平常: 等一个整拍
    // 这一轮收盘前一秒有一笔还没写全: 很快再问
    let (partial, whole) = slow_trade(298);
    desk.set_round(MIDNIGHT, vec![partial.clone(), first.clone()]);
    desk.bench.clock.set((MIDNIGHT + 299) as f64);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.tracker.rest(), LIVE_RETRY);
    // 换轮了, 它成了上一轮的最后一笔。还没到补拉的时候: 快问也问不到它(这时只拉新的一轮), 照常等整拍
    desk.set_round(MIDNIGHT + 300, Vec::new());
    desk.bench.clock.set((MIDNIGHT + 300 + LIVE_CATCH_FROM - 1) as f64);
    desk.tracker.poll().unwrap();
    assert_eq!(desk.tracker.rest(), LIVE_POLL);
    // 开始补拉了, 它还没写全: 很快再问
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap();
    assert_eq!((desk.tracker.rest(), &desk.view(&[], &[])["prev"]["events"]), (LIVE_RETRY, &json!(1)));
    // 写全了: 回到整拍
    desk.set_round(MIDNIGHT, vec![whole, first]);
    desk.bench.clock.advance(1.0);
    desk.tracker.poll().unwrap();
    assert_eq!((desk.tracker.rest(), &desk.view(&[], &[])["prev"]["events"]), (LIVE_POLL, &json!(2)));
}

#[test]
fn a_page_that_comes_back_wakes_the_tracker_at_once() {
    // 没有页面在看的时候后台线程歇着, 每一拍(这里放到 60 秒)才看一眼; 页面来了要马上开始拉, 不能等这一拍过完
    let desk = Desk::new("live-wake");
    let running = Running::start(desk.spare(60.0));
    std::thread::sleep(Duration::from_millis(200)); // 让它先歇下
    assert!(desk.calls().is_empty());
    let asked_at = Instant::now();
    running.tracker.touch();
    assert!(eventually(|| !desk.calls().is_empty()), "页面来问了, 后台却没有马上去拉");
    assert!(asked_at.elapsed() < Duration::from_secs(5), "{:?}", asked_at.elapsed());
    // 页面一直在看的时候, 再来问不会让它拉得更勤(还是一拍一次)
    let before = desk.calls().len();
    for _ in 0..20 {
        running.tracker.touch();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(desk.calls().len(), before);
    running.tracker.stop();
    assert!(running.ends_within(5.0));
}

#[test]
fn the_tracker_rests_again_once_the_page_is_gone() {
    // 页面来过又走了以后, 后台线程要回去歇着(每一拍看一眼), 不能因为被叫醒过一次就从此空转。
    // 线程每转一圈都要看一次钟: 数一数它看了多少次
    let desk = Desk::new("live-rest-again");
    let looks = Arc::new(AtomicUsize::new(0));
    let clock: Clock = {
        let (looks, real) = (looks.clone(), desk.bench.clock.clock());
        Arc::new(move || {
            looks.fetch_add(1, Ordering::Relaxed);
            real()
        })
    };
    let engine = Arc::new(Engine::new(desk.bench.cache.clone(), SERIES, shanghai(), 300, 0, clock));
    let mut tracker = LiveTracker::new(engine, desk.api.clone(), rate());
    (tracker.pause, tracker.linger) = (0.05, 30.0);
    let running = Running::start(tracker);
    std::thread::sleep(Duration::from_millis(100));
    running.tracker.touch();
    assert!(eventually(|| !desk.calls().is_empty()));
    desk.bench.clock.advance(31.0); // 页面走了(半分钟没再来问)
    assert!(eventually(|| {
        let before = desk.calls().len();
        std::thread::sleep(Duration::from_millis(200));
        desk.calls().len() == before
    }));
    let before = looks.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    let turns = looks.load(Ordering::Relaxed) - before;
    assert!(turns <= 100, "没有页面在看的半秒里, 后台线程转了 {turns} 圈(每 0.05 秒一拍, 应当是十来圈)");
}

#[test]
fn an_unexpected_crash_is_shown_and_the_thread_goes_on() {
    let desk = Desk::new("live-crash");
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    let wire = Tripwire::new(desk.api.clone());
    let mut tracker = LiveTracker::new(desk.bench.engine(), wire.clone(), rate());
    tracker.pause = 0.01;
    tracker.touch();
    let running = Running::start(tracker);
    let view = || running.tracker.view(&[], &[]).unwrap();
    assert!(eventually(|| !view()["error"].is_null()));
    let error = view()["error"].clone();
    assert!(error.as_str().is_some_and(|reason| reason.starts_with("实时数据出错") && reason.contains("意料之外")), "{error}");
    // 毛病过去以后, 线程还在, 接着干
    wire.disarm();
    assert!(eventually(|| view()["round"]["events"] == 1 && view()["error"].is_null()), "{}", view());
}

/// 实时监控的"对手方": 一个地址这一轮和每个对手的往来, 用已经拉下来的成交算(不另外请求接口)。
#[test]
fn counterparties_of_an_address_in_the_running_round() {
    let desk = Desk::new("live-counterparties");
    let events = vec![
        // ME 一笔吃到两个人的卖单: 两个人都是它的对手, 各按各的数量
        make_match_at(
            open_market(),
            leg(ME, "buy", UP, "30", "0.5", &d("0.6")),
            vec![free(OTHER, "sell", UP, "10", "0.5"), free(OTHER2, "sell", UP, "20", "0.5")],
            &iso(MIDNIGHT + 10),
        ),
        taker_buy_from(open_market(), STRANGER, DOWN, "10", "0.4", ME, &iso(MIDNIGHT + 20)), // ME 挂着卖 Down, 被路人吃了
        make_match_at(open_market(), free(ME, "buy", UP, "5", "0.5"), vec![free(ME, "sell", UP, "5", "0.5")], &iso(MIDNIGHT + 30)), // 自成交
        // 互补撮合: ME 买 Up @0.6, 对面 OTHER 买 Down @0.4(一起新铸 10 份)
        make_match_at(open_market(), free(ME, "buy", UP, "10", "0.6"), vec![free(OTHER, "buy", DOWN, "10", "0.4")], &iso(MIDNIGHT + 40)),
        // ME 挂着买 Up @0.45, OTHER2 主动卖给它
        make_match_at(open_market(), free(OTHER2, "sell", UP, "8", "0.45"), vec![free(ME, "buy", UP, "8", "0.45")], &iso(MIDNIGHT + 50)),
    ];
    desk.push(events.clone());
    let asked = desk.calls().len();
    desk.tracker.poll().unwrap();
    let polls = desk.calls().len() - asked;

    let reply = desk.tracker.peers(&recased(ME), false).unwrap();
    assert_eq!(desk.calls().len() - asked, polls, "查对手方不另外请求接口");
    assert_eq!(reply["fields"], json!(crate::web::live::LIVE_PEER_FIELDS));
    assert_eq!(json!([reply["enabled"], reply["win"], reply["address"]]), json!([true, null, ME])); // 地址照它在成交里的写法
    assert_eq!(pick(&reply["round"], &["start", "end", "primed", "events", "outcomes"]), json!([MIDNIGHT, MIDNIGHT + 300, true, 5, ["Up", "Down"]]));
    // 地址、笔数、它吃单 / 挂单的成交额、买入、卖出、份数、若 Up 赢 / 若 Down 赢它的输赢、第一笔 / 最后一笔; 成交额大的在前
    assert_eq!(reply["rows"], json!([
        [OTHER2, 2, usd("10"), usd("3.6"), usd("13.6"), 0, usd("28"), usd("14.4"), usd("-13.6"), 10, 50],
        [OTHER, 2, usd("11"), 0, usd("11"), 0, usd("20"), usd("9"), usd("-11"), 10, 40], // 互补撮合那笔它付的是 1 - 0.4
        [ME, 2, usd("2.5"), usd("2.5"), usd("2.5"), usd("2.5"), usd("10"), 0, 0, 30, 30], // 自成交: 自己和自己, 输赢抵消
        [STRANGER, 1, 0, usd("4"), 0, usd("4"), usd("10"), usd("4"), usd("-6"), 20, 20],
    ]));
    // 它自己这一轮的持仓(和"这一轮的持仓"那张表一样)
    let position = position(&desk.view(&[ME], &[])["round"], ME).clone();
    assert_eq!(pick(&reply["position"], &["cash", "sharesA", "sharesB", "fills"]), pick(&position, &["cash", "sharesA", "sharesB", "fills"]));

    // 和地址页"这一轮的对手方"(按地址拉成交时用的 PairBook)算得一样; 结算以后的输赢就是对应的那一列
    let mut book = crate::rounds::PairBook::new(ME, MIDNIGHT);
    for event in &events {
        book.add(event).unwrap();
    }
    let up_wins = [(UP, crate::dec::Dec::one()), (DOWN, crate::dec::Dec::zero())];
    let down_wins = [(UP, crate::dec::Dec::zero()), (DOWN, crate::dec::Dec::one())];
    let (if_up, if_down) = (book.rows(Some(&up_wins)).unwrap(), book.rows(Some(&down_wins)).unwrap());
    for row in reply["rows"].as_array().unwrap() {
        let peer = row[0].as_str().unwrap();
        let (up, down) = (&if_up[peer], &if_down[peer]);
        // PAIR_FIELDS: 笔数、吃单、挂单、买入、份数、输赢、第一笔、最后一笔
        assert_eq!([row[1].clone(), row[2].clone(), row[3].clone(), row[4].clone(), row[6].clone()], [up[0], up[1], up[2], up[3], up[4]].map(Value::from), "{peer}");
        assert_eq!([row[7].clone(), row[8].clone(), row[9].clone(), row[10].clone()], [up[5], down[5], up[6], up[7]].map(Value::from), "{peer}");
    }
    // 两方之间是零和的: OTHER 那边看 ME, 输赢正好相反
    let theirs = desk.tracker.peers(OTHER, false).unwrap();
    let mine = &theirs["rows"].as_array().unwrap().iter().find(|row| row[0] == ME).unwrap();
    assert_eq!(json!([mine[7], mine[8]]), json!([usd("-9"), usd("11")]));
    // 没成交的地址: 空表, 没有持仓; 还没有上一轮
    let nobody = desk.tracker.peers(ME2, false).unwrap();
    assert_eq!(json!([nobody["rows"], nobody["position"]]), json!([[], null]));
    assert_eq!(desk.tracker.peers(ME, true).unwrap()["round"], Value::Null);
}

/// 上一轮的对手方: 结算以后带着结果(市场那边没写的, 用排行榜那边结算进缓存的)。
#[test]
fn counterparties_of_the_previous_round_carry_its_result() {
    let desk = Desk::new("live-counterparties-prev");
    desk.push(vec![taker_buy_at(open_market(), ME, UP, "100", "0.5", &iso(MIDNIGHT + 10))]);
    desk.tracker.poll().unwrap();
    desk.bench.clock.set((MIDNIGHT + 300 + 20) as f64);
    desk.set_round(MIDNIGHT + 300, Vec::new());
    desk.tracker.poll().unwrap();
    let before = desk.tracker.peers(ME, true).unwrap();
    assert_eq!(json!([before["round"]["start"], before["win"], before["rows"][0][0], before["rows"][0][7], before["rows"][0][8]]), json!([MIDNIGHT, null, OTHER, usd("50"), usd("-50")]));
    assert_eq!(desk.tracker.peers(ME, false).unwrap()["rows"], json!([])); // 这一轮它还没出手
    settle(&desk.bench.cache, MIDNIGHT, &Trade { winner: Some("Down"), ..Trade::default() });
    assert_eq!(desk.tracker.peers(ME, true).unwrap()["win"], json!(1));
}
