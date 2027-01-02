//! 体验审查里的几处: 导出写明有数据的天数、文件名带着市场; 方向榜的押中 / 有效次数和门槛; 对手方后退回来表格还在;
//! "回到策略"回到策略页本身; 策略页的统计范围记在标签页里。第二批: 按名字找地址、排行榜首屏、表头吸顶这些写法。全是造的数据。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node, script_file};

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
    expect("js/versus.js", &["    function redrawTable() { if (self.merged) { drawTable(table, current, self.merged, range, ctx); syncFlow(); } }"]);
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
    // 策略页: 统计范围记在标签页里(选着的那一档再点一次也重新取: 这一页不会自己更新); 回放连看几轮以后"回到策略"一起退回去
    expect("js/strategy.js", &["  var state = Object.assign(savedRange(), { mode: 'ret' });", "      rolling() ? rolling() + 'h' : state.days, function (value) { use(value === '24h' ? { hours: 24 } : { days: +value }); }, '统计几天', true),"]);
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
            "  var overviewOpen = ui.phoneScreen() ? overviewPhone : overviewWide;",
            "      parts: phone ? [head, kpis, box] : [kpis, head, box], ask: ask,",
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
    expect("js/live.js", &["      h('div', { class: 'addr-row peer-find' }, input, picker.list, find, tabs, modes),", "      var got = picker.resolve();"]);
    expect(
        "js/app.js",
        &["        var view = PB.views[route.view], range = view && view.usesRange ? PB.currentRange : null;"],
    );
    expect("js/data.js", &["away = range && !listed && !options.partial;", "away ? '昵称 · 不在这一页的日期里' : '昵称'"]);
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

/// 第三批: 策略页的结论照看到的数说。"多早能看出结果"里中间高两头低的说"中段最高, 末段比首段高 10 个百分点"(以前只比首尾,
/// 50% → 90% → 60% 说成越来越高); 连着 3 轮以后 19 次全反转的照实写"样本内 19/19 次反转", 注明样本少(以前一处写反转赚 +96%,
/// 另一处写押反转没有优势); 这段时间应有几轮(今天只算已经结束的, 没拉全的日子按一整天); 轮次复盘"标出连续"太碎时收起来。
#[test]
fn strategy_summary_says_what_it_saw() {
    let body = r#"
        const slot = (n, wins, price) => ({ n, wins, price: price * n });
        const names = ['盘前', '开盘 1:00 时', '开盘 3:00 时', '开盘 4:30 时'];
        const words = (points) => PB.calc.leadWords(PB.calc.leadTrend(points), names);
        const cell = (k, n, same) => ({ k, n, same, up: { n: 0, same: 0 }, down: { n: 0, same: 0 } });
        const streaks = (three, four) => [cell(1, 200, 100), cell(2, 90, 45), three, four || cell(4, 3, 3), cell(5, 1, 1)];
        const runs = (up, down, list) => ({ longest: { up, down }, list });
        const run = (win, length) => ({ win, length });
        const choppy = Array.from({ length: 30 }, (_, n) => run(n % 2, 2));
        output({
          words: [
            words([slot(40, 20, 0.60), slot(40, 36, 0.80), slot(40, 24, 0.65)]),
            words([slot(20, 15, 0.60), slot(20, 8, 0.68)]),
            words([slot(40, 24, 0.60), slot(40, 20, 0.60), slot(40, 28, 0.60)]),
            words([slot(100, 50, 0.6), slot(100, 70, 0.6), slot(100, 62, 0.6), slot(100, 80, 0.6)])
          ],
          streaks: [
            PB.calc.streakNote(streaks(cell(3, 19, 0))),
            PB.calc.streakNote(streaks(cell(3, 60, 15))),
            PB.calc.streakNote(streaks(cell(3, 40, 21), cell(4, 12, 12))),
            PB.calc.streakNote(streaks(cell(3, 40, 21))),
            PB.calc.streakNote([cell(1, 0, 0), cell(2, 0, 0), cell(3, 0, 0)])
          ],
          quiet: [
            PB.calc.quietRuns(runs(2, 2, choppy), 'longest', choppy),
            PB.calc.quietRuns(runs(7, 5, []), 'longest', [run(0, 7), run(1, 5)]),
            PB.calc.quietRuns(runs(5, 3, []), 'longest', Array.from({ length: 9 }, () => run(0, 5))),
            PB.calc.quietRuns(runs(7, 5, []), '4', Array.from({ length: 9 }, () => run(0, 4))),
            PB.calc.quietRuns(runs(1, 1, []), 'longest', [])
          ],
          expected: PB.calc.expectedRounds([
            { date: '2026-12-03', slots: 288, settled: 24, complete: false },
            { date: '2026-12-04', slots: 288, settled: 288, complete: true },
            { date: '2026-12-05', pending: true },
            { date: '2026-12-06', slots: 288, settled: 100, complete: false }
          ], (date) => ({ '2026-12-03': { ended: 288 }, '2026-12-06': { ended: 101 } })[date] || null)
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["words"],
        json!([
            {"rate": "中段最高(开盘 1:00 时), 末段比首段高 10 个百分点", "price": "中段最贵(开盘 1:00 时), 末段比首段贵 0.05"},
            {"rate": "反而越来越低(低了 35 个百分点)", "price": "越来越贵(贵了 0.08)"},
            {"rate": "中段最低(开盘 1:00 时), 末段比首段高 10 个百分点", "price": "差不多"},
            {"rate": "有起有落, 末段比首段高 30 个百分点", "price": "差不多"}
        ])
    );
    assert_eq!(
        found["streaks"],
        json!([
            "连着 3 轮同一边以后, 下一轮接着是这一边的 0%(19 次)。样本内一边倒的: 连着 3 轮以后 19/19 次反转 —— 次数不到 30, 样本较少, 不能当规律。",
            "连着 3 轮同一边以后, 下一轮接着是这一边的 25%(60 次)。连着 3 轮以后反过来的明显多(接着的 25%, 60 次)。",
            "连着 3 轮同一边以后, 下一轮接着是这一边的 53%(40 次)。样本内一边倒的: 连着 4 轮以后 12/12 次接着 —— 次数不到 30, 样本较少, 不能当规律。",
            "连着 3 轮同一边以后, 下一轮接着是这一边的 53%(40 次)。看不出连了几轮以后更容易反转或者接着。",
            null
        ]),
        "一边倒但次数少的照实写, 不说\"没有优势\"; 次数够的才说明显多"
    );
    assert_eq!(found["quiet"], json!([true, false, true, false, false]), "最长只连 2 轮、或者一样长的最长段超过 8 段: 收起来; 自己选的 ≥4 照常标");
    assert_eq!(found["expected"], json!(288 + 288 + 101), "没拉全的过去那天按一整天(只拿到 24 轮), 还在算的那天不算, 今天只算已经结束的");
}

/// 第三批的写法。界面另用无头浏览器实际走过(造的数据): 策略页的覆盖、中段最高、样本内几次里几次、"次数少"、顶上的直达、
/// 定价校准换看哪一项不跳、对比表点整行; 轮次复盘段太碎时收起; 地址页判断依据收起、定位条。
#[test]
fn page_glue_for_the_third_ux_batch_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/strategy.js",
        &[
            "    var thinCover = info.expected > 0 && total < info.expected * 0.9;",
            "        errors: days.filter(function (day) { return day.error; }).length, expected: calc.expectedRounds(days, reply.hours ? null : PB.dayInfo) };",
            "    var streakNote = calc.streakNote(stats.streaks);",
            "    ], state.mode, function (mode) { state.mode = mode; PB.clear(tableBox).appendChild(heatTable(analysis)); }, '显示什么');",
            "      onRow: function (row) { if (row !== picked) hooks.detail(data.results.indexOf(row)); }",
            "      head.appendChild(ui.jumpBar('跳到', [",
        ],
    );
    expect(
        "js/rounds.js",
        &[
            "        if (first && !quiet) first.appendChild(h('span', { class: 'run-len', 'aria-hidden': 'true' }, String(run.length)));",
            "        return { from: slotOf(run.from), to: slotOf(run.to), cls: run.win === 0 ? 'up' : 'down', label: quiet ? null : (run.win === 0 ? '涨 ' : '跌 ') + run.length, faint: quiet };",
            "    if (calc.quietRuns(runs, mode, chosen)) {",
        ],
    );
    expect("js/charts.js", &["        var cls = 'candle ' + item.cls + (bands.length && !faint && !inBand.has(index) ? ' dim' : '');"]);
    expect(
        "js/address.js",
        &[
            "    var checks = h('details', { class: 'help style-details' }, h('summary', null, '查看全部 ' + rows.length + ' 项判断依据'),",
            "    checks.open = styleOpen;",
            "        PB.clear(jumps).appendChild(ui.jumpBar('跳到这一页的', [",
        ],
    );
    expect("js/ui.js", &["  ui.jumpTo = function (node) {", "  ui.jumpBar = function (label, items, attrs) {"]);
    let css = embedded("app.css");
    for line in [".chart .run-band.faint { fill-opacity: 0.07; }", ".jump-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }"] {
        assert!(css.contains(line), "app.css 里没有这一句: {line}");
    }
}

/// 第四批的写法。界面另用无头浏览器实际走过(造的数据, 三个市场的看板): 逐小时明细按全部日期 / 指定日期 / 指定星期算、手机上四列和
/// "展开全部 24 小时"; 地址页"备注…"一个对话框; 观察列表写明各市场共用、地址那一栏不重复写备注名; 设置宽屏两栏; 提醒带着市场;
/// 试算边打字边算; 换页面收起上一页"填的不对"的提示。
#[test]
fn page_glue_for_the_fourth_ux_batch_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/address.js",
        &[
            "  function hourScopeOf(value, dates) {",
            "    if (phone) columns = columns.filter(function (item) { return ['hour', 'pnl', 'rounds', 'days'].indexOf(item.key) >= 0; });",
            "      onRow: function (sum) { onPick(sum.hour, true, scope.date, scope.day); },",
            "      var more = h('button', { class: 'btn small hour-all', type: 'button' }, trimmed ? '展开全部 24 小时' : '只看盈亏最大的 ' + TOP_HOURS + ' 个小时');",
            "    var notes = h('button', { class: 'btn small', type: 'button', title: '备注名(显示在各处的地址旁边)和观察备注, 一起改' }, '备注…');",
            "        PB.watch.add(address, '', text).then(function (ok) {",
        ],
    );
    expect(
        "js/watch.js",
        &[
            "    return severalMarkets() ? h('p', { class: 'note shared-note' }, '观察名单和备注各市场共用, 以下盈亏只计 ' + PB.marketLabel() + '。') : null;",
            "        return ui.address(entry.address, { name: nick && nick !== PB.remarkOf(entry.address) ? nick : '' });",
        ],
    );
    expect(
        "js/app.js",
        &[
            "    if (parsed.view !== route.view || parsed.arg !== route.arg) PB.clearPageToasts();",
            "    panel.classList.toggle('settings-two', wide);",
        ],
    );
    expect("js/alerts.js", &["  function tagged(title) { return (several() ? '[' + PB.marketLabel() + '] ' : '') + title; }"]);
    expect("js/util.js", &["  PB.toast = function (message, kind, keep, page) {", "  PB.clearPageToasts = function () {"]);
    expect("js/live.js", &["    spend.addEventListener('input', PB.debounce(function () {", "parts.bookHit, h('small', { class: 'muted' }, ' · 未含手续费')));"]);
    expect("js/versus.js", &["      if (got.error) { PB.toast(got.error, 'bad', 0, true); input.focus(); return; }"]);
    let css = embedded("app.css");
    for line in [
        ".popover.settings-two { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); column-gap: 18px; align-items: start; }",
        "  details.hour-table .table-wrap { max-height: none; }",
    ] {
        assert!(css.contains(line), "app.css 里没有这一句: {line}");
    }
}

/// 按成交价位的盈亏(地址页的卡片、一轮的对手方弹窗里"按价位"): 回答里的每一行换成对象(份数、金额照旧是百万分之一),
/// 买入的盈亏 = 结算时值 − 花了多少, 卖出的 = 收了多少 − 结算时值; 几天合在一起; 不分方向时 Up、Down 合成一行,
/// 轮数用看板给的"不分方向的轮数"(同一轮两边都有的只算一轮); 价位写成 0.49 / 0.485。
#[test]
fn price_levels_on_the_page() {
    let body = r#"
        const M = 1e6, fields = ['price', 'side', 'buy', 'rounds', 'fills', 'shares', 'usd', 'worth', 'taker'];
        const day1 = { levelFields: fields, levels: [[490, 0, 1, 1, 2, 100 * M, 49 * M, 100 * M, 0], [490, 1, 1, 1, 1, 20 * M, 9.8 * M, 0, 20 * M], [700, 0, 0, 1, 1, 10 * M, 7 * M, 10 * M, 10 * M]],
          levelRounds: [[700, 0, 1], [490, 1, 1]] };
        const day2 = { levelFields: fields, levels: [[490, 0, 1, 1, 1, 60 * M, 29.4 * M, 0, 0], [485, 1, 1, 1, 1, 40 * M, 19.4 * M, 40 * M, 0]], levelRounds: [[490, 1, 1], [485, 1, 1]] };
        const lists = [day1, day2].map(PB.calc.levelRows), rounds = [day1, day2].map(PB.calc.levelRounds);
        const pick = (row) => [PB.calc.levelPrice(row.price), row.side, row.buy, row.rounds, row.shares / M, Math.round(row.edge) / M];
        output({
          rows: lists[0].map(pick),
          split: PB.calc.mergeLevels(lists, false).map(pick),
          merged: PB.calc.mergeLevels(lists, true, rounds).map((row) => pick(row).concat([row.up / M, row.down / M])),
          empty: [PB.calc.levelRows({}), PB.calc.levelRows(null), PB.calc.mergeLevels([], true, [])]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["rows"], json!([["0.49", 0, true, 1, 100, 51], ["0.49", 1, true, 1, 20, -9.8], ["0.70", 0, false, 1, 10, -3]]), "卖出的 = 收了多少 − 结算时值");
    assert_eq!(
        found["split"],
        json!([
            ["0.70", 0, false, 1, 10, -3],
            ["0.49", 0, true, 2, 160, 21.6],
            ["0.49", 1, true, 1, 20, -9.8],
            ["0.485", 1, true, 1, 40, 20.6]
        ]),
        "价高的在前; 一样的价位买入在前、Up 在前; 两天的加起来"
    );
    assert_eq!(
        found["merged"],
        json!([["0.70", null, false, 1, 10, -3, 10, 0], ["0.49", null, true, 2, 180, 11.8, 160, 20], ["0.485", null, true, 1, 40, 20.6, 0, 40]]),
        "不分方向: 0.49 的 Up、Down 合成一行, 轮数按看板给的(第一天两边都在 0.49 成交, 只算一轮)"
    );
    assert_eq!(found["empty"], json!([[], [], []]));
}

/// 按价位的"预期对实际": 看板按天算好的(levelEv)几天合起来 —— 预期、方差是看板一轮一轮算好加起来的(开盘前买的按五五开, 开盘后买的按成交价),
/// 偏离几个 σ(σ = √方差), 每份的预期 / 实际, 平均每次(一轮一个方向)成交多少份, 两边都成交、只成交一边; 不分方向 / 分 Up、Down;
/// 只算挂单被吃到的; 旧看板没给的认得出来; 结论的说法(±2σ 以内算运气; 不到 30 轮的差得再多也只说样本少)、预期怎么算的说法。
#[test]
fn expected_against_actual_on_the_page() {
    let body = r#"
        const M = 1e6, fields = ['price', 'side', 'rounds', 'shares', 'usd', 'worth', 'sq', 'both', 'hedged', 'one', 'won', 'excess', 'ev', 'var', 'pre'];
        // 第一天和服务端测试里的一样; 第二天只有一轮: 0.45 两边各 30 份, Down 赢(配成 30 对 +3)
        const day1 = { levelEv: { fields, all: {
            merged: [[600, -1, 1, 100 * M, 60 * M, 100 * M, 10000, 0, 0, 1, 1, 40 * M, 0, 2400, 0], [500, -1, 2, 200 * M, 100 * M, 100 * M, 20000, 0, 0, 2, 1, 0, 0, 5000, 0],
              [450, -1, 2, 100 * M, 45 * M, 60 * M, 400, 2, 4 * M, 1, 1, 11 * M, 5 * M, 100, 2], [440, -1, 1, 40 * M, 17.6 * M, 0, 1600, 0, 0, 1, 0, -17.6 * M, 2.4 * M, 400, 1]],
            split: [[600, 0, 1, 100 * M, 60 * M, 100 * M, 10000, 0, 0, 1, 1, 40 * M, 0, 2400, 0], [500, 0, 2, 200 * M, 100 * M, 100 * M, 20000, 0, 0, 2, 1, 0, 0, 5000, 0],
              [450, 0, 2, 60 * M, 27 * M, 60 * M, 1800, 0, 0, 2, 2, 33 * M, 3 * M, 450, 2], [450, 1, 2, 40 * M, 18 * M, 0, 1000, 0, 0, 2, 0, -18 * M, 2 * M, 250, 2],
              [440, 0, 1, 40 * M, 17.6 * M, 0, 1600, 0, 0, 1, 0, -17.6 * M, 2.4 * M, 400, 1]],
            total: [-1, -1, 5, 440 * M, 222.6 * M, 260 * M, 52000, 2, 4 * M, 4, 2, 33.4 * M, 7.4 * M, 12900, 3] },
          maker: {
            merged: [[450, -1, 2, 100 * M, 45 * M, 60 * M, 400, 2, 4 * M, 1, 1, 11 * M, 5 * M, 100, 2], [440, -1, 1, 40 * M, 17.6 * M, 0, 1600, 0, 0, 1, 0, -17.6 * M, 2.4 * M, 400, 1]],
            split: [[450, 0, 2, 60 * M, 27 * M, 60 * M, 1800, 0, 0, 2, 2, 33 * M, 3 * M, 450, 2], [450, 1, 2, 40 * M, 18 * M, 0, 1000, 0, 0, 2, 0, -18 * M, 2 * M, 250, 2],
              [440, 0, 1, 40 * M, 17.6 * M, 0, 1600, 0, 0, 1, 0, -17.6 * M, 2.4 * M, 400, 1]],
            total: [-1, -1, 3, 140 * M, 62.6 * M, 60 * M, 2000, 2, 4 * M, 2, 1, -6.6 * M, 7.4 * M, 500, 3] } } };
        const both = { merged: [[450, -1, 1, 60 * M, 27 * M, 30 * M, 0, 1, 3 * M, 0, 0, 0, 3 * M, 0, 1]],
          split: [[450, 0, 1, 30 * M, 13.5 * M, 0, 900, 0, 0, 1, 0, -13.5 * M, 1.5 * M, 225, 1], [450, 1, 1, 30 * M, 13.5 * M, 30 * M, 900, 0, 0, 1, 1, 16.5 * M, 1.5 * M, 225, 1]],
          total: [-1, -1, 1, 60 * M, 27 * M, 30 * M, 0, 1, 3 * M, 0, 0, 0, 3 * M, 0, 1] };
        const day2 = { levelEv: { fields, all: both, maker: both } };
        const round = (value, digits) => value == null ? null : Math.round(value * Math.pow(10, digits)) / Math.pow(10, digits);
        const pick = (row) => [row.price == null ? null : PB.calc.levelPrice(row.price), row.side, row.rounds, row.shares / M, round(row.pnl / M, 4), round(row.ev / M, 4),
          round(row.diff / M, 4), round(row.sigma / M, 4), round(row.z, 4), round(row.perEv, 4), round(row.perPnl, 4), row.size == null ? null : round(row.size / M, 4),
          row.both, round(row.hedged / M, 4), row.one, row.won, round(row.winRate, 4)];
        const merged = PB.calc.levelEv([day1, day2], 'all', true), split = PB.calc.levelEv([day1, day2], 'all', false), maker = PB.calc.levelEv([day1, day2], 'maker', true);
        const verdict = (z, diff, rounds, sigma) => PB.calc.evVerdict({ z, diff: diff * M, rounds, sigma: sigma == null ? 1 : sigma });
        output({
          merged: merged.rows.map(pick), total: pick(merged.total), found: merged.found,
          split: split.rows.map(pick), maker: pick(maker.total),
          old: PB.calc.levelEv([{ levels: [] }, null], 'all', true),
          verdicts: [PB.calc.evVerdict(merged.total), verdict(-2.34, -150, 40), verdict(2.1, 80, 40), verdict(0.5, 0, 0), verdict(null, 0, 3, 0), verdict(1.2, 30, 40),
            verdict(-2.34, -150, 12), verdict(3.5, 80, 29)],
          basis: [merged.total, maker.total, { rounds: 8, pre: 0 }].map(PB.calc.evBasis),
          cents: [PB.calc.cents(0.05), PB.calc.cents(-0.44), PB.calc.cents(0), PB.calc.cents(null)],
          sigma: [PB.calc.sigmaText(0.3508), PB.calc.sigmaText(-2.04), PB.calc.sigmaText(null)]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    // [价位, 方向, 轮数, 份数, 实际, 预期, 实际 − 预期, σ, 偏离几个 σ, 每份预期, 每份实际, 平均每次成交多少份, 两边都成交几轮, 配对的盈亏, 只成交一边几轮, 赢了几轮, 赢的比例]
    assert_eq!(
        found["merged"],
        json!([
            // 开盘后买的: 预期是 0, σ = √(0.6 × 0.4) × 100
            ["0.60", null, 1, 100, 40, 0, 40, 48.9898, 0.8165, 0, 0.4, 100, 0, 0, 1, 1, 1],
            ["0.50", null, 2, 200, 0, 0, 0, 70.7107, 0, 0, 0, 100, 0, 0, 2, 1, 0.5],
            // 两天合起来: 0.45 一共 3 轮(两边各成交 6 次: 平均每次 26.67 份), 配成对的 3 轮 +7, 多出来押方向的 1 轮赢
            ["0.45", null, 3, 160, 18, 8, 10, 10, 1, 0.05, 0.1125, 26.6667, 3, 7, 1, 1, 1],
            ["0.44", null, 1, 40, -17.6, 2.4, -20, 20, -1, 0.06, -0.44, 40, 0, 0, 1, 0, 0],
        ])
    );
    assert_eq!(found["total"], json!([null, null, 6, 500, 40.4, 10.4, 30, 113.5782, 0.2641, 0.0208, 0.0808, null, 3, 7, 4, 2, 0.5]));
    assert_eq!(found["found"], true);
    assert_eq!(
        found["split"],
        json!([
            ["0.60", 0, 1, 100, 40, 0, 40, 48.9898, 0.8165, 0, 0.4, 100, 0, 0, 1, 1, 1],
            ["0.50", 0, 2, 200, 0, 0, 0, 70.7107, 0, 0, 0, 100, 0, 0, 2, 1, 0.5],
            ["0.45", 0, 3, 90, 19.5, 4.5, 15, 25.9808, 0.5774, 0.05, 0.2167, 30, 0, 0, 3, 2, 0.6667],
            ["0.45", 1, 3, 70, -1.5, 3.5, -5, 21.7945, -0.2294, 0.05, -0.0214, 23.3333, 0, 0, 3, 1, 0.3333],
            ["0.44", 0, 1, 40, -17.6, 2.4, -20, 20, -1, 0.06, -0.44, 40, 0, 0, 1, 0, 0],
        ]),
        "分 Up / Down: 每个价位每个方向一行, 价高的在前、Up 在前"
    );
    // 只算挂单被吃到的: 第一天吃单买的两轮不算
    assert_eq!(found["maker"], json!([null, null, 4, 200, 0.4, 10.4, -10, 22.3607, -0.4472, 0.052, 0.002, null, 3, 7, 2, 1, 0.5]));
    assert_eq!(json!([found["old"]["found"], found["old"]["rows"], found["old"]["total"]["rounds"]]), json!([false, [], 0]), "旧看板没给: 认得出来, 页面不画");
    let verdicts: Vec<Value> = found["verdicts"].as_array().unwrap().iter().map(|item| json!([item["kind"], item["text"]])).collect();
    assert_eq!(verdicts[0], json!(["few", "实际和预期差 +30.00, 偏离 +0.3σ, 还在运气范围内(±2σ); 有成交的不到 30 轮, 样本少"]));
    assert_eq!(verdicts[1], json!(["low", "实际比预期少 150.00(偏离 −2.3σ): 不像运气, 看下面是哪几个档位亏的"]));
    assert_eq!(verdicts[2], json!(["high", "实际比预期多 80.00(偏离 +2.1σ): 不像运气, 买到的比价格里隐含的机会好"]));
    assert_eq!(verdicts[5], json!(["luck", "实际和预期差 +30.00, 偏离 +1.2σ, 还在运气范围内(±2σ)"]));
    assert_eq!(verdicts[6], json!(["few", "实际比预期少 150.00(偏离 −2.3σ), 但有成交的不到 30 轮, 样本少, 先别当真"]));
    assert_eq!(verdicts[7][0], json!("few"), "样本少的不上颜色");
    assert_eq!(
        found["basis"],
        json!([
            "4 轮是开盘前买的, 按五五开(一份值 0.5 − 均价); 2 轮是开盘后买的, 价格里已经带着当时的胜率(0.9 买的本来就该赢九成), 平均下来应当不赚不亏, 预期是 0",
            "都是开盘前买的, 按五五开: 一份值 0.5 − 均价",
            "开盘后买的: 价格里已经带着当时的胜率(0.9 买的本来就该赢九成), 平均下来应当不赚不亏, 预期是 0",
        ])
    );
    assert_eq!(found["verdicts"][3], Value::Null, "一轮都没有: 不说");
    assert_eq!(verdicts[4][0], json!("flat"), "两边都配得正好(σ 是 0): 没有押方向的部分");
    assert_eq!(found["cents"], json!(["+5.0¢", "−44.0¢", "+0.0¢", "–"]));
    assert_eq!(found["sigma"], json!(["+0.4σ", "−2.0σ", "–"]));
}

/// 收藏(观察列表的星标)防误点: ☆ 点一下就加入; ★ 点一下先问(小框挂在页面最外层, 默认的按钮是"保留"; 点外面、Esc、滚动、
/// 再点一次星标都算保留), 点"移除"才移除, 提示里能撤销; 观察列表变了页面上所有星标跟着变(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_unstarring_is_in_place() {
    let ui = embedded("js/ui.js");
    for line in [
        "      if (PB.watch.has(address)) { askRemove(button, address); return; }",
        "      PB.watch.add(address).then(function (saved) {",
        "    if (starAsk && starAsk.button === button) { closeStarAsk(true); return; }",
        "    var keep = h('button', { class: 'btn small primary', type: 'button' }, '保留');",
        "    keep.focus({ preventScroll: true });",
        "    document.body.appendChild(panel);",
        "      if (event.key === 'Escape') { event.stopPropagation(); closeStarAsk(true); return; }",
        "    if (starAsk && !starAsk.panel.contains(event.target) && !starAsk.button.contains(event.target)) closeStarAsk(false);",
        "      var toast = PB.toast(['已从观察列表移除 ' + name + (severalMarkets() ? '(各市场共用)' : '') + ' ', undo], '', 10000);",
        "        PB.watch.restore([item]).then(function (back) {",
        "      paintStar(button, PB.watch.has(button.getAttribute('data-star')));",
    ] {
        assert!(ui.contains(line), "ui.js 里没有这一句: {line}");
    }
    assert!(!ui.contains("PB.watch.toggle(address)"), "星标不再一点就切换");
    let css = embedded("app.css");
    assert!(css.contains(".popover.star-ask { position: fixed;"));
}

/// 按价位的盈亏这几处的写法(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_price_levels_is_in_place() {
    let address = embedded("js/address.js");
    for line in [
        "        return PB.source.versus(date, address, { levels: 'only', brief: true, peek: peek, window: win }).then(function (reply) { replies[date] = reply; }, function (error) {",
        "      if (!PB.meta.snapshot) box.appendChild(targets.levels = drawLevels(address, range));",
        "      var levels = calc.mergeLevels([calc.levelRows(reply)], false), levelBox = h('div', { class: 'round-levels' });",
        "      holder.appendChild(h('div', { class: 'toolbar round-part' }, ui.seg([{ value: 'peers', label: '按对手' }, { value: 'levels', label: '按价位' },",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    assert!(!address.contains("innerHTML"));
    let data = embedded("js/data.js");
    assert!(data.contains("          (options.levels ? '&levels=' + options.levels : '') + (options.peek ? '&peek=1' : '') + windowOf(options.window));"));
    // 预期对实际: 在分不分方向那一排下面、明细表上面; 看板没给(旧版)就不画; 全部买入 / 只算挂单成交的; 每一列都能升降序
    for line in [
        "      var ev = evBlock(list, levelView.merge, function () { ui.keepFocus(body, paint); });",
        "        body.appendChild(h('h3', { class: 'level-detail-head' }, '每个价位的明细(含卖出)'));",
        "    var data = calc.levelEv(list, evView.scope, merge);",
        "    if (!data.found) return null;",
        "      { value: 'maker', label: '只算挂单成交的', title: '只算它挂着的单被人吃到的(挂单成交), 不算它主动吃单买的: 看它\"挂的档位\"' }",
        "    var rows = calc.sortBy(data.rows, EV_SORT[evView.sort] || EV_SORT.price, evView.dir, function (row) { return row.price; });",
        "        if (evView.sort === key) evView.dir = evView.dir === 'desc' ? 'asc' : 'desc';",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    let mode_at = address.find("      body.appendChild(h('div', { class: 'toolbar' }, mode, h('span', { class: 'spacer' }),").unwrap();
    let ev_at = address.find("      var ev = evBlock(list, levelView.merge,").unwrap();
    let table_at = address.find("      body.appendChild(levelTable(rows, levelView.merge, function (key) {").unwrap();
    assert!(mode_at < ev_at && ev_at < table_at, "预期对实际在分不分方向那一排下面、明细表上面");
}

/// 近 24 小时: 问对手方、按价位的账、同步下单、双钱包对比、跟单实测的请求都带着起止时间(看整几天的不带); 对手方页上每一处
/// 问对手方的都带上它(汇总、流向图展开、和某个对手逐轮的往来), 换成看整天时不接着用近 24 小时的数; 地址页"按成交价位的盈亏"也带上。
#[test]
fn counterparty_requests_carry_the_rolling_window() {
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
          const win = { first: 1000, end: 2000 }, day = '2026-12-03';
          await PB.source.versus(day, '0xa', { brief: true, window: win });
          await PB.source.versus(day, '0xa', { peer: '0xb', window: win });
          await PB.source.versus(day, '0xa', { brief: true, window: null });
          await PB.source.versus(day, '0xa', { window: { first: 2000, end: 2000 } });
          await PB.source.versus(day, '0xa', { levels: 'only', brief: true, peek: true, window: win });
          await PB.source.cohorts('0xa', day, 1, win);
          await PB.source.cohorts('0xa', day, 3);
          await PB.source.pair('0xa', '0xb', day, 1, win);
          await PB.source.pair('0xa', '0xb', day, 3, null);
          await PB.source.copycheck('0xa', day, 1, 100, win, true);
          await PB.source.copycheck('0xa', day, 3, 0, null, false);
          output(asked);
        })();
    "#;
    if let Some(asked) = run_node(&page(body), &json!({"data": embedded("js/data.js")})) {
        let wanted = json!([
            "/api/versus?date=2026-12-03&address=0xa&brief=1&from=1000&to=2000",
            "/api/versus?date=2026-12-03&address=0xa&peer=0xb&from=1000&to=2000",
            "/api/versus?date=2026-12-03&address=0xa&brief=1",
            "/api/versus?date=2026-12-03&address=0xa",
            "/api/versus?date=2026-12-03&address=0xa&brief=1&levels=only&peek=1&from=1000&to=2000",
            "/api/cohorts?address=0xa&end=2026-12-03&days=1&from=1000&to=2000",
            "/api/cohorts?address=0xa&end=2026-12-03&days=3",
            "/api/pair?a=0xa&b=0xb&end=2026-12-03&days=1&from=1000&to=2000",
            "/api/pair?a=0xa&b=0xb&end=2026-12-03&days=3",
            "/api/copycheck?address=0xa&end=2026-12-03&days=1&budget=100&fetch=1&from=1000&to=2000",
            "/api/copycheck?address=0xa&end=2026-12-03&days=3",
        ]);
        assert_eq!(asked, wanted);
    }
    let versus = embedded("js/versus.js");
    for line in [
        "    var win = (range.rolling && range.rollingWindow) || null;",
        "previous.dates.join() === dates.join() && !previous.window === !win;",
        "      PB.source.cohorts(address, range.end, range.dates.length, range.rollingWindow).then(function (reply) {",
    ] {
        assert!(versus.contains(line), "versus.js 里没有这一句: {line}");
    }
    let calls: Vec<&str> = versus.split("PB.source.versus(").skip(1).map(|rest| rest.split(").then").next().unwrap()).collect();
    assert_eq!(calls.len(), 4);
    for call in calls {
        assert!(call.contains("window: current.window") || call.contains("window: win"), "这一处问对手方没带上时间段: {call}");
    }
    // 地址页的"按成交价位的盈亏": 打开时(只看缓存)和点"拉取"都是同一处问的; 说明里写明只算这 24 小时
    let address = embedded("js/address.js");
    let start = address.find("  function drawLevels(address, range) {").unwrap();
    let card = &address[start..start + address[start..].find("\n  }\n").unwrap()];
    for line in [
        "    var win = (range.rolling && range.rollingWindow) || null;",
        "(range.rolling ? '只算过去 ' + range.rolling + ' 小时里开始的轮次 · ' : '')",
    ] {
        assert!(card.contains(line), "按成交价位的卡片里没有这一句: {line}");
    }
    let calls: Vec<&str> = card.split("PB.source.versus(").skip(1).map(|rest| rest.split(").then").next().unwrap()).collect();
    assert!(calls.len() == 1 && calls[0].contains("window: win"), "按成交价位的没带上时间段: {calls:?}");
}

/// 按价位的卡片上面先给结论(接了赚钱的价位 / 接了亏钱的价位, 卖出的另算), 再是按价位的盈亏分布图(只算买入的, 价从低到高);
/// 界面另用无头浏览器实际走过(结论那一句、几根柱子朝上朝下、提示框、卖出的另算、手机上不超出屏幕)。
#[test]
fn page_glue_for_the_price_level_verdict_is_in_place() {
    let address = embedded("js/address.js");
    for line in [
        "  var VERDICT_SHOWN = { wide: 6, narrow: 3 };",
        "      h('b', null, '接了赚钱的价位: '), won.length ? h('span', { class: 'gain' }, list(won)) : h('span', { class: 'muted' }, '没有'), h('span', { class: 'muted' }, ' · '),",
        "      sells.length ? h('span', { class: 'muted' }, ' · 卖出的 ' + sells.length + ' 个价位另算(见下表), 合计 ', ui.pnl(PB.sum(sells, function (row) { return row.edge; }))) : null);",
        "      items: buys.slice().sort(function (a, b) { return a.price - b.price; }).map(function (row) {",
        "      var merged = calc.mergeLevels(list.map(calc.levelRows), true, list.map(calc.levelRounds));",
        "        body.appendChild(levelVerdict(buys, merged.filter(function (row) { return !row.buy; })));",
        "        body.appendChild(levelChart(buys));",
        "      PB.charts.flush();",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    let css = embedded("app.css");
    assert!(css.contains(".level-verdict { margin: 6px 0 4px; line-height: 1.7; font-variant-numeric: tabular-nums; }"));
}

/// 纵轴刻度: 步长挑得太大、范围里只落下一个刻度时换细一点的; 柱状图有朝上也有朝下的柱子(有赚有亏)时, 上下都要有刻度,
/// 细一点也只有一边(朝下的很短)就照原来的; 别的情况和以前一样。
#[test]
fn chart_axes_mark_both_sides_of_zero() {
    let body = r#"
        global.addEventListener = () => {};
        require(input.charts);
        const round = (list) => list.map((value) => Math.round(value * 1000) / 1000);
        output({
          single: round(PB.charts.ticks(-29.44, 49.44, 3)),
          plain: round(PB.charts.ticks(0, 220, 3)),
          twoSided: round(PB.charts.barTicks(-181.5, 221.2, 4)),
          kept: round(PB.charts.barTicks(-21, 221, 4)),
          positive: round(PB.charts.barTicks(0, 220, 4)),
          already: round(PB.charts.barTicks(-60, 60, 4))
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({"charts": serde_json::from_str::<String>(&script_file("charts.js")).unwrap()})) else {
        return;
    };
    assert_eq!(found["single"], json!([-20, 0, 20, 40]), "-29 到 49 挑了 50 只剩 0: 换成 20 一格");
    assert_eq!(found["plain"], json!([0, 100, 200]));
    assert_eq!(found["twoSided"], json!([-100, 0, 100, 200]), "有赚有亏: 朝下的那边也有刻度");
    assert_eq!(found["kept"], json!([0, 100, 200]), "朝下的很短, 细一点也没有朝下的刻度: 照原来的");
    assert_eq!(found["positive"], json!([0, 100, 200]));
    assert_eq!(found["already"], json!([-50, 0, 50]));
}

/// 开盘前的成交写明早了多久(以前实时对手方、实时成交、聪明钱"最近一笔"、对手方页只写"盘前"): 不到 10 秒、带小数的写到 0.1 秒,
/// 不到 90 秒写秒, 不到 90 分写分, 再早写小时(到 0.1 小时); 开盘后照旧("2:31" / "第 N 秒")。第一笔到最后一笔两头都在开盘前的只写一次"开盘前",
/// 单位一样的再省一个单位("开盘前 4.6–2.4 秒"), 写出来一样的只写一个; 换成几点几分几秒(鼠标停留的提示)时不省略。
#[test]
fn pre_open_trades_say_how_early() {
    let body = r#"
        const fmt = PB.fmt, clock = (seconds) => 'T' + seconds;
        output({
          sinceOpen: [-2.4, -0.4, -3, -9.9, -12.3, -59, -89.4, -90, -754, -5399, -5400, -7300, -0.04, 0, 79.6, 125].map(fmt.sinceOpen),
          offset: [-2, -45, -600, 30, null].map(fmt.offset),
          spans: [
            fmt.openSpan(-4.6, -2.4), fmt.openSpan(-754, 50), fmt.openSpan(10, 120), fmt.openSpan(-12.3, -12.1), fmt.openSpan(-600, -3),
            fmt.openSpan(-20, 200, fmt.offset), fmt.openSpan(-45, -5, fmt.offset), fmt.openSpan(-4.6, -2.4, clock), fmt.openSpan(7, 7), fmt.openSpan(null, null)
          ]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["sinceOpen"],
        json!([
            "开盘前 2.4 秒", "开盘前 0.4 秒", "开盘前 3 秒", "开盘前 9.9 秒", "开盘前 12 秒", "开盘前 59 秒", "开盘前 89 秒", "开盘前 2 分",
            "开盘前 13 分", "开盘前 90 分", "开盘前 1.5 小时", "开盘前 2 小时", "开盘前 不到 0.1 秒", "0:00", "1:19", "2:05"
        ])
    );
    assert_eq!(found["offset"], json!(["开盘前 2 秒", "开盘前 45 秒", "开盘前 10 分", "第 30 秒", "–"]));
    assert_eq!(
        found["spans"],
        json!([
            "开盘前 4.6–2.4 秒", "开盘前 13 分 – 0:50", "0:10 – 2:00", "开盘前 12 秒", "开盘前 10 分 – 3 秒",
            "开盘前 20 秒 – 第 200 秒", "开盘前 45–5 秒", "T-4.6 – T-2.4", "0:07", "–"
        ])
    );
}

/// 这几处开盘前的成交改用上面的写法, 鼠标停上去看几点几分几秒(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_pre_open_times_is_in_place() {
    let live = embedded("js/live.js");
    for line in [
        "  function moment(seconds) { return fmt.sinceOpen(seconds); }    // 距开盘的秒数 -> \"2:31\" / \"开盘前 2.4 秒\"",
        "          h('span', null, '开盘前'), h('span', null, fmt.beforeOpen(-fill.t))) : h('span', { class: 'num muted' }, moment(fill.t)),",
        "          return h('span', { title: fmt.openSpan(row.first, row.last, clock) }, fmt.openSpan(row.first, row.last));",
        "      function clock(seconds) { return fmt.clockSeconds(round.start + seconds, offset); }",
    ] {
        assert!(live.contains(line), "live.js 里没有这一句: {line}");
    }
    assert!(!live.contains("'盘前'"), "实时监控里不再只写\"盘前\"");
    let versus = embedded("js/versus.js");
    assert!(versus.contains(
        "            return h('span', { title: fmt.openSpan(m.first, m.last, function (seconds) { return fmt.clockSeconds(m.start + seconds, offset); }) }, fmt.openSpan(m.first, m.last));"
    ));
    assert!(!versus.contains("'盘前'"), "对手方页里不再只写\"盘前\"");
    let address = embedded("js/address.js");
    assert!(address.contains("              return h('span', { title: fmt.openSpan(row.first, row.last, clock) }, fmt.openSpan(row.first, row.last, fmt.offset));"));
    assert!(embedded("app.css").contains(".fill-row .early { display: grid; line-height: 1.25; font-size: 12px; }"));
    // 对手方这两个弹窗更宽(十来列的表, 宽屏上不用横着滑就看得到成交时间)
    assert!(live.contains("      head, holder), [copy, open, close], 'table');"));
    assert!(address.contains("      holder), [copy, day, close], 'table');"));
    assert!(embedded("js/ui.js").contains("(wide === 'table' ? ' wide-table' : '')"));
    assert!(embedded("app.css").contains(".modal.wide-table { width: min(1200px, 100%); }"));
}

#[test]
fn batch3_helpers_and_large_extent_and_tie_labels() {
    let charts = embedded("js/charts.js");
    let flow = embedded("js/flow.js");
    let rounds = embedded("js/rounds.js");
    let watch = embedded("js/watch.js");
    let address = embedded("js/address.js");
    let ui = embedded("js/ui.js");
    let css = embedded("app.css");

    for (name, src) in [("js/charts.js", &charts), ("js/flow.js", &flow)] {
        assert!(!src.contains("Math.min.apply"), "{name} 不应再用 Math.min.apply");
        assert!(!src.contains("Math.max.apply"), "{name} 不应再用 Math.max.apply");
    }
    assert!(rounds.contains("r[D.best] && r[D.bestPnl] > 0"));
    assert!(rounds.contains("r[D.worst] && r[D.worstPnl] < 0"));
    assert!(!rounds.contains("sideName(round[D.win]) + ' 赢'"));
    assert!(rounds.contains("sideResult(round[D.win])"));
    assert!(rounds.contains("PB.spanText(day.interval)"));
    assert!(watch.contains("entry.row[R.pnl] > 0"));
    assert!(address.contains("item.pnl > 0 && (!out.best"));
    assert!(address.contains("item.pnl < 0 && (!out.worst"));
    assert!(address.contains("view.best && view.best.pnl > 0"));
    assert!(address.contains("view.worst && view.worst.pnl < 0"));
    assert!(ui.contains("if (button.getAttribute('aria-pressed') === 'true') return;"));
    assert!(css.contains("input.input, select.input, textarea.input { font-size: 16px; min-width: 0; max-width: 100%; box-sizing: border-box; }"));

    let mut script = String::from("global.window = global; global.addEventListener = () => {}; global.document = { addEventListener: () => {} };");
    for name in ["util.js", "data.js", "charts.js"] {
        script.push_str(&format!("require({});", super::page::script_file(name)));
    }
    script.push_str(
        r#"
        const n = 100000;
        const arr = new Array(n);
        for (let i = 0; i < n; i++) arr[i] = i === 0 ? -42.5 : i === n - 1 ? 999.25 : (i % 97) - 20;
        arr[500] = null;
        const ext = PB.charts.extent(arr);
        const spans = [3600, 7200, 86400, 90, 45, 30].map(PB.spanText);
        process.stdout.write(JSON.stringify({ ext, spans }));
        "#,
    );
    let Some(found) = run_node(&script, &json!({})) else {
        return;
    };
    assert_eq!(found["ext"], json!({ "min": -42.5, "max": 999.25 }));
    assert_eq!(found["spans"], json!(["1 小时", "2 小时", "24 小时", "1 分 30 秒", "45 秒", "30 秒"]));
}

/// 功能性体验优化回归检查: 实时盘口快捷试算/点档吃单/潜在盈亏、顶栏最近查看与切页清理、
/// 全部市场与单轮复盘 CSV 导出、地址逐轮明细平局筛选、单轮 ←/→ 翻轮、快捷键帮助、回到顶部按钮。
#[test]
fn functional_ux_upgrades_are_in_place() {
    for file in ["js/live.js", "js/app.js", "js/all.js", "js/rounds.js", "js/address.js"] {
        let src = embedded(file);
        assert!(!src.contains("innerHTML"), "{file} 不应使用 innerHTML");
        assert!(!src.contains("outerHTML"), "{file} 不应使用 outerHTML");
        assert!(!src.contains("insertAdjacentHTML"), "{file} 不应使用 insertAdjacentHTML");
    }
    let live = embedded("js/live.js");
    for line in [
        "var BOOK_PRESETS = [100, 500, 1000, 5000];",
        "class: 'ladder-row ' + kind + ' clickable'",
        "ladderRows(asks, 'ask', askRows, top, digits, setBookSpend).reverse()",
        "parts.bookEdge = h('div', { class: 'book-edge num' }, '');",
    ] {
        assert!(live.contains(line), "live.js 缺少: {line}");
    }
    let app = embedded("js/app.js");
    for line in [
        "PB.store.get('recent-addresses', [])",
        "if (changed && nodes.search && document.activeElement !== nodes.search && nodes.search.value) nodes.search.value = '';",
        "nodes.backTop = h('button', { class: 'btn back-top',",
        "PB.openShortcuts = function () {",
        "if (event.key === '?') { event.preventDefault(); PB.openShortcuts(); return; }",
        "if (route.view === 'round' && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) {",
    ] {
        assert!(app.contains(line), "app.js 缺少: {line}");
    }
    let all = embedded("js/all.js");
    for line in [
        "function exportAllCsv() {",
        "PB.csv(PB.partialName('predict-all-' + tag + '.csv', pending > 0 || failed > 0), header, body, notes);",
    ] {
        assert!(all.contains(line), "all.js 缺少: {line}");
    }
    let rounds = embedded("js/rounds.js");
    for line in [
        "function exportRoundEntries(start, day, round, shown, totalCount, interval, offset, partial) {",
        "PB.link('/round/' + (start - interval), { class: 'btn', title: '上一轮 (←)' }, '‹ 上一轮'),",
        "PB.link('/round/' + (start + interval), { class: 'btn', title: '下一轮 (→)' }, '下一轮 ›'),",
    ] {
        assert!(rounds.contains(line), "rounds.js 缺少: {line}");
    }
    let address = embedded("js/address.js");
    for line in [
        "if (state.filter === 'tie') return item.win === 2;",
        "tie: '只看平局的轮次'",
        "{ value: 'tie', label: tieCount ? '平局(' + fmt.int(tieCount) + ')' : '平局',",
    ] {
        assert!(address.contains(line), "address.js 缺少: {line}");
    }
    let css = embedded("app.css");
    for line in [
        ".ladder-row.ask.clickable",
        ".book-presets",
        ".book-edge",
        ".search-results .search-head",
        ".back-top.is-show",
        ".kbd-grid",
    ] {
        assert!(css.contains(line), "app.css 缺少: {line}");
    }
}

