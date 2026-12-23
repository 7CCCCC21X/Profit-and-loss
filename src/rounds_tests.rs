use serde_json::json;

use super::*;
use crate::api::ApiError;
use crate::fixtures::*;
use crate::ledger::TIE_LABEL;

fn rate() -> Dec {
    d("0.25")
}

fn up_won() -> Value {
    make_market(7, MIDNIGHT, Some("Up"))
}

fn fetch_from(api: &FakeApi) -> RoundResult {
    fetch_round(api, SERIES, MIDNIGHT, &rate(), None, 300).unwrap()
}

fn fetch(events: Vec<Value>) -> RoundResult {
    fetch_from(&FakeApi::new().round(MIDNIGHT, events))
}

/// 两笔都在开盘后第 60 秒成交: ME 吃 OTHER 的卖单; ME2 买 Up 和 OTHER2 买 Down 互补撮合。
fn two_trades() -> Vec<Value> {
    let fee = d("0.02") * d("0.4") * d("100") / d("0.6");
    vec![
        taker_buy(up_won(), ME, UP, "100", "0.5"),
        make_match(up_won(), leg(ME2, "buy", UP, "100", "0.6", &fee), vec![free(OTHER2, "buy", DOWN, "100", "0.4")]),
    ]
}

#[test]
fn every_signer_gets_its_own_pnl() {
    let result = fetch(two_trades());
    assert_eq!((result.state, result.result.as_str(), result.market_id, result.events), (State::Settled, "Up", Some(7), 2));
    assert_eq!(result.stats.keys().collect::<Vec<_>>(), [ME, OTHER, ME2, OTHER2]);
    assert_eq!(result.slug(), slug_of(MIDNIGHT));
    // ME: 花 50 买到 98 份 Up, Up 胜 -> +48; 手续费 2 份 × 0.5 = 1; 第 60 秒入场, 落在第 2 段
    assert_eq!(
        named(&result.stats[ME]),
        named(&rec(usd("48"), &[("fees", usd("1")), ("fills", 1), ("buy_a", usd("50")), ("buy_shares_a", usd("100")), ("t_first", 60), ("t_last", 60), ("buy_p2", usd("50"))]))
    );
    // OTHER: 收 50, 欠 100 份 Up(结算 -100), 外加 0.5 份 Up 返佣 -> -49.5; 全部是挂单卖出
    assert_eq!(
        named(&result.stats[OTHER]),
        named(&rec(usd("-49.5"), &[("maker_volume", usd("50")), ("rebates", usd("0.25")), ("fills", 1), ("sell_a", usd("50")), ("sell_shares_a", usd("100")), ("t_first", 60), ("t_last", 60)]))
    );
    // ME2: 花 60 买 100 份 Up, 手续费 1.333333 份 -> 100 - 1.333333 - 60
    assert_eq!(
        named(&result.stats[ME2]),
        named(&rec(usd("38.666667"), &[("fees", usd("0.8")), ("fills", 1), ("buy_a", usd("60")), ("buy_shares_a", usd("100")), ("t_first", 60), ("t_last", 60), ("buy_p2", usd("60"))]))
    );
    // OTHER2: 花 40 买的 Down 归零, 拿到 0.333333 份 Up 返佣; 互补撮合里挂单方也是买入(方向 b)
    assert_eq!(
        named(&result.stats[OTHER2]),
        named(&rec(usd("-39.666667"), &[("maker_volume", usd("40")), ("rebates", usd("0.2")), ("fills", 1), ("buy_b", usd("40")), ("buy_shares_b", usd("100")), ("t_first", 60), ("t_last", 60), ("buy_p2", usd("40"))]))
    );
    assert!(result.stats.values().all(|values| values.len() == FIELDS.len()));
    assert_eq!(record_volume(&result.stats[ME]), usd("50"));
    assert_eq!((record_buy(&result.stats[OTHER]), record_sell(&result.stats[OTHER])), (0, usd("50")));
}

#[test]
fn every_seat_of_a_round_shares_one_market_snapshot() {
    // 一轮有上千个地址: 每本账各存一份市场快照的话, 光这一项就是几 MB
    let mut book = RoundBook::new(MIDNIGHT, rate(), 300);
    for event in two_trades() {
        assert!(book.add(&event).unwrap());
    }
    let shared = book.market.as_ref().unwrap();
    assert_eq!(book.seats.len(), 4);
    assert!(book.seats.values().all(|seat| Arc::ptr_eq(&seat.book.market, shared)));
}

#[test]
fn round_meta() {
    let meta = fetch(two_trades()).meta;
    let expected = json!({
        "outcomes": ["Up", "Down"],
        "win": 0,                                   // 方向 a(Up) 胜
        "startPrice": 100000.5,
        "endPrice": 100100.5,
        "volume": usd("110"),                       // 每笔成交只按吃单一侧计一次: 50 + 60
        "fees": usd("1.8"),
        "buy": [usd("110"), usd("40")],             // 全场买 Up 花了 110, 买 Down 花了 40
        "shares": [usd("200"), usd("100")],
        // 两笔都在第 60 秒: 落在第 3 格(60~90 秒), 200 份的均价 (0.5 × 100 + 0.6 × 100) / 200
        "path": [null, null, null, 0.55, null, null, null, null, null, null, null],
        "flow": [0, 0, 0, usd("110"), 0, 0, 0, 0, 0, 0, 0],
        "best": [ME, usd("48")],
        "worst": [OTHER, usd("-49.5")],
    });
    assert_eq!(Value::Object(meta.clone()), expected);
    // 存进缓存的文字要和原先的一模一样, 所以各项的先后也得对
    assert_eq!(
        meta.keys().collect::<Vec<_>>(),
        ["outcomes", "win", "startPrice", "endPrice", "volume", "fees", "buy", "shares", "path", "flow", "best", "worst"]
    );
    assert_eq!(fetch(simple_round(MIDNIGHT, Some("Down"), 1)).meta["win"], 1);
    assert_eq!(fetch(simple_round(MIDNIGHT, Some("tie"), 1)).meta["win"], 2);
    assert_eq!(fetch(simple_round(MIDNIGHT, Some("Down"), 1)).win(), Some(1));
    assert_eq!(fetch(simple_round(MIDNIGHT, Some("tie"), 1)).win(), None);
    // 没有成交的轮次: 没有最佳/最差地址, 金额都是 0
    let quiet = fetch_from(&FakeApi::new().category(MIDNIGHT, vec![make_market(9, MIDNIGHT, Some("Down"))])).meta;
    assert_eq!((&quiet["win"], &quiet["volume"], &quiet["buy"], quiet.contains_key("best")), (&json!(1), &json!(0), &json!([0, 0]), false));
    assert_eq!(quiet["path"], Value::from(vec![Value::Null; PATH_BUCKETS]));
    assert_eq!(quiet["flow"], Value::from(vec![0; PATH_BUCKETS]));
}

#[test]
fn price_path_is_quoted_for_the_first_side() {
    let events = vec![
        taker_buy_at(up_won(), ME, DOWN, "100", "0.3", "2026-12-02T16:04:45.000Z"), // 买 Down @0.30 = Up 0.70
        make_match_at(
            up_won(),
            leg(ME2, "sell", UP, "50", "0.8", &d("0.2")),
            vec![free(OTHER, "buy", UP, "50", "0.8")],
            "2026-12-02T16:04:50.000Z",
        ), // 卖 Up @0.80
        taker_buy_at(up_won(), ME, UP, "10", "0.5", "2026-12-02T15:59:00.000Z"), // 开盘前
    ];
    let meta = fetch(events).meta;
    assert_eq!(meta["path"], json!([0.5, null, null, null, null, null, null, null, null, null, 0.7333]));
    assert_eq!(meta["flow"], json!([usd("5"), 0, 0, 0, 0, 0, 0, 0, 0, 0, usd("30") + usd("40")]));
}

#[test]
fn buying_and_selling_within_a_round() {
    let market = || make_market(7, MIDNIGHT, Some("Down"));
    // 成交按时间倒序: ME 先以 0.50 买入 100 份 Up, 到期前以 0.60 卖掉其中 98 份(手里就这么多)
    let events = vec![
        make_match_at(
            market(),
            leg(ME, "sell", UP, "98", "0.6", &(d("0.02") * d("0.4") * d("98"))),
            vec![free(OTHER2, "buy", UP, "98", "0.6")],
            "2026-12-02T16:04:30.000Z",
        ),
        taker_buy_at(market(), ME, UP, "100", "0.5", "2026-12-02T16:00:10.000Z"),
    ];
    let result = fetch(events);
    let me = &result.stats[ME];
    // 买入花 50; 卖出成交 58.8, 扣 0.784 USDT 手续费; 到期时已清仓, Up 输了也不影响
    assert_eq!((field(me, "buy_a"), field(me, "sell_a"), field(me, "buy_b"), field(me, "sell_b")), (usd("50"), usd("58.8"), 0, 0));
    assert_eq!((field(me, "buy_shares_a"), field(me, "sell_shares_a")), (usd("100"), usd("98")));
    assert_eq!(field(me, "pnl"), usd("58.8") - usd("0.784") - usd("50"));
    assert_eq!((field(me, "fees"), field(me, "fills"), field(me, "maker_volume")), (usd("1") + usd("0.784"), 2, 0));
    assert_eq!(record_volume(me), usd("108.8")); // 成交额 = 买入额 + 卖出额
    assert_eq!((field(me, "t_first"), field(me, "t_last")), (10, 270)); // 第 10 秒买, 第 270 秒卖
    assert_eq!((field(me, "buy_p1"), field(me, "buy_p5")), (usd("50"), 0)); // 时间分布只统计买入
    // OTHER 只卖出; Up 输了, 白赚 50(返佣发的 0.5 份 Up 也归零了)
    assert_eq!(
        named(&result.stats[OTHER]),
        named(&rec(usd("50"), &[("maker_volume", usd("50")), ("rebates", usd("0.25")), ("fills", 1), ("sell_a", usd("50")), ("sell_shares_a", usd("100")), ("t_first", 10), ("t_last", 10)]))
    );
    let other2 = &result.stats[OTHER2];
    // 只买入, 最后一分钟进的场
    assert_eq!(
        (field(other2, "buy_a"), field(other2, "buy_shares_a"), field(other2, "sell_a"), field(other2, "buy_p5")),
        (usd("58.8"), usd("98"), 0, usd("58.8"))
    );
}

#[test]
fn entry_time_phases() {
    let phases = |offsets: &[f64], interval: i64| offsets.iter().map(|offset| phase_of(*offset, interval, PHASES)).collect::<Vec<_>>();
    assert_eq!(phases(&[-3600.0, -0.5, 0.0, 59.9, 60.0, 179.0, 240.0, 299.9, 300.0, 302.0], 300), [0, 0, 1, 1, 2, 3, 5, 5, 5, 5]);
    assert_eq!(phases(&[0.0, 179.0, 180.0, 899.0, 2000.0], 900), [1, 1, 2, 5, 5]);
    assert_eq!(phase_of(1e300, 300, PHASES), 5, "大得离谱的时间差也只是算最后一段");
    assert_eq!(phase_of(29.9, 300, PATH_BUCKETS), 1);
    assert_eq!(phase_of(30.0, 300, PATH_BUCKETS), 2);
    let events = vec![
        taker_buy_at(up_won(), ME, UP, "10", "0.5", "2026-12-02T15:50:00.000Z"),   // 开盘前 600 秒
        taker_buy_at(up_won(), ME, DOWN, "10", "0.4", "2026-12-02T16:02:05.500Z"), // 第 125.5 秒 -> 第 3 段
        taker_buy_at(up_won(), ME, UP, "20", "0.5", "2026-12-02T16:05:01Z"),       // 收盘后 1 秒入账 -> 最后一段
    ];
    let result = fetch(events);
    let me = &result.stats[ME];
    assert_eq!((field(me, "t_first"), field(me, "t_last")), (-600, 301));
    assert_eq!(
        ["buy_pre", "buy_p1", "buy_p2", "buy_p3", "buy_p4", "buy_p5"].map(|name| field(me, name)),
        [usd("5"), 0, 0, usd("4"), 0, usd("10")]
    );
    assert_eq!((field(me, "buy_a"), field(me, "buy_b"), field(me, "buy_shares_b")), (usd("15"), usd("4"), usd("10")));
}

#[test]
fn event_times() {
    let seconds = |text: &str| event_seconds(&json!(text));
    assert_eq!(seconds("2026-12-02T16:00:00.250Z"), Ok(MIDNIGHT as f64 + 0.25));
    assert_eq!(seconds("2026-12-02T16:00:00+00:00"), Ok(MIDNIGHT as f64)); // 其他写法走慢的那条路
    assert_eq!(seconds("2026-12-02T16:00:00Z"), Ok(MIDNIGHT as f64));
    assert_eq!(seconds("2026-12-02 16:00:00.5Z"), Ok(MIDNIGHT as f64 + 0.5));
    assert_eq!(seconds("2026-12-02T16:00Z"), Ok(MIDNIGHT as f64));
    assert_eq!(seconds("2026-12-02Z"), Ok((MIDNIGHT - 16 * 3600) as f64));
    assert_eq!(seconds("2026-12-03T00:00:00.123456789+08:00"), Ok((MIDNIGHT * 1_000_000 + 123_456) as f64 / 1e6));
    assert_eq!(seconds("2026-12-02T16:00:00,75Z"), Ok(MIDNIGHT as f64 + 0.75));
    for bad in ["", "昨天", "2026-12-02T25:00:00Z", "2026-12-02T16:61:00Z", "2026-13-02T16:00:00Z", "2026-12-02T16:00:00.Z"] {
        assert_eq!(seconds(bad), Err(Error::usage(format!("无法解析时间: {}", repr_str(bad)))), "{bad}");
    }
    assert!(event_seconds(&Value::Null).is_err());
}

#[test]
fn market_wide_pnl_is_minus_the_fees_kept_by_the_platform() {
    let market = || make_market(7, MIDNIGHT, Some("Down"));
    let events = vec![
        taker_buy(market(), ME, DOWN, "100", "0.5"), // 平台留 2 - 0.5 份 Down
        make_match(market(), leg(ME2, "sell", UP, "100", "0.3", &d("0.6")), vec![free(OTHER, "buy", UP, "100", "0.3")]),
        make_match(market(), leg(OTHER2, "buy", UP, "50", "0.2", &d("1")), vec![free(ME, "buy", DOWN, "50", "0.8")]),
    ];
    let result = fetch(events);
    let total: i64 = result.stats.values().map(|values| values[f::PNL]).sum();
    // Down 胜: 第一笔平台留下 1.5 份 Down(值 1.5); 第二笔留下 0.6 - 0.15 USDT; 第三笔留下的 Up 份额归零
    assert_eq!(total, usd("-1.5") + usd("-0.45"));
}

#[test]
fn tie_and_no_rebate() {
    let api = FakeApi::new().round(MIDNIGHT, simple_round(MIDNIGHT, Some("tie"), 1));
    let result = fetch_round(&api, SERIES, MIDNIGHT, &Dec::zero(), None, 300).unwrap();
    assert_eq!(result.result, TIE_LABEL);
    assert_eq!(result.stats[ME][f::PNL], usd("-1")); // 98 份 × 0.5 - 50
    // OTHER: 收 50, 欠 100 份 × 0.5 -> 不赚不亏
    assert_eq!(
        named(&result.stats[OTHER]),
        named(&rec(0, &[("maker_volume", usd("50")), ("fills", 1), ("sell_a", usd("50")), ("sell_shares_a", usd("100")), ("t_first", 60), ("t_last", 60)]))
    );
}

#[test]
fn only_the_newest_snapshot_decides_whether_a_round_is_settled() {
    // 成交按时间倒序返回: 第一条带的快照最新。最新快照未结算 -> 这一轮还不能算
    let events = vec![
        taker_buy(make_market(7, MIDNIGHT, None), ME, UP, "10", "0.5"),
        taker_buy(make_market(7, MIDNIGHT, Some("Up")), ME, UP, "10", "0.5"),
    ];
    let result = fetch(events.clone());
    assert_eq!((result.state, result.stats.len(), result.events, result.market_id), (State::Open, 0, 2, Some(7)));
    assert!(result.meta.is_empty());
    // 反过来: 最新快照已结算, 旧快照未结算 -> 已结算
    assert_eq!(fetch(events.into_iter().rev().collect()).state, State::Settled);
}

#[test]
fn duplicate_events_are_counted_once_even_across_pages() {
    let events = simple_round(MIDNIGHT, Some("Up"), 1);
    let twice: Vec<Value> = events.iter().chain(&events).cloned().collect();
    let result = fetch(twice);
    assert_eq!(result.events, 1);
    assert_eq!(result.stats[ME][f::FILLS], 1);

    // 一页只给 2 条: 7 笔成交要翻 4 页, 结果和一次给完一样
    let many: Vec<Value> = (0..7).map(|_| taker_buy(up_won(), ME, UP, "10", "0.5")).collect();
    let mut paged = FakeApi::new().round(MIDNIGHT, many.clone());
    paged.page = 2;
    let result = fetch_from(&paged);
    assert_eq!((result.events, result.stats[ME][f::FILLS]), (7, 7));
    assert_eq!(result, fetch(many));
    assert_eq!(paged.count("/orders/matches"), 1, "翻页不算新的请求");
}

#[test]
fn round_with_two_markets_is_rejected() {
    let events = vec![
        taker_buy(make_market(7, MIDNIGHT, Some("Up")), ME, UP, "10", "0.5"),
        taker_buy(make_market(8, MIDNIGHT, Some("Up")), ME, UP, "10", "0.5"),
    ];
    let api = FakeApi::new().round(MIDNIGHT, events);
    let failed = fetch_round(&api, SERIES, MIDNIGHT, &rate(), None, 300).unwrap_err();
    assert_eq!(failed, Error::usage(format!("{} 里有不止一个市场, 排行榜不支持这种系列", slug_of(MIDNIGHT))));
}

#[test]
fn round_without_trades() {
    assert_eq!(fetch(Vec::new()).state, State::Missing); // 分类不存在
    let resolved = fetch_from(&FakeApi::new().category(MIDNIGHT, vec![make_market(9, MIDNIGHT, Some("Down"))]));
    assert_eq!(
        (resolved.state, resolved.result.as_str(), resolved.market_id, resolved.stats.len()),
        (State::Settled, "Down", Some(9), 0)
    );
    let pending = fetch_from(&FakeApi::new().category(MIDNIGHT, vec![make_market(9, MIDNIGHT, None)]));
    assert_eq!((pending.state, pending.market_id), (State::Open, Some(9)));
    assert_eq!(fetch_from(&FakeApi::new().category(MIDNIGHT, Vec::new())).state, State::Missing);
}

/// 刚收盘时先只问最新几笔: 结算了没有看最新那笔的快照; 这几笔的挂单明细都写全了才算能拉; 记下最新那笔是哪一笔。
#[test]
fn peeking_at_the_newest_fills_of_a_round() {
    // 一笔成交都没有: 还不知道结算了没有(拉全的时候看分类), 可以去拉
    let empty = FakeApi::new();
    let nothing = peek_round(&empty, SERIES, MIDNIGHT).unwrap();
    assert_eq!(nothing, Peek { settled: None, complete: true, newest: None, tie: None });
    assert!(nothing.ready());
    // 只问 PEEK_SIZE 笔, 一次请求
    assert_eq!(empty.calls(), [("/orders/matches".to_string(), vec![("categoryId".into(), slug_of(MIDNIGHT)), ("first".into(), PEEK_SIZE.to_string())])]);
    assert_eq!((empty.peeked_rounds(), empty.asked_rounds()), (vec![slug_of(MIDNIGHT)], vec![]));

    // 最新那笔的快照还没结算(旧的快照结算了也不算)
    let open = [taker_buy(make_market(7, MIDNIGHT, None), ME, UP, "10", "0.5"), taker_buy(up_won(), ME, UP, "10", "0.5")];
    let peek = peek_round(&FakeApi::new().round(MIDNIGHT, open.to_vec()), SERIES, MIDNIGHT).unwrap();
    assert_eq!(peek, Peek { settled: Some(false), complete: true, newest: Some(RoundBook::key(&open[0])), tie: None });
    assert!(!peek.ready());

    // 结算了, 最新的几笔都写全了: 能拉。问不到的更早的那笔没写全也不管(接口按先后出现, 没写全的只会是最新的)
    let mut events: Vec<Value> = (0..PEEK_SIZE + 1).map(|_| taker_buy(up_won(), ME, UP, "10", "0.5")).collect();
    events[PEEK_SIZE]["makers"][0]["amount"] = json!(wei(&d("4")));
    let peek = peek_round(&FakeApi::new().round(MIDNIGHT, events.clone()), SERIES, MIDNIGHT).unwrap();
    assert_eq!(peek, Peek { settled: Some(true), complete: true, newest: Some(RoundBook::key(&events[0])), tie: None });
    assert!(peek.ready());

    // 结算为平局(两个方向都标 WON): 提前带出起止价供极速提醒
    let tie_events = simple_round(MIDNIGHT, Some("tie"), 1);
    let tie_peek = peek_round(&FakeApi::new().round(MIDNIGHT, tie_events), SERIES, MIDNIGHT).unwrap();
    assert_eq!(tie_peek.settled, Some(true));
    assert!(tie_peek.ready());
    assert_eq!(tie_peek.tie, Some((Some(100000.5), Some(100100.5))));

    // 最新那几笔里有一笔挂单明细还没写全: 先不拉
    events[1]["makers"][0]["amount"] = json!(wei(&d("4")));
    let peek = peek_round(&FakeApi::new().round(MIDNIGHT, events), SERIES, MIDNIGHT).unwrap();
    assert_eq!((peek.settled, peek.complete, peek.ready()), (Some(true), false, false));

    // 接口出错原样报
    let failed = peek_round(&FakeApi::new().failing(slug_of(MIDNIGHT), 503), SERIES, MIDNIGHT).unwrap_err();
    assert_eq!(failed, Error::Api(ApiError { status: 503, message: "boom".into(), reset: None }));
}

#[test]
fn errors_and_cancellation() {
    let api = FakeApi::new().failing(slug_of(MIDNIGHT), 500);
    let failed = fetch_round(&api, SERIES, MIDNIGHT, &rate(), None, 300).unwrap_err();
    assert_eq!(failed, Error::Api(ApiError { status: 500, message: "boom".into(), reset: None }));
    let stop = AtomicBool::new(true);
    let api = FakeApi::new().round(MIDNIGHT, simple_round(MIDNIGHT, Some("Up"), 1));
    let stopped = fetch_round(&api, SERIES, MIDNIGHT, &rate(), Some(&stop), 300).unwrap_err();
    assert_eq!(stopped, Error::Cancelled(slug_of(MIDNIGHT)));
    assert_eq!(stopped.exit_code(), 130);
}

#[test]
fn records_and_totals() {
    assert_eq!(micro(&d("1.2345675")), Ok(1_234_568), "四舍六入五成双");
    assert_eq!(micro(&d("1.2345665")), Ok(1_234_566));
    assert_eq!(micro(&d("-0.0000005")), Ok(0));
    assert!(micro(&d("1e30")).is_err());
    assert_eq!(from_micro(1_500_000), d("1.5"));
    assert_eq!(exposure(&rec(0, &[("buy_shares_a", 5), ("sell_shares_a", 7), ("buy_shares_b", 1)])), -3);
    assert_eq!(State::parse("settled"), Some(State::Settled));
    assert_eq!(State::parse("nonsense"), None);
    for state in [State::Settled, State::Open, State::Missing] {
        assert_eq!(State::parse(state.as_str()), Some(state));
    }
    assert_eq!(FIELDS[f::BUY_P5], "buy_p5");
    assert_eq!(FIELDS[f::T_LAST], "t_last");
    assert_eq!(SUM_FIELDS[s::BUY_P5], "buy_p5");
    assert_eq!(SUM_FIELDS[s::SELL_SHARES_B], "sell_shares_b");
    assert_eq!(PAIR_FIELDS[p::T_LAST], "t_last");
    assert_eq!(FIELDS[BODY].to_vec(), SUM_FIELDS[SUM_BODY].to_vec(), "逐项相加的两段要对得上");
    assert_eq!(FIELDS[TAIL].to_vec(), SUM_FIELDS[SUM_TAIL].to_vec());
}

// --------------------------------------------------------------------------- //
// 对手方
// --------------------------------------------------------------------------- //
/// ME 的四笔成交(外加一笔和它无关的), 都在开盘后第 60 ~ 100 秒。
fn pair_events(market: &dyn Fn() -> Value) -> Vec<Value> {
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

fn pair_book(address: &str) -> PairBook {
    let mut book = PairBook::new(address, MIDNIGHT);
    for event in pair_events(&up_won) {
        book.add(&event).unwrap();
    }
    book
}

fn payouts(up: &str, down: &str) -> Vec<(i64, Dec)> {
    vec![(UP, d(up)), (DOWN, d(down))]
}

#[test]
fn each_fill_is_booked_against_the_other_party() {
    let rows = pair_book(ME).rows(Some(&payouts("1", "0"))).unwrap(); // Up 赢了
    assert_eq!(rows.keys().collect::<Vec<_>>(), [OTHER, OTHER2, ME2]);
    // OTHER: 买它 100 份 @0.5(+50), 又卖给它 10 份 @0.72(7.2 - 10 = -2.8)
    assert_eq!(rows[OTHER], [2, usd("57.2"), 0, usd("50"), usd("110"), usd("47.2"), 60, 80]);
    // OTHER2: 互补撮合 ME 按 1 - 0.4 = 0.6 买到 100 份(+40); 卖给它 20 份 @0.69(13.8 - 20 = -6.2)
    assert_eq!(rows[OTHER2], [2, usd("73.8"), 0, usd("60"), usd("120"), usd("33.8"), 70, 80]);
    // ME2 吃掉了 ME 挂的卖单: 对 ME 来说是挂单成交, 卖出 40 份 Down @0.25, Down 最后不值钱 = 净赚 10
    assert_eq!(rows[ME2], [1, 0, usd("10"), 0, usd("40"), usd("10"), 100, 100]);
}

#[test]
fn the_two_sides_of_a_fill_add_up_to_zero() {
    let up = payouts("1", "0");
    let mine = pair_book(ME).rows(Some(&up)).unwrap();
    for other in [OTHER, OTHER2, ME2] {
        let theirs = &pair_book(other).rows(Some(&up)).unwrap()[ME];
        assert_eq!(theirs[p::EDGE], -mine[other][p::EDGE], "{other}");
        assert_eq!((theirs[p::FILLS], theirs[p::SHARES]), (mine[other][p::FILLS], mine[other][p::SHARES]));
    }
    // 对手那边看: 挂单金额就是我的吃单金额 —— 互补撮合除外, 两边各付各的(0.6 和 0.4)
    assert_eq!(pair_book(OTHER).rows(Some(&up)).unwrap()[ME][p::MAKER_USD], usd("57.2"));
    assert_eq!(pair_book(OTHER2).rows(Some(&up)).unwrap()[ME][p::MAKER_USD], usd("40") + usd("13.8"));
    assert_eq!(pair_book(OTHER2).rows(Some(&up)).unwrap()[ME][p::BUY_USD], usd("40") + usd("13.8"));
}

#[test]
fn result_decides_who_won() {
    let down = pair_book(ME).rows(Some(&payouts("0", "1"))).unwrap(); // 换成 Down 赢
    assert_eq!(down[OTHER][p::EDGE], usd("-50") + usd("7.2"));
    assert_eq!(down[ME2][p::EDGE], usd("10") - usd("40"));
    let tie = pair_book(ME).rows(Some(&payouts("0.5", "0.5"))).unwrap();
    assert_eq!(tie[OTHER][p::EDGE], usd("2.2")); // 买的 100 份值 50 = 不赚不亏; 卖的 10 份多收 2.2
    let unsettled = pair_book(ME).rows(None).unwrap();
    assert!(unsettled.values().all(|row| row[p::EDGE] == 0));
    assert_eq!(unsettled[OTHER][..p::EDGE], down[OTHER][..p::EDGE]); // 别的数字和结算无关
}

#[test]
fn repeats_strangers_and_self_trades() {
    let mut book = PairBook::new(&recased(ME), MIDNIGHT); // 地址不区分大小写
    let event = taker_buy(up_won(), ME, UP, "100", "0.5");
    assert_eq!(book.add(&event), Ok(true));
    assert_eq!(book.add(&event.clone()), Ok(false)); // 翻页时重复出现的同一条: 不重复记
    assert_eq!(book.add(&taker_buy_from(up_won(), ME2, UP, "5", "0.5", OTHER2, AT)), Ok(true)); // 和它无关: 什么都不记
    assert_eq!(book.rows(None).unwrap().keys().collect::<Vec<_>>(), [OTHER]);
    let wash = make_match(up_won(), free(ME, "buy", UP, "10", "0.5"), vec![free(ME, "sell", UP, "10", "0.5")]);
    book.add(&wash).unwrap(); // 吃到自己的挂单: 两条腿都记在"自己"名下
    let mine = book.rows(Some(&payouts("1", "0"))).unwrap()[ME].clone();
    assert_eq!(mine[..6], [2, usd("5"), usd("5"), usd("5"), usd("20"), 0]);
    let mut nameless = free(OTHER2, "sell", UP, "10", "0.5");
    nameless["signer"] = Value::Null;
    let broken = make_match(up_won(), free(ME, "buy", UP, "10", "0.5"), vec![nameless]);
    book.add(&broken).unwrap(); // 缺了对手地址的腿: 跳过, 不报错
    assert_eq!(book.rows(None).unwrap().keys().collect::<Vec<_>>(), [OTHER, ME]);
}

#[test]
fn fetch_asks_only_for_this_address_and_recomputes_its_record() {
    let api = FakeApi::new().round(MIDNIGHT, pair_events(&up_won));
    let whole = fetch_from(&api);
    let result = fetch_pairs(&api, SERIES, MIDNIGHT, ME, 300, None).unwrap();
    let asked = api.calls().pop().unwrap();
    assert_eq!(asked, ("/orders/matches".to_string(), vec![("categoryId".to_string(), slug_of(MIDNIGHT)), ("signerAddress".to_string(), ME.to_string())]));
    assert_eq!((result.start, result.address.as_str(), result.events, result.settled), (MIDNIGHT, ME, 4, true));
    assert_eq!(result.pairs.keys().collect::<Vec<_>>(), [OTHER, OTHER2, ME2]);
    let record = result.record.as_deref();
    assert!(same_trades(record, Some(&whole.stats[ME]))); // 和拉整轮时算的是同一批成交
    assert!(!same_trades(record, Some(&whole.stats[ME2])));
    assert!(!same_trades(None, Some(&whole.stats[ME])));
    assert!(!same_trades(record, None));
    // 对所有对手的输赢, 扣掉手续费(份额按结算价折算)、加上返佣, 就是这一轮的净盈亏
    let edge: i64 = result.pairs.values().map(|row| row[p::EDGE]).sum();
    let fees = usd("2") + usd("1.2") + usd("0.1"); // 两笔买入各扣 2 份、1.2 份 Up(Up 赢, 每份值 1), 卖出扣 0.1 USDT
    let rebate = 0; // ME2 那笔的返佣发的是 Down 份额, Up 赢了以后一文不值
    assert!((edge - fees + rebate - whole.stats[ME][f::PNL]).abs() <= 2);
    // 它自己的每一笔, 早的在前; 一笔吃到两个人的挂单只算一笔(10 × 0.72 + 20 × 0.69 = 21)
    assert_eq!(
        result.trades,
        [
            vec![60_000, 0, 1, usd("100"), usd("50")],
            vec![70_000, 0, 1, usd("100"), usd("60")],
            vec![80_000, 0, 0, usd("30"), usd("21")],
            vec![100_000, 1, 0, usd("40"), usd("10")],
        ]
    );
    assert_eq!(result.trades[0].len(), TRADE_FIELDS.len());

    let open = || make_market(7, MIDNIGHT, None);
    let unsettled = FakeApi::new().round(MIDNIGHT, pair_events(&open));
    let pending = fetch_pairs(&unsettled, SERIES, MIDNIGHT, ME, 300, None).unwrap();
    assert!(!pending.settled && pending.pairs.len() == 3 && pending.pairs.values().all(|row| row[p::EDGE] == 0));
    let stranger = format!("0x{}", "77".repeat(20));
    let nobody = fetch_pairs(&api, SERIES, MIDNIGHT, &stranger, 300, None).unwrap();
    assert_eq!((nobody.pairs.len(), nobody.events, nobody.record, nobody.settled, nobody.trades.len()), (0, 0, None, false, 0));
    let stop = AtomicBool::new(true);
    assert_eq!(fetch_pairs(&api, SERIES, MIDNIGHT, ME, 300, Some(&stop)), Err(Error::Cancelled(slug_of(MIDNIGHT))));
}

/// 接口给的成交新的在前, 逐笔要早的在前; 同一刻的几笔按发生的先后(先买后卖, 不能倒过来)。
#[test]
fn own_trades_come_out_oldest_first() {
    let deal = |side: &str, shares: &str, price: &str, second: i64| {
        let other = if side == "buy" { "sell" } else { "buy" };
        make_match_at(up_won(), free(ME, side, UP, shares, price), vec![free(OTHER, other, UP, shares, price)], &at(second))
    };
    // 新的在前: 第 90 秒卖, 第 30 秒先买 10 份再卖 4 份(接口里卖的在前), 开盘前 12 秒买
    let events = vec![deal("sell", "6", "0.7", 90), deal("sell", "4", "0.6", 30), deal("buy", "10", "0.5", 30), deal("buy", "1", "0.4", -12)];
    let api = FakeApi::new().round(MIDNIGHT, events);
    let trades = fetch_pairs(&api, SERIES, MIDNIGHT, ME, 300, None).unwrap().trades;
    let short: Vec<(i64, i64, i64)> = trades.iter().map(|row| (row[tr::AT], row[tr::BUY], row[tr::SHARES] / 1_000_000)).collect();
    assert_eq!(short, [(-12_000, 1, 1), (30_000, 1, 10), (30_000, 0, 4), (90_000, 0, 6)]);
}

// --------------------------------------------------------------------------- //
// 平台换协议
// --------------------------------------------------------------------------- //
/// 分类里 `protocol` 不是 LEGACY 的, 老接口读不到它的成交; 没写的(以前的接口)当作老协议。
#[test]
fn a_category_says_which_protocol_it_trades_on() {
    for (category, expected) in [
        (json!({}), None),
        (json!({"protocol": null}), None),
        (json!({"protocol": ""}), None),
        (json!({"protocol": "LEGACY"}), None),
        (json!({"protocol": " legacy "}), None),
        (json!({"protocol": 2}), None),
        (json!({"protocol": "PREDICT"}), Some("PREDICT")),
        (json!({"protocol": "predict"}), Some("PREDICT")),
    ] {
        assert_eq!(foreign_protocol(&category).as_deref(), expected, "{category}");
    }
    assert_eq!(foreign_protocol(&json!({"protocol": "x".repeat(500)})).unwrap().len(), 40, "名字要显示、要推送, 不能没完没了");
}

#[test]
fn asking_where_a_round_trades_costs_one_request() {
    let mut api = FakeApi::new().category(MIDNIGHT, vec![up_won()]);
    for (start, protocol) in [(MIDNIGHT + 300, "LEGACY"), (MIDNIGHT + 600, "PREDICT")] {
        api.categories.insert(slug_of(start), json!({"slug": slug_of(start), "protocol": protocol, "markets": [make_market(8, start, None)]}));
    }
    let venue = |start: i64| round_venue(&api, SERIES, start).unwrap();
    assert_eq!((venue(MIDNIGHT), venue(MIDNIGHT + 300)), (Venue::Legacy, Venue::Legacy));
    assert_eq!((venue(MIDNIGHT + 600), venue(MIDNIGHT + 900)), (Venue::Foreign("PREDICT".into()), Venue::Missing));
    assert_eq!((api.count("/categories/"), api.count("/orders/matches")), (4, 0));
}

/// 新协议上的一轮: 老接口给的成交是空的。不能当成"这一轮没人交易"。
#[test]
fn a_round_on_another_protocol_is_not_an_empty_round() {
    let mut api = FakeApi::new().category(MIDNIGHT, vec![up_won()]);
    let quiet = fetch_from(&api);
    assert_eq!((quiet.state, quiet.events), (State::Settled, 0), "老协议上没人交易的照旧");
    api.categories.insert(slug_of(MIDNIGHT), json!({"protocol": "PREDICT", "markets": [up_won()]}));
    let moved = fetch_from(&api);
    assert_eq!((moved.state, moved.result.as_str(), moved.events, moved.stats.len()), (State::Foreign, "PREDICT", 0, 0));
}
