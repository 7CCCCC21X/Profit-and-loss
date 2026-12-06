//! 体验审查里的几处: 导出写明有数据的天数、文件名带着市场; 方向榜的押中 / 有效次数和门槛; 对手方后退回来表格还在;
//! "回到策略"回到策略页本身; 策略页的统计范围记在标签页里。全是造的数据。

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
