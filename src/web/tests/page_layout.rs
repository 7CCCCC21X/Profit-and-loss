//! 页面的排版和读法: 比例不用赚亏的红绿、同一份数不列两遍、长的先列前几个、手机上先看得到要紧的。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 页面文件里有这几行(写法变了要跟着看一眼是不是还对)。
fn expect(name: &str, lines: &[&str]) {
    let source = embedded(name);
    for line in lines {
        assert!(source.contains(line), "{name} 里没有: {line}");
    }
}

/// 同向率: 互不相干的两个市场大约是 50%, 离 50% 不到 1.96 个标准误的写"和抛硬币差不多", 再远的才说同向 / 反向;
/// 同样是 55%, 比了 100 轮只是碰巧, 比了 2000 轮就不是; 不到 30 轮的不下结论。颜色不用赚亏的红绿(以前 50.2% 画成绿的,
/// 49.0% 画成红的)。
#[test]
fn moving_together_is_told_in_words_not_in_red_and_green() {
    let body = r#"
        const tell = (rate, rounds) => { const look = PB.calc.sameWay(rate, rounds); return look && [look.text, look.even]; };
        output([tell(0.502, 1784), tell(0.49, 1784), tell(0.55, 100), tell(0.55, 2000), tell(0.45, 2000), tell(0.78, 1784), tell(0.2, 60), tell(0.6, 2000), tell(0.4, 2000), tell(1, 29), tell(1, 30), tell(null, 0), tell(0.5, 0)]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let even = json!(["和抛硬币差不多", true]);
    assert_eq!(
        found,
        json!([
            even,
            even,
            even,
            ["略偏同向", false],
            ["略偏反向", false],
            ["经常同向", false],
            ["经常反向", false],
            ["经常同向", false],
            ["经常反向", false],
            ["轮数太少, 看不出来", true],
            ["经常同向", false],
            null,
            null
        ])
    );
    let strategy = embedded("js/strategy.js");
    let from = strategy.find("  function correlateSection() {").expect("策略页的联动那一段");
    let section = &strategy[from..strategy[from..].find("  // ---------- 视图").map(|at| from + at).expect("后面一段")];
    assert!(section.contains("calc.sameWay(row.sameRate, row.overlap)"));
    for colour in ["bg-gain", "bg-loss", "'gain'", "'loss'"] {
        assert!(!section.contains(colour), "同向率、同时平局不是赚亏, 不用 {colour}");
    }
}

/// 长表先列前几行, 要留的(正在看的市场)排在后面也列; 只差一两行的直接全列, 不值得点一下。
#[test]
fn long_lists_show_the_first_few_and_the_one_being_looked_at() {
    let body = r#"
        const list = (n) => Array.from({ length: n }, (_, i) => i + 1), few = (n, keep) => PB.calc.firstFew(list(n), 8, keep).join(' ');
        output([few(3), few(8), few(10), few(11), few(12, (row) => row === 12), few(12, (row) => row === 2), few(0)]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let eight = "1 2 3 4 5 6 7 8";
    assert_eq!(found, json!(["1 2 3", eight, "1 2 3 4 5 6 7 8 9 10", eight, format!("{eight} 12"), eight, ""]));
    expect(
        "js/address.js",
        &[
            "        var few = calc.firstFew(person.markets, MARKETS_SHOWN, function (item) { return item.series === PB.meta.series; });",
            "          rows: all ? person.markets : few",
            "        if (few.length === person.markets.length) return;",
        ],
    );
}


/// 异常盈利榜: 打开就看得到名单。上面四个大格子并成一行, 一个钱包只占一行(以前"主要盈利来源"一个市场一行, 一屏只有 4 个钱包);
/// 手机上解释的话不摆、筛选收起来, 等级、ROI、赢了几场写在地址、净利润、胜率的下面, 不用横着滑。
#[test]
fn the_abnormal_list_shows_wallets_on_the_first_screen() {
    expect(
        "js/anomalies.js",
        &[
            "PB.clear(sumSlot).appendChild(summaryLine(summary, cfgWrap, alerts));",
            "return two(h('span', { class: 'num ' + ui.tone(r.pnl), title: exTip }, usdMicro(r.pnl, true)), 'ROI ' + signedPctOpt(r.roi, 1));",
            "return narrow ? two(pctOpt(r.winRate, 1), share) :",
            "h('small', { title: why(r) || null }, levelWord(r.level, r.status), ' · ', PB.link('/anomalies/' + r.address, open, r.strategy || '诊断 →'))",
            "filterBar2.classList.toggle('folded', !filtersOpen);",
        ],
    );
    let page = embedded("js/anomalies.js");
    let list = &page[page.find("  function drawList(").expect("名单那一页")..page.find("  function drawDetail(").expect("诊断那一页")];
    assert!(!list.contains("ui.kpi("), "名单上面不再摆大格子");
    assert!(!list.contains("market-chip"), "一个市场不再占一行");
    expect("app.css", &[".tbl td.anom-src { width: 99%; min-width: 168px; max-width: 0; overflow: hidden; text-overflow: ellipsis; }", "  .wide-only { display: none !important; }"]);
}

/// 钱包研究的六个页签在手机上排成两排, 都看得见(以前一排横着滑, 只露出三个)。
#[test]
fn all_six_research_tabs_are_visible_on_a_phone() {
    expect("app.css", &["  .res-tabs-list { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); flex: 1 1 auto; min-width: 0; gap: 3px; }"]);
    let page = embedded("js/research.js");
    assert!(!page.contains("nav.scrollLeft"), "都看得见了, 不用再把选中的那个滑到中间");
    for label in ["疑似操控发现", "钱包集群榜", "我的亏损对手", "聪明钱榜", "异常盈利榜", "效果复盘"] {
        assert!(page.contains(&format!("label: '{label}'")), "少了页签: {label}");
    }
}

/// 实时监控在手机上: 走势 → 钱往哪边走 → 观察的地址 → 订单簿 → 成交动态。订单簿最高(以前两边各 10 档、排在第二, 后面的要翻三屏),
/// 现在两边各先列 5 档、排到后面, 顶上有一排跳转; 净持仓写在地址下面, "若 Up 赢 / 若 Down 赢"不用横着滑就看得到。
#[test]
fn the_live_page_on_a_phone_puts_the_tall_order_book_later() {
    expect(
        "js/live.js",
        &[
            "  function fewLevels() { return ui.narrowScreen() ? 5 : 10; }",
            "    var few = fewLevels(), count = book.rows > 10 ? book.rows : few,",
            "{ label: '钱往哪边走', target: flowsCard }, { label: '观察的地址', target: who }, { label: '订单簿', target: bookBox }, { label: '成交', target: fillsCard }",
            "        return h('span', { class: 'live-addr' }, ui.address(p.address), h('small', null, holding(p), groupChip(p)));",
            "    if (!narrow) list = list.concat(traded);",
        ],
    );
    let page = embedded("js/live.js");
    let columns = &page[page.find("  function positionColumns(").expect("持仓表的列")..page.find("  function drawPositions(").expect("画持仓表")];
    let (up, late) = (columns.find("title: '若 Up 赢'").unwrap(), columns.find("    if (narrow) list = list.concat(traded);").unwrap());
    assert!(up < late, "手机上买入、卖出排在若 Up 赢 / 若 Down 赢后面");
    expect("app.css", &["  .jump-bar.phone-only { display: flex; }"]);
}

/// 对手方页"值得注意的往来": 每一组先列两三个, 点"看全部 N 个"在原来的地方展开(记着哪几组展开着, 数据更新重画时不收起来);
/// 宽屏上两组一排, 手机上一个对手两行。
#[test]
fn notable_dealings_show_a_few_and_expand_in_place() {
    expect(
        "js/versus.js",
        &[
            "first = PB.narrow() ? 2 : 3;",
            "var open = notableOpen.has(id), few = calc.firstFew(list, first), shown = open ? list.slice(0, NOTABLE_MOST) : few;",
            "          if (open) notableOpen.delete(id); else notableOpen.add(id);",
            "copyAddresses(list, '\"' + group.title + '\"里的对手');",
        ],
    );
    expect(
        "app.css",
        &[".notable { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(540px, 100%), 1fr));", "  .notable-row .notable-text { grid-row: 2; grid-column: 1 / -1; font-size: 12.5px; }"],
    );
}

/// "按日 Top N 提取"的弹窗: 标题和底下的按钮一直看得见, 中间的表自己滚(以前弹窗比屏幕高, 导入、导出要先往下滑才看得到);
/// 手机上占满整屏, 条件先收成一行, 打开就先看到结果; 改了条件还没提取、正在提取时写明白, 提取的时候底下的按钮点不了。
#[test]
fn the_top_n_window_keeps_its_buttons_in_sight_and_shows_results_first_on_a_phone() {
    expect(
        "js/topn.js",
        &[
            "    dialog.classList.add('topn-modal');",
            "    dialog.parentNode.classList.add('topn-back');",
            "    foldConditions(true);",
            "    fetchBtn.addEventListener('click', function () { runQuery(true); });",
            "        if (fold && vis.length) { foldConditions(true); body.scrollTop = 0; } else paintConditions();",
            "      var changed = !!(ranKey && !busy && ranKey !== conditionKey());",
            "      copyBtn.disabled = busy || !picked.length;",
            "      importBtn.disabled = busy || !picked.length || PB.watch.pending || !!PB.watch.failed || overLimit;",
            "            cols.splice(3, 0, total);       // 勾选、名次、地址之后",
            "h('select', { class: 'input topn-scope',",
        ],
    );
    expect(
        "app.css",
        &[
            ".topn-modal { display: flex; flex-direction: column; min-height: min(94vh, 760px); max-height: 94vh; }",
            ".topn-modal > h2, .topn-modal > .actions { flex: none; }",
            ".topn-table-slot .table-wrap { border: 0; border-radius: 0; overflow: visible; }",
            "  .topn-controls.folded { display: none; }",
            "height: 100vh; height: 100dvh;",
        ],
    );
}
