//! 断线: 什么时候算连不上看板(十五秒内要看得出来, 一个请求出了岔子不算)、请求卡住了怎么办、旧数据怎么留着怎么写。
//! 不开浏览器, 用 node 跑页面的数据层; 红条、变淡、自动收起另用无头浏览器走过(真的把看板停掉、把连接卡住)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 没连上以后再试一次还是没连上(隔了一秒半), 或者三秒里没有哪个请求得到回答, 或者定时问的那几个四秒半没有回音: 算断了; 有一个得到回答就算又连上。
/// 网络抖一下(同时在路上的几个一起断、马上又好了)、某一个请求自己出岔子、要算很久的请求等超时了: 都不算。
#[test]
fn a_cut_line_is_noticed_and_a_hiccup_is_not() {
    let body = r#"
        const say = (net, now) => { const look = net.look(now); return look ? [look.since, look.why] : null; };
        const out = {};
        let net = PB.netWatch(1000), one, two;
        const ok = (at) => net.done(net.begin(at, 8000, true), at + 20), bad = (at, why) => net.fail(net.begin(at, 8000, true), at + 5, why || '连不上看板');
        ok(2000);
        bad(11000);
        out.twice = [say(net, 11500), net.shaky()];
        bad(12000);
        out.twice.push(say(net, 12500), say(net, 12510), say(net, 60000));
        ok(61000);
        out.twice.push(say(net, 61100), net.shaky());

        net = PB.netWatch(1000);            /* 一秒里连着两次没连上, 马上又好了: 不闪一下红条 */
        ok(2000); bad(5000); bad(5600);
        out.blink = [say(net, 6000)];
        ok(6300);
        out.blink.push(say(net, 7000), say(net, 20000));

        net = PB.netWatch(1000);            /* 只有一次没连上, 之后三秒也没有哪个请求成功 */
        ok(2000); bad(5000);
        out.alone = [say(net, 7900), say(net, 8010)];

        net = PB.netWatch(1000);            /* 网络抖一下: 同时在路上的三个一起断, 一秒后又好了 */
        const flying = [1, 2, 3].map(() => net.begin(5000, 8000, true));
        flying.forEach((ticket) => net.fail(ticket, 5500, '连不上看板'));
        out.hiccup = [say(net, 5600), say(net, 6500)];
        ok(6600);
        out.hiccup.push(say(net, 9000));

        net = PB.netWatch(1000);            /* 连接卡住: 没有回音, 也不报错 */
        ok(2000);
        one = net.begin(11000, 8000, true, () => stopped.push('one'));
        const stopped = [];
        out.silent = [say(net, 15400), say(net, 15500)];
        net.sweep(18900); net.sweep(19000); net.sweep(20000);
        out.silent.push(stopped.slice());
        net.fail(one, 19010, '看板没有回应');
        out.silent.push(say(net, 19100));
        two = net.begin(21500, 8000, true, () => stopped.push('two'));
        net.hurry();                        /* 人点了"马上重试" */
        out.silent.push(stopped.slice());
        ok(21600);
        out.silent.push(say(net, 21700));

        net = PB.netWatch(1000);            /* 要算很久的请求: 等超时了不算断线; 它在等的时候别的照样有回答 */
        const heavy = net.begin(2000, 240000, false, () => {});
        ok(3000); ok(200000);
        out.heavy = [say(net, 204000)];
        net.sweep(242000); net.fail(heavy, 242010, '看板没有回应');
        out.heavy.push(say(net, 250000), net.shaky());

        net = PB.netWatch(1000);            /* 六条连接都被慢的占着, 问状态的在排队: 不急着说没有回应, 也不掐它; 一直都没有动静才算 */
        ok(2000);
        const slow = [1, 2, 3, 4, 5, 6].map(() => net.begin(3000, 240000, false)), kept = [];
        net.begin(10000, 8000, true, () => kept.push('status'));
        out.queued = [say(net, 26400)];
        net.sweep(26400);
        out.queued.push(kept.length, say(net, 26500));
        net.done(slow[0], 26600);           /* 轮到它了(只剩六个): 照平时的算, 从刚才那个回答起 */
        out.queued.push(say(net, 26700), say(net, 31000), say(net, 31100));

        net = PB.netWatch(1000);            /* 某一个请求自己断了, 它出发以后别的得到过回答 */
        const own = net.begin(2000, 240000, false);
        ok(3000); net.fail(own, 3500, '连不上看板');
        out.own = [say(net, 9000), net.shaky()];
        output(out);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let cut = json!([2020, "连不上看板"]);
    assert_eq!(found["twice"], json!([null, true, null, cut, cut, null, false]));
    assert_eq!(found["blink"], json!([null, null, null]));
    assert_eq!(found["alone"], json!([null, cut]));
    assert_eq!(found["hiccup"], json!([null, null, null]));
    assert_eq!(found["silent"], json!([null, [2020, "看板没有回应"], ["one"], [2020, "看板没有回应"], ["one", "two"], null]));
    assert_eq!(found["heavy"], json!([null, null, false]));
    assert_eq!(found["queued"], json!([null, 0, [2020, "看板没有回应"], null, null, [26600, "看板没有回应"]]));
    assert_eq!(found["own"], json!([null, false]));
}

/// 请求那一层: 看板自己报的错(带着 error)说明连得上; 前面代理给的 502、说是成功却只收到一半的, 都算没连上, 错误上标明(cut);
/// 等太久的掐掉。保存东西的请求回答坏了不报错(不知道存上没有, 由保存的地方处理)。
#[test]
fn answers_errors_and_hung_requests_are_told_apart() {
    let body = r#"
        const vm = require('vm');
        let now = 1000000, next = null, signals = [];
        Date.now = () => now;
        global.location = { reload: () => {} };
        global.document = { getElementById: () => null };
        const answer = (status, body) => () => Promise.resolve({ status, ok: status >= 200 && status < 300, json: () => body === undefined ? Promise.reject(new Error('Unexpected end of JSON input')) : Promise.resolve(body) });
        global.fetch = (path, options) => { signals.push(options && options.signal); return next(options); };
        const outcome = (promise) => promise.then((value) => ['ok', value], (error) => [error.message, !!error.cut, error.status || null]);
        (async () => {
          next = answer(200, { series: 'btc-updown-5m', days: [] });
          vm.runInThisContext(require('fs').readFileSync(input.path, 'utf8'));
          await PB.data.init().catch(() => {});
          const seen = {}, shaky = () => [PB.net.shaky(), !!PB.net.look(now)];
          next = answer(200, { days: [], now: 5 });
          seen.fine = (await outcome(PB.source.status())).concat(shaky());
          next = answer(500, { error: '缓存读不出来' });
          seen.own = (await outcome(PB.source.status())).concat(shaky());
          next = answer(502, { error: '接口错误: 超时' });
          seen.upstream = (await outcome(PB.source.live())).concat(shaky());
          next = answer(502, undefined);
          now += 1000;
          seen.proxy = (await outcome(PB.source.status())).concat(shaky());
          next = answer(404, { status: 'error', message: 'Application not found' });
          now += 2000;
          seen.gone = (await outcome(PB.source.status())).concat(shaky());
          next = answer(200, { days: [], now: 5 });
          now += 1000;
          seen.back = (await outcome(PB.source.status())).concat(shaky());
          next = answer(200, undefined);
          now += 1000;
          seen.half = (await outcome(PB.source.day('2026-12-03'))).concat(shaky());
          seen.saving = await outcome(PB.source.saveRemarks({}));
          next = () => Promise.reject(new TypeError('Failed to fetch'));
          seen.down = await outcome(PB.source.day('2026-12-03'));
          /* 卡住: 一直没有回答, 掐掉的时候 fetch 才报错 */
          next = answer(200, { days: [], now: 5 });
          now += 1000;
          await PB.source.status();
          signals = [];
          next = (options) => new Promise((resolve, reject) => options.signal.addEventListener('abort', () => reject(new Error('aborted'))));
          const status = outcome(PB.source.status()), day = outcome(PB.source.day('2026-12-03'));
          now += 4400;
          PB.net.sweep(now);
          seen.waiting = [!!PB.net.look(now), signals.map((signal) => signal.aborted)];
          now += 100;
          seen.silent = PB.net.look(now);
          now += 3500;
          PB.net.sweep(now);
          seen.dropped = [await status, signals.map((signal) => signal.aborted)];
          seen.still = PB.net.look(now);
          now += 292000;
          PB.net.sweep(now);
          seen.patient = [await day, signals.map((signal) => signal.aborted)];
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/js/data.js");
    let Some(found) = run_node(&page(body), &json!({"path": path.to_string_lossy()})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["fine"], json!(["ok", {"days": [], "now": 5}, false, false]));
    assert_eq!(found["own"], json!(["缓存读不出来", false, 500, false, false]), "看板报的错: 连得上");
    assert_eq!(found["upstream"], json!(["接口错误: 超时", false, 502, false, false]), "看板说它连不上 Predict, 不是我们连不上看板");
    assert_eq!(found["proxy"], json!(["请求失败(502)", true, 502, true, false]));
    assert_eq!(found["gone"], json!(["请求失败(404)", true, 404, true, true]), "第二次还是没连上: 断了");
    assert_eq!(found["back"], json!(["ok", {"days": [], "now": 5}, false, false]));
    assert_eq!(found["half"], json!(["看板的回答读不出来, 可能只收到了一半", true, null, true, false]), "以前当成\"没有数据\"用了");
    assert_eq!(found["saving"], json!(["ok", null]));
    assert_eq!(found["down"], json!(["连不上看板服务, 它还在运行吗?", true, null]));
    assert_eq!(found["waiting"], json!([false, [false, false]]));
    assert_eq!(found["silent"]["why"], "看板没有回应");
    assert_eq!(found["dropped"], json!([["看板一直没有回应, 先不等了", true, null], [true, false]]), "数据状态 8 秒就掐掉, 一天的数据接着等");
    assert_eq!(found["still"], found["silent"], "掐掉以后还是说看板没有回应, 从几点起也不变");
    assert_eq!(found["patient"], json!([["看板一直没有回应, 先不等了", true, null], [true, true]]));
}

/// 状态回答是空的、缺东西: 不换上(以前换上了, 页面的自动更新从此就停了), 照原来的接着用。
#[test]
fn an_empty_status_answer_is_not_used() {
    let body = r#"
        const events = [];
        PB.on('status', (changed) => events.push(changed));
        const good = (signature) => ({ now: Date.now() / 1000 + 60, today: '2026-12-03', days: [{ date: '2026-12-03', signature: signature }], sync: { jobs: [] } });
        let reply = good('a');
        PB.source = { status: () => Promise.resolve(reply) };
        const ask = () => PB.data.refreshStatus().then(() => 'ok', (error) => error.message);
        (async () => {
          const seen = [await ask()];
          for (const odd of [null, '', [], {}, { days: null }, { days: {} }]) { reply = odd; seen.push(await ask()); }
          seen.push(PB.status.days[0].signature, Math.round(PB.clockSkew));
          reply = { days: [{ date: '2026-12-03', signature: 'b' }] };
          seen.push(await ask(), PB.status.days[0].signature, Math.round(PB.clockSkew), events);
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let odd = "看板回答的数据状态格式不对";
    assert_eq!(found, json!(["ok", odd, odd, odd, odd, odd, odd, "a", 60, "ok", "b", 60, [[], ["2026-12-03"]]]));
}

/// 一天的数据没刷新成功: 以前要到的那一份照样用(写明是哪天、为什么、什么时候的), 下次照样重新要, 要到了就换上;
/// 一次都没要到过的才算没读出来。请求在路上时又结算了一轮: 再要一次, 不拿旧的那份充数。
#[test]
fn a_failed_refresh_keeps_the_day_it_had() {
    let body = r#"
        /* 每天一个地址, 盈亏写成已结算的轮数: 合计里看得出用的是哪一份 */
        const raw = (date, settled) => ({ date: date, utcOffset: 28800, interval: 300, slots: 288, first: 0, settled: settled, signature: date + '#' + settled, complete: false, missing: [], rounds: [], rows: [[input.a, settled, 0]] });
        PB.meta = { interval: 300, utcOffset: 28800 };
        PB.R = { address: 0, pnl: 1, last: 2, daysActive: 3 };
        let now = 1796227200000, board = {}, down = new Set(), asked = [], late = null;
        Date.now = () => now;
        PB.source = {
          status: () => Promise.resolve({ now: now / 1000, today: '2026-12-03', days: Object.keys(board).map((date) => ({ date: date, signature: date + '#' + board[date], settled: board[date] })), sync: { jobs: [] } }),
          day: (date) => {
            asked.push(date);
            if (down.has(date)) return Promise.reject(new Error('连不上看板服务, 它还在运行吗?'));
            const reply = raw(date, board[date]);
            return late ? late(reply) : Promise.resolve(reply);
          }
        };
        const look = async (count) => {
          asked = [];
          const range = await PB.data.range('2026-12-03', count || 2);
          return { days: range.days.map((day) => day.signature), sum: range.row(input.a)[1], failed: range.failed.map((item) => item.date), kept: range.kept.map((item) => [item.date, item.error, item.at - 1796227200000]), asked: asked.slice() };
        };
        const tick = async (ms) => { now += ms; await PB.data.refreshStatus(); now += 1; };
        (async () => {
          const seen = {};
          board = { '2026-12-02': 288, '2026-12-03': 5 };
          await tick(0);
          seen.first = await look();
          board['2026-12-03'] = 6;
          await tick(60000);
          down.add('2026-12-03');
          seen.kept = await look();
          seen.again = await look();                       /* 还是不行: 每次都重新要, 旧的照用 */
          down.clear();
          seen.back = await look();
          board['2026-12-03'] = 7;
          await tick(60000);
          down.add('2026-12-03'); down.add('2026-12-01');
          seen.three = await look(3);                      /* 12-01 一次都没要到过 */
          down.clear();
          /* 要的时候是 7 轮, 路上又结算了一轮(状态先知道了) */
          let turn = 0;
          late = (reply) => { turn++; if (turn > 1) return Promise.resolve(raw(reply.date, board[reply.date])); board[reply.date] = 8; return tick(1000).then(() => reply); };
          seen.moved = await look(1);
          late = null;
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": "0xA1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    let lost = "连不上看板服务, 它还在运行吗?";
    assert_eq!(found["first"], json!({"days": ["2026-12-02#288", "2026-12-03#5"], "sum": 293, "failed": [], "kept": [], "asked": ["2026-12-02", "2026-12-03"]}));
    assert_eq!(found["kept"], json!({"days": ["2026-12-02#288", "2026-12-03#5"], "sum": 293, "failed": [], "kept": [["2026-12-03", lost, 1]], "asked": ["2026-12-03"]}), "以前这一天整个丢掉, 榜单一下空了");
    assert_eq!(found["again"], found["kept"]);
    assert_eq!(found["back"], json!({"days": ["2026-12-02#288", "2026-12-03#6"], "sum": 294, "failed": [], "kept": [], "asked": ["2026-12-03"]}));
    assert_eq!(
        found["three"],
        json!({"days": ["2026-12-02#288", "2026-12-03#6"], "sum": 294, "failed": ["2026-12-01"], "kept": [["2026-12-03", lost, 60002]], "asked": ["2026-12-01", "2026-12-03"]})
    );
    assert_eq!(found["moved"], json!({"days": ["2026-12-03#8"], "sum": 8, "failed": [], "kept": [], "asked": ["2026-12-03", "2026-12-03"]}));
}

/// 断线红条、"没刷新成功"那几句怎么写。
#[test]
fn what_the_page_says_when_data_is_old() {
    let body = r#"
        const at = 1796227200000 + 5 * 3600000, now = at / 1000 + 30, day = 86400000;       /* 12-03 05:00:00(UTC+8) */
        PB.clockSkew = 0;
        const cut = (look, offline) => PB.calc.cutNote(look, offline, 28800, now), error = '连不上看板服务, 它还在运行吗?';
        const note = (range, single) => { const got = PB.calc.coverageNote(range, single, 28800, now); return got && [got.title, got.text]; };
        const range = (failed, kept) => ({ days: [1, 2, 3], dates: [1, 2, 3, 4], failed: failed, kept: kept });
        output({
          titles: [cut({ since: at, why: '连不上看板' }), cut({ since: at, why: '看板没有回应' }), cut({ since: at, why: '看板没起来, 可能正在重启: 502' }), cut({ since: at, why: '连不上看板' }, true), cut({ since: at, why: '缓存读不出来', sick: true }, true)].map((one) => one.title),
          hint: [cut({ since: at, why: '' }).hint, cut({ since: at - day, why: '' }).hint],
          age: [3, 89.4, 90, 3500, 3600, 7500, 90000].map(PB.calc.lasting),
          line: PB.calc.cutAge(25),
          none: [note(range([], [])), note({ days: [], dates: [] }), note(range([{ date: '2026-12-02', error: error }], []), true)],
          failed: note(range([{ date: '2026-12-01', error: error }, { date: '2026-12-02', error: error }], [])),
          kept: note(range([], [{ date: '2026-12-03', error: error, at: at }]), true),
          both: note(range([{ date: '2026-12-01', error: '数据坏了' }], [{ date: '2026-12-02', error: error, at: at }, { date: '2026-12-03', error: error, at: at - day }]))
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["titles"],
        json!(["连不上看板", "连不上看板(看板没有回应)", "连不上看板(看板没起来, 可能正在重启: 502)", "这台设备断网了", "看板出错了(缓存读不出来)"])
    );
    assert_eq!(
        found["hint"],
        json!(["从 05:00 起就没有新数据了, 正在自动重试, 连上了这一条会自己收起", "从 12-02 05:00 起就没有新数据了, 正在自动重试, 连上了这一条会自己收起"])
    );
    assert_eq!(found["age"], json!(["3 秒", "89 秒", "2 分钟", "58 分钟", "1 小时", "2 小时 5 分", "25 小时"]));
    assert_eq!(found["line"], "已经 25 秒没有新数据, 页面上的都是旧的, 先别照着下单");
    assert_eq!(found["none"], json!([null, null, null]));
    assert_eq!(
        found["failed"],
        json!(["已计入 3 / 4 天", "12-01、12-02 读取失败(连不上看板服务, 它还在运行吗?) · 下面的合计、排名和导出的 CSV 只算读到的日子"])
    );
    assert_eq!(found["kept"], json!(["数据没刷新成功", "12-03 没刷新成功(连不上看板服务, 它还在运行吗?), 用的还是 05:00 的数据"]));
    assert_eq!(
        found["both"],
        json!(["已计入 3 / 4 天", "12-01 读取失败(数据坏了) · 下面的合计、排名和导出的 CSV 只算读到的日子 · 12-02、12-03 没刷新成功(连不上看板服务, 它还在运行吗?), 用的还是 12-02 05:00 的数据"]),
        "几天不一样早的写最早的"
    );
}

/// 接到页面上的几处写法: 每秒看一次断没断线(红条在顶栏里, 往下滚也看得见), 断了以后红条一直走着时间; 又连上了马上全部重新问、
/// 没读出来的重新读; 同一页没刷新成功时留着旧页面; 实时监控断线时倒计时接着走, 旧数据标明。
#[test]
fn page_glue_for_a_cut_line_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    expect(
        "js/app.js",
        &[
            "  setInterval(beat, 1000);",
            "    PB.net.sweep(now);",
            "    if (shaky && !probed) askStatus();        // 有一个请求没连上: 马上问一次数据状态, 看是断线了还是只有那一个不行",
            "    if (!look) { if (cut) backAgain(now); return; }",
            "    if (lagging && lagging.kind === 'kept') softRefresh();",
            "      if (keep) { if (window.console) console.error(error); keepOld(error); return; }",
            "  ['online', 'offline'].forEach(function (name) { window.addEventListener(name, function () { if (started) pollNow(); }); });",
            "ui.popover(settingsButton, buildSettings))), nodes.cut, nodes.routeBar));",
        ],
    );
    expect(
        "js/live.js",
        &[
            "    latest = data || latest;\n    showStamp();\n    if (!data) return;           // 没连上: 上一次的数留着(变淡、标红), 倒计时接着走, 不停在那一刻冒充现在",
            "    parts.box.classList.toggle('live-cut', stamp.bad);",
            "    parts.book.classList.toggle('is-stale', !!raw && doubtful);",
        ],
    );
    expect("app.css", &[".live-cut .live-data, .live-cut .live-price, .live-cut .live-facts, .is-stale { opacity: 0.5; }"]);
}
