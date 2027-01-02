//! 实时监控的排版(顶上一行、两栏各自往下排、手机上合成一栏时订单簿挪到走势图后面、观察的地址三页换着看)和
//! 对手方页的一键复制地址: 页面上这几处的写法。界面另用无头浏览器实际走过(全是造的数据)。

use super::page::embedded;

#[test]
fn page_glue_for_live_layout_and_copying_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/live.js",
        &[
            "      parts.box.appendChild(parts.hero);",
            "        h('div', { class: 'stack' }, chartCard, flowsCard, who),",
            "        h('div', { class: 'stack' }, bookBox, fillsCard)));",
            "        panes[tab.value].classList.toggle('hidden', tab.value !== state.who);",
            "      return h('div', { class: 'flow-row', title: hint }, h('span', { class: 'what' }, title), slimBar(a, b, 'Up', 'Down'), h('span', { class: 'figure' }, figure));",
            "    var how = h('span', { title: fill.maker ? '它挂的单被别人吃掉了' : '它主动吃掉了别人挂的单' }, fill.maker ? '挂单' : '吃单');",
        ],
    );
    expect(
        "js/versus.js",
        &[
            "      copy.addEventListener('click', function () { copyAddresses(all, what); });",
            "      var rows = listRows(self.merged).filter(function (item) { return !item.self; });",
            "    PB.copy(items.map(function (item) { return item.address; }).join('\\n'), '已复制 ' + fmt.int(items.length) + ' 个' + what + '的地址, 一行一个');",
            "class: 'rank-pick-cb'",
            "rank-copy-picked",
            "copyAddresses(picked, '已选的' + what);",
        ],
    );
    expect("js/util.js", &["    var done = function (ok) { PB.toast(ok ? note || '已复制' : '复制失败, 请手动选中复制', ok ? '' : 'bad'); return ok; };"]);
    let style = embedded("app.css");
    for line in [".live-status {", ".flow-row {", ".live-cols > .stack { display: contents; }", ".live-chart { order: 1; } .live-flows { order: 2; } .live-who { order: 3; } .live-book { order: 4; }", ".rank-pick-cb {", ".rank-row.is-picked {"] {
        assert!(style.contains(line), "app.css 里没有 {line}");
    }
}

/// 地址页逐轮明细里的"对手方": 每一轮一个按钮(离线快照里不给), 问的是只看这一轮的对手方; 页面上这几处的写法。
#[test]
fn page_glue_for_round_counterparties_is_in_place() {
    let address = embedded("js/address.js");
    for line in [
        "    ].concat(PB.meta.snapshot ? [] : [{",
        "        button.addEventListener('click', function () { openRoundPeers(state.address, i, range); });",
        "      PB.source.versusRound(item.start, address).then(function (reply) {",
        "        if (reply.pending > 0 && tries++ < ROUND_PEER_TRIES) {",
        // 默认按份额从多到少; 点表头换一列、再点倒过来; 复制的地址和表格现在的顺序一样
        "      var sort = { key: 'shares', dir: 'desc' }, tableBox = h('div');",
        "        var sorted = calc.sortPeers(rows, sort.key, sort.dir);",
        "        peers = sorted.filter(function (row) { return !row.self; }).map(function (row) { return row.address; });",
        "          onSort: function (key) { sort = calc.nextPeerSort(sort, key); drawTable(); }",
        "            { key: 'shares', title: '份额', sort: true, tip: '它和这个对手在这一轮成交了多少份(每份结算时值 1 USDT 或 0)', cell: function (row) { return fmt.usd(row.shares, 0); } },",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    assert!(!address.contains("innerHTML"));
    let data = embedded("js/data.js");
    assert!(data.contains("      versusRound: function (start, address) { return request('/api/versus?address=' + address + '&start=' + start); },"));
    assert!(data.contains("      versusRound: function () { return Promise.reject(new Error('快照是离线文件, 里面没有对手方数据。请运行 predict web 查看。')); },"));
}

/// 导出玩过的全部地址(去重): 导出窗口"全部地址"里可以下载 TXT、复制(一行一个); 排行榜工具栏有入口(离线快照里不给)。
#[test]
fn page_glue_for_exporting_every_address_is_in_place() {
    let guide = embedded("js/guide.js");
    for line in [
        "    function allAddresses() { return current ? current.rows.map(function (row) { return row.address; }) : []; }",
        "      if (list.length && PB.download(txtName('addresses'), list.join('\\n') + '\\n', 'text/plain;charset=utf-8')) {",
        // 有日子没读出来: TXT 写不了说明, 文件名和 CSV 一样加 -partial
        "    function txtName(kind) { return PB.partialName(fileName(kind, 'txt'), (current.reply.failed || []).length > 0); }",
        "      if (list.length) PB.copy(list.join('\\n'), '已复制 ' + fmt.int(list.length) + ' 个地址, 一行一个');",
        "      h('div', { class: 'row' }, allTxtButton, allCopyButton, h('span', { class: 'note' }, '只有地址, 一行一个, 参与轮数多的在前')),",
    ] {
        assert!(guide.contains(line), "guide.js 里没有这一句: {line}");
    }
    let board = embedded("js/board.js");
    // 从排行榜打开: 带上这一页的日期范围(窗口里默认按它算)
    assert!(board.contains("      if (everyoneButton) everyoneButton.addEventListener('click', function () { PB.openAddressExport({ end: range.dates[range.dates.length - 1], days: range.dates.length }); });"));
    assert!(board.contains("columnMenu, everyoneButton, exportButton);"));
    assert!(!guide.contains("innerHTML") && !board.contains("innerHTML"));
}

/// 版本: 顶栏(窄屏收起)、页脚、"设置"里都写着; 开着的页面发现看板换了新版本(/api/status 里的 id 变了)就提示刷新。
#[test]
fn page_glue_for_the_version_is_in_place() {
    let app = embedded("js/app.js");
    for line in [
        "    var tag = h('small', { class: 'build-tag', title: versionLine() }, versionTag());",
        "    nodes.foot = h('footer', { class: 'app-foot' }, ((PB.meta.snapshot ? PB.marketLabel() + ' · 离线快照, 生成它的看板' : PB.marketLabel() + '盈亏看板') + ' · ' + versionLine()).split(' · ').map(function (part, i) {",
        "      return [i ? ' · ' : null, h('span', null, part)];",
        "    return 'v' + PB.meta.version + (build.commit ? ' · ' + build.commit : '');",
        "    if (build.time > 0) parts.push(fmt.dateTime(build.time, PB.meta.utcOffset || 0) + ' 构建');",
        "    var running = PB.status.build, mine = meta.build && meta.build.id;",
        "    if (!meta.snapshot && running && mine && running !== mine) {",
        "      reload.addEventListener('click', function () { window.location.reload(); });",
        "      '数据来自 Predict.fun 接口 · ' + PB.meta.series + ' · 按 ' + PB.meta.timezone + ' 划分每一天 · ' + versionLine()));",
    ] {
        assert!(app.contains(line), "app.js 里没有这一句: {line}");
    }
    assert!(!app.contains("innerHTML"));
    let style = embedded("app.css");
    assert!(style.contains(".brand .build-tag {") && style.contains("  .brand .build-tag { display: none; }") && style.contains(".app-foot {"));
}

/// 实时监控里的对手方: 持仓表(这一轮 / 上一轮)每行的"对手方"、成交动态里的"全部对手"、卡片右上角的"查对手方…";
/// 弹窗问的是 /api/livepeers, 开着时每几秒更新, 看着的那一轮收盘了接着看它。界面另用无头浏览器实际走过(全是造的数据)。
#[test]
fn page_glue_for_live_counterparties_is_in_place() {
    let live = embedded("js/live.js");
    for line in [
        "      button.addEventListener('click', function () { openPeers(p.address, which); });",
        "    box.appendChild(ui.table({ columns: positionColumns(round.win, 'now'), rows: positions, onRow: function (position) { PB.go('/address/' + position.address); } }));",
        "    box.appendChild(ui.table({ columns: positionColumns(prev.win == null ? null : prev.win, 'prev'), rows: positions, onRow: function (position) { PB.go('/address/' + position.address); } }));",
        "    all.addEventListener('click', function () { openPeers(fill.address, 'now'); });",
        "    find.addEventListener('click', function () { openPeers('', state.who === 'prev' ? 'prev' : 'now'); });",
        "      PB.source.livePeers(view.address, view.round).then(function (reply) {",
        "        if (view.round === 'now' && view.start != null && reply.round && reply.round.start !== view.start) {",
        "        var again = reply.enabled !== false && !(reply.round && reply.win != null);",
        "        row.edge = win === 0 ? row.ifA : win === 1 ? row.ifB : win === 2 ? (row.ifA + row.ifB) / 2 : null;",
        "    var view = { address: address || '', round: which === 'prev' ? 'prev' : 'now', start: null, serial: 0, timer: null, followed: false, sort: { key: 'shares', dir: 'desc' } };",
        "        var sorted = PB.calc.sortPeers(rows, key, view.sort.dir);",
        "        PB.clear(tableBox).appendChild(ui.table({ columns: columns, rows: sorted.slice(0, PEERS_SHOWN), sort: { key: key, dir: view.sort.dir },",
    ] {
        assert!(live.contains(line), "live.js 里没有这一句: {line}");
    }
    assert!(!live.contains("innerHTML"));
    let data = embedded("js/data.js");
    assert!(data.contains("      livePeers: function (address, round) { return request('/api/livepeers?address=' + address + '&round=' + (round === 'prev' ? 'prev' : 'now')); },"));
    assert!(data.contains("      livePeers: function () { return ok({ enabled: false, round: null }); },"));
    let style = embedded("app.css");
    assert!(style.contains(".peer-find { display: flex;") && style.contains(".live-peers-head { display: flex;") && style.contains("  .fill-row .peer { flex-wrap: wrap; row-gap: 2px; }"));
}

/// 一轮的对手方怎么排: 默认份额从多到少; 换一列先从大到小, 再点倒过来; 一样大的按成交额、再按地址, 每次排出来都一样。
#[test]
fn round_counterparties_sort_by_shares_by_default() {
    let body = r#"
        const row = (address, shares, edge, usd, first) => ({ address, shares, edge, ifA: edge, ifB: -edge, usd, fills: 1, taker: usd / 2, buy: usd, sell: 0, first });
        const rows = [row('0xb2', 300, -5, 100, -30), row('0xa1', 900, 12, 400, 10), row('0xc3', 300, 40, 150, -5), row('0xd4', 300, 40, 150, 20), row('0xe5', 50, null, 20, 0)];
        const order = (key, dir) => PB.calc.sortPeers(rows, key, dir).map((r) => r.address);
        let sort = { key: 'shares', dir: 'desc' };
        const clicks = [];
        for (const key of ['shares', 'shares', 'edge', 'edge', 'time']) { sort = PB.calc.nextPeerSort(sort, key); clicks.push(sort.key + ':' + sort.dir); }
        output({
          byShares: order('shares', 'desc'), fewestShares: order('shares', 'asc'), byDefault: order(undefined, 'desc'),
          byEdge: order('edge', 'desc'), worstFirst: order('edge', 'asc'), earliest: order('time', 'asc'),
          untouched: rows.map((r) => r.address), clicks, keys: PB.calc.PEER_SORTS
        });
    "#;
    let Some(found) = super::page::run_node(&super::page::page(body), &serde_json::json!({})) else {
        return;
    };
    // 份额一样(300)的三个: 成交额大的在前(150 > 100), 再一样就按地址
    assert_eq!(found["byShares"], serde_json::json!(["0xa1", "0xc3", "0xd4", "0xb2", "0xe5"]));
    assert_eq!(found["fewestShares"], serde_json::json!(["0xe5", "0xc3", "0xd4", "0xb2", "0xa1"]));
    assert_eq!(found["byDefault"], found["byShares"]); // 不认识的列按份额排
    // 输赢: 没有数的(还没结算之类)排在最后(从大到小时)/ 最前(从小到大时)
    assert_eq!(found["byEdge"], serde_json::json!(["0xc3", "0xd4", "0xa1", "0xb2", "0xe5"]));
    assert_eq!(found["worstFirst"], serde_json::json!(["0xe5", "0xb2", "0xa1", "0xc3", "0xd4"]));
    assert_eq!(found["earliest"], serde_json::json!(["0xb2", "0xc3", "0xe5", "0xa1", "0xd4"]));
    assert_eq!(found["untouched"], serde_json::json!(["0xb2", "0xa1", "0xc3", "0xd4", "0xe5"])); // 原来的数组不动
    // 点表头: 正在排的那一列倒过来, 换一列先从大到小
    assert_eq!(found["clicks"], serde_json::json!(["shares:asc", "shares:desc", "edge:desc", "edge:asc", "time:desc"]));
    assert_eq!(found["keys"], serde_json::json!(["shares", "edge", "ifA", "ifB", "usd", "fills", "taker", "buy", "sell", "time"]));
}
