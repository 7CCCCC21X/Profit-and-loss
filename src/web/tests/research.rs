//! 钱包研究模块测试:
//! - 阶段 2: 研究配置持久化(/api/researchconfig)、我的亏损对手反查/毒流与盘口异动检测(/api/predators)

use serde_json::{json, Value};

use crate::api::{RoundInfo, RoundResult};
use crate::book::{encode_frame, Book, Level};
use crate::rounds::Stats;
use crate::store::Store;
use crate::web::assets::Assets;
use crate::web::versus::record_basis;
use crate::web::watch::Watchlist;

use super::site::*;

const ME: &str = "0x1111111111111111111111111111111111111111";
const SNIPER: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SNIPER_TWIN: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const BENIGN: &str = "0xcccccccccccccccccccccccccccccccccccccccc";
const OTHER_MAKER: &str = "0x9999999999999999999999999999999999999999";

fn make_book(bids: &[(u16, u64)], asks: &[(u16, u64)]) -> Book {
    Book {
        bids: bids.iter().map(|&(tick, qty)| Level { tick, qty }).collect(),
        asks: asks.iter().map(|&(tick, qty)| Level { tick, qty }).collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_event(idx: usize, start: i64, offset: i64, taker: &str, maker: &str, outcome: &str, win: &str, shares: i64, price_cents: i64) -> Value {
    let price_wei = (price_cents as u128) * 10_000_000_000_000_000u128;
    let shares_wei = (shares as u128) * 1_000_000_000_000_000_000u128;
    let (up_st, down_st) = match win {
        "Up" => ("WON", "LOST"),
        "Down" => ("LOST", "WON"),
        _ => ("WON", "WON"),
    };
    let idx_set = if outcome == "Up" { 1 } else { 2 };
    let opp_set = if outcome == "Up" { 2 } else { 1 };
    let opp_name = if outcome == "Up" { "Down" } else { "Up" };
    let maker_price_wei = ((100 - price_cents) as u128) * 10_000_000_000_000_000u128;
    let ts = jiff::Timestamp::from_second(start + offset).unwrap().to_string();
    json!({
        "transactionHash": format!("0x{:064x}", idx + 1),
        "settlementId": format!("s-{start}-{idx}"),
        "executedAt": ts,
        "priceExecuted": price_wei.to_string(),
        "amountFilled": shares_wei.to_string(),
        "market": {
            "id": 7500 + (start % 10000),
            "title": "Research Test Round",
            "categorySlug": slug_of(start),
            "seriesSlug": SERIES,
            "status": "RESOLVED",
            "decimalPrecision": 2,
            "feeRateBps": 0,
            "startPrice": 98000.0,
            "endPrice": if win == "Up" { 98100.0 } else { 97900.0 },
            "outcomes": [
                { "name": "Up", "indexSet": 1, "status": up_st },
                { "name": "Down", "indexSet": 2, "status": down_st },
            ],
        },
        "taker": {
            "signer": taker,
            "quoteType": "BID",
            "hash": format!("0x{:064x}", idx + 10000),
            "amount": shares_wei.to_string(),
            "price": price_wei.to_string(),
            "fee": { "type": "SHARES", "amount": "0" },
            "outcome": { "indexSet": idx_set, "name": outcome },
        },
        "makers": [{
            "signer": maker,
            "quoteType": "BID",
            "amount": shares_wei.to_string(),
            "price": maker_price_wei.to_string(),
            "fee": { "type": "COLLATERAL", "amount": "0" },
            "outcome": { "indexSet": opp_set, "name": opp_name },
        }]
    })
}

#[test]
fn research_config_persists_and_validates_auth_and_addresses() {
    let mut kit = Kit::new("research-config-persist");
    let watch_path = kit.bench.dir.0.join("watchlist.json");
    kit.parts.watchlist = Watchlist::open(Some(&watch_path)).unwrap();
    let board = kit.open();

    // 1) 初始空配置
    let init = board.get_json("/api/researchconfig");
    assert_eq!(init["myAddresses"], json!([]), "{init}");
    assert_eq!(init["persisted"], json!(true), "{init}");

    // 2) 未配置地址时 /api/predators 返回 configured=false 而非 500
    let uncfg = board.get_json(&format!("/api/predators?end={}&days=7", day()));
    assert_eq!(uncfg["configured"], json!(false), "{uncfg}");

    // 3) POST 校验: 非法地址拒绝(400), 超出 20 个拒绝(400)
    let bad = board
        .ask("POST", "/api/researchconfig")
        .header("Content-Type", "application/json")
        .body(br#"{"myAddresses":["not-an-address"]}"#)
        .send();
    assert_eq!(bad.status, 400);

    let too_many: Vec<String> = (1..=21).map(|i| format!("0x{i:040x}")).collect();
    let too_many_body = serde_json::to_vec(&json!({ "myAddresses": too_many })).unwrap();
    assert_eq!(
        board
            .ask("POST", "/api/researchconfig")
            .header("Content-Type", "application/json")
            .body(&too_many_body)
            .send()
            .status,
        400
    );

    // 4) 合法配置原子落盘到 research.json 并去重(大小写不敏感)
    let sniper_upper = format!("0x{}", SNIPER[2..].to_uppercase());
    let payload = json!({
        "myAddresses": [ME, SNIPER, sniper_upper],
        "defaultSeries": SERIES,
        "defaultDays": 14
    });
    let saved = board
        .ask("POST", "/api/researchconfig")
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(&payload).unwrap().as_bytes())
        .expect(200);
    assert_eq!(saved["myAddresses"].as_array().unwrap().len(), 2, "{saved}");
    let research_path = kit_research_path(&board);
    assert!(research_path.exists(), "research.json 应当被持久化到 watchlist 同目录");

    // 5) 跨站 Origin 必须 403; 加密码锁后 GET/POST 均必须 401
    let csrf = board
        .ask("POST", "/api/researchconfig")
        .header("Content-Type", "application/json")
        .header("Origin", "https://evil.example")
        .body(br#"{"myAddresses":[]}"#)
        .send();
    assert_eq!(csrf.status, 403);

    let locked = board.serve(Listen { password: Some("secret-pass-2026"), ..Listen::default() });
    assert_eq!(locked.ask("GET", "/api/researchconfig").send().status, 401);
    assert_eq!(locked.ask("GET", "/api/predators").send().status, 401);
    assert_eq!(
        locked
            .ask("POST", "/api/researchconfig")
            .header("Content-Type", "application/json")
            .body(br#"{"myAddresses":[]}"#)
            .send()
            .status,
        401
    );
}

fn kit_research_path(board: &Board) -> std::path::PathBuf {
    board.bench.dir.0.join("research.json")
}

#[test]
fn predators_detects_toxic_maker_snipers_timing_levels_markout_depth_drop_and_cohort() {
    let board = Kit::new("research-predators-full").open();
    let store = Store::open(&board.bench.dir.0.join("predict_book.sqlite3")).unwrap();

    // 构造 5 轮结算(全部 Down 赢):
    // - ME 在 48¢ 盘前预挂买 Up (48¢), SNIPER 在 t=-45s 主动吃单买 Down (52¢) -> SNIPER 每轮从 ME 赚走 +240 U (500份*0.48)
    // - SNIPER_TWIN 在 t=-44s(差 1s, 同向买 Down) 与 OTHER_MAKER 成交 -> 成为 SNIPER 的同步集群同伴
    // - BENIGN 在盘中 t=+30s 挂单让 ME 吃并输给 ME (-50 U)
    // - 录制订单簿在 t=-47s -> -45.5s 出现卖盘前5档从 2000 份骤降到 300 份(-85%), 且 t=-45s -> +3s/+5s/+10s Down 价格从 52¢ 涨至 56¢/58¢/60¢
    let mut starts = Vec::new();
    for i in 0..5i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        starts.push(st);
        let evs = vec![
            // SNIPER 主动吃 ME 的 48¢ Up 挂单(SNIPER 买 Down @ 52¢, ME 买 Up @ 48¢, 500 份)
            fill_event((i * 10 + 1) as usize, st, -45, SNIPER, ME, "Down", "Down", 500, 52),
            // SNIPER_TWIN 1s 后同向买 Down(与 OTHER_MAKER 成交)
            fill_event((i * 10 + 2) as usize, st, -44, SNIPER_TWIN, OTHER_MAKER, "Down", "Down", 300, 52),
            // BENIGN 与 ME 盘中成交, ME 赢
            fill_event((i * 10 + 3) as usize, st, 30, ME, BENIGN, "Down", "Down", 100, 50),
        ];
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();

        // 为 ME 写入合法的 pairs 和 pair_levels 缓存
        let loaded = board.bench.cache.load_rounds(SERIES, &[st]).unwrap();
        let me_rec = loaded[&st].stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(ME)).unwrap().1.clone();
        let basis = record_basis(&me_rec);

        // PAIR_FIELDS: [fills, taker_usd, maker_usd, buy_usd, shares, edge, t_first, t_last]
        // ME 对 SNIPER: ME 挂单 240U (48¢ * 500份), 结算出 Down -> ME 亏 -240U (edge = -240_000_000)
        // ME 对 SNIPER_TWIN: 与 SNIPER 相差 1 秒同向吃我挂单 48U -> 验证 associatedCount 集群识别
        // ME 对 BENIGN: ME 吃单 50U (50¢ * 100份), 结算出 Down -> ME 赚 +50U (edge = +50_000_000)
        let mut pairs = Stats::new();
        pairs.insert(SNIPER.to_string(), vec![1, 0, 240_000_000, 240_000_000, 500_000_000, -240_000_000, -45, -45]);
        pairs.insert(SNIPER_TWIN.to_string(), vec![1, 0, 48_000_000, 48_000_000, 100_000_000, -48_000_000, -44, -44]);
        pairs.insert(BENIGN.to_string(), vec![1, 50_000_000, 0, 50_000_000, 100_000_000, 50_000_000, 30, 30]);
        board.bench.cache.save_pairs(SERIES, ME, st, &pairs, true, 3, (st + 325) as f64, &basis).unwrap();

        // LEVEL_FIELDS: [price_milli, side, buy, fills, shares, usd, worth, taker_shares]
        // ME 在 480 (48¢) Up 挂单买入 500份 (usd=240U, worth=0, taker=0)
        let levels = vec![
            vec![480, 0, 1, 1, 500_000_000, 240_000_000, 0, 0],
            vec![500, 1, 1, 1, 100_000_000, 50_000_000, 100_000_000, 100_000_000],
        ];
        board.bench.cache.save_levels(SERIES, ME, st, &basis, &levels).unwrap();

        // 录制订单簿: 在 t=-47s 卖盘前5档 2000份 -> t=-45.5s 骤降至 300份; 且 t=-45s Up mid=48¢ (Down=52¢) -> +3s Up mid=44¢ (Down=56¢, +4¢) -> +10s Up mid=40¢ (Down=60¢, +8¢)
        let mid = 9500 + i;
        store
            .save_round(
                SERIES,
                &RoundInfo {
                    slug: format!("btc-updown-5m-{st}"),
                    start: st,
                    end: st + 300,
                    market_id: mid,
                    title: "Predator Test".into(),
                    precision: 2,
                    fee_bps: Some(200),
                    status: "RESOLVED".into(),
                    trading_status: "CLOSED".into(),
                    start_price: Some(98000.0),
                    end_price: Some(97800.0),
                    result: Some(RoundResult::Down),
                },
            )
            .unwrap();
        let t0_ms = (st - 45) * 1000;
        let f_pre = encode_frame(None, &make_book(&[(47, 100_000)], &[(49, 200_000)])); // ask 2000 份
        let f_drop = encode_frame(None, &make_book(&[(47, 100_000)], &[(49, 30_000)])); // ask 骤降至 300 份 (-85%)
        let f_3s = encode_frame(None, &make_book(&[(43, 80_000)], &[(45, 80_000)])); // Up mid 44¢ => Down mid 56¢ (+4¢)
        let f_5s = encode_frame(None, &make_book(&[(41, 80_000)], &[(43, 80_000)])); // Up mid 42¢ => Down mid 58¢ (+6¢)
        let f_10s = encode_frame(None, &make_book(&[(39, 80_000)], &[(41, 80_000)])); // Up mid 40¢ => Down mid 60¢ (+8¢)
        store.add_frame(mid, t0_ms - 2_000, t0_ms - 2_050, &f_pre).unwrap();
        store.add_frame(mid, t0_ms - 200, t0_ms - 250, &f_drop).unwrap();
        store.add_frame(mid, t0_ms + 3_000, t0_ms + 2_950, &f_3s).unwrap();
        store.add_frame(mid, t0_ms + 5_000, t0_ms + 4_950, &f_5s).unwrap();
        store.add_frame(mid, t0_ms + 10_000, t0_ms + 9_950, &f_10s).unwrap();
        store.finish_round(SERIES, st).unwrap();
    }
    drop(store);

    let rep = board.get_json(&format!("/api/predators?address={ME}&end={}&days=1", day()));
    assert_eq!(rep["configured"], json!(true), "{rep}");
    assert_eq!(rep["coverage"]["cachedRounds"], json!(5), "{rep}");
    assert_eq!(rep["coverage"]["missingRounds"], json!(0), "{rep}");
    assert_eq!(rep["book"]["available"], json!(true), "{rep}");
    assert_eq!(rep["book"]["matchedRounds"], json!(5), "{rep}");

    // 我的 48¢ 挂单价位亏损应当精准命中 (-1,200 U)
    let lvls = rep["myMakerLevels"].as_array().unwrap();
    let lvl480 = lvls.iter().find(|l| l["price"] == json!(480)).expect("应有 48¢ 挂单价位统计");
    assert_eq!(lvl480["isBand46_49"], json!(true));
    assert_eq!(lvl480["pnl"], json!(-1_200_000_000));

    // SNIPER 排第 1, SNIPER_TWIN 排第 2, 且 SNIPER 识别出 SNIPER_TWIN 为关联同步号
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    let top = &rows[0];
    assert_eq!(top["address"].as_str().unwrap().to_ascii_lowercase(), SNIPER);
    assert_eq!(top["gainFromMe"], json!(1_200_000_000), "5轮 x 240U = 1200U");
    assert_eq!(top["meetings"], json!(5));
    assert!((top["peerTakerShare"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert!((top["timing"]["preOpenShare"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(top["timing"]["pre20"], json!(5), "-45s 应归入 -60~-20s 桶");
    assert!((top["band46_49Share"].as_f64().unwrap() - 1.0).abs() < 1e-6);
    assert_eq!(top["associatedCount"], json!(1), "应识别出同步同伴 SNIPER_TWIN: {top}");
    assert_eq!(top["associatedPeers"][0]["address"], json!(SNIPER_TWIN), "{top}");
    // 盘口 Markout +3s (+4¢), +5s (+6¢), +10s (+8¢) 与深度骤降紧随(5次)
    let mk = &top["markout"];
    assert_eq!(mk["samples"], json!(5), "{mk}");
    assert!((mk["drift3s"].as_f64().unwrap() - 4.0).abs() < 0.2, "{mk}");
    assert!((mk["drift5s"].as_f64().unwrap() - 6.0).abs() < 0.2, "{mk}");
    assert!((mk["drift10s"].as_f64().unwrap() - 8.0).abs() < 0.2, "{mk}");
    assert_eq!(mk["depthDropEvents"], json!(5), "{mk}");
    // 盈利集中度(全部盈利均来自 ME)
    assert!(top["shareOfPeerPnl"].as_f64().unwrap() >= 0.95, "{top}");
    assert!(top["riskScore"].as_u64().unwrap() >= 70, "{top}");
    let flags: Vec<&str> = top["flags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(flags.contains(&"持续主动吃我挂单"), "{flags:?}");
    assert!(flags.contains(&"开盘前集中吃单"), "{flags:?}");
    assert!(flags.contains(&"专吃46-49¢档位"), "{flags:?}");
    assert!(flags.contains(&"深度骤降紧随吃单"), "{flags:?}");
    assert!(flags.contains(&"吃单后行情显著同向"), "{flags:?}");
}

#[test]
fn research_assets_embedded_and_safe() {
    let assets = Assets::Embedded;
    let js = assets.read("js/research.js").expect("js/research.js 应当嵌入静态资源");
    assert!(js.contains("PB.views.research"));
    assert!(js.contains("PB.researchTabs"));
    assert!(!js.contains("innerHTML"), "js/research.js 不得使用 innerHTML");
    assert!(!js.contains("outerHTML"), "js/research.js 不得使用 outerHTML");
    assert!(!js.contains("insertAdjacentHTML"), "js/research.js 不得使用 insertAdjacentHTML");
}
