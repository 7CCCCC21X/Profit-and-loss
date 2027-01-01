//! 进阶分析接口与前端指标计算测试:
//! 1) /api/recent (滚动近 24H 跨午夜合并与参数校验)
//! 2) /api/cohorts (同步下单关联地址识别与时间差计算)
//! 3) /api/correlate (同周期跨市场同向联动统计, 自动跳过不同周期市场)
//! 4) /api/copycheck (基于已录制订单簿的 +0s/+2s/+5s/+10s 延迟跟单实测与未录制回退; 跟着减仓、反手的在 copycheck.rs)
//! 5) Node 计算测试 (PB.calc.edge / capReturn / qualityStats / watchMomentum) 与零 innerHTML 检查。

use std::sync::Arc;

use serde_json::{json, Value};

use crate::api::{RoundInfo, RoundResult};
use crate::book::encode_frame;
use crate::cli::Common;
use crate::rounds::fetch_round;
use crate::store::tests::book;
use crate::store::Store;
use crate::web::app::MarketParts;
use crate::web::engine::Engine;
use crate::web::lab::Lab;

use super::page::{embedded, run_node, script_file};
use super::site::*;

const ETH: &str = "eth-updown-5m";
const XAU: &str = "xau-updown-15m";
const ALICE: &str = "0x1111111111111111111111111111111111111111";
const BOB: &str = "0x2222222222222222222222222222222222222222";

fn settle_custom(
    cache: &crate::cache::Cache,
    series: &str,
    interval: i64,
    start: i64,
    events: Vec<Value>,
) {
    let api = FakeApi::new().round(start, events);
    let mut result = fetch_round(&api, SERIES, start, &rate(), None, interval).unwrap();
    result.series = series.into();
    cache.save_round(&result, (start + interval + 10) as f64).unwrap();
}

#[allow(clippy::too_many_arguments)]
fn fill_event(
    tx: usize,
    start: i64,
    offset_sec: i64,
    taker: &str,
    maker: &str,
    outcome: &str,
    winner: &str,
    shares_eth: u64,
    price_cents: u64,
) -> Value {
    let price_wei = (price_cents as u128) * 10_000_000_000_000_000u128;
    let shares_wei = (shares_eth as u128) * 1_000_000_000_000_000_000u128;
    let fee_wei = shares_wei / 100;
    let (up_st, down_st) = match winner {
        "Up" => ("WON", "LOST"),
        "Down" => ("LOST", "WON"),
        _ => ("WON", "WON"),
    };
    let idx = if outcome == "Up" { 1 } else { 2 };
    let iso = jiff::Timestamp::from_second(start + offset_sec).unwrap().to_string();
    json!({
        "transactionHash": format!("0x{tx:064x}"),
        "executedAt": iso,
        "priceExecuted": price_wei.to_string(),
        "amountFilled": shares_wei.to_string(),
        "market": {
            "id": 7000 + (start % 10000),
            "title": "Test Round",
            "categorySlug": slug_of(start),
            "seriesSlug": SERIES,
            "status": "RESOLVED",
            "decimalPrecision": 2,
            "feeRateBps": 200,
            "startPrice": 98000.0,
            "endPrice": if winner == "Up" { 98100.0 } else if winner == "Down" { 97900.0 } else { 98000.0 },
            "outcomes": [
                { "name": "Up", "indexSet": 1, "status": up_st },
                { "name": "Down", "indexSet": 2, "status": down_st },
            ],
        },
        "taker": {
            "signer": taker, "quoteType": "BID", "amount": shares_wei.to_string(), "price": price_wei.to_string(),
            "fee": { "type": "SHARES", "amount": fee_wei.to_string() },
            "outcome": { "name": outcome, "indexSet": idx },
        },
        "makers": [{
            "signer": maker, "quoteType": "ASK", "amount": shares_wei.to_string(), "price": price_wei.to_string(),
            "fee": { "type": "COLLATERAL", "amount": "0" },
            "outcome": { "name": outcome, "indexSet": idx },
        }],
    })
}

fn multi_board(name: &str) -> Board {
    let mut kit = Kit::new(name);
    let common_for = |series: &str| Common {
        series: Some(series.into()),
        cache_dir: Some(kit.bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), ETH, shanghai(), 300, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common_for(ETH), false, kit.lines.log())),
        rebate_rate: rate(),
    });
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), XAU, shanghai(), 900, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common_for(XAU), false, kit.lines.log())),
        rebate_rate: rate(),
    });
    kit.open()
}

#[test]
fn recent_api_merges_trailing_24h_across_midnight_and_rejects_bad_hours() {
    let board = Kit::new("analytics-recent").open();
    let now = MIDNIGHT + 12 * 3600;
    // 1) 一轮超过 24 小时(25 小时前): 不应计入近 24H
    let too_old = now - 25 * 3600;
    // 2) 一轮在昨天(18 小时前): 应计入近 24H
    let yday_in = now - 18 * 3600;
    // 3) 一轮在今天(1 小时前): 应计入近 24H
    let today_in = now - 3600;

    settle_custom(&board.bench.cache, SERIES, 300, too_old, vec![fill_event(1, too_old, 20, ALICE, BOB, "Up", "Up", 100, 50)]);
    settle_custom(&board.bench.cache, SERIES, 300, yday_in, vec![fill_event(2, yday_in, 20, ALICE, BOB, "Up", "Up", 100, 50)]);
    settle_custom(&board.bench.cache, SERIES, 300, today_in, vec![fill_event(3, today_in, 20, ALICE, BOB, "Up", "Up", 100, 50)]);

    let data = board.get_json("/api/recent?hours=24");
    assert_eq!(data["rolling"], json!(true));
    assert_eq!(data["hours"], json!(24));
    // Kit::new 默认预置了 MIDNIGHT 和 MIDNIGHT + 300 两轮, 加上 yday_in 与 today_in 共 4 轮; too_old(25h前) 必须被排除
    assert_eq!(data["settled"], json!(4));
    let starts: Vec<i64> = data["rounds"].as_array().unwrap().iter().map(|r| r[0].as_i64().unwrap()).collect();
    assert_eq!(starts, vec![yday_in, MIDNIGHT, MIDNIGHT + 300, today_in]);
    assert!(!starts.contains(&too_old));

    // 边界参数校验
    board.ask("GET", "/api/recent?hours=0").expect(400);
    board.ask("GET", "/api/recent?hours=999").expect(400);
}

#[test]
fn cohorts_api_finds_synchronized_same_side_peers_and_timing_gap() {
    let board = Kit::new("analytics-cohorts").open();
    let follower = "0x3333333333333333333333333333333333333333";
    let leader = "0x5555555555555555555555555555555555555555";
    let random = "0x4444444444444444444444444444444444444444";
    let slow_same = "0x6666666666666666666666666666666666666666";
    // 5 轮中 follower 全部晚 4 秒同向进场, leader 全部早 3 秒同向进场, random 反方向且晚 90 秒, slow_same 同方向但晚 45 秒(非同步)
    for i in 0..5 {
        let st = MIDNIGHT + (i as i64) * 300;
        let side = if i % 2 == 0 { "Up" } else { "Down" };
        let opp = if side == "Up" { "Down" } else { "Up" };
        settle_custom(
            &board.bench.cache,
            SERIES,
            300,
            st,
            vec![
                fill_event(10 + i * 5, st, 20, ALICE, BOB, side, side, 200, 50),
                fill_event(11 + i * 5, st, 24, follower, BOB, side, side, 180, 52),
                fill_event(12 + i * 5, st, 17, leader, BOB, side, side, 170, 49),
                fill_event(13 + i * 5, st, 110, random, BOB, opp, side, 120, 48),
                fill_event(14 + i * 5, st, 65, slow_same, BOB, side, side, 150, 51),
            ],
        );
    }

    let data = board.get_json(&format!("/api/cohorts?address={ALICE}&end={}&days=1", day()));
    assert_eq!(data["scannedRounds"], json!(5));
    let rows = data["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "只有 follower 和 leader 应满足同向且 15 秒内同步, 晚 45 秒的 slow_same 应被排除: {rows:?}");
    assert_eq!(data["found"], json!(2), "没截断时, 一共找到的就是列出来的");
    let by_addr: std::collections::HashMap<String, &Value> = rows
        .iter()
        .map(|r| (r["address"].as_str().unwrap().to_lowercase(), r))
        .collect();
    let f_row = by_addr[follower];
    assert_eq!(f_row["overlap"], json!(5));
    assert_eq!(f_row["sameSide"], json!(5));
    assert_eq!(f_row["close15s"], json!(5));
    assert!((f_row["closeRate"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert!((f_row["avgGap"].as_f64().unwrap() - 4.0).abs() < 1e-6);
    let l_row = by_addr[leader];
    assert!((l_row["avgGap"].as_f64().unwrap() + 3.0).abs() < 1e-6);

    board.ask("GET", &format!("/api/cohorts?address=not-an-address&end={}&days=1", day())).expect(400);
    // 一轮都没玩过的: 没有可扫的, 找到 0 个
    let nobody = "0x7777777777777777777777777777777777777777";
    let none = board.get_json(&format!("/api/cohorts?address={nobody}&end={}&days=1", day()));
    assert_eq!((&none["found"], &none["rows"]), (&json!(0), &json!([])));
}

/// 只列同步最强的 20 个, 但一共有多少个符合条件的也写明(以前页面写"发现 20 个", 看着像就这么多)。
#[test]
fn cohorts_say_how_many_matched_beyond_the_twenty_listed() {
    let board = Kit::new("analytics-cohorts-found").open();
    let peer = |n: usize| format!("0x{:040x}", 0xaaaa_0000_0000u64 + n as u64);
    for round in 0..4usize {
        let st = MIDNIGHT + (round as i64) * 300;
        let mut events = vec![fill_event(round * 100 + 1, st, 20, ALICE, BOB, "Up", "Up", 200, 50)];
        for n in 0..25usize {
            // 第 n 个晚 n / 2 秒进场(都在 15 秒内); 前 5 个只玩 3 轮, 同步最弱
            if n >= 5 || round < 3 {
                events.push(fill_event(round * 100 + 2 + n, st, 20 + (n as i64) / 2, &peer(n), BOB, "Up", "Up", 100 + n as u64, 50));
            }
        }
        settle_custom(&board.bench.cache, SERIES, 300, st, events);
    }
    let data = board.get_json(&format!("/api/cohorts?address={ALICE}&end={}&days=1", day()));
    let rows = data["rows"].as_array().unwrap();
    assert_eq!((rows.len(), &data["found"]), (20, &json!(25)));
    let listed: Vec<String> = rows.iter().map(|row| row["address"].as_str().unwrap().to_lowercase()).collect();
    for n in 0..25usize {
        assert_eq!(listed.contains(&peer(n)), n >= 5, "留下的应当是同步最强的 20 个: 第 {n} 个");
    }
}

/// 近 24 小时(from、to): 只扫这一段时间里开始的轮次, 跨着零点也不多算; 双方各玩了几轮、重合度也在这一段里数。
#[test]
fn cohorts_api_counts_only_the_rounds_inside_a_window() {
    let board = Kit::new("analytics-cohorts-window").open();
    let near = "0x3333333333333333333333333333333333333333";
    let stale = "0x4444444444444444444444444444444444444444";
    // 昨天 23:30 到今天 0:25 的 12 轮 ALICE 都买 Up; near 跟了 23:50 – 0:10 的 4 轮和后面 2 轮, stale 跟的多半在 23:50 以前
    for round in -6..6i64 {
        let st = MIDNIGHT + round * 300;
        let tx = (round + 6) as usize * 10;
        let mut events = vec![fill_event(tx + 1, st, 20, ALICE, BOB, "Up", "Up", 200, 50)];
        if (-2..2).contains(&round) || round >= 4 {
            events.push(fill_event(tx + 2, st, 24, near, BOB, "Up", "Up", 180, 50));
        }
        if round <= -2 {
            events.push(fill_event(tx + 3, st, 26, stale, BOB, "Up", "Up", 170, 50));
        }
        settle_custom(&board.bench.cache, SERIES, 300, st, events);
    }
    let ask = |query: &str| board.get_json(&format!("/api/cohorts?address={ALICE}&end={}&{query}", day()));
    let list = |data: &Value| -> Vec<Value> {
        let line = |row: &Value| json!([row["address"], row["overlap"], row["peerRounds"], row["jaccard"]]);
        data["rows"].as_array().unwrap().iter().map(line).collect()
    };
    // 整两天: 12 轮都算, 两个都在
    let whole = ask("days=2");
    assert_eq!((&whole["scannedRounds"], &whole["found"]), (&json!(12), &json!(2)));
    assert_eq!(list(&whole), [json!([near, 6, 6, 0.5]), json!([stale, 5, 5, 5.0 / 12.0])]);
    // 23:50 – 0:10: 只有 4 轮; stale 只重合 1 轮, 不够; near 在这一段里也就玩了这 4 轮
    let part = ask(&format!("days=1&from={}&to={}", MIDNIGHT - 600, MIDNIGHT + 600));
    assert_eq!((&part["scannedRounds"], &part["found"]), (&json!(4), &json!(1)));
    assert_eq!(list(&part), [json!([near, 4, 4, 1.0])]);
    // 刚过零点: 这一段都在昨天, end 已经是今天了, 照样扫得到
    let before = ask(&format!("days=1&from={}&to={MIDNIGHT}", MIDNIGHT - 1800));
    assert_eq!((&before["scannedRounds"], list(&before)), (&json!(6), vec![json!([stale, 5, 5, 5.0 / 6.0])]));
    board.ask("GET", &format!("/api/cohorts?address={ALICE}&end={}&days=1&from=99999999999999&to=99999999999999", day())).expect(400);
}

#[test]
fn correlate_api_measures_same_interval_sync_and_skips_other_intervals() {
    let board = multi_board("analytics-correlate");
    // 4 轮对齐: 第 0,1 轮 BTC/ETH 同时 Up; 第 2 轮 BTC Up / ETH Down; 第 3 轮同时平局
    let cases = [
        (0, "Up", "Up"),
        (1, "Up", "Up"),
        (2, "Up", "Down"),
        (3, "Tie", "Tie"),
    ];
    for (i, bw, ew) in cases {
        let st = MIDNIGHT + i * 300;
        settle_custom(&board.bench.cache, SERIES, 300, st, vec![fill_event(100 + i as usize, st, 20, ALICE, BOB, "Up", bw, 100, 50)]);
        settle_custom(&board.bench.cache, ETH, 300, st, vec![fill_event(200 + i as usize, st, 20, ALICE, BOB, "Up", ew, 100, 50)]);
    }
    // 15m 黄金市场同日有数据, 但周期不同不应出现在 BTC 5m 联动表里
    settle_custom(&board.bench.cache, XAU, 900, MIDNIGHT, vec![fill_event(300, MIDNIGHT, 20, ALICE, BOB, "Up", "Up", 100, 50)]);

    let data = board.get_json(&format!("/api/correlate?end={}&days=1", day()));
    let markets = data["markets"].as_array().unwrap();
    assert_eq!(markets.len(), 1, "只应对比同为 5m 周期的 ETH: {markets:?}");
    let eth = &markets[0];
    assert_eq!(eth["series"], json!(ETH));
    assert_eq!(eth["overlap"], json!(3)); // 排除同时平局那轮
    assert_eq!(eth["same"], json!(2));
    assert_eq!(eth["bothTie"], json!(1));
    assert!((eth["sameRate"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-6);
}

/// 近 24 小时的联动: 只数开始时间在这一段里的轮次(和近 24 小时排行榜一样), 跨着零点也连着; 更早的、还没收盘的不算。
#[test]
fn correlate_api_can_cover_the_last_24_hours() {
    let board = multi_board("analytics-correlate-hours");
    let (noon, day) = (MIDNIGHT + 12 * 3600, 24 * 3600);
    let cases = [
        (noon - day - 300, "Up", "Down"), // 太早
        (noon - day, "Up", "Up"),         // 这一段的第一轮
        (MIDNIGHT - 300, "Down", "Up"),
        (MIDNIGHT + 600, "Down", "Down"),
        (noon - 300, "Tie", "Tie"),
        (noon, "Up", "Down"), // 还没收盘
    ];
    for (i, (st, bw, ew)) in cases.into_iter().enumerate() {
        settle_custom(&board.bench.cache, SERIES, 300, st, vec![fill_event(100 + i, st, 20, ALICE, BOB, "Up", bw, 100, 50)]);
        settle_custom(&board.bench.cache, ETH, 300, st, vec![fill_event(200 + i, st, 20, ALICE, BOB, "Up", ew, 100, 50)]);
    }
    let ask = || board.get_json("/api/correlate?hours=24");
    let data = ask();
    assert_eq!(pick(&data, &["hours", "first", "until"]), json!([24, noon - day, noon]));
    assert_eq!((data.get("days"), data.get("dates"), data["base"]["series"].clone()), (None, None, json!(SERIES)));
    // 基准市场: 这四轮以外还有自带的今天 00:00、00:05 两轮
    assert_eq!(data["baseSettled"], json!(6));
    assert_eq!(data["baseSettled"], board.get_json("/api/recent?hours=24")["settled"]);
    assert_eq!(each(&data["markets"], |item| pick(item, &["series", "overlap", "same", "bothTie"])), json!([[ETH, 3, 2, 1]]));
    // 又过了一轮: 第一轮出去, 中午那一轮进来
    board.bench.clock.advance(300.0);
    let data = ask();
    assert_eq!((data["first"].clone(), data["baseSettled"].clone()), (json!(noon + 300 - day), json!(6)));
    assert_eq!(each(&data["markets"], |item| pick(item, &["series", "overlap", "same", "bothTie"])), json!([[ETH, 3, 1, 1]]));
    for wrong in ["0", "49", "x"] {
        let fail = board.ask("GET", &format!("/api/correlate?hours={wrong}")).expect(400);
        assert_eq!(fail["error"], "hours 应当是 1 ~ 48 小时");
    }
}

#[test]
fn copycheck_api_replays_recorded_book_delays_and_handles_missing_store() {
    let board = Kit::new("analytics-copycheck").open();
    let st0 = MIDNIGHT + 300;
    settle_custom(&board.bench.cache, SERIES, 300, st0, vec![fill_event(1, st0, 30, ALICE, BOB, "Up", "Up", 200, 50)]);

    // 1) 尚未创建订单簿数据库时, 返回 available: false 而不是报错
    let missing = board.get_json(&format!("/api/copycheck?address={ALICE}&end={}&days=1&budget=100", day()));
    assert_eq!(missing["available"], json!(false));

    // 2) 写入真实录制的订单簿: 在 t=30s (卖一 0.52) -> t=32s (0.55) -> t=35s (0.60) -> t=40s (0.70) 逐步涨价
    let store = Store::open(&board.bench.dir.0.join("predict_book.sqlite3")).unwrap();
    let info = RoundInfo {
        slug: slug_of(st0),
        start: st0,
        end: st0 + 300,
        market_id: 8801,
        title: "Copycheck Test".into(),
        precision: 2,
        fee_bps: Some(200),
        status: "RESOLVED".into(),
        trading_status: "CLOSED".into(),
        start_price: Some(98000.0),
        end_price: Some(98100.0),
        result: Some(RoundResult::Up),
    };
    store.save_round(SERIES, &info).unwrap();
    for sec in 25..=50 {
        let ask: u16 = if sec < 32 { 52 } else if sec < 35 { 55 } else if sec < 40 { 60 } else { 70 };
        let bid = ask - 2;
        let data = encode_frame(None, &book(&[(bid, 100_000)], &[(ask, 100_000)]));
        store.add_frame(8801, (st0 + sec) * 1000, (st0 + sec) * 1000, &data).unwrap();
    }
    store.finish_round(SERIES, st0).unwrap();
    drop(store);

    let reply = board.get_json(&format!("/api/copycheck?address={ALICE}&end={}&days=1&budget=100", day()));
    assert_eq!(reply["available"], json!(true));
    assert_eq!(reply["recordedMatched"], json!(1));
    let delays = reply["delays"].as_array().unwrap();
    assert_eq!(delays.len(), 4);
    let prices: Vec<f64> = delays.iter().map(|d| d["follow"]["avgPrice"].as_f64().unwrap()).collect();
    // 随延迟增大, 真实成交均价应严格递增 (0.52 < 0.55 < 0.60 < 0.70), ROI 严格递减
    assert!((prices[0] - 0.52).abs() < 0.005, "{prices:?}");
    assert!((prices[1] - 0.55).abs() < 0.005, "{prices:?}");
    assert!((prices[2] - 0.60).abs() < 0.005, "{prices:?}");
    assert!((prices[3] - 0.70).abs() < 0.005, "{prices:?}");
    let rois: Vec<f64> = delays.iter().map(|d| d["follow"]["roi"].as_f64().unwrap()).collect();
    assert!(rois[0] > rois[1] && rois[1] > rois[2] && rois[2] > rois[3], "延迟越长 ROI 应越低: {rois:?}");
}

#[test]
fn analytics_frontend_calc_and_safety_checks() {
    for file in [
        "js/data.js", "js/app.js", "js/all.js", "js/live.js",
        "js/board.js", "js/watch.js", "js/address.js", "js/rounds.js",
        "js/strategy.js", "js/versus.js",
    ] {
        let src = embedded(file);
        assert!(!src.contains("innerHTML"), "{file} 不应使用 innerHTML");
        assert!(!src.contains("outerHTML"), "{file} 不应使用 outerHTML");
        assert!(!src.contains("insertAdjacentHTML"), "{file} 不应使用 insertAdjacentHTML");
    }
    let app_src = embedded("js/app.js");
    assert!(
        app_src.contains("if (current && current.route === route.view + '/' + route.arg && current.ctx) current.ctx.params = clean;"),
        "PB.setParams 必须同步更新 current.ctx.params, 否则页内 redraw 会读到旧 tab/筛选参数"
    );
    let watch_src = embedded("js/watch.js");
    assert!(watch_src.contains("function momentumCacheFor(range)"), "watch.js 应缓存近期状态基线避免切页签重复合并 7 天榜单");
    assert!(watch_src.contains("jobs.values.set(entry.key, found)"), "watch.js 应同步缓存已解析逐轮结果避免切页签闪烁");

    let mut script = String::from(
        "global.window = global; global.addEventListener = () => {}; global.document = { addEventListener: () => {} };",
    );
    for name in ["util.js", "data.js"] {
        script.push_str(&format!("require({});", script_file(name)));
    }
    script.push_str(
        r#"
        PB.R = {
          address: 0, pnl: 1, rounds: 2, wins: 3, losses: 4, dir_rounds: 5, dir_wins: 6,
          buy_a: 7, buy_b: 8, buy_shares_a: 9, buy_shares_b: 10, sell_a: 11, sell_b: 12,
          sell_shares_a: 13, sell_shares_b: 14, fees: 15, rebates: 16, maker_volume: 17,
          taker_volume: 18, fills: 19, last: 20, buy_pre: 21, daysActive: 22, daysWon: 23, oversold: 24, edge_sq: 25, edge_var: 26
        };
        const M = PB.MICRO;
        // 10 轮一共买了 2000 份, 没扣手续费赚了 310: 平均每份多拿回 0.155
        const row = ['0xaaa', 300 * M, 10, 7, 3, 10, 7, 1000 * M, 0, 2000 * M, 0, 0, 0, 0, 0, 10 * M, 0, 0, 1000 * M, 10, 1000, 0, 2, 2, 0, 4e6, 9e6];
        const edge = PB.calc.edge(row);
        const capRet = PB.calc.capReturn(row); // pnl=300 / stake=100 -> 3.0
        const rounds = [
          { date: '2026-12-01', buy: 100 * M, sell: 0, pnl: 90 * M },
          { date: '2026-12-01', buy: 200 * M, sell: 0, pnl: 100 * M },
          { date: '2026-12-01', buy: 100 * M, sell: 0, pnl: -50 * M },
          { date: '2026-12-02', buy: 100 * M, sell: 0, pnl: 80 * M },
          { date: '2026-12-02', buy: 100 * M, sell: 0, pnl: 40 * M },
          { date: '2026-12-02', buy: 100 * M, sell: 0, pnl: 40 * M },
        ];
        const q = PB.calc.qualityStats(row, rounds, { amount: 50 * M }, 1000 * M);
        const q24 = PB.calc.qualityStats(row, rounds, { amount: 50 * M }, 1000 * M, { effectiveDays: 1 });
        const curStrong = ['0xaaa', 180 * M, 6, 5, 1, 6, 5, 600 * M, 0, 1200 * M, 0, 0, 0, 0, 0, 5 * M, 0, 0, 600 * M, 6, 2000, 0, 1, 1];
        const baseMed = ['0xaaa', 100 * M, 20, 10, 10, 20, 10, 2000 * M, 0, 4000 * M, 0, 0, 0, 0, 0, 15 * M, 0, 0, 2000 * M, 20, 2000, 0, 5, 3];
        const momUp = PB.calc.watchMomentum(curStrong, null, baseMed, { dates: ['a','b','c','d','e','f','g'], days: [1,2,3,4,5] });
        const curWeak = ['0xaaa', -90 * M, 6, 1, 5, 6, 1, 600 * M, 0, 1200 * M, 0, 0, 0, 0, 0, 5 * M, 0, 0, 600 * M, 6, 2000, 0, 1, 0];
        const momDown = PB.calc.watchMomentum(curWeak, null, baseMed, { dates: ['a','b','c','d','e','f','g'], days: [1,2,3,4,5] });
        // 1 天快照自比(不能把亏损号误判为"稳健")
        const momSelf = PB.calc.watchMomentum(curWeak, null, curWeak, { dates: ['2026-12-01'], days: [1] });
        const zeroNegPct = PB.fmt.signedPct(-0.00001, 1);
        const zeroPosPct = PB.fmt.signedPct(0.00001, 1);
        const A1 = '0x1111111111111111111111111111111111111111';
        const A2 = '0x2222222222222222222222222222222222222222';
        const A3 = '0x3333333333333333333333333333333333333333';
        const A4 = '0x4444444444444444444444444444444444444444';
        const A5 = '0x5555555555555555555555555555555555555555';
        const A6 = '0x6666666666666666666666666666666666666666';
        const parsedText = PB.parseRemarkImport([
          '# 筛选范围,全部已备注地址',
          '地址,备注名,是否观察',
          `${A1}, 操控钱包 1号`,
          `聪明钱主号 ${A2}`,
          `1. 尾盘狙击手: ${A3}`,
          `"${A4}","大户, 做市商",否`,
          `${A5}\t集群副号`,
          `${A1} 操控钱包1号-覆盖`,
          `${A6}`,
          'not-an-address-line',
        ].join('\n'));
        const parsedJson = PB.parseRemarkImport(JSON.stringify({ names: { [' ' + A1 + ' ']: 'JSON备注1', [A2]: '   ', [A3]: true, [A4]: { pnl: 1 }, [A5]: 123 } }));
        const parsedWatch = PB.parseRemarkImport(JSON.stringify({ items: [{ address: A3, label: '观察导出名', note: '忽略' }] }));
        const parsedEdges = PB.parseRemarkImport([
          '地址,备注名,是否观察,观察备注,平台昵称',
          `${A1},,是,只写了观察备注,alice`,
          `${A2},真实备注,否,,bob`,
          `1,${A3},,123.45`,
          `${A4} 做市商, 主号`,
        ].join('\n'));
        process.stdout.write(JSON.stringify({ edge, capRet, q, q24Daily: q24.dailyCapEff, momUp: momUp.state, momDown: momDown.state, momSelf: momSelf.state, zeroNegPct, zeroPosPct, parsedText, parsedJson, parsedWatch, parsedEdges }));
        "#,
    );
    let Some(out) = run_node(&script, &json!({})) else {
        panic!("Node 必须可用以执行前端指标计算断言");
    };
    assert!((out["edge"].as_f64().unwrap() - 0.155).abs() < 1e-9, "{out}");
    assert!((out["capRet"].as_f64().unwrap() - 3.0).abs() < 1e-9, "{out}");
    // estCapital = maxStake(200M) + dd(50M) = 250M; turnover = 1000M / 250M = 4.0; calmar = 300M / 50M = 6.0
    assert_eq!(out["q"]["estCapital"], json!(250_000_000));
    assert!((out["q"]["turnover"].as_f64().unwrap() - 4.0).abs() < 1e-9);
    assert!((out["q"]["calmar"].as_f64().unwrap() - 6.0).abs() < 1e-9);
    // 滚动 24H 按 effectiveDays=1 折算, 不应因为跨午夜被除以 2
    assert!((out["q24Daily"].as_f64().unwrap() - 1.2).abs() < 1e-9);
    // top3 wins = 100 + 90 + 80 = 270M, trimmedPnl = 300 - 270 = 30M
    assert_eq!(out["q"]["trimmedPnl"], json!(30_000_000));
    assert_eq!(out["momUp"], json!("up"));
    assert_eq!(out["momDown"], json!("down"));
    assert_eq!(out["momSelf"], json!("thin"));
    assert_eq!(out["zeroNegPct"], json!("0.0%"));
    assert_eq!(out["zeroPosPct"], json!("0.0%"));

    // 批量备注解析器断言
    let pt = &out["parsedText"];
    assert_eq!(pt["entries"].as_array().unwrap().len(), 5, "{pt}");
    assert_eq!(pt["entries"][0]["name"], json!("操控钱包1号-覆盖"));
    assert_eq!(pt["entries"][1]["name"], json!("聪明钱主号"));
    assert_eq!(pt["entries"][2]["name"], json!("尾盘狙击手"));
    assert_eq!(pt["entries"][3]["name"], json!("大户, 做市商"));
    assert_eq!(pt["entries"][4]["name"], json!("集群副号"));
    assert_eq!(pt["dup"], json!(1));
    assert_eq!(pt["noName"], json!(1));
    assert_eq!(pt["bad"], json!(1));
    assert_eq!(out["parsedJson"]["entries"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["parsedJson"]["entries"][0]["name"], json!("JSON备注1"));
    assert_eq!(out["parsedJson"]["noName"], json!(1));
    assert_eq!(out["parsedJson"]["bad"], json!(3), "非字符串 JSON 值(bool/object/number)必须拒绝, 不能强转成 'true'/'[object Object]'");
    assert_eq!(out["parsedWatch"]["entries"][0]["name"], json!("观察导出名"));

    // 导出备注 CSV / 榜单 CSV 空备注列与空格+逗号备注回归
    let pe = &out["parsedEdges"];
    assert_eq!(pe["entries"].as_array().unwrap().len(), 2, "空备注 CSV 行不得错抓后续列当作备注: {pe}");
    assert_eq!(pe["entries"][0]["address"], json!("0x2222222222222222222222222222222222222222"));
    assert_eq!(pe["entries"][0]["name"], json!("真实备注"));
    assert_eq!(pe["entries"][1]["address"], json!("0x4444444444444444444444444444444444444444"));
    assert_eq!(pe["entries"][1]["name"], json!("做市商, 主号"));
    assert_eq!(pe["noName"], json!(2), "两条空备注 CSV 行必须计入 noName");
}

#[test]
fn hedged_pair_is_excluded_from_directional_exposure_and_copycheck_respects_window_and_lag() {
    let board = Kit::new("analytics-hedged-causal").open();
    let st0 = MIDNIGHT + 300;
    let st1 = MIDNIGHT + 600;
    // st0: ALICE 等份额双边对冲 (100 Up @ 0.40 + 100 Down @ 0.58), 净敞口为 0, 不应被当成看跌定向交易
    settle_custom(
        &board.bench.cache,
        SERIES,
        300,
        st0,
        vec![
            fill_event(1, st0, 20, ALICE, BOB, "Up", "Up", 100, 40),
            fill_event(2, st0, 21, ALICE, BOB, "Down", "Up", 100, 58),
        ],
    );
    // st1: ALICE 真正净多 100 Up @ 0.50 (t=30s)
    settle_custom(
        &board.bench.cache,
        SERIES,
        300,
        st1,
        vec![fill_event(3, st1, 30, ALICE, BOB, "Up", "Up", 100, 50)],
    );

    let store = Store::open(&board.bench.dir.0.join("predict_book.sqlite3")).unwrap();
    for (mid, st) in [(8901, st0), (8902, st1)] {
        store
            .save_round(
                SERIES,
                &RoundInfo {
                    slug: slug_of(st),
                    start: st,
                    end: st + 300,
                    market_id: mid,
                    title: "Causal Test".into(),
                    precision: 2,
                    fee_bps: Some(200),
                    status: "RESOLVED".into(),
                    trading_status: "CLOSED".into(),
                    start_price: Some(98000.0),
                    end_price: Some(98100.0),
                    result: Some(RoundResult::Up),
                },
            )
            .unwrap();
    }
    // st1 盘口: t=29s 便宜(0.45, 交易前不可偷看!), t=30s 正常(0.56), t=32s 交易所冻住(upd_ms 滞后 20s 应跳过), t=33s 正常(0.61)
    let f29 = encode_frame(None, &book(&[(43, 100_000)], &[(45, 100_000)]));
    let f30 = encode_frame(None, &book(&[(54, 100_000)], &[(56, 100_000)]));
    let f32_frozen = encode_frame(None, &book(&[(40, 100_000)], &[(42, 100_000)]));
    let f33 = encode_frame(None, &book(&[(59, 100_000)], &[(61, 100_000)]));
    store.add_frame(8902, (st1 + 29) * 1000, (st1 + 29) * 1000 - 100, &f29).unwrap();
    store.add_frame(8902, (st1 + 30) * 1000 + 200, (st1 + 30) * 1000 + 100, &f30).unwrap();
    store.add_frame(8902, (st1 + 32) * 1000, (st1 + 12) * 1000, &f32_frozen).unwrap();
    store.add_frame(8902, (st1 + 33) * 1000, (st1 + 33) * 1000 - 100, &f33).unwrap();
    store.finish_round(SERIES, st0).unwrap();
    store.finish_round(SERIES, st1).unwrap();
    drop(store);

    let reply = board.get_json(&format!("/api/copycheck?address={ALICE}&end={}&days=1&budget=100", day()));
    // 两轮都算它成交过的; st0 没录到盘口, 只有 st1 放得出来
    assert_eq!((&reply["totalDirectional"], &reply["totalRecorded"]), (&json!(2), &json!(1)), "{reply}");
    assert_eq!(reply["recordedMatched"], json!(1), "{reply}");
    let delays = reply["delays"].as_array().unwrap();
    // +0s 必须取 t=30.2s 的 0.56, 不可偷看 t=29s 的 0.45
    assert!((delays[0]["follow"]["avgPrice"].as_f64().unwrap() - 0.56).abs() < 0.005, "{delays:?}");
    // +2s 必须跳过滞后 20s 的冻结帧(0.42), 取 t=33s 的 0.61
    assert!((delays[1]["follow"]["avgPrice"].as_f64().unwrap() - 0.61).abs() < 0.005, "{delays:?}");

    // 只看不包含 st1 的那一段: 剩下的 st0 没录到盘口, 没有可放的
    let empty_win = board.get_json(&format!(
        "/api/copycheck?address={ALICE}&end={}&days=1&from={}&to={}",
        day(),
        MIDNIGHT,
        st1
    ));
    assert_eq!((&empty_win["totalDirectional"], &empty_win["scannedRounds"], &empty_win["delays"]), (&json!(1), &json!(0), &json!([])), "{empty_win}");
}

#[test]
fn pair_compare_distinguishes_sync_same_opp_rotation_and_signal_only() {
    let board = Kit::new("analytics-pair-forensics").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let opp_wallet = "0x4444444444444444444444444444444444444444";
    let rot_a = "0x5555555555555555555555555555555555555555";
    let rot_b = "0x6666666666666666666666666666666666666666";
    let late_wallet = "0x7777777777777777777777777777777777777777";

    // 10 轮:
    // - ALICE vs BOB: 每轮同向, BOB 稳定比 ALICE 晚 +2s, 买入额为 ALICE 的 0.5x -> sync_same
    // - ALICE vs opp_wallet: 每轮反向, 时差 +1s -> sync_opp
    // - ALICE vs late_wallet: 每轮同向, 但时差分散在 +45s..+135s -> signal_only
    // - rot_a vs rot_b: 偶数轮只 rot_a 打(t=20s), 奇数轮只 rot_b 打(t=22s), 同小时同节奏 0 重合 -> rotation
    for i in 0..10i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        let side = if i % 2 == 0 { "Up" } else { "Down" };
        let opp_side = if side == "Up" { "Down" } else { "Up" };
        let mut evs = vec![
            fill_event((i * 10 + 1) as usize, st, 20, ALICE, maker, side, "Up", 200, 50),
            fill_event((i * 10 + 2) as usize, st, 22, BOB, maker, side, "Up", 100, 50),
            fill_event((i * 10 + 3) as usize, st, 21, opp_wallet, maker, opp_side, "Up", 150, 50),
            fill_event((i * 10 + 4) as usize, st, 65 + i * 10, late_wallet, maker, side, "Up", 100, 50),
        ];
        if i % 2 == 0 {
            evs.push(fill_event((i * 10 + 5) as usize, st, 20, rot_a, maker, "Up", "Up", 100, 50));
        } else {
            evs.push(fill_event((i * 10 + 6) as usize, st, 22, rot_b, maker, "Up", "Up", 100, 50));
        }
        settle_custom(&board.bench.cache, SERIES, 300, st, evs);
    }

    // 1) 同向同步 + 固定 0.5x 仓位倍数 + 稳定 B 滞后 A (+2s 且 10/10 轮 A 先动手)
    let same = board.get_json(&format!("/api/pair?a={ALICE}&b={BOB}&end={}&days=1", day()));
    assert_eq!(same["verdict"]["code"], json!("sync_same"), "{same}");
    assert!(same["verdict"]["label"].as_str().unwrap().contains("B 滞后 A"), "{same}");
    assert_eq!(same["summary"]["overlapRounds"], json!(10));
    assert_eq!(same["summary"]["sameSide"], json!(10));
    assert_eq!(same["summary"]["sync5s"], json!(10));
    assert!((same["summary"]["medianGap"].as_f64().unwrap() - 2.0).abs() < 1e-6);
    assert!((same["summary"]["medianSizeRatio"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    assert!((same["summary"]["hourCosine"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(same["histogram"][5]["same"], json!(10), "+1~+5s 桶应聚集全部 10 轮同向");
    assert_eq!(same["rounds"][0]["win"], json!(0), "Up 结算的轮次 win 应为 0(与 cache.rs 口径一致)");
    assert_eq!(same["rounds"][0]["bucket"], json!(5));

    // 2) 同步反向对冲/对敲
    let opp = board.get_json(&format!("/api/pair?a={ALICE}&b={opp_wallet}&end={}&days=1", day()));
    assert_eq!(opp["verdict"]["code"], json!("sync_opp"), "{opp}");
    assert_eq!(opp["summary"]["oppSide"], json!(10));
    assert_eq!(opp["summary"]["sync5s"], json!(10));

    // 3) 同向但时差分散(公共信号, 非集群)
    let sig = board.get_json(&format!("/api/pair?a={ALICE}&b={late_wallet}&end={}&days=1", day()));
    assert_eq!(sig["verdict"]["code"], json!("signal_only"), "{sig}");
    assert_eq!(sig["summary"]["sameSide"], json!(10));
    assert_eq!(sig["summary"]["sync15s"], json!(0));

    // 4) 轮换分号(0 重合但相邻轮次交替切换 + 作息与入场节奏一致)
    let rot = board.get_json(&format!("/api/pair?a={rot_a}&b={rot_b}&end={}&days=1", day()));
    assert_eq!(rot["verdict"]["code"], json!("rotation"), "{rot}");
    assert_eq!(rot["summary"]["overlapRounds"], json!(0));
    assert_eq!(rot["summary"]["adjacentSwitches"], json!(9));
    assert!((rot["summary"]["hourCosine"].as_f64().unwrap() - 1.0).abs() < 1e-6);

    // 5) 窗口截取(from/to)
    let sub = board.get_json(&format!(
        "/api/pair?a={ALICE}&b={BOB}&end={}&days=1&from={}&to={}",
        day(),
        MIDNIGHT + 300,
        MIDNIGHT + 1200
    ));
    assert_eq!(sub["summary"]["overlapRounds"], json!(3), "{sub}");

    // 6) 相同地址应返回 400
    assert_eq!(board.get(&format!("/api/pair?a={ALICE}&b={ALICE}&end={}&days=1", day())).status, 400);
}

#[test]
fn cohorts_and_pair_detect_last_trade_sync_and_session_jaccard() {
    let board = Kit::new("analytics-last-jaccard").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let twin = "0x3333333333333333333333333333333333333333";
    let spam_bot = "0x4444444444444444444444444444444444444444";
    let finish_sync = "0x5555555555555555555555555555555555555555";

    // 共 10 轮:
    // - 前 5 轮: ALICE (首20s, 末120s), twin (首22s, 末122s, 只打这 5 轮 -> jaccard=1.0),
    //            spam_bot (首22s, 末122s, 但 10 轮全打 -> jaccard=0.5),
    //            finish_sync (首65s 差45s, 但末笔 121s 仅差 1s, 只打这 5 轮 -> 靠末笔收手同步也能被识别!)
    // - 后 5 轮: 只有 spam_bot 在打
    for i in 0..10i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        let mut evs = vec![
            fill_event((i * 20 + 1) as usize, st, 22, spam_bot, maker, "Up", "Up", 100, 50),
            fill_event((i * 20 + 2) as usize, st, 122, spam_bot, maker, "Up", "Up", 100, 52),
        ];
        if i < 5 {
            evs.extend([
                fill_event((i * 20 + 3) as usize, st, 20, ALICE, maker, "Up", "Up", 100, 50),
                fill_event((i * 20 + 4) as usize, st, 120, ALICE, maker, "Up", "Up", 100, 52),
                fill_event((i * 20 + 5) as usize, st, 22, twin, maker, "Up", "Up", 100, 50),
                fill_event((i * 20 + 6) as usize, st, 122, twin, maker, "Up", "Up", 100, 52),
                fill_event((i * 20 + 7) as usize, st, 65, finish_sync, maker, "Up", "Up", 100, 50),
                fill_event((i * 20 + 8) as usize, st, 121, finish_sync, maker, "Up", "Up", 100, 52),
            ]);
        }
        settle_custom(&board.bench.cache, SERIES, 300, st, evs);
    }

    // 1) cohorts 应同时识别 twin、spam_bot、finish_sync, 且 twin 因场次重合度 100% 排在 spam_bot (50%) 之前
    let coh = board.get_json(&format!("/api/cohorts?address={ALICE}&end={}&days=1", day()));
    let rows = coh["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "应识别 twin、spam_bot、finish_sync: {rows:?}");
    assert_eq!(rows[0]["address"].as_str().unwrap().to_lowercase(), twin, "场次重合 100% 的 twin 应排首位: {rows:?}");
    assert!((rows[0]["jaccard"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(rows[0]["closeBoth15s"], json!(5));
    let by_addr: std::collections::HashMap<String, &Value> = rows
        .iter()
        .map(|r| (r["address"].as_str().unwrap().to_lowercase(), r))
        .collect();
    assert!((by_addr[spam_bot]["jaccard"].as_f64().unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(by_addr[finish_sync]["close15s"], json!(0));
    assert_eq!(by_addr[finish_sync]["closeLast15s"], json!(5));
    assert!((by_addr[finish_sync]["avgGapLast"].as_f64().unwrap() - 1.0).abs() < 1e-6);

    // 2) pair_compare 对比 ALICE vs finish_sync: 首笔差 +45s, 但末笔差 +1s -> 仍能识别为末笔收手同步并给出场次重合 100% 证据
    let pair_fin = board.get_json(&format!("/api/pair?a={ALICE}&b={finish_sync}&end={}&days=1", day()));
    assert_eq!(pair_fin["verdict"]["code"], json!("sync_same"), "{pair_fin}");
    assert!(pair_fin["verdict"]["label"].as_str().unwrap().contains("末笔收手同步"), "{pair_fin}");
    assert_eq!(pair_fin["summary"]["syncLast5s"], json!(5));
    assert_eq!(pair_fin["summary"]["syncLast15s"], json!(5));
    assert!((pair_fin["summary"]["medianGapLast"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert!((pair_fin["summary"]["jaccard"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    let reasons_joined = pair_fin["verdict"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(reasons_joined.contains("收手节奏同样同步"), "{reasons_joined}");
    assert!(reasons_joined.contains("参与场次高度一致"), "{reasons_joined}");

    // 3) pair_compare 对比 ALICE vs twin: 首尾双同步 5/5
    let pair_twin = board.get_json(&format!("/api/pair?a={ALICE}&b={twin}&end={}&days=1", day()));
    assert_eq!(pair_twin["summary"]["syncBoth5s"], json!(5));
    assert_eq!(pair_twin["summary"]["syncBoth15s"], json!(5));
}

#[test]
fn round_clusters_api_groups_winning_wallets_by_first_last_time_and_historical_sessions() {
    let board = Kit::new("analytics-round-clusters").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let c1 = "0x1111111111111111111111111111111111111111";
    let c2 = "0x2222222222222222222222222222222222222222";
    let c3 = "0x3333333333333333333333333333333333333333";
    let bystander = "0x4444444444444444444444444444444444444444";
    let lose1 = "0x5555555555555555555555555555555555555555";
    let lose2 = "0x6666666666666666666666666666666666666666";
    let once1 = "0x7777777777777777777777777777777777777777";
    let once2 = "0x8888888888888888888888888888888888888888";

    // 构造 6 轮历史:
    // - {c1, c2, c3} 在全部 6 轮均买 Up(赢), 首笔 20..23s, 末笔 110..113s -> 高度疑似集群 (Jaccard=100%, commonRounds=6)
    // - {lose1, lose2} 在全部 6 轮均买 Down(输), 首笔 30..32s, 末笔 90..92s -> scope=win 时排除, scope=all 时为高度疑似集群
    // - 在最后 1 轮 (target_start):
    //   * bystander 也恰好在 22s..112s 买 Up 盈利, 但历史上仅打这 1 轮 -> 应被历史交叉验证拆出, 不稀释 {c1,c2,c3} 的重合率!
    //   * once1/once2 仅在本轮 180s..184s 买 Up 盈利 -> 应归为 round_only, 绝不误判为 high!
    let target_start = MIDNIGHT + 6 * 300;
    for i in 1..=6i64 {
        let st = MIDNIGHT + i * 300;
        let mut evs = vec![
            fill_event((i * 30 + 1) as usize, st, 20, c1, maker, "Up", "Up", 150, 50),
            fill_event((i * 30 + 2) as usize, st, 110, c1, maker, "Up", "Up", 150, 52),
            fill_event((i * 30 + 3) as usize, st, 22, c2, maker, "Up", "Up", 140, 50),
            fill_event((i * 30 + 4) as usize, st, 112, c2, maker, "Up", "Up", 140, 52),
            fill_event((i * 30 + 5) as usize, st, 23, c3, maker, "Up", "Up", 130, 50),
            fill_event((i * 30 + 6) as usize, st, 113, c3, maker, "Up", "Up", 130, 52),
            fill_event((i * 30 + 7) as usize, st, 30, lose1, maker, "Down", "Up", 100, 50),
            fill_event((i * 30 + 8) as usize, st, 90, lose1, maker, "Down", "Up", 100, 50),
            fill_event((i * 30 + 9) as usize, st, 32, lose2, maker, "Down", "Up", 100, 50),
            fill_event((i * 30 + 10) as usize, st, 92, lose2, maker, "Down", "Up", 100, 50),
        ];
        if st == target_start {
            evs.extend([
                fill_event(901, st, 22, bystander, maker, "Up", "Up", 120, 50),
                fill_event(902, st, 112, bystander, maker, "Up", "Up", 120, 52),
                fill_event(903, st, 180, once1, maker, "Up", "Up", 100, 50),
                fill_event(904, st, 184, once1, maker, "Up", "Up", 100, 51),
                fill_event(905, st, 182, once2, maker, "Up", "Up", 100, 50),
                fill_event(906, st, 185, once2, maker, "Up", "Up", 100, 51),
            ]);
        }
        settle_custom(&board.bench.cache, SERIES, 300, st, evs);
    }

    // 1) scope=win: 仅盈利钱包 -> {c1, c2, c3} 排第一且 strength=high, {once1, once2} 为 round_only, {lose1, lose2} 不出现
    let win_res = board.get_json(&format!("/api/roundclusters?start={target_start}&days=3&scope=win&gap=15"));
    assert_eq!(win_res["available"], json!(true), "{win_res}");
    let clusters = win_res["clusters"].as_array().unwrap();
    assert_eq!(clusters.len(), 2, "应识别出 {{c1,c2,c3}} 与 {{once1,once2}} 两组, bystander 被剔除不单独成组: {clusters:?}");
    let top = &clusters[0];
    assert_eq!(top["strength"], json!("high"), "{top}");
    assert_eq!(top["memberCount"], json!(3), "bystander 应被拆分出去不污染 3 人核心集群: {top}");
    assert_eq!(top["firstSpan"], json!(3));
    assert_eq!(top["lastSpan"], json!(3));
    assert_eq!(top["commonRounds"], json!(6));
    assert!((top["avgJaccard"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert!((top["avgBothSyncRate"].as_f64().unwrap() - 1.0).abs() < 1e-6);

    let second = &clusters[1];
    assert_eq!(second["strength"], json!("round_only"), "仅重合本轮的 once1/once2 必须标为 round_only: {second}");
    assert!(second["avgJaccard"].is_null(), "单轮巧合不应显示虚高重合率: {second}");

    // 2) scope=all: 应把 {lose1, lose2} 也识别为高度疑似集群
    let all_res = board.get_json(&format!("/api/roundclusters?start={target_start}&days=3&scope=all&gap=15"));
    let all_clusters = all_res["clusters"].as_array().unwrap();
    let high_clusters: Vec<&Value> = all_clusters.iter().filter(|c| c["strength"] == "high").collect();
    assert_eq!(high_clusters.len(), 2, "scope=all 应同时检出盈利集群和亏损集群: {all_clusters:?}");

    // 3) 非法参数应返回 400
    board.ask("GET", "/api/roundclusters?start=abc").expect(400);
    board.ask("GET", &format!("/api/roundclusters?start={target_start}&days=99")).expect(400);
    board.ask("GET", &format!("/api/roundclusters?start={target_start}&scope=bogus")).expect(400);
    board.ask("GET", &format!("/api/roundclusters?start={target_start}&gap=0")).expect(400);
}

#[test]
fn pair_compare_rolling_window_crosses_midnight_and_rejects_extreme_timestamps_and_stale_pairs_cache() {
    let board = Kit::new("analytics-pair-rolling-stale").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let yday_st = MIDNIGHT - 3600;
    let today_st = MIDNIGHT + 3600;
    settle_custom(
        &board.bench.cache,
        SERIES,
        300,
        yday_st,
        vec![
            fill_event(101, yday_st, 20, ALICE, maker, "Up", "Up", 150, 50),
            fill_event(102, yday_st, 22, BOB, maker, "Up", "Up", 120, 50),
        ],
    );
    settle_custom(
        &board.bench.cache,
        SERIES,
        300,
        today_st,
        vec![
            fill_event(103, today_st, 25, ALICE, maker, "Down", "Down", 150, 50),
            fill_event(104, today_st, 27, BOB, maker, "Down", "Down", 120, 50),
        ],
    );

    // 写入一条陈旧且 basis 不匹配的 pairs 缓存(假称 ALICE 与 BOB 直接互成交 $500), 应被校验丢弃
    let mut stale_pairs = crate::rounds::Stats::new();
    let mut bob_row = vec![0i64; crate::rounds::f::T_LAST + 1];
    bob_row[crate::rounds::f::BUY_A] = 500_000_000;
    bob_row[crate::rounds::f::FILLS] = 9;
    stale_pairs.insert(BOB.to_string(), bob_row);
    board
        .bench
        .cache
        .save_pairs(SERIES, ALICE, today_st, &stale_pairs, true, 9, (today_st + 400) as f64, "stale-basis-mismatch")
        .unwrap();

    // 滚动窗口横跨午夜(昨天 yday_st ~ 今天 today_st), 即使 days=1 也必须同时覆盖昨天与今天两轮
    let from = MIDNIGHT - 7200;
    let to = MIDNIGHT + 7200;
    let res = board.get_json(&format!(
        "/api/pair?a={ALICE}&b={BOB}&end={}&days=1&from={from}&to={to}",
        day()
    ));
    let starts: Vec<i64> = res["rounds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["start"].as_i64().unwrap())
        .collect();
    assert!(starts.contains(&yday_st), "滚动窗口必须包含跨午夜前一天的轮次: {res}");
    assert!(starts.contains(&today_st), "滚动窗口必须包含今天的轮次: {res}");
    assert_eq!(res["summary"]["directPairs"]["usd"], json!(0), "basis 失配的陈旧 pairs 缓存不得计入直接互成交: {res}");
    assert_eq!(res["summary"]["directPairs"]["cachedRounds"], json!(0), "basis 失配的陈旧 pairs 缓存不得计入 cachedRounds: {res}");

    // 极端超大/超晚时间戳必须统一返回 400, 绝不能 panic 或 500
    board.ask("GET", &format!("/api/pair?a={ALICE}&b={BOB}&end={}&days=1&from=99999999999999&to=99999999999999", day())).expect(400);
    board.ask("GET", &format!("/api/copycheck?address={ALICE}&end={}&days=1&from=99999999999999&to=99999999999999", day())).expect(400);
    board.ask("GET", "/api/roundclusters?start=99999999999999&days=1").expect(400);
    board.ask("GET", &format!("/api/versus?address={ALICE}&start=99999999999999")).expect(400);
}

#[test]
fn round_clusters_anti_false_positive_and_whole_group_cap() {
    // 1) 反误报: 历史反向 + 单轮路人 + 历史纯对冲, 绝不得评为 high/mid 或被单轮路人劫持 maxJaccard=1.0
    let board = Kit::new("analytics-rc-anti-fp").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let opp1 = "0x1111111111111111111111111111111111111111";
    let opp2 = "0x2222222222222222222222222222222222222222";
    let stranger = "0x3333333333333333333333333333333333333333";
    let hed1 = "0x4444444444444444444444444444444444444444";
    let hed2 = "0x5555555555555555555555555555555555555555";

    let target = MIDNIGHT + 6 * 300;
    for i in 1..=5i64 {
        let st = MIDNIGHT + i * 300;
        let evs = vec![
            // opp1 与 opp2 历史 5 轮完全反方向(同时间窗)
            fill_event((i * 20 + 1) as usize, st, 20, opp1, maker, "Up", "Up", 100, 50),
            fill_event((i * 20 + 2) as usize, st, 22, opp2, maker, "Down", "Up", 100, 50),
            // hed1 与 hed2 历史 5 轮等额双边对冲(零净方向)
            fill_event((i * 20 + 3) as usize, st, 80, hed1, maker, "Up", "Up", 100, 48),
            fill_event((i * 20 + 4) as usize, st, 81, hed1, maker, "Down", "Up", 100, 48),
            fill_event((i * 20 + 5) as usize, st, 82, hed2, maker, "Up", "Up", 100, 48),
            fill_event((i * 20 + 6) as usize, st, 83, hed2, maker, "Down", "Up", 100, 48),
        ];
        settle_custom(&board.bench.cache, SERIES, 300, st, evs);
    }
    // 目标轮: opp1/opp2/stranger 同买 Up 盈利; hed1/hed2 同买 Up 盈利
    settle_custom(
        &board.bench.cache,
        SERIES,
        300,
        target,
        vec![
            fill_event(901, target, 20, opp1, maker, "Up", "Up", 100, 50),
            fill_event(902, target, 22, opp2, maker, "Up", "Up", 100, 50),
            fill_event(903, target, 21, stranger, maker, "Up", "Up", 100, 50),
            fill_event(904, target, 80, hed1, maker, "Up", "Up", 100, 50),
            fill_event(905, target, 82, hed2, maker, "Up", "Up", 100, 50),
        ],
    );

    let res = board.get_json(&format!("/api/roundclusters?start={target}&days=3&scope=win&gap=15"));
    let clusters = res["clusters"].as_array().unwrap();
    assert_eq!(clusters.len(), 2, "应保留 opp 组与 hed 组且均不误升等级: {res}");
    for c in clusters {
        assert_eq!(c["strength"], json!("round_only"), "历史反向/纯对冲/单轮路人绝不能升级为 high/mid: {c}");
        let members = c["members"].as_array().unwrap();
        if members.iter().any(|m| m["address"] == json!(stranger)) {
            // opp1/opp2 历史 6 轮定向重合但 5 轮反向 -> avgSameRate = 1/6, stranger 历史仅 1 轮必须为 null
            assert!(c["avgSameRate"].as_f64().unwrap() < 0.25, "历史反向组同向率必须低: {c}");
            let st_m = members.iter().find(|m| m["address"] == json!(stranger)).unwrap();
            assert!(st_m["jaccardWithLead"].is_null() && st_m["sameRateWithLead"].is_null(), "单轮路人不得输出虚高重合指标: {st_m}");
        } else {
            // hed1/hed2 历史 5 轮纯对冲 + 仅本轮 1 轮定向 -> 定向重合 < 2, avgSameRate 必须为 null
            assert!(c["avgSameRate"].is_null(), "历史纯对冲仅本轮定向不得输出高同向率: {c}");
        }
    }

    // 2) 超过 80 个候选钱包时整组加载历史, 超出上限的整组标注 historyLoaded=false 且 histRounds=null, 不得从组中间截断
    //    构造 15 组 × 6 人 = 90 个盈利钱包(15 组均在 top-15 返回上限内): 前 13 组(78 人)整组加载历史, 后 2 组(12 人)整组标 historyLoaded=false
    let cap_board = Kit::new("analytics-rc-cap").open();
    let prev = MIDNIGHT + 10 * 300;
    let curr = MIDNIGHT + 11 * 300;
    let mut prev_evs = Vec::new();
    let mut curr_evs = Vec::new();
    let mut tx = 1usize;
    for g in 0..15usize {
        let base_t = 5 + (g as i64) * 18; // 15 组间隔 18s (> gap=2s), 每组 6 人跨度 1s(<= gap=2s) = 90 个盈利钱包
        for m in 0..6usize {
            let addr = format!("0x{:040x}", g * 10 + m + 1);
            prev_evs.push(fill_event(tx, prev, base_t + (m % 2) as i64, &addr, maker, "Up", "Up", 100, 50));
            tx += 1;
            curr_evs.push(fill_event(tx, curr, base_t + (m % 2) as i64, &addr, maker, "Up", "Up", 100, 50));
            tx += 1;
        }
    }
    settle_custom(&cap_board.bench.cache, SERIES, 300, prev, prev_evs);
    settle_custom(&cap_board.bench.cache, SERIES, 300, curr, curr_evs);

    let cap_res = cap_board.get_json(&format!("/api/roundclusters?start={curr}&days=3&scope=win&gap=2"));
    let cap_clusters = cap_res["clusters"].as_array().unwrap();
    let loaded: Vec<&Value> = cap_clusters.iter().filter(|c| c["historyLoaded"] == json!(true)).collect();
    let unloaded: Vec<&Value> = cap_clusters.iter().filter(|c| c["historyLoaded"] == json!(false)).collect();
    assert_eq!(loaded.len(), 13, "前 13 组(78 人 ≤ 80)应整组加载历史: {cap_res}");
    assert_eq!(unloaded.len(), 2, "后 2 组(第 14 组会让累计人数达 84 > 80)应整组标记 historyLoaded=false: {cap_res}");
    for c in &loaded {
        assert_eq!(c["memberCount"], json!(6), "已加载组不应被从中间截断: {c}");
        for m in c["members"].as_array().unwrap() {
            assert!(m["histRounds"].as_i64().is_some(), "已加载组所有成员都应有 histRounds: {m}");
        }
    }
    for c in &unloaded {
        assert_eq!(c["memberCount"], json!(6), "未加载组也应保持完整人数: {c}");
        assert_eq!(c["strength"], json!("round_only"), "未加载历史组必须保持 round_only: {c}");
        assert_eq!(c["commonRounds"], json!(1), "{c}");
        assert!(c["avgJaccard"].is_null() && c["avgSameRate"].is_null() && c["avgBothSyncRate"].is_null(), "{c}");
        for m in c["members"].as_array().unwrap() {
            assert!(m["histRounds"].is_null(), "未加载历史组成员 histRounds 必须为 null 而不是 0: {m}");
        }
    }
}

#[test]
fn cohorts_directional_jaccard_excludes_hedged_rounds_and_copycheck_preopen_and_min_lag() {
    let board = Kit::new("analytics-cohorts-copycheck-fixes").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let twin = "0x3333333333333333333333333333333333333333";

    // 1) cohorts: ALICE 与 twin 同打 4 轮定向(Up) + 3 轮双边对冲(零净方向)
    //    精准口径下 Jaccard 应以定向轮数 4 为分母 = 1.0, 不得被对冲轮拉低成 4/10
    for i in 1..=4i64 {
        let st = MIDNIGHT + i * 300;
        let offset = if i == 1 { -7 } else { 20 }; // 第 1 轮顺便测试开盘前 -7s 成交的 copycheck!
        settle_custom(
            &board.bench.cache,
            SERIES,
            300,
            st,
            vec![
                fill_event((i * 10 + 1) as usize, st, offset, ALICE, maker, "Up", "Up", 100, 50),
                fill_event((i * 10 + 2) as usize, st, offset + 2, twin, maker, "Up", "Up", 100, 50),
            ],
        );
    }
    for i in 5..=7i64 {
        let st = MIDNIGHT + i * 300;
        settle_custom(
            &board.bench.cache,
            SERIES,
            300,
            st,
            vec![
                fill_event((i * 10 + 1) as usize, st, 20, ALICE, maker, "Up", "Up", 100, 48),
                fill_event((i * 10 + 2) as usize, st, 21, ALICE, maker, "Down", "Up", 100, 48),
                fill_event((i * 10 + 3) as usize, st, 22, twin, maker, "Up", "Up", 100, 48),
                fill_event((i * 10 + 4) as usize, st, 23, twin, maker, "Down", "Up", 100, 48),
            ],
        );
    }

    let coh = board.get_json(&format!("/api/cohorts?address={ALICE}&end={}&days=1", day()));
    let rows = coh["rows"].as_array().unwrap();
    let found = rows.iter().find(|p| p["address"] == json!(twin)).expect("twin 应出现在 cohorts 中");
    assert_eq!(found["sameSide"], json!(4), "{found}");
    assert!((found["jaccard"].as_f64().unwrap() - 1.0).abs() < 1e-6, "对冲轮不得拉低定向 Jaccard: {found}");

    // 2) copycheck:
    //    - st1(MIDNIGHT+300) 开盘前 -7s 成交, 录制盘口在 -7s/-5s/-2s/+3s 均有有效帧 -> 4 个延迟档全部能采样, 不得在 0s 开盘处截断
    //    - st2(MIDNIGHT+600) t=+20s 成交, 但盘口只在 t=+5s 有帧(早于成交, 无法锚定) -> 不得计入 recordedMatched!
    //    - st3(MIDNIGHT+900) t=+20s 成交, 截断窗口内(t=+20s..+35s)全都是滞后 20s 的冻结帧, 仅截断窗口外(t=+90s)有正常帧(lag=100ms):
    //      全轮 min_lag=100ms 必须识别出前缀冻结帧全部跳过, 不得误采样也不得计入 recordedMatched!
    let st1 = MIDNIGHT + 300;
    let st2 = MIDNIGHT + 600;
    let st3 = MIDNIGHT + 900;
    let store = Store::open(&board.bench.dir.0.join("predict_book.sqlite3")).unwrap();
    for (mid, st) in [(9101, st1), (9102, st2), (9103, st3)] {
        store
            .save_round(
                SERIES,
                &RoundInfo {
                    slug: slug_of(st),
                    start: st,
                    end: st + 300,
                    market_id: mid,
                    title: "Pre-open & Min-Lag Test".into(),
                    precision: 2,
                    fee_bps: Some(200),
                    status: "RESOLVED".into(),
                    trading_status: "CLOSED".into(),
                    start_price: Some(98000.0),
                    end_price: Some(98100.0),
                    result: Some(RoundResult::Up),
                },
            )
            .unwrap();
    }
    let f_m7 = encode_frame(None, &book(&[(50, 100_000)], &[(52, 100_000)]));
    let f_m5 = encode_frame(None, &book(&[(52, 100_000)], &[(54, 100_000)]));
    let f_m2 = encode_frame(None, &book(&[(55, 100_000)], &[(57, 100_000)]));
    let f_p3 = encode_frame(None, &book(&[(58, 100_000)], &[(60, 100_000)]));
    let f_frozen = encode_frame(None, &book(&[(30, 100_000)], &[(32, 100_000)]));
    store.add_frame(9101, (st1 - 7) * 1000 + 100, (st1 - 7) * 1000, &f_m7).unwrap();
    store.add_frame(9101, (st1 - 5) * 1000 + 100, (st1 - 5) * 1000, &f_m5).unwrap();
    store.add_frame(9101, (st1 - 2) * 1000 + 100, (st1 - 2) * 1000, &f_m2).unwrap();
    store.add_frame(9101, (st1 + 3) * 1000 + 100, (st1 + 3) * 1000, &f_p3).unwrap();
    // st2 仅在 t=+5s 有一帧(远早于 ALICE 在 t=+20s 的成交)
    store.add_frame(9102, (st2 + 5) * 1000, (st2 + 5) * 1000 - 100, &f_m7).unwrap();
    // st3 截断窗口内全是滞后 20s 冻结帧, 仅 t=+90s(截断窗外)有 lag=100ms 的正常帧
    store.add_frame(9103, (st3 + 20) * 1000, (st3) * 1000, &f_frozen).unwrap();
    store.add_frame(9103, (st3 + 22) * 1000, (st3 + 2) * 1000, &f_frozen).unwrap();
    store.add_frame(9103, (st3 + 25) * 1000, (st3 + 5) * 1000, &f_frozen).unwrap();
    store.add_frame(9103, (st3 + 30) * 1000, (st3 + 10) * 1000, &f_frozen).unwrap();
    store.add_frame(9103, (st3 + 90) * 1000, (st3 + 90) * 1000 - 100, &f_p3).unwrap();
    store.finish_round(SERIES, st1).unwrap();
    store.finish_round(SERIES, st2).unwrap();
    store.finish_round(SERIES, st3).unwrap();
    drop(store);

    let cc = board.get_json(&format!("/api/copycheck?address={ALICE}&end={}&days=1&budget=100", day()));
    assert_eq!((&cc["totalDirectional"], &cc["totalRecorded"], &cc["complete"]), (&json!(7), &json!(3), &json!(true)), "{cc}");
    assert_eq!(cc["recordedMatched"], json!(1), "st2(未锚定)与 st3(前缀全冻结)均不得计入 recordedMatched: {cc}");
    let delays = cc["delays"].as_array().unwrap();
    assert_eq!(delays[0]["follow"]["filled"], json!(1), "+0s 开盘前 -7s 不得被开盘时间截断: {delays:?}");
    assert!((delays[0]["follow"]["avgPrice"].as_f64().unwrap() - 0.52).abs() < 0.005);
    assert_eq!(delays[1]["follow"]["filled"], json!(1), "+2s 仅采样 st1 的 0.54, 不得误采样 st3 的 0.32 冻结帧: {delays:?}");
    assert!((delays[1]["follow"]["avgPrice"].as_f64().unwrap() - 0.54).abs() < 0.005);
    assert_eq!(delays[2]["follow"]["filled"], json!(1));
    assert!((delays[2]["follow"]["avgPrice"].as_f64().unwrap() - 0.57).abs() < 0.005);
    assert_eq!(delays[3]["follow"]["filled"], json!(1));
    assert!((delays[3]["follow"]["avgPrice"].as_f64().unwrap() - 0.60).abs() < 0.005);
}

#[test]
fn settled_wins_handles_legacy_nan_meta_and_watchlist_accepts_full_300_utf8_payload() {
    let board = Kit::new("analytics-nan-meta-watch-limit").open();
    let st = MIDNIGHT + 900;
    settle_custom(
        &board.bench.cache,
        SERIES,
        300,
        st,
        vec![fill_event(501, st, 20, ALICE, BOB, "Up", "Up", 100, 50)],
    );

    // 1) 把 rounds.meta 改成旧版 Python 写出的非法 JSON(含 NaN), 确认 settled_wins_in / settled_wins_for 都能回退解析出 win=0
    let db = rusqlite::Connection::open(board.bench.dir.0.join("cache.sqlite3")).unwrap();
    db.execute(
        "UPDATE rounds SET meta = ? WHERE series = ? AND start = ?",
        rusqlite::params![r#"{"win":0,"startPrice":NaN,"endPrice":98100.0}"#, SERIES, st],
    )
    .unwrap();
    drop(db);

    let in_range = board.bench.cache.settled_wins_in(SERIES, st, st).unwrap();
    let by_starts = board.bench.cache.settled_wins_for(SERIES, &[st]).unwrap();
    assert_eq!(in_range.get(&st), Some(&0), "settled_wins_in 必须兼容旧缓存 NaN meta: {in_range:?}");
    assert_eq!(by_starts.get(&st), Some(&0), "settled_wins_for 必须兼容旧缓存 NaN meta: {by_starts:?}");

    // 2) 300 条满额 4 字节 UTF-8 备注的观察列表(> 256 KB, < 512 KB)必须能正常保存, 不得触发 400 请求体超限
    let note_200 = "🔍".repeat(200);
    let label_40 = "🔥".repeat(40);
    let items: Vec<Value> = (0..300usize)
        .map(|i| {
            json!({
                "address": format!("0x{:040x}", i + 1),
                "label": label_40,
                "note": note_200,
                "addedAt": 1_700_000_000_000i64 + i as i64,
            })
        })
        .collect();
    let payload = json!({ "version": 0, "items": items });
    let raw = serde_json::to_string(&payload).unwrap();
    assert!(raw.len() > 256 * 1024 && raw.len() < 512 * 1024, "测试载荷大小应在 256KB..512KB 之间, 实际={}", raw.len());

    let reply = board
        .ask("POST", "/api/watchlist")
        .header("Content-Type", "application/json")
        .body(raw.as_bytes())
        .expect(200);
    assert_eq!(reply["items"].as_array().unwrap().len(), 300, "{reply}");
}

#[test]
fn pair_reverse_sync_requires_direct_fills_for_wash_verdict() {
    let board = Kit::new("analytics-pair-wash-strict").open();
    let maker = "0x9999999999999999999999999999999999999999";
    let peer_no_direct = "0x4444444444444444444444444444444444444444";
    let peer_direct = "0x5555555555555555555555555555555555555555";

    let mut starts = Vec::new();
    for i in 0..5i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        starts.push(st);
        let evs = vec![
            fill_event((i * 10 + 1) as usize, st, 20, ALICE, maker, "Up", "Up", 200, 50),
            fill_event((i * 10 + 2) as usize, st, 21, peer_no_direct, maker, "Down", "Up", 200, 50),
            fill_event((i * 10 + 3) as usize, st, 21, peer_direct, maker, "Down", "Up", 200, 50),
        ];
        settle_custom(&board.bench.cache, SERIES, 300, st, evs);
    }

    // 1) 为 ALICE 写入对手方缓存: 对手全是 maker (无 peer_no_direct 直接成交)
    let loaded = board.bench.cache.load_rounds(SERIES, &starts).unwrap();
    let alice_recs: Vec<(i64, Vec<i64>)> = loaded
        .iter()
        .filter_map(|(&st, round)| round.stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(ALICE)).map(|(_, v)| (st, v.clone())))
        .collect();
    assert_eq!(alice_recs.len(), 5);
    for (st, rec) in &alice_recs {
        let basis = crate::web::versus::record_basis(rec);
        let mut peers = crate::rounds::Stats::new();
        peers.insert(maker.to_string(), vec![0, 0, 200_000_000, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        board.bench.cache.save_pairs(SERIES, ALICE, *st, &peers, true, 1, 1_700_000_000.0, &basis).unwrap();
    }

    let no_direct = board.get_json(&format!("/api/pair?a={ALICE}&b={peer_no_direct}&end={}&days=1", day()));
    assert_eq!(no_direct["verdict"]["code"], json!("sync_opp"), "{no_direct}");
    assert_eq!(no_direct["verdict"]["tone"], json!("low"), "已核查>=3轮且0次直接互成交, 不得判为高危对敲: {no_direct}");
    assert!(
        no_direct["verdict"]["label"].as_str().unwrap().contains("已核查无直接互成交"),
        "{no_direct}"
    );

    // 2) 构造低重合度(jaccard < 0.50)且仅有 1 轮直接互成交的 peer_one_low_j:
    //    绝不可矛盾输出 "未见直接互成交", 应提示 "偶见直接互成交" 且不误升为 sync_wash
    let peer_one_low_j = "0x6666666666666666666666666666666666666666";
    for i in 0..5i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        // 复用前 5 轮给 peer_one_low_j 也加一笔反向同步成交
        let evs = vec![
            fill_event((i * 10 + 1) as usize, st, 20, ALICE, maker, "Up", "Up", 200, 50),
            fill_event((i * 10 + 2) as usize, st, 21, peer_no_direct, maker, "Down", "Up", 200, 50),
            fill_event((i * 10 + 3) as usize, st, 21, peer_direct, maker, "Down", "Up", 200, 50),
            fill_event((i * 10 + 4) as usize, st, 21, peer_one_low_j, maker, "Down", "Up", 200, 50),
        ];
        settle_custom(&board.bench.cache, SERIES, 300, st, evs);
    }
    // 给 peer_one_low_j 增加 6 轮 ALICE 未参与的轮次 -> jaccard = 5 / 11 < 0.50
    for i in 5..11i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        settle_custom(
            &board.bench.cache,
            SERIES,
            300,
            st,
            vec![fill_event((i * 10 + 9) as usize, st, 21, peer_one_low_j, maker, "Down", "Up", 200, 50)],
        );
    }
    let loaded2 = board.bench.cache.load_rounds(SERIES, &starts).unwrap();
    let alice_recs2: Vec<(i64, Vec<i64>)> = loaded2
        .iter()
        .filter_map(|(&st, round)| round.stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(ALICE)).map(|(_, v)| (st, v.clone())))
        .collect();
    for (idx, (st, rec)) in alice_recs2.iter().enumerate() {
        let basis = crate::web::versus::record_basis(rec);
        let mut peers = crate::rounds::Stats::new();
        peers.insert(maker.to_string(), vec![0, 0, 200_000_000, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        if idx == 0 {
            peers.insert(peer_one_low_j.to_string(), vec![0, 0, 200_000_000, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        }
        board.bench.cache.save_pairs(SERIES, ALICE, *st, &peers, true, 1, 1_700_000_000.0, &basis).unwrap();
    }
    let one_direct = board.get_json(&format!("/api/pair?a={ALICE}&b={peer_one_low_j}&end={}&days=1", day()));
    assert_eq!(one_direct["summary"]["directPairs"]["rounds"], json!(1), "{one_direct}");
    assert_eq!(one_direct["verdict"]["code"], json!("sync_opp"), "{one_direct}");
    let one_label = one_direct["verdict"]["label"].as_str().unwrap();
    assert!(!one_label.contains("未见直接互成交"), "已有 1 轮直接互成交绝不可输出'未见直接互成交': {one_direct}");
    assert!(one_label.contains("偶见直接互成交"), "{one_direct}");

    // 3) 为其中 3 轮写入 ALICE 与 peer_direct 的直接对手成交记录 -> 应升级为 sync_wash (high)
    for (st, rec) in alice_recs2.iter().take(3) {
        let basis = crate::web::versus::record_basis(rec);
        let mut peers = crate::rounds::Stats::new();
        peers.insert(peer_direct.to_string(), vec![0, 0, 200_000_000, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        board.bench.cache.save_pairs(SERIES, ALICE, *st, &peers, true, 1, 1_700_000_000.0, &basis).unwrap();
    }

    let with_direct = board.get_json(&format!("/api/pair?a={ALICE}&b={peer_direct}&end={}&days=1", day()));
    assert_eq!(with_direct["verdict"]["code"], json!("sync_wash"), "确有直接互成交>=2轮才允许升级 sync_wash: {with_direct}");
    assert_eq!(with_direct["verdict"]["tone"], json!("high"), "{with_direct}");
    assert_eq!(with_direct["summary"]["directPairs"]["rounds"], json!(3), "{with_direct}");
}




