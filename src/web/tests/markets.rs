//! 一个看板同时管几个市场(比如 BTC 5 分钟、BTC 15 分钟、ETH 5 分钟): 每个市场的数据各是各的, 接口按 series 参数分;
//! 不给 series 的是第一个市场(以前的页面、链接照旧); 看板没管的市场说清楚。全是造的数据。

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::ApiError;
use crate::cli::{parse_web, Common};
use crate::client::{Api, Query};
use crate::error::Error;
use crate::rounds::fetch_round;
use crate::web::app::{market_asset, market_label, market_symbol, market_tag, MarketParts, OverallSpan, OVERALL_FIELDS, OVERALL_MARKET_FIELDS};
use crate::web::engine::Engine;
use crate::web::lab::Lab;
use crate::web::run::{discover_updown_series, make_app, market_list, markets_at_start, Options, DEFAULT_MARKETS};
use crate::web::{SharedApi, MAX_ADDRESSES};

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
    // 15 分钟的市场这一天只结算了一轮(第一个市场有两轮); 这一轮唯一的一笔在开盘前 2 分钟成交(早早挂着的单被吃了)
    let early = Trade { second: -120, ..Trade::default() };
    let mut result = settle_events_every(&bench.cache, MIDNIGHT + 900, round_events(MIDNIGHT + 900, &early), 900);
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
    // 预挂的那些市场: 一天一轮的写"日涨跌", 别的标的写中文(分组给页面的下拉框用)
    assert_eq!(market_label("btc-updown-1d", 86400), "BTC 日涨跌");
    assert_eq!(market_label("eth-updown-1h", 3600), "ETH 1 小时");
    assert_eq!(market_label("xau-updown-15m", 900), "黄金 15 分钟");
    assert_eq!(market_label("nvda-updown-15m", 900), "英伟达 15 分钟");
    assert_eq!(market_label("skhynix-updown-15m", 900), "SK海力士 15 分钟");
    assert_eq!(market_asset("qqq-updown-15m"), ("纳指ETF".to_string(), "us"));
    assert_eq!(market_asset("cl-updown-15m"), ("原油".to_string(), "commodity"));
    assert_eq!(market_asset("zhipu-updown-15m"), ("智谱".to_string(), "asia"));
    assert_eq!(market_asset("bnb-updown-5m"), ("BNB".to_string(), "crypto"));
    assert_eq!(market_asset("sol-updown-1h"), ("SOL".to_string(), "other"));
    assert_eq!(market_tag("btc-updown-1d", 86400), "BTC-1d");
    assert_eq!(market_tag("xau-updown-15m", 900), "XAU-15m");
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
    let many: Vec<String> = (0..41).map(|index| format!("m{index}")).collect();
    assert!(refused(&many.join(",")).contains("最多写 40 个市场"));

    // 默认: Predict 上能开盘前预挂的全部 29 个市场(huice 的预挂卡片), BTC 5 分钟、BTC 15 分钟、ETH 5 分钟排在前面
    let defaults = DEFAULT_MARKETS.join(",");
    assert_eq!(DEFAULT_MARKETS.len(), 29);
    assert_eq!(DEFAULT_MARKETS[..3], ["btc-updown-5m", "btc-updown-15m", "eth-updown-5m"]);
    assert_eq!(market_list(&defaults).unwrap().len(), 29, "没有重复的");
    for wanted in ["bnb-updown-5m", "btc-updown-1h", "btc-updown-1d", "xau-updown-15m", "unitree-updown-15m", "spy-updown-15m"] {
        assert!(DEFAULT_MARKETS.contains(&wanted), "{wanted}");
    }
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
    assert_eq!(meta["market"], json!({"series": SERIES, "label": "BTC 5 分钟", "symbol": "BTC", "interval": 300, "name": "BTC", "group": "crypto"}));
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

/// 出毛病的接口: 问什么都报 `status` 这个错(0 是连不上); 没给状态码的一直不回, 等测试放行以后才照常回答。
struct Broken {
    api: FakeApi,
    status: Option<u16>,
    open: Mutex<bool>,
    opened: Condvar,
}

impl Broken {
    fn new(status: Option<u16>) -> Arc<Broken> {
        Arc::new(Broken { api: FakeApi { rebate_bps: 2000, ..FakeApi::new() }, status, open: Mutex::new(false), opened: Condvar::new() })
    }

    /// 接口恢复了。
    fn recover(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

impl Api for Broken {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        if let Some(status) = self.status {
            // 和真的接口客户端一样的写法
            let message = if status == 0 { "网络请求失败: boom".to_string() } else { format!("HTTP {status}: boom") };
            return Err(ApiError { status, message, reset: None });
        }
        drop(self.opened.wait_while(self.open.lock().unwrap(), |open| !*open).unwrap());
        if path == "/series" {
            return Ok(json!({"data": [{"slug": SERIES}, {"slug": "doge-updown-5m"}, {"slug": "world-cup"}]}));
        }
        self.api.get(path, query)
    }
}

const DAY: f64 = 86400.0;

/// 两天前存过 BTC 5 分钟(返佣 25%)和 BTC 15 分钟(返佣 10%)的设置, ETH 5 分钟从来没存过。
fn saved_two_days_ago(name: &str) -> (Bench, Options) {
    let bench = Bench::new(name);
    let then = bench.clock.get() - 2.0 * DAY;
    bench.cache.save_series_info(SERIES, 300, 0, 2500, then).unwrap();
    bench.cache.save_series_info(QUARTER, 900, 0, 1000, then).unwrap();
    let options = Options {
        series: format!("{SERIES},{QUARTER},eth-updown-5m"),
        cache_dir: bench.dir.0.clone(),
        watchlist: bench.dir.0.join("w.json"),
        ..Options::default()
    };
    (bench, options)
}

/// 重启时正好赶上接口出错(服务器报错、Key 被拒绝、连不上), 存着的设置又过期了: 看板照样起来, 几个市场都用上次存的,
/// 运行窗口里说一声。第一个市场以前不会用旧的, 整个看板就起不来。旧设置不会被当成刚问到的: 下次启动还会去问, 问到了用新的。
#[test]
fn the_board_starts_on_saved_settings_when_the_api_is_down() {
    for (status, reason) in [(500, "HTTP 500"), (401, "HTTP 401"), (0, "网络请求失败")] {
        let (bench, options) = saved_two_days_ago(&format!("markets-down-{status}"));
        let lines = Lines::default();
        let app = make_app(&options, bench.cache.clone(), Some(Broken::new(Some(status))), bench.clock.clock(), lines.log()).unwrap();
        let started: Vec<(&str, i64, String)> =
            app.markets.iter().map(|market| (market.series(), market.engine.interval, market.rebate_rate.to_string())).collect();
        assert_eq!(started, [(SERIES, 300, "0.25".to_string()), (QUARTER, 900, "0.1".to_string())], "{status}");
        let said = lines.joined();
        assert!(said.contains("[注意] 2 个市场的设置") && said.contains("先用上次存的") && said.contains(reason), "{said}");
        assert!(said.contains("[注意] 市场 eth-updown-5m 的设置读不出来"), "{said}");
        let kept = bench.cache.get_series_info(SERIES).unwrap().unwrap();
        assert_eq!(kept, (300, 0, 2500, (bench.clock.get() - 2.0 * DAY) as i64), "{status}: 旧设置没有被当成刚问到的");

        // 只有一个市场时写它的名字
        let alone = Lines::default();
        let one = Options { series: SERIES.into(), ..options.clone() };
        make_app(&one, bench.cache.clone(), Some(Broken::new(Some(status))), bench.clock.clock(), alone.log()).unwrap();
        assert!(alone.joined().contains(&format!("[注意] 市场 {SERIES} 的设置")), "{}", alone.joined());

        // 接口好了再重启: 用新问到的, 不再说"上次存的"
        let fine = Lines::default();
        let api: SharedApi = Arc::new(FakeApi { rebate_bps: 2000, ..FakeApi::new() });
        let app = make_app(&one, bench.cache.clone(), Some(api), bench.clock.clock(), fine.log()).unwrap();
        assert_eq!(app.primary().rebate_rate.to_string(), "0.2");
        assert!(!fine.joined().contains("上次存的"), "{}", fine.joined());
        // 一天之内存过的不用再问: 接口坏着也不耽误, 也没什么可说的
        let again = Lines::default();
        make_app(&one, bench.cache.clone(), Some(Broken::new(Some(status))), bench.clock.clock(), again.log()).unwrap();
        assert!(!again.joined().contains("上次存的"), "{}", again.joined());
    }
}

/// 接口接了请求却一直不回: 到时间就用上次存的先起来, 不会一直等着; 后台照样问着, 接口缓过来以后存下新的, 下次启动用。
#[test]
fn a_silent_api_only_delays_the_start_a_little() {
    let (bench, options) = saved_two_days_ago("markets-silent");
    let listed = market_list(&options.series).unwrap();
    let (api, lines) = (Broken::new(None), Lines::default());
    let shared: SharedApi = api.clone();
    let asked = Instant::now();
    let found = markets_at_start(&listed, &bench.cache, Some(&shared), &bench.clock.clock(), &lines.log(), 0.3).unwrap();
    assert!((0.3..5.0).contains(&asked.elapsed().as_secs_f64()), "{:?}", asked.elapsed());
    assert_eq!(found, [(SERIES.to_string(), (300, 0, 2500)), (QUARTER.to_string(), (900, 0, 1000))]);
    let said = lines.joined();
    assert!(said.contains("[注意] 2 个市场的设置") && said.contains("没等到, 接口可能连不上") && said.contains("先用上次存的"), "{said}");
    assert!(said.contains("[注意] 市场 eth-updown-5m 的设置 0 秒内没问到(接口可能连不上)"), "{said}");
    // 自动发现市场也一样: 到时间就只用写着的那些
    let mut markets = listed.clone();
    discover_updown_series(&shared, &mut markets, &lines.log(), 0.2);
    assert_eq!(markets, listed);
    assert!(lines.joined().contains("这次只显示 --series 里写的"), "{}", lines.joined());

    api.recover();
    wait_until("后台问到以后存下新的设置", || bench.cache.get_series_info(SERIES).unwrap().unwrap().2 == 2000);
    discover_updown_series(&shared, &mut markets, &lines.log(), 5.0);
    assert_eq!(markets[listed.len()..], ["doge-updown-5m".to_string()]);
}

/// 从来没存过第一个市场的设置(头一回启动): 没有东西可看, 照旧等接口的回答, 慢一点也等; 接口报错就把原因报出去。
#[test]
fn a_first_start_still_waits_for_the_first_market() {
    let bench = Bench::new("markets-first-start");
    let listed = [SERIES.to_string(), "eth-updown-5m".to_string()];
    let start = |api: SharedApi| markets_at_start(&listed, &bench.cache, Some(&api), &bench.clock.clock(), &Lines::default().log(), 0.1);
    assert!(matches!(start(Broken::new(Some(500))), Err(Error::Api(err)) if err.status == 500));
    let missing = start(Broken::new(Some(404)));
    assert!(matches!(&missing, Err(Error::Usage(message)) if message.contains("找不到市场系列")), "{missing:?}");

    let slow = Broken::new(None);
    let opener = {
        let slow = slow.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400)); // 比 0.1 秒的等待久得多
            slow.recover();
        })
    };
    assert_eq!(start(slow).unwrap(), [(SERIES.to_string(), (300, 0, 2000))]);
    opener.join().unwrap();
}

/// 汇总页(全部市场合起来): 每个地址一行, 等于各个市场当天的排行榜按地址加起来 —— 总盈亏、成交额、轮数、胜负、手续费、返佣、
/// 笔数, 最后一格是它在每个市场各是多少(玩过哪几个市场); 总盈亏多的在前。每个市场的概况(结算了几轮、多少地址、成交额)。
/// 给了 address 只回这一个地址和它排第几; 写错的地址、天数不对的不收。
#[test]
fn the_overall_board_adds_every_market_up_by_address() {
    let board = markets_board("markets-overall");
    let overall = board.get_json("/api/overall?end=2026-12-03&days=1");
    assert_eq!(overall["fields"], json!(OVERALL_FIELDS));
    assert_eq!(overall["marketFields"], json!(OVERALL_MARKET_FIELDS));
    assert_eq!((overall["dates"].clone(), overall["pending"].clone()), (json!(["2026-12-03"]), json!(0)));
    assert_eq!(
        each(&overall["markets"], |item| pick(item, &["series", "label", "group", "settled", "total", "pending"])),
        json!([[SERIES, "BTC 5 分钟", "crypto", 2, 288, 0], [QUARTER, "BTC 15 分钟", "crypto", 1, 96, 0]])
    );
    // 照两个市场各自的排行榜算一遍
    let volume = |row: &Value, at: &dyn Fn(&str) -> usize| ["buy_a", "sell_a", "buy_b", "sell_b"].iter().map(|name| row[at(name)].as_i64().unwrap()).sum::<i64>();
    // 投入(算 ROI 用): 买入花掉的钱; 卖出的份额比买入多的(先铸造再卖), 多卖的那部分按 1 USDT 一份也算
    let invested = |row: &Value, at: &dyn Fn(&str) -> usize| {
        let cell = |name: &str| row[at(name)].as_i64().unwrap();
        cell("buy_a") + cell("buy_b") + (cell("sell_shares_a") - cell("buy_shares_a")).max(cell("sell_shares_b") - cell("buy_shares_b")).max(0)
    };
    // 小写地址 -> (总盈亏, 成交额, 轮数, [(第几个市场, 盈亏, 最后交易秒)], 投入, 买入额, 最后交易秒)
    type Sums = (i64, i64, i64, Vec<(usize, i64, i64)>, i64, i64, i64);
    let mut expected: std::collections::BTreeMap<String, Sums> = std::collections::BTreeMap::new();
    for (index, series) in [SERIES, QUARTER].iter().enumerate() {
        let day = board.get_json(&format!("/api/day?date=2026-12-03&series={series}"));
        let fields: Vec<String> = day["fields"].as_array().unwrap().iter().map(|name| name.as_str().unwrap().to_string()).collect();
        let at = |name: &str| fields.iter().position(|field| field == name).unwrap();
        for row in day["rows"].as_array().unwrap() {
            let key = row[0].as_str().unwrap().to_lowercase();
            let pnl = row[at("pnl")].as_i64().unwrap();
            let last = row[at("last")].as_i64().unwrap();
            let entry = expected.entry(key).or_default();
            entry.0 += pnl;
            entry.1 += volume(row, &at);
            entry.2 += row[at("rounds")].as_i64().unwrap();
            entry.3.push((index, pnl, last));
            entry.4 += invested(row, &at);
            entry.5 += row[at("buy_a")].as_i64().unwrap() + row[at("buy_b")].as_i64().unwrap();
            entry.6 = entry.6.max(last);
        }
    }
    let rows = overall["rows"].as_array().unwrap();
    assert_eq!(overall["count"], json!(expected.len()));
    assert_eq!(rows.len(), expected.len());
    assert!(rows.iter().any(|row| row[9].as_array().unwrap().len() == 2), "有两个市场都玩过的地址");
    for row in rows {
        let (pnl, volume, rounds, markets, put, _, last) = &expected[&row[0].as_str().unwrap().to_lowercase()];
        assert_eq!((row[1].as_i64().unwrap(), row[2].as_i64().unwrap(), row[3].as_i64().unwrap()), (*pnl, *volume, *rounds), "{row}");
        let mut own: Vec<(usize, i64, i64)> =
            row[9].as_array().unwrap().iter().map(|item| (item[0].as_u64().unwrap() as usize, item[1].as_i64().unwrap(), item[10].as_i64().unwrap())).collect();
        own.sort_unstable();
        assert_eq!(&own, markets, "{row}");
        let sum: i64 = row[9].as_array().unwrap().iter().map(|item| item[1].as_i64().unwrap()).sum();
        assert_eq!(sum, *pnl, "各市场加起来就是总盈亏");
        // 投入在下标 10, 最后交易时间在下标 11; 各市场最后交易时间取最大就是它
        assert_eq!(row[10].as_i64().unwrap(), *put, "{row}");
        assert_eq!(row[9].as_array().unwrap().iter().map(|item| item[9].as_i64().unwrap()).sum::<i64>(), *put, "{row}");
        assert_eq!(row[11].as_i64().unwrap(), *last, "{row}");
        assert!(*last > 0, "每个有成交的地址都记录了精确的最后交易时间");
    }
    assert!(expected.values().any(|sums| sums.4 > sums.5), "有卖出的份额比买入多的地址: 投入里算了铸造的本金");
    assert!(expected.values().any(|sums| sums.4 == sums.5 && sums.5 > 0), "也有只买入的地址: 投入就是买入额");
    assert_eq!(overall["markets"][0]["invested"], json!(rows.iter().flat_map(|row| row[9].as_array().unwrap().iter()).filter(|item| item[0] == 0).map(|item| item[9].as_i64().unwrap()).sum::<i64>()));
    let pnls: Vec<i64> = rows.iter().map(|row| row[1].as_i64().unwrap()).collect();
    assert!(pnls.windows(2).all(|pair| pair[0] >= pair[1]), "总盈亏多的在前: {pnls:?}");
    // 每个市场: 多少个地址、合计的成交额
    let first_market = &overall["markets"][0];
    assert_eq!(first_market["addresses"], json!(rows.iter().filter(|row| row[9].as_array().unwrap().iter().any(|item| item[0] == 0)).count()));
    // 市场成交额(每笔成交只算吃单一侧) = 各轮的成交额加起来; 其中开盘前成交的 = 各轮开盘前那一段加起来。
    // volume 还是各地址的成交额加起来(一笔成交买卖两边各算一次), 以前的意思不变
    for (index, series) in [SERIES, QUARTER].iter().enumerate() {
        let day = board.get_json(&format!("/api/day?date=2026-12-03&series={series}"));
        let fields: Vec<&str> = day["roundFields"].as_array().unwrap().iter().map(|name| name.as_str().unwrap()).collect();
        let column = |wanted: &str| fields.iter().position(|name| *name == wanted).unwrap();
        let (volume_at, flow_at, win_at) = (column("volume"), column("flow"), column("win"));
        let rounds = day["rounds"].as_array().unwrap();
        let market: i64 = rounds.iter().map(|round| round[volume_at].as_i64().unwrap()).sum();
        let pre: i64 = rounds.iter().map(|round| round[flow_at][0].as_i64().unwrap()).sum();
        assert_eq!(pick(&overall["markets"][index], &["market", "pre", "preRounds", "preBase"]), json!([market, pre, rounds.len(), market]), "{series}");
        assert_eq!(overall["markets"][index]["volume"], json!(2 * market), "{series}: 测试里每笔成交两边一样多");
        // 涨 / 跌 / 平局各几轮 = 各轮的结果数出来的, 三个加起来就是已结算的轮数
        let count = |side: i64| rounds.iter().filter(|round| round[win_at] == side).count();
        assert_eq!(pick(&overall["markets"][index], &["up", "down", "tie"]), json!([count(0), count(1), count(2)]), "{series}");
        assert_eq!(count(0) + count(1) + count(2), rounds.len(), "{series}");
    }
    // 第一个市场的两轮都在开盘以后成交; 15 分钟的那一轮唯一的一笔在开盘前(50 USDT)
    assert_eq!(each(&overall["markets"], |item| pick(item, &["market", "pre"])), json!([[usd("100"), 0], [usd("50"), usd("50")]]));
    // 几天合起来: 各天的加在一起(别的日子没有数据)
    let span = board.get_json("/api/overall?end=2026-12-04&days=3");
    assert_eq!(each(&span["markets"], |item| pick(item, &["market", "pre", "preRounds"])), json!([[usd("100"), 0, 2], [usd("50"), usd("50"), 1]]));

    // 只要一个地址: 一行, 排第几
    let mine = board.get_json(&format!("/api/overall?end=2026-12-03&days=1&address={}", ME.to_uppercase().replace("0X", "0x")));
    let place = rows.iter().position(|row| row[0].as_str().unwrap().eq_ignore_ascii_case(ME)).unwrap();
    assert_eq!(mine["rows"].as_array().unwrap().len(), 1);
    assert_eq!(mine["rows"][0], rows[place]);
    assert_eq!((mine["rank"].clone(), mine["count"].clone()), (json!(place + 1), json!(rows.len())));
    // 按成交额排第几: 照成交额(一样的按总盈亏、再按地址)排一遍
    let mut by_volume: Vec<&Value> = rows.iter().collect();
    by_volume.sort_by(|a, b| {
        (b[2].as_i64(), b[1].as_i64()).cmp(&(a[2].as_i64(), a[1].as_i64())).then(a[0].as_str().unwrap().cmp(b[0].as_str().unwrap()))
    });
    let volume_place = by_volume.iter().position(|row| row[0].as_str().unwrap().eq_ignore_ascii_case(ME)).unwrap();
    assert_eq!(mine["volumeRank"], json!(volume_place + 1));
    let nobody = board.get_json(&format!("/api/overall?end=2026-12-03&days=1&address=0x{}", "9".repeat(40)));
    assert_eq!((nobody["rows"].clone(), nobody["rank"].clone(), nobody["volumeRank"].clone()), (json!([]), Value::Null, Value::Null));
    // 几天合起来: 别的日子没有数据, 合计照旧
    let three = board.get_json("/api/overall?end=2026-12-04&days=3");
    assert_eq!(three["dates"], json!(["2026-12-02", "2026-12-03", "2026-12-04"]));
    assert_eq!(three["rows"], overall["rows"]);
    assert_eq!((three.get("daily"), mine.get("daily").map(|daily| daily.as_array().unwrap().len())), (None, Some(1)), "只有要一个地址时才有每一天的");
    // 只要一个地址: 每一天一行(没有成交的日子是 0), 那天的合计和各个市场的(成交额大的在前)
    let daily = board.get_json(&format!("/api/overall?end=2026-12-04&days=3&address={ME}"));
    assert_eq!(daily["dailyFields"], json!(["date", "pnl", "volume", "rounds", "wins", "losses", "fees", "rebates", "fills", "markets", "invested"]));
    let days = daily["daily"].as_array().unwrap();
    assert_eq!(days.iter().map(|day| day[0].clone()).collect::<Vec<_>>(), [json!("2026-12-02"), json!("2026-12-03"), json!("2026-12-04")]);
    assert_eq!((days[0][2].clone(), days[0][9].clone(), days[2][9].clone()), (json!(0), json!([]), json!([])));
    let row = &rows[place];
    assert_eq!(days[1].as_array().unwrap()[1..9], row.as_array().unwrap()[1..9], "那一天的合计就是这几天的合计(别的日子没成交)");
    let mut by_volume = row[9].as_array().unwrap().clone();
    by_volume.sort_by(|a, b| b[2].as_i64().cmp(&a[2].as_i64()).then(a[0].as_u64().cmp(&b[0].as_u64())));
    assert_eq!(days[1][9], json!(by_volume), "那天的各个市场, 成交额大的在前");
    assert_eq!((days[0][10].clone(), days[1][10].clone()), (json!(0), row[10].clone()), "每一天的投入");
    // 不收的
    assert!(board.ask("GET", "/api/overall?end=2026-12-03&days=0").expect(400)["error"].as_str().unwrap().contains("days"));
    assert!(board.ask("GET", "/api/overall?end=2026-12-03&days=31").expect(400)["error"].as_str().unwrap().contains("days"));
    assert!(board.ask("GET", "/api/overall?end=2026-12-03&days=1&address=0x12").expect(400)["error"].as_str().unwrap().contains("不是合法的地址"));
    assert!(board.ask("GET", "/api/overall?days=1").expect(400)["error"].is_string());
}

/// 给某个市场结算一轮只有一笔成交的。
fn settle_in(board: &Board, series: &str, interval: i64, start: i64, trade: &Trade) {
    let api = FakeApi::new().round(start, round_events(start, trade));
    let mut result = fetch_round(&api, SERIES, start, &rate(), None, interval).unwrap();
    result.series = series.into();
    board.bench.cache.save_round(&result, (start + interval + 60) as f64).unwrap();
}

/// 一次问几个地址(观察列表的"全站盈亏"那一列): 每一行和整份里的一模一样, 总盈亏多的在前; 没有成交的、重复的不多出行来,
/// 也不带排第几和每一天的。整天的、近 24 小时的都行, 算没算过那一份都一样。
#[test]
fn a_few_addresses_can_ask_for_their_overall_rows() {
    let board = markets_board("markets-overall-some");
    let noon = MIDNIGHT + 12 * 3600;
    settle_in(&board, SERIES, 300, noon - 20 * 3600, &Trade { buyer: OTHER, ..Trade::default() });
    let nobody = format!("0x{}", "9".repeat(40));
    for span in ["end=2026-12-03&days=1", "end=2026-12-04&days=3", "hours=24"] {
        // 先问几个(这一段还没算过), 再要整份
        let listed = [&nobody, OTHER, &format!("0x{}", ME[2..].to_uppercase()), ME].join(",");
        let some = board.get_json(&format!("/api/overall?{span}&address={listed}"));
        let all = board.get_json(&format!("/api/overall?{span}"));
        let wanted: Vec<&Value> = all["rows"].as_array().unwrap().iter()
            .filter(|row| [ME, OTHER].iter().any(|address| row[0].as_str().unwrap().eq_ignore_ascii_case(address))).collect();
        assert_eq!((wanted.len(), some["rows"].clone()), (2, json!(wanted)), "{span}");
        for name in ["markets", "fields", "marketFields", "count", "pending", "hours", "end", "days", "dates"] {
            assert_eq!(some.get(name), all.get(name), "{span}: {name}");
        }
        assert_eq!(["rank", "volumeRank", "daily", "dailyFields"].map(|name| some.get(name)), [None; 4], "{span}");
        assert_eq!(board.get_json(&format!("/api/overall?{span}&address={listed}")), some, "{span}: 算过以后再问");
        assert_eq!(board.get_json(&format!("/api/overall?{span}&address={nobody},0x{}", "8".repeat(40)))["rows"], json!([]), "{span}");
        // 只剩一个(重复的算一个)就是原来只要一个地址的回答
        let one = board.get_json(&format!("/api/overall?{span}&address={ME}"));
        assert_eq!((one.get("rank").is_some(), board.get_json(&format!("/api/overall?{span}&address={ME},{ME}"))), (true, one), "{span}");
    }
    let many = |count: usize| (0..count).map(|index| format!("0x{index:040x}")).collect::<Vec<_>>().join(",");
    assert_eq!(board.get_json(&format!("/api/overall?hours=24&address={}", many(MAX_ADDRESSES)))["rows"], json!([]));
    for (listed, why) in [(many(MAX_ADDRESSES + 1), "一次最多 60 个地址"), (format!("{ME},0x12"), "不是合法的地址"), (",".to_string(), "地址应当是 0x 开头")] {
        let refused = board.ask("GET", &format!("/api/overall?hours=24&address={listed}")).expect(400);
        assert!(refused["error"].as_str().unwrap().contains(why), "{refused}");
    }
}

/// 滚动近 24 小时的汇总(地址页选"近 24H"时的"各市场盈亏"): 每个市场那一份就是它自己的近 24 小时榜, 所以点市场名换过去看到的是同一批数 ——
/// 碰到的两个自然日都算, 更早的不算; 几个市场合起来排名。窗口往前挪了、又结算了一轮, 都马上跟上。
#[test]
fn the_overall_board_can_cover_the_last_24_hours() {
    let board = markets_board("markets-overall-recent");
    let (noon, day) = (MIDNIGHT + 12 * 3600, 24 * 3600);
    let lost = || Trade { buyer: OTHER, winner: Some("Down"), ..Trade::default() };
    // 5 分钟: 今天的两轮以外, 昨天 18 点那一轮在窗口里, 昨天 11 点那一轮太早
    settle_in(&board, SERIES, 300, noon - 18 * 3600, &lost());
    settle_in(&board, SERIES, 300, noon - 25 * 3600, &Trade::default());
    // 15 分钟: 正好 24 小时前开始的那一轮是窗口里的第一轮, 再早一轮就不算
    settle_in(&board, QUARTER, 900, noon - day, &Trade { winner: Some("tie"), ..Trade::default() });
    settle_in(&board, QUARTER, 900, noon - day - 900, &Trade::default());

    // 一行成交合起来的九格(和 OVERALL_MARKET_FIELDS 里除了市场和最后交易的一样), 照这个市场自己的近 24 小时榜算
    let own_rows = |series: &str| -> Value {
        let recent = board.get_json(&format!("/api/recent?hours=24&series={series}"));
        let fields: Vec<&str> = recent["fields"].as_array().unwrap().iter().map(|name| name.as_str().unwrap()).collect();
        let rows = recent["rows"].as_array().unwrap().iter().map(|row| {
            let cell = |name: &str| row[fields.iter().position(|field| *field == name).unwrap()].as_i64().unwrap();
            let volume = cell("buy_a") + cell("sell_a") + cell("buy_b") + cell("sell_b");
            let minted = (cell("sell_shares_a") - cell("buy_shares_a")).max(cell("sell_shares_b") - cell("buy_shares_b")).max(0);
            let cells = json!([
                cell("pnl"), volume, cell("rounds"), cell("wins"), cell("losses"), cell("fees"), cell("rebates"), cell("fills"),
                cell("buy_a") + cell("buy_b") + minted, cell("last"),
            ]);
            (row[0].as_str().unwrap().to_lowercase(), cells)
        });
        json!({"settled": recent["settled"], "slots": recent["slots"], "first": recent["first"], "rows": rows.collect::<serde_json::Map<_, _>>()})
    };
    let check = |first: [i64; 2], settled: [i64; 2]| -> Value {
        let all = board.get_json("/api/overall?hours=24");
        assert_eq!((all["hours"].clone(), all["pending"].clone()), (json!(24), json!(0)));
        assert_eq!([all.get("end"), all.get("days"), all.get("dates"), all.get("daily")], [None; 4], "不分天");
        assert_eq!((&all["fields"], &all["marketFields"]), (&json!(OVERALL_FIELDS), &json!(OVERALL_MARKET_FIELDS)));
        let rows = all["rows"].as_array().unwrap();
        for (index, series) in [SERIES, QUARTER].iter().enumerate() {
            let own = own_rows(series);
            assert_eq!((own["first"].clone(), own["settled"].clone()), (json!(first[index]), json!(settled[index])), "{series}");
            assert_eq!(pick(&all["markets"][index], &["series", "settled", "total", "ended", "pending"]), json!([series, own["settled"], own["slots"], own["slots"], 0]));
            let mine: serde_json::Map<String, Value> = rows
                .iter()
                .flat_map(|row| row[9].as_array().unwrap().iter().map(move |item| (row[0].as_str().unwrap().to_lowercase(), item)))
                .filter(|(_, item)| item[0] == json!(index))
                .map(|(address, item)| (address, Value::from(item.as_array().unwrap()[1..].to_vec())))
                .collect();
            assert_eq!(Value::from(mine), own["rows"], "{series}: 和它自己的近 24 小时榜一样");
        }
        for (place, row) in rows.iter().enumerate() {
            let parts = row[9].as_array().unwrap();
            for (at, cell) in [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6), (7, 7), (8, 8), (10, 9)] {
                assert_eq!(row[at].as_i64().unwrap(), parts.iter().map(|item| item[cell].as_i64().unwrap()).sum::<i64>(), "{row}");
            }
            let one = board.get_json(&format!("/api/overall?hours=24&address={}", row[0].as_str().unwrap()));
            assert_eq!(one["rows"], json!([row]));
            assert_eq!((one["rank"].clone(), one["count"].clone(), one.get("daily")), (json!(place + 1), json!(rows.len()), None));
        }
        all
    };
    let all = check([noon - day, noon - day], [3, 2]);
    assert_eq!(each(&all["markets"], |item| pick(item, &["up", "down", "tie"])), json!([[1, 2, 0], [1, 0, 1]]));
    let nobody = board.get_json(&format!("/api/overall?hours=24&address=0x{}", "9".repeat(40)));
    assert_eq!((nobody["rows"].clone(), nobody["rank"].clone(), nobody["volumeRank"].clone()), (json!([]), Value::Null, Value::Null));
    // 看整天的还是看整天的: 今天的两轮和一轮
    let today = board.get_json("/api/overall?end=2026-12-03&days=1");
    assert_eq!((today.get("hours"), each(&today["markets"], |item| item["settled"].clone())), (None, json!([2, 1])));

    // 又结算了一轮: 中午开始的, 收盘以后才进窗口; 窗口里最早的那一轮(15 分钟市场的)同时出去
    settle_in(&board, SERIES, 300, noon, &Trade::default());
    check([noon - day, noon - day], [3, 2]);
    board.bench.clock.advance(300.0);
    check([noon + 300 - day, noon - day], [4, 2]);
    board.bench.clock.advance(600.0);
    check([noon + 900 - day, noon + 900 - day], [4, 1]);
    // 昨天 18 点那一轮满 24 小时了: 出去
    board.bench.clock.advance(6.0 * 3600.0);
    check([noon + 900 + 6 * 3600 - day, noon + 900 + 6 * 3600 - day], [3, 1]);

    // 全体地址的那一份算过的直接拿; 窗口挪了一格, 就算没有新结算的也重新算
    let packed = || board.app.overall_gzip(&OverallSpan::Recent(24), 60.0).unwrap();
    let first = packed();
    assert!(Arc::ptr_eq(&first, &packed()));
    board.bench.clock.advance(300.0);
    assert!(!Arc::ptr_eq(&first, &packed()));

    for hours in ["0", "49", "-1", "x"] {
        let refused = board.ask("GET", &format!("/api/overall?hours={hours}&end=2026-12-03&days=1")).expect(400);
        assert_eq!(refused["error"], "hours 应当是 1 ~ 48 小时");
    }
    assert!(board.ask("GET", "/api/overall?hours=24&address=0x12").expect(400)["error"].as_str().unwrap().contains("不是合法的地址"));
}
