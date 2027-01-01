//! 平局提醒的页面这一头: /api/ties 的回答算成提醒用的样子(看哪些市场、连着几轮、几个市场同时平)、哪些是新出来的、
//! 提示怎么写、平局记录的两张表、多久问一次。全是造的数据(12 月 3 日凌晨, 北京时间)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// BTC 5 分钟: 昨天最后一轮平局; 00:45、00:50、00:55 连着三轮平局(最近结算的就是 00:55 那一轮)。
/// ETH 5 分钟: 00:55 平局(和 BTC 同一时刻收盘)。BTC 15 分钟: 一轮都没平。黄金 15 分钟: 00:45 平局(同一时刻收盘, 但不是加密货币)。
const SETUP: &str = r#"
    const base = 1796227200;           // 12 月 3 日 00:00(北京时间)
    const markets = [
      { series: 'btc-updown-5m', label: 'BTC 5 分钟', name: 'BTC', group: 'crypto', interval: 300 },
      { series: 'eth-updown-5m', label: 'ETH 5 分钟', name: 'ETH', group: 'crypto', interval: 300 },
      { series: 'btc-updown-15m', label: 'BTC 15 分钟', name: 'BTC', group: 'crypto', interval: 900 },
      { series: 'xau-updown-15m', label: '黄金 15 分钟', name: '黄金', group: 'commodity', interval: 900 },
    ];
    PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 28800, markets: markets };
    const reply = {
      now: base + 3630, today: '2026-12-03', dates: ['2026-12-02', '2026-12-03'],
      dayFields: ['settled', 'ties'], tieFields: ['start', 'startPrice', 'endPrice'],
      markets: [
        Object.assign({ latest: base + 3300, days: [[288, 1], [12, 3]],
          ties: [[base - 300, 59938.365, 59938.365], [base + 2700, 59938.365, 59938.365], [base + 3000, 59938.365, 59938.365], [base + 3300, null, null]] }, markets[0]),
        Object.assign({ latest: base + 3300, days: [[288, 0], [12, 1]], ties: [[base + 3300, 3001.5, 3001.5]] }, markets[1]),
        Object.assign({ latest: base + 2700, days: [[96, 0], [4, 0]], ties: [] }, markets[2]),
        Object.assign({ latest: base + 2700, days: [[40, 0], [4, 1]], ties: [[base + 2700, 2650.2, 2650.2]] }, markets[3]),
      ],
    };
    const now = base + 3630;           // 01:00:30, 00:55 那一轮刚结算
    const brief = (tie) => tie.label + ' ' + PB.calc.tieSpan(tie);
"#;

#[test]
fn tie_view_by_scope_with_streaks_and_markets_tied_together() {
    let body = format!(
        "{SETUP}{}",
        r#"
        const calc = PB.calc;
        const crypto = calc.tieView(reply, 'crypto', now), all = calc.tieView(reply, 'all', now);
        const shape = (view) => ({
          markets: view.markets.map((market) => [market.label, market.streak, market.run, market.ties.length, market.days.map((day) => [day.date, day.settled, day.ties])]),
          recent: view.recent.map(brief), together: view.together.map((group) => [PB.fmt.clock(group.end, 28800), group.labels]),
          streak: view.streak, ongoing: view.ongoing, alarm: view.alarm,
        });
        // 只有一轮平局、已经过去了的: 不算连着, 也不是同时
        const calm = calc.tieView({ dates: ['2026-12-03'], markets: [Object.assign({ latest: base + 3300, days: [[12, 1]], ties: [[base + 2400, 1, 1]] }, markets[1])] }, 'crypto', now);
        // 看板没管加密货币的市场: 只看加密货币的也就是看全部
        const metals = calc.tieView({ dates: ['2026-12-03'], markets: [Object.assign({ latest: base + 2700, days: [[4, 1]], ties: [[base + 2700, 1, 1]] }, markets[3])] }, 'crypto', now);
        // 一个多小时以前的平局不在最近 1 小时里; 什么都没有的回答也不出错
        const old = calc.tieView({ dates: ['2026-12-03'], markets: [Object.assign({ latest: base + 3300, days: [[12, 1]], ties: [[base - 300, 1, 1]] }, markets[0])] }, 'crypto', now);
        const empty = calc.tieView(null, 'crypto', now);
        output({ crypto: shape(crypto), all: shape(all), calm: [calm.alarm, calm.streak, calm.ongoing, calm.recent.map(brief)],
          metals: metals.markets.map((market) => market.label), old: [old.alarm, old.recent.length, old.markets[0].run, old.markets[0].streak],
          empty: [empty.markets.length, empty.alarm, empty.ongoing] });
    "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["crypto"]["markets"],
        json!([
            ["BTC 5 分钟", 3, 3, 4, [["2026-12-02", 288, 1], ["2026-12-03", 12, 3]]],
            ["ETH 5 分钟", 1, 1, 1, [["2026-12-02", 288, 0], ["2026-12-03", 12, 1]]],
            ["BTC 15 分钟", 0, 0, 0, [["2026-12-02", 96, 0], ["2026-12-03", 4, 0]]]
        ]),
        "只看加密货币的: 黄金不在里面"
    );
    assert_eq!(
        found["crypto"]["recent"],
        json!(["BTC 5 分钟 00:55–01:00", "ETH 5 分钟 00:55–01:00", "BTC 5 分钟 00:50–00:55", "BTC 5 分钟 00:45–00:50"]),
        "收盘晚的在前, 同一时刻的按看板管的先后; 昨天的不在最近 1 小时里"
    );
    assert_eq!(found["crypto"]["together"], json!([["01:00", ["BTC 5 分钟", "ETH 5 分钟"]]]));
    assert_eq!(found["crypto"]["streak"], json!({"label": "BTC 5 分钟", "count": 3}));
    assert_eq!(found["crypto"]["ongoing"], json!(true));
    assert_eq!(found["crypto"]["alarm"], "outage");
    // 全部市场: 黄金 15 分钟 00:45–01:00 也在 01:00 收盘
    assert_eq!(found["all"]["markets"].as_array().unwrap().len(), 4);
    assert_eq!(found["all"]["together"], json!([["01:00", ["BTC 5 分钟", "ETH 5 分钟", "黄金 15 分钟"]]]));
    assert_eq!(found["all"]["recent"][2], "黄金 15 分钟 00:45–01:00");
    assert_eq!(found["calm"], json!(["recent", null, false, ["ETH 5 分钟 00:40–00:45"]]));
    assert_eq!(found["metals"], json!(["黄金 15 分钟"]));
    assert_eq!(found["old"], json!([null, 0, 0, 0]), "最近结算的那一轮不是平局: 没有连着");
    assert_eq!(found["empty"], json!([0, null, false]));
}

#[test]
fn fresh_ties_and_how_the_alert_reads() {
    let body = format!(
        "{SETUP}{}",
        r#"
        const calc = PB.calc, view = calc.tieView(reply, 'crypto', now);
        // 上次问的时候已经有 00:45、00:50 两轮了: 这次新出来的是 BTC 和 ETH 的 00:55; 昨天那一轮早就过了 30 分钟, 不算新的
        const seen = { ['btc-updown-5m:' + (base + 2700)]: true, ['btc-updown-5m:' + (base + 3000)]: true };
        const fresh = calc.freshTies(view, seen, now);
        const loud = calc.tieAlert(view, fresh);
        // 只有一个市场平了一轮
        const single = { dates: ['2026-12-03'], markets: [Object.assign({ latest: base + 3300, days: [[12, 1]], ties: [[base + 3300, 3001.5, 3001.5]] }, markets[1])] };
        const quiet = calc.tieView(single, 'crypto', now);
        const one = calc.tieAlert(quiet, calc.freshTies(quiet, {}, now));
        // 同一个市场新出来两轮, 但不挨着; 起止价不知道的不写
        const apart = { dates: ['2026-12-03'], markets: [Object.assign({ latest: base + 3300, days: [[12, 2]], ties: [[base + 2400, null, null], [base + 3000, 5, 6]] }, markets[0])] };
        const two = calc.tieView(apart, 'crypto', now);
        const both = calc.tieAlert(two, calc.freshTies(two, {}, now));
        // 一小时内早些时候连着平过两轮(00:00、00:05), 现在单独又平了一轮(00:45): 只是普通提醒(和 Telegram 一样), 不喊"先别下单"
        const earlier = { dates: ['2026-12-03'], markets: [Object.assign({ latest: base + 3300, days: [[12, 3]],
          ties: [[base, 1, 1], [base + 300, 1, 1], [base + 2700, 1, 1]] }, markets[0])] };
        const lone = calc.tieView(earlier, 'crypto', now);
        const loneAlert = calc.tieAlert(lone, lone.markets[0].ties.filter((tie) => tie.start === base + 2700));
        output({ fresh: fresh.map(brief), loud, one, both, none: calc.tieAlert(view, []), lone: [loneAlert.bad, loneAlert.title],
          prices: [59938.365, 3001.5, 100, 0.25, null].map(calc.tiePrice),
          notes: [{ startPrice: 1.5, endPrice: 1.5 }, { startPrice: 1, endPrice: 2 }, { startPrice: null, endPrice: 2 }].map(calc.tiePriceNote),
          dated: calc.tieSpan(view.markets[0].ties[0], true) });
    "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["fresh"], json!(["BTC 5 分钟 00:55–01:00", "ETH 5 分钟 00:55–01:00"]));
    assert_eq!(
        found["loud"],
        json!({
            "bad": true,
            "title": "可能是价格源断了: 连着平局",
            "text": "可能是价格源断了。BTC 5 分钟连着 3 轮平局(最近一轮 00:55–01:00); ETH 5 分钟 00:55–01:00 这一轮判了平局(起止价都是 3,001.5, 价格没变)。平局时两边每份各兑 0.5, 先别下单, 等恢复正常再说。"
        })
    );
    assert_eq!(
        found["one"],
        json!({"bad": false, "title": "有一轮判了平局", "text": "ETH 5 分钟 00:55–01:00 这一轮判了平局(起止价都是 3,001.5, 价格没变)。平局时两边每份各兑 0.5。"})
    );
    assert_eq!(
        found["both"],
        json!({"bad": false, "title": "有 2 轮判了平局", "text": "BTC 5 分钟 00:40–00:45、00:50–00:55 这 2 轮判了平局(起止价 5 → 6)。平局时两边每份各兑 0.5。"})
    );
    assert_eq!(found["none"], json!(null));
    assert_eq!(found["lone"], json!([false, "有一轮判了平局"]), "单独的一轮平局不加重, 哪怕一小时内早些时候连着平过");
    assert_eq!(found["prices"], json!(["59,938.365", "3,001.5", "100", "0.25", "–"]));
    assert_eq!(found["notes"], json!(["起止价都是 1.5, 价格没变", "起止价 1 → 2", ""]));
    assert_eq!(found["dated"], "12-02 23:55–00:00", "平局记录里的时间带日期");
}

#[test]
fn tie_log_tables_and_poll_timing() {
    let body = format!(
        "{SETUP}{}",
        r#"
        const calc = PB.calc, view = calc.tieView(reply, 'crypto', now);
        const rows = calc.tieRows(view).map((row) => [brief(row.tie), row.run, row.with]);
        // 收盘后第 15 ~ 120 秒 5 秒问一次; 别的时候最多 20 秒, 快到那段时间了就等到那时候
        const waits = [0, 10, 15, 30, 119, 120, 200, 290, 299].map((since) => calc.tieWait(base + since));
        output({ days: calc.tieDays(view), rows, waits, nothing: [calc.tieDays(calc.tieView(null, 'all', now)), calc.tieRows(null)], bad: calc.tieWait(NaN) });
    "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["days"],
        json!([
            {"date": "2026-12-02", "ties": 1, "settled": 672, "markets": [{"label": "BTC 5 分钟", "ties": 1}]},
            {"date": "2026-12-03", "ties": 4, "settled": 28, "markets": [{"label": "BTC 5 分钟", "ties": 3}, {"label": "ETH 5 分钟", "ties": 1}]}
        ])
    );
    assert_eq!(
        found["rows"],
        json!([
            ["BTC 5 分钟 00:55–01:00", 3, ["ETH 5 分钟"]],
            ["ETH 5 分钟 00:55–01:00", 1, ["BTC 5 分钟"]],
            ["BTC 5 分钟 00:50–00:55", 3, []],
            ["BTC 5 分钟 00:45–00:50", 3, []],
            ["BTC 5 分钟 23:55–00:00", 1, []]
        ])
    );
    assert_eq!(found["waits"], json!([15000, 5000, 5000, 5000, 5000, 20000, 20000, 20000, 16000]));
    assert_eq!(found["nothing"], json!([[], []]));
    assert_eq!(found["bad"], json!(20000));
}

/// 平局记录能看近 24 小时: 放在第一档, 记在单独的一格里(天数那一格以前的版本只认数字); 各个请求带小时数还是天数。
#[test]
fn the_tie_log_can_show_the_last_24_hours() {
    let app = embedded("js/app.js");
    for line in [
        "  var TIE_LOG_DAYS = [{ value: '24h', label: '近 24H',",
        "    PB.store.set('tie-log-24h', value === '24h');\n    if (value !== '24h') PB.store.set('tie-log-days', value);",
        "count = days || (PB.store.get('tie-log-24h', false) ? '24h' : PB.store.get('tie-log-days', 7))",
        "      var hours = count === '24h' ? 24 : 0;\n      PB.source.ties(hours ? 0 : count, hours).then(",
        "(!hours && worst && worst.ties ? '; 最多的一天是 '",
        "'每天几轮' + (hours ? '(只数这 ' + hours + ' 小时里的)' : '')",
    ] {
        assert!(app.contains(line), "app.js 里没有这一句: {line}");
    }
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
          await PB.source.ties(0, 24);
          await PB.source.ties(7);
          await PB.source.rounds('2026-12-03', 1, 24);
          await PB.source.rounds('2026-12-03', 7);
          await PB.source.correlate('2026-12-03', 1, 24);
          await PB.source.correlate('2026-12-03', 7, 0);
          output(asked);
        })();
    "#;
    if let Some(asked) = run_node(&page(body), &json!({"data": embedded("js/data.js")})) {
        let wanted = json!([
            "/api/ties?hours=24", "/api/ties?days=7",
            "/api/rounds?hours=24", "/api/rounds?end=2026-12-03&days=7",
            "/api/correlate?hours=24", "/api/correlate?end=2026-12-03&days=7",
        ]);
        assert_eq!(asked, wanted);
    }
}

/// 平局提醒接到页面上的几处写法(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_tie_alerts_is_in_place() {
    let app = embedded("js/app.js");
    for line in [
        "  function tiesOn() { return settings.ties !== false; }",
        "    PB.source.ties(2).then(function (reply) {",
        "      var fresh = first ? [] : PB.calc.freshTies(view, ties.seen, now);",
        "    ties.toast = PB.toast(alert.text, alert.bad ? 'bad' : '', alert.bad ? 20000 : 10000);",
        "    PB.notify(alert.title, alert.text, 'predict-tie-' + last.series + '-' + last.start);",
        "    var tie = tieBanner();",
        "    done.addEventListener('click', function () { PB.store.set('tie-dismissed', newest); drawBanner(); });",
        "      tieBox.addEventListener('change', function () { PB.setTieAlerts(tieBox.checked); });",
        "    pollStatus();\n    scheduleTies(0);",
        "    if (!ties.busy) scheduleTies(300);                           // 切回来时马上看一眼有没有新的平局",
        // 页面切到后台: 单独线程每秒喊一声, 到点了由 beat 去问(页面自己的定时器在后台不准)
        "      if (ties.due && now >= ties.due) pollTies();",
    ] {
        assert!(app.contains(line), "app.js 里没有这一句: {line}");
    }
    let data = embedded("js/data.js");
    assert!(data.contains("      ties: function (days, hours) { return request('/api/ties?' + (hours ? 'hours=' + hours : 'days=' + days)); },"));
    let css = embedded("app.css");
    assert!(css.contains(".banner.tie-note.bad strong, .banner.health-note.bad strong { color: var(--red-text); }"));
}
