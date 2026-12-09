//! 网页服务, 有接口可用的时候: 拉取数据、查昵称、实时监控、订单簿、对手方、是不是 API 用户。
//! 接口和 predict.fun 的网站都是假的; 后台线程没有开, 要它们干活的地方手动走一步。

use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::web::flags::{FLAG_NO, FLAG_NONE, FLAG_YES};

use super::site::*;

/// 假的接口: 第三轮(ME2 买的)还没拉下来, ME 有昵称。
fn api() -> FakeApi {
    FakeApi::new().round(MIDNIGHT + 600, round_events(MIDNIGHT + 600, &Trade { buyer: ME2, ..Trade::default() })).name(ME, "阿猫")
}

/// 数组的最后一项。
fn last(list: &Value) -> &Value {
    list.as_array().and_then(|items| items.last()).unwrap_or_else(|| panic!("应当是一个不空的数组: {list}"))
}

#[test]
fn sync_names_and_live() {
    let board = Board::online("online-sync", api());
    let (app, cache, clock) = (&board.app, &board.bench.cache, &board.bench.clock);
    assert_eq!(board.get_json("/api/meta")["online"], true);
    assert_eq!(board.get_json("/api/status")["sync"]["jobs"], json!([])); // 状态平时缓存 1.5 秒
    let job = board.post_json("/api/sync", &json!({"date": "2026-12-03"}))["job"].clone();
    assert_eq!(pick(&job, &["date", "kind", "state"]), json!(["2026-12-03", "manual", "queued"]));
    // 排上了马上就能在状态里看到: 页面排完会马上刷新一次状态, 好显示进度
    assert_eq!(pick(last(&board.get_json("/api/status")["sync"]["jobs"]), &["date", "state"]), json!(["2026-12-03", "queued"]));
    board.post("/api/sync", &json!({"date": "2026-12-09"})).expect(400);
    board.post("/api/sync", &json!({"date": "昨天"})).expect(400);
    assert!(app.primary().syncer.as_ref().unwrap().step().unwrap()); // 测试里手动走一步(真的服务里是后台线程在走)
    app.forget_status();
    let status = board.get_json("/api/status");
    assert_eq!(last(&status["days"])["settled"], 3);
    assert_eq!(last(&status["sync"]["jobs"])["state"], "done");

    let names = board.post_json("/api/names", &json!({"addresses": [ME, ME2]}))["names"].clone();
    assert_eq!(names, json!({ME.to_lowercase(): "阿猫", ME2.to_lowercase(): ""}));
    assert_eq!(board.api().count("/account/"), 2);
    board.post_json("/api/names", &json!({"addresses": [ME, ME2]}));
    assert_eq!(board.api().count("/account/"), 2); // 查过的记在缓存里

    clock.set((MIDNIGHT + 12 * 3600 + 30) as f64);
    let current = board.bench.engine().round_start(clock.get());
    let market = || make_market(9, current, None);
    board.api().set_round(current, vec![taker_buy_at(market(), ME, UP, "100", "0.5", &iso(current + 5))]);
    board.post_json("/api/watchlist", &json!({"items": [{"address": ME}]}));
    assert_eq!(board.get_json("/api/live").get("round"), Some(&Value::Null)); // 页面第一次来问: 后台还没开始拉
    let tracker = app.primary().live.as_ref().unwrap();
    tracker.poll().unwrap();
    let live = board.get_json("/api/live");
    assert_eq!(json!([live["round"]["start"], live["round"]["positions"][0]["address"]]), json!([current, ME]));
    assert_eq!(live["smart"], json!([])); // 还没有谁赚够三轮

    for index in 3..6 {
        // ME2 连赢三轮: 进了聪明钱名单, 它这一轮的单子也会被列出来
        settle(cache, MIDNIGHT + index * 300, &Trade { buyer: ME2, ..Trade::default() });
    }
    let newer = taker_buy_at(market(), ME2, DOWN, "10", "0.4", &iso(current + 9));
    board.api().rounds.lock().unwrap().get_mut(&slug_of(current)).unwrap().insert(0, newer);
    tracker.poll().unwrap();
    let live = board.get_json("/api/live");
    assert_eq!(each(&live["smart"], |item| pick(item, &["address", "rounds"])), json!([[ME2, 4]]));
    let groups: Map<String, Value> = live["round"]["positions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["address"].as_str().unwrap().to_string(), item["group"].clone()))
        .collect();
    assert_eq!(Value::Object(groups), json!({ME: "watch", ME2: "smart"}));
}

#[test]
fn order_book() {
    let mut kit = Kit::new("online-book");
    let current = kit.bench.engine().round_start(kit.bench.clock.get());
    let mut api =
        api().category(current, vec![make_market(41, current, None)]).category(current + 300, vec![make_market(42, current + 300, None)]);
    api.books.insert(41, json!({"bids": [[0.48, 100], [0.5, 20]], "asks": [[0.52, 30]], "updateTimestampMs": current * 1000}));
    api.books.insert(42, json!({"bids": [], "asks": [[0.6, 5]], "updateTimestampMs": current * 1000}));
    kit.connect(api);
    let board = kit.open();
    let tracker = board.app.primary().book.as_ref().unwrap();
    // 页面第一次来问时会等后台线程一会儿(BOOK_FIRST_WAIT); 测试里后台线程没有开, 不用等它:
    // 先告诉它不会有后台线程了(停下以后就不等), 手动走一步照样拉得到
    tracker.stop();

    let first = board.get_json("/api/book"); // 页面第一次来问: 还没拉到
    assert_eq!(pick(&first, &["enabled", "start", "book", "error"]), json!([true, current, null, null]));
    tracker.poll(); // 测试里手动走一步(真的服务里是后台线程每秒在走)
    let book = board.get_json("/api/book");
    assert_eq!(pick(&book, &["ahead", "marketId", "outcomes"]), json!([0, 41, ["Up", "Down"]]));
    assert_eq!(pick(&book["book"], &["bids", "asks"]), json!([[[0.5, 20.0], [0.48, 100.0]], [[0.52, 30.0]]]));
    assert_eq!(board.api().count("/markets/42/"), 0); // 没人看下一轮: 不拉

    board.get_json("/api/book?round=next");
    tracker.poll();
    let following = board.get_json("/api/book?round=next");
    assert_eq!(pick(&following, &["ahead", "start", "marketId"]), json!([1, current + 300, 42]));
    assert_eq!(following["book"]["asks"], json!([[0.6, 5.0]]));
    assert_eq!(board.get_json("/api/book?round=whatever")["ahead"], 0);
}

#[test]
fn counterparties() {
    let board = Kit::online("online-versus", api()).open_with(|app| {
        app.markets[0].versus.batch = 1;
        app.markets[0].versus.wait = 10.0;
    });
    let path = format!("/api/versus?date=2026-12-03&address={ME}");
    board.api().set_round(MIDNIGHT, round_events(MIDNIGHT, &Trade::default()));
    board.api().set_round(MIDNIGHT + 300, round_events(MIDNIGHT + 300, &Trade { winner: Some("Down"), ..Trade::default() }));
    let first = board.get_json(&format!("{path}&brief=1"));
    assert_eq!(pick(&first, &["online", "rounds", "done", "pending", "rows"]), json!([true, 2, 1, 1, null]));
    let info = board.get_json(&format!("{path}&brief=1"));
    assert_eq!(pick(&info, &["done", "pending", "failed", "error"]), json!([2, 0, 0, null]));
    // 一轮赢它 50, 一轮输它 50; 最后是最近一笔、最早一笔成交的时间, 赢 1 轮、输 1 轮
    assert_eq!(info["rows"], json!([[OTHER, 2, 2, usd("100"), 0, usd("100"), usd("200"), 0, MIDNIGHT + 360, MIDNIGHT + 60, 1, 1]]));
    let meetings = board.get_json(&format!("{path}&peer={OTHER}"));
    assert_eq!(each(&meetings["rows"], |row| json!([row[0], row[1]])), json!([[MIDNIGHT, 1], [MIDNIGHT + 300, 1]]));
    assert_eq!(board.api().count("/orders/matches"), 2);
}

#[test]
fn api_user_lookups() {
    let board = Kit::online("online-flags", api()).open_with(|app| Arc::get_mut(&mut app.flags).expect("看板还没交给别人用").pause = 0.0);
    assert_eq!(board.get_json("/api/meta")["apiCheck"], true);
    board.graph.set_user(ME, true);
    board.graph.set_user(ME2, false);
    let first = board.post_json("/api/flags", &json!({"addresses": [ME, ME2, OTHER]}));
    assert_eq!(first, json!({"flags": {}, "pending": 3, "state": "ok", "reason": ""}));
    board.app.flags.start(); // 真的服务里随看板一起启动
    wait_until("三个地址都查完", || board.get_json("/api/flags")["known"] == 3);
    let answer = board.post_json("/api/flags", &json!({"addresses": [ME, ME2, OTHER]}));
    let flags = json!({ME.to_lowercase(): FLAG_YES, ME2.to_lowercase(): FLAG_NO, OTHER.to_lowercase(): FLAG_NONE});
    assert_eq!(answer, json!({"flags": flags, "pending": 0, "state": "ok", "reason": ""}));
    assert_eq!(board.get_json("/api/flags"), json!({"state": "ok", "reason": "", "known": 3, "api": [ME.to_lowercase()], "human": [ME2.to_lowercase()], "imported": null}));

    // 网站开始拒绝看板服务: 页面会被告知, 改由浏览器自己去问, 问到的结果交回来存着
    board.graph.push(reply(403, &[("content-type", "text/html")], b"<html>blocked</html>"));
    board.post_json("/api/flags", &json!({"addresses": [STRANGER]}));
    wait_until("看板知道自己被拒绝了", || board.get_json("/api/flags")["state"] == "blocked");
    let blocked = board.post_json("/api/flags", &json!({"addresses": [STRANGER, OTHER2]}));
    assert_eq!(pick(&blocked, &["flags", "pending", "state"]), json!([{}, 0, "blocked"]));
    assert!(blocked["reason"].as_str().unwrap().contains("HTTP 403"));
    let calls = board.graph.calls().len();
    let saved = board.post_json("/api/flags", &json!({"results": {STRANGER: true}, "source": "browser", "addresses": [STRANGER, OTHER2]}));
    assert_eq!(pick(&saved, &["saved", "flags", "state"]), json!([1, {STRANGER.to_lowercase(): FLAG_YES}, "blocked"]));
    let kept = board.bench.cache.get_flags(Some(&[STRANGER])).unwrap();
    let (flag, source, _) = &kept[&STRANGER.to_lowercase()];
    assert_eq!((*flag, source.as_str()), (FLAG_YES, "browser"));
    assert_eq!(board.graph.calls().len(), calls); // 被拒绝以后看板服务没有再发请求
}
