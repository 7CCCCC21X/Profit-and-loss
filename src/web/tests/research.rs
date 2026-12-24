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
fn smart_money_four_categories_and_ex_top3_and_non_top_days() {
    let board = Kit::new("research-smartmoney-4cat").open();
    let w_steady = "0x1010101010101010101010101010101010101010";
    let w_onehit = "0x2020202020202020202020202020202020202020";
    let w_dir = "0x3030303030303030303030303030303030303030";
    let w_rev = "0x4040404040404040404040404040404040404040";
    let w_new = "0x5050505050505050505050505050505050505050";
    let w_old = "0x6060606060606060606060606060606060606060";
    let mm = "0x9898989898989898989898989898989898989898";

    let mut tx_seq = 100usize;
    // 在过去 8 天(含今天 day())构造数据:
    // 1) w_steady: 8 天全活跃, 每天 2 轮各赚 +100U -> 共 16 轮 +1600U, 剔除最赚3轮仍 +1300U > 0
    // 2) w_onehit: 8 天全活跃, 前 7 天各赢 +10U, 第 1 天有 2 轮暴赚各 +500U, 但第 8 天亏 -300U -> 总净利 +770U > 0, 但剔除最赚3轮(-1010U)后 = -240U <= 0!
    // 3) w_dir: 100% 主动吃单, 8 天共 56 轮 (每天 7 轮, 5 赢 2 输 @ 50¢ => dirRate=71.4% > 50¢, 净赚!)
    // 4) w_rev: 8 天共 24 轮 (每天 3 轮, 2 赢 1 输 @ 35¢ => avgBuyPrice=35¢ <= 40¢, 扣费后净赚!)
    // 5) w_new / w_old: 今天 6 轮全赢 @ 50¢ 各买 250U (赚 +1500U, ROI 100%); w_new 首次交易 20h 前, w_old 首次交易 200h 前
    let now_s = (board.bench.clock.clock())() as i64;
    for back in 0..8i64 {
        let day_base = MIDNIGHT - back * 86_400;
        for r in 0..7i64 {
            let st = day_base + (r + 1) * 300;
            let mut evs = Vec::new();
            // w_steady: 前 2 轮稳定赢 (+100U/轮: 买 200 份 @ 50¢)
            if r < 2 {
                tx_seq += 1;
                evs.push(fill_event(tx_seq, st, 15, w_steady, mm, "Up", "Up", 200, 50));
            }
            // w_onehit: 第 0 天(back==0)第 0 轮大亏 -300U; back==1 前 2 轮暴赚各 +500U; 其余 6 天各第 0 轮小赢 +10U
            if back == 0 && r == 0 {
                tx_seq += 1;
                evs.push(fill_event(tx_seq, st, 16, w_onehit, mm, "Down", "Up", 600, 50));
            } else if back == 1 && r < 2 {
                tx_seq += 1;
                evs.push(fill_event(tx_seq, st, 16, w_onehit, mm, "Up", "Up", 1000, 50));
            } else if back >= 2 && r == 0 {
                tx_seq += 1;
                evs.push(fill_event(tx_seq, st, 16, w_onehit, mm, "Up", "Up", 20, 50));
            }
            // w_dir: 每天 7 轮 (r<5 买 Up 赢, r>=5 买 Down 输), 全部主动吃单 @ 50¢
            tx_seq += 1;
            let dir_side = if r < 5 { "Up" } else { "Down" };
            evs.push(fill_event(tx_seq, st, 20, w_dir, mm, dir_side, "Up", 100, 50));
            // w_rev: 每天 3 轮 (r<2 买 Up 赢 @ 35¢, r==2 买 Down 输 @ 35¢) => 24 轮, 均买价 35¢, 盈利!
            if r < 3 {
                tx_seq += 1;
                let rev_side = if r < 2 { "Up" } else { "Down" };
                evs.push(fill_event(tx_seq, st, 25, w_rev, mm, rev_side, "Up", 200, 35));
            }
            // w_new & w_old: 今天(back==0) 6 轮全赢 @ 50¢, 每轮投入 250U 赚 +250U (共 +1500U, ROI 100%)
            if back == 0 && r < 6 {
                tx_seq += 1;
                evs.push(fill_event(tx_seq, st, 30, w_new, mm, "Up", "Up", 500, 50));
                tx_seq += 1;
                evs.push(fill_event(tx_seq, st, 31, w_old, mm, "Up", "Up", 500, 50));
            }
            let res = settle_events_every(&board.bench.cache, st, evs, 300);
            board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
        }
    }

    // 写入账户首次交易时间缓存(毫秒): w_new 20h 前, w_old 200h 前
    board.bench.cache.save_first_trade(w_new, Some((now_s - 20 * 3600) * 1000), now_s as f64).unwrap();
    board.bench.cache.save_first_trade(w_old, Some((now_s - 200 * 3600) * 1000), now_s as f64).unwrap();

    // 1) 稳定盈利型 (默认 requireExTop3=1): w_steady 入围, w_onehit 因剔除最赚3轮转负必须被淘汰!
    let steady = board.get_json(&format!("/api/smartmoney?type=steady&scope=all&end={}&days=14", day()));
    let s_addrs: Vec<String> = steady["rows"].as_array().unwrap().iter().map(|r| r["address"].as_str().unwrap().to_ascii_lowercase()).collect();
    assert!(s_addrs.contains(&w_steady.to_string()), "w_steady 应入围稳定盈利榜: {steady}");
    assert!(!s_addrs.contains(&w_onehit.to_string()), "w_onehit 剔除最赚3轮后亏损, 必须被淘汰: {steady}");
    let st_row = steady["rows"].as_array().unwrap().iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_steady)).unwrap();
    assert_eq!(st_row["activeDays"], json!(8));
    assert_eq!(st_row["profitDays"], json!(8));
    assert!(st_row["exTop3RoundsPnl"].as_i64().unwrap() > 0, "{st_row}");

    // 关掉 requireExTop3=0 时, w_onehit 才可出现
    let steady_lax = board.get_json(&format!("/api/smartmoney?type=steady&scope=all&end={}&days=14&requireExTop3=0", day()));
    let lax_addrs: Vec<String> = steady_lax["rows"].as_array().unwrap().iter().map(|r| r["address"].as_str().unwrap().to_ascii_lowercase()).collect();
    assert!(lax_addrs.contains(&w_onehit.to_string()), "关闭剔除最赚3轮后 w_onehit 应出现: {steady_lax}");

    // 2) 方向预测型: w_dir 入围且 priceEdge > 0.15
    let dir_rep = board.get_json(&format!("/api/smartmoney?type=direction&scope=all&end={}&days=14", day()));
    let d_row = dir_rep["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_dir))
        .expect("w_dir 应入围方向预测型");
    assert!(d_row["takerShare"].as_f64().unwrap() >= 0.99);
    assert_eq!(d_row["dirRounds"], json!(56));
    assert!((d_row["priceEdge"].as_f64().unwrap() - (40.0 / 56.0 - 0.5)).abs() < 1e-9, "56 轮押中 40 轮, 每轮都是 0.5 买的: {d_row}");
    assert!((d_row["priceEdgeError"].as_f64().unwrap() - (56.0f64 * 0.25).sqrt() / 56.0).abs() < 1e-9, "{d_row}");

    // 3) 低价反转型: w_rev 入围且 avgBuyPrice ~ 0.35
    let rev_rep = board.get_json(&format!("/api/smartmoney?type=reversal&scope=all&end={}&days=14", day()));
    let r_row = rev_rep["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_rev))
        .expect("w_rev 应入围低价反转型");
    assert!((r_row["avgBuyPrice"].as_f64().unwrap() - 0.35).abs() < 0.01, "{r_row}");
    assert!(r_row["pnl"].as_i64().unwrap() > 0);

    // 4) 新号爆发型: w_new (20h) 入围, w_old (200h) 必须排除!
    let nb_rep = board.get_json(&format!("/api/smartmoney?type=newburst&scope=all&end={}&days=14", day()));
    let nb_addrs: Vec<String> = nb_rep["rows"].as_array().unwrap().iter().map(|r| r["address"].as_str().unwrap().to_ascii_lowercase()).collect();
    assert!(nb_addrs.contains(&w_new.to_string()), "w_new (20h) 应入围新号爆发型: {nb_rep}");
    assert!(!nb_addrs.contains(&w_old.to_string()), "w_old (200h) 绝不可入围新号爆发型: {nb_rep}");

    // 4b) 只看明显超出误差的: w_dir(56 轮, 超额 21.4%, 是误差 6.7% 的 3.2 倍)留下, 它天天赚, 稳定盈利型里也有它;
    // w_steady 只有 16 轮, w_rev 24 轮, w_new 6 轮, 都不够 30 轮, 去掉
    let only = |kind: &str| board.get_json(&format!("/api/smartmoney?type={kind}&scope=all&end={}&days=14&clearEdge=1", day()));
    let sure = only("direction");
    let kept: Vec<&str> = sure["rows"].as_array().unwrap().iter().map(|r| r["address"].as_str().unwrap()).collect();
    assert_eq!(kept.len(), 1, "{sure}");
    assert!(kept[0].eq_ignore_ascii_case(w_dir), "{sure}");
    assert_eq!((sure["matchedTotal"].clone(), sure["clearEdge"].clone(), sure["params"]["clearEdge"].clone()), (json!(1), json!(1), json!(true)));
    assert_eq!(sure["counts"], json!({"steady": 1, "direction": 1, "reversal": 0, "newburst": 0}), "4 类的个数都按这个条件算");
    assert!(steady["matchedTotal"].as_u64().unwrap() > 1, "没勾上的时候 w_steady 也在: {steady}");
    let sure_steady = only("steady");
    assert_eq!(sure_steady["rows"].as_array().unwrap().len(), 1, "{sure_steady}");
    assert!(sure_steady["rows"][0]["address"].as_str().unwrap().eq_ignore_ascii_case(w_dir), "{sure_steady}");
    assert_eq!(only("newburst")["rows"], json!([]));
    // 没勾上的时候照旧列全部, 只写明其中明显超出误差的有几个; 够 30 轮的只有 w_dir 和做市的, 做市的是亏的
    assert_eq!((dir_rep["clearEdge"].clone(), dir_rep["params"]["clearEdge"].clone()), (json!(1), json!(false)));
    assert_eq!((steady["clearEdge"].clone(), nb_rep["clearEdge"].clone()), (json!(1), json!(0)));
    assert_eq!((&dir_rep["edgeTally"], &sure["edgeTally"]), (&json!({"enough": 2, "good": 1}), &json!({"enough": 2, "good": 1})));

    // 5) 认证保护
    let locked = board.serve(Listen { password: Some("secret-pass-2026"), ..Listen::default() });
    assert_eq!(locked.ask("GET", "/api/smartmoney").send().status, 401);
}

#[test]
fn post_alert_strict_forward_tracking_and_pending_horizons() {
    let board = Kit::new("research-postalert-forward").open();
    let w_a = "0x7070707070707070707070707070707070707070";
    let w_b = "0x8080808080808080808080808080808080808080";
    let mm = "0x9797979797979797979797979797979797979797";

    let now_s = (board.bench.clock.clock())() as i64;
    // Alert A 触发于 48 小时前 -> +1h / +6h / +24h 已走完, +7d 必须标记 pending=true
    let trig_a = ((now_s - 48 * 3600) / 300) * 300;
    // Alert B 触发于 30 分钟前 -> 全部 4 个窗口(+1h/+6h/+24h/+7d)都必须标记 pending=true
    let trig_b = ((now_s - 1800) / 300) * 300;

    board
        .bench
        .cache
        .save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
            id: 0,
            address: w_a.to_string(),
            level: 2,
            rules: "二级预警 / 低价反转异常盈利".into(),
            strategy: "低价反转".into(),
            triggered_at: trig_a,
            window_pnl: 2_000_000_000,
            roi: Some(0.35),
            tg_sent: true,
            snapshot: "{}".into(),
        })
        .unwrap();
    board
        .bench
        .cache
        .save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
            id: 0,
            address: w_b.to_string(),
            level: 1,
            rules: "一级预警".into(),
            strategy: "盘中动量".into(),
            triggered_at: trig_b,
            window_pnl: 600_000_000,
            roi: Some(0.22),
            tg_sent: false,
            snapshot: "{}".into(),
        })
        .unwrap();

    // 构造严格前向与触发前轮次:
    // - trig_a - 3600 (触发前 1h): w_a 赚 +999U -> 绝不可混入报警后收益!
    // - trig_a + 1800 (+30m): w_a 买 200 份 Up @ 50¢ 赢 -> +100U (落入 +1h, +6h, +24h, +7d)
    // - trig_a + 10800 (+3h): w_a 买 400 份 Up @ 50¢ 赢 -> +200U (落入 +6h, +24h, +7d)
    // - trig_a + 43200 (+12h): w_a 买 100 份 Down @ 50¢ 输 -> -50U (落入 +24h, +7d)
    let specs: [(i64, &str, &str, i64); 4] = [
        (trig_a - 3600, w_a, "Up", 1998),
        (trig_a + 1800, w_a, "Up", 200),
        (trig_a + 10800, w_a, "Up", 400),
        (trig_a + 43200, w_a, "Down", 100),
    ];
    for (idx, (st, who, side, shares)) in specs.into_iter().enumerate() {
        let evs = vec![fill_event(900 + idx, st, 20, who, mm, side, "Up", shares, 50)];
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }

    // Alert C 触发于 3630 秒前(刚过 1h 30s, 但仍在 5m 结算缓冲 360s 内) -> 1h 必须仍标记 pending=true!
    let w_c = "0x8585858585858585858585858585858585858585";
    let trig_c = now_s - 3630;
    board
        .bench
        .cache
        .save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
            id: 0,
            address: w_c.to_string(),
            level: 1,
            rules: "一级预警".into(),
            strategy: "盘中动量".into(),
            triggered_at: trig_c,
            window_pnl: 550_000_000,
            roi: Some(0.21),
            tg_sent: false,
            snapshot: "{}".into(),
        })
        .unwrap();

    let rep = board.get_json("/api/postalert?days=14");
    assert_eq!(rep["totalAlerts"], json!(3), "{rep}");
    assert_eq!(rep["shownAlerts"], json!(3), "{rep}");
    assert_eq!(rep["uniqueWallets"], json!(3), "{rep}");

    // 找 Alert A, B, C
    let rows = rep["rows"].as_array().unwrap();
    let row_a = rows.iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_a)).unwrap();
    let row_b = rows.iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_b)).unwrap();
    let row_c = rows.iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_c)).unwrap();

    // Alert A 严格前向收益: +1h=+100U, +6h=+300U, +24h=+250U (绝不含触发前 +999U!), 且 +7d 必须 pending=true
    assert_eq!(row_a["horizons"]["1h"]["pending"], json!(false), "{row_a}");
    assert_eq!(row_a["horizons"]["1h"]["pnl"], json!(100_000_000), "{row_a}");
    assert_eq!(row_a["horizons"]["6h"]["pending"], json!(false), "{row_a}");
    assert_eq!(row_a["horizons"]["6h"]["pnl"], json!(300_000_000), "{row_a}");
    assert_eq!(row_a["horizons"]["24h"]["pending"], json!(false), "{row_a}");
    assert_eq!(row_a["horizons"]["24h"]["pnl"], json!(250_000_000), "{row_a}");
    assert_eq!(row_a["horizons"]["7d"]["pending"], json!(true), "未满7天必须标为 pending: {row_a}");

    // Alert B 才刚触发 30 分钟, 全部 4 个窗口都 pending
    for k in ["1h", "6h", "24h", "7d"] {
        assert_eq!(row_b["horizons"][k]["pending"], json!(true), "Alert B {k} 应 pending: {row_b}");
    }
    // Alert C 刚过 1h 30s(未过结算缓冲 settle_grace), 1h 仍应 pending=true 防止过早记为 0 收益!
    assert_eq!(row_c["horizons"]["1h"]["pending"], json!(true), "Alert C 在结算缓冲期内应仍为 pending: {row_c}");

    // 汇总与按规则拆解: summary.24h completed=1, pending=2, profitableRate=1.0; summary.7d completed=0, pending=3
    assert_eq!(rep["summary"]["24h"]["completed"], json!(1), "{rep}");
    assert_eq!(rep["summary"]["24h"]["pending"], json!(2), "{rep}");
    assert_eq!(rep["summary"]["24h"]["totalPnl"], json!(250_000_000), "{rep}");
    assert_eq!(rep["summary"]["7d"]["completed"], json!(0), "{rep}");
    assert_eq!(rep["summary"]["7d"]["pending"], json!(3), "{rep}");

    // limit=1 时仅截断 rows(shownAlerts=1), summary / totalAlerts 仍基于全部 3 条报警统计!
    let rep_lim = board.get_json("/api/postalert?days=14&limit=1");
    assert_eq!(rep_lim["totalAlerts"], json!(3), "{rep_lim}");
    assert_eq!(rep_lim["shownAlerts"], json!(1), "{rep_lim}");
    assert_eq!(rep_lim["rows"].as_array().unwrap().len(), 1, "{rep_lim}");
    assert_eq!(rep_lim["summary"]["24h"]["completed"], json!(1), "limit 截断不得丢弃完整样本汇总: {rep_lim}");
    assert_eq!(rep_lim["summary"]["24h"]["pending"], json!(2), "{rep_lim}");

    let by_rule = rep["byRule"].as_array().unwrap();
    let rev_rule = by_rule.iter().find(|r| r["rule"] == json!("低价反转异常盈利")).expect("应拆出 低价反转异常盈利 规则统计");
    assert_eq!(rev_rule["alerts"], json!(1));
    assert_eq!(rev_rule["h24"]["totalPnl"], json!(250_000_000));

    // 认证保护
    let locked = board.serve(Listen { password: Some("secret-pass-2026"), ..Listen::default() });
    assert_eq!(locked.ask("GET", "/api/postalert").send().status, 401);
}

#[test]
fn clusters_detects_behavioral_sync_rotation_private_funding_synced_withdrawals_and_filters_cex_noise() {
    let board = Kit::new("research-clusters-p4").open();
    let c1_a = "0x11111111111111111111111111111111111111aa";
    let c1_b = "0x22222222222222222222222222222222222222bb";
    let c1_c = "0x33333333333333333333333333333333333333cc";
    let rot_a = "0x44444444444444444444444444444444444444dd";
    let rot_b = "0x55555555555555555555555555555555555555ee";
    let noise_a = "0x66666666666666666666666666666666666666f1";
    let noise_b = "0x77777777777777777777777777777777777777f2";
    let mm = "0x9696969696969696969696969696969696969696";
    let private_funder = "0xf00df00df00df00df00df00df00df00df00df00d";
    // Binance Hot Wallet (已列入 known_cex_hot_wallet)
    let binance_hot = "0x8894e0a0c962cb723c1976a4421c95949be2d4e3";

    let now_s = (board.bench.clock.clock())() as i64;
    let mut tx_seq = 2000usize;
    // 构造 10 轮连续结算:
    // - 轮 0..6: c1_a & c1_b 同步交易 (t_first/t_last 差 1s, 同向买 Up, 固定 0.5x 仓位倍数 400 vs 200 份)
    // - 轮 0..10: rot_a 只做偶数轮, rot_b 只做奇数轮 (0 重合, 相邻轮换 9 次, 同小时作息余弦 = 1.0)
    // - 轮 0..3: noise_a 做轮 0,1,2; noise_b 做轮 7,8,9 (彼此毫无交易关系, 不同步、不轮换)
    for r in 0..10i64 {
        let st = MIDNIGHT + (r + 1) * 300;
        let mut evs = Vec::new();
        if r < 6 {
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 15, c1_a, mm, "Up", "Up", 400, 50));
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 16, c1_b, mm, "Up", "Up", 200, 50));
        }
        if r == 0 {
            // c1_c 仅参与 1 轮小交易, 但收到 c1_b 的链上 600U 直转 -> 应通过并查集与 c1_a, c1_b 归入同一集群!
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 40, c1_c, mm, "Up", "Up", 100, 50));
        }
        if r % 2 == 0 {
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 25, rot_a, mm, "Up", "Up", 150, 50));
        } else {
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 25, rot_b, mm, "Up", "Up", 150, 50));
        }
        if r < 3 {
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 60, noise_a, mm, "Up", "Up", 100, 50));
        }
        if r >= 7 {
            tx_seq += 1;
            evs.push(fill_event(tx_seq, st, 90, noise_b, mm, "Down", "Up", 100, 50));
        }
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }

    // 写入链上外部资金缓存 (wallet_funding):
    // 1) c1_a & c1_b: 共用私人入金源 private_funder + 4 次同步提现 (精确间隔 13s, 48s, 69s, 98s)
    // 2) c1_b -> c1_c: 600 U 钱包间直转
    // 3) noise_a & noise_b: 都从 Binance 热钱包入金, 但间隔 10 小时 (36000s) -> CEX 噪声过滤, 绝不可错误聚类!
    let base_t = MIDNIGHT - 7200;
    let save_fund = |addr: &str, flows: Value| {
        board
            .bench
            .cache
            .save_wallet_funding(&crate::cache::WalletFundingRecord {
                address: addr.to_string(),
                fetched_at: now_s,
                status: "ok".into(),
                error: String::new(),
                scanned: 200,
                filtered: 0,
                flows,
            })
            .unwrap();
    };
    save_fund(
        c1_a,
        json!([
            { "direction": "in",  "counterparty": private_funder, "amountUsdt": 9800.0, "timestamp": base_t, "isExchangeHot": false },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 2000.0, "timestamp": base_t + 1000, "isExchangeHot": true },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 1500.0, "timestamp": base_t + 5000, "isExchangeHot": true },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 1800.0, "timestamp": base_t + 9000, "isExchangeHot": true },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 2200.0, "timestamp": base_t + 13000, "isExchangeHot": true }
        ]),
    );
    save_fund(
        c1_b,
        json!([
            { "direction": "in",  "counterparty": private_funder, "amountUsdt": 5000.0, "timestamp": base_t + 400, "isExchangeHot": false },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 1000.0, "timestamp": base_t + 1000 + 69, "isExchangeHot": true },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 1000.0, "timestamp": base_t + 5000 + 98, "isExchangeHot": true },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 1000.0, "timestamp": base_t + 9000 + 48, "isExchangeHot": true },
            { "direction": "out", "counterparty": binance_hot,    "amountUsdt": 1000.0, "timestamp": base_t + 13000 + 13, "isExchangeHot": true },
            { "direction": "out", "counterparty": c1_c,           "amountUsdt": 600.0,  "timestamp": base_t + 20000, "isExchangeHot": false }
        ]),
    );
    save_fund(
        c1_c,
        json!([
            { "direction": "in", "counterparty": c1_b, "amountUsdt": 600.0, "timestamp": base_t + 20000, "isExchangeHot": false }
        ]),
    );
    save_fund(
        noise_a,
        json!([
            { "direction": "in", "counterparty": binance_hot, "amountUsdt": 3000.0, "timestamp": base_t, "isExchangeHot": true }
        ]),
    );
    save_fund(
        noise_b,
        json!([
            { "direction": "in", "counterparty": binance_hot, "amountUsdt": 3000.0, "timestamp": base_t + 36000, "isExchangeHot": true }
        ]),
    );

    // 1) 调用 POST /api/clusters (自定义传入全部 7 个钱包)
    let body = json!({
        "series": SERIES,
        "end": day().to_string(),
        "days": 1,
        "addresses": [c1_a, c1_b, c1_c, rot_a, rot_b, noise_a, noise_b],
        "fetchFunding": false
    });
    let rep = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(&body).unwrap().as_bytes())
        .expect(200);
    assert_eq!(rep["scannedWallets"], json!(7), "{rep}");
    assert_eq!(rep["clusterCount"], json!(2), "应当恰好聚出 2 个集群 (C1 3人 + C2 轮换2人), noise_a/b 不得误聚: {rep}");
    assert_eq!(rep["fundingCoverage"]["ok"], json!(5), "{rep}");

    let clusters = rep["clusters"].as_array().unwrap();
    // 集群 C1: c1_a + c1_b + c1_c (极高置信度, 合并了行为同步+私人共源+4次同步提现+钱包直转)
    let c1 = &clusters[0];
    assert_eq!(c1["id"], json!("C1"));
    assert_eq!(c1["confidence"], json!("very_high"), "{c1}");
    assert_eq!(c1["memberCount"], json!(3), "c1_a/b/c 应通过 Union-Find 合并为 3 人集群: {c1}");
    let c1_tags: Vec<&str> = c1["evidenceTags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    for expected in ["共用私人入金源", "充提时间同步", "资金直转", "首尾双同步", "固定仓位倍数"] {
        assert!(c1_tags.contains(&expected), "C1 缺少证据标签 {expected}: {c1_tags:?}");
    }
    let ab_pair = c1["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| {
            let a = p["a"].as_str().unwrap();
            let b = p["b"].as_str().unwrap();
            (a.eq_ignore_ascii_case(c1_a) && b.eq_ignore_ascii_case(c1_b))
                || (a.eq_ignore_ascii_case(c1_b) && b.eq_ignore_ascii_case(c1_a))
        })
        .expect("C1 应包含 c1_a <-> c1_b 证据对");
    assert_eq!(ab_pair["funding"]["syncedGapsSec"], json!([13, 48, 69, 98]), "{ab_pair}");
    assert_eq!(ab_pair["funding"]["sharedInPeers"], json!([private_funder]), "{ab_pair}");
    assert_eq!(ab_pair["syncBoth15"], json!(6), "{ab_pair}");
    assert!((ab_pair["medianSizeRatio"].as_f64().unwrap() - 0.5).abs() < 0.02, "{ab_pair}");

    // 集群 C2: rot_a + rot_b (相邻场次轮换)
    let c2 = &clusters[1];
    assert_eq!(c2["id"], json!("C2"));
    assert_eq!(c2["memberCount"], json!(2), "{c2}");
    let c2_tags: Vec<&str> = c2["evidenceTags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(c2_tags.contains(&"相邻场次轮换"), "C2 应识别为相邻场次轮换: {c2_tags:?}");

    // noise_a 与 noise_b 绝不能出现在任何集群成员中
    for clu in clusters {
        for m in clu["members"].as_array().unwrap() {
            let ma = m["address"].as_str().unwrap().to_ascii_lowercase();
            assert_ne!(ma, noise_a, "仅共享 Binance 热钱包的 noise_a 绝不能被误聚类");
            assert_ne!(ma, noise_b, "仅共享 Binance 热钱包的 noise_b 绝不能被误聚类");
        }
    }

    // 2) 参数校验: >50 地址 400、非法地址 400、非数组 addresses 400、未来日期 end 400、空 custom 不回退 top
    let too_many: Vec<String> = (1..=51).map(|i| format!("0x{i:040x}")).collect();
    assert_eq!(
        board
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .body(serde_json::to_string(&json!({ "addresses": too_many })).unwrap().as_bytes())
            .send()
            .status,
        400
    );
    assert_eq!(
        board
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .body(br#"{"addresses":["bad-addr"]}"#)
            .send()
            .status,
        400
    );
    assert_eq!(
        board
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .body(br#"{"addresses":"0x1111111111111111111111111111111111111111"}"#)
            .send()
            .status,
        400
    );
    assert_eq!(
        board
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .body(br#"{"end":"2099-01-01","days":1,"seed":"top"}"#)
            .send()
            .status,
        400
    );
    let empty_custom = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(br#"{"seed":"custom","addresses":[]}"#)
        .expect(200);
    assert_eq!(empty_custom["scannedWallets"], json!(0), "空 custom 不得偷偷回退成 top30: {empty_custom}");

    // 3) CSRF 403 & 密码锁 401
    assert_eq!(
        board
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .header("Origin", "https://evil.example")
            .body(br#"{"seed":"top"}"#)
            .send()
            .status,
        403
    );
    let locked = board.serve(Listen { password: Some("secret-pass-2026"), ..Listen::default() });
    assert_eq!(
        locked
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .body(br#"{"seed":"top"}"#)
            .send()
            .status,
        401
    );
}

#[test]
fn predators_preopen_quiet_book_and_disjoint_s0_s1_markout() {
    let board = Kit::new("research-predators-preopen-quiet").open();
    let store = Store::open(&board.bench.dir.0.join("predict_book.sqlite3")).unwrap();

    // 构造 2 轮开盘前安静盘口:
    // - 轮 0: pre-open 帧 upd_ms=0 (盘口从未变动), 且只有 t0+250ms 的基准帧(无 +1s 帧) + t0+3000ms 的 +3s 帧
    //   -> 必须保留 pre-open 有效样本, 且 drift1s 必须为 null (严禁把 s0 重复拿来做 s1 伪造 0¢ 漂移!)
    // - 轮 1: pre-open 帧 recv_ms - upd_ms = 25_000ms (开盘前 25 秒无挂单变更的真实静态盘口) + t0+1200ms 的真实 +1s 帧(+3¢)
    //   -> 不得被误判为冻结断档帧, drift1s 应只统计轮 1 的 +3¢
    for i in 0..2i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        let evs = vec![fill_event((i * 10 + 1) as usize, st, -60, SNIPER, ME, "Down", "Down", 200, 52)];
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();

        let loaded = board.bench.cache.load_rounds(SERIES, &[st]).unwrap();
        let me_rec = loaded[&st].stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(ME)).unwrap().1.clone();
        let basis = record_basis(&me_rec);
        let mut pairs = Stats::new();
        pairs.insert(SNIPER.to_string(), vec![1, 0, 96_000_000, 96_000_000, 200_000_000, -96_000_000, -60, -60]);
        board.bench.cache.save_pairs(SERIES, ME, st, &pairs, true, 1, (st + 325) as f64, &basis).unwrap();

        let mid = 9600 + i;
        store
            .save_round(
                SERIES,
                &RoundInfo {
                    slug: format!("btc-updown-5m-{st}"),
                    start: st,
                    end: st + 300,
                    market_id: mid,
                    title: "Preopen Quiet".into(),
                    precision: 2,
                    fee_bps: Some(200),
                    status: "RESOLVED".into(),
                    trading_status: "CLOSED".into(),
                    start_price: Some(98000.0),
                    end_price: Some(97900.0),
                    result: Some(RoundResult::Down),
                },
            )
            .unwrap();
        let t0_ms = (st - 60) * 1000;
        let f_base = encode_frame(None, &make_book(&[(47, 100_000)], &[(49, 100_000)])); // Up mid 48¢ => Down 52¢
        let f_p1 = encode_frame(None, &make_book(&[(44, 100_000)], &[(46, 100_000)])); // Up mid 45¢ => Down 55¢ (+3¢)
        let f_p3 = encode_frame(None, &make_book(&[(43, 100_000)], &[(45, 100_000)])); // Up mid 44¢ => Down 56¢ (+4¢)
        if i == 0 {
            // upd_ms = 0 且只有 t0+250ms 与 t0+3000ms (没有 +1s 帧)
            store.add_frame(mid, t0_ms + 250, 0, &f_base).unwrap();
            store.add_frame(mid, t0_ms + 3_000, 0, &f_p3).unwrap();
        } else {
            // 开盘前静默 25 秒 (recv_ms - upd_ms = 25_000) + 真实 +1s 帧 (+3¢)
            store.add_frame(mid, t0_ms - 100, t0_ms - 25_100, &f_base).unwrap();
            store.add_frame(mid, t0_ms + 1_200, t0_ms - 23_800, &f_p1).unwrap();
            store.add_frame(mid, t0_ms + 3_000, t0_ms - 22_000, &f_p3).unwrap();
        }
        store.finish_round(SERIES, st).unwrap();
    }
    drop(store);

    let rep = board.get_json(&format!("/api/predators?address={ME}&end={}&days=1", day()));
    assert_eq!(rep["book"]["matchedRounds"], json!(2), "盘前安静盘口两轮都应成功匹配: {rep}");
    let mk = &rep["rows"][0]["markout"];
    assert_eq!(mk["samples"], json!(2), "两轮盘前安静帧都应产出 Markout 样本: {mk}");
    // 只有轮 1 有真实 +1s 帧 (+3¢); 若轮 0 把 t0+250 错当成 s1 会把均值拉成 (0+3)/2 = 1.5¢!
    assert!(
        (mk["drift1s"].as_f64().unwrap() - 3.0).abs() < 0.2,
        "s0 与 s1(+1s) 窗口必须严格不相交, drift1s 应为 +3.0¢ 而非被 0 稀释: {mk}"
    );
    assert!((mk["drift3s"].as_f64().unwrap() - 4.0).abs() < 0.2, "{mk}");
}

#[test]
fn clusters_size_ratio_scale_invariance_and_exclusive_rotation_regression() {
    let board = Kit::new("research-clusters-invariance").open();
    let whale = "0x1000000000000000000000000000000000000001";
    let erratic_small = "0x2000000000000000000000000000000000000002";
    let true_twin = "0x3000000000000000000000000000000000000003";
    let ov_a = "0x4000000000000000000000000000000000000004";
    let ov_b = "0x5000000000000000000000000000000000000005";
    let mm = "0x9595959595959595959595959595959595959595";

    // 1) whale 每轮恒买 20000 份 @ 50¢ (= 10000 U)
    //    erratic_small 同 6 轮、同向、但时间差 25s(不同步), 金额在 50U..1000U 剧烈波动 20 倍!
    //    旧逻辑用绝对 IQR(rb/ra = 0.005..0.10 => IQR=0.09 <= 0.25) 会误报"固定仓位倍数", 新 log-IQR 绝不能误报!
    //    true_twin 同 6 轮、同向、时间差 2s(同步), 金额恒为 1000U ±2% (精确 0.1x 缩放) -> 无论 [whale, true_twin] 还是 [true_twin, whale] 顺序都必须命中"固定仓位倍数"!
    // 2) ov_a 打轮 {0,2,4}, ov_b 打轮 {0,1,2,3,5}: 虽然两人在 0 与 2 重合, 旧逻辑不检查互斥也会把 (0->1,1->2,2->3,4->5) 算作 4 次"相邻场次轮换"!
    let erratic_shares = [100i64, 2000, 120, 1800, 140, 1600]; // 50U..1000U 20倍剧烈波动
    let twin_shares = [1960i64, 2020, 2000, 1980, 2040, 2000]; // ~1000U (±2%), 稳定 0.1x
    let mut tx = 5000usize;
    for r in 0..6i64 {
        let st = MIDNIGHT + (r + 1) * 300;
        let mut evs = Vec::new();
        tx += 1;
        evs.push(fill_event(tx, st, 10, whale, mm, "Up", "Up", 20_000, 50));
        tx += 1;
        evs.push(fill_event(tx, st, 40, erratic_small, mm, "Up", "Up", erratic_shares[r as usize], 50));
        tx += 1;
        evs.push(fill_event(tx, st, 12, true_twin, mm, "Up", "Up", twin_shares[r as usize], 50));
        if r == 0 || r == 2 || r == 4 {
            tx += 1;
            evs.push(fill_event(tx, st, 25, ov_a, mm, "Up", "Up", 100, 50));
        }
        if r == 0 || r == 1 || r == 2 || r == 3 || r == 5 {
            tx += 1;
            evs.push(fill_event(tx, st, 90, ov_b, mm, "Down", "Up", 100, 50));
        }
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }

    // 校验 1: whale + erratic_small 绝不能命中固定仓位倍数或被聚成集群
    let rep_err = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_string(&json!({
                "series": SERIES,
                "end": day().to_string(),
                "days": 1,
                "addresses": [whale, erratic_small],
                "fetchFunding": false
            }))
            .unwrap()
            .as_bytes(),
        )
        .expect(200);
    assert_eq!(rep_err["clusterCount"], json!(0), "20倍剧烈波动小号不得触发固定仓位倍数误聚类: {rep_err}");

    // 校验 2: whale + true_twin 在两种地址传参顺序下均必须稳定识别"固定仓位倍数" (对数 IQR 缩放/顺序不变性)
    for pair in [[whale, true_twin], [true_twin, whale]] {
        let rep_twin = board
            .ask("POST", "/api/clusters")
            .header("Content-Type", "application/json")
            .body(
                serde_json::to_string(&json!({
                    "series": SERIES,
                    "end": day().to_string(),
                    "days": 1,
                    "addresses": pair,
                    "fetchFunding": false
                }))
                .unwrap()
                .as_bytes(),
            )
            .expect(200);
        assert_eq!(rep_twin["clusterCount"], json!(1), "顺序 {pair:?} 均应聚为 1 个集群: {rep_twin}");
        let tags: Vec<&str> = rep_twin["clusters"][0]["evidenceTags"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(tags.contains(&"固定仓位倍数"), "顺序 {pair:?} 均应命中固定仓位倍数: {rep_twin}");
    }

    // 校验 3: ov_a 与 ov_b 在轮 0, 2 重合, 不得误判"相邻场次轮换"
    let rep_ov = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_string(&json!({
                "series": SERIES,
                "end": day().to_string(),
                "days": 1,
                "addresses": [ov_a, ov_b],
                "fetchFunding": false
            }))
            .unwrap()
            .as_bytes(),
        )
        .expect(200);
    assert_eq!(rep_ov["clusterCount"], json!(0), "存在重合轮次的两个钱包不得误判相邻轮换: {rep_ov}");
}

#[test]
fn research_assets_embedded_and_safe() {
    let assets = Assets::Embedded;
    let js = assets.read("js/research.js").expect("js/research.js 应当嵌入静态资源");
    assert!(js.contains("PB.views.research"));
    assert!(js.contains("PB.researchTabs"));
    assert!(js.contains("drawTriage"));
    assert!(js.contains("openEvidenceDrawer"));
    assert!(js.contains("saveResearchReview"));
    assert!(js.contains("res-triage-cards"));
    assert!(js.contains("exportReviewLogCsv"));
    assert!(js.contains("res-eff-card"));
    assert!(js.contains("res-reviewlog-card"));
    assert!(js.contains("疑似操控发现"));
    assert!(js.contains("drawSmartMoney"));
    assert!(js.contains("drawPostAlert"));
    assert!(js.contains("drawClusters"));
    assert!(js.contains("钱包集群榜"));
    assert!(js.contains("PB.csv("), "所有研究 CSV 导出应走防公式注入的 PB.csv");
    assert!(js.contains("marketLink"), "跨市场跳转链接应使用 marketLink 保留所选 series");
    assert!(js.contains("PB.names"), "地址输入解析应兼容平台昵称 PB.names");
    assert!(!js.contains("innerHTML"), "js/research.js 不得使用 innerHTML");
    assert!(!js.contains("outerHTML"), "js/research.js 不得使用 outerHTML");
    assert!(!js.contains("insertAdjacentHTML"), "js/research.js 不得使用 insertAdjacentHTML");
    assert!(js.contains("ownsRefresh: true"), "PB.views.research 应声明 ownsRefresh 防止后台刷新关闭证据抽屉或覆盖筛选");
    assert!(js.contains("seed: 'auto'"), "钱包集群榜默认应使用智能扩展 auto(含亏损配合号)");
    assert!(js.contains("资金关联成员"), "纯资金关联成员应显示中性角色标签");
    assert!(js.contains("nav.scrollLeft"), "手机端横向滚动子导航应自动将激活 Tab 居中");
    let anom_js = assets.read("js/anomalies.js").expect("js/anomalies.js 应当嵌入静态资源");
    assert!(anom_js.contains("ownsRefresh: true"), "PB.views.anomalies 应声明 ownsRefresh");
    assert!(anom_js.contains("summary.active"), "异常盈利榜 KPI 应使用后端去重后的 summary.active");
    let ui_js = assets.read("js/ui.js").expect("js/ui.js 应当嵌入静态资源");
    assert!(ui_js.contains("options.anomaly !== true"), "地址列表默认不应内联显示 1级/2级/3级 异常徽章");
    assert!(ui_js.contains("data-show-anom=\"1\""), "anomalybadges 刷新不应向默认地址行注入级别徽章");
}

#[test]
fn p0_no_future_funding_alert_or_first_trade_leakage_in_historical_lookback() {
    // P0 阻断验收: 后来(12月17日)才发生的资金直转/共源/同步提现/报警/建号, 绝对不能给 12月15日 的历史集群或可疑队列加分;
    // 查询 12月18日 时才应当正常显现!
    let kit = Kit::new("research-p0-no-future-leak");
    let zone = shanghai();
    let d15 = jiff::civil::date(2026, 12, 15);
    let d17 = jiff::civil::date(2026, 12, 17);
    let d18 = jiff::civil::date(2026, 12, 18);
    let d15_start = zone.instant(d15.at(0, 0, 0, 0)).div_euclid(1_000_000);
    let d17_10am = zone.instant(d17.at(10, 0, 0, 0)).div_euclid(1_000_000);
    let d18_noon = zone.instant(d18.at(12, 0, 0, 0)).div_euclid(1_000_000);
    kit.bench.clock.set(d18_noon as f64);
    let board = kit.open();

    let w_a = "0xa100000000000000000000000000000000000001";
    let w_b = "0xb200000000000000000000000000000000000002";
    let w_new15 = "0xc300000000000000000000000000000000000003";
    let w_alert17 = "0xd400000000000000000000000000000000000004";
    let priv_funder = "0xf100000000000000000000000000000000000009";
    let mm = "0x9494949494949494949494949494949494949494";

    // 12月15日: w_a 与 w_b 各独立打了 3 轮(0 轮重合, 无任何异常交易); w_new15 打了 6 轮赚 +1500U
    let mut tx = 7000usize;
    for r in 0..6i64 {
        let st = d15_start + (r + 1) * 300;
        let mut evs = Vec::new();
        if r < 3 {
            tx += 1;
            evs.push(fill_event(tx, st, 20, w_a, mm, "Up", "Up", 200, 50));
        } else {
            tx += 1;
            evs.push(fill_event(tx, st, 80, w_b, mm, "Up", "Up", 200, 50));
        }
        tx += 1;
        evs.push(fill_event(tx, st, 30, w_new15, mm, "Up", "Up", 500, 50));
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }
    // w_new15 建号在 12月14日 18:00 (对 12-15 而言仅 30h 账龄 <= 72h; 对 12-18 而言已 90h > 72h!)
    let d14_18 = zone.instant(jiff::civil::date(2026, 12, 14).at(18, 0, 0, 0)).div_euclid(1_000_000);
    board.bench.cache.save_first_trade(w_new15, Some(d14_18 * 1000), d18_noon as f64).unwrap();

    // 基线: 写入 17 日转账之前查询 end=2026-12-15
    let req_15 = serde_json::to_vec(&json!({
        "series": SERIES,
        "end": "2026-12-15",
        "days": 1,
        "addresses": [w_a, w_b],
        "fetchFunding": false
    }))
    .unwrap();
    let clu_before = board.ask("POST", "/api/clusters").header("Content-Type", "application/json").body(&req_15).expect(200);
    assert_eq!(clu_before["clusterCount"], json!(0), "写入 17 日转账前 15 日应无集群: {clu_before}");
    let susp_before = board.get_json("/api/suspicious?end=2026-12-15&days=1");

    // 注入 12月17日 才发生的直转(+48)、共入金(+35)、同步提现(+18)、无时间戳流水(0)、17日建号时间(+10)、17日异常报警
    let save_f = |addr: &str, flows: Value| {
        board
            .bench
            .cache
            .save_wallet_funding(&crate::cache::WalletFundingRecord {
                address: addr.to_string(),
                fetched_at: d18_noon,
                status: "ok".into(),
                error: String::new(),
                scanned: 50,
                filtered: 0,
                flows,
            })
            .unwrap();
    };
    save_f(
        w_a,
        json!([
            { "direction": "out", "counterparty": w_b,         "amountUsdt": 500.0,  "timestamp": d17_10am,      "isExchangeHot": false },
            { "direction": "in",  "counterparty": priv_funder, "amountUsdt": 2000.0, "timestamp": d17_10am + 60, "isExchangeHot": false },
            { "direction": "out", "counterparty": priv_funder, "amountUsdt": 1000.0, "timestamp": d17_10am + 300,"isExchangeHot": false },
            { "direction": "out", "counterparty": w_b,         "amountUsdt": 100.0,  "timestamp": 0,             "isExchangeHot": false }
        ]),
    );
    save_f(
        w_b,
        json!([
            { "direction": "in",  "counterparty": w_a,         "amountUsdt": 500.0,  "timestamp": d17_10am,      "isExchangeHot": false },
            { "direction": "in",  "counterparty": priv_funder, "amountUsdt": 1800.0, "timestamp": d17_10am + 80, "isExchangeHot": false },
            { "direction": "out", "counterparty": priv_funder, "amountUsdt": 1000.0, "timestamp": d17_10am + 325,"isExchangeHot": false }
        ]),
    );
    board.bench.cache.save_first_trade(w_a, Some(d17_10am * 1000), d18_noon as f64).unwrap();
    board.bench.cache.save_first_trade(w_b, Some((d17_10am + 1800) * 1000), d18_noon as f64).unwrap();
    board
        .bench
        .cache
        .save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
            id: 0,
            address: w_alert17.to_string(),
            triggered_at: d17_10am,
            level: 3,
            window_pnl: 4_000_000_000,
            roi: Some(0.45),
            strategy: "盘中方向".into(),
            rules: "三级预警".into(),
            tg_sent: false,
            snapshot: "{}".into(),
        })
        .unwrap();

    // 关键 P0 断言 1: 注入 17 日未来记录后, 再查 2026-12-15 必须 100% 不受任何影响!
    let clu_after_15 = board.ask("POST", "/api/clusters").header("Content-Type", "application/json").body(&req_15).expect(200);
    assert_eq!(clu_after_15["clusterCount"], json!(0), "17日转账绝不能给15日集群加分: {clu_after_15}");
    assert_eq!(clu_after_15["strongEdgeCount"], json!(0), "{clu_after_15}");
    assert_eq!(clu_after_15["pairs"], clu_before["pairs"]);
    assert!(clu_after_15["fundingCoverage"]["excludedFuture"].as_u64().unwrap() >= 6, "应明确记录滤除的未来资金条数: {clu_after_15}");

    let seed_anom_15 = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(br#"{"series":"btc-updown-5m","end":"2026-12-15","days":1,"seed":"anomalies","fetchFunding":false}"#)
        .expect(200);
    assert_eq!(seed_anom_15["scannedWallets"], json!(0), "17日才触发的报警绝不能混入15日种子: {seed_anom_15}");

    let susp_after_15 = board.get_json("/api/suspicious?end=2026-12-15&days=1");
    assert_eq!(susp_after_15["items"], susp_before["items"], "17日转账/报警绝不能改变15日可疑队列: {susp_after_15}");
    assert_eq!(susp_after_15["counts"], susp_before["counts"]);

    // 关键 P0 断言 2: 查询 end=2026-12-18 时, 17日转账应当正常生效并显现(同时 0 时间戳流水仍不计入)
    let req_18 = serde_json::to_vec(&json!({
        "series": SERIES,
        "end": "2026-12-18",
        "days": 5,
        "addresses": [w_a, w_b],
        "fetchFunding": false
    }))
    .unwrap();
    let clu_18 = board.ask("POST", "/api/clusters").header("Content-Type", "application/json").body(&req_18).expect(200);
    assert_eq!(clu_18["clusterCount"], json!(1), "18日查询应正常识别17日发生的资金关联: {clu_18}");
    let c0 = &clu_18["clusters"][0];
    assert!(c0["linkScore"].as_u64().unwrap() >= 80, "{c0}");
    assert_eq!(c0["behaviorScore"], json!(0), "纯资金关联无异常交易, behaviorScore 必须为 0: {c0}");
    assert_eq!(c0["priority"], json!("low"), "纯资金关联无异常交易必须排低优先, 不能误判重点复核: {c0}");
    assert_eq!(c0["pairs"][0]["funding"]["directTransfers"].as_array().unwrap().len(), 1, "timestamp=0 的未知时间直转必须被排除");

    // 关键 P0 断言 3: Smart Money 新号爆发型在 12-15 回看应按 12-15 日终算账龄(30h <= 72h -> 入围), 而 12-18 已 90h -> 不入围
    let sm_15 = board.get_json("/api/smartmoney?type=newburst&scope=all&end=2026-12-15&days=1");
    let sm_15_addrs: Vec<String> = sm_15["rows"].as_array().unwrap().iter().map(|r| r["address"].as_str().unwrap().to_ascii_lowercase()).collect();
    assert!(sm_15_addrs.contains(&w_new15.to_string()), "12-15回看时 w_new15 仅 30h 应入围新号爆发型: {sm_15}");
    let sm_18 = board.get_json("/api/smartmoney?type=newburst&scope=all&end=2026-12-18&days=5");
    let sm_18_addrs: Vec<String> = sm_18["rows"].as_array().unwrap().iter().map(|r| r["address"].as_str().unwrap().to_ascii_lowercase()).collect();
    assert!(!sm_18_addrs.contains(&w_new15.to_string()), "12-18回看时 w_new15 已 90h 应自然退出新号榜: {sm_18}");
}

#[test]
fn three_dimensional_scoring_core_peripheral_and_batch_wash_one_way_transfer() {
    let board = Kit::new("research-3d-wash-core").open();
    let now_s = (board.bench.clock.clock())() as i64;
    let wash_win = "0xaa01000000000000000000000000000000000001";
    let wash_lose = "0xaa02000000000000000000000000000000000002"; // 持续亏损的配合号(pnl < 0)
    let periph = "0xaa03000000000000000000000000000000000003";    // 外围成员: 仅与 wash_lose 有一笔小直转, 0 交易重合
    let fund_only_a = "0xbb01000000000000000000000000000000000001";
    let fund_only_b = "0xbb02000000000000000000000000000000000002";
    let funder = "0xf999000000000000000000000000000000000001";
    let mm = "0x9191919191919191919191919191919191919191";

    // 1) wash_win 与 wash_lose 在 5 轮里直接互成交对敲: wash_win 买 Up 赢 +150U/轮(共+750U), wash_lose 挂卖(实际做 Down)亏 -150U/轮(共-750U)!
    //    同时 fund_only_a / fund_only_b 各自独立打 3 轮(无重合, 无异常交易), 但有直转+共入金(linkScore=83, behaviorScore=0)
    let mut tx = 8000usize;
    for r in 0..5i64 {
        let st = MIDNIGHT + (r + 1) * 300;
        let mut evs = Vec::new();
        tx += 1;
        // wash_win 主动吃 wash_lose 挂单: 反向同步且直接互成交!
        evs.push(fill_event(tx, st, 25, wash_win, wash_lose, "Up", "Up", 300, 50));
        if r < 3 {
            tx += 1;
            evs.push(fill_event(tx, st, 70, fund_only_a, mm, "Up", "Up", 200, 50));
        } else {
            tx += 1;
            evs.push(fill_event(tx, st, 120, fund_only_b, mm, "Up", "Up", 200, 50));
        }
        if r == 4 {
            tx += 1;
            evs.push(fill_event(tx, st, 200, periph, mm, "Up", "Up", 100, 50));
        }
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();

        // 写入本地 pairs 缓存记录 wash_win <-> wash_lose 直接互成交
        let loaded = board.bench.cache.load_rounds(SERIES, &[st]).unwrap();
        let win_rec = loaded[&st].stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(wash_win)).unwrap().1.clone();
        let basis = record_basis(&win_rec);
        let mut pairs = Stats::new();
        // fills=1, taker_usd=150U, maker_usd=0, buy=150U, shares=300, edge=+150U (wash_win 从 wash_lose 赢走 150U)
        pairs.insert(wash_lose.to_string(), vec![1, 150_000_000, 0, 150_000_000, 300_000_000, 150_000_000, 25, 25]);
        board.bench.cache.save_pairs(SERIES, wash_win, st, &pairs, true, 1, (st + 325) as f64, &basis).unwrap();
    }

    // 写入资金缓存(全部早于 now_s):
    // - wash_lose <-> periph 有一笔资金直转(构成 A←强对敲→B←仅直转→C 的链式集群, 检验核心/外围分级)
    // - fund_only_a <-> fund_only_b 有资金直转 + 共用私人入金源(linkScore=83, behaviorScore=0)
    let t_fund = MIDNIGHT + 3600;
    let t_fund_b = MIDNIGHT + 1800;
    let save_f = |addr: &str, flows: Value| {
        board
            .bench
            .cache
            .save_wallet_funding(&crate::cache::WalletFundingRecord {
                address: addr.to_string(),
                fetched_at: now_s,
                status: "ok".into(),
                error: String::new(),
                scanned: 50,
                filtered: 0,
                flows,
            })
            .unwrap();
    };
    save_f(wash_lose, json!([{ "direction": "out", "counterparty": periph, "amountUsdt": 400.0, "timestamp": t_fund, "isExchangeHot": false }]));
    save_f(periph, json!([{ "direction": "in", "counterparty": wash_lose, "amountUsdt": 400.0, "timestamp": t_fund, "isExchangeHot": false }]));
    save_f(
        fund_only_a,
        json!([
            { "direction": "out", "counterparty": fund_only_b, "amountUsdt": 900.0, "timestamp": t_fund_b, "isExchangeHot": false },
            { "direction": "in",  "counterparty": funder,      "amountUsdt": 2000.0, "timestamp": t_fund_b - 300, "isExchangeHot": false }
        ]),
    );
    save_f(
        fund_only_b,
        json!([
            { "direction": "in", "counterparty": fund_only_a, "amountUsdt": 900.0, "timestamp": t_fund_b, "isExchangeHot": false },
            { "direction": "in", "counterparty": funder,      "amountUsdt": 2000.0, "timestamp": t_fund_b - 100, "isExchangeHot": false }
        ]),
    );

    // 1) 调用 POST /api/clusters (seed="auto") — 亏损号 wash_lose 与 1-hop 外围号 periph/fund_only_b 必须自动入选!
    let auto_rep = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(serde_json::to_string(&json!({ "series": SERIES, "end": day().to_string(), "days": 1, "seed": "auto" })).unwrap().as_bytes())
        .expect(200);
    let clus = auto_rep["clusters"].as_array().unwrap();
    assert!(clus.len() >= 2, "应至少发现对敲集群与纯资金关联集群: {auto_rep}");

    // 排序第一的必须是「对敲 + 利益单向转移」集群(重点复核), 而绝不是 linkScore=83 的纯资金关联!
    let top_c = &clus[0];
    assert_eq!(top_c["priority"], json!("high"), "对敲集群应为重点复核: {top_c}");
    assert!(top_c["behaviorScore"].as_u64().unwrap() >= 80, "{top_c}");
    let top_tags: Vec<&str> = top_c["evidenceTags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(top_tags.contains(&"反向同步直接对敲"), "批量集群应接入直接对敲检测: {top_tags:?}");
    assert!(top_tags.contains(&"利益单向转移"), "固定一方连赢5轮净转750U应命中利益单向转移: {top_tags:?}");

    // 核心 vs 外围分级验收: wash_win & wash_lose 为 core, periph 为 peripheral!
    let members = top_c["members"].as_array().unwrap();
    let find_m = |addr: &str| members.iter().find(|m| m["address"].as_str().unwrap().eq_ignore_ascii_case(addr));
    let m_win = find_m(wash_win).expect("wash_win 应在集群内");
    let m_lose = find_m(wash_lose).expect("亏损配合号 wash_lose 必须被自动发现");
    let m_periph = find_m(periph).expect("1-hop 资金关联外围成员 periph 必须自动拉入");
    assert_eq!(m_win["role"], json!("core"), "{m_win}");
    assert_eq!(m_lose["role"], json!("core"), "{m_lose}");
    assert_eq!(m_periph["role"], json!("peripheral"), "仅直转无交易重合的外围成员不得被标为核心成员: {m_periph}");
    assert_eq!(m_periph["maxBehaviorScore"], json!(0), "{m_periph}");

    // 纯资金关联集群(fund_only_a <-> fund_only_b)必须 linkScore>=80, behaviorScore==0, priority=="low"
    let fund_c = clus
        .iter()
        .find(|c| {
            c["members"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["address"].as_str().unwrap().eq_ignore_ascii_case(fund_only_a))
        })
        .expect("应识别 fund_only 集群");
    assert!(fund_c["linkScore"].as_u64().unwrap() >= 80, "{fund_c}");
    assert_eq!(fund_c["behaviorScore"], json!(0), "{fund_c}");
    assert_eq!(fund_c["priority"], json!("low"), "纯资金直转+共源无交易重合必须降级为低优先: {fund_c}");
    assert_eq!(fund_c["confidence"], json!("link_only"), "{fund_c}");

    // 2) 统一入口 GET /api/suspicious 排名校验: 对敲集群排在纯资金集群之前
    let susp = board.get_json(&format!("/api/suspicious?end={}&days=1", day()));
    let items = susp["items"].as_array().unwrap();
    assert!(items.len() >= 2, "{susp}");
    assert_eq!(items[0]["priority"], json!("high"), "{susp}");
    assert!(items[0]["signalCodes"].as_array().unwrap().iter().any(|v| v == "wash_direct"), "{items:?}");
    let low_idx = items.iter().position(|it| it["priority"] == "low").expect("纯资金集群应在低优先里");
    assert!(low_idx > 0, "低优先纯资金关联绝不能排在重点复核对敲集群前面");
}

#[test]
fn triphase_book_drop_rejects_after_fill_drop_and_computes_baseline() {
    let board = Kit::new("research-triphase-book").open();
    let store = Store::open(&board.bench.dir.0.join("predict_book.sqlite3")).unwrap();
    let normal_w = "0x7777000000000000000000000000000000000001";

    // 构造 3 轮:
    // - 轮 0: 深度骤降发生在 t0 + 400ms (成交之后, 吃单自身消耗!) -> 严格吃单前 preDropEvents 必须为 0, duringDropEvents 必须为 1!
    // - 轮 1, 2: 深度骤降发生在 t0 - 200ms (严格成交之前) -> preDropEvents 累加为 2!
    // - 普通钱包 normal_w 在每轮 t0 + 40s 安静盘口入场 -> 同轮普通钱包基线 preDropRate = 0.0!
    for i in 0..3i64 {
        let st = MIDNIGHT + (i + 1) * 300;
        let evs = vec![
            fill_event((i * 10 + 1) as usize, st, -40, SNIPER, ME, "Down", "Down", 200, 52),
            fill_event((i * 10 + 2) as usize, st, 40, normal_w, OTHER_MAKER, "Up", "Down", 100, 50),
        ];
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();

        let loaded = board.bench.cache.load_rounds(SERIES, &[st]).unwrap();
        let me_rec = loaded[&st].stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(ME)).unwrap().1.clone();
        let basis = record_basis(&me_rec);
        let mut pairs = Stats::new();
        pairs.insert(SNIPER.to_string(), vec![1, 0, 96_000_000, 96_000_000, 200_000_000, -96_000_000, -40, -40]);
        board.bench.cache.save_pairs(SERIES, ME, st, &pairs, true, 1, (st + 325) as f64, &basis).unwrap();

        let mid = 9900 + i;
        store
            .save_round(
                SERIES,
                &RoundInfo {
                    slug: format!("btc-updown-5m-{st}"),
                    start: st,
                    end: st + 300,
                    market_id: mid,
                    title: "Triphase Test".into(),
                    precision: 2,
                    fee_bps: Some(200),
                    status: "RESOLVED".into(),
                    trading_status: "CLOSED".into(),
                    start_price: Some(98000.0),
                    end_price: Some(97900.0),
                    result: Some(RoundResult::Down),
                },
            )
            .unwrap();
        let t0_ms = (st - 40) * 1000;
        let f_thick = encode_frame(None, &make_book(&[(47, 100_000)], &[(49, 200_000)])); // 2000 份
        let f_thin = encode_frame(None, &make_book(&[(47, 100_000)], &[(49, 30_000)]));  // 300 份 (-85%)
        let f_quiet = encode_frame(None, &make_book(&[(47, 100_000)], &[(49, 100_000)]));
        if i == 0 {
            // 成交前盘口稳定厚实, 直到成交后 +400ms 才骤降(吃单消耗)
            store.add_frame(mid, t0_ms - 2_000, 0, &f_thick).unwrap();
            store.add_frame(mid, t0_ms - 100, 0, &f_thick).unwrap();
            store.add_frame(mid, t0_ms + 400, 0, &f_thin).unwrap();
            store.add_frame(mid, t0_ms + 5_000, 0, &f_quiet).unwrap();
        } else {
            // 严格成交前骤降(-200ms)
            store.add_frame(mid, t0_ms - 2_000, 0, &f_thick).unwrap();
            store.add_frame(mid, t0_ms - 200, 0, &f_thin).unwrap();
            store.add_frame(mid, t0_ms + 400, 0, &f_thin).unwrap();
            store.add_frame(mid, t0_ms + 5_000, 0, &f_quiet).unwrap();
        }
        // normal_w 在 st+40s 入场时盘口平稳
        let nt0 = (st + 40) * 1000;
        store.add_frame(mid, nt0 - 2_000, 0, &f_quiet).unwrap();
        store.add_frame(mid, nt0 - 100, 0, &f_quiet).unwrap();
        store.finish_round(SERIES, st).unwrap();
    }
    drop(store);

    let rep = board.get_json(&format!("/api/predators?address={ME}&end={}&days=1", day()));
    let mk = &rep["rows"][0]["markout"];
    assert_eq!(mk["bookCoveredRounds"], json!(3), "{mk}");
    assert!((mk["bookCoverageRate"].as_f64().unwrap() - 1.0).abs() < 1e-6, "{mk}");
    assert_eq!(mk["preDropEvents"], json!(2), "轮0成交后+400ms骤降绝不能误算作吃单前骤降: {mk}");
    assert_eq!(mk["depthDropEvents"], json!(2), "{mk}");
    assert_eq!(mk["duringDropEvents"], json!(1), "轮0应在 duringDropEvents 体现成交瞬间消耗: {mk}");
    assert!(mk["baselineSamples"].as_u64().unwrap() >= 3, "{mk}");
    assert_eq!(mk["baselinePreDropRate"], json!(0.0), "同轮普通钱包基线应为 0: {mk}");
}

#[test]
fn suspicious_unified_queue_late_round_review_persistence_and_auto_reopen() {
    let mut kit = Kit::new("research-suspicious-triage");
    let watch_path = kit.bench.dir.0.join("watchlist.json");
    kit.parts.watchlist = Watchlist::open(Some(&watch_path)).unwrap();
    let board = kit.open();
    let now_s = (board.bench.clock.clock())() as i64;
    let late_whale = "0xdd01000000000000000000000000000000000001";
    let mm = "0x9292929292929292929292929292929292929292";

    // 构造 5 轮尾盘集中大额交易(5m 市场最后 50s 入场, 每轮买 200U 共 1000U)
    for r in 0..5i64 {
        let st = MIDNIGHT + (r + 1) * 300;
        let evs = vec![fill_event((9000 + r) as usize, st, 250, late_whale, mm, "Up", "Up", 400, 50)];
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }

    // 1) 初始应出现在待复核队列
    let init = board.get_json(&format!("/api/suspicious?end={}&days=1&status=pending", day()));
    assert_eq!(init["counts"]["pending"], json!(1), "{init}");
    let item = &init["items"][0];
    let lead_id = item["id"].as_str().unwrap().to_string();
    assert!(item["signalCodes"].as_array().unwrap().iter().any(|c| c == "late_round"), "{item}");

    // 2) POST /api/researchreview 校验非法状态 400、CSRF 403、密码锁 401
    assert_eq!(
        board
            .ask("POST", "/api/researchreview")
            .header("Content-Type", "application/json")
            .body(br#"{"id":"wallet:0xdd01000000000000000000000000000000000001","status":"bogus"}"#)
            .send()
            .status,
        400
    );
    assert_eq!(
        board
            .ask("POST", "/api/researchreview")
            .header("Content-Type", "application/json")
            .header("Origin", "https://evil.example")
            .body(br#"{"id":"wallet:0xdd01000000000000000000000000000000000001","status":"dismissed"}"#)
            .send()
            .status,
        403
    );
    let locked = board.serve(Listen { password: Some("secret-review-2026"), ..Listen::default() });
    assert_eq!(
        locked
            .ask("POST", "/api/researchreview")
            .header("Content-Type", "application/json")
            .body(br#"{"id":"wallet:0xdd01000000000000000000000000000000000001","status":"dismissed"}"#)
            .send()
            .status,
        401
    );

    // 3) 标记为「已排除」并持久化到 research.json
    let dismiss_body = serde_json::to_vec(&json!({
        "id": lead_id,
        "kind": "wallet",
        "addresses": [late_whale],
        "status": "dismissed",
        "reason": "确认为正常尾盘套利",
        "snapshotBehaviorScore": item["scores"]["behaviorScore"],
        "snapshotEvidenceCodes": item["signalCodes"],
    }))
    .unwrap();
    let saved = board
        .ask("POST", "/api/researchreview")
        .header("Content-Type", "application/json")
        .body(&dismiss_body)
        .expect(200);
    assert_eq!(saved["persisted"], json!(true));
    assert_eq!(saved["entry"]["status"], json!("dismissed"));

    // 从磁盘重载 ResearchStore 验证持久化不丢失
    let reloaded = crate::web::research::ResearchStore::open(Some(board.bench.dir.0.join("research.json")), Lines::default().log());
    assert_eq!(reloaded.reviews()[&lead_id].status, "dismissed");
    assert_eq!(reloaded.reviews()[&lead_id].reason, "确认为正常尾盘套利");

    // 此时 pending 队列为空, dismissed 队列为 1
    let after_dismiss = board.get_json(&format!("/api/suspicious?end={}&days=1&status=pending", day()));
    assert_eq!(after_dismiss["counts"]["pending"], json!(0), "{after_dismiss}");
    assert_eq!(after_dismiss["counts"]["dismissed"], json!(1), "{after_dismiss}");

    // 4) 出现新关键证据(三级异常预警, 且早于 as_of_sec) -> 自动重回待复核(reopened=true)!
    board
        .bench
        .cache
        .save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
            id: 0,
            address: late_whale.to_string(),
            triggered_at: now_s - 600,
            level: 3,
            window_pnl: 5_000_000_000,
            roi: Some(0.55),
            strategy: "尾盘集中".into(),
            rules: "三级预警".into(),
            tg_sent: false,
            snapshot: "{}".into(),
        })
        .unwrap();
    let reopened_rep = board.get_json(&format!("/api/suspicious?end={}&days=1&status=pending", day()));
    assert_eq!(reopened_rep["counts"]["pending"], json!(1), "出现新关键证据后应自动重回待复核: {reopened_rep}");
    assert_eq!(reopened_rep["counts"]["reopened"], json!(1), "{reopened_rep}");
    assert_eq!(reopened_rep["items"][0]["reopened"], json!(true));
    assert!(!reopened_rep["items"][0]["newEvidence"].as_array().unwrap().is_empty());
}

#[test]
fn phase_c_cluster_expansion_new_member_rollup_and_rule_stats_conversion() {
    let mut kit = Kit::new("research-phase-c-automation");
    let watch_path = kit.bench.dir.0.join("watchlist.json");
    kit.parts.watchlist = Watchlist::open(Some(&watch_path)).unwrap();
    let board = kit.open();
    let now_s = (board.bench.clock.clock())() as i64;

    let core_a = "0xee01000000000000000000000000000000000001";
    let core_b = "0xee02000000000000000000000000000000000002";
    let new_c = "0xee03000000000000000000000000000000000003";
    let ext_funder = "0xf777000000000000000000000000000000000001";
    let ext_sink = "0xf888000000000000000000000000000000000002";
    let mm = "0x9393939393939393939393939393939393939393";

    // 1) core_a 与 core_b 同步交易 5 轮(固定 2x 仓位, 同向买 Up) -> 先聚成 2 人集群
    let mut tx = 9500usize;
    for r in 0..5i64 {
        let st = MIDNIGHT + (r + 1) * 300;
        let mut evs = vec![
            fill_event(tx + 1, st, 20, core_a, mm, "Up", "Up", 400, 50),
            fill_event(tx + 2, st, 21, core_b, mm, "Up", "Up", 200, 50),
        ];
        tx += 3;
        if r == 4 {
            // new_c 仅参与 1 轮, 初始无任何资金关联
            evs.push(fill_event(tx, st, 180, new_c, mm, "Up", "Up", 100, 50));
        }
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }

    // 给 core_a 写入外部入金 3000U、外部出金 1200U (均早于 now_s)
    let t_f = MIDNIGHT + 3000;
    let save_f = |addr: &str, flows: Value| {
        board
            .bench
            .cache
            .save_wallet_funding(&crate::cache::WalletFundingRecord {
                address: addr.to_string(),
                fetched_at: now_s,
                status: "ok".into(),
                error: String::new(),
                scanned: 40,
                filtered: 0,
                flows,
            })
            .unwrap();
    };
    save_f(
        core_a,
        json!([
            { "direction": "in",  "counterparty": ext_funder, "amountUsdt": 3000.0, "timestamp": t_f - 600, "isExchangeHot": false },
            { "direction": "out", "counterparty": ext_sink,   "amountUsdt": 1200.0, "timestamp": t_f - 200, "isExchangeHot": false }
        ]),
    );

    // 初始查到 2 人集群, 手动将其标记为「已排除」
    let rep1 = board.get_json(&format!("/api/suspicious?end={}&days=1&status=all", day()));
    assert_eq!(rep1["counts"]["pending"], json!(1), "{rep1}");
    let c2_item = &rep1["items"][0];
    let c2_id = c2_item["id"].as_str().unwrap().to_string();
    assert_eq!(c2_item["addresses"].as_array().unwrap().len(), 2, "{c2_item}");

    let dismiss_req = serde_json::to_vec(&json!({
        "id": c2_id,
        "kind": "cluster",
        "addresses": [core_a, core_b],
        "status": "dismissed",
        "reason": "先排除观察后续扩容",
        "snapshotBehaviorScore": c2_item["scores"]["behaviorScore"],
        "snapshotEvidenceCodes": c2_item["signalCodes"],
    }))
    .unwrap();
    board.ask("POST", "/api/researchreview").header("Content-Type", "application/json").body(&dismiss_req).expect(200);

    // 验证 ruleStats 中 coord_sync 已统计 dismissed=1, confirmRate=0.0, reviewLog 包含该排除记录
    let rep_dis = board.get_json(&format!("/api/suspicious?end={}&days=1&status=all", day()));
    assert_eq!(rep_dis["counts"]["dismissed"], json!(1), "{rep_dis}");
    let rs_sync = rep_dis["ruleStats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == "coord_sync")
        .expect("ruleStats 应包含 coord_sync");
    assert_eq!(rs_sync["dismissed"], json!(1), "{rs_sync}");
    assert_eq!(rs_sync["confirmRate"], json!(0.0), "{rs_sync}");
    assert_eq!(rep_dis["reviewLog"].as_array().unwrap().len(), 1, "{rep_dis}");
    assert_eq!(rep_dis["reviewLog"][0]["reason"], json!("先排除观察后续扩容"));

    // 2) 老集群出现新成员: core_b -> new_c 发生 550U 资金直转 -> 集群扩成 3 人!
    //    必须自动识别 new_cluster_member、列出 newMembers=[new_c]、自动重回待复核(reopened=true), 并正确拆分 corePnl/peripheralPnl 与 fundingFlowSummary!
    save_f(core_b, json!([{ "direction": "out", "counterparty": new_c, "amountUsdt": 550.0, "timestamp": t_f, "isExchangeHot": false }]));
    save_f(new_c, json!([{ "direction": "in",  "counterparty": core_b, "amountUsdt": 550.0, "timestamp": t_f, "isExchangeHot": false }]));

    let rep2 = board.get_json(&format!("/api/suspicious?end={}&days=1&status=pending", day()));
    assert_eq!(rep2["counts"]["pending"], json!(1), "老集群新增成员应自动重回待复核: {rep2}");
    assert_eq!(rep2["counts"]["reopened"], json!(1), "{rep2}");
    let expanded = &rep2["items"][0];
    assert_eq!(expanded["reopened"], json!(true), "{expanded}");
    let nms = expanded["newMembers"].as_array().unwrap();
    assert_eq!(nms.len(), 1, "应精准列出 1 个新增成员: {expanded}");
    assert_eq!(nms[0]["address"].as_str().unwrap().to_ascii_lowercase(), new_c);
    assert!(expanded["signalCodes"].as_array().unwrap().iter().any(|c| c == "new_cluster_member"), "{expanded}");

    // 核验核心/外围盈亏拆分与链上资金流向聚合(内部直转去重只计 1 笔 550U, 外部入金 3000U / 出金 1200U / 净流入 +1800U)
    assert_eq!(expanded["evidence"]["corePnl"], json!(1_500_000_000), "{expanded}");
    assert_eq!(expanded["evidence"]["peripheralPnl"], json!(50_000_000), "{expanded}");
    let ffs = &expanded["evidence"]["fundingFlowSummary"];
    assert_eq!(ffs["directTransferCount"], json!(1), "内部直转双向缓存不得重复计数: {ffs}");
    assert_eq!(ffs["directTransferUsd"], json!(550.0), "{ffs}");
    assert_eq!(ffs["extInUsd"], json!(3000.0), "{ffs}");
    assert_eq!(ffs["extOutUsd"], json!(1200.0), "{ffs}");
    assert_eq!(ffs["netExtFlowUsd"], json!(1800.0), "{ffs}");
}

#[test]
fn my_address_excluded_from_wash_cluster_and_reasons_deduped_and_link_only_roles() {
    // 1) 配置 myAddresses = [ME] 后: 即使 SNIPER/SNIPER_TWIN 连续 5 轮主动吃 ME 挂单并造成 ME 大亏,
    //    自动集群与可疑发现也不得把 ME 自己聚进对敲操控集群或生成 ME 独立线索;
    //    SNIPER <-> SNIPER_TWIN 应保持独立毒流集群并合并 predator_toxic 证据。
    // 2) 多对对敲集群的 topReasons 必须按类别去重(不出现多行重复「反向同步且直接互成交」), sampleRounds 必须含 pairLabel。
    // 3) 纯资金关联集群的 fundingHighlights 与 topReasons 必须把「钱包间直接转账」排首位, 成员 role 必须是 link_only(资金关联成员)。
    let board = Kit::new("research-myaddr-dedup-linkonly").open();
    let now_s = (board.bench.clock.clock())() as i64;
    let wash_a = "0xcc01000000000000000000000000000000000001";
    let wash_b = "0xcc02000000000000000000000000000000000002";
    let wash_c = "0xcc03000000000000000000000000000000000003";
    let fund_a = "0xdd01000000000000000000000000000000000001";
    let fund_b = "0xdd02000000000000000000000000000000000002";
    let funder = "0xf888000000000000000000000000000000000001";
    let funder2 = "0xf888000000000000000000000000000000000002";
    let mm = "0x9191919191919191919191919191919191919191";

    // 先保存 ME 为「我的地址」
    let cfg_body = serde_json::to_vec(&json!({ "myAddresses": [ME] })).unwrap();
    board.ask("POST", "/api/researchconfig").header("Content-Type", "application/json").body(&cfg_body).expect(200);

    let mut tx = 9500usize;
    for r in 0..5i64 {
        let st = MIDNIGHT + (r + 1) * 300;
        let mut evs = Vec::new();
        // SNIPER & SNIPER_TWIN 在盘前 -45s / -44s 连续吃 ME 挂单
        tx += 1;
        evs.push(fill_event(tx, st, -45, SNIPER, ME, "Up", "Up", 500, 50));
        tx += 1;
        evs.push(fill_event(tx, st, -44, SNIPER_TWIN, ME, "Up", "Up", 100, 50));
        // wash_a 分别与 wash_b、wash_c 直接对敲(构造同一集群内 2 对对敲, 检验 topReasons 去重聚合)
        tx += 1;
        evs.push(fill_event(tx, st, 25, wash_a, wash_b, "Up", "Up", 300, 50));
        tx += 1;
        evs.push(fill_event(tx, st, 25, wash_a, wash_c, "Up", "Up", 200, 50));
        // fund_a / fund_b 各自独立交易(无重合)
        if r < 3 {
            tx += 1;
            evs.push(fill_event(tx, st, 110, fund_a, mm, "Up", "Up", 100, 50));
        } else {
            tx += 1;
            evs.push(fill_event(tx, st, 180, fund_b, mm, "Up", "Up", 100, 50));
        }
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();

        let loaded = board.bench.cache.load_rounds(SERIES, &[st]).unwrap();
        let me_rec = loaded[&st].stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(ME)).unwrap().1.clone();
        let mut me_pairs = Stats::new();
        me_pairs.insert(SNIPER.to_string(), vec![1, 0, 250_000_000, 250_000_000, 500_000_000, -250_000_000, -45, -45]);
        me_pairs.insert(SNIPER_TWIN.to_string(), vec![1, 0, 50_000_000, 50_000_000, 100_000_000, -50_000_000, -44, -44]);
        board.bench.cache.save_pairs(SERIES, ME, st, &me_pairs, true, 2, (st + 325) as f64, &record_basis(&me_rec)).unwrap();

        let wa_rec = loaded[&st].stats.iter().find(|(a, _)| a.eq_ignore_ascii_case(wash_a)).unwrap().1.clone();
        let mut wa_pairs = Stats::new();
        wa_pairs.insert(wash_b.to_string(), vec![1, 150_000_000, 0, 150_000_000, 300_000_000, 150_000_000, 25, 25]);
        wa_pairs.insert(wash_c.to_string(), vec![1, 100_000_000, 0, 100_000_000, 200_000_000, 100_000_000, 25, 25]);
        board.bench.cache.save_pairs(SERIES, wash_a, st, &wa_pairs, true, 2, (st + 325) as f64, &record_basis(&wa_rec)).unwrap();
    }

    let t_f = MIDNIGHT + 1200;
    let save_f = |addr: &str, flows: Value| {
        board
            .bench
            .cache
            .save_wallet_funding(&crate::cache::WalletFundingRecord {
                address: addr.to_string(),
                fetched_at: now_s,
                status: "ok".into(),
                error: String::new(),
                scanned: 50,
                filtered: 0,
                flows,
            })
            .unwrap();
    };
    save_f(SNIPER, json!([{ "direction": "in", "counterparty": funder, "amountUsdt": 5000.0, "timestamp": t_f, "isExchangeHot": false }]));
    save_f(SNIPER_TWIN, json!([{ "direction": "in", "counterparty": funder, "amountUsdt": 2000.0, "timestamp": t_f + 45, "isExchangeHot": false }]));
    save_f(
        fund_a,
        json!([
            { "direction": "out", "counterparty": fund_b,  "amountUsdt": 900.0,  "timestamp": t_f + 500, "isExchangeHot": false },
            { "direction": "in",  "counterparty": funder2, "amountUsdt": 2000.0, "timestamp": t_f,       "isExchangeHot": false }
        ]),
    );
    save_f(
        fund_b,
        json!([
            { "direction": "in", "counterparty": fund_a,  "amountUsdt": 900.0,  "timestamp": t_f + 500, "isExchangeHot": false },
            { "direction": "in", "counterparty": funder2, "amountUsdt": 2000.0, "timestamp": t_f + 150, "isExchangeHot": false }
        ]),
    );

    let rep = board.get_json(&format!("/api/suspicious?end={}&days=1&status=all", day()));
    let items = rep["items"].as_array().unwrap();
    // 1) ME 绝不能出现在任何集群或独立可疑线索中
    for it in items {
        let addrs: Vec<String> = it["addresses"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_ascii_lowercase()).collect();
        assert!(!addrs.contains(&ME.to_string()), "已配置的自身地址 ME 不得被当作操控线索或同伙: {it}");
    }
    // SNIPER & SNIPER_TWIN 仍构成独立毒流集群且携带 predator_toxic
    let sniper_item = items
        .iter()
        .find(|it| it["addresses"].as_array().unwrap().iter().any(|v| v.as_str().unwrap().eq_ignore_ascii_case(SNIPER)))
        .expect("SNIPER 集群应仍被检出");
    assert!(sniper_item["signalCodes"].as_array().unwrap().iter().any(|c| c == "predator_toxic"), "{sniper_item}");

    // 2) 多对对敲集群: topReasons 不得出现多行重复「反向同步且直接互成交」, sampleRounds 必带 pairLabel
    let wash_item = items
        .iter()
        .find(|it| it["addresses"].as_array().unwrap().iter().any(|v| v.as_str().unwrap().eq_ignore_ascii_case(wash_a)))
        .expect("wash_a 对敲集群应被检出");
    let wash_reasons: Vec<&str> = wash_item["topReasons"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let wash_dup_cnt = wash_reasons.iter().filter(|r| r.contains("反向同步且直接互成交")).count();
    assert_eq!(wash_dup_cnt, 1, "同类对敲原因必须聚合去重为 1 条，不得重复刷屏: {wash_reasons:?}");
    assert!(wash_reasons.iter().any(|r| r.contains("2 对")), "多对对敲应聚合展示对数: {wash_reasons:?}");
    let srs = wash_item["evidence"]["sampleRounds"].as_array().unwrap();
    assert!(!srs.is_empty(), "{wash_item}");
    assert!(srs[0]["pairLabel"].as_str().is_some_and(|s| s.contains('↔')), "sampleRounds 应携带 pairLabel: {}", srs[0]);

    // 3) 纯资金关联集群: 钱包间直接转账排第一位, 成员 role 为 link_only(资金关联成员)
    let fund_item = items
        .iter()
        .find(|it| it["addresses"].as_array().unwrap().iter().any(|v| v.as_str().unwrap().eq_ignore_ascii_case(fund_a)))
        .expect("fund_a 纯资金关联集群应被检出");
    assert_eq!(fund_item["priority"], json!("low"), "{fund_item}");
    let f_reasons: Vec<&str> = fund_item["topReasons"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(f_reasons.first().is_some_and(|r| r.contains("钱包间直接转账")), "钱包间直接转账权重最高应排首位: {f_reasons:?}");
    for m in fund_item["members"].as_array().unwrap() {
        assert_eq!(m["role"], json!("link_only"), "0 行为分纯资金关联成员不得标为核心成员: {m}");
        assert_eq!(m["roleLabel"], json!("资金关联成员"), "{m}");
    }
}

/// 回归: 1) 负缓存空昵称不得拼出 " ↔ " 空标题; 2) 老集群二次扩容(+C 排除后再 +D)仍须自动重提且不持久化 new_cluster_member;
/// 3) 260 条未来报警不得挤掉历史窗口内报警(SQL 侧时间窗过滤); 4) 资金关联集群合并 L3 异常不得被降级成 low 且 link_only 不计入 corePnl;
/// 5) 多个 myAddresses 之间互成交不得出现在亏损对手榜里。
#[test]
fn audit_regression_empty_names_alert_window_reopen_twice_funding_threat_floor_and_basis() {
    let mut kit = Kit::new("research-audit-regressions");
    let watch_path = kit.bench.dir.0.join("watchlist.json");
    kit.parts.watchlist = Watchlist::open(Some(&watch_path)).unwrap();
    let board = kit.open();
    let now_s = (board.bench.clock.clock())() as i64;

    let a1 = "0xe101000000000000000000000000000000000001";
    let a2 = "0xe102000000000000000000000000000000000002";
    let a3 = "0xe103000000000000000000000000000000000003";
    let a4 = "0xe104000000000000000000000000000000000004";
    let me2 = "0x1111111111111111111111111111111111111112";
    let mm = "0x9595959595959595959595959595959595959595";

    // 配置两个自身地址, 验证 predators 排除 myAddresses[1]
    let cfg_body = serde_json::to_vec(&json!({ "myAddresses": [ME, me2], "defaultDays": 7 })).unwrap();
    board.ask("POST", "/api/researchconfig").header("Content-Type", "application/json").body(&cfg_body).expect(200);

    // 1) 为 a1/a2 写入负缓存空字符串昵称 "" (模拟 rank::fetch_names 404 负缓存)
    board.bench.cache.save_names(&[(a1, ""), (a2, "")], now_s as f64).unwrap();

    // 2) 构造 a1 与 a2 仅资金直转(0 异常交易重合) + a1 有一条窗口内 L3 异常报警, 且之后有 260 条未来报警
    for r in 0..3i64 {
        let st_a = MIDNIGHT + (r + 1) * 300;
        let st_b = MIDNIGHT + (r + 10) * 300;
        let res_a = settle_events_every(&board.bench.cache, st_a, vec![fill_event((1000 + r) as usize, st_a, 20, a1, mm, "Up", "Up", 400, 50)], 300);
        let res_b = settle_events_every(&board.bench.cache, st_b, vec![fill_event((1100 + r) as usize, st_b, 80, a2, mm, "Down", "Down", 400, 50)], 300);
        board.bench.cache.save_round(&res_a, (st_a + 320) as f64).unwrap();
        board.bench.cache.save_round(&res_b, (st_b + 320) as f64).unwrap();
    }
    // ME 与 me2 互成交并缓存 pairs
    let st_me = MIDNIGHT + 20 * 300;
    let me_ev = fill_event(1200, st_me, 15, me2, ME, "Up", "Up", 400, 50);
    let res_me = settle_events_every(&board.bench.cache, st_me, vec![me_ev], 300);
    board.bench.cache.save_round(&res_me, (st_me + 320) as f64).unwrap();
    let me_rec = &res_me.stats[ME];
    let mut p_me = indexmap::IndexMap::new();
    p_me.insert(me2.to_string(), vec![1, 0, 200_000_000, 0, 400_000_000, -200_000_000, 15, 15]);
    board.bench.cache.save_pairs(SERIES, ME, st_me, &p_me, true, 1, (st_me + 330) as f64, &record_basis(me_rec)).unwrap();

    // predators 不得把用户自己的 me2 当作亏损对手
    let pred = board.get_json(&format!("/api/predators?address={ME}&end={}&days=1", day()));
    assert!(
        pred["rows"].as_array().unwrap().iter().all(|r| !r["address"].as_str().unwrap().eq_ignore_ascii_case(me2)),
        "myAddresses 里的第二个自有地址不应出现在亏损对手榜: {pred}"
    );

    // 写入 a1 -> a2 窗口内直转
    let tx_ts = MIDNIGHT + 120;
    let save_f = |addr: &str, ts: i64, flows: Value| {
        board.bench.cache.save_wallet_funding(&crate::cache::WalletFundingRecord {
            address: addr.to_string(),
            fetched_at: ts,
            status: "ok".into(),
            error: String::new(),
            scanned: 1,
            filtered: 1,
            flows,
        }).unwrap();
    };
    save_f(a1, tx_ts, json!([{"direction":"out","counterparty":a2,"amountUsdt":600.0,"timestamp":tx_ts}]));
    save_f(a2, tx_ts, json!([{"direction":"in","counterparty":a1,"amountUsdt":600.0,"timestamp":tx_ts}]));

    // 写入 a1 窗口内 L3 报警, 再写入 260 条未来时间(> as_of_sec)报警验证 SQL 侧窗口过滤不被挤掉
    board.bench.cache.save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
        id: 0, address: a1.to_string(), level: 3, rules: "24h异常盈利".to_string(),
        strategy: "盘中方向交易".to_string(), triggered_at: MIDNIGHT + 600,
        window_pnl: 3_500_000_000, roi: Some(0.28), tg_sent: false, snapshot: "{}".to_string(),
    }).unwrap();
    let future_base = MIDNIGHT + 86_400 * 2;
    for i in 0..260i64 {
        board.bench.cache.save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
            id: 0, address: format!("0xf00000000000000000000000000000000000{:04x}", i + 1),
            level: 1, rules: "未来报警".to_string(), strategy: "s".to_string(),
            triggered_at: future_base + i, window_pnl: 600_000_000, roi: Some(0.2),
            tg_sent: false, snapshot: "{}".to_string(),
        }).unwrap();
    }

    let rep = board.get_json(&format!("/api/suspicious?end={}&days=1&status=all", day()));
    let items = rep["items"].as_array().unwrap();
    let clu = items
        .iter()
        .find(|it| it["addresses"].as_array().unwrap().iter().any(|v| v.as_str().unwrap().eq_ignore_ascii_case(a1)))
        .expect("a1 <-> a2 集群应被检出");
    let title = clu["title"].as_str().unwrap();
    assert!(!title.starts_with(" ↔") && title.contains("0xe101"), "负缓存空昵称不得渲染成空标题: {title}");
    assert!(clu["signalCodes"].as_array().unwrap().iter().any(|c| c == "anomaly_t3"), "260 条未来报警不得挤掉窗口内 L3 报警: {clu}");
    assert_eq!(clu["priority"], json!("high"), "含 L3 异常的资金关联集群不得被降级为 low: {clu}");
    assert!(
        clu["topReasons"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().contains("异常规则")),
        "归并进集群的异常报警必须写入 topReasons: {clu}"
    );
    assert_eq!(clu["evidence"]["coreCount"], json!(0));
    assert_eq!(clu["evidence"]["corePnl"], json!(0), "link_only 成员盈亏不得错算进 corePnl: {clu}");

    // 3) 测试老集群二次扩容自动重提: 排除 {a1,a2} -> 加入 a3 重提 -> 排除 {a1,a2,a3} (带 new_cluster_member) -> 加入 a4 必须再次重提!
    let dis_ab = serde_json::to_vec(&json!({
        "id": clu["id"], "addresses": [a1, a2], "status": "dismissed", "reason": "首轮排除",
        "snapshotBehaviorScore": clu["scores"]["behaviorScore"], "snapshotEvidenceCodes": clu["signalCodes"],
    })).unwrap();
    board.ask("POST", "/api/researchreview").header("Content-Type", "application/json").body(&dis_ab).expect(200);

    // 扩容 +a3
    for r in 0..3i64 {
        let st_c = MIDNIGHT + (r + 30) * 300;
        let res_c = settle_events_every(&board.bench.cache, st_c, vec![fill_event((1300 + r) as usize, st_c, 90, a3, mm, "Up", "Up", 400, 50)], 300);
        board.bench.cache.save_round(&res_c, (st_c + 320) as f64).unwrap();
    }
    save_f(a3, tx_ts + 60, json!([{"direction":"in","counterparty":a2,"amountUsdt":400.0,"timestamp":tx_ts + 60}]));
    let rep_c = board.get_json(&format!("/api/suspicious?end={}&days=1&status=all", day()));
    let clu_c = rep_c["items"].as_array().unwrap().iter().find(|it| it["addresses"].as_array().unwrap().len() == 3).expect("应扩容为 3 人集群");
    assert_eq!(clu_c["reopened"], json!(true), "首次扩容必须重提: {clu_c}");

    // 再次排除 {a1,a2,a3} 并故意带上前端可能回传的 "new_cluster_member"
    let dis_abc = serde_json::to_vec(&json!({
        "id": clu_c["id"], "addresses": [a1, a2, a3], "status": "dismissed", "reason": "二次排除",
        "snapshotBehaviorScore": clu_c["scores"]["behaviorScore"], "snapshotEvidenceCodes": clu_c["signalCodes"],
    })).unwrap();
    let saved_abc = board.ask("POST", "/api/researchreview").header("Content-Type", "application/json").body(&dis_abc).expect(200);
    assert!(
        !saved_abc["entry"]["snapshotEvidenceCodes"].as_array().unwrap().iter().any(|c| c == "new_cluster_member"),
        "new_cluster_member 不得写入持久化快照码: {saved_abc}"
    );

    // 二次扩容 +a4
    for r in 0..3i64 {
        let st_d = MIDNIGHT + (r + 40) * 300;
        let res_d = settle_events_every(&board.bench.cache, st_d, vec![fill_event((1400 + r) as usize, st_d, 95, a4, mm, "Up", "Up", 400, 50)], 300);
        board.bench.cache.save_round(&res_d, (st_d + 320) as f64).unwrap();
    }
    save_f(a4, tx_ts + 120, json!([{"direction":"in","counterparty":a3,"amountUsdt":400.0,"timestamp":tx_ts + 120}]));
    let rep_d = board.get_json(&format!("/api/suspicious?end={}&days=1&status=all", day()));
    let clu_d = rep_d["items"].as_array().unwrap().iter().find(|it| it["addresses"].as_array().unwrap().len() == 4).expect("应二次扩容为 4 人集群");
    assert_eq!(clu_d["reopened"], json!(true), "老集群二次扩容仍必须自动重回待复核: {clu_d}");
    assert_eq!(clu_d["status"], json!("pending"), "{clu_d}");
}




/// 钱包研究的结果缓存: 同样的请求再问直接给记着的(不重算); 有新结算的轮次、改了观察列表以后重算, 新的数马上看得到。
/// 警报后追踪: 已经走完 7 天观察期的报警只算观察期里的轮次(7 天以后的不算), 算过一次就记住。
#[test]
fn research_results_are_memoized_and_refresh_when_data_changes() {
    let board = Kit::new("research-memo").open();
    let w_old = "0x7171717171717171717171717171717171717171";
    let w_new = "0x7272727272727272727272727272727272727272";
    let mm = "0x9898989898989898989898989898989898989898";
    let now_s = (board.bench.clock.clock())() as i64;
    let trig_old = ((now_s - 10 * 86_400) / 300) * 300;
    let trig_new = ((now_s - 3600) / 300) * 300;
    for (address, triggered_at) in [(w_old, trig_old), (w_new, trig_new)] {
        board
            .bench
            .cache
            .save_anomaly_alert(&crate::cache::AnomalyAlertRecord {
                id: 0,
                address: address.to_string(),
                level: 2,
                rules: "二级预警".into(),
                strategy: "低价反转".into(),
                triggered_at,
                window_pnl: 1_000_000_000,
                roi: Some(0.3),
                tg_sent: false,
                snapshot: "{}".into(),
            })
            .unwrap();
    }
    // 老报警: 第 1 天赢 +100U(算), 第 8 天赢 +500U(过了 7 天观察期, 不算); 新报警: 触发后 10 分钟赢 +50U
    let specs: [(i64, &str, &str, i64); 3] = [(trig_old + 86_400, w_old, "Up", 200), (trig_old + 8 * 86_400, w_old, "Up", 1000), (trig_new + 600, w_new, "Up", 100)];
    for (idx, (st, who, side, shares)) in specs.into_iter().enumerate() {
        let evs = vec![fill_event(950 + idx, st, 20, who, mm, side, "Up", shares, 50)];
        let res = settle_events_every(&board.bench.cache, st, evs, 300);
        board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    }
    let row_of = |rep: &Value, who: &str| rep["rows"].as_array().unwrap().iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(who)).cloned().unwrap();

    let first = board.get_json("/api/postalert?days=14");
    let old_row = row_of(&first, w_old);
    assert_eq!(old_row["horizons"]["7d"]["pending"], json!(false), "{old_row}");
    assert_eq!(old_row["horizons"]["7d"]["pnl"], json!(100_000_000), "第 8 天的不算进 7 天观察期: {old_row}");
    assert_eq!(row_of(&first, w_new)["horizons"]["1h"]["pnl"], json!(50_000_000));
    let (hits0, runs0) = board.app.memo.counts();

    // 同样的请求再问: 直接给记着的
    let again = board.get_json("/api/postalert?days=14");
    assert_eq!(again["rows"], first["rows"]);
    assert_eq!(board.app.memo.counts(), (hits0 + 1, runs0));

    // 新报警后面又结算了一轮(+30 分钟赢 +25U): 数据变了, 重算, 新的数马上看得到; 老报警的结果不变
    let st = trig_new + 1800;
    let res = settle_events_every(&board.bench.cache, st, vec![fill_event(960, st, 20, w_new, mm, "Up", "Up", 50, 50)], 300);
    board.bench.cache.save_round(&res, (st + 320) as f64).unwrap();
    let after_round = board.get_json("/api/postalert?days=14");
    assert_eq!(board.app.memo.counts().1, runs0 + 1);
    assert_eq!(row_of(&after_round, w_new)["horizons"]["1h"]["pnl"], json!(75_000_000));
    assert_eq!(row_of(&after_round, w_old)["horizons"]["7d"], old_row["horizons"]["7d"]);

    // 页面上把新报警的钱包加进观察列表: 重算, "在观察列表里"马上变
    assert_eq!(row_of(&after_round, w_new)["watched"], json!(false));
    let origin = format!("http://127.0.0.1:{}", board.port);
    let items = json!([{"address": w_new, "label": "", "note": "", "addedAt": 5}]);
    board.post("/api/watchlist", &json!({"items": items})).header("Origin", &origin).expect(200);
    let after_edit = board.get_json("/api/postalert?days=14");
    assert_eq!(board.app.memo.counts().1, runs0 + 2);
    assert_eq!(row_of(&after_edit, w_new)["watched"], json!(true));

    // 换个参数是另一份(不拿别的参数的结果顶替)
    let level3 = board.get_json("/api/postalert?days=14&level=3");
    assert_eq!(level3["totalAlerts"], json!(0));
    assert_eq!(board.app.memo.counts().1, runs0 + 3);
}
