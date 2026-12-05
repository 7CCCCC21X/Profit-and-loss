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
        ],
    );
    expect("js/util.js", &["    var done = function (ok) { PB.toast(ok ? note || '已复制' : '复制失败, 请手动选中复制', ok ? '' : 'bad'); return ok; };"]);
    let style = embedded("app.css");
    for line in [".live-status {", ".flow-row {", ".live-cols > .stack { display: contents; }", ".live-chart { order: 1; } .live-book { order: 2; }"] {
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
        "      peers = rows.filter(function (row) { return !row.self; }).map(function (row) { return row.address; });",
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
        "      if (list.length && PB.download(fileName('addresses', 'txt'), list.join('\\n') + '\\n', 'text/plain;charset=utf-8')) {",
        "      if (list.length) PB.copy(list.join('\\n'), '已复制 ' + fmt.int(list.length) + ' 个地址, 一行一个');",
        "      h('div', { class: 'row' }, allTxtButton, allCopyButton, h('span', { class: 'note' }, '只有地址, 一行一个, 参与轮数多的在前')),",
    ] {
        assert!(guide.contains(line), "guide.js 里没有这一句: {line}");
    }
    let board = embedded("js/board.js");
    assert!(board.contains("      if (everyoneButton) everyoneButton.addEventListener('click', function () { PB.openAddressExport(); });"));
    assert!(board.contains("columnMenu, everyoneButton, exportButton);"));
    assert!(!guide.contains("innerHTML") && !board.contains("innerHTML"));
}

/// 版本: 顶栏(窄屏收起)、页脚、"设置"里都写着; 开着的页面发现看板换了新版本(/api/status 里的 id 变了)就提示刷新。
#[test]
fn page_glue_for_the_version_is_in_place() {
    let app = embedded("js/app.js");
    for line in [
        "        h('small', { class: 'build-tag', title: versionLine() }, versionTag())),",
        "    nodes.foot = h('footer', { class: 'app-foot' }, ((PB.meta.snapshot ? '离线快照, 生成它的看板' : 'BTC 5 分钟盈亏看板') + ' · ' + versionLine()).split(' · ').map(function (part, i) {",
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
        "      holder.appendChild(ui.table({ columns: columns, rows: rows.slice(0, PEERS_SHOWN) }));",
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
