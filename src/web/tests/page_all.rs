//! 全部市场(汇总页)和地址页的"各市场盈亏": 市场下拉框分组、在别的市场里打开、汇总的回答换成对象、排序; 这几处的页面写法。
//! 界面另用无头浏览器实际走过(造的数据)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 市场下拉框: 市场少(4 个以下)不分组; 多的时候前面三个是"常用", 别的按标的分组, 认不出的组归"其他"。
/// 在另一个市场里打开: 第一个市场不写 ?market=, 别的写上。
#[test]
fn markets_are_grouped_and_linked() {
    let body = r#"
        global.location = { pathname: '/board/', search: '' };
        const item = (series, group) => ({ series, label: series, group });
        const few = [item('btc-updown-5m', 'crypto'), item('btc-updown-15m', 'crypto'), item('eth-updown-5m', 'crypto')];
        const many = few.concat([item('bnb-updown-5m', 'crypto'), item('xau-updown-15m', 'commodity'), item('unitree-updown-15m', 'asia'),
          item('nvda-updown-15m', 'us'), item('cl-updown-15m', 'commodity'), item('sol-updown-1h', 'other'), item('odd-updown-1h', 'mystery')]);
        const shape = (groups) => groups.map((group) => [group.label, group.items.map((one) => one.series)]);
        PB.meta = { markets: many };
        output({
          few: shape(PB.marketGroups(few)),
          none: PB.marketGroups([]),
          many: shape(PB.marketGroups(many)),
          first: PB.marketHref('btc-updown-5m', '/address/0xabc?end=2026-12-05'),
          other: PB.marketHref('xau-updown-15m', '/board'),
          blank: PB.marketHref('', '/all')
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["few"], json!([[null, ["btc-updown-5m", "btc-updown-15m", "eth-updown-5m"]]]));
    assert_eq!(found["none"], json!([]));
    assert_eq!(
        found["many"],
        json!([
            ["常用", ["btc-updown-5m", "btc-updown-15m", "eth-updown-5m"]],
            ["加密", ["bnb-updown-5m"]],
            ["黄金 · 原油", ["xau-updown-15m", "cl-updown-15m"]],
            ["亚洲个股", ["unitree-updown-15m"]],
            ["美股 · ETF", ["nvda-updown-15m"]],
            ["其他", ["sol-updown-1h", "odd-updown-1h"]]
        ])
    );
    assert_eq!(found["first"], "/board/#/address/0xabc?end=2026-12-05");
    assert_eq!(found["other"], "/board/?market=xau-updown-15m#/board");
    assert_eq!(found["blank"], "/board/#/all");
}

/// 汇总的回答换成对象: 每个地址的合计, 它在各个市场的(带着市场的名字、一轮多长); 排序(总盈亏、成交额、胜率、玩了几个市场),
/// 一样的按总盈亏、再按地址。认不出的回答是空的。
#[test]
fn overall_rows_turn_into_objects_and_sort() {
    let body = r#"
        const M = 1e6;
        const reply = {
          fields: ['address', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'markets'],
          marketFields: ['market', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills'],
          markets: [{ series: 'btc-updown-5m', label: 'BTC 5 分钟', name: 'BTC', interval: 300 }, { series: 'xau-updown-15m', label: '黄金 15 分钟', name: '黄金', interval: 900 }],
          rows: [
            ['0xA', 30 * M, 500 * M, 10, 6, 4, 2 * M, 1 * M, 20, [[0, 40 * M, 400 * M, 8, 5, 3, 2 * M, 1 * M, 16], [1, -10 * M, 100 * M, 2, 1, 1, 0, 0, 4]]],
            ['0xB', 30 * M, 900 * M, 4, 1, 3, 1 * M, 0, 4, [[1, 30 * M, 900 * M, 4, 1, 3, 1 * M, 0, 4]]],
            ['0xC', -5 * M, 50 * M, 0, 0, 0, 0, 0, 1, [[0, -5 * M, 50 * M, 0, 0, 0, 0, 0, 1]]]
          ]
        };
        const rows = PB.calc.overallRows(reply);
        const order = (key, dir) => PB.calc.sortOverall(rows, key, dir).map((row) => row.address);
        output({
          first: rows[0],
          volume: order('volume', 'desc'),
          pnl: order('pnl', 'desc'),
          pnlUp: order('pnl', 'asc'),
          rate: order('rate', 'desc'),
          markets: order('markets', 'desc'),
          odd: [PB.calc.overallRows({}), PB.calc.overallRows(null)]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let m = 1_000_000;
    assert_eq!(
        found["first"],
        // 这份回答里没有后来加的"投入"一格(更早的看板): invested 是 null(有这一格的见 page_roi)
        json!({"address": "0xA", "pnl": 30 * m, "volume": 500 * m, "rounds": 10, "wins": 6, "losses": 4, "fees": 2 * m, "rebates": m, "fills": 20, "invested": null,
               "markets": [
                   {"index": 0, "series": "btc-updown-5m", "label": "BTC 5 分钟", "name": "BTC", "interval": 300, "pnl": 40 * m, "volume": 400 * m, "rounds": 8, "wins": 5, "losses": 3, "fees": 2 * m, "rebates": m, "fills": 16, "invested": null},
                   {"index": 1, "series": "xau-updown-15m", "label": "黄金 15 分钟", "name": "黄金", "interval": 900, "pnl": -10 * m, "volume": 100 * m, "rounds": 2, "wins": 1, "losses": 1, "fees": 0, "rebates": 0, "fills": 4, "invested": null}
               ]})
    );
    assert_eq!(found["volume"], json!(["0xB", "0xA", "0xC"]));
    assert_eq!(found["pnl"], json!(["0xA", "0xB", "0xC"]), "总盈亏一样的(0xA、0xB)按地址");
    assert_eq!(found["pnlUp"], json!(["0xC", "0xA", "0xB"]));
    assert_eq!(found["rate"], json!(["0xA", "0xB", "0xC"]), "没有轮数的排最后");
    assert_eq!(found["markets"], json!(["0xA", "0xB", "0xC"]));
    assert_eq!(found["odd"], json!([[], []]));
}

/// 这几处的写法: 导航里有"全部市场"(只管一个市场、离线快照里不放), 市场多的时候下拉框分组, 汇总页的数据、日期条右边不放
/// 一个市场的进度; 地址页的"各市场盈亏"; 打进程序里的页面文件。
#[test]
fn page_glue_for_all_markets_is_in_place() {
    let app = embedded("js/app.js");
    for line in [
        "    { view: 'all', label: '全部市场' },",
        "      if (item.view === 'all' && (PB.meta.snapshot || (PB.meta.markets || []).length < 2)) return;",
        "      var holder = group.label ? h('optgroup', { label: group.label }) : select;",
        "    if (view && view.allMarkets) return;",
    ] {
        assert!(app.contains(line), "app.js 里没有这一句: {line}");
    }
    let all = embedded("js/all.js");
    for line in [
        "  function ask(ctx, address) { return PB.source.overall(ctx.end, ctx.days, address || null, ctx.rolling); }",
        "      return ask(ctx).then(function (reply) { return { reply: reply, tries: 0 }; });",
        "    usesRange: true,\n    usesRolling: true,\n    allMarkets: true, ",
        "    allMarkets: true,          // 日期条右边不放\"已结算几轮\"(那是正在看的一个市场的), 各市场的进度在页面里",
        "        onRow: function (row) { PB.go('/all/' + row.address + spanQuery(ctx)); }",
        "  function addressHref(series, address, ctx) { return PB.marketHref(series, '/address/' + address + spanQuery(ctx)); }",
    ] {
        assert!(all.contains(line), "all.js 里没有这一句: {line}");
    }
    assert!(!all.contains("innerHTML"));
    let address = embedded("js/address.js");
    for line in [
        "      fetchAddressOverall(address, end, range.dates.length, hours).then(function (reply) {",
        "    entry.promise = PB.source.overall(end, days, address, hours).then(function (reply) {",
        "      if (severalMarkets()) box.appendChild(drawMarkets(address, range));",
        "        if (severalMarkets()) box.appendChild(drawMarkets(address, range));",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    assert!(embedded("index.html").contains("<script src=\"js/all.js\"></script>\n<script src=\"js/guide.js\"></script>"));
    assert!(embedded("app.css").contains(".market-chip { display: inline-flex;"));
}

/// 汇总页看近 24 小时: 换页面带着走的参数、写出来的范围、"最后交易"带不带日期, 都认回答里的 hours(这时没有 dates); 看几天的和以前一样。
#[test]
fn the_overview_page_says_which_range_it_shows() {
    let all = embedded("js/all.js");
    let cut = |name: &str| -> &str {
        let start = all.find(&format!("  function {name}(")).unwrap_or_else(|| panic!("all.js 里没有 {name}"));
        let rest = &all[start..];
        let line = rest.find('\n').unwrap();
        if rest[..line].ends_with('}') { &rest[..line] } else { &rest[..rest.find("\n  }\n").unwrap() + 4] }
    };
    let code = ["ask", "spanQuery", "rangeText", "when", "datesOf"].map(cut).join("\n");
    let body = r#"
        const today = '2026-12-03', asked = [];
        const host = { today: () => today, source: { overall: (...given) => asked.push(given) } };
        const all = new Function('PB', input.code + '; return { ask: ask, spanQuery: spanQuery, rangeText: rangeText, when: when, datesOf: datesOf };')(host);
        const rolling = { hours: 24, markets: [] }, one = { dates: [today] }, past = { dates: ['2026-12-01'] }, three = { dates: ['2026-12-01', '2026-12-02', today] };
        all.ask({ end: today, days: 1, rolling: 24 });
        all.ask({ end: today, days: 3 }, '0xa');
        output({
          asked: asked,
          query: [{ end: today, days: 1, rolling: 24 }, { end: today, days: 1 }, { end: '2026-12-01', days: 1 }, { end: today, days: 7 }, { end: '2026-12-01', days: 3 }].map(all.spanQuery),
          range: [rolling, one, past, three, {}].map(all.rangeText),
          when: [rolling, one].map(all.when),
          last: [rolling, one, three, {}].map(all.datesOf)
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({"code": code})) else {
        return;
    };
    assert_eq!(found["asked"], json!([["2026-12-03", 1, null, 24], ["2026-12-03", 3, "0xa", null]]));
    assert_eq!(found["query"], json!(["?span=24h", "", "?end=2026-12-01", "?days=7", "?end=2026-12-01&days=3"]));
    assert_eq!(found["range"], json!(["过去 24 小时", "2026-12-03(今天)", "2026-12-01", "2026-12-01 ~ 2026-12-03(3 天)", ""]));
    assert_eq!(found["when"], json!(["过去 24 小时", "所选日期"]));
    assert_eq!(
        found["last"],
        json!([
            {"withDate": true, "expectedDay": null},
            {"withDate": false, "expectedDay": "2026-12-03"},
            {"withDate": true, "expectedDay": null},
            {"withDate": false, "expectedDay": null}
        ])
    );
}

/// 汇总的请求: 看整几天的带到哪天、几天; 近 24 小时的只带小时数。地址页的"各市场盈亏"选近 24H 时要的就是后一种, 说明和空的时候写明
/// 是过去 24 小时, 点市场名换过去、点"在汇总页看"过去, 都还是看近 24 小时。
#[test]
fn the_markets_of_an_address_follow_the_rolling_window() {
    let body = r#"
        const asked = [];
        global.location = { reload: () => {} };
        global.document = { getElementById: () => null };
        global.fetch = (path) => { asked.push(path); return Promise.resolve({ status: 200, ok: true, json: () => Promise.resolve({}) }); };
        (async () => {
          require('vm').runInThisContext(input.data);
          PB.source = null;
          await PB.data.init().catch(() => {});
          asked.length = 0;
          await PB.source.overall('2026-12-03', 1);
          await PB.source.overall('2026-12-03', 7, '0xa');
          await PB.source.overall('2026-12-03', 2, '0xa', 24);
          await PB.source.overall('2026-12-03', 1, '0xa', 0);
          await PB.source.overall('2026-12-03', 1, '', 24);
          output(asked);
        })();
    "#;
    if let Some(asked) = run_node(&page(body), &json!({"data": embedded("js/data.js")})) {
        let wanted = json!([
            "/api/overall?end=2026-12-03&days=1",
            "/api/overall?end=2026-12-03&days=7&address=0xa",
            "/api/overall?hours=24&address=0xa",
            "/api/overall?end=2026-12-03&days=1&address=0xa",
            "/api/overall?hours=24",
        ]);
        assert_eq!(asked, wanted);
    }
    let address = embedded("js/address.js");
    let start = address.find("  function drawMarkets(address, range) {").unwrap();
    let card = &address[start..start + address[start..].find("\n  }\n").unwrap()];
    for line in [
        "    var hours = range.rolling || 0;",
        "(hours ? '只算过去 ' + hours + ' 小时里收盘的轮次' : range.label())",
        "      if (hours) return '?span=' + hours + 'h';",
        "PB.link('/all/' + address + query(), { class: 'btn small' }, '在汇总页看')",
        "(hours ? '过去 ' + hours + ' 小时' : '所选日期') + '它在这 '",
    ] {
        assert!(card.contains(line), "各市场盈亏的卡片里没有这一句: {line}");
    }
}

/// 观察列表的"全站盈亏"一列: 只问列表里的地址(一次最多 60 个, 多的分几次, 回答按先后排着); 近 24H 要的是近 24 小时的,
/// 和左边"净盈亏"同一段时间, 别的范围还是那几天。点数字去汇总页, 看的还是同一段; 不再有"今日全站"这种写法。
#[test]
fn the_watchlist_asks_overall_for_its_own_addresses_and_range() {
    let watch = embedded("js/watch.js");
    let cut = |from: &str| -> &str {
        let start = watch.find(from).unwrap_or_else(|| panic!("watch.js 里没有 {from}"));
        &watch[start..start + watch[start..].find("\n  }\n").unwrap() + 4]
    };
    let body = r#"
        const asked = [];
        PB.source = { overall: (end, days, list, hours) => { asked.push([end, days, list.length, list[0], hours || 0]); return Promise.resolve(list[0]); } };
        const askOverall = new Function('PB', input.code + '; return askOverall;')(PB);
        const keys = Array.from({ length: 130 }, (_, index) => 'a' + index);
        (async () => {
          const day = await askOverall({ end: '2026-12-03', dates: ['2026-12-03'] }, keys.slice(0, 3));
          const three = await askOverall({ end: '2026-12-03', dates: ['2026-12-01', '2026-12-02', '2026-12-03'] }, keys);
          const rolling = await askOverall({ end: '2026-12-03', dates: ['2026-12-03'], rolling: 24 }, keys.slice(0, 61));
          output({ asked: asked, replies: [day, three, rolling] });
        })();
    "#;
    let code = format!("var OVERALL_BATCH = {};\n{}", super::super::MAX_ADDRESSES, cut("  function askOverall(range, keys) {"));
    if let Some(got) = run_node(&page(body), &json!({"code": code})) {
        let wanted = json!({
            "asked": [
                ["2026-12-03", 1, 3, "a0", 0],
                ["2026-12-03", 3, 60, "a0", 0], ["2026-12-03", 3, 60, "a60", 0], ["2026-12-03", 3, 10, "a120", 0],
                ["2026-12-03", 1, 60, "a0", 24], ["2026-12-03", 1, 1, "a60", 24],
            ],
            "replies": [["a0"], ["a0", "a60", "a120"], ["a0", "a60"]],
        });
        assert_eq!(got, wanted);
    }
    assert!(watch.contains(&format!("var OVERALL_BATCH = {};", super::super::MAX_ADDRESSES)), "一次问的个数要和看板的上限一样");
    let cell = cut("  function overallCell(entry, range) {");
    for line in [
        "var spanHint = range.rolling ? '只算过去 ' + range.rolling + ' 小时里收盘的轮次 · ' : '';",
        "if (range.rolling) qParts.push('span=' + range.rolling + 'h');",
        "if (!range.rolling && spanDays !== 1) qParts.push('days=' + spanDays);",
        "var href = '/all/' + entry.address + (qParts.length ? '?' + qParts.join('&') : '');",
        "range.rolling ? '过去 ' + range.rolling + ' 小时全站没有已结算的成交' : '所选自然日区间内全站暂无成交'",
    ] {
        assert!(cell.contains(line), "全站盈亏那一格里没有这一句: {line}");
    }
    assert!(!watch.contains("今日全站"));
}

/// 一个地址每一天的(汇总只要一个地址时的 daily): 换成对象, 各市场带着名字; 每一天的成交额概况: 合计、有成交的天数、
/// 平均每天(只算有成交的)、最多的那一天; 认不出的回答是空的。
#[test]
fn daily_volume_turns_into_objects_and_sums_up() {
    let body = r#"
        const M = 1e6;
        const reply = {
          dailyFields: ['date', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'markets'],
          marketFields: ['market', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills'],
          markets: [{ series: 'btc-updown-5m', label: 'BTC 5 分钟', name: 'BTC', interval: 300 }, { series: 'xau-updown-15m', label: '黄金 15 分钟', name: '黄金', interval: 900 }],
          daily: [
            ['2026-12-05', 0, 0, 0, 0, 0, 0, 0, 0, []],
            ['2026-12-06', 5 * M, 300 * M, 6, 4, 2, M, 0, 9, [[1, 2 * M, 200 * M, 2, 1, 1, 0, 0, 3], [0, 3 * M, 100 * M, 4, 3, 1, M, 0, 6]]],
            ['2026-12-07', -2 * M, 100 * M, 2, 0, 2, 0, 0, 2, [[0, -2 * M, 100 * M, 2, 0, 2, 0, 0, 2]]]
          ]
        };
        const days = PB.calc.overallDaily(reply);
        output({
          shape: days.map((day) => [day.date, day.volume / M, day.markets.map((item) => [item.series, item.name, item.volume / M])]),
          second: [days[1].pnl, days[1].rounds, days[1].wins, days[1].fills],
          sum: (() => { const sum = PB.calc.dailySummary(days); return [sum.days, sum.active, sum.total / M, sum.mean / M, sum.top.date]; })(),
          none: PB.calc.dailySummary([]),
          odd: [PB.calc.overallDaily({}), PB.calc.overallDaily(null)]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["shape"],
        json!([
            ["2026-12-05", 0, []],
            ["2026-12-06", 300, [["xau-updown-15m", "黄金", 200], ["btc-updown-5m", "BTC", 100]]],
            ["2026-12-07", 100, [["btc-updown-5m", "BTC", 100]]]
        ])
    );
    assert_eq!(found["second"], json!([5_000_000, 6, 4, 9]));
    assert_eq!(found["sum"], json!([3, 2, 400, 200, "2026-12-06"]), "3 天里有成交的 2 天, 平均每天按有成交的算");
    assert_eq!(found["none"], json!({"days": 0, "active": 0, "total": 0, "mean": 0, "top": null}));
    assert_eq!(found["odd"], json!([[], []]));
}

/// 每天的成交额这几处的写法: 地址页看几天时"每天"可以换成成交额、每天一行; 汇总页一个地址的卡片下面每天在各个市场的成交额
/// (要只要这一个地址的回答), 只看一天时给"近 7 天 / 近 30 天"。
#[test]
fn page_glue_for_daily_volume_is_in_place() {
    let address = embedded("js/address.js");
    for line in [
        "  var DAY_VIEWS = [{ value: 'pnl', label: '盈亏' }, { value: 'volume', label: '成交额' }, { value: 'table', label: '每天一行' }];",
        "      barCard = drawDays(range);",
        "        label: volume ? '每天的成交额' : '每天的盈亏', height: 200, yFormat: PB.charts.axisMoney, tone: volume ? 'fill-vol' : 'sign',",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    let all = embedded("js/all.js");
    for line in [
        "      h('p', { class: 'note' }, '点市场名或\"看明细\"打开它在那个市场的地址页。金额不含还没结算的轮次。'), dailySection(person.address, ctx));",
        "      ask(ctx, address).then(function (one) {",
        "        button.addEventListener('click', function () { PB.setSpan({ days: count }); });",
    ] {
        assert!(all.contains(line), "all.js 里没有这一句: {line}");
    }
    assert!(embedded("app.css").contains(".days-table .table-wrap { max-height: 320px; overflow: auto; }"));
}

/// 所有市场的成交额排序: 各个市场默认按成交额从大到小(可以换成按地址数、平台净收), 放在地址榜单上面; 地址榜单可以一下换成
/// 按成交额排, 名次跟着排法走; 一个地址写着成交额排第几(汇总页自己算, 地址页用看板给的 volumeRank)。
#[test]
fn page_glue_for_volume_ranking_is_in_place() {
    let all = embedded("js/all.js");
    for line in [
        "    marketSort: { key: 'volume', dir: 'desc' }, marketsAll: false, minVolume: 0, autoVolume: false };",
        "      return busy.slice().sort(function (a, b) { return sign * (pick(a) - pick(b)) || marketVolume(b) - marketVolume(a) || a.index - b.index; });",
        // 各个市场的成交额是市场成交额(每笔成交只算一次, 和排行榜一样), 看板没给时退回各地址的加起来; 旁边是其中开盘前成交的
        "  function marketVolume(item) { return item.market != null ? item.market : item.volume; }",
        "  function preShare(item) { return item.pre != null && item.preBase > 0 ? item.pre / item.preBase : null; }",
        // 手机上也有"其中盘前"一列(能点表头升降序), 占所有市场的多少写在成交额下面一小行
        "          hasPre ? { key: 'pre', title: '其中盘前', sort: true,",
        "      var narrow = ui.narrowScreen(), compact = narrow && hasPre;",
        "            if (compact) return h('div', null, h('span', { class: 'nowrap' }, fmt.usd(marketVolume(item), 0)), h('div', { class: 'note' }, '占全部 ' + shareText(item)));",
        "          compact ? null : { key: 'share', title: '占比', tip: '占所有市场成交额的多少', cell: shareText }",
        "      ui.kpi('总成交额(USDT)', fmt.usd(volume, 0), withPre.length ? '盘前 ' + fmt.compact(pre) + ' · 占 ' + fmt.pct(preShareAll, 1) : busy, {",
        "    var order = ui.seg([{ value: 'pnl', label: '按总盈亏' }, { value: 'volume', label: '按成交额' },",
        "        sortCache.ranked = calc.sortOverall(pool, state.sort.key, state.sort.dir);",
        "      stack.appendChild(marketsCard(reply, ctx));\n      stack.appendChild(boardCard(rows, reply, ctx));",
        "          for (var vi = 0; vi < rows.length; vi++) {",
        "        stack.appendChild(personCard(person, address, place, rows.length, reply, ctx, volumePlace));",
    ] {
        assert!(all.contains(line), "all.js 里没有这一句: {line}");
    }
    assert!(embedded("js/address.js").contains("(reply.volumeRank ? '、成交额排第 ' + fmt.int(reply.volumeRank) : '')"));
}

/// 各个市场涨 / 跌 / 平局各几轮: 电脑上三列, 手机上写在市场名下面一小行, 都能点着升降序; 上面一格是合计(跟着周期 / 大类),
/// 点"平"那个数打开平局记录, 从正在看的第一天看起、看全部市场, 不改那里记着的。看板没给(旧版)时都不写。
#[test]
fn page_glue_for_round_results_is_in_place() {
    let all = embedded("js/all.js");
    for line in [
        "    { key: 'up', title: '涨', tip: '涨了几轮: 收盘价比开盘价高, Up 赢' },",
        "    { key: 'down', title: '跌', tip: '跌了几轮: 收盘价比开盘价低, Down 赢' },",
        "    { key: 'tie', title: '平', tip: '平局几轮: 收盘价和开盘价一样, 两边每份各兑 0.5' }",
        "  function hasResults(item) { return item.up != null; }",
        "    up: function (item) { return item.up || 0; }, down: function (item) { return item.down || 0; }, tie: function (item) { return item.tie || 0; },",
        "        ].concat(narrow || !withResults ? [] : RESULTS.map(function (one) {",
        "            return narrow ? h('div', null, link, hasResults(item) ? resultLine(item) : null, bad ? h('div', { class: 'note' }, bad) : null) : link;",
        "          { key: 'label', title: narrow && withResults ? labelHead() : '市场', align: 'left', cls: 'left', cell: function (item) {",
        "        button.addEventListener('click', function () { ui.keepFocus(tableBox, function () { sortBy(one.key); }); });",
        "      withResults ? resultsKpi(markets, reply) : null);",
        "    var dates = reply.dates || [], back = dates.length ? calc.daysBetween(dates[0], PB.today()) + 1 : 0;",
        "    var span = reply.hours ? reply.hours + 'h' : back >= 1 && back <= 30 ? back : null;",
        "        jump.addEventListener('click', function () { PB.openTieLog(span, 'all'); });",
    ] {
        assert!(all.contains(line), "all.js 里没有这一句: {line}");
    }
    let app = embedded("js/app.js");
    for line in [
        "  PB.openTieLog = function (days, startScope) {",
        "    var picked = startScope || PB.store.get('tie-log-scope', ''), scope = picked === 'all' || picked === 'crypto' ? picked : tieScope();",
        "      : [{ value: count, label: count === 1 ? '今天' : '近 ' + count + ' 天' }].concat(TIE_LOG_DAYS);",
    ] {
        assert!(app.contains(line), "app.js 里没有这一句: {line}");
    }
    // 手机上四列不用横着滑: 格子窄一点; 上面的合计在手机上占一整行
    let style = embedded("app.css");
    for line in [
        ".all-board .tbl th, .all-board .tbl td, .markets-table .tbl th, .markets-table .tbl td { padding-left: 5px; padding-right: 5px; }",
        ".kpis.kpis-all { grid-template-columns: repeat(4, minmax(0, 1fr)) auto; }",
        "  .kpis-all .kpi-results { grid-column: span 2; }",
    ] {
        assert!(style.contains(line), "app.css 里没有这一句: {line}");
    }
}

/// 回归验证:
/// 1) all.js 按周期/标的筛选时, 单地址逐日明细(daily)同步过滤市场并重映射索引, 绝不出现 "?" 错位标签;
/// 2) app.js 支持目标路由内嵌 end/days/rolling 跨度参数(如 "看这一天的全部对手方")且切换市场保留双钱包对比参数;
/// 3) ui.js 弹窗关闭拦截器(导入中禁关)、watch.js 连接态挂载节点与冷却重试、versus.js 滚动 24H 支持、rounds.js 局部 repaint。
#[test]
fn frontend_bugfix_regressions_are_in_place() {
    let all = embedded("js/all.js");
    for line in [
        "var remap = Object.create(null), kept = [];",
        "copy[own.market] = remap[origIdx];",
        "return Object.assign({}, one, { markets: kept, daily: daily });",
    ] {
        assert!(all.contains(line), "all.js 缺少逐日明细市场筛选重映射逻辑: {line}");
    }
    let app = embedded("js/app.js");
    for line in [
        "if (key === 'end') { if (PB.dates.valid(value)) { parsed.end = value; parsed.hasEnd = true; } return; }",
        "if (parsed.hasRolling) spanPatch = { rolling: parsed.rolling };",
        "else if (view === 'versus' && route.params && route.params.mode === 'pair') {",
    ] {
        assert!(app.contains(line), "app.js 缺少路由跨度/双钱包参数保留逻辑: {line}");
    }
    let ui = embedded("js/ui.js");
    assert!(ui.contains("ui.closeModal = function (force)"));
    assert!(ui.contains("if (!force && modalGuard && modalGuard() === false) return;"));

    let watch = embedded("js/watch.js");
    for line in [
        "var mount = h('div', { class: 'watch-root' });",
        "activeView = { node: mount, ctx: ctx };",
        "var MOMENTUM_RETRY_MS = 15000;",
        "if (base) mom.map.set(entry.key, val);",
        "var watched = PB.watch.get(cleared.address);",
    ] {
        assert!(watch.contains(line), "watch.js 缺少修复逻辑: {line}");
    }

    let versus = embedded("js/versus.js");
    for line in [
        "usesRolling: true,",
        "load: function (ctx) { return PB.data.spanRange(ctx); },",
        "}, '筛选对比轮次', true);",
        "range.multi || range.rolling ? fmt.dateTime(r.start, off) : fmt.clock(r.start, off)",
    ] {
        assert!(versus.contains(line), "versus.js 缺少滚动区间或重击筛选修复: {line}");
    }

    let rounds = embedded("js/rounds.js");
    for line in [
        "var clusterCache = new Map();",
        "repaint: function () {",
        "if (clusterCtrl) clusterCtrl.refresh();",
        "class: 'rc-row-btn',",
        "ui.address(m.address),\n                  m.isLead ? h('span', { class: 'chip rc-lead-tag' }, '领头') : null",
    ] {
        assert!(rounds.contains(line), "rounds.js 缺少缓存、局部重绘或集群折叠优化: {line}");
    }
    let round_view = &rounds[rounds.find("PB.views.round = {").unwrap()..];
    let pos_entries = round_view.find("'这一轮的全部地址'").unwrap();
    let pos_watched = round_view.find("ui.card('谁赚谁亏'").unwrap();
    let pos_cluster = round_view.find("var clusterCtrl = roundClustersCard(start, offset);").unwrap();
    assert!(pos_entries < pos_watched && pos_watched < pos_cluster, "单轮复盘页「这一轮的全部地址」优先级必须在「谁赚谁亏」与「本轮疑似同集群钱包」之上");

    for line in [
        "function dayRankInfo(day) {",
        "var isToday = !PB.meta.snapshot && !!(day && day.date && day.date === PB.today());",
        "title: isToday ? '今日排名' : '当日排名',",
        "function renderDayRank(item, rankMeta) {",
        "var r = item.dayRank, profiting = item.dayPnl > 0;",
        "key: 'dayRank',",
        "state.dir = key === 'dayRank' ? 'asc' : 'desc';",
        "var rankColName = isToday ? '今日排名' : '当日排名';",
        "var rankMeta = dayRankInfo(day);",
        "function redrawEntries() {",
        "return findDay(start, true).then(",
    ] {
        assert!(rounds.contains(line), "rounds.js 缺少单轮地址表今日/当日盈利排名或陈旧缓存刷新修复: {line}");
    }
    let versus_js = embedded("js/versus.js");
    for line in [
        "lastAddr: null",
        "ui.keepFocus(ranks, function () {",
        "var kept = new Set(all.slice(0, RANK_SHOWN)",
        "window.getSelection().removeAllRanges()",
    ] {
        assert!(versus_js.contains(line), "versus.js 缺少收起清理勾选/地址锚点/聚焦保持修复: {line}");
    }
    let research_js = embedded("js/research.js");
    for line in [
        "PB.closeDrawers = closeEvidenceDrawer;",
        "function closeDrawerIfNav(e) {",
        "window.addEventListener('hashchange', onHash);",
        "function applyTriageCtx(ctx) {",
        "if (ctx.hasDays && Number(ctx.days) >= 1)",
        "state.tr.fetchFunding = false;",
        "repaint: function () {",
    ] {
        assert!(research_js.contains(line), "research.js 缺少抽屉清理/去复核参数/单次资金刷新/局部重绘修复: {line}");
    }
    let app_js = embedded("js/app.js");
    for line in [
        "if (document.querySelector('.modal-back, .res-drawer-backdrop')) return;",
        "if (PB.closeDrawers) PB.closeDrawers();",
        "if (route.view === 'address' || route.view === 'round') { repaint(); return; }",
    ] {
        assert!(app_js.contains(line), "app.js 缺少抽屉快捷键防护/切页关闭抽屉/单轮观察刷新修复: {line}");
    }
    let css = embedded("app.css");
    for line in [
        ".rc-day-rank {",
        ".rc-rank-badge.is-top3 {",
        ".rc-rank-badge.is-top10 {",
        ".rc-rank-pnl {",
        ".tbl tbody tr.is-picked td { background: color-mix(in srgb, var(--accent) 8%, var(--surface)); }",
        ".rank-row > .addr-row > a { min-width: 0; overflow: hidden; display: flex; }",
        "position: fixed; inset: 0; z-index: 75;",
    ] {
        assert!(css.contains(line), "app.css 缺少样式或层级修复: {line}");
    }
}

/// 排行榜「最后交易」时间: 精确到秒格式化、单日/多日展示、总榜解析与排序、以及排行榜与全部市场页默认展示。
#[test]
fn leaderboard_last_trade_time_format_sort_and_glue() {
    let body = r#"
        var off = 8 * 3600;
        var ts = Date.UTC(2026, 11, 3, 6, 30, 45) / 1000; // UTC+8 => 12-03 14:30:45
        PB.now = function () { return ts + 125; };        // 2 分钟前
        var one = PB.fmt.lastTrade(ts, off, false, '2026-12-03');
        var crossDay = PB.fmt.lastTrade(ts, off, false, '2026-12-04'); // 盘前落在前一天: 自动带日期
        var multi = PB.fmt.lastTrade(ts, off, true);
        var empty = PB.fmt.lastTrade(0, off, false);

        var reply = {
          fields: ["address", "pnl", "volume", "rounds", "wins", "losses", "fees", "rebates", "fills", "markets", "invested", "last"],
          marketFields: ["market", "pnl", "volume", "rounds", "wins", "losses", "fees", "rebates", "fills", "invested", "last"],
          markets: [
            { series: "btc-updown-5m", label: "BTC 5 分钟", name: "BTC", interval: 300 },
            { series: "eth-updown-5m", label: "ETH 5 分钟", name: "ETH", interval: 300 }
          ],
          rows: [
            ["0xA", 10, 100, 2, 1, 1, 0, 0, 2, [[0, 10, 100, 2, 1, 1, 0, 0, 2, 50, ts - 600]], 50, ts - 600],
            ["0xB", 20, 100, 2, 2, 0, 0, 0, 2, [[0, 10, 50, 1, 1, 0, 0, 0, 1, 25, ts - 120], [1, 10, 50, 1, 1, 0, 0, 0, 1, 25, ts]], 50, ts],
            ["0xC", 5, 100, 1, 1, 0, 0, 0, 1, [[0, 5, 100, 1, 1, 0, 0, 0, 1, 50, 0]], 50, 0]
          ]
        };
        var rows = PB.calc.overallRows(reply);
        var byDesc = PB.calc.sortOverall(rows, 'last', 'desc').map(function (r) { return r.address; });
        var byAsc = PB.calc.sortOverall(rows, 'last', 'asc').map(function (r) { return r.address; });
        output({
          dtSec: PB.fmt.dateTimeSeconds(ts, off),
          one: one,
          crossDay: crossDay,
          multi: multi,
          empty: empty,
          parsedLast: rows.map(function (r) { return [r.address, r.last, r.markets.map(function (m) { return m.last; })]; }),
          byDesc: byDesc,
          byAsc: byAsc
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["dtSec"], json!("12-03 14:30:45"));
    assert_eq!(found["one"]["text"], json!("14:30:45"));
    assert_eq!(found["one"]["title"], json!("12-03 14:30:45 · 2 分钟前"));
    assert_eq!(found["crossDay"]["text"], json!("12-03 14:30"), "单日视图跨午夜盘前成交应自动带日期避免误读为当天未来时间");
    assert_eq!(found["multi"]["text"], json!("12-03 14:30"));
    assert_eq!(found["multi"]["title"], json!("12-03 14:30:45 · 2 分钟前"));
    assert_eq!(found["empty"], json!({"text": "–", "title": ""}));
    assert_eq!(found["byDesc"], json!(["0xB", "0xA", "0xC"]), "按最后交易降序: 最近成交的排最前, 0 垫底");
    assert_eq!(found["byAsc"], json!(["0xA", "0xB", "0xC"]), "按最后交易升序: 最早的排最前, 0 仍垫底");

    let board = embedded("js/board.js");
    assert!(board.contains("if (!PB.store.get('board-cols-v3', false)) hiddenColumns = hiddenColumns.filter(function (key) { return key !== 'last'; });"));
    assert!(board.contains("if (sortAt > 2 && page.lastSort != null && page.lastSort !== state.sort) sortMoved = true;"));
    assert!(board.contains("var before = holder.querySelector('.table-wrap'), left = before && !sortMoved ? before.scrollLeft : 0;"));
    let rounds_at = board.find("      { key: 'rounds', title: '轮数'").unwrap();
    let last_at = board.find("      { key: 'last', title: '最后交易'").unwrap();
    let win_at = board.find("      { key: 'winRate', title: '胜率'").unwrap();
    assert!(rounds_at < last_at && last_at < win_at, "排行榜「最后交易」应紧跟在「轮数」后面");

    let all = embedded("js/all.js");
    assert!(all.contains("{ key: 'last', title: '最后交易', sort: true,"));
    assert!(all.contains("if (key === 'last') return (up ? '最早活跃的' : '最近刚交易的') + tag;"));

    let versus = embedded("js/versus.js");
    for line in [
        "function when(item) { return range.multi || range.rolling ? fmt.dateTime(item.last, range.offsetFor(item.last)) : fmt.clockSeconds(item.last, range.offsetFor(item.last)); }",
        "var multi = !!(range.multi || range.rolling), end = range.dates[range.dates.length - 1];",
        "if (ctx.rolling) parts.push('rolling=' + ctx.rolling);",
        "range.rolling ? '近 ' + range.rolling + 'H 盈利最多'",
    ] {
        assert!(versus.contains(line), "versus.js 缺少近 24H 修复: {line}");
    }

    let watch = embedded("js/watch.js");
    assert!(watch.contains("metricCol('last', '最后交易', '所选日期内最后一次成交的时间(精确到秒), 悬停看完整时间与距今多久', function (r) { return r[R.last] || null; }"));

    let data = embedded("js/data.js");
    assert!(data.contains("if (day.index && !day.index.has(key)) return Promise.resolve([]);"));
    let address = embedded("js/address.js");
    for line in [
        "range.multi || range.rolling ? fmt.dateTime(item.start, item.offset) : fmt.clock(item.start, item.offset)",
        "if (PB.meta.lab && PB.meta.lab.hasBook === false && !PB.meta.lab.managed)",
        "function paintDetail(detail) {",
        "data.asking.then(function () { if (detailSlot.isConnected) paintDetail(data.detail); });",
    ] {
        assert!(address.contains(line), "address.js 缺少修复或增量挂载优化: {line}");
    }
}

/// 自定义轮数上下限筛选(至少 ≥ / 以下·最多 ≤ / 自定义区间): 排行榜、全部市场、Top N 提取与离线快照全链路保持一致。
#[test]
fn custom_rounds_range_filter_glue_and_safety() {
    let ui = embedded("js/ui.js");
    for line in [
        "ui.roundsFilter = function (config) {",
        "panel.classList.add('rounds-pop');",
        "快捷下限（至少多少轮）",
        "快捷上限（多少轮以下 / 最多）",
    ] {
        assert!(ui.contains(line), "ui.js 缺少自定义轮数区间控件: {line}");
    }
    let board = embedded("js/board.js");
    for line in [
        "if (state.maxRounds) out.maxrounds = state.maxRounds;",
        "if (params.rounds != null && /^\\d{1,5}$/.test(String(params.rounds))) state.minRounds = +params.rounds;",
        "if (params.maxrounds != null && /^[1-9]\\d{0,4}$/.test(String(params.maxrounds))) state.maxRounds = +params.maxrounds;",
        "if (state.maxRounds) key += '~mx:' + state.maxRounds;",
        "if (state.maxRounds && row[R.rounds] > state.maxRounds) return false;",
        "if (state.maxRounds) list.push({ text: '最多 ' + state.maxRounds + ' 轮', clear: { maxRounds: 0 } });",
        "rounds: ui.roundsFilter({",
    ] {
        assert!(board.contains(line), "board.js 缺少自定义轮数区间逻辑: {line}");
    }
    let all = embedded("js/all.js");
    for line in [
        "var roundsPick = ui.roundsFilter({",
        "if (state.minRounds && row.rounds < state.minRounds) return false;",
        "if (state.maxRounds && row.rounds > state.maxRounds) return false;",
    ] {
        assert!(all.contains(line), "all.js 缺少自定义轮数区间逻辑: {line}");
    }
    let topn = embedded("js/topn.js");
    assert!(topn.contains("maxRounds: cfg.maxRounds,"));
    assert!(topn.contains("meta.maxRounds > 0 ? '轮数≤' + meta.maxRounds : null,"));
    let data = embedded("js/data.js");
    assert!(data.contains("var maxRounds = Math.max(0, +(params.maxRounds || 0));"));
    for file in ["js/ui.js", "js/board.js", "js/all.js", "js/topn.js", "js/data.js"] {
        let src = embedded(file);
        assert!(!src.contains("innerHTML") && !src.contains("outerHTML") && !src.contains("insertAdjacentHTML"), "{file} 不应出现 unsafe HTML 写入");
    }
}

/// 8 项核心功能与体验升级回归检查:
/// 1) 排行榜行多选 + 批量操作条  2) 自定义常用筛选方案  3) 高级数值区间筛选
/// 4) 观察列表 #标签分组 + 批量管理 + 跨市场总盈亏列  5) 轮次连涨跌/多轮交集赢家雷达
/// 6) 实时监控本地声音/桌面通知/自定义规则(绝不发 TG)  7) 地址跨市场速览胶囊条 + 清理一/二/三级文案
/// 8) 顶栏全局搜索快速跳转(Ctrl+K / 市场 / 时间轮次 / 双地址集群对比 / >页面)
#[test]
fn eight_ux_upgrades_glue_and_safety() {
    let board = embedded("js/board.js");
    for needle in [
        "PB.store.get('board-views'",
        "function openSaveViewModal(",
        "function advFilterControl(",
        "out.maxvol = state.maxVolume",
        "out.minpnl = state.minPnl",
        "out.minbuy = state.minAvgBuy",
        "out.minmk = state.minMaker",
        "board-batch-bar",
        "mobile-pick-toggle",
        "PB.watchCompare(",
    ] {
        assert!(board.contains(needle), "board.js 缺少升级逻辑: {needle}");
    }

    let watch = embedded("js/watch.js");
    for needle in [
        "function extractTags(note)",
        "function batchRemoveWatch(addresses)",
        "function batchTagWatch(addresses, rawTag, mode)",
        "function overallCell(entry, range)",
        "function fetchOverall()",
        "watch-tags-bar",
        "批量打 #标签…",
        "跨市场盈亏",
    ] {
        assert!(watch.contains(needle), "watch.js 缺少升级逻辑: {needle}");
    }

    let rounds = embedded("js/rounds.js");
    for needle in [
        "function openIntersectionModal(day, rawStarts, title, extra)",
        "本段交集赢家 →",
        "多轮交集分析",
        "拐点反买",
        "inter-dots",
    ] {
        assert!(rounds.contains(needle), "rounds.js 缺少多轮交集赢家雷达逻辑: {needle}");
    }

    // 声音 / 系统通知 / 自定义规则: 只有 alerts.js 这一套(以前实时监控页里另有一套"本地提醒", 同一笔成交两边各弹一次)
    let alerts = embedded("js/alerts.js");
    for needle in [
        "PB.store.get('live-alerts', null)",
        "function play(kind)",
        "PB.notify = function (title, body, tag)",
        "closing: function (now, sec)",
        "PB.alertButton = function ()",
        "'试听'",
    ] {
        assert!(alerts.contains(needle), "alerts.js 缺少声音/系统通知/规则提醒: {needle}");
    }
    let live = embedded("js/live.js");
    assert!(live.contains("PB.alertButton()") && !live.contains("new Notification") && !live.contains("AudioContext"), "实时监控页只放一个按钮, 不再自己提醒");

    let address = embedded("js/address.js");
    assert!(address.contains("markets-strip"), "address.js 缺少跨市场活跃速览胶囊条");
    assert!(address.contains("market-pill is-cur"), "address.js 缺少当前市场胶囊态");
    for banned in ["一级预警", "二级预警", "三级预警"] {
        assert!(!address.contains(banned) || address.contains("ruleAlias"), "address.js 不应直接展示 {banned} 标题");
    }
    assert!(!address.contains("'🔴 三级预警'") && !address.contains("'🟠 二级预警'") && !address.contains("'🟡 一级预警'"));

    let research = embedded("js/research.js");
    assert!(!research.contains("🔴 三级预警") && !research.contains("🟠 二级预警") && !research.contains("🟡 一级预警"));

    let app = embedded("js/app.js");
    for needle in [
        "function matchMarketScore(",
        "function parseTimeRound(text)",
        "search-cmd-row",
        "(event.metaKey || event.ctrlKey)",
        "event.key === 'k' || event.key === 'K'",
        "'集群对比'",
    ] {
        assert!(app.contains(needle), "app.js 缺少全站快速跳转/Ctrl+K 逻辑: {needle}");
    }

    for file in [
        "js/ui.js", "js/board.js", "js/watch.js", "js/rounds.js",
        "js/live.js", "js/address.js", "js/research.js", "js/app.js",
    ] {
        let src = embedded(file);
        assert!(
            !src.contains("innerHTML") && !src.contains("outerHTML") && !src.contains("insertAdjacentHTML"),
            "{file} 不应出现 unsafe HTML 写入"
        );
    }
}

/// 轮次复盘「微差重点轮」(|涨跌| <= 阈值，BTC 默认 5，支持按市场独立开关、不含平局选项与自定义阈值；按百分比算的在 page_tight.rs) 回归检查:
/// 覆盖 KPI 卡片、走势图菱形标记与悬停联动、地图角标、快捷轮次条、一键交集赢家、轮次表筛选与行高亮、单轮详情警示条及设置开关。
#[test]
fn rounds_tight_margin_highlight_glue_and_safety() {
    let charts = embedded("js/charts.js");
    assert!(charts.contains("tight-pin"), "charts.js 缺少微差轮菱形标记 tight-pin");
    assert!(charts.contains("candleAt[index].classList.add('tight');"), "charts.js 缺少紧贴微差轮 class");
    assert!(charts.contains("root.hoverSlot = function (index)"), "charts.js 缺少 hoverSlot 悬停联动");
    assert!(
        !charts.contains("innerHTML") && !charts.contains("outerHTML") && !charts.contains("insertAdjacentHTML"),
        "charts.js 不应出现 unsafe HTML 写入"
    );

    let rounds = embedded("js/rounds.js");
    for needle in [
        "function tightScale(day)",
        "function tightStoreKey()",
        "function savedTightCfg(day)",
        "function saveTightCfg(day, patch)",
        "function isTightRound(round, cfg)",
        "function tightSummary(day, cfg)",
        "PB.tightRounds = {",
        "function drawTightNote(",
        "function tightControl(",
        "tight-split",
        "tight-sw-btn",
        "tight-pop-sw",
        "tight-pop-opt",
        "tight-pop-err",
        "tight-mute-btn",
        "tightestStarts",
        "mapState.tightOnly = false;",
        "String((PB.meta && PB.meta.series) || '') + '|'",
        "微差轮 (≤",
        "微差重点轮（|涨跌| ≤ ",
        "tbl-tight-tag",
        "is-tight-row",
        "round-tight-badge",
        "tight-banner",
        "analyzeTightRounds()",
        "tight-toggle-btn",
    ] {
        assert!(rounds.contains(needle), "rounds.js 缺少微差重点轮逻辑: {needle}");
    }

    let app = embedded("js/app.js");
    assert!(app.contains("PB.tightRounds"), "app.js 设置浮层缺少微差标注同步开关");
    assert!(app.contains("轮次复盘 · 微差标注"), "app.js 设置浮层缺少微差标注标题");

    let css = embedded("app.css");
    for sel in [
        ".chart .tight-pin",
        ".chart .tight-pin.is-hover",
        ".daymap .cell.is-tight",
        ".daymap .cell.is-hover",
        ".tight-split",
        ".tight-sw-btn",
        ".tight-sw-track",
        ".tight-strip",
        ".round-tight-badge",
        "tr.is-tight-row",
        ".banner.tight-banner",
        "z-index: 105",
        "html.flow-max .addr-card { z-index: 105; }",
    ] {
        assert!(css.contains(sel), "app.css 缺少样式: {sel}");
    }

    // 弹窗内钱包名称悬停卡片(含 Predict 主页入口)需正常弹出并压在弹窗之上
    let ui = embedded("js/ui.js");
    assert!(ui.contains("if (!anchor.isConnected || (modalBack && !modalBack.contains(anchor))) return;"));
    assert!(ui.contains("ui.bindAddressCard = cardFor;"));
    let topn = embedded("js/topn.js");
    assert!(!topn.contains("card: false"), "topn.js 弹窗钱包列应支持悬停地址卡片与 Predict 主页入口");
    let research = embedded("js/research.js");
    assert!(research.contains("ui.bindAddressCard"), "research.js 钱包名称应支持悬停地址卡片");

    // 多轮/微差轮交集赢家弹窗需显示序号排名(#)与今日/当日/近24H 排名列，并支持升序默认排序与分页偏移
    let inter_start = rounds.find("function openIntersectionModal(").unwrap();
    let inter_end = rounds[inter_start..].find("function hourlyVolumeCard(").map(|n| inter_start + n).unwrap_or(rounds.len());
    let inter_fn = &rounds[inter_start..inter_end];
    for needle in [
        "var rankMeta = dayRankInfo(day);",
        "key: 'rank', title: '#'",
        "key: 'dayRank',",
        "renderDayRank(w, rankMeta)",
        "offset: from,",
        "viewState.dir = key === 'dayRank' ? 'asc' : 'desc';",
        "['序号', '地址', '备注名', rankMeta.title, dayPnlTitle,",
    ] {
        assert!(inter_fn.contains(needle), "openIntersectionModal 缺少排名展示/排序/导出逻辑: {needle}");
    }
    assert!(rounds.contains("info.title = '近 ' + (day.hours || 24) + 'H 排名';"), "dayRankInfo 缺少滚动近24H排名标题");

    // 视觉减噪与布局层次回归: 7 卡 KPI 对齐、地图次级工具条、吸顶结构化详情面板、全部市场顶部合并、观察列表紧凑空对比条
    assert!(rounds.contains("'kpis' + (tightKpi ? ' kpis-7' : '')"), "rounds.js 缺少 7 卡 KPI 均衡栅格");
    assert!(rounds.contains("class: 'map-subbar'"), "rounds.js 地图模式缺少次级工具条防顶栏拥挤");
    assert!(rounds.contains("class: 'cols-2 rounds-split'"), "rounds.js 地图与详情并排缺少 rounds-split");
    assert!(rounds.contains("class: 'rp-metrics'"), "rounds.js 选中轮次面板缺少结构化指标栅格");
    assert!(css.contains(".kpis.kpis-7"), "app.css 缺少 .kpis.kpis-7 样式");
    assert!(css.contains(".map-subbar"), "app.css 缺少 .map-subbar 样式");
    assert!(css.contains(".rounds-split > .round-panel:not(.wide) { position: sticky;"), "app.css 缺少右侧详情吸顶样式");
    assert!(embedded("js/all.js").contains("class: 'card all-top-card'"), "all.js 缺少合并后的顶部单卡工具条");
    assert!(embedded("js/watch.js").contains("class: 'compare-empty'"), "watch.js 缺少紧凑空对比条");

    // 观察列表「净盈亏」与「全站盈亏」一致性回归:
    // 1) overallCacheFor 必须含 range.key 数据签名, 防止新轮结算后永远展示几小时前旧数
    // 2) fetchOverall 必须识别 reply.pending 与当前市场 settled 滞后并自动轮询补齐
    // 3) 当前市场 pending 时不得误把别的市场局部数当全站数显示
    let watch = embedded("js/watch.js");
    for needle in [
        "var key = (range.key || '') + '|' + range.end + '|' + days;",
        "var curBehind = !range.rolling && curMarket && !curMarket.failed && curSettled > 0 && (curMarket.settled || 0) < curSettled;",
        "var curPending = !!(curMarket && curMarket.pending > 0) || !!curBehind;",
        "if (entry.overall === undefined || (cache.curPending && entry.row)) {",
        "title: '全站盈亏',",
        "if (got.pending > 0 && got.tries < OVERALL_MAX_TRIES && !got.timer) {",
        "header.push('全站净盈亏', '活跃市场数');",
    ] {
        assert!(watch.contains(needle), "watch.js 缺少全站盈亏一致性与 pending 自动补齐逻辑: {needle}");
    }
    let address = embedded("js/address.js");
    assert!(address.contains("var sig = (PB.currentRange && PB.currentRange.key) || '';"), "address.js 跨市场缓存键应带当前 range.key 签名");
    assert!(address.contains("var key = address.toLowerCase() + '|' + end + '|' + (hours ? hours + 'h' : days) + '|' + sig;"), "address.js 跨市场缓存键应拼入签名, 近 24 小时和整天的分开记");
}

