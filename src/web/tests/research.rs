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
    assert!(d_row["priceEdge"].as_f64().unwrap() > 0.15, "{d_row}");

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

    let rep = board.get_json("/api/postalert?days=14");
    assert_eq!(rep["totalAlerts"], json!(2), "{rep}");
    assert_eq!(rep["uniqueWallets"], json!(2), "{rep}");

    // 找 Alert A 与 Alert B
    let rows = rep["rows"].as_array().unwrap();
    let row_a = rows.iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_a)).unwrap();
    let row_b = rows.iter().find(|r| r["address"].as_str().unwrap().eq_ignore_ascii_case(w_b)).unwrap();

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

    // 汇总与按规则拆解: summary.24h completed=1, pending=1, profitableRate=1.0; summary.7d completed=0, pending=2
    assert_eq!(rep["summary"]["24h"]["completed"], json!(1), "{rep}");
    assert_eq!(rep["summary"]["24h"]["pending"], json!(1), "{rep}");
    assert_eq!(rep["summary"]["24h"]["totalPnl"], json!(250_000_000), "{rep}");
    assert_eq!(rep["summary"]["7d"]["completed"], json!(0), "{rep}");
    assert_eq!(rep["summary"]["7d"]["pending"], json!(2), "{rep}");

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
            { "direction": "in",  "peer": private_funder, "amountUsd": 9800.0, "time": base_t, "isExchangeHot": false },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 2000.0, "time": base_t + 1000, "isExchangeHot": true },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 1500.0, "time": base_t + 5000, "isExchangeHot": true },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 1800.0, "time": base_t + 9000, "isExchangeHot": true },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 2200.0, "time": base_t + 13000, "isExchangeHot": true }
        ]),
    );
    save_fund(
        c1_b,
        json!([
            { "direction": "in",  "peer": private_funder, "amountUsd": 5000.0, "time": base_t + 400, "isExchangeHot": false },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 1000.0, "time": base_t + 1000 + 69, "isExchangeHot": true },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 1000.0, "time": base_t + 5000 + 98, "isExchangeHot": true },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 1000.0, "time": base_t + 9000 + 48, "isExchangeHot": true },
            { "direction": "out", "peer": binance_hot,    "amountUsd": 1000.0, "time": base_t + 13000 + 13, "isExchangeHot": true },
            { "direction": "out", "peer": c1_c,           "amountUsd": 600.0,  "time": base_t + 20000, "isExchangeHot": false }
        ]),
    );
    save_fund(
        c1_c,
        json!([
            { "direction": "in", "peer": c1_b, "amountUsd": 600.0, "time": base_t + 20000, "isExchangeHot": false }
        ]),
    );
    save_fund(
        noise_a,
        json!([
            { "direction": "in", "peer": binance_hot, "amountUsd": 3000.0, "time": base_t, "isExchangeHot": true }
        ]),
    );
    save_fund(
        noise_b,
        json!([
            { "direction": "in", "peer": binance_hot, "amountUsd": 3000.0, "time": base_t + 36000, "isExchangeHot": true }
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

    // 2) 参数校验: >50 地址 400、非法地址 400、空 custom 不回退 top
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
fn research_assets_embedded_and_safe() {
    let assets = Assets::Embedded;
    let js = assets.read("js/research.js").expect("js/research.js 应当嵌入静态资源");
    assert!(js.contains("PB.views.research"));
    assert!(js.contains("PB.researchTabs"));
    assert!(js.contains("drawSmartMoney"));
    assert!(js.contains("drawPostAlert"));
    assert!(js.contains("drawClusters"));
    assert!(js.contains("钱包集群榜"));
    assert!(!js.contains("innerHTML"), "js/research.js 不得使用 innerHTML");
    assert!(!js.contains("outerHTML"), "js/research.js 不得使用 outerHTML");
    assert!(!js.contains("insertAdjacentHTML"), "js/research.js 不得使用 insertAdjacentHTML");
}
