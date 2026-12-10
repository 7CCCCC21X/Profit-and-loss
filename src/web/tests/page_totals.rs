//! 页面上的"平台净收手续费": 页面自己加的一天(快照里用)和看板算的一样、走势图上每一天怎么算、取数时记住算完了的、
//! 没算完的和出错的再要、快照里只有带进来的那几天。用 node 跑页面的数据层; 机器上没有 node 时跳过。
//! 画图那几行直接改页面元素, 在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use super::support::*;
use crate::rounds::{RoundResult, State};
use crate::web::HOUR_FIELDS;

/// 有几个地址、几轮的一天(12 月 3 日): 这一天的榜单数据, 和看板给它算的合计。
fn sample_day() -> (Value, Value) {
    let bench = Bench::new("page-totals");
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    settle(&bench.cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), ..Trade::default() });
    // 这一笔在开盘前 45 秒成交(早早挂着的单被吃了)
    settle(&bench.cache, MIDNIGHT + 600, &Trade { buyer: ME2, outcome: DOWN, price: "0.4", shares: "37", second: -45, ..Trade::default() });
    settle(&bench.cache, MIDNIGHT + 900, &Trade { buyer: OTHER2, price: "0.93", shares: "1234.5", ..Trade::default() });
    bench.cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 1200, State::Missing), (MIDNIGHT + 2000) as f64).unwrap(); // 这一轮没开出来
    let engine = bench.engine();
    let totals = engine.day_totals(day(), true).unwrap().unwrap().json(day());
    (engine.day_data(day()).unwrap(), totals)
}

/// 快照里没有看板可问, 页面用这一天的榜单自己加: 加出来要和看板算的一模一样(连每个钟点的数)。
#[test]
fn the_page_adds_up_a_day_like_the_board() {
    let (raw, totals) = sample_day();
    assert!(totals["fees"].as_i64().unwrap() > 0 && totals["accounts"] == 4 && totals["missing"] == 1, "{totals}");
    // 开盘前成交的: 只有开盘前 45 秒那一笔(37 份 @0.4), 四轮都有每一段的成交额
    assert_eq!(json!([totals["pre"], totals["preRounds"]]), json!([usd("14.8"), 4]));
    assert_eq!(totals["hours"].as_array().unwrap().len(), 24);
    let body = r#"
        PB.R = {}; PB.D = {};
        input.day.fields.forEach((name, index) => { PB.R[name] = index; });
        input.day.roundFields.forEach((name, index) => { PB.D[name] = index; });
        output(PB.calc.dayTotals(input.day));
    "#;
    let Some(found) = run_node(&page(body), &json!({"day": raw})) else {
        return;
    };
    assert_eq!(found, totals);
}

/// 排行榜"市场成交额"卡片下面一行写其中开盘前成交的: 所选日子各轮开盘前那一段加起来; 没有每一段成交额的轮次不算,
/// 占多少也只按有的那几轮算(都有的时候就是占市场成交额的多少)。
#[test]
fn the_board_summary_counts_pre_open_volume() {
    let body = r#"
        PB.D = { win: 0, volume: 1, flow: 2 };
        const rounds = [[0, 100, [10, 50, 40]], [1, 200, [0, 100, 100]], [0, 300, null], [2, 400, []]];
        const sum = PB.calc.summary([], rounds), none = PB.calc.summary([], []);
        output({ sum: [sum.pre, sum.preRounds, sum.preShare, sum.roundVolume, sum.up, sum.down, sum.tie], none: [none.pre, none.preRounds, none.preShare],
                 each: rounds.map(PB.calc.preOf) });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["sum"], json!([10, 2, 10.0 / 300.0, 1000, 2, 1, 1]));
    assert_eq!(found["none"], json!([0, 0, null]));
    assert_eq!(found["each"], json!([10, 0, null, null]));
}

/// 走势图的"成交额": 每天的市场成交额里开盘前成交的(看板给了才有; 旧版没给的日子不写), 叠在柱子底下;
/// 合计里写其中盘前多少、占多少(只算有开盘前成交额的日子)。别的几项不叠。
#[test]
fn the_trend_shows_pre_open_volume() {
    let body = r#"
        const day = (date, volume, maker, pre) => Object.assign(
          { date, slots: 288, settled: 288, missing: 0, complete: true, accounts: 7, pnl: -1000000, fees: 3000000, rebates: 400000, volume, maker },
          pre == null ? {} : { pre, preRounds: 288 });
        const reply = { end: '2026-12-04', pending: 1, days: [
          day('2026-12-01', 900000000, 400000000, 50000000),
          day('2026-12-02', 300000000, 100000000),
          day('2026-12-03', 200000000, 100000000, 0),
          { date: '2026-12-04', pending: true }
        ] };
        const info = PB.calc.platformDays(reply, []);
        const series = PB.calc.trendSeries(info.days, 'market');
        output({
          days: info.days.map((item) => [item.pre === undefined ? 'none' : item.pre, item.preRounds === undefined ? 'none' : item.preRounds, item.preShare === undefined ? 'none' : item.preShare]),
          series: [series.parts, series.preTotal, series.preShare],
          net: [PB.calc.trendSeries(info.days, 'net').parts === undefined, PB.calc.trendSeries(info.days, 'net').preTotal === undefined],
          old: (() => { const only = PB.calc.trendSeries(PB.calc.platformDays({ days: [day('2026-12-02', 300000000, 100000000)] }).days, 'market'); return [only.parts, only.preTotal, only.preShare]; })()
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["days"], json!([[50000000, 288, 0.1], ["none", "none", "none"], [0, 288, 0], ["none", "none", "none"]]));
    // 合计只算有开盘前成交额的两天: 50 ÷ (500 + 100)
    assert_eq!(found["series"], json!([[50000000, null, 0, null], 50000000, 50.0 / 600.0]));
    assert_eq!(found["net"], json!([true, true]));
    assert_eq!(found["old"], json!([[null], null, null]));
}

/// 走势图上的每一天: 平台净收是全体净盈亏取负; 还在算的、读不出来的、快照里没有的、一轮都没结算的分开说;
/// 合计只加有数据的日子, 日均只算结算完了的日子。
#[test]
fn each_day_of_the_platform_fee_trend() {
    let body = r#"
        const day = (date, settled, missing, complete, pnl, extra) => Object.assign(
          { date, slots: 288, settled, missing, complete, accounts: 7, pnl, fees: 3000000, rebates: 400000, volume: 900000000, maker: 400000000 }, extra || {});
        const reply = { end: '2026-12-05', pending: 1, days: [
          { date: '2026-11-28', pending: true },
          { date: '2026-11-29', error: '这一天的数据读不出来, 详情见运行窗口' },
          { date: '2026-11-30', absent: true },
          day('2026-12-01', 0, 3, false, 0, { accounts: 0, fees: 0, rebates: 0, volume: 0, maker: 0 }),
          day('2026-12-02', 286, 2, true, -2500000),
          day('2026-12-03', 288, 0, true, 1500000, { volume: 10, maker: 10 }),
          day('2026-12-04', 288, 0, true, 0),
          day('2026-12-05', 100, 0, false, -700000, { volume: 100000000, maker: 30000000 })
        ] };
        const found = PB.calc.platformDays(reply, ['2026-12-04', '2026-12-05']);
        output({ found, zero: Object.is(found.days[6].net, 0), none: PB.calc.platformDays(null), plain: PB.calc.platformDays({ days: [day('2026-12-05', 1, 0, false, -1)] }) });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let done = |date: &str, net: i64, market: i64, share: Value, settled: i64, expected: i64, marked: bool| {
        json!({"date": date, "marked": marked, "state": "done", "net": net, "market": market, "share": share, "fees": 3000000,
               "rebates": 400000, "accounts": 7, "settled": settled, "expected": expected})
    };
    assert_eq!(
        found["found"]["days"],
        json!([
            {"date": "2026-11-28", "marked": false, "state": "pending"},
            {"date": "2026-11-29", "marked": false, "state": "error"},
            {"date": "2026-11-30", "marked": false, "state": "absent"},
            {"date": "2026-12-01", "marked": false, "state": "empty"},
            done("2026-12-02", 2500000, 500000000, json!(0.005), 286, 286, false),
            done("2026-12-03", -1500000, 0, Value::Null, 288, 288, false), // 平台倒贴的一天: 成交额是 0 的不算占比
            done("2026-12-04", 0, 500000000, json!(0), 288, 288, true),
            {"date": "2026-12-05", "marked": true, "state": "partial", "net": 700000, "market": 70000000, "share": 0.01, "fees": 3000000,
             "rebates": 400000, "accounts": 7, "settled": 100, "expected": 288},
        ])
    );
    let summary = |found: &Value| json!([found["total"], found["counted"], found["complete"], found["average"], found["pending"], found["partial"], found["errors"]]);
    // 读不出来的那一天(11 月 29 日)单独数出来, 卡片上写"有 1 天的数据读不出来"并给重试
    assert_eq!(summary(&found["found"]), json!([1700000, 4, 3, 1000000.0 / 3.0, 1, 1, 1]));
    assert_eq!(found["zero"], true); // 不赚不亏的一天是 0, 不是 -0
    assert_eq!(found["none"], json!({"days": [], "total": 0, "counted": 0, "complete": 0, "average": null, "pending": 0, "partial": 0, "errors": 0}));
    assert_eq!(summary(&found["plain"]), json!([1, 1, 0, null, 0, 1, 0])); // 没有结算完的日子: 不算日均; 没给 marked 也行
    assert_eq!(found["plain"]["days"][0]["marked"], false);
}

/// 取每天的合计: 同样的请求还没回来时不再发; 没算完的(pending)和出错的不记, 下次再要; 算完的记住,
/// 直到这几天里哪天的数据签名变了。走势图一般画到今天, 看的日子比这 30 天还早才画到看的那天。
#[test]
fn totals_are_asked_once_per_change_and_unfinished_ones_again() {
    let body = r#"
        const calls = [], waiting = [];
        PB.source = { totals: (end, count) => {
          calls.push([end, count]);
          return new Promise((resolve, reject) => waiting.push({ resolve, reject }));
        } };
        PB.status = { days: [{ date: '2026-12-02', signature: 'a' }, { date: '2026-12-03', signature: 'b' }] };
        (async () => {
          const seen = {};
          const first = PB.data.totals('2026-12-03', 3), again = PB.data.totals('2026-12-03', 3);
          seen.shared = [first === again, calls.length];
          waiting.shift().resolve({ pending: 1, days: ['half'] });
          seen.half = [await first, await again];
          const third = PB.data.totals('2026-12-03', 3);
          seen.asked = calls.length;
          waiting.shift().resolve({ pending: 0, days: ['whole'] });
          seen.whole = await third;
          seen.cached = [await PB.data.totals('2026-12-03', 3), calls.length];
          PB.status.days[1].signature = 'c';
          const fourth = PB.data.totals('2026-12-03', 3);
          seen.changed = calls.length;
          waiting.shift().reject(new Error('连不上看板服务, 它还在运行吗?'));
          seen.failed = await fourth.then(() => 'ok', (error) => error.message);
          const fifth = PB.data.totals('2026-12-03', 3);
          seen.retried = calls.length;
          waiting.shift().resolve({ pending: 0, days: ['newer'] });
          seen.newer = [await fifth, await PB.data.totals('2026-12-03', 3), calls.length];
          /* 看板回了 200, 但有一天读不出来(那一天带着 error): 不记, 下次再要 */
          PB.status.days[1].signature = 'd';
          const sixth = PB.data.totals('2026-12-03', 3);
          waiting.shift().resolve({ pending: 0, days: [{ date: '2026-12-02', error: '这一天的数据读不出来, 详情见运行窗口' }, 'fine'] });
          seen.dayError = [(await sixth).days.length, calls.length];
          const seventh = PB.data.totals('2026-12-03', 3);
          seen.dayErrorAgain = calls.length;
          waiting.shift().resolve({ pending: 0, days: ['fine', 'fine'] });
          await seventh;
          seen.dayErrorFixed = [await PB.data.totals('2026-12-03', 3), calls.length];
          seen.settled = [PB.data.settledReply({ pending: 0, days: [] }), PB.data.settledReply({ pending: 1, days: [] }),
            PB.data.settledReply({ pending: 0, days: [{ error: 'x' }] }), PB.data.settledReply(null)];
          PB.data.totals('2026-12-02', 3);
          PB.data.totals('2026-12-03', 30);
          seen.others = calls.slice(-2);
          const end = (rangeEnd, today) => PB.data.trendEnd(rangeEnd, today, 30);
          seen.ends = [end('2026-12-01', '2026-12-03'), end('2026-11-04', '2026-12-03'), end('2026-11-03', '2026-12-03'),
            end('2026-12-03', null), end('2025-01-01', '2026-12-03'), end('2026-03-01', '2026-03-30'), end('2026-02-28', '2026-03-30')];
          seen.weekdays = ['2026-12-03', '2026-12-06', '2026-12-07', '2027-01-01'].map(PB.dates.weekday);
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["shared"], json!([true, 1]));
    assert_eq!(found["half"], json!([{"pending": 1, "days": ["half"]}, {"pending": 1, "days": ["half"]}]));
    assert_eq!(found["asked"], 2); // 没算完的不记: 再要一次
    assert_eq!(found["whole"], json!({"pending": 0, "days": ["whole"]}));
    assert_eq!(found["cached"], json!([{"pending": 0, "days": ["whole"]}, 2])); // 算完了的记住
    assert_eq!(found["changed"], 3); // 12 月 3 日有了新数据: 重新要
    assert_eq!(found["failed"], "连不上看板服务, 它还在运行吗?");
    assert_eq!(found["retried"], 4); // 出错的也不记
    assert_eq!(found["newer"], json!([{"pending": 0, "days": ["newer"]}, {"pending": 0, "days": ["newer"]}, 4]));
    // 有一天读不出来的回答照样交给页面(页面说哪天没读出来), 但不记: 再要一次; 好了以后记住
    assert_eq!(found["dayError"], json!([2, 5]));
    assert_eq!(found["dayErrorAgain"], 6);
    assert_eq!(found["dayErrorFixed"], json!([{"pending": 0, "days": ["fine", "fine"]}, 6]));
    assert_eq!(found["settled"], json!([true, false, false, false]));
    assert_eq!(found["others"], json!([["2026-12-02", 3], ["2026-12-03", 30]]));
    assert_eq!(found["ends"], json!(["2026-12-03", "2026-12-03", "2026-11-03", "2026-12-03", "2025-01-01", "2026-03-30", "2026-02-28"]));
    assert_eq!(found["weekdays"], json!(["周四", "周日", "周一", "周五"]));
}

/// 离线快照: 只有带进来的那几天(页面自己加, 和看板算的一样), 别的日子说快照里没有; 不发任何请求。
#[test]
fn snapshot_has_totals_only_for_the_days_it_carries() {
    let (raw, totals) = sample_day();
    let body = r#"
        const day = input.day;
        const blob = {
          meta: { fields: day.fields, recordFields: [], roundFields: day.roundFields, snapshot: true, online: false, generatedAt: 5 },
          status: { now: 1, today: '2026-12-03', days: [{ date: '2026-12-03', signature: day.signature }], sync: { enabled: false, jobs: [] } },
          days: { '2026-12-03': day }, details: '', detailAddresses: [], names: {}, flags: {}, watchlist: [], remarks: {}
        };
        PB.unpack = (packed) => packed;      /* 快照里的每一天本来是压缩过的, 这里直接放原样 */
        global.fetch = () => { throw new Error('快照不该发请求'); };
        global.document = { getElementById: (id) => (id === 'snapshot-data' ? { textContent: JSON.stringify(blob) } : null) };
        (async () => {
          await PB.data.init();
          output([await PB.data.totals('2026-12-03', 3), await PB.data.totals('2026-12-04', 2)]);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"day": raw})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(
        found,
        json!([
            {"end": "2026-12-03", "pending": 0, "hourFields": HOUR_FIELDS, "days": [{"date": "2026-12-01", "absent": true}, {"date": "2026-12-02", "absent": true}, totals]},
            {"end": "2026-12-04", "pending": 0, "hourFields": HOUR_FIELDS, "days": [totals, {"date": "2026-12-04", "absent": true}]},
        ])
    );
}

/// 表格按一列升序、降序排(逐日明细用): 第一次从大到小, 倒过来从小到大; 没有数的(null、算不出来的)两种排法都在最后;
/// 一样的按日期新的在前, 还一样的保持原来的先后; 日期这种字符串也能排; 原来的数组不动。
#[test]
fn table_columns_sort_both_ways() {
    let body = r#"
        const rows = [
          { date: '2026-12-01', pre: 50 }, { date: '2026-12-02', pre: null }, { date: '2026-12-03', pre: 10 },
          { date: '2026-12-04', pre: 50 }, { date: '2026-12-05', pre: Infinity }, { date: '2026-12-06', pre: 0 }
        ];
        const pre = (day) => day.pre, date = (day) => day.date, dates = (list) => list.map(date);
        const copy = rows.slice();
        output({
          desc: dates(PB.calc.sortBy(rows, pre, 'desc', date)),
          asc: dates(PB.calc.sortBy(rows, pre, 'asc', date)),
          byDate: dates(PB.calc.sortBy(rows, date, 'desc')),
          oldest: dates(PB.calc.sortBy(rows, date, 'asc')),
          noTie: dates(PB.calc.sortBy(rows, pre, 'desc')),
          untouched: JSON.stringify(rows) === JSON.stringify(copy)
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    // 50 有两天: 新的(12-04)在前; 没有数的 12-02(null)、12-05(算不出来)在最后, 按原来的先后
    assert_eq!(found["desc"], json!(["2026-12-04", "2026-12-01", "2026-12-03", "2026-12-06", "2026-12-02", "2026-12-05"]));
    assert_eq!(found["asc"], json!(["2026-12-06", "2026-12-03", "2026-12-04", "2026-12-01", "2026-12-02", "2026-12-05"]));
    assert_eq!(found["byDate"], json!(["2026-12-06", "2026-12-05", "2026-12-04", "2026-12-03", "2026-12-02", "2026-12-01"]));
    assert_eq!(found["oldest"], json!(["2026-12-01", "2026-12-02", "2026-12-03", "2026-12-04", "2026-12-05", "2026-12-06"]));
    assert_eq!(found["noTie"], json!(["2026-12-01", "2026-12-04", "2026-12-03", "2026-12-06", "2026-12-02", "2026-12-05"]), "没给 tie: 一样的保持原来的先后");
    assert_eq!(found["untouched"], true);
}

/// 盘前成交额能升降序: 逐日明细每一列(连"其中盘前")点表头排, 再点一次倒过来, 默认最新的在最上面; 排行榜每个地址多一列"盘前买入"
/// (在卖出额后面, 能排), 导出的末尾多一列。跑不了浏览器, 核对写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_sorting_pre_open_volume_is_in_place() {
    let board = embedded("js/board.js");
    for line in [
        "  var trendSort = { key: 'date', dir: 'desc' };",
        "    { key: 'pre', title: '其中盘前', sort: true,",
        "      var sorted = calc.sortBy(rows, column.value, trendSort.dir, function (day) { return day.date; });",
        "          if (trendSort.key === key) trendSort.dir = trendSort.dir === 'desc' ? 'asc' : 'desc';",
        "    var details = h('details', { class: 'help trend-table' }, h('summary', null, '逐日明细(点表头可以排序)'), holder);",
        "      { key: 'preBuy', title: '盘前买入',",
        // 开盘前一笔都没买的(大多数地址)没有数, 两种排法都在最后: 从少到多看到的是真在开盘前买过的
        "        value: function (r) { return r[R.buy_pre] > 0 ? r[R.buy_pre] : null; }, cell: function (r) {",
    ] {
        assert!(board.contains(line), "board.js 里没有这一句: {line}");
    }
    let sell_at = board.find("      { key: 'sell', title: '卖出额'").unwrap();
    let pre_at = board.find("      { key: 'preBuy', title: '盘前买入'").unwrap();
    let price_at = board.find("      { key: 'avgBuy', title: '均买价'").unwrap();
    assert!(sell_at < pre_at && pre_at < price_at, "盘前买入在卖出额后面");
    // 逐日明细的每一列都能点
    let table = &board[board.find("  var TREND_COLUMNS = [").unwrap()..board.find("  function trendTable(days) {").unwrap()];
    assert_eq!(table.matches("{ key: '").count(), 9);
    assert_eq!(table.matches("sort: true").count(), 9);
}

/// 画图、换日子、重新要的那几行: 跑不了浏览器, 核对写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_the_platform_fee_card_and_trend_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    expect(
        "js/board.js",
        &[
            // 指标卡: 全体合计盈亏取负, 是正数
            "var sum = range.summary();",
            "var platform = 0 - sum.net;",
            "ui.kpi('平台净收手续费', fmt.compact(platform), sum.marketVolume > 0 ? '约占市场成交额 ' + fmt.pct(platform / sum.marketVolume, 2) : '已经扣掉返佣', {",
            // 走势图: 在"市场概况"里, 排在两张卡片下面; 一般画到今天; 正在看的日子垫底色; 点柱子、点明细的一行只看那一天
            "return [h('div', { class: 'cols-main overview-cols' }, distribution, who), drawTrend(range)];",
            "var end = PB.data.trendEnd(range.end, PB.today(), TREND_DAYS), dates = PB.dates.list(end, TREND_DAYS);",
            "var info = PB.calc.platformDays(reply, range.dates), metric = trendMetric, series = calc.trendSeries(info.days, metric);",
            "date: day.date, label: PB.dates.short(day.date), value: series.values[index] || 0, marked: marking && day.marked,",
            // 成交额是紫色, 底下叠一段开盘前成交的(青绿); 别的几项是蓝色; 还没结算完的日子两段都画淡
            "var tone = metric === 'market' ? 'fill-vol' : 'fill-accent', parts = metric === 'market' ? series.parts : null;",
            "cls: tone + partial, part: parts ? parts[index] : null, partCls: 'fill-pre' + partial,",
            "if (parts && series.preTotal != null) legend.push({ cls: 'bg-vol', label: '开盘以后成交的' }, { cls: 'bg-pre', label: '开盘前成交的(盘前)' });",
            // 市场成交额那张卡片: 下面一行是其中开盘前成交的
            "ui.kpi('市场成交额', fmt.compact(sum.marketVolume), marketNote(sum), { title: marketTitle(sum, range.rounds.length) }),",
            "return sum.preRounds ? '盘前 ' + fmt.compact(sum.pre) + ' · 占 ' + fmt.pct(sum.preShare, 1) : '每笔成交只算一次(吃单一侧)';",
            "onClick: function (item) { PB.setSpan({ end: item.date, days: 1 }); }",
            "onRow: function (day) { PB.setSpan({ end: day.date, days: 1 }); }",
            // 还有日子没算完: 过一会儿再要; 换了页面、图被换掉了就不要了
            "if (reply.pending) me.timer = setTimeout(function () { if (trend === me && card.isConnected) load(); }, 800);",
            // 图里哪一天有了新数据: 重新要
            "if (changed && changed.some(function (date) { return trend.dates.indexOf(date) >= 0; })) trend.reload();",
        ],
    );
    // 看板那一头: 问的是 /api/totals
    expect("js/data.js", &["totals: function (end, days) { return request('/api/totals?end=' + end + '&days=' + days); },"]);
    expect(
        "js/charts.js",
        &[
            "if (item.marked) svg.appendChild(s('rect', { class: 'bar-mark', x: left + band * index, y: top, width: band, height: plotH }));",
            "(options.labelEnd ? items.length - 1 - index : index) % every === 0",
            // 柱子里的一部分(开盘前成交的)从底下叠一段, 和上面那段之间空 2px; 整根都是的就整根换色
            "if (item.part > 0 && item.value > 0) {",
            "if (item.part >= item.value && bar) { svg.removeChild(bar); bar = null; }",
            "if (bar && zero - partY >= 3) svg.appendChild(s('line', { class: 'bar-sep',",
        ],
    );
    expect(
        "app.css",
        &[
            ".chart .bar-mark { fill: var(--surface-2); }",
            ".bar-partial { opacity: 0.45; }",
            ".legend.trend-legend { margin-top: 6px; }",
            ".fill-pre { fill: var(--series-3); } .bg-pre { background: var(--series-3); }",
            ".chart .bar-sep { stroke: var(--surface); stroke-width: 2; pointer-events: none; }",
        ],
    );
    for file in ["js/board.js", "js/charts.js"] {
        let text = embedded(file);
        assert!(!text.contains("innerHTML") && !text.contains("insertAdjacentHTML") && !text.contains("outerHTML"), "{file}");
    }
}
