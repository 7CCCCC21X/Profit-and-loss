//! 平局提醒: /api/ties 给出看板管的各个市场最近几天判了平局的轮次, 每天结算了几轮、平了几轮, 和最近结算的那一轮。
//! 全是造的数据(两个 5 分钟的市场: BTC 和 ETH)。

use std::sync::Arc;

use serde_json::json;

use crate::cache::Cache;
use crate::cli::Common;
use crate::rounds::{fetch_round, RoundResult, State};
use crate::web::app::MarketParts;
use crate::web::engine::Engine;
use crate::web::lab::Lab;

use super::site::*;

const ETH: &str = "eth-updown-5m";

/// 像真的拉取那样算出一轮(只有一笔成交), 存进 `series` 这个市场(不碰别的市场同一时刻的那一轮)。
fn settle_in(cache: &Cache, series: &str, start: i64, winner: &'static str) {
    let trade = Trade { winner: Some(winner), ..Trade::default() };
    let api = FakeApi::new().round(start, round_events(start, &trade));
    let mut result = fetch_round(&api, SERIES, start, &rate(), None, 300).unwrap();
    result.series = series.into();
    cache.save_round(&result, (start + 400) as f64).unwrap();
}

/// 看板管两个市场: BTC 5 分钟(第一个)和 ETH 5 分钟。
///
/// BTC: 昨天(12 月 2 日)最后一轮平局; 今天 00:00 Up、00:05 Down(Kit 自带的)、00:10 和 00:15 连着两轮平局,
/// 00:20 没有成交(记成 missing, 不算结算了的)。ETH: 今天 00:10 Up, 00:15 平局(和 BTC 同一时刻收盘)。
fn two_markets(name: &str) -> Board {
    let mut kit = Kit::new(name);
    let common = Common {
        series: Some(ETH.into()),
        cache_dir: Some(kit.bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), ETH, shanghai(), 300, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common, false, kit.lines.log())),
        rebate_rate: rate(),
    });
    let cache = &kit.bench.cache;
    settle_in(cache, SERIES, MIDNIGHT - 300, "tie");
    settle_in(cache, SERIES, MIDNIGHT + 600, "tie");
    settle_in(cache, SERIES, MIDNIGHT + 900, "tie");
    cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 1200, State::Missing), (MIDNIGHT + 1600) as f64).unwrap();
    settle_in(cache, ETH, MIDNIGHT + 600, "Up");
    settle_in(cache, ETH, MIDNIGHT + 900, "tie");
    kit.open()
}

#[test]
fn ties_of_every_market_by_day() {
    let board = two_markets("ties-by-day");
    let data = board.get_json("/api/ties");
    assert_eq!(data["today"], "2026-12-03");
    assert_eq!(data["dates"], json!(["2026-12-02", "2026-12-03"]));
    assert_eq!(data["dayFields"], json!(["settled", "ties"]));
    assert_eq!(data["tieFields"], json!(["start", "startPrice", "endPrice"]));
    assert_eq!(data["now"], json!((MIDNIGHT + 12 * 3600) as f64));
    let markets = data["markets"].as_array().unwrap();
    assert_eq!(markets.len(), 2);
    // 价格是这一轮的市场信息里写的(造的数据里每一轮都一样)
    let btc = &markets[0];
    assert_eq!(pick(btc, &["series", "label", "group", "interval"]), json!([SERIES, "BTC 5 分钟", "crypto", 300]));
    assert_eq!(btc["latest"], json!(MIDNIGHT + 900), "没有成交的那一轮不算结算了");
    assert_eq!(btc["days"], json!([[1, 1], [4, 2]]));
    assert_eq!(
        btc["ties"],
        json!([[MIDNIGHT - 300, 100000.5, 100100.5], [MIDNIGHT + 600, 100000.5, 100100.5], [MIDNIGHT + 900, 100000.5, 100100.5]])
    );
    let eth = &markets[1];
    assert_eq!(pick(eth, &["series", "label", "group", "latest", "days"]), json!([ETH, "ETH 5 分钟", "crypto", MIDNIGHT + 900, [[0, 0], [2, 1]]]));
    assert_eq!(eth["ties"], json!([[MIDNIGHT + 900, 100000.5, 100100.5]]));

    // 只看今天; 页面带着 series(看的不是第一个市场时每个请求都带)也一样给全部市场的
    let today = board.get_json(&format!("/api/ties?days=1&series={ETH}"));
    assert_eq!(today["dates"], json!(["2026-12-03"]));
    assert_eq!(today["markets"][0]["days"], json!([[4, 2]]));
    assert_eq!(today["markets"][0]["ties"].as_array().unwrap().len(), 2);
    assert_eq!(today["markets"][1]["ties"], json!([[MIDNIGHT + 900, 100000.5, 100100.5]]));

    // 天数不对说清楚
    for wrong in ["0", "31", "abc", "-1"] {
        let fail = board.ask("GET", &format!("/api/ties?days={wrong}")).expect(400);
        assert_eq!(fail["error"], "days 应当是 1 ~ 30 天", "days={wrong}");
    }
    let month = board.get_json("/api/ties?days=30");
    assert_eq!(month["dates"].as_array().unwrap().len(), 30);
    assert_eq!(month["dates"][29], "2026-12-03");
    assert_eq!(month["markets"][0]["days"][28], json!([1, 1]));
}

#[test]
fn ties_reply_is_reused_briefly_then_refreshed() {
    let board = two_markets("ties-fresh");
    let before = board.get_json("/api/ties");
    assert_eq!(before["markets"][1]["days"][1], json!([2, 1]));
    // 新结算了一轮平局: 两秒内问还是刚才那份(每个开着的页面都在定时问, 不用每次都重算)
    settle_in(&board.bench.cache, ETH, MIDNIGHT + 1500, "tie");
    assert_eq!(board.get_json("/api/ties")["markets"][1]["days"][1], json!([2, 1]));
    board.app.ties.forget();
    let after = board.get_json("/api/ties");
    assert_eq!(after["markets"][1]["days"][1], json!([3, 2]));
    assert_eq!(after["markets"][1]["latest"], json!(MIDNIGHT + 1500));
    // 换了天数的不拿上一份
    assert_eq!(board.get_json("/api/ties?days=1")["dates"], json!(["2026-12-03"]));
}

/// "全部市场"(/api/overall)每个市场涨 / 跌 / 平局各几轮: 只数结算了的(没有成交的那一轮不算), 几天的加在一起,
/// 没有成交的日子是 0; 平局的轮数和平局记录里的一样。
#[test]
fn every_market_counts_ups_downs_and_ties() {
    let board = two_markets("ties-overall");
    let counts = |end: &str, days: usize| {
        let data = board.get_json(&format!("/api/overall?end={end}&days={days}"));
        each(&data["markets"], |market| pick(market, &["series", "up", "down", "tie", "settled"]))
    };
    assert_eq!(counts("2026-12-03", 1), json!([[SERIES, 1, 1, 2, 4], [ETH, 1, 0, 1, 2]]));
    assert_eq!(counts("2026-12-02", 1), json!([[SERIES, 0, 0, 1, 1], [ETH, 0, 0, 0, 0]]));
    assert_eq!(counts("2026-12-03", 7), json!([[SERIES, 1, 1, 3, 5], [ETH, 1, 0, 1, 2]]));
    let log = board.get_json("/api/ties?days=7");
    let logged = each(&log["markets"], |market| {
        let days = market["days"].as_array().unwrap();
        let sum = |at: usize| days.iter().map(|day| day[at].as_i64().unwrap()).sum::<i64>();
        json!([market["series"], sum(1), sum(0)])
    });
    assert_eq!(logged, json!([[SERIES, 3, 5], [ETH, 1, 2]]), "和平局记录里的平局、结算了几轮对得上");
    // 又结算了一轮: 当天的数跟着变
    settle_in(&board.bench.cache, ETH, MIDNIGHT + 1500, "Down");
    assert_eq!(counts("2026-12-03", 1)[1], json!([ETH, 1, 1, 1, 3]));
}

/// 一个市场一轮都没结算过: latest 是 null, 每天都是 0。
#[test]
fn ties_of_an_empty_market() {
    let kit = Kit::new("ties-empty");
    kit.bench.cache.delete_rounds(SERIES, &[MIDNIGHT, MIDNIGHT + 300]).unwrap();
    let board = kit.open();
    let data = board.get_json("/api/ties");
    assert_eq!(pick(&data["markets"][0], &["latest", "days", "ties"]), json!([null, [[0, 0], [0, 0]], []]));
}
