//! 页面上的市场: 地址里 # 前面的 ?market=系列名 决定看哪个市场, 每个请求都带上它; 看板没管的市场换回第一个、地址栏里去掉;
//! 顶栏的下拉框换市场; 市场的名字、币种、一轮多长写在各处。全是造的数据。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};

/// 地址里写了 ?market=eth-updown-5m: meta、status 和别的请求都带上 series=eth-updown-5m(和市场无关的接口不看它, 带着也不碍事);
/// 写的不像系列名的不认。看板说没管这个市场(seriesMissing): 换回第一个市场, 状态重新要一次(不带 series), 地址栏里去掉 ?market=。
#[test]
fn the_market_in_the_address_goes_with_every_request() {
    let body = r#"
        const asked = [], replaced = [];
        let missing = false;
        global.document = { getElementById: () => null };
        global.history = { state: null, replaceState: (state, title, url) => replaced.push(url) };
        global.fetch = (path, options) => {
          asked.push(path);
          const meta = { fields: ['address', 'pnl'], recordFields: ['start'], roundFields: ['start'], series: 'eth-updown-5m', interval: 300,
            market: { series: 'eth-updown-5m', label: 'ETH 5 分钟', symbol: 'ETH', interval: 300 } };
          if (missing) Object.assign(meta, { seriesMissing: true, series: 'btc-updown-5m', market: { series: 'btc-updown-5m', label: 'BTC 5 分钟', symbol: 'BTC', interval: 300 } });
          const status = /series=nope/.test(path) && path.indexOf('/api/meta') !== 0 ? 400 : 200;     // meta 对没管的市场也回 200
          const body = path.indexOf('/api/meta') === 0 ? meta : status === 400 ? { error: '看板没有管这个市场: nope' } : { now: 0, days: [], sync: { enabled: false, jobs: [] } };
          return Promise.resolve({ status, ok: status === 200, json: () => Promise.resolve(body) });
        };
        const load = (search) => {
          global.location = { search, pathname: '/board/', hash: '#/address/0xabc?end=2026-12-03', reload: () => {} };
          require('vm').runInThisContext(input.util);
          require('vm').runInThisContext(input.data);
          PB.source = null;
        };
        (async () => {
          const seen = {};
          load('?x=1&market=eth-updown-5m');
          seen.market = PB.market;
          await PB.data.init();
          await PB.source.day('2026-12-03');
          await PB.source.names();
          await PB.source.snapshot('2026-12-03', 1, false).catch(() => {});
          seen.asked = asked.splice(0);
          seen.label = [PB.marketLabel(), PB.marketSymbol(), PB.roundSpan()];
          load('?market=<b>x</b>');
          seen.odd = PB.market;
          load('');
          seen.none = PB.market;
          await PB.data.init();
          seen.plain = asked.splice(0);
          load('?market=nope');
          missing = true;
          await PB.data.init();
          seen.fallback = { market: PB.market, missed: PB.marketMissing, asked: asked.splice(0), replaced, label: PB.marketLabel() };
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"util": embedded("js/util.js"), "data": embedded("js/data.js")})) else {
        return;
    };
    assert_eq!(found["error"], Value::Null, "{found}");
    assert_eq!(found["market"], "eth-updown-5m");
    assert_eq!(
        found["asked"],
        json!([
            "/api/meta?series=eth-updown-5m",
            "/api/status?series=eth-updown-5m",
            "/api/day?date=2026-12-03&series=eth-updown-5m",
            "/api/names?series=eth-updown-5m",
            "/api/snapshot?end=2026-12-03&days=1&watchlist=0&series=eth-updown-5m"
        ])
    );
    assert_eq!(found["label"], json!(["ETH 5 分钟", "ETH", "5 分钟"]));
    assert_eq!((&found["odd"], &found["none"]), (&json!(""), &json!("")));
    assert_eq!(found["plain"], json!(["/api/meta", "/api/status"]), "不写市场: 和以前一样, 不带 series");
    assert_eq!(
        found["fallback"],
        json!({"market": "", "missed": "nope", "asked": ["/api/meta?series=nope", "/api/status?series=nope", "/api/status"],
               "replaced": ["/board/#/address/0xabc?end=2026-12-03"], "label": "BTC 5 分钟"})
    );
}

/// 一段时间的写法; 还没读到 meta 时(或者旧的快照里没有)市场按 BTC 5 分钟写。
#[test]
fn round_lengths_are_written_out() {
    let body = r#"
        const spans = [3600, 7200, 900, 300, 180, 90, 60, 45, 59.6].map(PB.spanText);
        const before = [PB.marketLabel(), PB.marketSymbol(), PB.roundSpan()];
        PB.meta = { interval: 900, market: { label: 'BTC 15 分钟', symbol: 'BTC' } };
        output({ spans, before, after: [PB.marketLabel(), PB.marketSymbol(), PB.roundSpan(), PB.spanText(PB.meta.interval / 5)] });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["spans"], json!(["1 小时", "2 小时", "15 分钟", "5 分钟", "3 分钟", "1 分 30 秒", "1 分钟", "45 秒", "1 分钟"]));
    assert_eq!(found["before"], json!(["BTC 5 分钟", "BTC", "5 分钟"]));
    assert_eq!(found["after"], json!(["BTC 15 分钟", "BTC", "15 分钟", "3 分钟"]));
}

/// 顶栏: 看板管着几个市场时市场的名字是下拉框, 选了就打开那个市场的地址(留着在看的页面和日期; 第一个市场不写 ?market=);
/// 快照、只有一个市场时还是原来的标题。标题、页脚、各页的币种和一轮多长按市场写; 策略页说清楚看板只录第一个市场。
#[test]
fn page_glue_for_markets_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/app.js",
        &[
            "    if (PB.meta.snapshot || markets.length < 2) {",
            "      return PB.link('/board', { class: 'brand' }, h('span', { class: 'brand-mark' }), PB.marketLabel(), h('small', null, '盈亏看板'), tag);",
            "      window.location.assign(marketUrl(value, markets[0].series));",
            "    var view = route.view, arg = view === 'address' || view === 'versus' ? route.arg : '', end = span.end, days = span.days;",
            "      if (start > 0 && target.interval && target.interval === PB.meta.interval) arg = String(start);",
            "    if (keeps(view)) query = query.concat(paramsQuery(Object.assign({}, route.params, { page: '' })));",
            "    return window.location.pathname + (series === first ? '' : '?market=' + encodeURIComponent(series)) + text + (query.length ? '?' + query.join('&') : '');",
            "    pageTitle = (view.title ? view.title + ' · ' : '') + PB.marketLabel() + '盈亏看板';",
            "  function drawTitle() { document.title = (unseen ? '(' + unseen + ') ' : '') + pageTitle; }",
            "    if (PB.marketMissing) PB.toast('看板没有管 ' + PB.marketMissing + ' 这个市场, 现在看的是 ' + PB.marketLabel(), 'bad', 8000);",
        ],
    );
    expect("js/rounds.js", &["trend ? PB.marketSymbol() + ' 走势' : '轮次地图'", "ui.kpi(PB.marketSymbol() + ' 涨跌', "]);
    expect("js/live.js", &["fact(PB.marketSymbol() + ' 开盘价', "]);
    expect("js/strategy.js", &["    var first = (PB.meta.markets || [])[0], other = !!first && first.series !== PB.meta.series && !recorder.managed;"]);
    expect("js/data.js", &["lag = day ? day.ended - day.settled - day.missing : Math.round(86400 / ((PB.meta && PB.meta.interval) || 300));"]);
    let style = embedded("app.css");
    assert!(style.contains("select.market-pick {") && style.contains(".brand-home { display: flex; }"));
}

/// "待查": 看板上没有这个地址的 API 用户标记(没查过、也没导入过)。问过看板、看板也没有的才标(没问过的可能看板那边有,
/// 先不标, 免得一闪); 查到了、导入了就拿掉; 离线快照里没有标记的都算。
#[test]
fn addresses_without_a_flag_are_marked_to_check() {
    let body = r#"
        const A = '0x' + 'a1'.repeat(20), B = '0x' + 'b2'.repeat(20), C = '0x' + 'c3'.repeat(20);
        PB.meta = { snapshot: false };
        PB.source = { lookupFlags: (list) => Promise.resolve({ state: 'off', reason: '', flags: { [A.toLowerCase()]: 1 } }) };
        const events = [];
        PB.on('flags', () => { events.push('flags'); });
        PB.on('flagsnone', (keys) => { events.push(keys); });
        (async () => {
          const seen = { before: [PB.flagUnknown(A), PB.flagUnknown(B)] };
          PB.data.wantFlags([A, B]);
          await new Promise((done) => setTimeout(done, 300));
          seen.after = [PB.flagUnknown(A), PB.flagUnknown(B), PB.flagOf(A)];
          seen.events = events.splice(0);
          PB.data.loadFlags({ all: { [B.toLowerCase()]: 0 } });       // 后来导入了: 不再是待查
          seen.imported = [PB.flagUnknown(B), PB.flagOf(B)];
          seen.never = PB.flagUnknown(C);                               // 没问过看板的不标
          PB.meta.snapshot = true;
          seen.snapshot = PB.flagUnknown(C);
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["before"], json!([false, false]));
    assert_eq!(found["after"], json!([false, true, 1]), "问过看板: 有标记的照旧, 没有的标待查");
    // 查到了 A 的标记: 页面照旧重画; B 待查: 只说哪几个地址待查(页面不整页重画, 只给画好的地址补上)
    assert_eq!(found["events"], json!(["flags", ["0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2"]]));
    assert_eq!(found["imported"], json!([false, 0]));
    assert_eq!((&found["never"], &found["snapshot"]), (&json!(false), &json!(true)));
}

/// 列表里的"待查"标记, 和设置里一键"导出还没查的地址"(看板管的几个市场一起算, 查过的、导入过的都去掉)的写法。
/// 界面另用无头浏览器实际走过(造的数据)。
#[test]
fn page_glue_for_addresses_to_check_is_in_place() {
    let ui = embedded("js/ui.js");
    assert!(ui.contains("    if (!full) return PB.flagUnknown && PB.flagUnknown(address) ? h('span', { class: 'tag wait', title: WAIT_TIP }, '待查') : null;"));
    assert!(ui.contains("  PB.on('flagsnone', function (keys) {") && ui.contains("      if (!waiting.has(key) || row.querySelector('.tag')) return;"));
    let guide = embedded("js/guide.js");
    for line in [
        "      return PB.source.allAddresses(null, days, market.series).then(function (reply) {",
        "          if (row.flag != null) return;           // 查过的、导入过的(看板上和这个页面上记着的)都去掉",
        "      var name = 'predict-unchecked-' + (markets.length > 1 ? 'all-' : PB.fileTag()) + end + '-' + days + 'd.txt';",
    ] {
        assert!(guide.contains(line), "guide.js 里没有这一句: {line}");
    }
    let app = embedded("js/app.js");
    assert!(app.contains("      right.appendChild(h('div', { class: 'row', style: { 'justify-content': 'flex-start', 'flex-wrap': 'wrap' } }, guideButton, importButton, uncheckedButton, copyButton, allButton));"));
    let data = embedded("js/data.js");
    assert!(data.contains("      if (!PB.market || path.indexOf('/api/') !== 0 || /[?&]series=/.test(path)) return path;"));
    assert!(embedded("app.css").contains(".tag.wait {"));
    assert!(!ui.contains("innerHTML") && !guide.contains("innerHTML") && !app.contains("innerHTML"));
}
