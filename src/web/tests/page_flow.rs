//! 资金流向图(对手方): 中间是查的地址, 付钱给它的(它卖给对方)摆在左边、收它钱的(它从对方买)摆在右边; 每边先画前几个、
//! 多的合成"其余 N 个"; 点一个对手再展开它的对手方(往外多一层, 已经在图上的只连一条线)。建图、摆位置、时间轴的先后都在
//! 页面的数据层(data.js 的 calc.flow*), 这里用 node 跑; 机器上没有 node 时跳过。画图和操作另用无头浏览器实际走过。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};

/// 造对手的行: 中间的地址 F 从 8 个对手那买(右边), 卖给 3 个(左边), 和一个两样都有(买得多: 右边), 还有一行自成交。
const ROWS: &str = r#"
    const calc = PB.calc, M = 1e6;
    const addr = (i) => '0x' + (i + 1).toString(16).padStart(4, '0').repeat(10);
    const F = '0x' + 'a1'.repeat(20);
    const rows = [];
    for (let i = 0; i < 8; i++) rows.push({ address: addr(i), buy: (100 - i * 10) * M, sell: 0, shares: 200 * M, fills: 3, edge: (i % 2 ? -5 : 7) * M, first: 1000 + i, last: 1100 + i * 10 });
    for (let i = 8; i < 11; i++) rows.push({ address: addr(i), buy: 0, sell: (50 - i) * M, shares: 90 * M, fills: 2, edge: 3 * M, first: 900, last: 950 + i });
    rows.push({ address: addr(11), buy: 30 * M, sell: 10 * M, shares: 70 * M, fills: 4, edge: 0, first: 990, last: 2000 });
    rows.push({ address: F, buy: 5 * M, sell: 5 * M, shares: 20 * M, fills: 1, edge: 0, first: 1, last: 2 });
    const short = (key) => key.startsWith('fold|') ? 'fold:' + key.split('|')[2] : key === F ? 'F' : 'P' + (parseInt(key.slice(2, 6), 16) - 1);
"#;

/// 钱的方向: 它买入的对手(它付钱)在右边、线从它指向对手; 它卖出的(对手付钱)在左边、线从对手指向它; 两样都有的看哪边多。
/// 自成交不画(记着有几行)。每边多出来的合成"其余 N 个"(只多一个的不合), 合起来的金额相加、时间取最早和最晚; 某一边可以单独多画几个。
#[test]
fn the_graph_puts_payers_left_and_payees_right() {
    let body = ROWS.to_string()
        + r#"
        const graph = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }], limit: 4 });
        const nodes = graph.nodes.map((node) => [short(node.key), node.column, node.side, node.rank, node.fold ? node.fold.count : null]);
        const edges = graph.edges.map((line) => [short(line.from), short(line.to), line.side, line.amount / M, line.edge == null ? null : line.edge / M, line.fold]);
        const fold = graph.edges.find((line) => line.fold);
        // 只多一个的不合: 每边 7 个时右边 9 个全画出来? 不, 右边 9 个比 7 多 2 个, 要合; 每边 8 个时只多 1 个, 不合
        const eight = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }], limit: 8 });
        const seven = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }], limit: 7 });
        // 右边单独多画 3 个(点"其余 N 个"时这样加)
        const more = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }], limit: 4, limits: { [F + '|out']: 7 } });
        // 按输赢挑: 输赢金额大的先画
        const byEdge = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }], limit: 2, rank: 'edge' });
        output({ self: graph.self, nodes, edges, fold: [fold.first, fold.last, fold.fills, fold.shares / M],
          eight: eight.nodes.filter((node) => node.fold).length, seven: seven.nodes.filter((node) => node.fold).map((node) => node.fold.count),
          more: more.nodes.filter((node) => node.side === 'out').map((node) => short(node.key)),
          byEdge: byEdge.nodes.filter((node) => node.side === 'out' && !node.fold).map((node) => short(node.key)),
          side: [calc.flowSide({ buy: 5, sell: 5 }), calc.flowSide({ buy: 0, sell: 5 }), calc.flowSide({ buy: 6, sell: 5 })] });
    "#;
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["self"], json!(1), "自成交那一行不画, 记着有一行");
    assert_eq!(
        found["nodes"],
        json!([
            ["F", 0, null, 0, null],
            ["P8", -1, "in", 0, null],
            ["P9", -1, "in", 1, null],
            ["P10", -1, "in", 2, null],
            ["P0", 1, "out", 0, null],
            ["P1", 1, "out", 1, null],
            ["P2", 1, "out", 2, null],
            ["P3", 1, "out", 3, null],
            ["fold:out", 1, "out", 4, 5],
        ]),
        "中间是它; 卖给它的(它买入)在右边一列, 买它的在左边一列; 每边成交额大的在前; 右边多出来的 5 个合成一个"
    );
    assert_eq!(
        found["edges"],
        json!([
            ["P8", "F", "in", 42, 3, false],
            ["P9", "F", "in", 41, 3, false],
            ["P10", "F", "in", 40, 3, false],
            ["F", "P0", "out", 100, 7, false],
            ["F", "P1", "out", 90, -5, false],
            ["F", "P2", "out", 80, 7, false],
            ["F", "P3", "out", 70, -5, false],
            ["F", "fold:out", "out", 220, 4, true],
        ]),
        "线是钱的方向(付钱的 → 收钱的); 其余 5 个合起来: 60 + 50 + 40 + 30 + (30 + 10) = 220, 输赢 7 - 5 + 7 - 5 + 0 = 4"
    );
    // 其余 5 个是 P4~P7(第一笔 1004~1007、各 3 笔)和两样都有的 P11(第一笔 990、最后一笔 2000、4 笔)
    assert_eq!(found["fold"], json!([990, 2000, 3 * 4 + 4, 200 * 4 + 70]), "合起来的时间: 最早的第一笔、最晚的最后一笔; 笔数、份额相加");
    assert_eq!(found["eight"], json!(0), "每边 8 个: 右边 9 个只多一个, 不合(直接画出来)");
    assert_eq!(found["seven"], json!([2]), "每边 7 个: 右边多 2 个, 合成\"其余 2 个\"");
    assert_eq!(found["more"], json!(["P0", "P1", "P2", "P3", "P4", "P5", "P6", "fold:out"]), "右边单独多画 3 个: 画 7 个, 其余 2 个合起来");
    assert_eq!(found["byEdge"], json!(["P0", "P2"]), "按输赢挑: 输赢金额大的先画(一样大的成交额大的在前)");
    assert_eq!(found["side"], json!(["out", "in", "out"]), "买卖一样多的算它付钱(右边); 只卖的在左边");
}

/// 展开一个对手: 它的对手方往外多一层 —— 付钱给它的摆在它左边一列、它付钱给的摆在右边一列; 已经在图上的只连一条线(cross),
/// 两个地址之间已经有线的不重画(从另一头看是同一批成交); 带它进来的那层不在了的层跳过; 一个地址只展开一次。
#[test]
fn expanding_a_counterparty_adds_a_layer_outward() {
    let body = ROWS.to_string()
        + r#"
        const P0 = addr(0), P8 = addr(8);
        const theirs = [
          { address: F, buy: 0, sell: 100 * M, edge: -7 * M },            // 和 F 的那一批: 已经画过
          { address: addr(20), buy: 40 * M, sell: 0, edge: 1 * M, last: 3000 },   // P0 从它那买: P0 右边一列
          { address: addr(21), buy: 0, sell: 60 * M, edge: -2 * M, last: 3100 },  // P0 卖给它: P0 左边一列(和 F 一列)
          { address: P8, buy: 15 * M, sell: 0, edge: 1 * M, last: 2500 },          // 已经在左边的 P8: 只连一条线
          { address: P0, buy: 1 * M, sell: 1 * M }                                 // P0 自成交: 不画
        ];
        const layers = [{ owner: F, rows }, { owner: P0, rows: theirs }];
        const graph = calc.flowGraph({ focus: F, layers, limit: 4 });
        const pick = (key) => graph.nodes.find((node) => node.key === key);
        const lines = graph.edges.filter((line) => line.owner === P0).map((line) => [short(line.from), short(line.to), line.cross, line.amount / M]);
        // P0 不在图上了(比如带它进来的那一层没有它): 它展开的那一层跳过
        const gone = calc.flowGraph({ focus: F, layers: [{ owner: F, rows: rows.filter((row) => row.address !== P0) }, { owner: P0, rows: theirs }], limit: 4 });
        // 同一个地址展开两次: 第二次不算
        const twice = calc.flowGraph({ focus: F, layers: layers.concat([{ owner: P0, rows: theirs }]), limit: 4 });
        output({ expanded: [pick(F).expanded, pick(P0).expanded, pick(addr(1)).expanded],
          added: graph.nodes.filter((node) => node.parent === P0).map((node) => [short(node.key), node.column, node.side, node.block]),
          lines, count: graph.edges.length, gone: gone.nodes.filter((node) => node.parent === P0).length + ':' + !!gone.nodes.find((node) => node.key === P0),
          twice: twice.edges.length });
    "#;
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["expanded"], json!([true, true, false]), "中间的和展开过的记着展开了");
    assert_eq!(found["added"], json!([["P21", 0, "in", 1], ["P20", 2, "out", 1]]), "付钱给 P0 的在它左边一列(和中间的一列), P0 付钱给的在右边再一列");
    assert_eq!(
        found["lines"],
        json!([["P0", "P8", true, 15], ["P21", "P0", false, 60], ["P0", "P20", false, 40]]),
        "P8 已经在图上: 只连一条线(cross); 和 F 的那一批不重画; P0 自成交不画"
    );
    assert_eq!(found["count"], json!(8 + 3), "F 那一层 8 条, P0 展开多 3 条");
    assert_eq!(found["gone"], json!("0:false"), "P0 不在图上了: 它展开的那一层跳过");
    assert_eq!(found["twice"], found["count"], "同一个地址展开两次: 第二次不算");
}

/// 摆位置: 中间的在 (0, 0); 第几列就是第几个列宽; 同一个本方带进来的从上往下挨着(间距固定), 这一块和本方对齐;
/// 一列里几块挤在一起就推开(不重叠), 中间那一列一直以它为准; 给了高度的方框照着加高。
#[test]
fn the_layout_stacks_each_column_around_its_owner() {
    let body = ROWS.to_string()
        + r#"
        const P0 = addr(0);
        const theirs = [{ address: addr(20), buy: 40 * M, sell: 0 }, { address: addr(21), buy: 0, sell: 60 * M }, { address: addr(22), buy: 0, sell: 50 * M }];
        const graph = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }, { owner: P0, rows: theirs }], limit: 4 });
        const at = calc.flowLayout(graph, { heights: new Map([[F, 120]]) });
        const box = (key) => { const b = at.get(key); return [b.x, b.y, b.w, b.h]; };
        const column = (c) => graph.nodes.filter((node) => node.column === c).map((node) => at.get(node.key)).sort((a, b) => a.y - b.y);
        const overlaps = [-1, 0, 1, 2].some((c) => { const list = column(c); return list.some((b, i) => i > 0 && list[i - 1].y + list[i - 1].h / 2 > b.y - b.h / 2); });
        const right = graph.nodes.filter((node) => node.parent === F && node.side === 'out').map((node) => at.get(node.key).y);
        output({ focus: box(F), p0: box(P0), right, left: graph.nodes.filter((node) => node.parent === F && node.side === 'in').map((node) => at.get(node.key).y),
          fromP0: graph.nodes.filter((node) => node.parent === P0).map((node) => [node.column, at.get(node.key).x, at.get(node.key).y]), overlaps });
    "#;
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["focus"], json!([0, 0, 204, 120]), "中间的在 (0, 0), 给了高度的照着加高");
    assert_eq!(found["p0"], json!([420, -124, 176, 46]), "右边一列在 x = 420, 第一个在最上面");
    assert_eq!(found["right"], json!([-124, -62, 0, 62, 124]), "右边一块 5 个(4 个 + 其余): 从上往下每个隔 62(46 高 + 16 空), 整块和中间的对齐");
    assert_eq!(found["left"], json!([-62, 0, 62]), "左边一块 3 个, 也和中间的对齐");
    assert_eq!(found["overlaps"], json!(false), "每一列里的方框都不重叠");
    let from_p0 = found["fromP0"].as_array().unwrap();
    assert_eq!(from_p0.len(), 3);
    // P0 卖给的两个在中间那一列(x = 0), 挤在中间那个地址上面, 不和它重叠; P0 从它那买的在 x = 840, 和 P0 一样高
    assert!(from_p0.iter().filter(|item| item[0] == 0).all(|item| item[1] == 0 && item[2].as_f64().unwrap() <= -60.0 - 23.0 - 16.0 + 0.5), "{from_p0:?}");
    assert!(from_p0.iter().any(|item| item[0] == 2 && item[1] == 840 && item[2] == -124), "{from_p0:?}");
}

/// 时间轴: 每条线一张卡片("其余 N 个"那条不算), 最后一笔成交晚的在前; 不知道时间的放最后; 一样晚的成交额大的在前。
#[test]
fn the_timeline_runs_from_latest_to_earliest() {
    let body = ROWS.to_string()
        + r#"
        rows.push({ address: addr(12), buy: 9 * M, sell: 0, edge: 1 * M, first: null, last: null });
        rows.push({ address: addr(13), buy: 12 * M, sell: 0, edge: 1 * M, first: 1100, last: 1100 });
        const graph = calc.flowGraph({ focus: F, layers: [{ owner: F, rows }], limit: 20 });
        output(calc.flowEvents(graph).map((line) => short(line.other) + '@' + line.last));
    "#;
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(
        found,
        json!(["P11@2000", "P7@1170", "P6@1160", "P5@1150", "P4@1140", "P3@1130", "P2@1120", "P1@1110", "P0@1100", "P13@1100", "P10@960", "P9@959", "P8@958", "P12@null"]),
        "从晚到早; 一样晚的(1100)成交额大的在前; 不知道时间的放最后"
    );
}

/// 三个地方的数换成流向图的行: 一轮的对手方(时间从距开盘几秒换成 Unix 秒, 卖出 = 吃单 + 挂单 − 买入);
/// 实时的(结算了用实际的输赢: Up 赢用若涨、Down 赢用若跌、平局各一半; 没结算的输赢是 null, 带着若涨 / 若跌)。
#[test]
fn round_and_live_replies_become_rows() {
    let body = r#"
        const calc = PB.calc, M = 1e6;
        const round = calc.flowRoundRows({ start: 1000, fields: ['address', 'fills', 'taker_usd', 'maker_usd', 'buy_usd', 'shares', 'edge', 't_first', 't_last'],
          rows: [['0xab', 2, 30 * M, 10 * M, 25 * M, 80 * M, 4 * M, -20, 70]] });
        const fields = ['address', 'fills', 'taker_usd', 'maker_usd', 'buy_usd', 'sell_usd', 'shares', 'if_a', 'if_b', 't_first', 't_last'];
        const line = ['0xcd', 3, 120 * M, 30 * M, 100 * M, 50 * M, 300 * M, 60 * M, -90 * M, 10, 120];
        const live = (win) => calc.flowLiveRows({ round: { start: 2000 }, win, fields, rows: [line] })[0];
        output({ round, open: live(null), up: live(0).edge / M, down: live(1).edge / M, tie: live(2).edge / M, nothing: calc.flowRoundRows(null) });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let m = 1_000_000_i64;
    assert_eq!(
        found["round"],
        json!([{"address": "0xab", "buy": 25 * m, "sell": 15 * m, "shares": 80 * m, "fills": 2, "taker": 30 * m, "maker": 10 * m, "rounds": 1, "edge": 4 * m, "first": 980, "last": 1070}]),
        "一轮的: 卖出 = 30 + 10 − 25; 开盘前 20 秒的第一笔是 980"
    );
    let open = &found["open"];
    assert_eq!(
        json!([open["buy"], open["sell"], open["ifUp"], open["ifDown"], open["edge"], open["first"], open["last"]]),
        json!([100 * m, 50 * m, 60 * m, -90 * m, null, 2010, 2120]),
        "实时没结算: 输赢是 null, 带着若涨 / 若跌"
    );
    assert_eq!(json!([found["up"], found["down"], found["tie"]]), json!([60, -90, -15]), "结算了: Up 赢用若涨, Down 赢用若跌, 平局各一半");
    assert_eq!(found["nothing"], json!([]));
}

/// 页面的接法: 新的脚本在页面里登记了(离线快照也照这个清单打包); 对手方页有"资金流向图"卡片, 这一轮的对手方有"流向图"标签,
/// 实时对手方能换着看表格和流向图; 导出图片用英文文件名(带中文的文件名有的浏览器存成"download"); 不用 innerHTML。
#[test]
fn page_glue_for_the_flow_graph_is_in_place() {
    assert!(embedded("index.html").contains("<script src=\"js/ui.js\"></script>\n<script src=\"js/flow.js\"></script>\n"));
    let flow = embedded("js/flow.js");
    for line in [
        "  flow.create = function (options) {",
        "      graph = calc.flowGraph({ focus: focus, layers: state.layers, limit: state.limit, limits: state.limits, rank: state.rank });",
        "      at = calc.flowLayout(graph, Object.assign({ heights: heights() }, size));",
        "      if (!(event.ctrlKey || event.metaKey || state.max)) { flash('按住 Ctrl(Mac 上 ⌘)再滚轮缩放'); return; }",
        "      var text = new XMLSerializer().serializeToString(clone), name = (options.file || 'flow') + '.png';",
        "      image.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(text);",
    ] {
        assert!(flow.contains(line), "flow.js 里没有这一句: {line}");
    }
    let versus = embedded("js/versus.js");
    for line in [
        "        flowCard = ui.card('资金流向图', '它和对手之间钱往哪边走: 左边的付钱给它(它卖给对方), 右边的收了它的钱(它从对方买) · 线越粗成交额越大, 颜色是它赢还是输', body);",
        "      expand: function (address, progress) { return loadPeers(address, current.dates, progress, function () { return view.root.isConnected; }); },",
        "      file: 'predict-flow-' + PB.fileTag() + current.address.slice(0, 10) + '-' + range.dates[0] + (multi ? '_' + end : '')",
        "        var first = at.first == null ? null : row[at.first];",
    ] {
        assert!(versus.contains(line), "versus.js 里没有这一句: {line}");
    }
    let address = embedded("js/address.js");
    assert!(address.contains("        { value: 'flow', label: '流向图', title: '它和对手之间钱往哪边走、什么时候成交的; 点对手旁边的 + 再展开它这一轮的对手方' }], roundPart, function (value) {"));
    assert!(address.contains("      rows: calc.flowRoundRows(reply),"));
    let live = embedded("js/live.js");
    assert!(live.contains("        var flowKey = String(reply.address).toLowerCase() + '|' + round.start, flowRows = PB.calc.flowLiveRows(reply);"));
    assert!(live.contains("            expand: function (other) { return PB.source.livePeers(other, whichRound).then(function (theirs) { return PB.calc.flowLiveRows(theirs); }); },"));
    for (name, text) in [("flow.js", &flow), ("versus.js", &versus), ("address.js", &address), ("live.js", &live)] {
        assert!(!text.contains("innerHTML"), "{name} 不用 innerHTML");
        assert!(!text.contains("'资金流向-'"), "{name}: 导出的文件名不带中文");
    }
    let css = embedded("app.css");
    assert!(css.contains(".flow.is-max .flow-stage { flex: 1 1 auto; height: auto !important; min-height: 320px; }"));
    assert!(css.contains("html.flow-max .addr-card, html.flow-max .popover { z-index: 96; }"));
}

/// 对手方一天的合计最后多了一列 first(最早一笔成交的时间), 加在最后, 以前各列的位置不动。
#[test]
fn a_day_of_counterparties_also_says_when_they_first_traded() {
    let fields: Vec<Value> = crate::web::versus_fields().into_iter().map(Value::from).collect();
    assert_eq!(fields[fields.len() - 2..], [json!("last"), json!("first")]);
    assert_eq!(fields[..2], [json!("address"), json!("rounds")]);
}
