//! 地址页的"账号与活跃": 所选日期里每天的那一行按星期几合计(来了几天、几轮、盈亏), 最活跃的星期几、一天都没来的星期几、
//! 最长连着几天; 逐轮按星期几 × 钟点分格, 连着 3 个钟点最多的时段(可以跨零点); 第一笔成交是看板时区里的哪一天、过了几天。
//! 用 node 跑页面的数据层(全是虚构的数据); 机器上没有 node 时跳过。卡片怎么画在最后核对写法(界面另用无头浏览器走过)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 北京时间 2026-11-02(周一)到 11-15(周日)这两周, 每天一行(地址, 盈亏, 轮数, 赚, 亏, 买 Up, 买 Down, 卖 Up, 卖 Down; 金额是 USDT)。
/// 11-08(周日)一轮都还没结算, 不算有数据的日子。
const DAYS: &str = r#"
    PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 8 * 3600 };
    PB.R = { address: 0, pnl: 1, rounds: 2, wins: 3, losses: 4, buy_a: 5, buy_b: 6, sell_a: 7, sell_b: 8 };
    const M = 1e6, OFFSET = 8 * 3600, KEY = '0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1';
    const midnight = (date) => Date.parse(date + 'T00:00:00Z') / 1000 - OFFSET;
    // 这一天它的那一行(没给 = 这一天它没有成交)
    const ROWS = {
      '2026-11-02': [3, 10, 6, 4, 20, 0, 5, 0],
      '2026-11-03': [-1, 5, 2, 3, 10, 0, 0, 0],
      '2026-11-04': [4, 20, 12, 8, 30, 10, 0, 0],
      '2026-11-10': [2, 5, 3, 2, 10, 0, 0, 0],
      '2026-11-11': [-6, 30, 10, 20, 40, 20, 0, 5],
      '2026-11-12': [1, 8, 4, 4, 8, 0, 0, 0],
      '2026-11-13': [9, 50, 30, 20, 60, 0, 0, 0],
      '2026-11-15': [-2, 2, 0, 2, 2, 0, 0, 0]
    };
    const DAYS = PB.dates.list('2026-11-15', 14).map((date) => {
      const index = new Map(), row = ROWS[date];
      if (row) index.set(KEY, ['0xA1a1A1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1'].concat(row.map((value, at) => at === 1 || at === 2 || at === 3 ? value : value * M)));
      return { date, rounds: date === '2026-11-08' ? [] : [[midnight(date)]], index };
    });
    // 一轮: 日期, 几点几分开始, 盈亏, 成交额
    const round = (date, hour, minute, pnl, volume) =>
      ({ date, start: midnight(date) + hour * 3600 + minute * 60, offset: OFFSET, pnl: pnl * M, volume: volume * M });
"#;

/// 按星期几: 有数据的天数、来了几天、轮数、盈亏、成交额、赚亏的轮数、平均每个有数据的这一天几轮;
/// 平均一样多(周三、周五都是 25)时来得天数多的算最活跃; 有数据却一天都没来的(周六); 最长连着 4 天(11-10 ~ 11-13)。
#[test]
fn activity_adds_up_by_weekday() {
    let body = format!(
        "{DAYS}{}",
        r#"
        const view = PB.calc.activity(KEY, DAYS);
        // 只看三天(周一到周三): 别的星期几没有数据, 平均是 null
        const short = PB.calc.activity(KEY, DAYS.slice(0, 3));
        const nobody = PB.calc.activity('0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2', DAYS);
        output({
          totals: [view.covered, view.active, view.first, view.last, view.streak, view.rounds, view.pnl / M, view.volume / M],
          days: view.days.map((sum) => [sum.day, sum.name, sum.covered, sum.active, sum.rounds, sum.pnl / M, sum.volume / M, sum.wins, sum.losses, sum.mean]),
          picks: [view.busiest, view.quiet, view.cells, view.hours, view.window],
          short: [short.covered, short.active, short.streak, short.days.map((sum) => sum.mean), short.busiest, short.quiet],
          nobody: [nobody.covered, nobody.active, nobody.first, nobody.streak, nobody.busiest, nobody.quiet.length],
          weekdays: ['2026-11-02', '2026-11-08', '2026-12-03'].map(PB.calc.weekdayIndex)
        });
        "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["totals"], json!([13, 8, "2026-11-02", "2026-11-15", 4, 130, 10, 220]));
    assert_eq!(found["days"], json!([
        [0, "周一", 2, 1, 10, 3, 25, 6, 4, 5],
        [1, "周二", 2, 2, 10, 1, 20, 5, 5, 5],
        [2, "周三", 2, 2, 50, -2, 105, 22, 28, 25],
        [3, "周四", 2, 1, 8, 1, 8, 4, 4, 4],
        [4, "周五", 2, 1, 50, 9, 60, 30, 20, 25],
        [5, "周六", 2, 0, 0, 0, 0, 0, 0, 0],
        [6, "周日", 1, 1, 2, -2, 2, 0, 2, 2]
    ]));
    assert_eq!(found["picks"], json!([2, [5], null, null, null]));
    assert_eq!(found["short"], json!([3, 3, 3, [10, 5, 20, null, null, null, null], 2, []]));
    assert_eq!(found["nobody"], json!([13, 0, null, 0, null, 7]));
    assert_eq!(found["weekdays"], json!([0, 6, 3]));
}

/// 逐轮按星期几 × 钟点(北京时间)分格: 一格几轮、盈亏、成交额、有成交的天数, 一格最多几轮; 24 个钟点各几轮;
/// 连着 3 个钟点最多的一段: 21 ~ 24 点占了 3/4; 都在半夜的那一段跨零点(23 点到 2 点); 两头没有成交的钟点不算在里面。
#[test]
fn activity_cells_and_the_busiest_hours() {
    let body = format!(
        "{DAYS}{}",
        r#"
        const ROUNDS = [
          round('2026-11-02', 21, 0, 1, 2), round('2026-11-02', 21, 5, 2, 3), round('2026-11-02', 22, 5, -1, 1),
          round('2026-11-04', 21, 30, 4, 4), round('2026-11-04', 23, 55, -3, 3),
          round('2026-11-11', 21, 10, 1, 1), round('2026-11-11', 0, 5, 2, 2),
          round('2026-11-15', 3, 0, -2, 2)
        ];
        const view = PB.calc.activity(KEY, DAYS, ROUNDS);
        const cell = (day, hour) => { const it = view.cells[day][hour]; return it && [it.rounds, it.pnl / M, it.volume / M, it.days]; };
        const night = PB.calc.activity(KEY, DAYS, [
          round('2026-11-02', 23, 0, 1, 1), round('2026-11-02', 23, 30, 1, 1), round('2026-11-03', 0, 10, 1, 1), round('2026-11-03', 1, 20, 1, 1)
        ]);
        const none = PB.calc.activity(KEY, DAYS, []);
        // 只在 10 点来过: 两头没有成交的钟点去掉; 9 点和 11 点来过: 中间的 10 点留着
        const ten = PB.calc.activity(KEY, DAYS, [round('2026-11-02', 10, 0, 1, 1), round('2026-11-02', 10, 5, 1, 1), round('2026-11-04', 10, 30, 1, 1)]);
        const apart = PB.calc.activity(KEY, DAYS, [round('2026-11-02', 9, 0, 1, 1), round('2026-11-02', 11, 5, 1, 1)]);
        output({
          cells: [cell(0, 21), cell(2, 21), cell(2, 0), cell(2, 23), cell(6, 3), cell(1, 21)],
          filled: view.cells.map((line) => line.filter(Boolean).length),
          hours: view.hours.map((count, hour) => count ? [hour, count] : null).filter(Boolean),
          facts: [view.peak, view.activeHours, view.window],
          night: night.window,
          none: [none.cells.length, none.hours.reduce((a, b) => a + b, 0), none.activeHours, none.peak, none.window],
          trimmed: [ten.window, apart.window]
        });
        "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["cells"], json!([[2, 3, 5, 1], [2, 5, 5, 2], [1, 2, 2, 1], [1, -3, 3, 1], [1, -2, 2, 1], null]));
    assert_eq!(found["filled"], json!([2, 0, 3, 0, 0, 0, 1]));
    assert_eq!(found["hours"], json!([[0, 1], [3, 1], [21, 4], [22, 1], [23, 1]]));
    assert_eq!(found["facts"], json!([2, 5, {"from": 21, "to": 0, "rounds": 6, "share": 0.75}]));
    assert_eq!(found["night"], json!({"from": 23, "to": 2, "rounds": 4, "share": 1}));
    assert_eq!(found["none"], json!([7, 0, 0, 0, null]));
    assert_eq!(found["trimmed"], json!([{"from": 10, "to": 11, "rounds": 3, "share": 1}, {"from": 9, "to": 12, "rounds": 2, "share": 1}]));
}

/// 第一笔成交是看板时区里的哪一天(北京时间过了零点就是第二天), 到今天过了几天。
#[test]
fn first_trade_day_and_age() {
    let body = r#"
        PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 8 * 3600 };
        const utc = { timezone: 'UTC', utcOffset: 0 };
        const shanghai = [PB.calc.localDate(1741947443), PB.calc.localDate(1741969800), PB.calc.localDate(1741967999)];
        PB.meta = utc;
        output({
          shanghai,
          utc: PB.calc.localDate(1741969800),
          between: [PB.calc.daysBetween('2025-03-14', '2026-12-03'), PB.calc.daysBetween('2026-12-03', '2026-12-03'), PB.calc.daysBetween('2026-03-28', '2026-03-30')]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["shanghai"], json!(["2025-03-14", "2025-03-15", "2025-03-14"]));
    assert_eq!(found["utc"], json!("2025-03-14"));
    assert_eq!(found["between"], json!([629, 0, 2]));
}

/// 全平台与本地缓存活跃天数汇总: 连续天数、老账号 30/90 天窗口、年轻账号按首次交易起算(allTime)、离线缓存与本地多天缓存。
#[test]
fn platform_and_local_activity_summaries() {
    let body = r#"
        PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 8 * 3600 };
        const streak = [
          PB.calc.dateStreak([]),
          PB.calc.dateStreak(['2026-12-03']),
          PB.calc.dateStreak(['2026-12-03', '2026-12-01', '2026-12-02', '2026-12-02', '2026-11-28'])
        ];
        // 老账号(首次交易早于 30 天前): 按近 30 天算, 允许展开查近 90 天
        const veteran = PB.calc.platformActivity({
          state: 'done', days: 30, since: '2026-11-04', windowSince: '2026-11-04', until: '2026-12-03',
          covered: 30, dates: ['2026-11-05', '2026-11-28', '2026-11-29', '2026-11-30', '2026-12-02', '2026-12-03']
        }, '2026-06-01', '2026-12-03');
        // 年轻账号(首次交易在 30 天窗口内, 即使 /api/activity 尚未拿到 firstDate): 收到 firstDate 后自动按首次交易起算
        const young = PB.calc.platformActivity({
          state: 'done', days: 30, since: '2026-11-04', windowSince: '2026-11-04', until: '2026-12-03',
          covered: 30, dates: ['2026-11-29', '2026-12-01', '2026-12-03']
        }, '2026-11-29', '2026-12-03');
        // 已展开到 90 天: 不再提示展开, 同时统计近 30 天
        const wide = PB.calc.platformActivity({
          state: 'done', days: 90, since: '2026-09-05', windowSince: '2026-09-05', until: '2026-12-03',
          covered: 90, dates: ['2026-09-10', '2026-10-15', '2026-11-20', '2026-12-03']
        }, '2026-06-01', '2026-12-03');
        // 离线仅核对过 10 天
        const offline = PB.calc.platformActivity({
          state: 'offline', days: 30, since: '2026-11-04', windowSince: '2026-11-04', until: '2026-12-03',
          covered: 10, dates: ['2026-12-01', '2026-12-02']
        }, null, '2026-12-03');
        const local = PB.calc.localActivity({
          series: 'btc-updown-5m', covered: 12, total: 12, pending: 0, failed: 0,
          from: '2026-11-22', to: '2026-12-03',
          dates: ['2026-11-22', '2026-11-25', '2026-11-26', '2026-11-27', '2026-12-03']
        });
        const zero = PB.calc.platformActivity({
          state: 'done', days: 30, since: '2026-11-04', windowSince: '2026-11-04', until: '2026-12-03',
          allTime: true, covered: 30, dates: [], firstDate: null
        }, null, '2026-12-03');
        output({
          streak,
          veteran: [veteran.active, veteran.covered, veteran.allTime, veteran.canExpand, veteran.streak, veteran.recent7, veteran.last],
          young: [young.active, young.covered, young.allTime, young.canExpand, young.since, young.streak],
          wide: [wide.active, wide.covered, wide.canExpand, wide.recent30],
          offline: [offline.state, offline.active, offline.covered, offline.total],
          local: [local.active, local.covered, local.streak, local.first, local.last],
          zero: [zero.allTime, zero.firstDate]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["streak"], json!([0, 1, 3]));
    assert_eq!(found["veteran"], json!([6, 30, false, true, 3, 5, "2026-12-03"]));
    assert_eq!(found["young"], json!([3, 5, true, false, "2026-11-29", 1]));
    assert_eq!(found["wide"], json!([4, 90, false, 2]));
    assert_eq!(found["offline"], json!(["offline", 2, 10, 30]));
    assert_eq!(found["local"], json!([5, 12, 3, "2026-11-22", "2026-12-03"]));
    assert_eq!(found["zero"], json!([false, null]));
}

#[test]
fn page_glue_for_activity_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/data.js",
        &[
            "      account: function (address) { return request('/api/account?address=' + address); },",
            "      activity: function (address, days) { return request('/api/activity?address=' + address + '&days=' + (days || 30)); },",
            "      account: function (address) { return ok({ address: address.toLowerCase(), state: 'snapshot' }); },",
            "      if (answer && answer.state === 'done' && !answer.rough) accountsKnown.set(key, answer);",
            "  calc.platformActivity = function (platform, firstDate, today) {",
            "  calc.localActivity = function (local) {",
        ],
    );
    expect(
        "js/address.js",
        &[
            "      var activity = drawActivity(address, range, rounds, pickSlot);",
            "      box.appendChild(targets.activity = activity.card);",
            "    var view = calc.activity(address.toLowerCase(), range.days, rounds);",
            "    var history = activityHistoryTiles(address, view, span);",
            "    if (state.hourDay != null && calc.weekdayIndex(item.date) !== state.hourDay) return false;",
            "        if (!tile.isConnected) return;     // 已经换到别的页面了",
            "        if (wait && ++tries > ACCOUNT_TRIES) { show({ state: 'slow' }); return; }",
            "        again.textContent = left > 0 ? left + ' 秒后可以再查' : '再查一次';",
            "  var ACCOUNT_BASIS = '按第一笔成交算, 不是注册日期';",
            "      function pickSlot(day, hour) { pickHour(hour, false, null, day); }",
        ],
    );
    expect("js/ui.js", &["      var key = row.key != null ? row.key : row.date, name = row.head != null ? row.head : row.date;"]);
}

/// 离线快照里的本地活跃统计, 以及 refreshStatus/applyStatus 遇到已有日期签名变化或新出现有结算/缺失轮次日期时都能识别。
#[test]
fn snapshot_activity_and_apply_status_handle_new_dates() {
    use super::page::embedded;
    use crate::fixtures::{ME, OTHER};
    use crate::web::snapshot::pack;

    let day1 = pack(&json!({"date": "2026-12-01", "slots": 288, "settled": 2, "missing": 0, "complete": true, "rounds": [[1796054400]], "rows": [[ME, 10]]}));
    let day2 = pack(&json!({"date": "2026-12-02", "slots": 288, "settled": 2, "missing": 0, "complete": true, "rounds": [[1796140800]], "rows": [[OTHER, 5]]}));
    let body = r#"
        const vm = require('vm');
        global.location = { pathname: '/', search: '', reload: () => {} };
        global.document = {
          getElementById: (id) => id === 'snapshot-data' ? { textContent: JSON.stringify(input.blob) } : null
        };
        const emitted = [];
        (async () => {
          vm.runInThisContext(input.inflate);
          vm.runInThisContext(input.data);
          PB.on('status', (changed) => emitted.push(changed));
          await PB.data.init();
          const day = await PB.source.day('2026-12-01');
          const snapAct = await PB.source.activity(input.me, 30);
          const localSummary = PB.calc.localActivity(snapAct.local);

          let step = 0;
          PB.source.status = () => {
            step += 1;
            if (step === 1) {
              return Promise.resolve({
                now: 1796313660, today: '2026-12-05', sync: { enabled: false, jobs: [] },
                days: [
                  { date: '2026-12-01', signature: 's1', settled: 2, missing: 0 },
                  { date: '2026-12-02', signature: 's2-changed', settled: 2, missing: 0 },
                  { date: '2026-12-03', signature: 's3', settled: 4, missing: 0 },
                  { date: '2026-12-04', signature: 's4', settled: 0, missing: 2 },
                  { date: '2026-12-05', signature: 's5', settled: 0, missing: 0 }
                ]
              });
            }
            return Promise.resolve({
              now: 1796313720, today: '2026-12-05', sync: { enabled: false, jobs: [] },
              days: [
                { date: '2026-12-01', signature: 's1', settled: 2, missing: 0 },
                { date: '2026-12-02', signature: 's2-changed', settled: 2, missing: 0 },
                { date: '2026-12-03', signature: 's3', settled: 4, missing: 0 },
                { date: '2026-12-04', signature: 's4', settled: 0, missing: 2 },
                { date: '2026-12-05', signature: 's5-active', settled: 1, missing: 0 }
              ]
            });
          };
          const firstRefresh = await PB.data.refreshStatus();
          const secondRefresh = await PB.data.refreshStatus();
          output({
            dayRows: (day.rows || []).length,
            platformState: snapAct.platform.state,
            local: snapAct.local,
            localActive: localSummary.active,
            firstRefresh,
            secondRefresh,
            emitted
          });
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let blob = json!({
        "meta": {
            "series": "btc-updown-5m",
            "timezone": "Asia/Shanghai",
            "utcOffset": 28800,
            "snapshot": true,
            "fields": ["address", "pnl"],
            "recordFields": ["pnl"],
            "roundFields": ["start"]
        },
        "status": {
            "now": 1796313600,
            "today": "2026-12-03",
            "sync": { "enabled": false, "jobs": [] },
            "days": [
                { "date": "2026-12-01", "signature": "s1", "settled": 2, "missing": 0 },
                { "date": "2026-12-02", "signature": "s2", "settled": 2, "missing": 0 }
            ]
        },
        "days": {
            "2026-12-01": day1,
            "2026-12-02": day2
        }
    });
    let Some(found) = run_node(&page(body), &json!({"inflate": embedded("js/inflate.js"), "data": embedded("js/data.js"), "blob": blob, "me": ME})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["dayRows"], json!(1));
    assert_eq!(found["platformState"], json!("snapshot"));
    assert_eq!(
        found["local"],
        json!({
            "series": "btc-updown-5m",
            "covered": 2,
            "total": 2,
            "pending": 0,
            "failed": 0,
            "from": "2026-12-01",
            "to": "2026-12-02",
            "dates": ["2026-12-01"]
        })
    );
    assert_eq!(found["localActive"], json!(1));
    assert_eq!(found["firstRefresh"], json!(["2026-12-02", "2026-12-03", "2026-12-04"]));
    assert_eq!(found["secondRefresh"], json!(["2026-12-05"]));
    assert_eq!(found["emitted"], json!([["2026-12-02", "2026-12-03", "2026-12-04"], ["2026-12-05"]]));
}

