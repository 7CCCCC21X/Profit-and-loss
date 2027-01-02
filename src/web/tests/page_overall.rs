//! 汇总页先只要前几名、用到才取整份、以后只要变了的 —— 页面这一头: 手上的整份合上变了的和重新要来的一样, 对不上就不用;
//! 只有前几名的时候画出来的和有整份时一样; 什么时候前几名就够; 整份怎么留着、怎么要。看板那一头见 overall.rs。
//! 界面另用无头浏览器实际走过(造的数据)。

use serde_json::{json, Value};

use super::overall::{busy_board, fresh, walk};
use super::page::{embedded, page, run_node};

/// 汇总页里挑市场、定要哪一份、数合计、排第几的那几个函数, 连着它们用到的 state / marketFilter / ui(由测试给)。
fn page_code() -> String {
    let all = embedded("js/all.js");
    let between = |from: &str, to: &str| -> &str {
        let start = all.find(from).unwrap_or_else(|| panic!("all.js 里没有 {from}"));
        &all[start..start + all[start..].find(to).unwrap_or_else(|| panic!("all.js 里 {from} 后面没有 {to}"))]
    };
    [between("  function marketGroupOf(item) {", "  function intervalLabel("), between("  function applyMarketScope(", "  // 换了周期 / 大类"), between("  var TOP_ROWS = ", "  // 日期参数: ")].join("\n")
}

/// 在 node 里把上面那几个函数拼起来: 用 `all.…` 叫, 用 `state` / `marketFilter` / `phone.on` 改选择。
const SETUP: &str = r#"
    const state = { sort: { key: 'pnl', dir: 'desc' }, pager: { page: 1, size: 50 }, query: '', scope: 'all', market: '', minVolume: 0, minRounds: 0, maxRounds: 0 };
    const marketFilter = { interval: '', group: '' }, phone = { on: false };
    PB.isAddress = (text) => /^0x[0-9a-fA-F]{40}$/.test(text || '');
    const all = new Function('PB', 'ui', 'calc', 'state', 'marketFilter', input.code + '; return { applyMarketScope, wanted, covers, latest, tallyOf, standing, remember, lately, pendingMarkets, stale, show: (one) => { drawn = one; } };')(
      PB, { phoneScreen: () => phone.on }, PB.calc, state, marketFilter);
"#;

/// 手上是哪一步的整份, 合上从那以后变了的, 都和重新要来的整份一模一样, 手上的那份不动; 对不上账的(少了一行、数错了、手上本来就缺)
/// 不用, 返回 null, 由上面重新要整份。
#[test]
fn the_page_merges_what_changed_and_checks_the_sums() {
    let mut steps: Vec<Value> = Vec::new();
    for (name, span) in [("page-overall-hours", "hours=24"), ("page-overall-days", "end=2026-12-03&days=2")] {
        let board = busy_board(name);
        let mut held: Vec<(String, Value)> = Vec::new();
        walk(&board, |step| {
            let now = fresh(&board, span);
            for (then, old) in &held {
                let delta = board.get_json(&format!("/api/overall?{span}&since={}", old["version"].as_str().unwrap()));
                steps.push(json!({"note": format!("{span}: 从\"{then}\"到\"{step}\""), "old": old, "delta": delta, "now": now}));
            }
            held.push((step.to_string(), now));
        });
    }
    let body = r#"
        const assert = require('assert'), copy = (value) => JSON.parse(JSON.stringify(value)), bad = [];
        const tried = { fewer: 0, wrong: 0, unknown: 0, count: 0 };
        input.forEach((step) => {
          const before = JSON.stringify([step.old, step.delta]), got = PB.calc.mergeOverall(step.old, step.delta);
          if (JSON.stringify([step.old, step.delta]) !== before) bad.push('动了手上的 ' + step.note);
          const same = (got) => { try { assert.deepStrictEqual(got, step.now); return true; } catch (error) { return false; } };
          const refuse = (name, change) => {
            const old = copy(step.old), delta = copy(step.delta);
            if (change(old, delta) === false) return;
            const made = PB.calc.mergeOverall(old, delta);
            // 少的那一行中间动过、又回到了原样的: 合出来照样是对的
            if (name === 'fewer' && same(made)) return;
            tried[name]++;
            if (made !== null) bad.push(name + ' 没看出来 ' + step.note);
          };
          if (!same(got)) bad.push('不一样 ' + step.note);
          refuse('fewer', (old, delta) => { if (!delta.rows.length) return false; delta.rows.pop(); });
          refuse('wrong', (old, delta) => { delta.markets[0].pnl += 1; });
          refuse('count', (old, delta) => { delta.count += 1; });
          refuse('unknown', (old, delta) => {
            const row = delta.rows.find((one) => one[2]);
            if (!row) return false;
            old.rows = old.rows.filter((one) => one[0] !== row[0]);
          });
        });
        output({ bad, tried, steps: input.length });
    "#;
    let Some(found) = run_node(&page(body), &Value::from(steps)) else { return };
    assert_eq!(found["bad"], json!([]));
    assert_eq!(found["steps"], 72);
    for name in ["fewer", "wrong", "unknown", "count"] {
        assert!(found["tried"][name].as_u64().unwrap() > 40, "{name}: {}", found["tried"]);
    }
}

/// 照页面自己写的参数去要前几名, 拿回来的画出来和手上有整份时一样: 头几行和名次、合计、各市场的概况、某个地址的一行和排第几;
/// 换周期、大类、排法、升降序、成交额门槛都是。
#[test]
fn the_first_places_look_the_same_as_the_whole() {
    let board = busy_board("page-overall-top");
    let addresses: Vec<String> = fresh(&board, "end=2026-12-03&days=3")["rows"].as_array().unwrap().iter().map(|row| row[0].as_str().unwrap().to_string()).collect();
    let mut cases: Vec<Value> = Vec::new();
    for (span, ctx) in [("hours=24", json!({"end": "2026-12-03", "days": 1, "rolling": 24})), ("end=2026-12-03&days=3", json!({"end": "2026-12-03", "days": 3}))] {
        for (interval, group) in [("", ""), ("300", ""), ("900", ""), ("", "commodity"), ("900", "crypto"), ("", "asia")] {
            for (place, (key, dir, least)) in [("pnl", "desc", 0), ("pnl", "asc", 0), ("volume", "desc", 25), ("volume", "asc", 0), ("roi", "desc", 30), ("roi", "asc", 0)].into_iter().enumerate() {
                let mut ctx = ctx.clone();
                ctx["arg"] = json!(addresses[(place * 7 + cases.len()) % addresses.len()]);
                let scope = [("interval", interval), ("group", group)].map(|(name, value)| if value.is_empty() { String::new() } else { format!("&{name}={value}") }).concat();
                let least_part = if least > 0 { format!("&least={least}") } else { String::new() };
                let address = ctx["arg"].as_str().unwrap().to_lowercase();
                // 一页 50 个、看第一页时要的就是前 100 名; 这里人少, 用 top=8 另要一份(前几名装不下全部)
                for top in [100, 8] {
                    let path = format!("/api/overall?{span}&address={address}&top={top}&sort={key}&dir={dir}{least_part}{scope}");
                    cases.push(json!({"path": path, "brief": board.get_json(&path), "ctx": ctx, "top": top, "span": span,
                        "sort": {"key": key, "dir": dir}, "least": least, "interval": interval, "group": group}));
                }
            }
        }
    }
    let wholes = json!({"hours=24": fresh(&board, "hours=24"), "end=2026-12-03&days=3": fresh(&board, "end=2026-12-03&days=3")});
    let body = SETUP.to_string()
        + r#"
        const assert = require('assert'), bad = [], M = 1e6;
        let short = 0, absent = 0, tied = 0;
        const paths = [];
        global.location = { reload: () => {} };
        global.document = { getElementById: () => null };
        global.fetch = (path) => { paths.push(path); return Promise.resolve({ status: 200, ok: true, json: () => Promise.resolve({}) }); };
        PB.source = null;
        PB.data.init().catch(() => {}).then(async () => {
          for (const one of input.cases) {
            state.sort = one.sort; state.minVolume = one.least; marketFilter.interval = one.interval; marketFilter.group = one.group;
            const want = all.wanted(one.ctx), check = (name, a, b) => { try { assert.deepStrictEqual(a, b); } catch (error) { bad.push([name, one.path, JSON.stringify(a), JSON.stringify(b)].join(' | ').slice(0, 400)); } };
            paths.length = 0;
            await PB.data.overallTop(one.ctx, want);
            if (one.top === 100) check('网址', paths[0], one.path);
            const floor = one.least * M, sorted = (rows) => PB.calc.sortOverall(floor ? rows.filter((row) => row.volume >= floor) : rows, one.sort.key, one.sort.dir);
            const whole = input.wholes[one.span], full = all.applyMarketScope(whole, PB.calc.overallRows(whole)), part = all.applyMarketScope(one.brief, PB.calc.overallRows(one.brief));
            const ranked = sorted(full.rows);
            check('头几行', sorted(part.rows), ranked.slice(0, one.top));
            check('几个够门槛', one.brief.brief.ranked, ranked.length);
            check('合计', all.tallyOf(part.rows, one.brief.brief), all.tallyOf(full.rows, null));
            check('各市场', part.reply.markets, full.reply.markets);
            check('这个地址', all.standing(one.ctx.arg, one.brief, part.rows), all.standing(one.ctx.arg, whole, full.rows));
            if (one.brief.rows.length < ranked.length) short++;
            if (!all.standing(one.ctx.arg, whole, full.rows).person) absent++;
            if (ranked.some((row, index) => index && ranked[index - 1].pnl === row.pnl)) tied++;
            // 大小写不一样的地址也认
            check('大写的地址', all.standing(one.ctx.arg.toUpperCase().replace('0X', '0x'), whole, full.rows), all.standing(one.ctx.arg, whole, full.rows));
          }
          output({ bad, short, absent, tied });
        });
    "#;
    let Some(found) = run_node(&page(&body), &json!({"code": page_code(), "cases": cases, "wholes": wholes})) else { return };
    assert_eq!(found["bad"], json!([]));
    assert!(found["short"].as_u64().unwrap() > 20 && found["absent"].as_u64().unwrap() > 5 && found["tied"].as_u64().unwrap() > 10, "{found}");
}

/// 什么时候前几名就够: 三种排法、周期 / 大类、成交额门槛、往后翻几页都够(翻得越后要得越多, 到 800 为止); 搜索、只看哪类地址、
/// 只看某个市场、轮数范围、按别的列排要整份。手上的一小份是照别的选择要的、或者不够长的, 不能拿来画。
#[test]
fn it_knows_when_the_first_places_are_enough() {
    let body = SETUP.to_string()
        + r#"
        const ctx = { end: '2026-12-03', days: 1, rolling: 24, arg: '' }, clean = JSON.stringify(state);
        const set = (change) => { Object.assign(state, JSON.parse(clean), change); return all.wanted(ctx); };
        const short = (want) => [want.enough, want.top, want.sort, want.dir, want.least];
        const wants = {
          first: short(set({})), third: short(set({ pager: { page: 3, size: 50 } })), big: short(set({ pager: { page: 4, size: 200 } })), far: short(set({ pager: { page: 17, size: 50 } })),
          roi: short(set({ sort: { key: 'roi', dir: 'asc' }, minVolume: 1000 })), rate: short(set({ sort: { key: 'rate', dir: 'desc' }, minVolume: 1000 })),
          query: short(set({ query: '0xa' })), scope: short(set({ scope: 'watch' })), market: short(set({ market: '0' })), min: short(set({ minRounds: 3 })), max: short(set({ maxRounds: 9 }))
        };
        set({});
        const reply = (want, rows, ranked) => ({ brief: { ranked: ranked }, rows: new Array(rows).fill(0), want: want });
        const base = all.wanted(ctx), has = (change) => all.covers(reply(Object.assign({}, base, change), 100, 5000), base);
        marketFilter.interval = '900'; marketFilter.group = 'us';
        const scoped = all.wanted(Object.assign({}, ctx, { arg: '0x' + 'AB'.repeat(20) }));
        marketFilter.interval = ''; marketFilter.group = '';
        const second = set({ pager: { page: 3, size: 50 } }), all5000 = reply(base, 100, 5000), all90 = reply(base, 90, 90);
        const covers = {
          same: has({}), sort: has({ sort: 'volume' }), dir: has({ dir: 'asc' }), least: has({ least: 100 }), interval: has({ interval: '300' }), group: has({ group: 'us' }), address: has({ address: '0xa' }),
          page: all.covers(all5000, second), short: all.covers(all90, second), whole: all.covers({ rows: [] }, set({ query: 'x' })), search: all.covers(all5000, set({ query: 'x' })),
          more: all.covers(reply(second, 200, 5000), set({}))
        };
        // 手上有没有整份、是不是手机, 决定要哪一种
        const calls = [];
        let held = null;
        PB.data.overallHeld = () => held;
        PB.data.overallWhole = () => { calls.push('变了的'); };
        PB.data.overallTop = () => { calls.push('前几名'); };
        [[null, false, {}], [null, true, {}], [null, false, { query: 'x' }], [{}, false, {}], [{}, true, {}], [{}, true, { query: 'x' }], [{}, false, { query: 'x' }]].forEach((one) => {
          held = one[0]; phone.on = one[1]; set(one[2]); all.latest(ctx);
        });
        // 刚收盘的几轮还没算完的时候, 先画着上一份齐的: 要是同一段、画得了现在的选择、不是很久以前的
        set({});
        const now = Date.now(), whole = { markets: [{ pending: 0 }], rows: [] }, late = [];
        const other = Object.assign({}, ctx, { rolling: null }), use = (where) => { const got = all.lately(where); return got ? got.at : null; };
        late.push(use(ctx));
        all.remember(ctx, { reply: whole, at: now }); late.push(use(ctx) === now, use(other));
        all.remember(ctx, { reply: { markets: [{ pending: 2 }], rows: [] }, at: now + 5 }); late.push(use(ctx) === now);
        all.remember(ctx, { reply: whole, at: now - 1900000 }); late.push(use(ctx));
        all.remember(ctx, { reply: Object.assign({ markets: [] }, all5000), at: now }); late.push(use(ctx) === now);
        set({ query: 'x' }); late.push(use(ctx));
        // 正显示着的对不上刚选的(新的还没到): 名字到了先不整页重画; 没取到的话说明白留着的是换之前的。整份的、已经离开这一页的不算
        set({});
        const page = (reply, connected) => { all.show({ data: { reply: reply }, ctx: ctx, node: { isConnected: connected !== false } }); return all.stale(); };
        const stale = [all.stale(), page(all5000)];
        set({ sort: { key: 'volume', dir: 'desc' } }); stale.push(page(all5000), page(all5000, false), page({ rows: [] }));
        set({ query: 'x' }); stale.push(page(all5000), page({ rows: [] }));
        set({}); marketFilter.interval = '900'; stale.push(page(all5000), page({ rows: [] })); marketFilter.interval = '';
        set({ pager: { page: 2, size: 50 } }); stale.push(page(all5000));
        set({ pager: { page: 3, size: 50 } }); stale.push(page(all5000), page(all90));
        output({ wants, covers, scoped, calls, late, stale });
    "#;
    let Some(found) = run_node(&page(&body), &json!({"code": page_code()})) else { return };
    assert_eq!(
        found["wants"],
        json!({
            "first": [true, 100, "pnl", "desc", 0], "third": [true, 200, "pnl", "desc", 0], "big": [true, 800, "pnl", "desc", 0], "far": [false, 100, "pnl", "desc", 0],
            "roi": [true, 100, "roi", "asc", 1000], "rate": [false, 100, "pnl", "desc", 0], "query": [false, 100, "pnl", "desc", 0], "scope": [false, 100, "pnl", "desc", 0],
            "market": [false, 100, "pnl", "desc", 0], "min": [false, 100, "pnl", "desc", 0], "max": [false, 100, "pnl", "desc", 0]
        })
    );
    assert_eq!(
        found["covers"],
        json!({"same": true, "sort": false, "dir": false, "least": false, "interval": false, "group": false, "address": false, "page": false, "short": true, "whole": true, "search": false, "more": true})
    );
    assert_eq!(found["scoped"], json!({"enough": true, "top": 100, "sort": "pnl", "dir": "desc", "least": 0, "interval": "900", "group": "us", "address": format!("0x{}", "ab".repeat(20))}));
    assert_eq!(found["calls"], json!(["前几名", "前几名", "前几名", "变了的", "前几名", "变了的", "变了的"]));
    assert_eq!(found["late"], json!([null, true, null, true, null, true, null]));
    assert_eq!(found["stale"], json!([false, false, true, false, false, true, false, true, false, false, true, false]));
}

/// 整份怎么要: 手上没有的要整份(since=0), 有的只要变了的; 合不起来就重新要整份; 正在要的时候不再要第二遍; 刚拿到的前几名和手上的
/// 是同一版就不用问; 看板没给版本的、只给了前几名的(还有市场没算完)不留; 没要到的下次照样能再要; 一共只留最近两段的。
#[test]
fn the_whole_is_kept_and_only_changes_are_asked_for() {
    let body = r#"
        const fields = ['address', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'markets', 'invested', 'last'];
        const marketFields = ['market', 'pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills', 'invested', 'last'];
        const cell = (pnl, volume) => [0, pnl, volume, 1, 1, 0, 0, 0, 1, volume, 9];
        const row = (address, pnl, volume) => [address, pnl, volume, 1, 1, 0, 0, 0, 1, [cell(pnl, volume)], volume, 9];
        const reply = (version, rows, more) => Object.assign({ fields, marketFields, count: rows.length, rows: rows,
          markets: [{ addresses: rows.length, pnl: PB.sum(rows, (one) => one[1]), volume: PB.sum(rows, (one) => one[2]) }] }, version ? { version } : {}, more);
        const first = reply('a.0', [row('0xA', 5, 10), row('0xB', 3, 10)]), second = reply('a.1', [row('0xC', 9, 20), row('0xA', 5, 10)]);
        const changed = Object.assign({}, second, { since: 'a.0', rows: [['0xC', [cell(9, 20)], null]], gone: ['0xb'] });
        const asked = [];
        let answers = [];
        PB.source = { overall: (end, days, address, hours, part) => { asked.push([end, days, address, hours, part.since || null, part.top]); const next = answers.shift(); return next instanceof Error ? Promise.reject(next) : Promise.resolve(next); } };
        const ctx = { end: '2026-12-03', days: 1, rolling: 24 }, day = { end: '2026-12-03', days: 1, rolling: null }, week = { end: '2026-12-03', days: 7, rolling: null }, want = { top: 100, address: '0xa' };
        const ask = async (where, given, version) => { asked.length = 0; answers = given; const got = await PB.data.overallWhole(where, want, version).catch((error) => error.message); return [got, asked.map((one) => one[4])]; };
        (async () => {
          const out = {};
          const [got1, since1] = await ask(ctx, [first]);
          out.first = [got1 === first, since1, asked[0], PB.data.overallHeld(ctx) === first, PB.data.overallHeld(day)];
          const [got2, since2] = await ask(ctx, [changed]);
          require('assert').deepStrictEqual(got2, second);
          out.changed = [since2, PB.data.overallHeld(ctx) === got2];
          out.known = (await ask(ctx, [], 'a.1')).map((one, index) => index ? one : one === got2);
          out.older = (await ask(ctx, [Object.assign({}, changed, { since: 'a.1', version: 'a.2', rows: [], gone: [] })], 'a.2')).map((one, index) => index ? one : one.version);
          // 合不起来(数对不上)、给的不是从手上那一版算的: 整份重新要
          const third = reply('b.0', [row('0xD', 1, 1)]);
          out.broken = (await ask(ctx, [Object.assign({}, changed, { since: 'a.2', version: 'a.3', count: 7 }), third])).map((one, index) => index ? one : one === third);
          out.stray = (await ask(ctx, [Object.assign({}, changed, { since: 'zz' }), first])).map((one, index) => index ? one : one === first);
          // 同时要两遍只问一次
          asked.length = 0; answers = [changed];
          const [left, right] = await Promise.all([PB.data.overallWhole(ctx, want), PB.data.overallWhole(ctx, want)]);
          out.together = [left === right, asked.length];
          // 还有市场没算完: 给的是前几名, 记着照什么要的; 不留, 手上的还是原来那一份
          const waiting = reply(null, [row('0xA', 5, 10)], { brief: { ranked: 1 }, pending: 3 }), before = PB.data.overallHeld(ctx);
          const [partial] = await ask(ctx, [waiting]);
          out.waiting = [partial === waiting, partial.want === want, PB.data.overallHeld(ctx) === before];
          // 没给版本的(有市场读不出来)不留
          const nameless = reply(null, [row('0xA', 5, 10)]);
          out.nameless = [(await ask(day, [nameless]))[0] === nameless, PB.data.overallHeld(day)];
          // 没要到: 手上的还在, 下次照样要
          out.failed = [(await ask(ctx, [new Error('断网了')]))[0], PB.data.overallHeld(ctx) === before, (await ask(ctx, [Object.assign({}, changed, { since: 'a.1', version: 'a.9', rows: [], gone: [] })]))[0].version];
          // 只留最近两段
          await ask(day, [first]); await ask(week, [first]);
          out.kept = [ctx, day, week].map((where) => !!PB.data.overallHeld(where));
          // 前几名的: 记着照什么要的, 整份的(更早的看板不认 top, 照给整份)不记
          answers = [waiting, nameless];
          out.top = [(await PB.data.overallTop(ctx, want)).want === want, (await PB.data.overallTop(ctx, want)).want === undefined];
          output(out);
        })().catch((error) => { console.error(error); process.exit(1); });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else { return };
    assert_eq!(found["first"], json!([true, ["0"], ["2026-12-03", 1, "0xa", 24, "0", 100], true, null]));
    assert_eq!(found["changed"], json!([["a.0"], true]), "合出来的和新的整份一样(node 里对过), 留着它");
    assert_eq!(found["known"], json!([true, []]), "同一版的不用问");
    assert_eq!(found["older"], json!(["a.2", ["a.1"]]));
    assert_eq!(found["broken"], json!([true, ["a.2", "0"]]));
    assert_eq!(found["stray"], json!([true, ["b.0", "0"]]));
    assert_eq!(found["together"], json!([true, 1]));
    assert_eq!(found["waiting"], json!([true, true, true]));
    assert_eq!(found["nameless"], json!([true, null]));
    assert_eq!(found["failed"], json!(["断网了", true, "a.9"]));
    assert_eq!(found["kept"], json!([false, true, true]));
    assert_eq!(found["top"], json!([true, true]));
}

/// 页面的写法: 画之前先要前几名或变了的; 合计、这个地址的一行照手上有什么来; 换范围的两处都会重新要; 导出等到整份;
/// 电脑上画完在后台取整份, 手机上不取; 正在打字、开着小框时不整页换。
#[test]
fn page_glue_for_the_short_list_is_in_place() {
    let all = embedded("js/all.js");
    for line in [
        "      return latest(ctx).then(function (reply) {",
        "scoped = applyMarketScope(rawReply, rawRows), reply = scoped.reply, rows = scoped.rows, tally = tallyOf(rows, brief);",
        "      if (brief && !waiting && !ui.phoneScreen()) setTimeout(board.takeWhole, 0);",
        "      takeWhole(true).then(exportAllCsv).catch(function (error) {",
        "      if (whole.version !== before && !ui.typingIn(card) && !document.querySelector('.popover, .modal-back')) { ctx.redraw(); return; }",
        "        return PB.data.overallWhole(ctx, wanted(ctx), partial && partial.version).then(function (whole) {",
        // 等新的时候: 名字到了不整页重画; 真重画了也先把原来那几行淡着画上; 没取到写明留着的是换之前的; 等的时候换了选择, 晚到的那份不用
        "    repaint: function () { return stale(); },",
        "      if (!box.firstChild) fill(asBefore());",
        "        var text = '刚选的范围或排法没取到(' + ((error && error.message) || String(error)) + '), 先留着换之前的', box = drawn.node.querySelector('.all-board.is-waiting');",
        "        if (box && wanted(ctx).enough) failNote(box, text, function () { waitNote(box); ctx.reload(); });",
        "            if (!covers(next, wanted(ctx))) { setTimeout(again, POLL_MS); return; }",
    ] {
        assert!(all.contains(line), "all.js 里没有这一句: {line}");
    }
    assert_eq!(all.matches("rescope(").count(), 5, "换范围的每一处都走 rescope(手上只有前几名时要重新要)");
    assert_eq!(all.matches("marketFilter.interval = ''; marketFilter.group = '';").count(), 2);
    // 手上只有前几名时不拿它当全部来数
    assert!(all.contains("    function matches() { return !partial ? lastList.length : wanted(ctx).enough ? partial.brief.ranked : null; }"));
    assert!(embedded("js/board.js").contains("ui.phoneScreen()") && !embedded("js/board.js").contains("function phoneScreen"));
}
