//! 分析用得上的几处: 对手方按交易类型合计输赢; 30 天走势换着看几项(合计、日均、按金额加权的净费率);
//! 盈亏分布的档位(点柱子筛榜单用); 地址的最大回撤; 策略页批量比较的设置(至少成交几次、显示前几组、排序)和
//! "看明细"时只回测那一组的请求 —— 都要和看板认的写法一样。用 node 跑页面的数据层; 机器上没有 node 时跳过。
//! 最后核对页面上几处逐步出结果、只改局部的写法(界面另用无头浏览器实际走过)。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use super::support::day;
use crate::web::http::split_target;
use crate::web::lab::book_request;

const M: i64 = 1_000_000;

/// 对手方按交易类型合计: 自成交不算; 十类按固定的先后, 只列有对手的; 判断不了的(不是十类之一)归到最后的 unknown;
/// 赢几个、输几个按对它的输赢算, 不输不赢的两边都不算。
#[test]
fn peers_add_up_by_kind() {
    let items = json!([
        {"kind": "retail", "usd": 100 * M, "edge": 30 * M, "self": false},
        {"kind": "maker", "usd": 500 * M, "edge": -20 * M, "self": false},
        {"kind": "retail", "usd": 50 * M, "edge": -5 * M, "self": false},
        {"kind": "unknown", "usd": 10 * M, "edge": M, "self": false},
        {"kind": "maker", "usd": 300 * M, "edge": 0, "self": false},
        {"kind": "whale", "usd": 70 * M, "edge": 7 * M, "self": true},
        {"kind": "bogus", "usd": 5 * M, "edge": -M, "self": false}
    ]);
    let Some(found) = run_node(&page("output(PB.calc.peerKinds(input.items));"), &json!({ "items": items })) else {
        return;
    };
    assert_eq!(
        found,
        json!([
            {"kind": "maker", "peers": 2, "usd": 800 * M, "edge": -20 * M, "won": 0, "lost": 1},
            {"kind": "retail", "peers": 2, "usd": 150 * M, "edge": 25 * M, "won": 1, "lost": 1},
            {"kind": "unknown", "peers": 2, "usd": 15 * M, "edge": 0, "won": 1, "lost": 1}
        ])
    );
}

/// 页面打开时读进来的标记: 看板给的 API 用户(api)和查明不是的(human)都认得, 排行榜"只看非 API"刷新以后照样筛得出来;
/// 旧版看板没有 human 这一项: 照旧只认 API 用户, 别的当没查明。
#[test]
fn startup_flags_know_both_answers() {
    let body = r#"
        PB.data.loadFlags({ state: 'ok', known: 3, api: ['0xA1'], human: ['0xB2'] });
        const fresh = [PB.flagOf('0xa1'), PB.flagOf('0xb2'), PB.flagOf('0xc3')];
        PB.flags.clear();
        PB.data.loadFlags({ state: 'off', known: 2, api: ['0xa1'] });
        output({ fresh: fresh, old: [PB.flagOf('0xa1'), PB.flagOf('0xb2')], state: PB.flagInfo.state, known: PB.flagInfo.known });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found, json!({"fresh": [1, 0, null], "old": [1, null], "state": "off", "known": 2}));
}

/// 30 天走势的四项: 每天的值(没数的日子是 null); 金额两项的合计算有数的日子、日均只算结算完的日子;
/// 地址数没有合计, 给日均和最多的那一天; 净费率按金额加权(合计净收 ÷ 合计成交额), 不是每天费率的平均。
#[test]
fn the_trend_metrics_sum_and_average_sensibly() {
    let days = json!([
        {"date": "2026-12-01", "state": "done", "net": 10 * M, "market": 1000 * M, "accounts": 100, "share": 0.01},
        {"date": "2026-12-02", "state": "done", "net": 30 * M, "market": 1000 * M, "accounts": 300, "share": 0.03},
        {"date": "2026-12-03", "state": "error"},
        {"date": "2026-12-04", "state": "partial", "net": 2 * M, "market": 4000 * M, "accounts": 500, "share": 0.0005},
        {"date": "2026-12-05", "state": "pending"}
    ]);
    let body = r#"
        output(PB.calc.TREND_METRICS.map((metric) => [metric, PB.calc.trendSeries(input.days, metric)]));
    "#;
    let Some(found) = run_node(&page(body), &json!({ "days": days })) else {
        return;
    };
    let by: std::collections::HashMap<String, Value> =
        found.as_array().unwrap().iter().map(|pair| (pair[0].as_str().unwrap().to_string(), pair[1].clone())).collect();
    assert_eq!(by.len(), 4);
    let net = &by["net"];
    assert_eq!(net["values"], json!([10 * M, 30 * M, null, 2 * M, null]));
    assert_eq!(net["total"], json!(42 * M));
    assert_eq!(net["average"], json!(20 * M));
    let market = &by["market"];
    assert_eq!(market["total"], json!(6000 * M));
    assert_eq!(market["average"], json!(1000 * M));
    let accounts = &by["accounts"];
    assert_eq!(accounts["values"], json!([100, 300, null, 500, null]));
    assert_eq!(accounts["total"], Value::Null, "地址数加起来没有意义");
    assert_eq!(accounts["average"], json!(200));
    assert_eq!(accounts["peak"], json!({"date": "2026-12-04", "value": 500}));
    let share = &by["share"];
    assert_eq!(share["values"], json!([0.01, 0.03, null, 0.0005, null]));
    // 合计: 42 ÷ 6000 = 0.7%(每天费率的平均会是 1.35%); 结算完的两天: 40 ÷ 2000 = 2%
    assert!((share["total"].as_f64().unwrap() - 0.007).abs() < 1e-12, "{share}");
    assert!((share["average"].as_f64().unwrap() - 0.02).abs() < 1e-12, "{share}");
    // 一天都没有数: 没有合计也没有平均
    let Some(empty) = run_node(&page("output(PB.calc.trendSeries([{ date: '2026-12-01', state: 'pending' }], 'share'));"), &json!({})) else {
        return;
    };
    assert_eq!(empty, json!({"values": [null], "total": null, "average": null, "peak": null}));
}

/// 盈亏分布的八档: 边界和以前画图时一样(亏的一边含边界值, 赚的一边不含), 不赚不亏的不在任何一档;
/// 写进网址的 key 各不相同。
#[test]
fn pnl_buckets_keep_their_edges() {
    let body = r#"
        output({
          slots: input.values.map((usd) => PB.calc.bucketOf(Math.round(usd * 1e6))),
          keys: PB.calc.BUCKETS.map((bucket) => bucket.key),
          labels: PB.calc.BUCKETS.map((bucket) => bucket.label)
        });
    "#;
    let values = json!([-5000, -1000, -999.99, -100, -99.5, -10, -9.99, -0.000001, 0, 0.000001, 9.99, 10, 99.99, 100, 999.99, 1000, 123456]);
    let Some(found) = run_node(&page(body), &json!({ "values": values })) else {
        return;
    };
    assert_eq!(found["slots"], json!([0, 0, 1, 1, 2, 2, 3, 3, -1, 4, 4, 5, 5, 6, 6, 7, 7]));
    assert_eq!(found["keys"], json!(["l1000", "l100", "l10", "l0", "w0", "w10", "w100", "w1000"]));
    assert_eq!(found["labels"][0], json!("亏 1000 以上"));
    assert_eq!(found["labels"][7], json!("赚 1000 以上"));
}

/// 最大回撤: 累计盈亏从之前的最高点(一开始算 0)往下跌得最多的那一段; 有好几段时取跌得最多的;
/// 之后涨回那个高点的, 记下是哪一轮; 一路没跌过的是 0。
#[test]
fn drawdown_finds_the_deepest_fall() {
    let cases = json!([
        // 一路涨: 没有回撤
        {"pnl": [5, 3, 0, 2]},
        // 一开始就亏: 从 0 跌到 −7, 后来涨回 0 以上
        {"pnl": [-4, -3, 2, 6, 1]},
        // 两段: 10 → 4(跌 6), 之后 12 → 1(跌 11, 更深), 没涨回
        {"pnl": [10, -6, 8, -5, -6, 3]},
        // 跌到底之后又创新高, 再小跌: 取前面那段
        {"pnl": [3, -8, 9, 4, -1]}
    ]);
    let body = r#"
        output(input.cases.map((one) => {
          const rounds = one.pnl.map((pnl, index) => ({ start: 1000 + index * 300, pnl: pnl * 1e6 }));
          const down = PB.calc.drawdown(rounds);
          return { amount: down.amount / 1e6, peak: down.peak ? down.peak.start : null, trough: down.trough ? down.trough.start : null,
            peakValue: down.peakValue / 1e6, troughValue: down.troughValue / 1e6, rounds: down.rounds, recovered: down.recovered ? down.recovered.start : null };
        }));
    "#;
    let Some(found) = run_node(&page(body), &json!({ "cases": cases })) else {
        return;
    };
    assert_eq!(
        found,
        json!([
            {"amount": 0, "peak": null, "trough": null, "peakValue": 10, "troughValue": 10, "rounds": 0, "recovered": null},
            {"amount": 7, "peak": null, "trough": 1300, "peakValue": 0, "troughValue": -7, "rounds": 2, "recovered": 1900},
            {"amount": 11, "peak": 1600, "trough": 2200, "peakValue": 12, "troughValue": 1, "rounds": 2, "recovered": null},
            {"amount": 8, "peak": 1000, "trough": 1300, "peakValue": 3, "troughValue": -5, "rounds": 1, "recovered": 1600}
        ])
    );
}

/// 把页面拼出来的请求参数交给看板, 看它认不认、变成了哪些命令选项。
fn board_options(params: &Value) -> Result<Vec<String>, String> {
    let query: Vec<String> = params
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, value)| format!("{key}={}", value.as_str().map_or_else(|| value.to_string(), str::to_string)))
        .collect();
    let target = format!("/api/backtest?{}", query.join("&"));
    let (_, parsed) = split_target(&target);
    match book_request("backtest", &parsed, day(), |hours| Ok((1_000_000 - hours * 3600, 1_000_000))) {
        Ok(Some(request)) => {
            assert_eq!(request.command, "backtest", "{target}");
            Ok(request.options)
        }
        Ok(None) => Err(format!("{target}: 不是回测")),
        Err(fail) => Err(fail.to_string()),
    }
}

/// 批量比较的设置: 只有真的要比较好几组时才交给看板; 写法不对的页面先说(说法和别的格子一样具体);
/// "不限"当作没填; 交上去的看板都认, 变成 --min-entries、--top、--sort。
#[test]
fn grid_settings_go_along_only_with_a_grid() {
    let base = json!({"side": ["favorite"], "from": "60", "to": "5", "min": "0", "max": "1", "stake": "100", "latency": "0.5",
        "lookback": "30", "move": "0.05", "spread": "", "tp": "", "sl": "", "exit": "", "entries": "", "top": "", "sort": "pnl"});
    let with = |changes: Value| {
        let mut form = base.clone();
        for (key, value) in changes.as_object().unwrap() {
            form[key] = value.clone();
        }
        form
    };
    let forms = vec![
        with(json!({"entries": "5", "top": "10", "sort": "roi"})),                     // 0: 单组: 都不发
        with(json!({"from": "60,30", "entries": "5", "top": "10", "sort": "roi"})),    // 1: 两组: 都发
        with(json!({"from": "60,30", "entries": "不限", "top": " 50 ", "sort": "pnl"})), // 2: 不限 = 没填; 按盈亏是默认, 不发
        with(json!({"from": "60,30", "top": "0"})),                                    // 3: 前 0 组: 不对
        with(json!({"from": "60,30", "top": "1000"})),                                 // 4: 超过 999
        with(json!({"from": "60,30", "entries": "2.5"})),                              // 5: 次数要整数
        with(json!({"from": "60,30", "entries": "1234567"})),                          // 6: 看板最多认 6 位
    ];
    let body = r#"
        output(input.forms.map((form) => PB.calc.backtestRequest(form, '2026-12-03', 1)));
    "#;
    let Some(found) = run_node(&page(body), &json!({ "forms": forms })) else {
        return;
    };
    let got = found.as_array().unwrap();
    for key in ["entries", "top", "sort"] {
        assert_eq!(got[0]["params"].get(key), None, "单组回测不带 {key}: {}", got[0]);
    }
    assert_eq!(got[0]["problem"], Value::Null);
    assert_eq!((got[1]["params"]["entries"].as_str(), got[1]["params"]["top"].as_str(), got[1]["params"]["sort"].as_str()), (Some("5"), Some("10"), Some("roi")));
    let options = board_options(&got[1]["params"]).unwrap();
    for flag in ["--min-entries=5", "--top=10", "--sort=roi", "--from=60,30"] {
        assert!(options.iter().any(|option| option == flag), "看板应当收到 {flag}: {options:?}");
    }
    assert_eq!((got[2]["params"].get("entries"), got[2]["params"]["top"].as_str(), got[2]["params"].get("sort")), (None, Some("50"), None), "{}", got[2]);
    assert!(board_options(&got[2]["params"]).unwrap().iter().any(|option| option == "--top=50"));
    assert_eq!(got[3]["problem"], json!("显示前几组的写法不对: 应当是 1 ~ 999 的整数"));
    assert_eq!(got[4]["problem"], json!("显示前几组的写法不对: 应当是 1 ~ 999 的整数"));
    assert_eq!(got[5]["problem"], json!("至少成交几次的写法不对: 应当是一个整数"));
    assert_eq!(got[6]["problem"], json!("至少成交几次的写法不对: 应当是一个整数"));
}

/// 批量比较里点"看明细": 只回测那一组。范围、投入、延迟、价差照批量比较的那次, 规则用这一组的;
/// 追涨 / 抄底才带回看秒数和变动幅度, 不设的止盈止损不带。看板认, 而且只有一组(每个参数一个值)。
#[test]
fn a_grid_row_becomes_a_single_backtest() {
    let base = json!({"date": "2026-12-03", "days": 3, "side": "favorite,momentum", "from": "120,60", "to": "5", "min": "0", "max": "1",
        "lookback": "30,60", "move": "0.05", "stake": "50", "latency": "0.75", "spread": "0.03", "tp": "none,0.9", "entries": "5", "top": "10", "sort": "roi"});
    let strategies = json!([
        {"side": "momentum", "from": 120, "to": 5, "minPrice": 0, "maxPrice": 1, "lookback": 60, "minMove": 0.05, "maxSpread": 0.03,
         "stake": 50, "latencyMs": 750, "takeProfit": 0.9, "stopLoss": null, "exitAt": null, "text": "…"},
        {"side": "favorite", "from": 60, "to": 5, "minPrice": 0.5, "maxPrice": 0.95, "lookback": 30, "minMove": 0.05, "maxSpread": 0.03,
         "stake": 50, "latencyMs": 750, "takeProfit": null, "stopLoss": 0.2, "exitAt": 10, "text": "…"}
    ]);
    let body = r#"
        output(input.strategies.map((strategy) => {
          const params = PB.calc.strategyParams(input.base, strategy);
          return { params: params, combos: PB.calc.backtestCombos(params) };
        }));
    "#;
    let Some(found) = run_node(&page(body), &json!({ "base": base, "strategies": strategies })) else {
        return;
    };
    let got = found.as_array().unwrap();
    assert_eq!(
        got[0]["params"],
        json!({"date": "2026-12-03", "days": 3, "side": "momentum", "from": "120", "to": "5", "min": "0", "max": "1", "stake": "50",
            "latency": "0.75", "spread": "0.03", "lookback": "60", "move": "0.05", "tp": "0.9"})
    );
    assert_eq!(
        got[1]["params"],
        json!({"date": "2026-12-03", "days": 3, "side": "favorite", "from": "60", "to": "5", "min": "0.5", "max": "0.95", "stake": "50",
            "latency": "0.75", "spread": "0.03", "sl": "0.2", "exit": "10"})
    );
    for one in got {
        assert_eq!(one["combos"], json!(1), "{one}");
        let options = board_options(&one["params"]).unwrap_or_else(|fail| panic!("{one}: {fail}"));
        assert!(options.iter().all(|option| !option.contains(',')), "只回测一组: {options:?}");
        assert!(options.iter().any(|option| option == "--stake=50") && options.iter().any(|option| option == "--latency=0.75"), "{options:?}");
    }
}

/// 策略页的统计范围选"近 24H": 各个请求只带小时数, 不带日期; 批量比较里点开一组, 看的还是同一种范围。各轮概况按"现在在哪一轮、
/// 昨天今天的数据"记住 —— 又收盘了一轮就重新要。应有几轮: 近 24 小时的都收盘了, 不用再看每天的进度; 平台上没有的(休市)不算。
#[test]
fn the_strategy_range_can_be_the_last_24_hours() {
    let strategy = embedded("js/strategy.js");
    let cut = |from: &str| -> &str {
        let start = strategy.find(from).unwrap_or_else(|| panic!("strategy.js 里没有 {from}"));
        let rest = &strategy[start..];
        let line = rest.find('\n').unwrap();
        if rest[..line].ends_with('}') || rest[..line].ends_with(';') { &rest[..line] } else { &rest[..rest.find("\n  }\n").unwrap() + 4] }
    };
    let names = ["  var SPANS", "  var RANGE_KEY", "  function savedRange(", "  function saveRange(", "  function endDay(", "  function rolling(", "  function rangeKey(", "  function rangeText("];
    let body = r#"
        const kept = {}, browser = { sessionStorage: { getItem: (key) => kept[key] || null, setItem: (key, value) => { kept[key] = value; } } };
        const host = { dates: PB.dates, today: () => '2026-12-03', meta: {} };
        const open = () => new Function('PB', 'window', input.code + '; var state = savedRange(); return { state: state, save: saveRange, rolling: rolling, key: rangeKey, text: rangeText };')(host, browser);
        const seen = {}, show = (view) => [view.rolling(), view.key(), view.text(view.key())];
        const first = open();
        seen.fresh = show(first);
        Object.assign(first.state, { hours: 24, end: null, days: 1 });
        first.save();
        seen.again = show(open());                          // 刷新、换市场以后还是近 24H
        host.meta.snapshot = true;
        seen.snapshot = show(open());                       // 离线快照里没有近 24H 的数据: 看当天
        host.meta.snapshot = false;
        kept['predict-board.strategy-range'] = JSON.stringify({ end: '2026-12-01', days: 3 });
        seen.older = show(open());                          // 以前的版本存下的(没有 hours)照样认
        kept['predict-board.strategy-range'] = JSON.stringify({ end: null, days: 1, hours: 7 });
        seen.odd = open().rolling();

        const form = { side: ['favorite', 'up'], from: '60', to: '5', min: '0', max: '1', stake: '100', latency: '0.5' };
        const asked = PB.calc.backtestRequest(form, '2026-12-03', 1, 24);
        seen.asked = asked;
        seen.one = PB.calc.strategyParams(asked.params, { side: 'up', from: 60, to: 5, minPrice: 0, maxPrice: 1 });
        seen.combos = [PB.calc.backtestCombos(asked.params), PB.calc.backtestCombos(seen.one)];
        seen.daily = PB.calc.backtestRequest(form, '2026-12-03', 7, 0).params;

        seen.expected = [
          PB.calc.expectedRounds([{ date: '2026-12-03', slots: 96, settled: 90, missing: 4, complete: false }], null),
          PB.calc.expectedRounds([{ date: '2026-12-02', slots: 96, settled: 60, missing: 36, complete: true }, { date: '2026-12-03', slots: 96, settled: 20, missing: 10, complete: false }],
            () => ({ ended: 40 })),
          PB.calc.expectedRounds([{ date: '2026-12-03', slots: 96, settled: 0, missing: 96, complete: true }], null)
        ];

        const calls = [], now = 1796270400;
        let clock = now;
        PB.now = () => clock;
        PB.today = () => '2026-12-03';
        PB.meta = { interval: 300, roundOffset: 0 };
        PB.status = { days: [{ date: '2026-12-02', signature: 'a' }, { date: '2026-12-03', signature: 'b' }] };
        PB.source = { rounds: (end, days, hours) => { calls.push([end, days, hours || 0]); return Promise.resolve({ pending: 0, days: [{ settled: calls.length }] }); } };
        (async () => {
          const get = async () => (await PB.data.rounds('2026-12-03', 1, 24)).days[0].settled;
          seen.rounds = [await get(), await get()];
          clock = now + 299; seen.rounds.push(await get());
          clock = now + 300; seen.rounds.push(await get());  // 又收盘了一轮: 这一段往前挪了
          PB.status.days[1].signature = 'c'; seen.rounds.push(await get());
          PB.status.days[0].signature = 'd'; seen.rounds.push(await get());
          await PB.data.rounds('2026-12-03', 1);             // 看当天的是另一份
          seen.calls = calls;
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"code": names.map(cut).join("\n")})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["fresh"], json!([0, "2026-12-03 7", "截止到 2026-12-03 的近 7 天"]));
    assert_eq!(found["again"], json!([24, "24h", "过去 24 小时"]));
    assert_eq!(found["snapshot"], json!([0, "2026-12-03 1", "2026-12-03 当天"]));
    assert_eq!((found["older"].clone(), found["odd"].clone()), (json!([0, "2026-12-01 3", "截止到 2026-12-01 的近 3 天"]), json!(0)));

    let rules = json!({"side": "favorite,up", "from": "60", "to": "5", "min": "0", "max": "1", "stake": "100", "latency": "0.5"});
    let with = |range: Value| {
        let mut params = rules.clone();
        range.as_object().unwrap().iter().for_each(|(key, value)| params[key] = value.clone());
        params
    };
    assert_eq!(found["asked"], json!({"params": with(json!({"hours": 24})), "problem": null}));
    assert_eq!(found["daily"], with(json!({"date": "2026-12-03", "days": 7})));
    assert_eq!(found["one"], json!({"hours": 24, "side": "up", "from": "60", "to": "5", "min": "0", "max": "1", "stake": "100", "latency": "0.5"}));
    assert_eq!(found["combos"], json!([2, 1]), "小时数不算一组参数");
    for params in [&found["asked"]["params"], &found["one"]] {
        let options = board_options(params).unwrap_or_else(|fail| panic!("{params}: {fail}"));
        assert_eq!(options[..2], ["--since=913600", "--until=1000000"], "{options:?}");
        assert!(!options.iter().any(|option| option.starts_with("--date") || option.starts_with("--days")), "{options:?}");
    }
    assert_eq!(found["expected"], json!([92, 90, 0]));
    assert_eq!(found["rounds"], json!([1, 1, 1, 2, 3, 4]));
    assert_eq!(found["calls"].as_array().unwrap().last(), Some(&json!(["2026-12-03", 1, 0])));
    assert_eq!(found["calls"].as_array().unwrap().len(), 5);
    // 哪几处带上了范围: 各轮概况、联动、定价和盘口、已录的轮次; 没有"赚钱的天"(不分天)
    for line in [
        "      PB.data.rounds(endDay(), state.days, rolling()).then(function (reply) {",
        "      PB.source.correlate(endDay(), state.days, rolling()).then(function (reply) {",
        "          return lab('calibration', rolling() ? { hours: rolling() } : { date: data.end, days: state.days });",
        "          return lab('recorded', rolling() ? { hours: rolling() } : { date: data.end, days: 1 });",
        "        hours ? null : { title: '赚钱的天',",
        "      if (range.hours) { state.end = null; state.days = 1; }",
        // 回测表单第一次画的时候还没放进页面: 直接画(paint 会跳过), 不然换了范围、从别的页面回来, 上一次的结果就没了
        "    paintBox();                  // 这时还没放进页面, paint 会跳过: 直接画(图等放进页面以后再量宽度)",
    ] {
        assert!(strategy.contains(line), "strategy.js 里没有这一句: {line}");
    }
}

/// 页面上几处逐步出结果、只改局部的写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_analysis_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/versus.js",
        &[
            // 多天的一天一天拉: 拉完一天先按拉完的算, 哪一天出了错只记这一天, 重试只拉没拉下来的
            "current.failed[date] = (error && error.message) || String(error);",
            "function replyFor(current, date) { return current.replies[date] || current.earlier[date] || null; }",
            "    pull(current, dates);",
            "if (part === 'all' || part === 'day') paintResult(result, current, range, ctx);",
            "ui.keepFocus(holder, function () { frame.update(merged); });",
            // 类型: 和排行榜同一个判断; 按类型合计、筛选
            "    return row ? range.styleOf(row).verdict.kind : UNKNOWN;",
            "var groups = calc.peerKinds(merged.rows)",
            "      if (state.kind !== 'all' && item.kind !== state.kind) return false;",
        ],
    );
    expect(
        "js/watch.js",
        &[
            "        return { range: range };",
            "          if (entry) cell.parentNode.replaceChild(trendCell(range, entry), cell);",
            "box.addEventListener('change', function () { if (toggleCompare(entry.address)) onCompare(); else box.checked = false; });",
            "      fetchRounds();",
        ],
    );
    expect(
        "js/board.js",
        &[
            "        if (state.band >= 0 && calc.bucketOf(row[R.pnl]) !== state.band) return false;",
            "        if (state.api === 'api' && PB.flagOf(row[0]) !== 1) return false;",
            "    if (distCard && distCard.isConnected) distCard.refresh();",
            "          onClick: function (item) { pickBand(item.band); }",
            "var info = PB.calc.platformDays(reply, range.dates), metric = trendMetric, series = calc.trendSeries(info.days, metric);",
            "    if (state.band >= 0) out.pnl = calc.BUCKETS[state.band].key;",
        ],
    );
    expect("js/address.js", &["    out.drawdown = calc.drawdown(rounds);", "      kpis.push(drawdownKpi(prof.drawdown, when));"]);
    expect(
        "js/strategy.js",
        &[
            "      if (shown.loading) box.appendChild(timerNote(shown.startedAt));",
            "params: PB.calc.strategyParams(owner.params, row.strategy) };",
            "      gridSettings.classList.toggle('hidden', !(count > 1));",
            "    csv.addEventListener('click', function () { exportGrid(owner); });",
        ],
    );
    expect("js/ui.js", &["  ui.keepFocus = function (holder, paint) {", "  ui.kindTag = function (range, row) {"]);
    expect("js/charts.js", &["'data-keep': item.keep || null"]);
    assert!(embedded("app.css").contains(".grid-detail {"), "app.css 里没有 .grid-detail");
}

/// 对手方页"同步下单地址"点表头排序: 换一列先从大到小(时差先从小到大, 不分早晚), 再点倒过来; 点回"首 / 末笔同步"就是服务端排好的
/// 先后(默认), 再点正好反过来; 一样大的照默认的先后, 没有时差的两种排法都在最后。
#[test]
fn synced_addresses_sort_by_any_column() {
    let body = r#"
        const calc = PB.calc, M = 1000000;
        const row = (address, overlap, sameRate, avgGap, pnl) => ({ address, overlap, sameRate, avgGap, peerPnl: pnl * M });
        const rows = [row('a', 117, 0.98, 0.3, 1254), row('b', 119, 0.97, -3.1, 1199), row('c', 117, 0.99, 2.7, 5725), row('d', 114, 0.93, -7.9, -736), row('e', 110, 0.99, null, 0)];
        const order = (sort) => calc.sortCohorts(rows, sort).map((r) => r.address).join('');
        const both = (key) => [order({ key, dir: 'desc' }), order({ key, dir: 'asc' })];
        let sort = { key: 'close15s', dir: 'desc' };
        const clicks = ['peerPnl', 'peerPnl', 'peerPnl', 'avgGap', 'avgGap', 'overlap', 'sameRate', 'close15s', 'close15s'].map((key) => {
          sort = calc.nextCohortSort(sort, key);
          return sort.key + ':' + sort.dir + ' ' + order(sort);
        });
        output({ pnl: both('peerPnl'), overlap: both('overlap'), same: both('sameRate'), gap: both('avgGap'), sync: both('close15s'), none: order(null), clicks, kept: rows.map((r) => r.address).join('') });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["pnl"], json!(["cabed", "debac"]), "对方重合盈亏: 赚得最多的在前 / 亏得最多的在前");
    assert_eq!(found["overlap"], json!(["bacde", "edacb"]), "a 和 c 都是 117 轮: 照默认的先后");
    assert_eq!(found["same"], json!(["ceabd", "dbace"]));
    assert_eq!(found["gap"], json!(["dbcae", "acbde"]), "不分早晚, 没有时差的 e 总在最后");
    assert_eq!((&found["sync"], &found["none"]), (&json!(["abcde", "edcba"]), &json!("abcde")));
    assert_eq!(
        found["clicks"],
        json!([
            "peerPnl:desc cabed",
            "peerPnl:asc debac",
            "peerPnl:desc cabed",
            "avgGap:asc acbde",
            "avgGap:desc dbcae",
            "overlap:desc bacde",
            "sameRate:desc ceabd",
            "close15s:desc abcde",
            "close15s:asc edcba"
        ])
    );
    assert_eq!(found["kept"], json!("abcde"), "原来的数组不动");

    let versus = embedded("js/versus.js");
    for line in [
        "  var cohortSort = { key: 'close15s', dir: 'desc' };",
        // 手机上正在排的那一列挪到地址旁边(和排行榜一样)
        "        if (narrow) shown.splice(1, 0, shown.splice(columns.map(function (c) { return c.key; }).indexOf(cohortSort.key), 1)[0]);",
        "          columns: shown, rows: calc.sortCohorts(rows, cohortSort), sort: cohortSort,",
        "          onSort: function (picked) { cohortSort = calc.nextCohortSort(cohortSort, picked); drawTable(); },",
        "        if (left) table.scrollLeft = left;",
        "        if (box.isConnected && redraw) ui.keepFocus(box, redraw);",
    ] {
        assert!(versus.contains(line), "versus.js 里没有这一句: {line}");
    }
    for key in ["overlap", "sameRate", "close15s", "avgGap", "peerPnl"] {
        let head = format!("        {{ key: '{key}', title: '");
        let line = versus.lines().find(|line| line.starts_with(&head)).unwrap_or_else(|| panic!("versus.js 里没有 {key} 这一列"));
        assert!(line.contains(", sort: true,"), "{key} 这一列点不了表头: {line}");
    }
}

/// 观察列表和地址页上的名次: 赚了的看盈利榜上第几(从赚得最多的数起), 亏了的看亏损榜上第几(从亏得最多的数起)。
/// 盈亏一样多的, 和排行榜一样保持原来的先后, 所以和"亏损榜"(按盈亏从低到高、稳定排序)上的名次一个不差;
/// 地址大小写不论; 这几天没有这个地址是 null。
#[test]
fn standing_counts_from_both_ends() {
    let body = r#"
        PB.meta = { timezone: 'UTC', fields: ['address', 'pnl'], roundFields: ['start'] };
        PB.R = { address: 0, pnl: 1 }; PB.D = { start: 0 };
        PB.status = { days: [] };
        const pnls = [50, 10, 10, 0, -3, -3, -3, -40];
        const rows = ['a1', 'b2', 'c3', 'd4', 'e5', 'f6', 'a7', 'b8'].map((pair, i) => ['0x' + pair.repeat(20), pnls[i] * 1000000]);
        PB.source = { day: (date) => Promise.resolve({ date, signature: 'v1', first: 1796083200, slots: 288, interval: 300, missing: [], settled: 0,
          utcOffset: 0, rows: JSON.parse(JSON.stringify(rows)), rounds: [] }) };
        (async () => {
          const range = await PB.data.range('2026-12-03', 1);
          const lossBoard = range.rows.slice().sort((a, b) => a[1] - b[1]).map((row) => row[0]);
          const brief = (s) => s && [s.rank, s.lossRank, s.total, s.pnl / 1000000];
          output({
            standings: rows.map((row) => brief(range.standing(row[0]))),
            sameAsLossBoard: rows.every((row) => range.standing(row[0]).lossRank === lossBoard.indexOf(row[0]) + 1),
            upper: brief(range.standing(rows[7][0].toUpperCase())),
            missing: range.standing('0x' + 'c9'.repeat(20))
          });
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    // [从高到低第几, 从低到高第几(亏损榜), 一共几个, 盈亏]
    assert_eq!(
        found["standings"],
        json!([[1, 8, 8, 50], [2, 6, 8, 10], [3, 7, 8, 10], [4, 5, 8, 0], [5, 2, 8, -3], [6, 3, 8, -3], [7, 4, 8, -3], [8, 1, 8, -40]])
    );
    assert_eq!(found["sameAsLossBoard"], json!(true));
    assert_eq!(found["upper"], json!([8, 1, 8, -40]));
    assert_eq!(found["missing"], Value::Null);
}
