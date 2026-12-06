//! 体验审查里的几处: 导出写明有数据的天数、文件名带着市场; 方向榜的押中 / 有效次数和门槛; 对手方后退回来表格还在;
//! "回到策略"回到策略页本身; 策略页的统计范围记在标签页里。第二批: 按名字找地址、排行榜首屏、表头吸顶这些写法。全是造的数据。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 全部地址的导出: 看板说了几天有数据(counted)就照实写: 请求几天、有数据几天、没有数据几天、读不出来几天(以前写成
/// "实际计入 30 / 30 天", 没有数据的日子也算进去了)。文件名里的市场: 只管一个市场时不写; 管着几个时每个市场都写
/// (BTC-5m、BTC-15m、ETH-5m); 快照里只有一个市场, 不是 BTC 5 分钟的也写上。
#[test]
fn exports_name_the_market_and_the_days_with_data() {
    let body = r#"
        PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 28800 };
        PB.now = () => 1796313600;
        const notes = PB.rangeNotes({ dates: PB.dates.list('2026-12-06', 30), failed: [{ date: '2026-12-01', error: '读不出来' }], days: [], counted: 2 }).notes;
        const plain = PB.rangeNotes({ dates: ['2026-12-05', '2026-12-06'], failed: [], days: [] }).notes;
        const tags = [];
        const btc = { series: 'btc-updown-5m', label: 'BTC 5 分钟', symbol: 'BTC', interval: 300 };
        PB.meta.market = btc;
        PB.meta.markets = [btc];
        tags.push(PB.fileTag());
        PB.meta.markets = [btc, { series: 'eth-updown-5m', label: 'ETH 5 分钟' }];
        tags.push(PB.fileTag());
        PB.meta.market = { series: 'btc-updown-15m', label: 'BTC 15 分钟', symbol: 'BTC', interval: 900 };
        tags.push(PB.fileTag());
        PB.meta = { snapshot: true, market: { series: 'eth-updown-5m', symbol: 'ETH', interval: 300 }, markets: [{ series: 'eth-updown-5m' }] };
        tags.push(PB.fileTag());
        PB.meta.market = btc;
        tags.push(PB.fileTag());
        output({ counted: notes.filter((note) => note[0] === '实际计入')[0], plain: plain.filter((note) => note[0] === '实际计入')[0],
          tags, spans: [300, 900, 3600, 45].map(PB.shortSpan) });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["counted"], json!(["实际计入", "请求 30 天: 有数据 2 天、没有数据 27 天、读不出来 1 天"]));
    assert_eq!(found["plain"], json!(["实际计入", "2 / 2 天"]), "不知道几天有数据的(排行榜这些, 另写着哪几天没有数据)照旧");
    assert_eq!(found["tags"], json!(["", "BTC-5m-", "BTC-15m-", "ETH-5m-", ""]));
    assert_eq!(found["spans"], json!(["5m", "15m", "1h", "45s"]));
}

/// 这一批几处改动的写法。界面另用无头浏览器实际走过(造的数据): 方向榜、导出窗口、对手方后退、回到策略、策略页的范围、
/// 单轮复盘页换市场。
#[test]
fn page_glue_for_the_first_ux_batch_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    // 对手方: 按返回键回来时数据是现成的, 表格在页面挂上去之前就要画好
    expect("js/versus.js", &["    function redrawTable() { if (self.merged) drawTable(table, current, self.merged, range, ctx); }"]);
    // 方向榜: 门槛按有效方向的次数; 单元格写着押中几次 / 有效几次; 手机上正在排的那一列挪到地址后面
    expect(
        "js/board.js",
        &[
            "    { key: 'direction', label: '方向榜', sort: 'dirRate', dir: 'desc', minRounds: 0, minDir: 30, minVolume: 0, tip: '至少 30 轮押了方向(买得多的一边), 按方向胜率排: 找方向判断准的地址' },",
            "        if (state.minDir && !(row[R.dir_rounds] >= state.minDir)) return false;",
            "        return rate == null ? '–' : h('span', null, fmt.pct(rate), h('small', { class: 'muted dir-count' }, ' ' + fmt.int(r[R.dir_wins]) + '/' + fmt.int(r[R.dir_rounds])));",
            "    if (state.minDir !== (base.minDir || 0)) out.dirs = state.minDir;",
            "      if (sortAt > 2) tableColumns.splice(2, 0, tableColumns.splice(sortAt, 1)[0]);",
        ],
    );
    // 导出全部地址: 默认按这一页的日期; 窗口里写请求几天、有数据几天
    expect(
        "js/guide.js",
        &[
            "    var choice = page ? 'page' : exportState.days;",
            "      var end = choice === 'page' ? page.end : null, days = choice === 'page' ? page.days : exportState.days;",
            "      var info = PB.rangeNotes({ dates: PB.dates.list(reply.end, reply.days), failed: reply.failed || [], days: [], counted: reply.counted }, [",
        ],
    );
    // 策略页: 统计范围记在标签页里; 回放连看几轮以后"回到策略"一起退回去
    expect("js/strategy.js", &["  var state = Object.assign(savedRange(), { mode: 'ret' });", "        state.days, function (count) { state.days = +count; saveRange(); ctx.reload(); }, '统计几天'),"]);
    expect("js/app.js", &["  PB.go = function (path, patch) {\n    var parsed = parseHash('#' + path), from = { key: entryKey, view: route.view, arg: route.arg };"]);
}

/// 填地址的输入框(对手方页的查找、实时监控里看谁的对手方)回车时框里写的可能是名字: 完整地址直接用; 备注名、昵称一模一样
/// (不分大小写)的只有一个就是它; 没有一模一样的, 名字里带着这几个字的只有一个也算; 对不上或者好几个都对得上, 写明白。
#[test]
fn names_and_remarks_find_an_address() {
    let body = r#"
        const P = '0x' + 'd4'.repeat(20), FAR = '0x' + 'f6'.repeat(20), A = '0x' + 'a1'.repeat(20), Y = '0x' + 'c3'.repeat(20);
        PB.remarks.load({ [P]: '测试对家', [Y]: 'alpha' });
        PB.names.set(A, 'alpha-trader');
        PB.names.set(FAR, 'Zeta-Far');
        PB.names.set(P, '测试对家');
        PB.names.set('0x' + 'b2'.repeat(20), '');
        const find = (text) => { const got = PB.data.findAddress(text); return got.address || got.error; };
        output([
          find('  0x' + 'E5'.repeat(20) + ' '), find(''), find('测试对家'), find('zeta-far'), find('zeta'),
          find('alpha'), find('alph'), find('nobody'), find('测试'), find('0x12')
        ]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let p = format!("0x{}", "d4".repeat(20));
    let far = format!("0x{}", "f6".repeat(20));
    let y = format!("0x{}", "c3".repeat(20));
    assert_eq!(
        found,
        json!([
            format!("0x{}", "E5".repeat(20)),
            "先填一个地址, 或者备注名、昵称",
            p,
            far,
            far,
            y,
            "有 2 个地址的名字里有\"alph\", 从下拉里选一个",
            "没找到叫\"nobody\"的地址; 也可以粘贴完整的 0x 地址",
            p,
            "地址应当是 0x 开头、后面 40 位十六进制字符(这里是 2 位); 也可以填备注名、昵称"
        ]),
        "完整地址照写的用; 备注名和昵称都叫\"测试对家\"的是同一个地址, 只算一次; 一模一样的名字优先于带着这几个字的; 位数不对的地址说格式"
    );
}

/// 第二批的写法。界面另用无头浏览器实际走过(造的数据, 1280 宽和手机): 跳到榜单、手机上市场概况连指标卡默认收起、
/// 筛选收在"筛选"后面、这一天没有数据时的提示、长表格表头吸顶(横着滑也对得上)、"谁在赚钱"在 1280 宽放得下、
/// 搜索和查找认昵称和备注名、地址卡片上的"查看对手方"。
#[test]
fn page_glue_for_the_second_ux_batch_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/board.js",
        &[
            "  var overviewOpen = phoneScreen() ? overviewPhone : overviewWide;",
            "    return phone ? [head, kpis, box] : [kpis, head, box];",
            "      kpis.classList.toggle('hidden', phone && !overviewOpen);",
            "    var jump = h('button', { class: 'btn small jump-list', type: 'button', title: '跳过上面的图, 直接看榜单' }, '跳到榜单 ↓');",
            "      if (days[i].date < first && days[i].settled > 0) { found = days[i].date; break; }",
            "      columns: tableColumns, rows: slice, offset: from, stickyHead: true,",
            "    if (left) holder.querySelector('.table-wrap').scrollLeft = left;",
            "    page.filters.classList.toggle('folded', !filtersOpen);",
            "    return [h('div', { class: 'cols-main overview-cols' }, distribution, who), drawTrend(range)];",
        ],
    );
    expect(
        "js/ui.js",
        &[
            "    return h('div', { class: 'table-wrap sticky-head' }, table);",
            "      float = h('div', { class: 'float-head', 'aria-hidden': 'true' }, h('table', { class: 'tbl' }, head.cloneNode(true)));",
            "  document.addEventListener('scroll', scheduleHeads, { capture: true, passive: true });",
            "    var peers = PB.meta && PB.meta.snapshot ? null : PB.link('/versus/' + address, { class: 'act', title: '看它的成交都是和谁做的' }, '查看对手方');",
            "    return { input: input, list: list, resolve: function () { return PB.data.findAddress(input.value); } };",
        ],
    );
    expect("js/versus.js", &["      h('div', { class: 'lookup' }, input, picker.list, button,", "      rows: slice, offset: from, stickyHead: true,"]);
    expect("js/live.js", &["      h('div', { class: 'addr-row peer-find' }, input, picker.list, find, tabs),", "      var got = picker.resolve();"]);
    expect(
        "js/app.js",
        &["      var view = PB.views[route.view], range = view && view.usesRange ? PB.currentRange : null;", "        var outside = range ? '昵称 · 不在这一页的日期里' : '昵称';"],
    );
    expect("js/watch.js", &["sort: { key: state.sort, dir: state.dir }, stickyHead: true,"]);
    expect("js/address.js", &["sort: { key: state.sort, dir: state.dir }, stickyHead: true,"]);
    let css = embedded("app.css");
    for line in [
        "@media (min-width: 1101px) { .cols-main.overview-cols { grid-template-columns: minmax(0, 1.35fr) minmax(430px, 1fr); } }",
        ".float-head { position: fixed; z-index: 20; overflow: hidden;",
        "  .toolbar.filters.folded { display: none; }",
        "  .board-head .sub { order: 3; flex-basis: 100%; }",
    ] {
        assert!(css.contains(line), "app.css 里没有这一句: {line}");
    }
}
