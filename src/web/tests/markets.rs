//! 一个看板同时管几个市场(比如 BTC 5 分钟、BTC 15 分钟、ETH 5 分钟): 每个市场的数据各是各的, 接口按 series 参数分;
//! 不给 series 的是第一个市场(以前的页面、链接照旧); 看板没管的市场说清楚。全是造的数据。

use std::sync::Arc;

use serde_json::{json, Value};

use crate::cli::{parse_web, Common};
use crate::error::Error;
use crate::web::app::{market_label, market_symbol, market_tag, MarketParts};
use crate::web::engine::Engine;
use crate::web::lab::Lab;
use crate::web::run::{make_app, market_list, Options, DEFAULT_MARKETS};

use super::site::*;

const QUARTER: &str = "btc-updown-15m";

/// 再加一个市场(每轮 900 秒的 BTC 15 分钟), 和第一个市场用同一份缓存。
fn add_quarter(kit: &mut Kit) {
    let bench = &kit.bench;
    let common = Common {
        series: Some(QUARTER.into()),
        cache_dir: Some(bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(bench.cache.clone(), QUARTER, shanghai(), 900, 0, bench.clock.clock())),
        lab: Arc::new(Lab::new(common, false, kit.lines.log())),
        rebate_rate: rate(),
    });
    // 15 分钟的市场这一天只结算了一轮(第一个市场有两轮)
    let mut result = settle_events_every(&bench.cache, MIDNIGHT + 900, round_events(MIDNIGHT + 900, &Trade::default()), 900);
    bench.cache.delete_rounds(SERIES, &[MIDNIGHT + 900]).unwrap(); // 上面那一轮是按第一个市场存的: 挪到 15 分钟的市场
    result.series = QUARTER.into();
    bench.cache.save_round(&result, (MIDNIGHT + 1900) as f64).unwrap();
}

fn markets_board(name: &str) -> Board {
    let mut kit = Kit::new(name);
    add_quarter(&mut kit);
    kit.open()
}

#[test]
fn market_names_say_coin_and_round_length() {
    assert_eq!(market_label("btc-updown-5m", 300), "BTC 5 分钟");
    assert_eq!(market_label("btc-updown-15m", 900), "BTC 15 分钟");
    assert_eq!(market_label("eth-updown-5m", 300), "ETH 5 分钟");
    assert_eq!(market_label("sol-updown-1h", 3600), "SOL 1 小时");
    assert_eq!(market_label("btc-updown-45s", 45), "BTC 45 秒");
    assert_eq!(market_symbol("eth-updown-5m"), "ETH");
    assert_eq!(market_symbol("x"), "x"); // 看不出币种的用整个系列名
    assert_eq!(market_symbol("averyverylongname-updown"), "averyverylongname-updown");
    assert_eq!(
        [market_tag("btc-updown-5m", 300), market_tag("btc-updown-15m", 900), market_tag("eth-updown-5m", 300), market_tag("sol-updown-1h", 3600), market_tag("x", 45)],
        ["BTC-5m", "BTC-15m", "ETH-5m", "SOL-1h", "x-45s"]
    );
}

/// --series: 逗号或空格隔开写几个, 去掉重复的, 第一个是页面默认看的; 写错的、太多的不让启动。
/// predict web 不写 --series 时管默认的三个市场, 也可以用环境变量 PREDICT_SERIES; --series 写了就照它。
#[test]
fn the_market_list_comes_from_series_or_the_defaults() {
    assert_eq!(market_list(" btc-updown-5m, eth-updown-5m  btc-updown-5m ").unwrap(), ["btc-updown-5m", "eth-updown-5m"]);
    assert_eq!(market_list("btc-updown-15m").unwrap(), ["btc-updown-15m"]);
    let refused = |text: &str| match market_list(text) {
        Err(Error::Usage(message)) => message,
        other => panic!("{text:?} 应当不让启动: {other:?}"),
    };
    assert!(refused(" , ").contains("至少要写一个系列"));
    assert!(refused("BTC-UPDOWN-5M").contains("不像系列名"));
    assert!(refused("btc-updown-5m;eth").contains("不像系列名"));
    assert!(refused("-x").contains("不像系列名"));
    assert!(refused("a,b,c,d,e,f,g").contains("最多写 6 个市场"));

    let defaults = DEFAULT_MARKETS.join(",");
    assert_eq!(defaults, "btc-updown-5m,btc-updown-15m,eth-updown-5m");
    assert_eq!(parse_web(&[], &[]).unwrap().series, defaults);
    assert_eq!(parse_web(&[], &[("PREDICT_SERIES", " eth-updown-5m ")]).unwrap().series, "eth-updown-5m");
    assert_eq!(parse_web(&[], &[("PREDICT_SERIES", "  ")]).unwrap().series, defaults);
    assert_eq!(parse_web(&["--series", "btc-updown-15m"], &[("PREDICT_SERIES", "eth-updown-5m")]).unwrap().series, "btc-updown-15m");
    // 别的命令照旧只看一个系列, 默认 BTC 5 分钟
    assert_eq!(crate::cli::parse_rank(&[]).unwrap().series, "btc-updown-5m");
}

/// 每个市场的榜单、状态、每天的合计各是各的: 给 series 拿那个市场的, 不给拿第一个的(以前的页面、链接照旧)。
#[test]
fn each_market_answers_with_its_own_data() {
    let board = markets_board("markets-data");
    let meta = board.get_json("/api/meta");
    assert_eq!(pick(&meta, &["series", "interval"]), json!([SERIES, 300]));
    assert_eq!(meta["market"], json!({"series": SERIES, "label": "BTC 5 分钟", "symbol": "BTC", "interval": 300}));
    assert_eq!(each(&meta["markets"], |item| pick(item, &["series", "label", "interval"])), json!([[SERIES, "BTC 5 分钟", 300], [QUARTER, "BTC 15 分钟", 900]]));
    assert_eq!(meta.get("seriesMissing"), None);
    let quarter = board.get_json(&format!("/api/meta?series={QUARTER}"));
    assert_eq!(pick(&quarter, &["series", "interval"]), json!([QUARTER, 900]));
    assert_eq!(quarter["market"]["label"], "BTC 15 分钟");
    assert_eq!(quarter["markets"], meta["markets"]);

    let day = board.get_json("/api/day?date=2026-12-03");
    let quarter_day = board.get_json(&format!("/api/day?date=2026-12-03&series={QUARTER}"));
    assert_eq!((day["settled"].as_i64(), quarter_day["settled"].as_i64()), (Some(2), Some(1)));
    assert_ne!(day["signature"], quarter_day["signature"]);
    let status = board.get_json(&format!("/api/status?series={QUARTER}"));
    assert_eq!(each(&status["days"], |info| pick(info, &["date", "settled", "total"])), json!([["2026-12-03", 1, 96]]));
    let first = board.get_json("/api/status");
    assert_eq!(each(&first["days"], |info| pick(info, &["date", "settled", "total"])), json!([["2026-12-03", 2, 288]]));
    let found = board.get_json(&format!("/api/address?date=2026-12-03&address={ME}&series={QUARTER}"));
    assert_eq!(each(&found["addresses"][ME.to_lowercase()], |row| row[0].clone()), json!([MIDNIGHT + 900]));
    assert_eq!(board.get_json(&format!("/api/round?start={}&series={QUARTER}", MIDNIGHT + 900))["result"], "Up");
    let totals = board.get_json(&format!("/api/totals?end=2026-12-03&days=1&series={QUARTER}"));
    assert_eq!(totals["days"][0]["date"], "2026-12-03");
    assert_ne!(totals, board.get_json("/api/totals?end=2026-12-03&days=1"));
    // 和市场无关的(观察列表、备注名、昵称)不看 series
    assert_eq!(board.get_json(&format!("/api/names?series={QUARTER}")), board.get_json("/api/names"));
}

/// 看板没管的市场: 页面启动时要的 meta 不算错(给第一个市场的, 说一声没有); 别的接口回 400, 说清楚是哪个市场 ——
/// 看不出是系列名的不照抄回去。
#[test]
fn a_market_the_board_does_not_manage_is_named() {
    let board = markets_board("markets-unknown");
    let meta = board.get_json("/api/meta?series=eth-updown-5m");
    assert_eq!(pick(&meta, &["series", "seriesMissing"]), json!([SERIES, true]));
    let refused = board.ask("GET", "/api/day?date=2026-12-03&series=eth-updown-5m").expect(400);
    assert_eq!(refused["error"], "看板没有管这个市场: eth-updown-5m");
    let odd = board.ask("GET", "/api/status?series=%3Cb%3Ex%3C%2Fb%3E").expect(400);
    assert_eq!(odd["error"], "看板没有管这个市场");
    // 拉取也按市场: 离线的看板说没法拉; 没管的市场先说没有这个市场
    let offline = board.post(&format!("/api/sync?series={QUARTER}"), &json!({"date": "2026-12-03"})).expect(400);
    assert!(offline["error"].as_str().unwrap().contains("无法拉取数据"), "{offline}");
    let missing = board.post("/api/sync?series=eth-updown-5m", &json!({"date": "2026-12-03"})).expect(400);
    assert_eq!(missing["error"], "看板没有管这个市场: eth-updown-5m");
}

/// 离线快照只带一个市场: 页面上不给换; 管着几个市场时文件名都写上是哪个(只管一个时照旧, 见 snapshot 的测试)。
#[test]
fn a_snapshot_carries_one_market() {
    let board = markets_board("markets-snapshot");
    let reply = board.get(&format!("/api/snapshot?end=2026-12-03&series={QUARTER}"));
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("Content-Disposition"), Some("attachment; filename=\"predict-board-BTC-15m-2026-12-03.html\""));
    let first = board.get("/api/snapshot?end=2026-12-03");
    assert_eq!(first.header("Content-Disposition"), Some("attachment; filename=\"predict-board-BTC-5m-2026-12-03.html\""));
    let page = board.app.snapshot(&board.app.markets[1], &[day()], 20, false).unwrap();
    let start = page.find("id=\"snapshot-data\">").unwrap() + "id=\"snapshot-data\">".len();
    let data: Value = serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()]).unwrap();
    assert_eq!(pick(&data["meta"], &["series", "interval", "snapshot"]), json!([QUARTER, 900, true]));
    assert_eq!(each(&data["meta"]["markets"], |item| item["series"].clone()), json!([QUARTER]));
    assert_eq!(each(&data["status"]["days"], |info| pick(info, &["settled", "total"])), json!([[1, 96]]));
}

/// 启动时: 别的市场的设置(一轮多长)读不出来就先不管它, 在运行窗口里说一声, 看板照样起来; 读得出来的各自起来,
/// 运行窗口里的话前面写上是哪个市场的。只有第一个市场录订单簿。
#[test]
fn markets_without_settings_are_skipped_at_start() {
    let bench = Bench::new("markets-start");
    bench.cache.save_series_info(SERIES, 300, 0, 0, bench.clock.get()).unwrap();
    let lines = Lines::default();
    let options = Options {
        series: format!("{SERIES},eth-updown-5m"),
        offline: true,
        cache_dir: bench.dir.0.clone(),
        watchlist: bench.dir.0.join("w.json"),
        ..Options::default()
    };
    let app = make_app(&options, bench.cache.clone(), None, bench.clock.clock(), lines.log()).unwrap();
    assert_eq!(app.markets.len(), 1);
    assert!(lines.joined().contains("[注意] 市场 eth-updown-5m 的设置读不出来"), "{}", lines.joined());

    bench.cache.save_series_info("eth-updown-5m", 300, 0, 0, bench.clock.get()).unwrap();
    let app = make_app(&Options { record: true, ..options }, bench.cache.clone(), None, bench.clock.clock(), lines.log()).unwrap();
    let names: Vec<(&str, &str)> = app.markets.iter().map(|market| (market.series(), market.label.as_str())).collect();
    assert_eq!(names, [(SERIES, "BTC 5 分钟"), ("eth-updown-5m", "ETH 5 分钟")]);
    assert!(app.markets.iter().all(|market| !market.lab.record)); // 离线时谁都不录
    assert_eq!(app.market("eth-updown-5m").unwrap().engine.interval, 300);
    assert_eq!(app.market("").unwrap().series(), SERIES);
}
