//! 进阶分析接口与前端指标计算测试:
//! 1) /api/recent (滚动近 24H 跨午夜合并与参数校验)
//! 2) /api/cohorts (同步下单关联地址识别与时间差计算)
//! 3) /api/correlate (同周期跨市场同向联动统计, 自动跳过不同周期市场)
//! 4) /api/copycheck (基于已录制订单簿的 +0s/+2s/+5s/+10s 延迟跟单实测与未录制回退)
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
          taker_volume: 18, fills: 19, last: 20, buy_pre: 21, daysActive: 22, daysWon: 23
        };
        const M = PB.MICRO;
        const row = ['0xaaa', 300 * M, 10, 7, 3, 10, 7, 1000 * M, 0, 2000 * M, 0, 0, 0, 0, 0, 10 * M, 0, 0, 1000 * M, 10, 1000, 0, 2, 2];
        const edge = PB.calc.edge(row); // dirRate=0.7, avgBuy=0.5 -> edge=+0.2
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
        const parsedJson = PB.parseRemarkImport(JSON.stringify({ names: { [A1]: 'JSON备注1', [A2]: '   ' } }));
        const parsedWatch = PB.parseRemarkImport(JSON.stringify({ items: [{ address: A3, label: '观察导出名', note: '忽略' }] }));
        process.stdout.write(JSON.stringify({ edge, capRet, q, q24Daily: q24.dailyCapEff, momUp: momUp.state, momDown: momDown.state, momSelf: momSelf.state, zeroNegPct, zeroPosPct, parsedText, parsedJson, parsedWatch }));
        "#,
    );
    let Some(out) = run_node(&script, &json!({})) else {
        panic!("Node 必须可用以执行前端指标计算断言");
    };
    assert!((out["edge"].as_f64().unwrap() - 0.2).abs() < 1e-9, "{out}");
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
    assert_eq!(out["parsedJson"]["entries"].as_array().unwrap().len(), 1);
    assert_eq!(out["parsedJson"]["noName"], json!(1));
    assert_eq!(out["parsedWatch"]["entries"][0]["name"], json!("观察导出名"));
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
    // 只有 st1 是净方向交易, st0 对冲轮必须被排除
    assert_eq!(reply["totalDirectional"], json!(1), "{reply}");
    assert_eq!(reply["recordedMatched"], json!(1), "{reply}");
    let delays = reply["delays"].as_array().unwrap();
    // +0s 必须取 t=30.2s 的 0.56, 不可偷看 t=29s 的 0.45
    assert!((delays[0]["follow"]["avgPrice"].as_f64().unwrap() - 0.56).abs() < 0.005, "{delays:?}");
    // +2s 必须跳过滞后 20s 的冻结帧(0.42), 取 t=33s 的 0.61
    assert!((delays[1]["follow"]["avgPrice"].as_f64().unwrap() - 0.61).abs() < 0.005, "{delays:?}");

    // 传入不包含 st1 的 from/to 窗口时, 应返回 0 轮
    let empty_win = board.get_json(&format!(
        "/api/copycheck?address={ALICE}&end={}&days=1&from={}&to={}",
        day(),
        MIDNIGHT,
        st1
    ));
    assert_eq!(empty_win["totalDirectional"], json!(0), "{empty_win}");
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



