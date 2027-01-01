//! 页面状态: 观察列表的保存(先显示、排队存、冲突时重做、失败时退回)、策略页回测表单的检查、
//! 夏令时那天的时间换算。用 node 跑页面自己的工具函数和数据层; 机器上没有 node 时跳过。
//! 直接改页面元素的那几行(弹窗的焦点、星标、实时页的轮询等)在最后核对写法。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node, script_file};

const A: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const B: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
const C: &str = "0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
const D: &str = "0xd4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4";

/// 观察列表的改动先显示出来, 一次只发一个保存请求(连着点几下也不会乱序); 别的页面刚存过(409)就在看板现在的列表上
/// 把改动重做一遍再存, 两边的改动都留得下; 别的原因没存上, 退回看板确认过的那一份并说一声。
#[test]
fn watchlist_changes_show_at_once_and_are_saved_one_at_a_time() {
    let body = r#"
        const { a: A, b: B, c: C, d: D } = input;
        const toasts = [];
        PB.toast = (message, kind) => toasts.push([message, kind || '']);
        /* 假的看板: 每个保存请求先挂着, 测试说"回答"才按看板的规矩回答(版本号对不上就是 409) */
        const server = { items: [], revision: 'v0', serial: 0, calls: [], waiting: [], down: false, busy: false };
        PB.source = { saveWatchlist: (items, base) => new Promise((resolve, reject) => {
          server.calls.push({ items: items.map((item) => [item.address, item.label]), base: base });
          server.waiting.push(() => {
            if (server.down) return reject(new Error('连不上看板服务, 它还在运行吗?'));
            if (server.busy) server.revision = 'v' + (++server.serial);      /* 另一个页面抢先存了一次 */
            if (base != null && base !== server.revision) {
              const error = new Error('观察列表刚被别的页面改过');
              error.status = 409;
              error.data = { error: error.message, items: server.items, revision: server.revision };
              return reject(error);
            }
            server.items = items;
            server.revision = 'v' + (++server.serial);
            resolve({ items: server.items, revision: server.revision });
          });
        }) };
        const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((done) => setImmediate(done)); };
        const reply = async () => { server.waiting.shift()(); await settle(); };
        const shown = () => PB.watch.items.map((item) => [item.address, item.label]);
        (async () => {
          const seen = {};
          PB.watch.load([], 'v0');
          const first = PB.watch.add(A, '甲');
          const second = PB.watch.add(B);
          seen.optimistic = [shown(), PB.watch.has(B.toUpperCase().replace('0X', '0x')), server.calls.length];
          let secondSettled = 'pending';
          second.then((value) => { secondSettled = value; });
          await reply();
          seen.afterFirst = [server.calls.length, server.calls[1], secondSettled];
          await reply();
          seen.saved = [await first, await second, PB.watch.revision, shown(), server.items.map((item) => item.address)];

          /* 另一个页面在这之间加了 C */
          server.items = server.items.concat([{ address: C, label: '丙', note: '', addedAt: 7 }]);
          server.revision = 'v-other';
          const removed = PB.watch.remove(A);
          seen.removing = shown();
          await reply();
          seen.retry = server.calls[server.calls.length - 1];
          await reply();
          seen.both = [await removed, shown(), PB.watch.revision, server.items.map((item) => item.address)];

          /* 断网: 改的标签退回去, 说一声 */
          server.down = true;
          const renamed = PB.watch.update(B, { label: '新标签' });
          seen.renaming = shown();
          await reply();
          seen.down = [await renamed, shown(), toasts.splice(0)];
          server.down = false;

          /* 别的页面一直在存: 重做 3 次都被抢先, 就不再试了, 显示看板上最新的那一份 */
          server.busy = true;
          const calls = server.calls.length;
          const late = PB.watch.add(D, '丁');
          for (let i = 0; i < 4; i++) await reply();
          seen.busy = [await late, server.calls.length - calls, server.waiting.length, PB.watch.has(D), PB.watch.revision === server.revision, toasts.splice(0)];
          server.busy = false;

          /* 一次加好几个: 不在的加上, 在的只更新填了的标签 */
          const merged = PB.watch.merge([{ address: B, label: '乙' }, { address: D, label: '', note: '' }]);
          seen.merge = [merged.added, merged.updated];
          await reply();
          seen.mergeSaved = [await merged.saved, shown()];
          const nothing = PB.watch.merge([{ address: D, label: '', note: '' }]);
          seen.nothing = [nothing.added, nothing.updated, await nothing.saved, server.waiting.length];

          /* 移除以后撤销 */
          const gone = PB.watch.remove(D);
          await reply();
          seen.removed = [await gone, PB.watch.removed.items.map((item) => item.address), PB.watch.has(D)];
          const back = PB.watch.restore(PB.watch.removed.items);
          await reply();
          seen.restored = [await back, PB.watch.removed, shown()];
          const star = PB.watch.toggle(C);
          seen.toggled = PB.watch.has(C);
          await reply();
          seen.toggledSaved = [await star, PB.watch.has(C)];

          /* 最多 300 个 */
          PB.watch.load(Array.from({ length: 300 }, (_, i) => ({ address: '0x' + i.toString(16).padStart(40, '0'), label: '', note: '', addedAt: 1 })), 'full');
          seen.full = [await PB.watch.add(A), PB.watch.merge([{ address: A }]), server.waiting.length, toasts.splice(0)];

          /* 离线快照里没有版本号: 存的时候也不带 */
          PB.watch.load([], null);
          const offline = PB.watch.add(A);
          seen.offline = server.calls[server.calls.length - 1].base;
          await reply();
          seen.offlineSaved = await offline;
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B, "c": C, "d": D})) else {
        return;
    };
    // 两个改动马上显示出来, 但只发了一个请求; 第一个存上了才发第二个, 带着新的版本号
    assert_eq!(found["optimistic"], json!([[[A, "甲"], [B, ""]], true, 1]));
    // 第一个存上的时候, 第二个还在存: 不能也算存上了
    assert_eq!(found["afterFirst"], json!([2, {"items": [[A, "甲"], [B, ""]], "base": "v1"}, "pending"]));
    assert_eq!(found["saved"], json!([true, true, "v2", [[A, "甲"], [B, ""]], [A, B]]));
    // 409: 换成看板现在的列表(多了 C), 在上面重做"移除 A", 再存
    assert_eq!(found["removing"], json!([[B, ""]]));
    assert_eq!(found["retry"], json!({"items": [[B, ""], [C, "丙"]], "base": "v-other"}));
    assert_eq!(found["both"], json!([true, [[B, ""], [C, "丙"]], "v3", [B, C]]));
    // 断网: 先显示新标签, 没存上就退回去
    assert_eq!(found["renaming"], json!([[B, "新标签"], [C, "丙"]]));
    let undone = "观察列表没保存上, 已经恢复成保存前的样子: 连不上看板服务, 它还在运行吗?";
    assert_eq!(found["down"], json!([false, [[B, ""], [C, "丙"]], [[undone, "bad"]]]));
    let crowded = "观察列表一直在被别的页面修改, 这次的改动没保存上; 现在显示的是看板上最新的列表";
    assert_eq!(found["busy"], json!([false, 4, 0, false, true, [[crowded, "bad"]]]));
    assert_eq!(found["merge"], json!([1, 1]));
    assert_eq!(found["mergeSaved"], json!([true, [[B, "乙"], [C, "丙"], [D, ""]]]));
    assert_eq!(found["nothing"], json!([0, 0, false, 0])); // 什么都没变: 不发请求
    assert_eq!(found["removed"], json!([true, [D], false]));
    assert_eq!(found["restored"], json!([true, null, [[B, "乙"], [C, "丙"], [D, ""]]]));
    assert_eq!((&found["toggled"], &found["toggledSaved"]), (&json!(false), &json!([true, false])));
    let most = "观察列表最多 300 个地址";
    assert_eq!(found["full"], json!([false, null, 0, [[most, "bad"], [most, "bad"]]]));
    assert_eq!((&found["offline"], &found["offlineSaved"]), (&Value::Null, &json!(true)));
}

/// 看板回答的观察列表坏了(HTTP 200, 但不是 JSON、是空对象、没有版本号): 不当成"列表是空的", 写保护照样开着, 不会拿空列表去存;
/// 保存时回答坏了: 不知道存上没有, 保存状态放开、改动留着、先不让再改, 重新读到列表以后在它上面接着存。
#[test]
fn broken_watchlist_replies_keep_the_list_protected() {
    let body = r#"
        const { a: A, b: B } = input;
        const toasts = [];
        PB.toast = (message, kind) => toasts.push([message, kind || '']);
        let reply = null, saved = null;
        const posts = [];
        global.document = { getElementById: () => null };
        global.fetch = (path, options) => {
          options = options || {};
          if (path === '/api/watchlist' && options.method === 'POST') {
            posts.push(JSON.parse(options.body));
            return Promise.resolve({ status: 200, ok: true, json: () => saved === 'broken' ? Promise.reject(new Error('坏了')) : Promise.resolve(saved) });
          }
          const replies = {
            '/api/meta': { fields: ['address'], recordFields: [], roundFields: [] },
            '/api/status': { now: 1, today: '2026-12-03', days: [], sync: { enabled: false, jobs: [] } },
            '/api/names': { names: {} }, '/api/flags': { state: 'off' }, '/api/remarks': { names: {} }
          };
          if (path === '/api/watchlist') {
            return Promise.resolve({ status: 200, ok: true, json: () => reply === 'broken' ? Promise.reject(new Error('坏了')) : Promise.resolve(reply) });
          }
          return Promise.resolve({ status: 200, ok: true, json: () => Promise.resolve(replies[path]) });
        };
        const settle = async () => { for (let i = 0; i < 30; i++) await new Promise((done) => setImmediate(done)); };
        (async () => {
          const seen = {};
          for (const broken of ['broken', {}, { items: [] }, { items: [{ label: 'x' }], revision: 'v1' }, null]) {
            reply = broken;
            await PB.data.init();
            await PB.data.loadRest();
            seen[JSON.stringify(broken)] = [!!PB.watch.failed, await PB.watch.add(A), posts.length];
          }
          /* 读到了正常的列表: 能改能存 */
          reply = { items: [{ address: B, label: '', note: '', addedAt: 1 }], revision: 'v1' };
          await PB.data.init();
          await PB.data.loadRest();
          saved = { items: [{ address: B, label: '', note: '', addedAt: 1 }, { address: A, label: '', note: '', addedAt: 2 }], revision: 'v2' };
          seen.normal = [await PB.watch.add(A), posts.length, posts[0].base, PB.watch.revision];
          /* 保存时回答坏了: 改动留着(还在显示), 先不让再改, 去重新读 */
          saved = 'broken';
          reply = 'broken';
          const pending = PB.watch.update(A, { label: '甲' });
          let settled = 'pending';
          pending.then((value) => { settled = value; });
          await settle();
          seen.lost = [settled, PB.watch.saving, !!PB.watch.failed, PB.watch.get(A).label, posts.length, toasts.length > 0];
          seen.blocked = await PB.watch.add('0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3');
          /* 重新读到了: 在新读到的列表上接着存这个改动 */
          reply = { items: [{ address: B, label: '', note: '', addedAt: 1 }, { address: A, label: '', note: '', addedAt: 2 }], revision: 'v2' };
          saved = { items: [{ address: B, label: '', note: '', addedAt: 1 }, { address: A, label: '甲', note: '', addedAt: 2 }], revision: 'v3' };
          await PB.watch.reload();
          await settle();
          seen.recovered = [settled, !!PB.watch.failed, PB.watch.get(A).label, posts.length, posts[posts.length - 1].base, PB.watch.revision];
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    // 坏的回答: 写保护开着, 改不了, 一个保存请求都没发
    for broken in ["\"broken\"", "{}", "{\"items\":[]}", "{\"items\":[{\"label\":\"x\"}],\"revision\":\"v1\"}", "null"] {
        assert_eq!(found[broken], json!([true, false, 0]), "{broken}");
    }
    assert_eq!(found["normal"], json!([true, 1, "v1", "v2"]));
    // 保存时回答坏了: 不算失败也不算成功(还在等), 保存状态放开了, 写保护开着, 改动照样显示
    assert_eq!(found["lost"], json!(["pending", false, true, "甲", 2, true]));
    assert_eq!(found["blocked"], json!(false));
    // 重新读到了: 在新列表(带新版本号)上把改动存上
    assert_eq!(found["recovered"], json!([true, false, "甲", 3, "v2", "v3"]));
}

/// 页面向看板存观察列表: 带上版本号(有的话); 409 的时候把看板给的现在的列表交给调用的地方。
#[test]
fn the_page_sends_the_version_it_changed() {
    let body = "let status = 200;\
        const asked = [];\
        global.document = { getElementById: () => null };\
        global.fetch = (path, options) => {\
          options = options || {};\
          if (options.method === 'POST') asked.push([path, JSON.parse(options.body)]);\
          return Promise.resolve({ status, ok: status >= 200 && status < 300,\
            json: () => Promise.resolve(status === 409 ? { error: '观察列表刚被别的页面改过', items: [{ address: input.a }], revision: 'r9' } : { items: [], revision: 'r1' }) });\
        };\
        (async () => {\
          await PB.data.init().catch(() => {});\
          const seen = {};\
          seen.saved = await PB.source.saveWatchlist([{ address: input.a }], 'r0');\
          seen.bare = await PB.source.saveWatchlist([], null);\
          status = 409;\
          seen.stale = await PB.source.saveWatchlist([], 'old').then(() => 'ok', (error) => [error.message, error.status, error.data]);\
          seen.asked = asked;\
          output(seen);\
        })();";
    let Some(found) = run_node(&page(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found["saved"], json!({"items": [], "revision": "r1"}));
    assert_eq!(found["bare"], json!({"items": [], "revision": "r1"}));
    assert_eq!(
        found["stale"],
        json!(["观察列表刚被别的页面改过", 409, {"error": "观察列表刚被别的页面改过", "items": [{"address": A}], "revision": "r9"}])
    );
    assert_eq!(
        found["asked"],
        json!([
            ["/api/watchlist", {"items": [{"address": A}], "base": "r0"}],
            ["/api/watchlist", {"items": []}],
            ["/api/watchlist", {"items": [], "base": "old"}],
        ])
    );
}

/// 策略页的回测表单: 必填的没填、写法不对的, 说第一处; 中文逗号、"不设"之类的写法都认;
/// "和多少秒前比""至少变动"只有勾了追涨 / 抄底才检查、才发。
#[test]
fn the_backtest_form_checks_only_what_the_chosen_sides_use() {
    let body = r#"
        const base = { side: ['favorite'], from: '60', to: '5', min: '0', max: '1', lookback: '', move: '', stake: '100', latency: '0.5', spread: '', tp: '', sl: '', exit: '' };
        const ask = (patch) => PB.calc.backtestRequest(Object.assign({}, base, patch), '2026-12-03', 7);
        output({
          plain: ask({}),
          momentumBlank: ask({ side: ['momentum'] }).problem,
          reversal: ask({ side: ['up', 'reversal'], lookback: ' 30，60 ', move: '0.05、0.1' }),
          ignored: ask({ lookback: 'abc', move: '' }),
          noSide: [ask({ side: [] }).problem, ask({ side: undefined }).problem],
          spread: [ask({ spread: '不限' }).params.spread, ask({ spread: '无' }).problem, ask({ spread: 'abc' }).problem,
            ask({ spread: '0.03' }).params.spread, ask({ spread: '1,2' }).problem],
          maybe: [ask({ tp: '0.1, 不设' }).params.tp, ask({ sl: 'x' }).problem, ask({ exit: '不设' }).params.exit],
          list: [ask({ from: '240，120,60' }).params.from, ask({ from: '' }).problem, ask({ from: '1,,2' }).problem, ask({ stake: '1,2' }).problem],
          first: ask({ from: '', stake: 'x' }).problem,
          leftOut: [ask({ from: '1,,2' }).params.from, ask({ stake: 'x' }).params.stake, ask({ tp: '0.1;0.2' }).params.tp],
          tidy: [PB.calc.tidyList(' 1， 2、3 '), PB.calc.tidyList(null), PB.calc.tidyList(',,5,'), PB.calc.tidyList('NONE')]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let plain = json!({"date": "2026-12-03", "days": 7, "side": "favorite", "from": "60", "to": "5", "min": "0", "max": "1", "stake": "100", "latency": "0.5"});
    assert_eq!(found["plain"], json!({"params": plain, "problem": null}));
    assert_eq!(found["momentumBlank"], json!("回看秒数还没填"));
    let mut reversal = plain.clone();
    reversal["side"] = json!("up,reversal");
    reversal["lookback"] = json!("30,60");
    reversal["move"] = json!("0.05,0.1");
    assert_eq!(found["reversal"], json!({"params": reversal, "problem": null}));
    assert_eq!(found["ignored"], json!({"params": plain, "problem": null})); // 没勾追涨 / 抄底: 乱填的也不管
    assert_eq!(found["noSide"], json!(["至少选一个方向", "至少选一个方向"]));
    let one = "价差上限的写法不对: 应当是一个数字";
    assert_eq!(found["spread"], json!([null, null, one, "0.03", one]));
    assert_eq!(found["maybe"], json!(["0.1,none", "止损的写法不对: 应当是数字或\"不设\", 多个用逗号隔开", "none"]));
    assert_eq!(
        found["list"],
        json!(["240,120,60", "进场窗口的开始还没填", "进场窗口的开始的写法不对: 应当是数字, 多个用逗号隔开", "每次投入的写法不对: 应当是一个数字"])
    );
    assert_eq!(found["first"], json!("进场窗口的开始还没填"));
    assert_eq!(found["leftOut"], json!([null, null, null])); // 写法不对的那一格不放进参数
    assert_eq!(found["tidy"], json!(["1,2,3", "", "5", "none"]));
}

/// 看板时区是 IANA 名字的时候, 每个时刻按它当时的偏移显示: 夏令时开始、结束的那天, 和另一个季节的数据, 都对;
/// 图上的刻度落在当地的整点、整天上。固定偏移、UTC、认不出来的名字, 照旧用这一天午夜的偏移。
#[test]
fn times_follow_daylight_saving_in_the_board_time_zone() {
    let body = r#"
        global.addEventListener = () => {};
        require(input.charts);
        const at = (y, m, d, hh, mm) => Date.UTC(y, m - 1, d, hh, mm) / 1000;
        const zone = (name) => { PB.meta = { timezone: name }; };
        const ticks = (low, high, offset, count, days) => {
          const found = PB.charts.timeTicks(low, high, offset, count);
          return [found.step, found.values.map((t) => days ? PB.fmt.monthDay(t, offset) : PB.fmt.clock(t, offset)), found.values.map((t) => t - low)];
        };
        const est = -18000, edt = -14400, seen = {};
        zone('America/New_York');
        seen.spring = [at(2026, 3, 8, 6, 55), at(2026, 3, 8, 7, 0), at(2026, 3, 8, 8, 0)].map((t) => [PB.fmt.clock(t, est), PB.offsetAt(t, est)]);
        seen.fall = [at(2026, 11, 1, 5, 30), at(2026, 11, 1, 6, 30)].map((t) => [PB.fmt.clock(t, edt), PB.offsetAt(t, edt)]);
        seen.summer = [PB.fmt.clock(at(2026, 7, 1, 12, 0), est), PB.fmt.clockSeconds(at(2026, 7, 1, 12, 0) + 7, est)];
        seen.midnight = [PB.fmt.monthDay(at(2026, 3, 9, 4, 0), est), PB.fmt.dateTime(at(2026, 3, 9, 4, 0), est)];
        seen.springTicks = ticks(at(2026, 3, 8, 5, 0), at(2026, 3, 8, 10, 0), est, 5);
        seen.fallTicks = ticks(at(2026, 11, 1, 4, 0), at(2026, 11, 1, 9, 0), edt, 5);
        seen.dayTicks = ticks(at(2026, 3, 6, 5, 0), at(2026, 3, 11, 4, 0), est, 6, true);
        seen.twoHourTicks = ticks(at(2026, 3, 8, 5, 0), at(2026, 3, 8, 17, 0), est, 6);
        zone('Asia/Shanghai');
        seen.shanghai = [PB.fmt.clock(at(2026, 1, 1, 0, 0), 0), PB.offsetAt(at(2026, 1, 1, 0, 0), 0)];
        zone('UTC+08:00');
        seen.fixed = [PB.fmt.clock(at(2026, 1, 1, 0, 0), 28800), PB.fmt.clock(at(2026, 1, 1, 0, 0), 3600), ticks(at(2026, 1, 1, 0, 0), at(2026, 1, 1, 4, 0), 28800, 4)];
        zone('UTC');
        seen.utc = PB.fmt.clock(at(2026, 3, 8, 7, 0), 3600);
        zone('Mars/Olympus_Mons');
        seen.unknown = PB.fmt.clock(at(2026, 3, 8, 7, 0), est);
        PB.meta = {};
        seen.none = PB.fmt.clock(at(2026, 3, 8, 7, 0), est);
        output(seen);
    "#;
    let Some(found) = run_node(&page(body), &json!({"charts": serde_json::from_str::<String>(&script_file("charts.js")).unwrap()})) else {
        return;
    };
    // 纽约 2026-03-08 两点跳到三点, 2026-11-01 两点退回一点
    assert_eq!(found["spring"], json!([["01:55", -18000], ["03:00", -14400], ["04:00", -14400]]));
    assert_eq!(found["fall"], json!([["01:30", -14400], ["01:30", -18000]]));
    assert_eq!(found["summer"], json!(["08:00", "08:00:07"])); // 冬天那天的偏移拿来显示夏天的数据
    assert_eq!(found["midnight"], json!(["03-09", "03-09 00:00"]));
    let hour = 3600;
    assert_eq!(found["springTicks"], json!([hour, ["00:00", "01:00", "03:00", "04:00", "05:00", "06:00"], [0, hour, 2 * hour, 3 * hour, 4 * hour, 5 * hour]]));
    assert_eq!(found["fallTicks"], json!([hour, ["00:00", "01:00", "02:00", "03:00", "04:00"], [0, hour, 3 * hour, 4 * hour, 5 * hour]]));
    let day = 86400;
    assert_eq!(
        found["dayTicks"],
        json!([day, ["03-06", "03-07", "03-08", "03-09", "03-10", "03-11"], [0, day, 2 * day, 3 * day - hour, 4 * day - hour, 5 * day - hour]])
    );
    // 两小时一格: 那天当地没有 02:00, 下一格是 04:00; 不会因为跨过切换点冒出一个 01:00
    assert_eq!(found["twoHourTicks"], json!([2 * hour, ["00:00", "04:00", "06:00", "08:00", "10:00", "12:00"], [0, 3 * hour, 5 * hour, 7 * hour, 9 * hour, 11 * hour]]));
    assert_eq!(found["shanghai"], json!(["08:00", 28800]));
    assert_eq!(found["fixed"], json!(["08:00", "01:00", [hour, ["08:00", "09:00", "10:00", "11:00", "12:00"], [0, hour, 2 * hour, 3 * hour, 4 * hour]]]));
    assert_eq!(found["utc"], json!("08:00"));
    assert_eq!((&found["unknown"], &found["none"]), (&json!("02:00"), &json!("02:00")));
}

/// 地址栏、日期框里的日期: 写法对还不够, 得真有这一天(浏览器会把 2026-02-31 悄悄进位成 03-03)。
#[test]
fn only_real_days_count_as_dates() {
    let body = r#"
        output(['2026-02-28', '2028-02-29', '2026-12-31', '2026-02-29', '2026-02-31', '2026-04-31', '2026-13-01', '2026-00-10',
                '2026-1-01', '2026-01-01 ', '', null, undefined].map((text) => PB.dates.valid(text)));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found, json!([true, true, true, false, false, false, false, false, false, false, false, false, false]));
}

/// 直接改页面元素的那几行: 跑不了浏览器, 核对写法还在。
#[test]
fn page_glue_for_state_and_keyboard_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    // 弹窗: Tab 在里面转圈、背后的页面点不到、关了焦点回到打开它的地方; 星标存上了才说"已加入", 没存上就改回去
    expect(
        "js/ui.js",
        &[
            "var opener = openModal ? returnFocus : document.activeElement;",
            "returnFocus = opener && opener !== document.body ? opener : null;",
            "setInert(true);",
            "if (back && back.isConnected && typeof back.focus === 'function') back.focus();",
            "if (event.shiftKey && (at === first || !box.contains(at))) { event.preventDefault(); last.focus(); }",
            "else if (!event.shiftKey && (at === last || !box.contains(at))) { event.preventDefault(); first.focus(); }",
            "if (node === openModal || node.classList.contains('toasts') || node.inert) return;",
            "PB.emit('overlay');",
            // 星标: 存上了才说"已加入", 没存上改回去(取消收藏先问一声, 见 page_ux 里的那条)
            "if (saved) PB.toast('已加入观察列表' + (severalMarkets() ? '(各市场共用)' : ''));",
            "else paintStar(button, PB.watch.has(address));",
            "if (!control.id) control.id = 'field-' + (++formRows);",
            "return h('div', { class: 'form-row' }, h('label', { for: control.id }, text), control);",
            // 一排胶囊自己标出选了哪个(调用方只重画受影响的那一块时, 这排按钮和上面的焦点原样留着)
            "Array.prototype.forEach.call(box.children, function (other) { other.setAttribute('aria-pressed', other === button ? 'true' : 'false'); });",
            // 翻页以后焦点挪到新翻页条上的同一个按钮; 那个按钮用不了了就挪到页码框; 页码框自己不挪焦点
            "var key = focused && bar.contains(focused) ? focused.getAttribute('data-pager') : null;",
            "if (again && again.disabled) again = parent.querySelector('[data-pager=\"jump\"]');",
            "jump.addEventListener('change', function () { state.page = PB.clamp(parseInt(jump.value, 10) || 1, 1, pages); onChange(); });",
        ],
    );
    // 策略页: 换了统计范围不再显示旧的回测; 回放先按滑块的位置要订单簿; 输入框和说明连着
    expect(
        "js/strategy.js",
        &[
            "function request() { return PB.calc.backtestRequest(form, endDay(), state.days, rolling()); }",
            "var shown = run && run.range === rangeKey() ? run : null;",
            "var mine = run = { loading: true, range: range, params: asked.params };",
            "if (run === mine) { run = { data: reply, range: range, params: asked.params }; if (painter) painter(); }",
            "if (data.replay.ladder && data.replay.at === view.at) { lastReply = data.replay; showLadder(); }",
            "else if (data.missing === view.at) { lastReply = false; box.appendChild(ladderBox(null, view.side)); }",
            "else fetchLadder();",
            "return { replay: reply, missing: /没有录到/.test(error.message) ? wanted : null };",
            "return ui.formRow(label, input);",
            // 交易明细翻页只重画明细那一块, 上面的数字、曲线和按日的表不动
            "trades.appendChild(ui.pager(shown.length, pager, drawTrades));",
            "else box.appendChild(shown.data.results ? gridResult(shown, hooks) : singleResult(shown.data));",
        ],
    );
    // 实时页: 大单两边的昵称都要; 后台标签页不问订单簿; 浮层关了马上补画
    expect(
        "js/live.js",
        &["if (document.hidden) return;", "document.addEventListener('visibilitychange', function () {", "PB.on('overlay', refill);", "scheduleBook(0);"],
    );
    // 对手方: 进度条按天累计; 弹窗只问碰到过的那几天(几天一起问, 哪天没读出来只重试那几天)、关了就停; 键盘也能打开明细
    expect(
        "js/versus.js",
        &[
            "var dates = item.dates && item.dates.length ? item.dates : current.dates;",
            "      return PB.mapLimit(list, 3, function (date) {",
            "if (!holder.isConnected) return null;",
            "again.addEventListener('click', function () { again.disabled = true; again.textContent = '正在重试…'; polls = 0; ask(broken); });",
            "button.addEventListener('click', function () { openPeer(item, current, range); });",
            // 筛选只重画下面的表格: 上面的数字、排行卡和搜索框不重建
            "state.filter, function (value) { state.filter = value; state.page = 1; redrawTable(); }, '筛选对手方');",
        ],
    );
    expect("js/address.js", &["return calc.hourOf(item.start, item.offset) === state.hour;", "ui.formRow('观察备注(最多 200 个字)', note)"]);
    expect("js/rounds.js", &["var guess = isoDate(start + PB.offsetAt(start, PB.meta.utcOffset || 0));"]);
    expect("js/app.js", &["ui.formRow('或者选一个文件', file),"]);
    expect("js/watch.js", &["var removed = PB.watch.removed;", "PB.watch.restore(gone);"]);
}

/// 网页导出的 CSV 和看板程序(predict rank / pnl --csv)导出的, 防公式的规矩一样: 同一批格子, 两边写出来一个字不差。
#[test]
fn the_page_and_the_program_guard_csv_cells_the_same_way() {
    let cells = [
        "=HYPERLINK(\"http://x\")", "@SUM(A1)", "-2+3+cmd|' /C calc'!A0", "+A1", "\t=1", "\r=1", "-", "-inf", "+NaN", "-0x1f",
        "-1+2", "--1", "-1e", "+.e1", "-Infinity", "+Infinity", "\t", "-1\n",
        "-12.5", "+1", "-1e-3", "-.5", "-1.e5", "1.", ".5", "alice", "a=b", "", "a,b", "say \"hi\"", "=1,2", "名字",
    ];
    let Some(found) = run_node(&page("output(input.map((text) => PB.csvCell(text)));"), &json!(cells)) else {
        return;
    };
    // 程序这边写成一行(后面跟一格 x, 避开"一行只有一个空格子"时 Python 特有的写法), 再取第一格
    let program: Vec<String> = cells
        .iter()
        .map(|text| {
            let line = crate::py::csv_line(&[crate::py::csv_cell(&json!(text)), "x".to_string()]);
            line.strip_suffix(",x\r\n").unwrap().to_string()
        })
        .collect();
    assert_eq!(found, json!(program));
    // 公式都加了 ', 数都没动
    assert_eq!(found[0], "\"'=HYPERLINK(\"\"http://x\"\")\"");
    assert_eq!((&found[10], &found[14], &found[18], &found[22]), (&json!("'-1+2"), &json!("'-Infinity"), &json!("-12.5"), &json!("-1.e5")));
}

/// 要粘到 predict.fun 控制台里的查询代码: 看板用明文 http、从别的机器打开时, 路上的人能把代码换掉, 引导要另外警告;
/// 在本机打开(不经过网络)、用 https 打开、离线快照都不算。
#[test]
fn plain_http_from_another_machine_is_flagged_before_copying_the_query_code() {
    let body = r#"
        output(input.map(([protocol, host]) => PB.data.sentInTheClear(protocol, host)));
    "#;
    let cases = json!([
        ["http:", "dashboard.example.com"],
        ["http:", "192.168.1.20"],
        ["http:", "10.0.0.5"],
        ["http:", "localhost.example.com"],
        ["http:", "127.0.0.1.nip.io"],
        ["http:", "[fe80::1]"],
        ["http:", "localhost"],
        ["http:", "LOCALHOST"],
        ["http:", "localhost."],
        ["http:", "board.localhost"],
        ["http:", "127.0.0.1"],
        ["http:", "127.8.9.10"],
        ["http:", "[::1]"],
        ["https:", "dashboard.example.com"],
        ["file:", ""],
    ]);
    let Some(found) = run_node(&page(body), &cases) else {
        return;
    };
    let mut expected = vec![true; 6];
    expected.extend([false; 9]);
    assert_eq!(found, json!(expected));
    // 引导里: 复制之前先提醒只从自己的、https 打开的看板复制; 让人用无痕窗口、别在登录着连着钱包的标签页里粘贴;
    // 明文 http 从别处打开时, 最上面另有一条红字
    let guide = embedded("js/guide.js");
    for line in [
        "var exposed = PB.data.sentInTheClear(location.protocol, location.hostname);",
        "exposed ? h('p', { class: 'caution danger' },",
        "h('p', { class: 'caution' }, h('b', null, '先确认: '),",
        "只从你自己部署的(或者你完全信任的人部署的)、用 https:// 打开的看板复制; 别人发来的、来历不明的代码不要粘。",
        "不要在登录着 Predict、连着钱包的普通标签页里粘贴",
    ] {
        assert!(guide.contains(line), "guide.js 里没有这一句: {line}");
    }
    assert!(embedded("app.css").contains(".guide p.caution.danger {"));
    // 查询代码开头的说明里也写着(用户在控制台里粘贴之前能看到)
    let script = embedded("tools/api-check.js");
    let header = &script[..script.find("*/").unwrap()];
    assert!(header.contains("不要在登录着 Predict、连着钱包的标签页里运行"), "{header}");
    assert!(header.contains("只运行从你自己部署的(或者你完全信任的人部署的)、用 https 打开的看板复制来的这段代码"), "{header}");
}
