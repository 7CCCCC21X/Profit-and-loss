//! 页面上的数能不能信: 启动时非要不可的只有 meta 和 status, 观察列表、备注名、昵称没取到也照样打开;
//! 观察列表没读出来时不许改(一存就会把看板上存着的整份冲掉), 读出来了才放开; 备注名没读出来照样能改, 存上一次就都回来了;
//! 实时监控出错时一直写着"成交更新中断"和上次成功是多久以前; 观察的地址一下来好几笔成交时, 弹的是最新的几笔。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。最后核对页面上直接改元素的那几行写法。

use serde_json::json;

use super::page::{embedded, page, run_node};
use crate::web::{record_fields, row_fields, ROUND_FIELDS};

const A: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const B: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

/// 假的看板: fetch 按路径回答; replies 里没有的路径算连不上。
const FAKE_FETCH: &str = r#"
    global.document = { getElementById: () => null };
    const replies = {};
    global.fetch = (path) => {
      const key = path.split('?')[0], reply = replies[key];
      if (!reply) return Promise.reject(new TypeError('Failed to fetch'));
      return Promise.resolve({ status: reply[0], ok: reply[0] < 300, json: () => Promise.resolve(reply[1]) });
    };
    const meta = { fields: input.rowFields, recordFields: input.recordFields, roundFields: input.roundFields, today: '2026-12-05', online: true };
    const status = { days: [], now: 1796000000, today: '2026-12-05', sync: { enabled: false, jobs: [] } };
"#;

/// 只有 meta 和 status 是非要不可的: 昵称、观察列表、备注名、API 用户标记哪样没取到都照样打开, 各自记下没取到的原因;
/// meta 没取到才打不开。
#[test]
fn the_page_opens_when_only_meta_and_status_load() {
    let body = format!(
        r#"{FAKE_FETCH}
        (async () => {{
          const seen = {{}};
          replies['/api/meta'] = [200, meta];
          replies['/api/status'] = [200, status];
          replies['/api/names'] = [500, {{ error: '昵称表坏了' }}];
          replies['/api/watchlist'] = [500, {{ error: '观察列表读不出来' }}];
          replies['/api/flags'] = [500, {{ error: '标记读不出来' }}];
          /* /api/remarks: 连不上 */
          await PB.data.init();
          PB.toast = () => {{}};
          seen.first = [PB.watch.pending, PB.watch.blocked()];
          await PB.data.loadRest();
          seen.opened = [PB.meta.today, PB.today(), PB.names.size, PB.watch.failed, PB.watch.items.length, PB.remarks.failed, PB.remarks.get(input.a)];

          /* 都取到了: 没有失败的记号 */
          replies['/api/names'] = [200, {{ names: {{ [input.a]: '甲' }} }}];
          replies['/api/watchlist'] = [200, {{ items: [{{ address: input.b, label: '', note: '', addedAt: 1 }}], revision: 'v3' }}];
          replies['/api/remarks'] = [200, {{ names: {{ [input.b]: '乙' }} }}];
          await PB.data.init();
          await PB.data.loadRest();
          seen.healthy = [PB.names.get(input.a), PB.watch.failed, PB.watch.addresses(), PB.watch.revision, PB.remarks.failed, PB.remarks.get(input.b)];

          /* meta 没取到: 打不开, 说原因 */
          replies['/api/meta'] = [503, {{ error: '看板还在启动' }}];
          seen.noMeta = await PB.data.init().then(() => 'opened', (error) => error.message);
          output(seen);
        }})();
    "#
    );
    let input = json!({"rowFields": row_fields(), "recordFields": record_fields(), "roundFields": ROUND_FIELDS, "a": A, "b": B});
    let Some(found) = run_node(&page(&body), &input) else {
        return;
    };
    // 页面先画出来, 观察列表在后台读: 读到以前不让改
    assert_eq!(found["first"], json!([true, true]));
    assert_eq!(found["opened"], json!(["2026-12-05", "2026-12-05", 0, "观察列表读不出来", 0, "连不上看板服务, 它还在运行吗?", ""]));
    assert_eq!(found["healthy"], json!(["甲", null, [B], "v3", null, "乙"]));
    assert_eq!(found["noMeta"], json!("看板还在启动"));
}

/// 观察列表没读出来: 页面上的空列表不是真的, 加、批量加、撤销、星标、改备注都不发保存请求(看板没有版本号可比,
/// 一存就是整份换掉), 每次说一声; 重新读取没读到就还是不许改(原因换成最新的); 读到了才放开, 之后存的时候带着读到的版本号。
#[test]
fn a_watchlist_that_did_not_load_is_never_saved_over() {
    let body = r#"
        const toasts = [], calls = [];
        let reply = null, events = 0;
        PB.toast = (message, kind) => toasts.push([message, kind || '']);
        PB.on('watch', () => { events++; });
        PB.source = {
          saveWatchlist: (items, base) => { calls.push([items.map((item) => item.address), base]); return Promise.resolve({ items: items, revision: 'v9' }); },
          watchlist: () => reply ? Promise.resolve(reply) : Promise.reject(new Error('还是读不出来'))
        };
        (async () => {
          const seen = {};
          PB.watch.fail('观察列表读不出来');
          seen.blocked = [await PB.watch.add(input.a), PB.watch.merge([{ address: input.a }]), await PB.watch.restore([{ address: input.a, label: '', note: '' }]),
            await PB.watch.toggle(input.a), await PB.watch.update(input.a, { label: '甲' }), calls.length, PB.watch.items.length, events];
          seen.toasts = [toasts.length, toasts[0]];
          seen.reloadFailed = await PB.watch.reload().then(() => 'resolved', (error) => [error.message, PB.watch.failed, events]);

          reply = { items: [{ address: input.b, label: '', note: '', addedAt: 1 }], revision: 'v5' };
          await PB.watch.reload();
          seen.reloaded = [PB.watch.failed, PB.watch.addresses(), PB.watch.revision, events];
          /* 再读一次(比如点了两下): 已经读到了, 不再换 */
          reply = { items: [], revision: 'v6' };
          await PB.watch.reload();
          seen.again = [PB.watch.addresses(), PB.watch.revision];

          seen.added = await PB.watch.add(input.a);
          seen.calls = calls;
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B})) else {
        return;
    };
    assert_eq!(found["blocked"], json!([false, null, false, false, false, 0, 0, 0]));
    let toast = "观察列表还没读出来(观察列表读不出来), 先不能改, 免得把看板上存着的列表冲掉。到\"观察列表\"页点\"重新读取\"";
    assert_eq!(found["toasts"], json!([5, [toast, "bad"]]));
    assert_eq!(found["reloadFailed"], json!(["还是读不出来", "还是读不出来", 0]));
    assert_eq!(found["reloaded"], json!([null, [B], "v5", 1]));
    assert_eq!(found["again"], json!([[B], "v5"]));
    assert_eq!(found["added"], json!(true));
    assert_eq!(found["calls"], json!([[[B, A], "v5"]]));
}

/// 备注名没读出来: 存的是"这几个地址改成什么", 不会冲掉别的, 所以照样能改; 存上以后看板交回整份, 别的名字也都回来了。
/// 重新读取只在还没读到、也没有正在存的改动时才换。
#[test]
fn remarks_that_did_not_load_still_save_and_come_back() {
    let body = r#"
        const calls = [], server = { [input.b]: '乙' };
        let up = false, events = 0;
        PB.on('names', () => { events++; });
        PB.source = {
          saveRemarks: (changes) => { calls.push(changes); Object.assign(server, changes); return Promise.resolve({ names: Object.assign({}, server) }); },
          remarks: () => up ? Promise.resolve({ names: Object.assign({}, server) }) : Promise.reject(new Error('连不上'))
        };
        const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((done) => setImmediate(done)); };
        (async () => {
          const seen = {};
          PB.remarks.fail('备注名读不出来');
          seen.start = [PB.remarks.failed, PB.remarks.get(input.b)];
          seen.reloadFailed = await PB.remarks.reload().then(() => 'resolved', (error) => [error.message, PB.remarks.failed]);
          const saved = await PB.remarks.set(input.a, '甲');
          await settle();
          seen.saved = [saved, calls, PB.remarks.failed, PB.remarks.get(input.a), PB.remarks.get(input.b)];

          /* 另一种情况: 重新读取读到了 */
          PB.remarks.fail('备注名读不出来');
          up = true;
          const before = events;
          await PB.remarks.reload();
          seen.reloaded = [PB.remarks.failed, PB.remarks.get(input.a), PB.remarks.get(input.b), events - before];
          /* 已经读到了: 再读也不换(看板那边这时又改了一个) */
          server[input.b] = '新乙';
          await PB.remarks.reload();
          seen.again = PB.remarks.get(input.b);
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B})) else {
        return;
    };
    assert_eq!(found["start"], json!(["备注名读不出来", ""]));
    assert_eq!(found["reloadFailed"], json!(["连不上", "备注名读不出来"]));
    assert_eq!(found["saved"], json!([true, [{A: "甲"}], null, "甲", "乙"]));
    assert_eq!(found["reloaded"], json!([null, "甲", "乙", 1]));
    assert_eq!(found["again"], json!("乙"));
}

/// 观察的地址一下来了 5 笔: 页面上弹最新的 3 笔, 按成交先后(最新的在最下面), 更早的 2 笔合成一条放在最前面;
/// 不管看板给的是什么顺序都一样。切到别的窗口时的系统通知只有一条: 最新的那一笔, 外加一共几笔。
#[test]
fn fill_alerts_show_the_newest_fills_last() {
    let body = r#"
        PB.names.set(input.a, '甲');
        const fill = (seq) => ({ seq: seq, address: seq % 2 ? input.a : input.b, buy: seq !== 4, side: seq % 2 ? 0 : 1,
          shares: seq * 10 * 1e6, price: 0.5, usd: seq * 5 * 1e6 });
        const newestFirst = [5, 4, 3, 2, 1].map(fill), shuffled = [2, 5, 1, 3, 4].map(fill);
        output({
          five: PB.calc.fillAlerts(newestFirst),
          same: JSON.stringify(PB.calc.fillAlerts(shuffled)) === JSON.stringify(PB.calc.fillAlerts(newestFirst)),
          one: PB.calc.fillAlerts([fill(4)]),
          three: PB.calc.fillAlerts([3, 1, 2].map(fill)).toasts.length
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B})) else {
        return;
    };
    let short_b = "0xb2b2…b2b2";
    assert_eq!(
        found["five"],
        json!({
            "toasts": [
                "观察的地址另外还有 2 笔更早的成交, 到\"实时监控\"看全部",
                "甲 买入 Up 30 份 @0.50(15.00 USDT)",
                format!("{short_b} 卖出 Down 40 份 @0.50(20.00 USDT)"),
                "甲 买入 Up 50 份 @0.50(25.00 USDT)"
            ],
            "summary": "甲 买入 Up 50 份 @0.50(25.00 USDT) · 这次一共 5 笔"
        })
    );
    assert_eq!(found["same"], json!(true));
    let lone = format!("{short_b} 卖出 Down 40 份 @0.50(20.00 USDT)");
    assert_eq!(found["one"], json!({"toasts": [lone.clone()], "summary": lone}));
    assert_eq!(found["three"], json!(3)); // 不多于 3 笔: 不加"另外还有"
}

/// 实时监控顶上那一句: 后台上一次取成交出错了, 一直写"成交更新中断"和上次成功是多久以前(一次都没成功过就不写),
/// 原因放在鼠标提示里; 没出错写"更新于", 按后台上次取到这一轮成交的时候算; 这一轮还一次都没取到就说正在取
/// (不能拿这份回答生成的时候冒充"刚更新过")。
#[test]
fn the_live_stamp_keeps_an_error_visible() {
    let body = r#"
        const now = 1796000100;
        const stamp = (data) => PB.calc.liveStamp(data, now);
        output([
          stamp({ now: now - 1, error: '接口超时', round: { polledAt: now - 42 } }),
          stamp({ now: now - 1, error: '接口超时', round: { polledAt: 0 } }),
          stamp({ now: now - 1, error: '接口超时', round: null }),
          stamp({ now: now - 1, error: null, round: { polledAt: now - 3 } }),
          stamp({ now: now - 7, error: null, round: { polledAt: 0 } }),
          stamp({ now: now - 7, error: null, round: null }),
          stamp({ now: 0, error: null, round: null }),
          stamp(null)
        ]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found,
        json!([
            {"text": "成交更新中断 · 上次成功 42 秒前", "title": "接口超时"},
            {"text": "成交更新中断", "title": "接口超时"},
            {"text": "成交更新中断", "title": "接口超时"},
            {"text": "更新于 3 秒前", "title": ""},
            {"text": "正在取这一轮的成交…", "title": ""},
            {"text": "更新于 7 秒前", "title": ""},
            {"text": "正在更新", "title": ""},
            {"text": "连不上看板服务, 正在重试…", "title": ""}
        ])
    );
}

/// 直接改页面元素的那几行: 多天里有日子没读出来的提示、搜索回车用框里现在的字、过零点刷新、日期栏不在用户操作时重画、
/// 排行榜筛选结果随名字和观察列表重算、实时页用上面那一句、回放的线在缺口处断开、地址页导出筛出来的那些、
/// 观察列表没读出来时的重新读取、策略页各块各自报错。
#[test]
fn page_glue_for_trust_is_in_place() {
    let app = embedded("js/app.js");
    for line in [
        "    var range = data && data.failed ? data : data && data.range;",
        "    if (!view.usesRange || view.singleDay || !range || !range.failed || !range.failed.length) return null;",
        "      h('strong', { class: 'loss' }, '已计入 ' + range.days.length + ' / ' + range.dates.length + ' 天'),",
        "    var fresh = document.createDocumentFragment(), holder = h('div'), note = coverage(view, data);",
        "        if (pickedFor !== text) suggest();",
        "    function choose(item) { close(); picks = []; pickedFor = null; nodes.search.value = ''; nodes.search.blur(); PB.go('/address/' + item.address); }",
        "    if (current && current.route === route.view + '/' + route.arg && current.ctx.end !== endDate()) { softRefresh(); return; }",
        "    if (soft && nodes.rangebar.contains(document.activeElement)) { rangebarLater = true; return; }",
        "    drawRangebar(true);",
        "    var alerts = PB.calc.fillAlerts(fresh);",
        "      if (!PB.remarks.failed) return;",
        "    PB.data.loadRest().then(function () {",
    ] {
        assert!(app.lines().any(|candidate| candidate == line), "app.js 里少了: {line}");
    }
    let board = embedded("js/board.js");
    assert!(board.lines().any(|line| line == "      state.query.trim() ? namesSeen + '/' + watchSeen : '', state.quick === 'watch' ? watchSeen : '', state.api !== 'all' ? flagsSeen : ''].join('~');"));
    let live = embedded("js/live.js");
    assert!(live.lines().any(|line| line == "    var stamp = PB.calc.liveStamp(latest, PB.now());"));
    assert!(!live.contains("'更新于 '"), "实时页不要再自己拼\"更新于\"(会把出错的提示盖掉)");
    let charts = embedded("js/charts.js");
    for line in [
        "      if (index && point[0] - points[index - 1][0] > gap) { out.push(piece); piece = []; }",
        "          if (options.gap && entry.dist > options.gap) return;",
        "            if (options.gap) missing = Math.abs(point[0] - anchor) > options.gap * 0.5 && Math.abs(point[0] - anchor) > 1e-6;",
        "          if (missing) {",
    ] {
        assert!(charts.lines().any(|candidate| candidate == line), "charts.js 里少了: {line}");
    }
    let strategy = embedded("js/strategy.js");
    for line in [
        "        gap: 1, gapText: '这几秒没录到能用的订单簿',      // 每秒一个点: 隔了不止一秒就是中间没录到(或那一边没有挂单), 不连线",
        "        stack.appendChild(lazyBlock(data, 'calibration', '市场定价准不准 · 盘口有多厚', function () {",
        "        stack.appendChild(recorded = lazyBlock(data, 'recorded', '已录的轮次', function () {",
        "        return fetch().then(function (reply) { data.blocks[key] = reply; return build(reply); });",
    ] {
        assert!(strategy.lines().any(|candidate| candidate == line), "strategy.js 里少了: {line}");
    }
    let address = embedded("js/address.js");
    for line in [
        "            if (picked) exportRounds(address, range, picked, true, detail.failed);",
        "            picked ? '导出筛选结果(' + fmt.int(picked.length) + ' 轮)' : '导出 CSV');",
    ] {
        assert!(address.lines().any(|candidate| candidate == line), "address.js 里少了: {line}");
    }
    let watch = embedded("js/watch.js");
    assert!(watch.lines().any(|line| line == "      if (PB.watch.failed) {"));
}

/// 地址页的逐轮明细: 哪一天没读出来只是那一天缺着(写明是哪天、为什么), 别的日子照常; 快照里没带明细的照旧标"没有"。
#[test]
fn an_address_range_keeps_the_days_it_got() {
    let body = r#"
        const days = [{ date: '2026-12-01' }, { date: '2026-12-02' }, { date: '2026-12-03' }];
        let broken = new Set(['2026-12-02']), missing = new Set();
        PB.data.addressDays = (list, day) => {
          if (broken.has(day.date)) return Promise.reject(new Error('看板忙不过来(503)'));
          const rows = missing.has(day.date) ? null : [[day.date + '#1'], [day.date + '#2']];
          return Promise.resolve(new Map([[list[0].toLowerCase(), rows]]));
        };
        PB.calc.join = (row, day) => ({ id: row[0], date: day.date });
        (async () => {
          const seen = {};
          const range = { days };
          seen.partial = await PB.data.addressRange(input.a, range);
          broken = new Set();
          seen.retried = (await PB.data.addressRange(input.a, range)).rounds.length;
          missing = new Set(['2026-12-03']);
          const snapshot = await PB.data.addressRange(input.a, range);
          seen.snapshot = [snapshot.available, snapshot.rounds.length, snapshot.failed];
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["partial"]["available"], json!(true));
    assert_eq!(
        found["partial"]["rounds"],
        json!([{"id": "2026-12-01#1", "date": "2026-12-01"}, {"id": "2026-12-01#2", "date": "2026-12-01"},
               {"id": "2026-12-03#1", "date": "2026-12-03"}, {"id": "2026-12-03#2", "date": "2026-12-03"}])
    );
    assert_eq!(found["partial"]["failed"], json!([{"date": "2026-12-02", "error": "看板忙不过来(503)"}]));
    assert_eq!(found["retried"], json!(6));
    assert_eq!(found["snapshot"], json!([false, 4, []]));
}
