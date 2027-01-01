//! 对手方的测试: 一个地址一天里和谁成交过、和某一个对手逐轮的往来; 按需一批批去拉, 拉过的只读缓存;
//! 没拉成的轮次怎么告诉页面、什么时候再试。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{json, Value};

use super::page::{page, run_node};
use super::support::*;
use crate::rounds::p;
use crate::web::versus::{level_ev, Versus, Want};
use crate::web::{level_fields, meeting_fields, round_peer_fields, versus_fields, SharedApi, LEVEL_EV_FIELDS, VERSUS_RETRY};

/// ME 在第一轮(7 号市场)的四笔成交(外加一笔和它无关的), 都在开盘后第 60 ~ 100 秒。
fn pair_events(winner: Option<&'static str>) -> Vec<Value> {
    let market = || make_market(7, MIDNIGHT, winner);
    vec![
        taker_buy_at(market(), ME, UP, "100", "0.5", &at(60)), // 吃 OTHER 的卖单
        make_match_at(market(), leg(ME, "buy", UP, "100", "0.6", &d("1.2")), vec![free(OTHER2, "buy", DOWN, "100", "0.4")], &at(70)), // 互补撮合
        make_match_at(
            market(),
            leg(ME, "sell", UP, "30", "0.7", &d("0.1")), // 一笔吃到两个人的买单
            vec![free(OTHER, "buy", UP, "10", "0.72"), free(OTHER2, "buy", UP, "20", "0.69")],
            &at(80),
        ),
        make_match_at(market(), leg(ME2, "buy", DOWN, "40", "0.25", &d("0.5")), vec![free(ME, "sell", DOWN, "40", "0.25")], &at(100)), // ME 的挂单被 ME2 吃掉
        taker_buy_from(market(), ME2, UP, "5", "0.5", OTHER2, &at(90)), // 和 ME 无关
    ]
}

/// 每个测试的开场: 12 月 3 日的头两轮, 排行榜的缓存里有, 接口也查得到它们的成交。
struct Desk {
    bench: Bench,
    api: Arc<Remote>,
    /// 开始时间 -> 排行榜缓存这一轮时的成交
    events: HashMap<i64, Vec<Value>>,
}

impl Desk {
    fn new(name: &str) -> Desk {
        let mut desk = Desk { bench: Bench::new(name), api: Arc::new(Remote(RwLock::new(FakeApi::new()))), events: HashMap::new() };
        desk.add_round(MIDNIGHT, pair_events(Some("Up"))); // ME 和 OTHER、OTHER2、ME2 都成交过
        // ME 买了 OTHER 的 100 份 Up, 结果 Down 赢
        desk.add_round(MIDNIGHT + 300, round_events(MIDNIGHT + 300, &Trade { winner: Some("Down"), ..Trade::default() }));
        desk
    }

    /// 排行榜的缓存里有这一轮, 接口也查得到这一轮的成交。
    fn add_round(&mut self, start: i64, events: Vec<Value>) {
        settle_events(&self.bench.cache, start, events.clone());
        self.set_round(start, events.clone());
        self.events.insert(start, events);
    }

    /// 接口里某一轮的成交换成这些(排行榜的缓存不动)。
    fn set_round(&self, start: i64, events: Vec<Value>) {
        self.api.0.read().unwrap().set_round(start, events);
    }

    /// 从现在起, 拉这一轮的成交一律报错。
    fn fail(&self, start: i64, status: u16) {
        self.api.0.write().unwrap().fail.insert(slug_of(start), status);
    }

    /// 接口恢复正常。
    fn heal(&self) {
        self.api.0.write().unwrap().fail.clear();
    }

    /// 联网的对手方看板: 两个线程去拉, 页面每问一次最多等 10 秒。
    fn versus(&self) -> Board {
        self.board(Some(self.api.clone()))
    }

    /// 没联网的: 只有缓存可读。
    fn offline(&self) -> Board {
        self.board(None)
    }

    /// 一块新的看板(相当于看板重启了一次), 用给的接口。
    fn board(&self, api: Option<SharedApi>) -> Board {
        let lines = Lines::default();
        let mut versus = Versus::new(self.bench.engine(), api, 2, lines.log());
        versus.wait = 10.0;
        Board { versus, lines }
    }

    /// 假接口收到的每一次请求: (路径, 参数)。
    fn calls(&self) -> Vec<(String, Vec<(String, String)>)> {
        self.api.0.read().unwrap().calls()
    }

    /// 路径以 prefix 开头的请求有几次。
    fn count(&self, prefix: &str) -> usize {
        self.api.0.read().unwrap().count(prefix)
    }

    /// 各次请求是替哪个地址拉的(signerAddress 参数)。
    fn signers(&self) -> Vec<Option<String>> {
        let signer = |params: Vec<(String, String)>| params.into_iter().find(|(key, _)| key == "signerAddress").map(|(_, value)| value);
        self.calls().into_iter().map(|(_, params)| signer(params)).collect()
    }
}

/// 一块对手方看板, 连同它在运行窗口里说的话。测试结束时(哪怕是断言没过)让它的线程收工。
struct Board {
    versus: Versus,
    lines: Lines,
}

impl Board {
    /// 这个地址在某一天的对手方。
    fn on(&self, date: Date, address: &str) -> Value {
        self.versus.day(date, address, None, false, Default::default()).unwrap()
    }

    /// 这个地址在 12 月 3 日的对手方。
    fn day(&self, address: &str) -> Value {
        self.on(day(), address)
    }

    /// 同上, 但页面只是来看进度的。
    fn brief(&self, address: &str) -> Value {
        self.versus.day(day(), address, None, true, Default::default()).unwrap()
    }

    /// 这个地址在 12 月 3 日和某一个对手逐轮的往来。
    fn peer(&self, address: &str, peer: &str) -> Value {
        self.versus.day(day(), address, Some(peer), false, Default::default()).unwrap()
    }

    /// 这个地址在 12 月 3 日、只算 `[从, 到)` 里开始的轮次(近 24 小时用)的对手方; 给了 peer 就是和它逐轮的往来。
    fn within(&self, address: &str, peer: Option<&str>, window: (i64, i64)) -> Value {
        self.versus.day(day(), address, peer, false, Want { window: Some(window), ..Want::default() }).unwrap()
    }

    /// 这个地址在某一轮里的对手方。
    fn round(&self, start: i64, address: &str) -> Value {
        self.versus.round(start, address).unwrap()
    }

    /// 这个地址在 12 月 3 日按价位的账(地址页的"按价位的盈亏"); peek: 只看缓存里有的。
    fn levels(&self, address: &str, peek: bool) -> Value {
        self.versus.day(day(), address, None, true, Want { levels: true, levels_only: true, peek, ..Want::default() }).unwrap()
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.versus.stop();
    }
}

/// 页面拿到的明细。
fn rows(info: &Value) -> &Vec<Value> {
    info["rows"].as_array().unwrap_or_else(|| panic!("没有带明细: {info}"))
}

/// 每一行明细的前几项。
fn heads(info: &Value, count: usize) -> Vec<Value> {
    rows(info).iter().map(|line| Value::from(&line.as_array().unwrap()[..count])).collect()
}

/// 页面看到的出错原因(没有就是空的)。
fn reason(info: &Value) -> &str {
    info["error"].as_str().unwrap_or_default()
}

#[test]
fn counterparties_of_a_day() {
    let desk = Desk::new("versus-day");
    let board = desk.versus();
    let info = board.day(ME);
    assert_eq!(json!([info["date"], info["address"], info["online"]]), json!(["2026-12-03", ME, true]));
    assert_eq!(
        json!([info["rounds"], info["done"], info["pending"], info["failed"], info["mismatch"], info["error"]]),
        json!([2, 2, 0, 0, 0, null])
    );
    assert_eq!(info["fields"], json!(versus_fields()));
    // 成交额大的在前
    // 地址, 遇到几轮, 成交几笔, ME 吃单额, ME 挂单额, ME 买入额, 份数, ME 的输赢, 最近一笔的时间, 最早一笔的时间, 赢了几轮, 输了几轮
    // (OTHER 两轮都是开盘后第 60 秒第一笔: 最早的是第一轮的; 第一轮赢它 47.2、第二轮输它 50: 赢 1 轮输 1 轮)
    let expected = json!([
        [OTHER, 2, 3, usd("107.2"), 0, usd("100"), usd("210"), usd("47.2") - usd("50"), MIDNIGHT + 360, MIDNIGHT + 60, 1, 1],
        [OTHER2, 1, 2, usd("73.8"), 0, usd("60"), usd("120"), usd("33.8"), MIDNIGHT + 80, MIDNIGHT + 70, 1, 0],
        [ME2, 1, 1, 0, usd("10"), 0, usd("40"), usd("10"), MIDNIGHT + 100, MIDNIGHT + 100, 1, 0],
    ]);
    assert_eq!(info["rows"], expected);
    // 对手 × 钟点(热力图用): 成交额大的对手在前, 不算它自己, 只列有成交的钟点; 两轮都在 0 点那个小时
    assert_eq!(info["hourlyFields"], json!(["hour", "usd", "edge", "rounds"]));
    assert_eq!(
        info["hourly"],
        json!([
            [OTHER, [[0, usd("107.2"), usd("47.2") - usd("50"), 2]]],
            [OTHER2, [[0, usd("73.8"), usd("33.8"), 1]]],
            [ME2, [[0, usd("10"), usd("10"), 1]]],
        ])
    );

    // 这些轮次里这个地址自己的合计(页面拿它和上面的数字对账)
    let ranking = desk.bench.day_data(&desk.bench.engine());
    let mine = ranking["rows"].as_array().unwrap().iter().find(|line| line[0] == ME).unwrap();
    assert_eq!(info["covered"]["volume"], json!(usd("141") + usd("50")));
    let traded = |line: &Value| line[versus("taker_usd")].as_i64().unwrap() + line[versus("maker_usd")].as_i64().unwrap();
    assert_eq!(info["covered"]["volume"], json!(rows(&info).iter().map(traded).sum::<i64>()));
    assert_eq!(
        json!([info["covered"]["pnl"], info["covered"]["fees"], info["covered"]["rebates"]]),
        json!([mine[row("pnl")], mine[row("fees")], mine[row("rebates")]])
    );
    assert_eq!(desk.signers(), [Some(ME.to_string()), Some(ME.to_string())]); // 只要它自己的成交

    let again = board.day(&recased(ME)); // 地址大小写无所谓; 拉过的轮次不再请求接口
    assert_eq!(json!([again["rows"], again["done"]]), json!([info["rows"], 2]));
    assert_eq!(desk.versus().day(ME)["rows"], info["rows"]); // 重启以后也是直接读缓存
    assert_eq!(desk.count("/orders/matches"), 2);
}

#[test]
fn one_counterparty_round_by_round() {
    let desk = Desk::new("versus-peer");
    let board = desk.versus();
    let info = board.peer(ME, &recased(OTHER));
    assert_eq!(json!([info["peer"], info["fields"], info["done"]]), json!([recased(OTHER), meeting_fields(), 2]));
    let expected = json!([
        [MIDNIGHT, 2, usd("57.2"), 0, usd("50"), usd("110"), usd("47.2"), 60, 80],
        [MIDNIGHT + 300, 1, usd("50"), 0, usd("50"), usd("100"), -usd("50"), 60, 60],
    ]);
    assert_eq!(info["rows"], expected);
    assert_eq!(board.peer(ME, ME2)["rows"], json!([[MIDNIGHT, 1, 0, usd("10"), 0, usd("40"), usd("10"), 100, 100]]));
    assert_eq!(board.peer(ME, STRANGER)["rows"], json!([]));
    // 从对手那边看同一天: 输赢正好相反
    let theirs = board.peer(OTHER, ME);
    let edges: Vec<Value> = rows(&theirs).iter().map(|line| line[1 + p::EDGE].clone()).collect();
    assert_eq!(edges, [json!(-usd("47.2")), json!(usd("50"))]);
}

/// 只看一轮: 每个对手一行(这一轮的各项原样给, 连首末成交时间), 它赢得多的在前; 只拉这一轮; 进度只算这一轮;
/// 它没成交的轮次、别的日子的轮次是空的; 拉过的以后直接读, 和看一整天的共用。
#[test]
fn counterparties_of_one_round() {
    let desk = Desk::new("versus-round");
    let board = desk.versus();
    let info = board.round(MIDNIGHT, &recased(ME));
    assert_eq!(json!([info["date"], info["start"], info["fields"]]), json!(["2026-12-03", MIDNIGHT, round_peer_fields()]));
    assert_eq!(json!([info["rounds"], info["done"], info["pending"], info["failed"], info["mismatch"]]), json!([1, 1, 0, 0, 0]));
    // 地址, 笔数, ME 吃单额, ME 挂单额, ME 买入额, 份数, ME 的输赢, 首笔、末笔距开盘的秒数: 赢得多的在前
    assert_eq!(
        info["rows"],
        json!([
            [OTHER, 2, usd("57.2"), 0, usd("50"), usd("110"), usd("47.2"), 60, 80],
            [OTHER2, 2, usd("73.8"), 0, usd("60"), usd("120"), usd("33.8"), 70, 80],
            [ME2, 1, 0, usd("10"), 0, usd("40"), usd("10"), 100, 100],
        ])
    );
    // 这一轮它自己的账(页面拿对手的输赢合计和它对账)
    let ranking = desk.bench.engine().address_days(day(), &[ME.to_string()]).unwrap();
    let mine = ranking[&ME.to_lowercase()].iter().find(|record| record[0] == MIDNIGHT).unwrap().clone();
    assert_eq!(json!([info["covered"]["pnl"], info["covered"]["volume"]]), json!([mine[1 + crate::rounds::f::PNL], usd("141")]));
    assert_eq!(desk.count("/orders/matches"), 1, "只拉了这一轮");
    // 输了的那一轮: 输得多的在后
    let lost = board.round(MIDNIGHT + 300, ME);
    assert_eq!(lost["rows"], json!([[OTHER, 1, usd("50"), 0, usd("50"), usd("100"), -usd("50"), 60, 60]]));
    // 看一整天的时候不再拉这两轮
    assert_eq!(rows(&board.day(ME)).len(), 3);
    assert_eq!(desk.count("/orders/matches"), 2);
    // 它没成交的轮次、还没有的轮次: 空的, 不去问接口
    for start in [MIDNIGHT + 600, MIDNIGHT - 86400] {
        let none = board.round(start, ME);
        assert_eq!(json!([none["rounds"], none["done"], none["pending"], none["failed"], none["rows"]]), json!([0, 0, 0, 0, []]));
    }
    assert_eq!(board.round(MIDNIGHT, STRANGER)["rows"], json!([]));
    assert_eq!(desk.count("/orders/matches"), 2);
    // 离线: 拉过的照样有, 没拉过的算暂时拉不了
    let other = Desk::new("versus-round-offline");
    let offline = other.offline();
    let info = offline.round(MIDNIGHT, ME);
    assert_eq!(json!([info["online"], info["rounds"], info["done"], info["failed"], info["rows"]]), json!([false, 1, 0, 1, []]));
    assert_eq!(desk.offline().round(MIDNIGHT, ME)["rows"].as_array().unwrap().len(), 3);
}

/// 近 24 小时从一天的中间开始: 只算、也只拉这一段时间里开始的轮次(起点算、终点不算), 对手、钟点、逐轮往来、
/// 它自己的合计都跟着; 之后看整天的补上别的轮次, 再看这一段还是原来的数。
#[test]
fn a_time_window_counts_and_fetches_only_the_rounds_inside_it() {
    let mut desk = Desk::new("versus-window");
    for start in [MIDNIGHT + 600, MIDNIGHT + 3600] {
        desk.add_round(start, round_events(start, &Trade::default())); // ME 买了 OTHER 的 100 份 Up, Up 赢
    }
    let board = desk.versus();
    let window = (MIDNIGHT + 300, MIDNIGHT + 3600); // 第一轮在起点前; 1 点那一轮正好在终点上, 不算
    let part = board.within(ME, None, window);
    assert_eq!(json!([part["rounds"], part["done"], part["pending"], part["failed"]]), json!([2, 2, 0, 0]));
    // OTHER2、ME2 只在第一轮碰到过: 这里没有它们
    assert_eq!(part["rows"], json!([[OTHER, 2, 2, usd("100"), 0, usd("100"), usd("200"), 0, MIDNIGHT + 660, MIDNIGHT + 360, 1, 1]]));
    assert_eq!(part["hourly"], json!([[OTHER, [[0, usd("100"), 0, 2]]]]));
    let records = desk.bench.engine().address_days(day(), &[ME.to_string()]).unwrap();
    let inside = records[&ME.to_lowercase()].iter().filter(|record| (window.0..window.1).contains(&record[0]));
    let pnl: i64 = inside.map(|record| record[1 + crate::rounds::f::PNL]).sum();
    assert_eq!(json!([part["covered"]["volume"], part["covered"]["pnl"]]), json!([usd("100"), pnl]));
    assert_eq!(desk.count("/orders/matches"), 2, "这一段以外的轮次不去拉");

    let starts = |info: &Value| -> Vec<Value> { rows(info).iter().map(|line| line[0].clone()).collect() };
    assert_eq!(starts(&board.within(ME, Some(OTHER), window)), [json!(MIDNIGHT + 300), json!(MIDNIGHT + 600)]);
    assert_eq!(board.within(ME, Some(ME2), window)["rows"], json!([]));
    assert_eq!(desk.count("/orders/matches"), 2);

    let whole = board.day(ME);
    assert_eq!(json!([whole["rounds"], whole["done"]]), json!([4, 4]));
    assert_eq!(heads(&whole, 2), [json!([OTHER, 4]), json!([OTHER2, 1]), json!([ME2, 1])]);
    assert_eq!(desk.count("/orders/matches"), 4, "看整天时只补没拉过的那两轮");
    assert_eq!(board.within(ME, None, window)["rows"], part["rows"]);
    // 这一段不在这一天里: 空的, 不去问接口
    let none = board.within(ME, None, (MIDNIGHT - 7200, MIDNIGHT));
    assert_eq!(json!([none["rounds"], none["done"], none["rows"], none["covered"]["volume"]]), json!([0, 0, [], 0]));
    assert_eq!(desk.count("/orders/matches"), 4);
}

#[test]
fn address_without_trades() {
    let desk = Desk::new("versus-no-trades");
    let info = desk.versus().day(STRANGER);
    assert_eq!(
        json!([info["rounds"], info["done"], info["pending"], info["failed"], info["rows"], info["error"]]),
        json!([0, 0, 0, 0, [], null])
    );
    assert_eq!(info["covered"], json!({"volume": 0, "pnl": 0, "fees": 0, "rebates": 0}));
    let other_day = desk.versus().on(day().yesterday().unwrap(), ME);
    assert_eq!(json!([other_day["rounds"], other_day["rows"]]), json!([0, []]));
    assert!(desk.calls().is_empty());
}

#[test]
fn rounds_are_fetched_a_batch_at_a_time() {
    let mut desk = Desk::new("versus-batches");
    desk.add_round(MIDNIGHT + 600, round_events(MIDNIGHT + 600, &Trade { winner: Some("Up"), ..Trade::default() }));
    let mut board = desk.versus();
    board.versus.batch = 1;
    let first = board.brief(ME); // 页面只是来看进度的: 没拉完就不带明细
    assert_eq!(
        json!([first["rounds"], first["done"], first["pending"], first["failed"], first["rows"]]),
        json!([3, 1, 2, 0, null])
    );
    assert_eq!(first["covered"]["volume"], json!(usd("141")));
    let second = board.day(ME); // 要明细: 先给已经拉到的
    assert_eq!(json!([second["done"], second["pending"]]), json!([2, 1]));
    assert_eq!(heads(&second, 2), [json!([OTHER, 2]), json!([OTHER2, 1]), json!([ME2, 1])]);
    let third = board.brief(ME);
    assert_eq!(json!([third["done"], third["pending"], third["error"]]), json!([3, 0, null]));
    assert_eq!(heads(&third, 3)[0], json!([OTHER, 3, 4])); // 拉完了: 只问进度也带上明细
    assert_eq!(desk.count("/orders/matches"), 3);
}

#[test]
fn offline_board_only_shows_what_was_fetched_before() {
    let desk = Desk::new("versus-offline");
    let offline = desk.offline();
    let info = offline.day(ME);
    assert_eq!(
        json!([info["online"], info["rounds"], info["done"], info["pending"], info["failed"], info["rows"], info["error"]]),
        json!([false, 2, 0, 0, 2, [], null])
    );
    desk.versus().day(ME); // 联网的时候查过一次
    let info = desk.offline().day(ME);
    assert_eq!(json!([info["online"], info["done"], info["failed"], rows(&info).len()]), json!([false, 2, 0, 3]));
    offline.versus.stop(); // 没有线程在跑也能正常关掉
}

#[test]
fn failed_rounds_are_reported_and_retried_later() {
    let desk = Desk::new("versus-failed");
    desk.fail(MIDNIGHT, 500);
    let board = desk.versus();
    let info = board.day(ME);
    assert_eq!(json!([info["done"], info["pending"], info["failed"], info["error"]]), json!([1, 0, 1, "boom"]));
    assert_eq!(heads(&info, 2), [json!([OTHER, 1])]); // 拉到的那一轮照样给
    board.day(ME);
    assert_eq!(desk.count("/orders/matches"), 2); // 刚失败过: 先不重试
    desk.heal();
    desk.bench.clock.advance(VERSUS_RETRY + 1.0);
    let info = board.day(ME);
    assert_eq!(json!([info["done"], info["pending"], info["failed"], info["error"]]), json!([2, 0, 0, null]));
    assert_eq!(desk.count("/orders/matches"), 3);
}

#[test]
fn rejected_api_key_stops_the_fetching() {
    let desk = Desk::new("versus-rejected");
    desk.fail(MIDNIGHT, 401);
    desk.fail(MIDNIGHT + 300, 401);
    let board = desk.versus();
    let info = board.brief(ME);
    assert_eq!(
        json!([info["done"], info["pending"], info["failed"], info["error"], info["rows"]]),
        json!([0, 0, 2, "boom", []])
    );
    desk.heal();
    desk.bench.clock.advance(VERSUS_RETRY + 1.0);
    board.day(ME);
    board.day(OTHER);
    assert_eq!(desk.count("/orders/matches"), 2); // Key 不被接受: 不再一轮轮去试(重启看板后才会再试)
}

#[test]
fn unsettled_answers_and_crashes_are_failures_not_data() {
    let desk = Desk::new("versus-unsettled");
    desk.set_round(MIDNIGHT, pair_events(None)); // 接口这时说这一轮还没结算: 输赢算不出来, 不能存
    let board = desk.versus();
    let info = board.day(ME);
    assert_eq!(json!([info["done"], info["failed"]]), json!([1, 1]));
    assert!(reason(&info).contains("还没有结算"), "{info}");
    let mut stored: Vec<i64> = desk.bench.cache.get_pairs(SERIES, ME, &[MIDNIGHT, MIDNIGHT + 300]).unwrap().keys().copied().collect();
    stored.sort_unstable();
    assert_eq!(stored, [MIDNIGHT + 300]);

    desk.set_round(MIDNIGHT, Vec::new()); // 接口什么都没返回: 也不能当成"这一轮没有对手"
    desk.bench.clock.advance(VERSUS_RETRY + 1.0);
    let info = board.day(ME);
    assert_eq!(json!([info["done"], info["failed"]]), json!([1, 1]));
    assert!(reason(&info).contains("没有返回"), "{info}");

    // 代码里意料之外的毛病(这里是接口那一层一问就中断): 算没拉成, 不会一直卡在"正在拉"
    let crashed = desk.board(Some(Tripwire::new(Arc::new(FakeApi::new()))));
    let info = crashed.day(OTHER2);
    assert_eq!(json!([info["rounds"], info["done"], info["failed"]]), json!([1, 0, 1]));
    assert!(reason(&info).contains("处理出错"), "{info}");
    // 详情记在运行窗口里(这边没有异常的类名, 看中断时留下的那句话)
    assert!(crashed.lines.all().iter().any(|line| line.contains("意料之外")), "{}", crashed.lines.joined());
}

#[test]
fn trades_that_no_longer_match_the_board_are_flagged() {
    let desk = Desk::new("versus-mismatch");
    let late = taker_buy_from(make_market(1001, MIDNIGHT + 300, Some("Down")), ME, DOWN, "10", "0.4", OTHER2, &iso(MIDNIGHT + 390));
    let mut events = desk.events[&(MIDNIGHT + 300)].clone();
    events.push(late);
    desk.set_round(MIDNIGHT + 300, events); // 排行榜缓存这一轮时还没有这一笔
    let info = desk.versus().day(ME);
    assert_eq!(json!([info["done"], info["mismatch"], info["error"]]), json!([2, 1, null]));
    let met: BTreeMap<&str, i64> = rows(&info).iter().map(|line| (line[0].as_str().unwrap(), line[1].as_i64().unwrap())).collect();
    assert_eq!(met, BTreeMap::from([(OTHER, 2), (OTHER2, 2), (ME2, 1)]));
}

#[test]
fn stopping_cancels_the_rest() {
    let desk = Desk::new("versus-stopping");
    let board = desk.versus();
    board.versus.stop();
    let info = board.day(ME); // 正在退出: 不再去拉, 也不报错
    assert_eq!(json!([info["done"], info["rows"]]), json!([0, []]));
    assert!(desk.calls().is_empty());
}

/// 这一轮后来重拉过(收盘后又冒出来成交, 排行记录变了): 以前照着旧记录拉的对手方数据作废, 重新拉;
/// 同一个回答里的合计和对手明细对得上。旧版本存的(没带照着的记录)按成交额、份数对不对得上来认。
#[test]
fn a_round_fetched_again_drops_its_old_counterparties() {
    let mut desk = Desk::new("versus-refetched");
    let board = desk.versus();
    let first = board.round(MIDNIGHT + 300, ME);
    assert_eq!(heads(&first, 4), [json!([OTHER, 1, 50_000_000, 0])]);
    let asked = desk.count("/orders/matches");

    // 还是那份记录: 直接读存着的, 不再拉; 装作旧版本存的(没带记录)也一样认
    board.round(MIDNIGHT + 300, ME);
    desk.bench.cache.drop_pair_basis(SERIES, ME, MIDNIGHT + 300);
    assert_eq!(heads(&board.round(MIDNIGHT + 300, ME), 4), [json!([OTHER, 1, 50_000_000, 0])]);
    assert_eq!(desk.count("/orders/matches"), asked, "记录没变就不重拉");

    // 收盘后又冒出来一笔: ME 又吃了 OTHER 40 份 Up @0.50; 排行榜那边重拉了这一轮
    let late = taker_buy_from(make_market(1001, MIDNIGHT + 300, Some("Down")), ME, UP, "40", "0.5", OTHER, &iso(MIDNIGHT + 305));
    let mut events = desk.events[&(MIDNIGHT + 300)].clone();
    events.push(late);
    desk.add_round(MIDNIGHT + 300, events);
    let again = board.round(MIDNIGHT + 300, ME);
    assert_eq!(heads(&again, 4), [json!([OTHER, 2, 70_000_000, 0])], "按新的记录重新拉了");
    assert_eq!(json!([again["done"], again["pending"], again["mismatch"]]), json!([1, 0, 0]));
    assert_eq!(again["covered"]["volume"], json!(70_000_000), "合计和对手明细是同一份");
    assert!(desk.count("/orders/matches") > asked);
    // 看一整天的时候也是新的那份
    let whole = board.day(ME);
    let other = rows(&whole).iter().find(|line| line[0] == OTHER).unwrap();
    assert_eq!(other[1], json!(2), "OTHER: 在两轮里遇到");

    // 旧版本存的、和现在的记录对不上的: 也作废重拉
    desk.bench.cache.drop_pair_basis(SERIES, ME, MIDNIGHT + 300);
    let mut more = desk.events[&(MIDNIGHT + 300)].clone();
    more.push(taker_buy_from(make_market(1001, MIDNIGHT + 300, Some("Down")), ME, UP, "10", "0.5", OTHER, &iso(MIDNIGHT + 306)));
    desk.add_round(MIDNIGHT + 300, more);
    assert_eq!(heads(&board.round(MIDNIGHT + 300, ME), 4), [json!([OTHER, 3, 75_000_000, 0])]);
}

/// 旧版本存的对手方数据怎么认: 各个对手的成交额、份数加起来和排行记录一样(允许四舍五入差几个百万分之一)。
#[test]
fn legacy_counterparty_rows_are_checked_by_volume_and_shares() {
    use crate::rounds::{f, FIELDS};
    let mut record = vec![0i64; FIELDS.len()];
    record[f::BUY_A] = 50_000_000;
    record[f::BUY_SHARES_A] = 100_000_000;
    let mut pairs = crate::rounds::Stats::new();
    pairs.insert(OTHER.to_string(), vec![1, 30_000_001, 0, 30_000_001, 60_000_000, 0, 1, 1]);
    pairs.insert(OTHER2.to_string(), vec![1, 19_999_999, 0, 19_999_999, 40_000_000, 0, 1, 1]);
    assert!(crate::web::versus::legacy_matches(&pairs, &record));
    record[f::BUY_A] += 20_000_000; // 后来又成交了 20
    assert!(!crate::web::versus::legacy_matches(&pairs, &record));
    record[f::BUY_A] -= 20_000_000;
    record[f::BUY_SHARES_A] += 40_000_000;
    assert!(!crate::web::versus::legacy_matches(&pairs, &record));
}

/// 按价位的账: 一轮里 ME 在每个价位、每个方向买卖了多少, 拿到结算值多少(和对手方是同一次拉下来的, 不多请求)。
/// 吃单买: 吃到同方向的卖单按卖单的价, 吃到互补方向的买单按 1 − 它的价; 一笔吃到两个价位的各算各的; 挂单被吃到的按挂单价。
#[test]
fn price_levels_of_a_round_and_a_day() {
    let desk = Desk::new("versus-levels");
    let board = desk.versus();
    let info = board.round(MIDNIGHT, ME);
    assert_eq!(info["levelFields"], json!(level_fields()));
    assert_eq!(info["levelsDone"], json!(1));
    // 价位(千分之一), 方向(0 Up / 1 Down), 买(1)卖(0), 轮数, 笔数, 份数, 金额, 结算时值多少, 其中吃单的份数; 价高的在前。Up 赢
    assert_eq!(
        info["levels"],
        json!([
            [720, 0, 0, 1, 1, usd("10"), usd("7.2"), usd("10"), usd("10")],
            [690, 0, 0, 1, 1, usd("20"), usd("13.8"), usd("20"), usd("20")],
            [600, 0, 1, 1, 1, usd("100"), usd("60"), usd("100"), usd("100")],
            [500, 0, 1, 1, 1, usd("100"), usd("50"), usd("100"), usd("100")],
            [250, 1, 0, 1, 1, usd("40"), usd("10"), 0, 0],
        ])
    );
    // 各价位的输赢(买: 值多少 − 花了多少; 卖: 收了多少 − 值多少)加起来, 和对各个对手的输赢合计一样
    let edge = |rows: &Value, buy: usize, usd_at: usize, worth: usize| -> i64 {
        rows.as_array().unwrap().iter().map(|line| {
            let (usd, worth) = (line[usd_at].as_i64().unwrap(), line[worth].as_i64().unwrap());
            if line[buy] == json!(1) { worth - usd } else { usd - worth }
        }).sum()
    };
    let at = round_peer_fields().iter().position(|field| *field == "edge").unwrap();
    let peers: i64 = rows(&info).iter().map(|line| line[at].as_i64().unwrap()).sum();
    assert_eq!(edge(&info["levels"], 2, 6, 7), peers);
    assert_eq!(peers, usd("91"));
    assert_eq!(desk.count("/orders/matches"), 1);

    // 一整天(两轮, 第二轮又在 0.50 买了 100 份 Up, 结果 Down 赢): 一样的价位合成一行, 写着在几轮里有
    let day = board.levels(ME, false);
    assert_eq!(json!([day["rounds"], day["levelsDone"], day["pending"], day["rows"]]), json!([2, 2, 0, null]), "只要按价位的账: 不带每个对手的明细");
    assert_eq!(day["levels"][3], json!([500, 0, 1, 2, 2, usd("200"), usd("100"), usd("100"), usd("200")]));
    // 不分方向时的轮数: [价位, 买卖, 轮数]
    assert_eq!(day["levelRounds"], json!([[720, 0, 1], [690, 0, 1], [600, 1, 1], [500, 1, 2], [250, 0, 1]]));
    assert_eq!(day["levels"].as_array().unwrap().len(), 5);
    // 这几轮它自己的合计(页面拿净盈亏减各价位的输赢, 写成"手续费、返佣的影响": 有的手续费按份额收, 不能直接拿手续费那一项去减)
    assert_eq!(edge(&day["levels"], 2, 6, 7), usd("91") - usd("50"));
    assert_eq!(day["levelsCovered"], board.day(ME)["covered"], "和对手方那边算的是同一批轮次");
    assert_eq!(desk.count("/orders/matches"), 2);
}

/// 地址页的"按成交价位的盈亏"看近 24 小时: 只数、也只拉这一段时间里开始的轮次, 每个价位的份数和盈亏、对账用的净盈亏、
/// 预期对实际都跟着; 只看缓存(peek)的也一样。之后看整天的补上别的轮次, 再看这一段还是原来的数。
#[test]
fn price_levels_follow_the_time_window() {
    let mut desk = Desk::new("versus-levels-window");
    for start in [MIDNIGHT + 600, MIDNIGHT + 3600] {
        desk.add_round(start, round_events(start, &Trade::default())); // ME 在 0.50 买了 100 份 Up, Up 赢
    }
    let board = desk.versus();
    let window = (MIDNIGHT + 300, MIDNIGHT + 3600); // 第一轮在起点前; 1 点那一轮正好在终点上, 不算
    let ask = |peek: bool| board.versus.day(day(), ME, None, true, Want { window: Some(window), levels: true, levels_only: true, peek }).unwrap();
    let before = ask(true);
    assert_eq!(json!([before["rounds"], before["levelsDone"], before["pending"], before["levels"]]), json!([2, 0, 0, []]));
    assert_eq!(desk.count("/orders/matches"), 0, "只看缓存的不去拉");

    let part = ask(false);
    assert_eq!(json!([part["rounds"], part["levelsDone"], part["pending"], part["failed"], part["rows"]]), json!([2, 2, 0, 0, null]));
    // 0:05 那轮押错了、0:10 那轮押对了, 都是 0.50 买 100 份 Up; 第一轮在 0.72、0.69、0.60、0.25 的都不在这里
    assert_eq!(part["levels"], json!([[500, 0, 1, 2, 2, usd("200"), usd("100"), usd("100"), usd("200")]]));
    assert_eq!(part["levelRounds"], json!([[500, 1, 2]]));
    let at = |name: &str| LEVEL_EV_FIELDS.iter().position(|field| *field == name).unwrap();
    let total = &part["levelEv"]["all"]["total"];
    assert_eq!(json!([total[at("rounds")], total[at("shares")], total[at("usd")], total[at("worth")]]), json!([2, usd("200"), usd("100"), usd("100")]));
    assert_eq!(part["levelsCovered"], board.within(ME, None, window)["covered"], "对账的是同一批轮次");
    assert_eq!(desk.count("/orders/matches"), 2, "这一段以外的轮次不去拉");

    let whole = board.levels(ME, false);
    assert_eq!(json!([whole["rounds"], whole["levelsDone"], whole["levels"].as_array().unwrap().len()]), json!([4, 4, 5]));
    assert_eq!(desk.count("/orders/matches"), 4, "看整天时只补没拉过的那两轮");
    assert_eq!(ask(true), part);
}

/// ME 挂着买单(挂单方), 被别人买另一个方向的单吃到(一个买 Up、一个买 Down 撮合): 吃单的不收手续费, 好算。
fn maker_buy(start: i64, winner: &'static str, outcome: i64, shares: &str, price: &str, taker: &str, seconds_before: i64) -> Value {
    let other = if outcome == UP { DOWN } else { UP };
    let rest = (d("1") - d(price)).to_string();
    make_match_at(
        make_market(market_id_of(start), start, Some(winner)),
        leg(taker, "buy", other, shares, &rest, &d("0")),
        vec![free(ME, "buy", outcome, shares, price)],
        &iso(start - seconds_before),
    )
}

/// 按价位的"预期对实际"(只算买入的): 开盘前买的一轮按五五开(和 huice 的"预挂按价格档位"一样算), 在 p 买的一份值 0.5 − p,
/// 方差是 (Up 份数 − Down 份数)² ÷ 4(配成对的不算); 开盘后买的按成交价算, 预期是 0, 方差是 q(1 − q)(Up 份数 − Down 份数)²。
/// 两边都成交的配成对那部分的盈亏, 只成交一边(含两边不等时多出的)的那边赢没赢、那部分的盈亏。
/// 不分方向(每个价位)、分 Up / Down、各价位合计; 全部买入的和只算挂单被吃到的。
#[test]
fn expected_against_actual_by_price_level() {
    let mut desk = Desk::new("versus-level-ev");
    // 原来的两轮: 0 点 Up 赢, ME 吃单买了 Up 100 @0.60、100 @0.50(还卖了一些, 不算); 0:05 Down 赢, ME 吃单买 Up 100 @0.50
    // A 轮 Up 赢: 两边各挂 30 份 @0.45 都被吃到 —— 配成 30 对, 不管结果每对拿 1
    let a = MIDNIGHT + 600;
    desk.add_round(a, vec![maker_buy(a, "Up", UP, "30", "0.45", OTHER, 30), maker_buy(a, "Up", DOWN, "30", "0.45", OTHER2, 20)]);
    // B 轮 Down 赢: 只有 Up 40 @0.44 被吃到, 押错了
    let b = MIDNIGHT + 900;
    desk.add_round(b, vec![maker_buy(b, "Down", UP, "40", "0.44", OTHER, 25)]);
    // C 轮 Up 赢: Up 30、Down 10 @0.45 —— 配成 10 对, 多出来的 20 份 Up 押对了
    let c = MIDNIGHT + 1200;
    desk.add_round(c, vec![maker_buy(c, "Up", UP, "30", "0.45", OTHER, 40), maker_buy(c, "Up", DOWN, "10", "0.45", OTHER2, 10)]);
    let board = desk.versus();
    let day = board.levels(ME, false);
    assert_eq!(json!([day["rounds"], day["levelsDone"]]), json!([5, 5]));
    let ev = &day["levelEv"];
    assert_eq!(ev["fields"], json!(LEVEL_EV_FIELDS));
    // 价位, 方向(不分方向的是 −1), 轮数, 份数, 花了, 值多少, Σ(Up − Down)², 两边都成交的轮数、配对的盈亏, 只成交一边的轮数、赢了几轮、那部分的盈亏,
    // 预期的盈亏、方差、按五五开算的轮数: 0 点、0:05 那两轮是开盘后买的(预期 0, 0.60 买 100 份的方差 0.24 × 100²), A、B、C 是开盘前买的
    assert_eq!(
        ev["all"]["merged"],
        json!([
            [600, -1, 1, usd("100"), usd("60"), usd("100"), 10000.0, 0, 0, 1, 1, usd("40"), 0, 2400.0, 0],
            [500, -1, 2, usd("200"), usd("100"), usd("100"), 20000.0, 0, 0, 2, 1, 0, 0, 5000.0, 0],
            // A 轮 30 对 × (1 − 0.45 − 0.45) = 3, C 轮 10 对 = 1; C 轮多出的 20 份 Up 赢: (30 − 18) − 1 = 11
            [450, -1, 2, usd("100"), usd("45"), usd("60"), 400.0, 2, usd("4"), 1, 1, usd("11"), usd("5"), 100.0, 2],
            [440, -1, 1, usd("40"), usd("17.6"), 0, 1600.0, 0, 0, 1, 0, -usd("17.6"), usd("2.4"), 400.0, 1],
        ])
    );
    // 分 Up / Down: 每个价位每个方向单算, 都是只成交一边
    assert_eq!(
        ev["all"]["split"],
        json!([
            [600, 0, 1, usd("100"), usd("60"), usd("100"), 10000.0, 0, 0, 1, 1, usd("40"), 0, 2400.0, 0],
            [500, 0, 2, usd("200"), usd("100"), usd("100"), 20000.0, 0, 0, 2, 1, 0, 0, 5000.0, 0],
            [450, 0, 2, usd("60"), usd("27"), usd("60"), 1800.0, 0, 0, 2, 2, usd("33"), usd("3"), 450.0, 2],
            [450, 1, 2, usd("40"), usd("18"), 0, 1000.0, 0, 0, 2, 0, -usd("18"), usd("2"), 250.0, 2],
            [440, 0, 1, usd("40"), usd("17.6"), 0, 1600.0, 0, 0, 1, 0, -usd("17.6"), usd("2.4"), 400.0, 1],
        ])
    );
    // 合计: 一轮里各价位的 Up、Down 加起来配对。0 点那轮 Up 200 份(花 110)押对 +90, 0:05 那轮 −50, B 轮 −17.6, C 轮多出的 +11, 配对 3 + 1
    // 预期: A 轮 3、B 轮 2.4、C 轮 2; 方差: 0 点那轮均价 0.55, 0.2475 × 200² = 9900, 0:05 那轮 2500, B 轮 400, C 轮 100
    assert_eq!(ev["all"]["total"], json!([-1, -1, 5, usd("440"), usd("222.6"), usd("260"), 52000.0, 2, usd("4"), 4, 2, usd("33.4"), usd("7.4"), 12900.0, 3]));
    // 只算挂单被吃到的: 0 点、0:05 那两轮是吃单买的, 不算
    assert_eq!(
        ev["maker"]["merged"],
        json!([
            [450, -1, 2, usd("100"), usd("45"), usd("60"), 400.0, 2, usd("4"), 1, 1, usd("11"), usd("5"), 100.0, 2],
            [440, -1, 1, usd("40"), usd("17.6"), 0, 1600.0, 0, 0, 1, 0, -usd("17.6"), usd("2.4"), 400.0, 1],
        ])
    );
    assert_eq!(ev["maker"]["total"], json!([-1, -1, 3, usd("140"), usd("62.6"), usd("60"), 2000.0, 2, usd("4"), 2, 1, -usd("6.6"), usd("7.4"), 500.0, 3]));
    // 各部分加起来就是实际的盈亏(值多少 − 花了多少)
    let total = &ev["all"]["total"];
    let at = |name: &str| LEVEL_EV_FIELDS.iter().position(|field| *field == name).unwrap();
    assert_eq!(total[at("hedged")].as_i64().unwrap() + total[at("excess")].as_i64().unwrap(), total[at("worth")].as_i64().unwrap() - total[at("usd")].as_i64().unwrap());
}

/// 开盘后买的按成交价算: 0.9 买 100 轮赢 85 轮(亏 500)不能说成"比预期好", 0.1 买 100 轮赢 12 轮(赚 200)不能说成"比预期差",
/// 都还在运气范围里; 赢得明显比价格多 / 少的才说不像运气。开盘前买的照旧按五五开(0.45 买的一份值 +5¢)。
/// 两边都买、价格来回走出来的那种: 配对的赚赔也算进方差, 不会说成"没有风险"。看板算的交给页面写结论。
#[test]
fn late_buys_are_judged_by_their_own_price() {
    // 一行: 价位(千分之一)、方向(0 Up / 1 Down)、买、笔数、份数、花了多少、结算时值多少、其中吃单的份数
    let levels = |price: i64, shares: i64, rounds: i64, won: i64| -> IndexMap<i64, Vec<Vec<i64>>> {
        (0..rounds)
            .map(|round| {
                let worth = if round < won { shares } else { 0 };
                (MIDNIGHT + round * 300, vec![vec![price, 0, 1, 1, shares, shares / 1000 * price, worth, shares]])
            })
            .collect()
    };
    let pairs: IndexMap<i64, Vec<Vec<i64>>> = (0..40)
        .map(|round| {
            // 一半的轮次两边各买到 100 份 @0.40(每对赚 0.2), 另一半只买到 Up, 从 0.40 一路跌没了(每份亏 0.4)
            let up = vec![400, 0, 1, 1, usd("100"), usd("40"), 0, usd("100")];
            let down = vec![400, 1, 1, 1, usd("100"), usd("40"), usd("100"), usd("100")];
            (MIDNIGHT + round * 300, if round % 2 == 0 { vec![up, down] } else { vec![up] })
        })
        .collect();
    let reply = |levels: &IndexMap<i64, Vec<Vec<i64>>>, early: bool| {
        let early = if early { levels.keys().copied().collect() } else { HashSet::new() };
        json!({"levelEv": {"fields": LEVEL_EV_FIELDS, "all": level_ev(levels, &early, false)}})
    };
    let hundred = usd("100");
    let input = json!({
        "dear": reply(&levels(900, hundred, 100, 85), false),
        "cheap": reply(&levels(100, hundred, 100, 12), false),
        "sharp": reply(&levels(900, hundred, 400, 384), false),
        "dull": reply(&levels(300, hundred, 400, 90), false),
        "early": reply(&levels(450, hundred, 100, 50), true),
        "earlyLate": reply(&levels(450, hundred, 100, 50), false),
        "pairs": reply(&pairs, false),
    });
    let body = r#"
        const seen = {};
        Object.keys(input).forEach((name) => {
          const total = PB.calc.levelEv([input[name]], 'all', true).total, verdict = PB.calc.evVerdict(total);
          seen[name] = [verdict.kind, Math.round(total.ev / 1e6), Math.round(total.pnl / 1e6), Math.round(total.sigma / 1e6), Math.round(total.z * 100) / 100];
        });
        output(seen);
    "#;
    let Some(found) = run_node(&page(body), &input) else {
        return;
    };
    assert_eq!(found["dear"], json!(["luck", 0, -500, 300, -1.67]), "0.9 买的赢 85%: 以前按五五开算是比预期多 3500, 写成绿色的");
    assert_eq!(found["cheap"], json!(["luck", 0, 200, 300, 0.67]), "0.1 买的赢 12%: 以前按五五开算是比预期少 3800, 写成红色的");
    assert_eq!(found["sharp"], json!(["high", 0, 2400, 600, 4]));
    assert_eq!(found["dull"], json!(["low", 0, -3000, 917, -3.27]));
    assert_eq!(found["early"], json!(["luck", 500, 500, 500, 0]), "开盘前买的: 照旧按五五开");
    assert_eq!(found["earlyLate"], json!(["luck", 0, 500, 497, 1.01]));
    // 20 轮配成对各赚 20、20 轮只有一边各亏 40: 方差 = 20 × 20² + 20 × 0.24 × 100²
    assert_eq!(found["pairs"], json!(["luck", 0, -400, 237, -1.69]));
}

/// 以前的版本拉过的对手方数据没有按价位的账: 问价位时重新拉一次(以后就有了); 只看缓存(peek)的不拉; 只问对手方的照旧不拉。
#[test]
fn older_counterparty_data_gets_price_levels_on_demand() {
    let desk = Desk::new("versus-levels-old");
    let board = desk.versus();
    assert_eq!(board.day(ME)["done"], json!(2));
    assert_eq!(desk.count("/orders/matches"), 2);
    desk.bench.cache.drop_levels(SERIES, ME);
    assert_eq!(board.day(ME)["done"], json!(2), "只问对手方: 不为了价位去拉");
    let peek = board.levels(ME, true);
    assert_eq!(json!([peek["levelsDone"], peek["pending"], peek["levels"]]), json!([0, 0, []]), "只看缓存: 没有就是没有, 也不算在拉");
    assert_eq!(desk.count("/orders/matches"), 2);
    let fetched = board.levels(ME, false);
    assert_eq!(json!([fetched["levelsDone"], fetched["pending"]]), json!([2, 0]));
    assert_eq!(desk.count("/orders/matches"), 4, "两轮各重新拉了一次");
    assert_eq!(board.levels(ME, true)["levelsDone"], json!(2), "拉过就存下了");
    assert_eq!(desk.offline().levels(ME, false)["levelsDone"], json!(2), "没联网也读得到");
    assert_eq!(desk.count("/orders/matches"), 4);
}
