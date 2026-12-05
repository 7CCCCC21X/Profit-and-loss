//! 是不是 API 用户: 假的网站接口, 以及去网站查、排队、被拒绝或限流后歇手、存下别处查来的结果这几样的测试。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::{json, Value};

use super::support::{answer, canonical, eventually, recased, reply, wait_up_to, Bench, FakeGraph, Lines, ME, ME2, OTHER, OTHER2, STRANGER};
use crate::api::USER_AGENT;
use crate::client::HttpReply;
use crate::py::head;
use crate::web::flags::{
    ApiUsers, Poster, ACCOUNT_QUERY, API_USER_QUERY, FLAG_ATTEMPTS, FLAG_COOL, FLAG_NO, FLAG_NONE, FLAG_QUEUE, FLAG_REST, FLAG_SKIP, FLAG_TIMEOUT,
    FLAG_WORKERS, FLAG_YES, GRAPHQL_URL,
};
use crate::web::{Fail, MAX_FLAG_ITEMS};

/// calls 里的一项。
fn call(operation: &str, address: &str) -> (String, String) {
    (operation.to_string(), address.to_string())
}

/// 被测的那一个, 连同它往运行窗口里写的话。用完(断言没过也一样)就让后台线程停下, 等它们退出。
struct Flags {
    users: Arc<ApiUsers>,
    logs: Lines,
}

impl std::ops::Deref for Flags {
    type Target = Arc<ApiUsers>;

    fn deref(&self) -> &Arc<ApiUsers> {
        &self.users
    }
}

impl Drop for Flags {
    fn drop(&mut self) {
        self.users.stop();
        let _ = wait_up_to(5.0, || workers(self) == 0);
    }
}

/// 测试里每个请求前不歇(pause 设成 0)。
fn flags_of(bench: &Bench, graph: &FakeGraph) -> Flags {
    flags_with(bench, graph, true, 0.0)
}

fn flags_with(bench: &Bench, graph: &FakeGraph, enabled: bool, pause: f64) -> Flags {
    let logs = Lines::default();
    let mut users = ApiUsers::new(bench.cache.clone(), bench.clock.clock(), enabled, Some(Box::new(graph.clone())), logs.log());
    users.pause = pause;
    Flags { users: Arc::new(users), logs }
}

/// 不真的等: 把每次想歇几秒记下来。
fn quiet(flags: &ApiUsers) {
    *flags.naps.lock().unwrap() = Some(Vec::new());
}

/// 记下来的那几次各想歇几秒; 取走以后从头记。
fn naps(flags: &ApiUsers) -> Vec<f64> {
    flags.naps.lock().unwrap().as_mut().map(std::mem::take).unwrap_or_default()
}

/// 排着队的小写地址, 队首在前。
fn queue(flags: &ApiUsers) -> Vec<String> {
    flags.peek().0
}

/// 还有几个后台线程没退出。后台线程不留句柄: 每个线程拿着一份 Arc, 多出来几份引用就是还有几个线程。
fn workers(flags: &Flags) -> usize {
    Arc::strong_count(&flags.users) - 1
}

/// 页面来问这些地址。
fn lookup(flags: &ApiUsers, addresses: &[&str]) -> Value {
    let addresses: Vec<String> = addresses.iter().map(|address| address.to_string()).collect();
    flags.lookup(&addresses).unwrap()
}

/// 缓存里存着的全部标记: 小写地址 -> (标记, 来源, 查到的时间)。
fn known(bench: &Bench) -> IndexMap<String, (i64, String, i64)> {
    bench.cache.get_flags::<&str>(None).unwrap()
}

/// 缓存里某一个地址的标记。
fn known_of(bench: &Bench, address: &str) -> (i64, String, i64) {
    bench.cache.get_flags(Some(&[address])).unwrap()[&address.to_lowercase()].clone()
}

/// 缓存里有标记的地址, 排好序。
fn stored(bench: &Bench) -> Vec<String> {
    let mut addresses: Vec<String> = known(bench).into_keys().collect();
    addresses.sort();
    addresses
}

fn wait_for(check: impl FnMut() -> bool) {
    assert!(eventually(check), "等了太久");
}

#[test]
fn asks_the_site_in_two_steps_with_a_plain_request() {
    let bench = Bench::new("flags-ask");
    let graph = FakeGraph::new(&[(ME, true), (ME2, false)]);
    let flags = flags_of(&bench, &graph);
    assert_eq!(flags.ask_now(ME), Some(FLAG_YES));
    assert_eq!(graph.calls(), [call("GetPredictAccount", ME), call("GetIsApiUser", &canonical(ME))]); // 第二步用平台给的写法
    let requests = graph.requests();
    let (url, request, headers, timeout) = &requests[0];
    assert_eq!((url.as_str(), *timeout), (GRAPHQL_URL, FLAG_TIMEOUT));
    assert_eq!(*request, json!({"query": ACCOUNT_QUERY, "variables": {"address": ME}, "operationName": "GetPredictAccount"}));
    assert_eq!(requests[1].1["query"], API_USER_QUERY);
    // 就是一个普通的请求: 不带 API Key、不带登录信息, 也不冒充浏览器
    let mut sent: Vec<(String, &str)> = headers.iter().map(|(name, value)| (name.to_lowercase(), value.as_str())).collect();
    sent.sort();
    let plain = [("accept", "application/json"), ("content-type", "application/json"), ("user-agent", USER_AGENT)];
    assert_eq!(sent, plain.map(|(name, value)| (name.to_string(), value)));
    assert!(!USER_AGENT.contains("Mozilla"));

    assert_eq!(flags.ask_now(ME2), Some(FLAG_NO));
    graph.forget();
    assert_eq!(flags.ask_now(STRANGER), Some(FLAG_NONE)); // 平台上没有这个账户: 不用问第二步
    assert_eq!(graph.calls(), [call("GetPredictAccount", STRANGER)]);
    graph.push(answer(json!({"data": {"account": {"address": "不是地址", "name": "x"}}})));
    assert_eq!(flags.ask_now(OTHER), Some(FLAG_NONE));
    assert!(known(&bench).is_empty()); // ask 只管问, 不存
}

#[test]
fn page_lookups_are_queued_answered_and_remembered() {
    let bench = Bench::new("flags-lookup");
    let graph = FakeGraph::new(&[(ME, true), (ME2, false)]);
    let flags = flags_of(&bench, &graph);
    assert_eq!(lookup(&flags, &[ME, ME2, STRANGER]), json!({"flags": {}, "pending": 3, "state": "ok", "reason": ""}));
    assert_eq!(queue(&flags), [ME, ME2, STRANGER]); // 页面上排在前面的先查
    assert_eq!(lookup(&flags, &[OTHER, ME])["pending"], 2); // 已经在排队的不重复排; 新问的排到最前面
    assert_eq!(queue(&flags), [OTHER, ME, ME2, STRANGER]);
    assert!(graph.calls().is_empty()); // 还没开始查

    flags.start();
    flags.start(); // 多调一次也只有那两个线程
    assert_eq!(workers(&flags), FLAG_WORKERS);
    wait_for(|| known(&bench).len() == 4);
    let answer = lookup(&flags, &[ME, ME2, STRANGER, OTHER]);
    let found = json!({ME: FLAG_YES, ME2: FLAG_NO, STRANGER: FLAG_NONE, OTHER: FLAG_NONE});
    assert_eq!(answer, json!({"flags": found, "pending": 0, "state": "ok", "reason": ""}));
    assert_eq!(graph.calls().len(), 6); // 两个账户各问两步, 查不到账户的两个各一步
    assert_eq!(known(&bench).values().map(|entry| entry.1.clone()).collect::<BTreeSet<_>>(), BTreeSet::from(["auto".to_string()]));
    assert_eq!(flags.summary().unwrap(), json!({"state": "ok", "reason": "", "known": 4, "api": [ME], "human": [ME2], "imported": null}));

    // 查到的结果隔很久才重新查: "不是"和"查不到"三天, "是"三十天; 重新查到之前先用旧的
    // 线程刚存完结果、地址还没放下的那一下, lookup 只把它算进 pending、不再排队; 所以等线程都闲下来再拨钟
    wait_for(|| flags.peek().3.is_empty());
    bench.clock.advance(3.0 * 86400.0 + 1.0); // 过了三天多(查到"不是"的, 过三天才重新查)
    let answer = lookup(&flags, &[ME, ME2]);
    assert_eq!((&answer["flags"], &answer["pending"]), (&json!({ME: FLAG_YES, ME2: FLAG_NO}), &json!(1)));
    wait_for(|| known_of(&bench, ME2).2 == bench.clock.get() as i64);
    bench.clock.advance(30.0 * 86400.0);
    assert_eq!(lookup(&flags, &[ME])["pending"], 1);
}

#[test]
fn a_refusal_stops_everything_for_half_an_hour() {
    let bench = Bench::new("flags-refusal");
    let refusals: [(u16, &str, &[u8]); 3] = [
        (403, "text/html", b"<html>Just a moment...</html>"), // 网站的防护页
        (401, "application/json", br#"{"errors":[{"message":"unauthorized"}]}"#),
        (200, "text/html", b"<!doctype html><title>Checking your browser</title>"),
    ];
    let mut last = None;
    for (status, kind, body) in refusals {
        let graph = FakeGraph::new(&[(ME, true), (ME2, true)]);
        graph.push(reply(status, &[("content-type", kind)], body));
        let flags = flags_of(&bench, &graph);
        quiet(&flags);
        assert_eq!(lookup(&flags, &[ME, ME2, OTHER])["pending"], 3);
        assert_eq!(flags.resolve_now(ME), None);
        assert_eq!(graph.calls().len(), 1, "HTTP {status}"); // 被拒绝了就是被拒绝了: 不重试, 不换个法子再问
        let (state, reason) = flags.state();
        assert_eq!(state, "blocked");
        assert!(reason.contains(&format!("HTTP {status}")), "{reason}");
        let (queue, queued, spelling, _) = flags.peek();
        assert_eq!((queue, queued, spelling), (Vec::new(), HashSet::new(), HashMap::new())); // 排着队的也不查了
        let logs = flags.logs.all();
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("30 分钟"), "{}", logs[0]);
        assert_eq!(flags.resolve_now(ME2), None); // 歇着的时候一个请求都不发
        assert_eq!(lookup(&flags, &[ME, ME2]), json!({"flags": {}, "pending": 0, "state": "blocked", "reason": reason}));
        assert_eq!(graph.calls().len(), 1);
        assert_eq!(flags.summary().unwrap()["state"], "blocked");
        assert!(known(&bench).is_empty());
        last = Some(flags);
    }

    let flags = last.unwrap();
    bench.clock.advance(FLAG_REST + 1.0); // 半小时后才再试
    assert_eq!(flags.state(), ("ok", String::new()));
    assert_eq!(lookup(&flags, &[ME])["pending"], 1);
    assert_eq!(flags.resolve_now(ME), Some(FLAG_YES));
    let (flag, source, _) = known_of(&bench, ME);
    assert_eq!((flag, source.as_str()), (FLAG_YES, "auto"));
}

#[test]
fn rate_limits_are_retried_slowly_then_everything_cools_down() {
    let bench = Bench::new("flags-limits");
    let graph = FakeGraph::new(&[(ME, true), (OTHER, false)]);
    let flags = flags_of(&bench, &graph);
    quiet(&flags);
    graph.push(reply(429, &[("retry-after", "7")], b"Too Many Requests"));
    assert_eq!(flags.resolve_now(ME), Some(FLAG_YES)); // 被限流一次: 等一等再问, 还是能查到
    assert_eq!(graph.calls().len(), 3);
    assert_eq!(naps(&flags), [0.0, 7.0, 0.0, 0.0]); // 每个请求前都歇一下(测试里设成了 0); 限流后按网站说的等 7 秒

    graph.forget();
    graph.push(answer(json!({"errors": [{"message": "slow down", "extensions": {"code": "RATE_LIMITED"}}]})));
    graph.push(answer(json!({"errors": [{"message": "Too many requests"}]})));
    assert_eq!(flags.resolve_now(OTHER), Some(FLAG_NO)); // 限流写在应答内容里的也认得
    assert_eq!((graph.calls().len(), naps(&flags)), (4, vec![0.0, 1.0, 0.0, 2.0, 0.0, 0.0]));

    graph.forget();
    for _ in 0..FLAG_ATTEMPTS {
        graph.push(reply(429, &[], b""));
    }
    assert_eq!(flags.resolve_now(ME2), None); // 一直限流: 试三次就算了
    assert_eq!((graph.calls().len(), naps(&flags)), (FLAG_ATTEMPTS as usize, vec![0.0, 1.0, 0.0, 2.0, 0.0]));
    assert_eq!(flags.state(), ("blocked", "predict.fun 在限流".to_string()));
    assert!(flags.logs.all().last().unwrap().contains("2 分钟"));
    assert_eq!(lookup(&flags, &[ME2, STRANGER])["pending"], 0);
    bench.clock.advance(FLAG_COOL + 1.0);
    assert_eq!(flags.state(), ("ok", String::new()));
    assert_eq!(lookup(&flags, &[ME2, STRANGER])["pending"], 1); // 刚失败过的那个地址过几分钟再查
    bench.clock.advance(FLAG_SKIP);
    assert_eq!(lookup(&flags, &[ME2])["pending"], 1);
    assert_eq!(stored(&bench), [ME, OTHER]);
}

#[test]
fn server_and_network_errors_are_retried_then_given_up_quietly() {
    let bench = Bench::new("flags-errors");
    let graph = FakeGraph::new(&[(ME, false)]);
    let flags = flags_of(&bench, &graph);
    quiet(&flags);
    graph.push(reply(502, &[], b"Bad Gateway"));
    graph.push(Err("连接被重置".to_string()));
    assert_eq!(flags.resolve_now(ME), Some(FLAG_NO));
    assert_eq!((graph.calls().len(), naps(&flags)), (4, vec![0.0, 1.0, 0.0, 2.0, 0.0, 0.0]));

    graph.forget();
    for _ in 0..FLAG_ATTEMPTS {
        graph.push(Err("网络不通".to_string()));
    }
    assert_eq!(flags.resolve_now(ME2), None);
    assert_eq!(graph.calls().len(), FLAG_ATTEMPTS as usize);
    graph.push(answer(json!({"data": {"account": {"address": canonical(ME), "name": ""}}})));
    graph.push(answer(json!({"data": {"isApiUser": null}}))); // 答非所问: 不猜
    assert_eq!(flags.resolve_now(OTHER), None);
    assert_eq!(flags.state(), ("ok", String::new())); // 零星的失败不算被拒绝
    assert!(flags.logs.all().is_empty());
    assert_eq!(stored(&bench), [ME]);
}

#[test]
fn failing_again_and_again_means_stop_trying() {
    let bench = Bench::new("flags-strikes");
    let graph = FakeGraph::new(&[(ME, true)]);
    let flags = flags_of(&bench, &graph);
    quiet(&flags);
    let broken = || answer(json!({"errors": [{"message": "Cannot query field \"isApiUser\" on type \"Query\"."}]}));
    let addresses: Vec<String> = (1..6).map(|index| format!("0x{index:040x}")).collect();
    for address in &addresses[..4] {
        graph.push(broken());
        assert_eq!(flags.resolve_now(address), None);
    }
    assert_eq!(graph.calls().len(), 4); // 这种错重试也没用: 每个地址只问了一次
    assert_eq!(flags.resolve_now(ME), Some(FLAG_YES)); // 中间成功过: 重新数
    for address in &addresses {
        assert_eq!(flags.state(), ("ok", String::new()));
        graph.push(broken());
        assert_eq!(flags.resolve_now(address), None);
    }
    let (state, reason) = flags.state();
    assert_eq!(state, "blocked"); // 连着五个都不行: 多半是接口变了, 别再一个个试
    assert!(reason.contains("接连失败"), "{reason}");
    assert!(reason.contains("Cannot query field"), "{reason}");
    let calls = graph.calls().len();
    assert_eq!(flags.resolve_now(ME2), None);
    assert_eq!(graph.calls().len(), calls);
    // 歇够了再试: 重新数, 偶然错一次不会马上又歇半小时; 又连着错五次才再歇
    bench.clock.advance(FLAG_REST + 1.0);
    let later: Vec<String> = (6..11).map(|index| format!("0x{index:040x}")).collect();
    for (count, address) in later.iter().enumerate() {
        assert_eq!(flags.state().0, "ok", "歇完以后第 {} 次出错之前", count + 1);
        graph.push(broken());
        assert_eq!(flags.resolve_now(address), None);
    }
    assert_eq!(flags.state().0, "blocked");
}

#[test]
fn results_from_the_browser_or_an_import_are_checked_and_stored() {
    let bench = Bench::new("flags-store");
    let graph = FakeGraph::default();
    let flags = flags_of(&bench, &graph);
    lookup(&flags, &[ME, OTHER]);
    assert_eq!(flags.store(&json!({ME: true, recased(ME2): false, STRANGER: null}), "import"), Ok(3));
    let imported = |flag: i64| (flag, "import".to_string(), bench.clock.get() as i64);
    let expected = [(ME.to_string(), imported(FLAG_YES)), (ME2.to_string(), imported(FLAG_NO)), (STRANGER.to_string(), imported(FLAG_NONE))];
    assert_eq!(known(&bench), IndexMap::from(expected));
    assert_eq!(queue(&flags), [OTHER]); // 已经知道了的不用再去查
    assert_eq!(flags.store(&json!({}), "browser"), Ok(0));
    assert_eq!(flags.store(&json!({ME: false}), "browser"), Ok(1)); // 后来的结果盖掉先前的
    let (flag, source, _) = known_of(&bench, ME);
    assert_eq!((flag, source.as_str()), (FLAG_NO, "browser"));
    // 导入的结果: 最近一次是什么时候、还剩几个(被后来查到的盖掉的不算)
    assert_eq!(bench.cache.flag_source("import").unwrap(), Some((bench.clock.get() as i64, 2)));
    assert_eq!(bench.cache.flag_source("auto").unwrap(), None);

    let too_many: serde_json::Map<String, Value> = (0..=MAX_FLAG_ITEMS).map(|index| (format!("0x{index:040x}"), json!(true))).collect();
    let bad = [
        Value::Null,
        json!([]),
        json!("x"),
        json!([[ME, true]]),
        json!({"0x123": true}),
        json!({format!("{ME}00"): true}),
        json!({ME: "是"}),
        json!({ME: 1}),
        json!({ME: 0}),
        json!({OTHER2: true, "nope": false}),
        Value::Object(too_many),
    ];
    for bad in &bad {
        assert!(matches!(flags.store(bad, "import"), Err(Fail::Bad(_))), "{}", head(&bad.to_string(), 80));
    }
    assert_eq!(known(&bench).len(), 3); // 有一条不对, 整批都不存
    assert!(graph.calls().is_empty());
}

#[test]
fn switched_off_means_cache_and_imports_only() {
    let bench = Bench::new("flags-off");
    let graph = FakeGraph::new(&[(ME, true)]);
    let flags = flags_with(&bench, &graph, false, 0.0);
    assert_eq!(flags.state().0, "off");
    flags.store(&json!({ME: true}), "import").unwrap();
    let answer = lookup(&flags, &[ME, ME2]);
    assert_eq!((&answer["flags"], &answer["pending"], &answer["state"]), (&json!({ME: FLAG_YES}), &json!(0), &json!("off")));
    assert!(queue(&flags).is_empty());
    flags.start();
    assert_eq!(workers(&flags), 0);
    assert_eq!(flags.resolve_now(ME2), None);
    assert!(graph.calls().is_empty());
    let imported = json!({"at": bench.clock.get() as i64, "count": 1}); // 导入过: 什么时候、有几个
    assert_eq!(flags.summary().unwrap(), json!({"state": "off", "reason": flags.state().1, "known": 1, "api": [ME], "human": [], "imported": imported}));
}

#[test]
fn queue_is_bounded_and_newest_requests_go_first() {
    let bench = Bench::new("flags-queue");
    let flags = flags_of(&bench, &FakeGraph::default());
    let addresses: Vec<String> = (1..FLAG_QUEUE + 51).map(|index| format!("0x{index:040x}")).collect();
    flags.lookup(&addresses[..FLAG_QUEUE]).unwrap();
    flags.lookup(&addresses[FLAG_QUEUE..]).unwrap(); // 后来的 50 个把最早排的 50 个里排在最后的挤掉
    let (queue, queued, spelling, _) = flags.peek();
    assert_eq!(queue.len(), FLAG_QUEUE);
    assert_eq!(queue[..51], [&addresses[FLAG_QUEUE..], &addresses[..1]].concat());
    assert_eq!(queue.last(), Some(&addresses[FLAG_QUEUE - 51]));
    assert_eq!((queued.len(), spelling.len()), (FLAG_QUEUE, FLAG_QUEUE));
}

#[test]
fn stopping_interrupts_the_waiting() {
    let bench = Bench::new("flags-stop");
    let graph = FakeGraph::new(&[(ME, true)]);
    let flags = flags_with(&bench, &graph, true, 60.0); // 每个请求前要歇 60 秒
    flags.start();
    lookup(&flags, &[ME]);
    wait_for(|| !flags.peek().3.is_empty());
    flags.stop();
    // 后台线程不留句柄, 没法 join: 等它们都退出(见 workers), 最多等 5 秒
    assert!(wait_up_to(5.0, || workers(&flags) == 0), "后台线程没有停下来");
    assert!(graph.calls().is_empty());
    assert!(known(&bench).is_empty());
}

#[test]
fn an_unexpected_crash_is_logged_and_the_workers_go_on() {
    /// 一问就中断(panic)的网站接口: 代码里意料之外的毛病。
    struct Exploding;

    impl Poster for Exploding {
        fn post(&self, _: &str, _: &[u8], _: &[(&str, &str)], _: f64) -> Result<HttpReply, String> {
            panic!("意料之外")
        }
    }

    let bench = Bench::new("flags-crash");
    let logs = Lines::default();
    let mut users = ApiUsers::new(bench.cache.clone(), bench.clock.clock(), true, Some(Box::new(Exploding)), logs.log());
    users.pause = 0.0;
    let flags = Flags { users: Arc::new(users), logs };
    flags.start();
    let complaints = |flags: &Flags| flags.logs.all().iter().filter(|line| line.contains("查 API 用户标记时出错") && line.contains("意料之外")).count();
    lookup(&flags, &[ME]);
    wait_for(|| complaints(&flags) == 1 && flags.peek().3.is_empty()); // 说在运行窗口里; 这个地址也放下了, 不会一直算"正在查"
    assert_eq!(workers(&flags), FLAG_WORKERS); // 线程都还在
    lookup(&flags, &[ME2]);
    wait_for(|| complaints(&flags) == 2);
    assert!(known(&bench).is_empty());
}
