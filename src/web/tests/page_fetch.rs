//! 页面上的"拉取数据"(顶上)和走势图上的"补拉缺的 N 天": 哪几天还没拉全、补拉的进度、一天一天地排进看板的队列。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。按钮那几行直接改页面元素, 在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 还没拉全的日子: 一轮都没有的按一整天(288 轮)算; 今天以后的、已经在排队的不算; 拉全了的不算;
/// 走势图上(给了"昨天")今天、昨天只差一两轮的也不算(看板马上会自动补上), 再早的差一轮也算。
#[test]
fn days_still_to_fetch() {
    let body = r#"
        const known = {
          '2026-11-29': { ended: 288, settled: 287, missing: 0 },   /* 早些时候差 1 轮 */
          '2026-12-01': { ended: 288, settled: 288, missing: 0 },   /* 拉全了 */
          '2026-12-02': { ended: 288, settled: 280, missing: 3 },   /* 昨天: 差 5 轮(3 轮没开出来的不算差) */
          '2026-12-03': { ended: 100, settled: 99, missing: 0 }     /* 今天: 刚结束的一轮还没拉 */
        };
        const info = (date) => known[date] || null;
        const dates = ['2026-11-29', '2026-11-30', '2026-12-01', '2026-12-02', '2026-12-03', '2026-12-04'];
        output({
          all: PB.calc.behind(dates, '2026-12-03', info),
          busy: PB.calc.behind(dates, '2026-12-03', info, (date) => date === '2026-11-30'),
          none: PB.calc.behind(['2026-12-01', '2026-12-05'], '2026-12-03', info),
          fresh: PB.calc.behind(dates, '2026-12-03', info, null, '2026-12-02'),
          freshThree: PB.calc.behind(['2026-12-02'], '2026-12-03', (date) => ({ ended: 288, settled: 285, missing: 0 }), null, '2026-12-02'),
          freshFour: PB.calc.behind(['2026-12-02'], '2026-12-03', (date) => ({ ended: 288, settled: 284, missing: 0 }), null, '2026-12-02')
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["all"], json!({"dates": ["2026-11-29", "2026-11-30", "2026-12-02", "2026-12-03"], "lag": 1 + 288 + 5 + 1}));
    assert_eq!(found["busy"], json!({"dates": ["2026-11-29", "2026-12-02", "2026-12-03"], "lag": 7}));
    assert_eq!(found["none"], json!({"dates": [], "lag": 0}));
    assert_eq!(found["fresh"], json!({"dates": ["2026-11-29", "2026-11-30", "2026-12-02"], "lag": 1 + 288 + 5})); // 今天只差 1 轮: 不算
    assert_eq!(found["freshThree"], json!({"dates": [], "lag": 0})); // 差 3 轮还算"刚结束"
    assert_eq!(found["freshFour"], json!({"dates": ["2026-12-02"], "lag": 4}));
}

/// 补拉的进度: 只看这几天里页面上点了要拉(manual)、还没做完的任务; 正在拉的那个优先, 没有就是排在最前面的。
#[test]
fn progress_of_days_being_fetched() {
    let body = r#"
        const jobs = [
          { id: 1, date: '2026-12-01', kind: 'manual', state: 'done', done: 288, total: 288 },
          { id: 2, date: '2026-11-30', kind: 'manual', state: 'queued', done: 0, total: 0 },
          { id: 3, date: '2026-12-02', kind: 'manual', state: 'running', done: 120, total: 288 },
          { id: 4, date: '2026-12-03', kind: 'auto', state: 'running', done: 0, total: 1 },
          { id: 5, date: '2026-10-01', kind: 'manual', state: 'queued', done: 0, total: 0 },
          { id: 6, date: '2026-11-29', kind: 'manual', state: 'error', done: 0, total: 0 }
        ];
        const days = ['2026-11-29', '2026-11-30', '2026-12-01', '2026-12-02', '2026-12-03'];
        const brief = (found) => found && { id: found.job.id, days: found.days };
        output({
          both: brief(PB.calc.fetchProgress(days, jobs)),
          queued: brief(PB.calc.fetchProgress(days, jobs.filter((job) => job.id !== 3))),
          automatic: PB.calc.fetchProgress(['2026-12-03'], jobs),
          nothing: PB.calc.fetchProgress(days, null)
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["both"], json!({"id": 3, "days": 2}));
    assert_eq!(found["queued"], json!({"id": 2, "days": 1}));
    assert_eq!(found["automatic"], json!(null)); // 看板自己补今天新轮次的不算
    assert_eq!(found["nothing"], json!(null));
}

/// 多久再问一次数据状态: 平时 9 秒、有任务 4 秒; 每轮收盘后第 18 ~ 90 秒、还有结果没到的轮次时 3 秒;
/// 快到那段时间了就等到那时候(至少 1 秒)。轮次对齐有偏移的也照算; 每轮秒数不对就照平时。
#[test]
fn status_is_asked_often_while_a_round_result_is_due() {
    let body = r#"
        const open = 1796227200;   /* 某一轮开盘(上一轮收盘)的时刻, 每轮 300 秒 */
        const wait = (since, busy, awaiting, offset) => PB.calc.statusWait(open + (offset || 0) + since, 300, offset || 0, !!busy, awaiting !== false);
        output({
          idle: [wait(-60), wait(0), wait(10), wait(17.5), wait(18), wait(50), wait(89), wait(90), wait(200), wait(295)],
          busy: [wait(10, true), wait(16, true), wait(30, true), wait(120, true)],
          arrived: [wait(30, false, false), wait(30, true, false), wait(10, false, false)],
          shifted: [wait(30, false, true, 7), wait(-3, false, true, 7)],
          unknown: [PB.calc.statusWait(open, 0, 0, false, true), PB.calc.statusWait(open, undefined, undefined, true, true), PB.calc.statusWait(NaN, 300, 0, false, true)],
          awaiting: [
            PB.calc.awaiting([{ ended: 288, settled: 288, missing: 0 }, { ended: 3, settled: 2, missing: 0 }]),
            PB.calc.awaiting([{ ended: 288, settled: 287, missing: 0 }, { ended: 0, settled: 0, missing: 0 }]),
            PB.calc.awaiting([{ ended: 288, settled: 280, missing: 0 }, { ended: 288, settled: 285, missing: 3 }, { ended: 3, settled: 3, missing: 0 }]),
            PB.calc.awaiting([]), PB.calc.awaiting(undefined)
          ]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    // 收盘前一分钟: 平时那样 9 秒; 收盘后第 0 / 10 / 17.5 秒: 等到第 18 秒(还早的话照平时); 18 ~ 90 秒: 3 秒; 过了 90 秒: 9 秒
    assert_eq!(found["idle"], json!([9000, 9000, 8000, 1000, 3000, 3000, 3000, 9000, 9000, 9000]));
    assert_eq!(found["busy"], json!([4000, 2000, 3000, 4000]));
    assert_eq!(found["arrived"], json!([9000, 4000, 8000]), "结果都到了就照平时(还没到第 18 秒的照样等到那时)");
    assert_eq!(found["shifted"], json!([3000, 9000]));
    assert_eq!(found["unknown"], json!([9000, 4000, 9000]));
    assert_eq!(found["awaiting"], json!([true, true, false, false, false]), "只看最后两天; 没开出来的轮次不算没到");
}

/// 一天一天地排进看板的队列(一个排上了才排下一个, 按给的先后); 有一天没排上就不往下排, 说明原因;
/// 不管怎样都马上刷新一次状态(刷新不了也不算出错)。
#[test]
fn fetching_days_queues_them_one_by_one() {
    let body = r#"
        const asked = [], toasts = [];
        let flying = 0, most = 0, statuses = 0, events = 0;
        PB.toast = (text, tone) => toasts.push([text, tone || null]);
        PB.on('status', () => { events++; });
        PB.status = { days: [] };
        PB.source = {
          sync: (date) => {
            asked.push(date);
            flying++;
            most = Math.max(most, flying);
            return new Promise((resolve, reject) => setTimeout(() => {
              flying--;
              if (date === '2026-12-02') reject(new Error('已经有 62 天在排队拉取了, 等它们做完一些再加'));
              else resolve({ date: date, state: 'queued' });
            }, 2));
          },
          status: () => { statuses++; return Promise.resolve({ now: 1, today: '2026-12-03', days: [], sync: { jobs: [] } }); }
        };
        (async () => {
          const seen = {};
          await PB.data.fetchDays(['2026-11-30', '2026-12-01']);
          seen.first = [asked.splice(0), toasts.splice(0), statuses, events];
          await PB.data.fetchDays(['2026-12-01', '2026-12-02', '2026-12-03']);
          seen.second = [asked.splice(0), toasts.splice(0), statuses, events];
          PB.source.status = () => Promise.reject(new Error('连不上看板服务, 它还在运行吗?'));
          seen.third = [await PB.data.fetchDays([]).then(() => 'ok', () => 'rejected'), toasts.splice(0), events];
          seen.most = most;
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["first"], json!([["2026-11-30", "2026-12-01"], [["已开始拉取, 进度会显示在这里", null]], 1, 1]));
    assert_eq!(found["second"], json!([["2026-12-01", "2026-12-02"], [["已经有 62 天在排队拉取了, 等它们做完一些再加", "bad"]], 2, 2]));
    assert_eq!(found["third"], json!(["ok", [["已开始拉取, 进度会显示在这里", null]], 2]));
    assert_eq!(found["most"], 1); // 一个排上了才排下一个
}

/// 按钮、进度那几行: 跑不了浏览器, 核对写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_fetching_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    expect(
        "js/board.js",
        &[
            // 走势图: 这几天里页面上点了要拉的进度; 没拉全的日子(已经在排队的不算), 看板能拉数据、差得多了才给按钮
            "var progress = PB.calc.fetchProgress(dates, jobs);",
            "var behind = PB.calc.behind(dates, today, PB.dayInfo, function (date) {",
            "}, PB.dates.add(today, -1));",
            "return jobs.some(function (job) { return job.date === date && (job.state === 'queued' || job.state === 'running'); });",
            "(job.total ? ' · ' + fmt.int(job.done) + ' / ' + fmt.int(job.total) + ' 轮' : ' · 排队中') +",
            "(progress.days > 1 ? ' · 还有 ' + (progress.days - 1) + ' 天排队' : '')));",
            "if (PB.meta.online && !PB.meta.snapshot && (behind.lag > 3 || hasPast)) {",
            "}, '补拉缺的 ' + behind.dates.length + ' 天');",
            "button.disabled = true;",
            "PB.data.fetchDays(behind.dates);",
            // 按钮和进度在走势图上面那一行; 每次刷新状态都跟着变
            "var me = { card: card, dates: dates, timer: null, fetch: h('span', { class: 'trend-fetch' }), reply: null };",
            "me.drawFetch = function () { drawFetch(me.fetch, dates); };",
            "if (!trend || !trend.card.isConnected) return;\n    trend.drawFetch();",
            "me.fetch);\n      me.drawFetch();",
        ],
    );
    // 顶上的"拉取数据": 和走势图用同一套
    expect(
        "js/app.js",
        &[
            "var behind = PB.calc.behind(dates, today, PB.dayInfo);",
            "if (behind.dates.length && PB.meta.online && !running) {",
            "if (behind.lag > 3 || hasPast) {",
            "PB.data.fetchDays(behind.dates);",
            // 多久再问一次数据状态: 一轮收盘后结果快到的时候问得勤(看板能拉数据时)
            "var wait = PB.calc.statusWait(PB.now(), PB.meta.interval, PB.meta.roundOffset, busy, PB.meta.online && PB.calc.awaiting(PB.status.days));",
            // 刚才没连上的话两秒半以后就再试; 成不成都接着排下一次(以前回一次空内容, 自动更新就再也不动了)
            "statusTimer = setTimeout(askStatus, PB.net.shaky() ? Math.min(wait, 2500) : wait);",
            "    }).then(function () { statusBusy = false; pollStatus(); });",
        ],
    );
    expect("app.css", &[".trend-fetch { display: inline-flex; align-items: center; flex-wrap: wrap; gap: 6px 8px; margin-left: auto; }", ".trend-fetch:empty { display: none; }"]);
    for file in ["js/board.js", "js/app.js", "js/data.js"] {
        let text = embedded(file);
        assert!(!text.contains("innerHTML") && !text.contains("insertAdjacentHTML") && !text.contains("outerHTML"), "{file}");
    }
}
