//! ROI(净盈亏 ÷ 投入): 排行榜、观察列表、地址页、"全部市场"页都按它算。投入是买入花掉的钱; 卖出的份额比买入的多时(先把 1 USDT
//! 铸造成一对 Up + Down 再卖出去, 多是做市地址)多卖的那部分是 1 USDT 一份铸造的, 铸造的本金也算投入 —— 不然这类地址的 ROI 虚高好几倍。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。界面另用无头浏览器实际走过。

use serde_json::json;

use super::page::{embedded, page, run_node};
use crate::web::{row_fields, ROUND_FIELDS};

/// 造排行榜的一行: 没写的列是 0。
const ROWS: &str = r#"
    const fields = input.rowFields, roundFields = input.roundFields, M = 1e6;
    const index = (names) => { const map = {}; names.forEach((name, i) => { map[name] = i; }); return map; };
    PB.meta = { timezone: 'UTC', fields, roundFields };
    PB.R = index(fields); PB.D = index(roundFields);
    PB.R.daysActive = fields.length; PB.R.daysWon = fields.length + 1;
    PB.status = { days: [] };
    const rowOf = (address, values) => fields.map((name) => name === 'address' ? address : name in values ? values[name] * M : 0);
    const A = '0x' + 'a1'.repeat(20), B = '0x' + 'b2'.repeat(20), C = '0x' + 'c3'.repeat(20), D = '0x' + 'd4'.repeat(20), E = '0x' + 'e5'.repeat(20);
"#;

/// 一行的投入、铸造的本金、ROI: 只买的投入就是买入额; 买了又卖的还是买入额(成交额把本金算了两遍, 利润率比 ROI 小);
/// 没买、铸造后两边都卖的, 投入是铸造的本金; 卖出的份额比买入多的, 多卖的那部分(两边里多的)算铸造; 什么都没有的是 null。
#[test]
fn roi_is_pnl_over_what_was_put_in() {
    let body = ROWS.to_string()
        + r#"
        const rows = {
          buyer: rowOf(A, { pnl: 20, buy_a: 100, buy_shares_a: 200 }),
          flipper: rowOf(B, { pnl: 30, buy_a: 100, buy_shares_a: 200, sell_a: 80, sell_shares_a: 150 }),
          minter: rowOf(C, { pnl: 2, sell_a: 55, sell_shares_a: 100, sell_b: 47, sell_shares_b: 100 }),
          mixed: rowOf(D, { pnl: 15, buy_a: 50, buy_shares_a: 100, sell_a: 110, sell_shares_a: 200, sell_b: 30, sell_shares_b: 60 }),
          loser: rowOf(E, { pnl: -40, buy_b: 80, buy_shares_b: 160 }),
          nothing: rowOf(E, { pnl: 0 })
        };
        const round = (value) => value == null ? null : Math.round(value * 1e6) / 1e6;
        const seen = {};
        Object.keys(rows).forEach((name) => {
          const row = rows[name];
          seen[name] = [PB.calc.invested(row) / M, PB.calc.minted(row) / M, round(PB.calc.roi(row)), round(PB.calc.margin(row))];
        });
        seen.roiOf = [PB.calc.roiOf(10 * M, 0), PB.calc.roiOf(10 * M, null), PB.calc.roiOf(-5 * M, 50 * M), PB.calc.roiOf(0, 50 * M)];
        output(seen);
    "#;
    let Some(found) = run_node(&page(&body), &json!({"rowFields": row_fields(), "roundFields": ROUND_FIELDS})) else {
        return;
    };
    assert_eq!(found["buyer"], json!([100, 0, 0.2, 0.2]), "只买: 投入就是买入额, ROI 和利润率一样");
    assert_eq!(found["flipper"], json!([100, 0, 0.3, 0.166667]), "买了又卖: 投入还是买入额");
    assert_eq!(found["minter"], json!([100, 100, 0.02, 0.019608]), "铸造后两边都卖: 投入是铸造的本金(只按买入额算是没法算)");
    assert_eq!(found["mixed"], json!([150, 100, 0.1, 0.078947]), "卖出的份额比买入多 100 份: 多卖的算铸造");
    assert_eq!(found["loser"], json!([80, 0, -0.5, -0.5]));
    assert_eq!(found["nothing"], json!([0, 0, null, null]));
    assert_eq!(found["roiOf"], json!([null, null, -0.1, 0]));
}

/// 看几天时投入一天一天算了再加: 第一天买 100 份、第二天铸造后卖 100 份的, 合计那一行上买卖的份额正好抵掉(看不出铸造),
/// 一天一天算才对; 算过的记着。只看一天时就是那一行的。
#[test]
fn several_days_add_up_what_was_put_in_day_by_day() {
    let body = ROWS.to_string()
        + r#"
        const FIRST = 1796083200;
        const dayOf = (n, rows) => ({ date: '2026-12-0' + n, signature: 'v' + n, first: FIRST + (n - 1) * 86400, slots: 288, interval: 300, missing: [], settled: 1, utcOffset: 0, rows,
          rounds: [roundFields.map((name) => name === 'start' ? FIRST + (n - 1) * 86400 : 0)] });
        const days = {
          '2026-12-01': dayOf(1, [rowOf(A, { pnl: 10, buy_a: 50, buy_shares_a: 100 }), rowOf(B, { pnl: 5, buy_a: 40, buy_shares_a: 80 })]),
          '2026-12-02': dayOf(2, [rowOf(A, { pnl: 5, sell_a: 55, sell_shares_a: 100 }), rowOf(B, { pnl: -9, buy_b: 60, buy_shares_b: 120 })])
        };
        PB.source = { day: (date) => Promise.resolve(JSON.parse(JSON.stringify(days[date]))) };
        (async () => {
          const range = await PB.data.range('2026-12-02', 2), single = await PB.data.range('2026-12-02', 1);
          const a = range.row(A), b = range.row(B);
          output({
            summed: [PB.calc.invested(a) / M, PB.calc.minted(a) / M],
            a: [range.stakeOf(a).invested / M, range.stakeOf(a).minted / M, range.stakeOf(a).buy / M, range.roi(a)],
            b: [range.stakeOf(b).invested / M, range.stakeOf(b).minted / M, range.roi(b)],
            remembered: range.stakeOf(a) === range.stakeOf(a),
            single: [single.stakeOf(single.row(A)).invested / M, single.stakeOf(single.row(A)).minted / M, single.roi(single.row(A)), single.roi(single.row(B))]
          });
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(&body), &json!({"rowFields": row_fields(), "roundFields": ROUND_FIELDS})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["summed"], json!([50, 0]), "合计那一行上: 买 100 份、卖 100 份抵掉了, 看不出铸造");
    assert_eq!(found["a"], json!([150, 100, 50, 0.1]), "一天一天算: 第一天买入 50 + 第二天铸造 100; ROI = 15 ÷ 150");
    assert_eq!(found["b"], json!([100, 0, -0.04]), "只买的: 两天的买入额加起来");
    assert_eq!(found["remembered"], json!(true));
    assert_eq!(found["single"], json!([100, 100, 0.05, -0.15]), "只看第二天");
}

/// "全部市场"页: 回答里的投入(后来加的一格)带进每个地址、每个市场; 没有这一格的回答(更早的看板)是 null, ROI 写"–"。
/// 按 ROI 排: 没有投入的不管从大到小还是从小到大都排最后, 一样的按总盈亏。
#[test]
fn the_overall_board_sorts_by_roi() {
    let body = r#"
        const M = 1e6;
        const reply = {
          fields: ['address', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'markets', 'invested'],
          marketFields: ['market', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'invested'],
          dailyFields: ['date', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'markets', 'invested'],
          markets: [{ series: 'btc-updown-5m', label: 'BTC 5 分钟', name: 'BTC', interval: 300 }],
          rows: [
            ['0xA', 30 * M, 500 * M, 10, 6, 4, 0, 0, 20, [[0, 30 * M, 500 * M, 10, 6, 4, 0, 0, 20, 300 * M]], 300 * M],
            ['0xB', 20 * M, 100 * M, 4, 1, 3, 0, 0, 4, [[0, 20 * M, 100 * M, 4, 1, 3, 0, 0, 4, 50 * M]], 50 * M],
            ['0xC', 2 * M, 50 * M, 1, 1, 0, 0, 0, 1, [[0, 2 * M, 50 * M, 1, 1, 0, 0, 0, 1, 0]], 0],
            ['0xD', -5 * M, 60 * M, 1, 0, 1, 0, 0, 1, [[0, -5 * M, 60 * M, 1, 0, 1, 0, 0, 1, 50 * M]], 50 * M]
          ],
          daily: [['2026-12-07', 20 * M, 100 * M, 4, 1, 3, 0, 0, 4, [[0, 20 * M, 100 * M, 4, 1, 3, 0, 0, 4, 50 * M]], 50 * M]]
        };
        const rows = PB.calc.overallRows(reply), old = JSON.parse(JSON.stringify(reply));
        old.fields.pop(); old.marketFields.pop(); old.dailyFields.pop();
        const before = PB.calc.overallRows(old);
        const order = (dir) => PB.calc.sortOverall(rows, 'roi', dir).map((row) => row.address);
        output({
          invested: rows.map((row) => [row.invested / M, row.markets[0].invested / M]),
          roi: rows.map((row) => PB.calc.overallSorters.roi(row)),
          down: order('desc'), up: order('asc'),
          daily: PB.calc.overallDaily(reply).map((day) => [day.invested / M, day.markets[0].invested / M]),
          before: [before[0].invested, before[0].markets[0].invested, PB.calc.overallSorters.roi(before[0]), PB.calc.overallDaily(old)[0].invested],
          pnl: PB.calc.sortOverall(rows, 'pnl', 'desc').map((row) => row.address)
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["invested"], json!([[300, 300], [50, 50], [0, 0], [50, 50]]));
    assert_eq!(found["roi"], json!([0.1, 0.4, null, -0.1]));
    assert_eq!(found["down"], json!(["0xB", "0xA", "0xD", "0xC"]), "没有投入的 0xC 排最后");
    assert_eq!(found["up"], json!(["0xD", "0xA", "0xB", "0xC"]), "从小到大时没有投入的也排最后");
    assert_eq!(found["daily"], json!([[50, 50]]));
    assert_eq!(found["before"], json!([null, null, null, null]), "更早的看板回答里没有投入: null");
    assert_eq!(found["pnl"], json!(["0xA", "0xB", "0xC", "0xD"]));
}

/// 这几处的写法: 排行榜的 ROI 一列(紧跟在净盈亏后面)、ROI 榜(以前的利润率榜; list=margin 的旧链接照样打开它)、利润率默认收起、
/// 导出末尾加投入和 ROI; 观察列表、地址页指标卡、各市场盈亏; "全部市场"页的 ROI 一列、按 ROI 排时自动加成交额门槛。
#[test]
fn page_glue_for_roi_is_in_place() {
    let board = embedded("js/board.js");
    for line in [
        "  var hiddenColumns = saved.hidden || ['margin', 'fees', 'rebates', 'stake', 'perRound', 'last'];",
        "  if (saved.hidden && !saved.roi && hiddenColumns.indexOf('margin') < 0) hiddenColumns = hiddenColumns.concat(['margin']);",
        "    { key: 'roi', label: 'ROI 榜', sort: 'roi', dir: 'desc', minRounds: 10, minVolume: 1000, tip: '至少 10 轮、成交额 1000 以上, 按 ROI(净盈亏 ÷ 投入)从高到低排: 找本金用得最有效的地址' },",
        "    if (key === 'margin') key = 'roi';",
        "        value: function (r) { return range.roi(r); }, cell: function (r) { return ui.roi(r[R.pnl], range.stakeOf(r)); } },",
        // 投入、ROI 加在导出的末尾(以前各列的位置不动); 后来又在最后加了盘前买入
        "      '均买价', '利润率', '挂单占比', '手续费', '返佣', '买入Up金额', '买入Down金额', '最近活跃', '交易类型', '投入', 'ROI', '盘前买入'];",
        "        usd(range.stakeOf(row).invested), ratio(range.roi(row)), usd(row[R.buy_pre])];",
    ] {
        assert!(board.contains(line), "board.js 里没有这一句: {line}");
    }
    let pnl_at = board.find("      { key: 'pnl', title: '净盈亏'").unwrap();
    let roi_at = board.find("      { key: 'roi', title: 'ROI'").unwrap();
    let rounds_at = board.find("      { key: 'rounds', title: '轮数'").unwrap();
    assert!(pnl_at < roi_at && roi_at < rounds_at, "ROI 一列紧跟在净盈亏后面");
    assert!(!board.contains("label: '利润率榜'"), "利润率榜换成了 ROI 榜");
    let ui = embedded("js/ui.js");
    assert!(ui.contains("  ui.roi = function (pnl, stake, digits) {"));
    assert!(ui.contains("    if (!(invested > 0)) return h('span', { class: 'num muted', title: '没有投入(一笔买入都没有), 算不了 ROI' }, '–');"));
    let watch = embedded("js/watch.js");
    assert!(watch.contains("function (r) { return range.roi(r); }, function (r) { return ui.roi(r[R.pnl], range.stakeOf(r)); }),"));
    assert!(watch.contains("          ['地址', '备注名', '备注', '净盈亏', '排名', '轮数', '胜率', '方向胜率', '成交额', '均买价', '挂单占比', '投入', 'ROI'],"));
    let address = embedded("js/address.js");
    for line in [
        "      roiKpi(range, row),",
        "    var R = PB.R, stake = range.stakeOf(row), roi = calc.roiOf(row[R.pnl], stake.invested);",
        "          { key: 'roi', title: 'ROI', tip: '这个市场的净盈亏 ÷ 投入(买入花掉的钱)', cell: function (item) { return ui.roi(item.pnl, { invested: item.invested }); } },",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    let all = embedded("js/all.js");
    for line in [
        "  var ROI_MIN_VOLUME = 1000;",
        "      var entering = key === 'roi' && state.sort.key !== 'roi', leaving = key !== 'roi' && state.sort.key === 'roi';",
        "      if (entering && state.minVolume < ROI_MIN_VOLUME) { state.minVolume = ROI_MIN_VOLUME; state.autoVolume = true; }",
        "      else if (leaving && state.autoVolume) { state.minVolume = 0; state.autoVolume = false; }",
        "      var floor = state.minVolume * PB.MICRO, pool = floor ? rows.filter(function (row) { return row.volume >= floor; }) : rows;",
        "        onSort: function (key) { setSort(key, state.sort.key === key && state.sort.dir === 'desc' ? 'asc' : 'desc'); },",
    ] {
        assert!(all.contains(line), "all.js 里没有这一句: {line}");
    }
}
