//! 榜单 Top N 批量提取、按日导出与去重高频汇总测试(/api/dailytop)。
//! 全部使用虚构地址与本地缓存模拟数据, 不发外部网络请求。

use std::sync::Arc;

use serde_json::{json, Value};

use crate::cli::Common;
use crate::web::app::MarketParts;
use crate::web::assets::Assets;
use crate::web::engine::Engine;
use crate::web::lab::Lab;

use super::site::*;

const BTC_15M: &str = "btc-updown-15m";
const ETH_5M: &str = "eth-updown-5m";

const W_STEADY: &str = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const W_BOOMBUST: &str = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const W_QUARTER: &str = "0xcccccccccccccccccccccccccccccccccccccccc";
const W_ETH: &str = "0xdddddddddddddddddddddddddddddddddddddddd";

fn add_market(kit: &mut Kit, series: &str, interval: i64) {
    let bench = &kit.bench;
    let common = Common {
        series: Some(series.into()),
        cache_dir: Some(bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(bench.cache.clone(), series, shanghai(), interval, 0, bench.clock.clock())),
        lab: Arc::new(Lab::new(common, false, kit.lines.log())),
        rebate_rate: rate(),
    });
}

fn save_trade_round(kit: &Kit, series: &str, interval: i64, start: i64, trade: Trade) {
    let bench = &kit.bench;
    let mut res = settle_events_every(&bench.cache, start, round_events(start, &trade), interval);
    if series != SERIES {
        bench.cache.delete_rounds(SERIES, &[start]).unwrap();
        res.series = series.into();
    }
    bench.cache.save_round(&res, (start + interval + 30) as f64).unwrap();
}

/// 构造 3 天(2026-12-03 ~ 2026-12-05) × 3 市场(BTC 5m / BTC 15m / ETH 5m)的确定性样本:
/// - W_STEADY 在 BTC 5m 连续 3 天都盈利上榜
/// - W_BOOMBUST 第 1 天在 BTC 5m 大赚(拿第 1), 第 2 天大亏(区间总盈亏转负) -> 验证 topDaysPnl vs totalRangePnl
/// - W_QUARTER 只在 BTC 15m 盈利 -> 验证 asset:BTC 与单市场隔离
/// - W_ETH 只在 ETH 5m 盈利 -> 验证 all 与 asset:BTC 隔离
/// - OTHER 是每笔交易的挂单对手方(第 2 天大赚且标记为 API 用户) -> 验证 api / role 筛选
fn seeded_topn_board(name: &str) -> Board {
    let mut kit = Kit::new(name);
    // 清掉 Kit::new 默认塞进来的两轮, 完全用本测试精确控制的样本
    kit.bench.cache.delete_rounds(SERIES, &[MIDNIGHT, MIDNIGHT + 300]).unwrap();
    let day1 = MIDNIGHT; // 2026-12-03 00:00 UTC+8
    let day2 = MIDNIGHT + 86_400; // 2026-12-04 00:00 UTC+8
    let day3 = MIDNIGHT + 2 * 86_400; // 2026-12-05 00:00 UTC+8
    kit.bench.clock.set((day3 + 43_200) as f64);

    add_market(&mut kit, BTC_15M, 900);
    add_market(&mut kit, ETH_5M, 300);

    // Day 1 (2026-12-03) BTC 5m:
    // - W_BOOMBUST 主动买 Up 600@0.40 赢 (+$360 扣费) vs OTHER 卖 Up(亏)
    save_trade_round(
        &kit,
        SERIES,
        300,
        day1 + 300,
        Trade { buyer: W_BOOMBUST, outcome: UP, shares: "600", price: "0.4", winner: Some("Up"), second: 30, ..Trade::default() },
    );
    // - W_STEADY 主动买 Up 200@0.50 赢 (+$100 扣费) vs OTHER
    save_trade_round(
        &kit,
        SERIES,
        300,
        day1 + 600,
        Trade { buyer: W_STEADY, outcome: UP, shares: "200", price: "0.5", winner: Some("Up"), second: 40, ..Trade::default() },
    );

    // Day 2 (2026-12-04) BTC 5m:
    // - W_BOOMBUST 主动买 Up 1000@0.60 输 (-$600 扣费), OTHER 挂单卖 Up 大赚 (+$600 + 返佣)
    save_trade_round(
        &kit,
        SERIES,
        300,
        day2 + 300,
        Trade { buyer: W_BOOMBUST, outcome: UP, shares: "1000", price: "0.6", winner: Some("Down"), second: 25, ..Trade::default() },
    );
    // - W_STEADY 主动买 Up 300@0.50 赢 (+$150 扣费)
    save_trade_round(
        &kit,
        SERIES,
        300,
        day2 + 600,
        Trade { buyer: W_STEADY, outcome: UP, shares: "300", price: "0.5", winner: Some("Up"), second: 35, ..Trade::default() },
    );

    // Day 3 (2026-12-05) BTC 5m:
    // - W_STEADY 主动买 Up 400@0.50 赢 (+$200 扣费)
    save_trade_round(
        &kit,
        SERIES,
        300,
        day3 + 300,
        Trade { buyer: W_STEADY, outcome: UP, shares: "400", price: "0.5", winner: Some("Up"), second: 20, ..Trade::default() },
    );

    // Day 1 & Day 3 BTC 15m: W_QUARTER 盈利
    save_trade_round(
        &kit,
        BTC_15M,
        900,
        day1 + 900,
        Trade { buyer: W_QUARTER, outcome: UP, shares: "500", price: "0.5", winner: Some("Up"), second: 60, ..Trade::default() },
    );
    save_trade_round(
        &kit,
        BTC_15M,
        900,
        day3 + 900,
        Trade { buyer: W_QUARTER, outcome: UP, shares: "500", price: "0.5", winner: Some("Up"), second: 60, ..Trade::default() },
    );

    // Day 3 ETH 5m: W_ETH 大赚
    save_trade_round(
        &kit,
        ETH_5M,
        300,
        day3 + 600,
        Trade { buyer: W_ETH, outcome: UP, shares: "900", price: "0.4", winner: Some("Up"), second: 15, ..Trade::default() },
    );

    // 写入名称和 API 用户标记用于验证筛选与富化
    kit.bench
        .cache
        .save_names(&[(W_STEADY.to_string(), "SteadyPro".to_string()), (W_BOOMBUST.to_string(), "BoomBust".to_string())], day3 as f64)
        .unwrap();
    kit.bench.cache.save_flags(&[(W_STEADY, 0), (OTHER, 1)], "import", day3 as f64).unwrap();

    kit.open()
}

#[test]
fn dailytop_multi_day_daily_and_summary_dedup_exact() {
    let board = seeded_topn_board("dailytop-exact");

    // 1. 单市场 BTC 5m, 4 天(含 2026-12-02 无数据空日), 每天取盈利前 2 名
    let r = board.get("/api/dailytop?scope=btc-updown-5m&start=2026-12-02&end=2026-12-05&mode=daily&metric=pnl&top=2");
    assert_eq!(r.status, 200, "{}", r.text());
    let data = r.json();
    assert_eq!(data["meta"]["scope"], json!("btc-updown-5m"));
    assert_eq!(data["meta"]["days"], json!(4));
    assert_eq!(data["meta"]["countedDays"], json!(3));
    assert_eq!(data["meta"]["emptyDays"], json!(["2026-12-02"]));

    // 逐日明细: Day3 只有 W_STEADY 盈利(1条), Day2 有 OTHER & W_STEADY (2条), Day1 有 W_BOOMBUST & W_STEADY (2条) => 共 5 条
    let daily = data["daily"].as_array().unwrap();
    assert_eq!(daily.len(), 5, "daily={daily:?}");
    assert_eq!(daily[0]["date"], json!("2026-12-05"));
    assert_eq!(daily[0]["rank"], json!(1));
    assert_eq!(daily[0]["address"], json!(W_STEADY));
    assert_eq!(daily[0]["name"], json!("SteadyPro"));
    assert_eq!(daily[0]["appearances"], json!(3));

    // 去重高频汇总: W_STEADY 连续 3 天上榜排第 1; W_BOOMBUST 第 1 天上榜但区间总盈亏为负!
    let summary = data["summary"].as_array().unwrap();
    assert_eq!(summary.len(), 3, "summary={summary:?}");
    assert_eq!(summary[0]["address"], json!(W_STEADY));
    assert_eq!(summary[0]["appearances"], json!(3));
    assert_eq!(summary[0]["activeDays"], json!(3));
    assert_eq!(summary[0]["bestRank"], json!(1));
    assert_eq!(summary[0]["apiFlag"], json!(0));
    assert!(summary[0]["totalRangePnl"].as_i64().unwrap() > 0);
    assert_eq!(summary[0]["totalRangePnl"], summary[0]["topDaysPnl"]);
    assert_eq!(summary[0]["nonTopDaysPnl"], json!(0));
    // W_STEADY 一共只有 3 轮盈利: 剔除最赚 3 轮后净利恰好为 0
    assert_eq!(summary[0]["top3RoundsCount"], json!(3));
    assert_eq!(summary[0]["exTop3RoundsPnl"], json!(0));

    let boom = summary.iter().find(|x| x["address"] == W_BOOMBUST).expect("W_BOOMBUST 应出现在去重汇总中");
    assert_eq!(boom["appearances"], json!(1));
    assert_eq!(boom["activeDays"], json!(2));
    assert_eq!(boom["bestRank"], json!(1));
    assert!(boom["topDaysPnl"].as_i64().unwrap() > 0, "上榜日(Day1)盈利应为正");
    assert!(boom["nonTopDaysPnl"].as_i64().unwrap() < 0, "未上榜日(Day2大亏)盈亏应为负: {boom}");
    assert_eq!(
        boom["topDaysPnl"].as_i64().unwrap() + boom["nonTopDaysPnl"].as_i64().unwrap(),
        boom["totalRangePnl"].as_i64().unwrap()
    );
    assert!(boom["totalRangePnl"].as_i64().unwrap() < 0, "包含 Day2 大亏后完整区间总盈亏应为负: {boom}");
    assert!(boom["exTop3RoundsPnl"].as_i64().unwrap() < boom["totalRangePnl"].as_i64().unwrap());

    // 2. 按标的聚合 asset:BTC (合并 BTC 5m + BTC 15m, 不含 ETH 5m)
    let btc = board.get_json("/api/dailytop?scope=asset:BTC&start=2026-12-03&end=2026-12-05&mode=daily&top=5");
    assert_eq!(btc["meta"]["scopeKind"], json!("asset"));
    assert_eq!(btc["meta"]["markets"].as_array().unwrap().len(), 2);
    let btc_addrs: Vec<&str> = btc["summary"].as_array().unwrap().iter().filter_map(|x| x["address"].as_str()).collect();
    assert!(btc_addrs.contains(&W_STEADY));
    assert!(btc_addrs.contains(&W_QUARTER), "asset:BTC 应包含 BTC 15m 赢家 W_QUARTER: {btc_addrs:?}");
    assert!(!btc_addrs.contains(&W_ETH), "asset:BTC 不应包含 ETH 5m 地址 W_ETH: {btc_addrs:?}");

    // 3. 全站聚合 all (应包含 W_ETH)
    let all = board.get_json("/api/dailytop?scope=all&start=2026-12-03&end=2026-12-05&mode=daily&top=5");
    let all_addrs: Vec<&str> = all["summary"].as_array().unwrap().iter().filter_map(|x| x["address"].as_str()).collect();
    assert!(all_addrs.contains(&W_ETH), "scope=all 应包含 ETH 5m 地址 W_ETH: {all_addrs:?}");

    // 4. 区间合并总榜 mode=range (W_STEADY 三天累计盈利最多排 #1, W_BOOMBUST 区间总亏损不入围盈利前 2)
    let range = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=pnl&top=2");
    assert_eq!(range["meta"]["mode"], json!("range"));
    let rsum = range["summary"].as_array().unwrap();
    assert_eq!(rsum[0]["address"], json!(W_STEADY));
    assert!(rsum[0]["nonTopDaysPnl"].is_null(), "mode=range 不存在日榜未上榜口径, nonTopDaysPnl 必须为 null: {}", rsum[0]);
    assert!(!rsum.iter().any(|x| x["address"] == W_BOOMBUST), "区间总亏地址不应进区间盈利榜: {rsum:?}");
    // 区间模式下也返回入围地址的逐日分解行
    assert_eq!(range["daily"].as_array().unwrap().iter().filter(|x| x["address"] == W_STEADY).count(), 3);

    // 5. 亏损前 N (metric=loss): W_BOOMBUST 区间亏得最多
    let loss = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=loss&top=2");
    assert_eq!(loss["summary"][0]["address"], json!(W_BOOMBUST));
    assert!(loss["summary"][0]["totalRangePnl"].as_i64().unwrap() < 0);

    // 6. API 与角色筛选: api=no_api 应排除 OTHER(flag=1); role=maker 只保留挂单为主的 OTHER
    let no_api = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-04&end=2026-12-04&mode=daily&top=5&api=no_api");
    assert!(!no_api["summary"].as_array().unwrap().iter().any(|x| x["address"] == OTHER));
    let only_maker = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-04&end=2026-12-04&mode=daily&top=5&role=maker");
    assert_eq!(only_maker["summary"].as_array().unwrap().len(), 1);
    assert_eq!(only_maker["summary"][0]["address"], json!(OTHER));
    assert!(only_maker["summary"][0]["makerShare"].as_f64().unwrap() > 0.99);

    // 7. ROI / 成交额 + minVolume 筛选
    let vol = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=volume&minVolume=400&onlyProfit=0&top=5");
    assert!(!vol["summary"].as_array().unwrap().is_empty());
    for row in vol["summary"].as_array().unwrap() {
        assert!(row["volume"].as_i64().unwrap() >= 400_000_000);
    }
    let roi = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=roi&onlyProfit=1&top=5");
    assert_eq!(roi["summary"][0]["address"], json!(W_STEADY));
    assert!(roi["summary"][0]["roi"].as_f64().unwrap() > 0.5);

    // 8. 自定义轮数上下限 (minRounds / maxRounds, 含边界)
    let range_all = board.get_json("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=volume&onlyProfit=0&top=10");
    let rounds_vals: Vec<i64> = range_all["summary"].as_array().unwrap().iter().map(|r| r["rounds"].as_i64().unwrap()).collect();
    let max_r = *rounds_vals.iter().max().unwrap();
    let min_r = *rounds_vals.iter().min().unwrap();
    assert!(max_r > min_r, "测试样本应具备不同轮数以验证上下限筛选: {rounds_vals:?}");
    let cap_low = board.get_json(&format!("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=volume&onlyProfit=0&top=10&maxRounds={min_r}"));
    assert_eq!(cap_low["meta"]["maxRounds"], json!(min_r));
    let low_rows = cap_low["summary"].as_array().unwrap();
    assert!(!low_rows.is_empty());
    assert!(low_rows.iter().all(|r| r["rounds"].as_i64().unwrap() <= min_r), "maxRounds 应过滤掉高于上限的地址: {low_rows:?}");
    let band = board.get_json(&format!("/api/dailytop?scope=btc-updown-5m&start=2026-12-03&end=2026-12-05&mode=range&metric=volume&onlyProfit=0&top=10&minRounds={min_r}&maxRounds={min_r}"));
    assert!(band["summary"].as_array().unwrap().iter().all(|r| r["rounds"].as_i64().unwrap() == min_r));
}

#[test]
fn dailytop_validation_and_auth_guards() {
    let board = seeded_topn_board("dailytop-validate");
    // 坏参数都应返回 400
    for bad in [
        "/api/dailytop?start=2026-12-05&end=2026-12-03",
        "/api/dailytop?start=2026-12-03&end=2026-12-05&top=0",
        "/api/dailytop?start=2026-12-03&end=2026-12-05&top=201",
        "/api/dailytop?scope=unknown-market-xyz&days=3",
        "/api/dailytop?scope=asset:ZZZ&days=3",
        "/api/dailytop?mode=bogus&days=3",
        "/api/dailytop?metric=bogus&days=3",
        "/api/dailytop?api=bogus&days=3",
        "/api/dailytop?role=bogus&days=3",
        "/api/dailytop?start=2026-09-01&end=2026-12-05",
        "/api/dailytop?end=2099-01-01&days=1",
        "/api/dailytop?days=1&maxRounds=-1",
        "/api/dailytop?days=1&maxRounds=100001",
        "/api/dailytop?days=1&minRounds=20&maxRounds=10",
    ] {
        let resp = board.get(bad);
        assert_eq!(resp.status, 400, "应拒绝 {bad}, 实际: {} {}", resp.status, resp.text());
    }

    // 设了访问密码时未登录调用 /api/dailytop 返回 401
    let locked = board.serve(Listen { password: Some("secret-pass-123"), ..Listen::default() });
    let unauth = locked.ask("GET", "/api/dailytop?days=1").send();
    assert_eq!(unauth.status, 401, "未登录访问 /api/dailytop 应被拦截");
}

#[test]
fn topn_assets_embedded_and_safe() {
    let assets = Assets::Embedded;
    let index = assets.read("index.html").expect("index.html 存在");
    assert!(index.contains("<script src=\"js/topn.js\"></script>"), "index.html 应引入 js/topn.js");
    for file in ["js/topn.js", "js/watch.js", "js/board.js", "js/all.js", "js/anomalies.js", "js/data.js"] {
        let src = assets.read(file).unwrap_or_else(|e| panic!("读取 {file} 失败: {e}"));
        assert!(!src.contains("innerHTML"), "{file} 不应使用 innerHTML");
        assert!(!src.contains("outerHTML"), "{file} 不应使用 outerHTML");
        assert!(!src.contains("insertAdjacentHTML"), "{file} 不应使用 insertAdjacentHTML");
    }
    let topn: Value = json!({"embedded": assets.read("js/topn.js").unwrap().contains("openTopExtractor")});
    assert_eq!(topn["embedded"], json!(true));
}
