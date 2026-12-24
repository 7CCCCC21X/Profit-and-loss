//! 成交提醒(web/js/alerts.js): 哪些成交算新的、一笔只报一次、换轮以后才拉到的最后几秒不漏, 规则和门槛, 提醒里怎么写。
//! 不开浏览器, 用 node 跑页面的脚本; 界面(按钮、面板、声音、通知)另用无头浏览器走过。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node, script_file};

const A: &str = "0xA1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const B: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

/// 几个造数据的小工具: 一轮 300 秒, `fill(第几笔, 距开盘几秒, 另外的字段)`, `reply(这一轮, 上一轮)`。
fn alerts(body: &str) -> String {
    let tools = r#"
        PB.meta = { bigFill: 500, utcOffset: 28800, markets: [], series: 'btc-updown-5m' };
        const M = 1e6, OPEN = 1796227200;      /* 某一轮的开盘时刻 */
        const fill = (seq, t, more) => Object.assign({ seq: seq, event: seq, t: t, address: input.a, group: 'watch', side: 0, buy: true, price: 0.55, shares: 200 * M, usd: 110 * M, maker: false }, more);
        const round = (start, fills, more) => Object.assign({ start: start, end: start + 300, primed: true, polledAt: start + 1, fills: fills, positions: [] }, more);
        const reply = (now, prev) => ({ now: now.start + 1, error: null, interval: 300, round: now, prev: prev || null });
        const seqs = (items) => items.map((item) => item.last ? '上一轮 ' + item.fill.seq : item.fill.seq);
        const read = (feed, data, least) => { const got = feed.read(data, least || 3); return { fresh: seqs(got.fresh), opening: seqs(got.opening), lean: got.lean }; };
    "#;
    page(&format!("require({});{tools}{body}", script_file("alerts.js")))
}

/// 存着的规则补全、改到能填的范围里。以前有两套设置: "设置"里的"观察的地址下单时提示我"(每一笔都提醒、不出声),
/// 和实时监控页的"本地提醒"(门槛填 0 是不要这一条): 第一次照它们来, 不用重新设。
#[test]
fn old_alert_settings_carry_over_and_numbers_stay_in_range() {
    let body = r#"
        const local = (more) => Object.assign({ enabled: true, sound: true, desktop: false, watchMinUsd: 50, bigFillMinUsd: 1000, smartMinConsensus: 3, closeWarnSec: 30 }, more);
        const rules = PB.calc.alertRules, short = (r) => [r.watch, r.watchMin, r.big, r.bigMin, r.smart, r.smartMin, r.close, r.closeSec, r.sound, r.notify];
        output({
          fresh: short(rules(null, false, null)),
          oldOnly: short(rules(null, true, null)),
          localOnly: short(rules(null, false, local({}))),
          localZero: short(rules(null, false, local({ watchMinUsd: 0, closeWarnSec: 0, desktop: true, sound: false }))),
          localOff: short(rules(null, false, local({ enabled: false, bigFillMinUsd: 3000 }))),
          both: short(rules(null, true, local({ sound: false }))),
          saved: short(rules({ watch: false, big: true, bigMin: 20, smartMin: 99, closeSec: 1, watchMin: -5, sound: 'yes', extra: 1 }, true, local({}))),
          count: [PB.calc.alertCount(rules(null, false, null)), PB.calc.alertCount(rules(null, true, null)), PB.calc.alertCount(rules(null, false, local({})))],
          junk: [PB.calc.alertNumber('watchMin', 'abc'), PB.calc.alertNumber('bigMin', '1200.6'), PB.calc.alertNumber('closeSec', '')]
        });
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    // 观察, 门槛, 大单, 门槛, 聪明钱, 几个, 快收盘, 几秒, 出声, 通知
    assert_eq!(found["fresh"], json!([false, 0, false, 1000, false, 3, false, 30, true, true]), "没设过: 都不开");
    assert_eq!(found["oldOnly"], json!([true, 0, false, 1000, false, 3, false, 30, false, true]), "原来只在页面上弹一条, 不会忽然响起来");
    assert_eq!(found["localOnly"], json!([true, 50, true, 1000, true, 3, true, 30, true, false]));
    assert_eq!(found["localZero"], json!([false, 0, true, 1000, true, 3, false, 30, false, true]));
    assert_eq!(found["localOff"], json!([false, 50, false, 3000, false, 3, false, 30, true, true]), "关着的只留门槛");
    assert_eq!(found["both"], json!([true, 0, true, 1000, true, 3, true, 30, false, true]));
    assert_eq!(found["saved"], json!([false, 0, true, 500, false, 30, false, 5, true, true]), "存过新的以后不再看旧的; 大单最低 500");
    assert_eq!(found["count"], json!([0, 1, 4]));
    assert_eq!(found["junk"], json!([0, 1201, 5]));
}

/// 收盘前最后几秒的成交要过十来秒才出现在接口里, 那时候页面已经换到下一轮了(以前就漏了): 从"上一轮"里认出来, 报一次, 只报一次。
#[test]
fn trades_of_the_last_seconds_are_told_once_after_the_round_changed() {
    let body = r#"
        const feed = PB.calc.alertFeed(), next = OPEN + 300, seen = [];
        const old = [fill(1, 10), fill(2, 30)];
        seen.push(read(feed, reply(round(OPEN, old))));                                       /* 打开页面: 已经有的不算新的 */
        seen.push(read(feed, reply(round(OPEN, old))));
        seen.push(read(feed, reply(round(OPEN, [fill(5, 200)].concat(old)))));                 /* 新来一笔 */
        seen.push(read(feed, reply(round(OPEN, [fill(5, 200)].concat(old)))));                 /* 同一份再来: 不再报 */
        seen.push(read(feed, reply(round(next, []), round(OPEN, [fill(5, 200)].concat(old)))));      /* 换轮了 */
        seen.push(read(feed, reply(round(next, [fill(1, 3)]), round(OPEN, [fill(9, 299), fill(5, 200)].concat(old)))));   /* 收盘前 1 秒的才拉到 */
        seen.push(read(feed, reply(round(next, [fill(1, 3)]), round(OPEN, [fill(9, 299), fill(5, 200)].concat(old)))));
        seen.push(read(feed, reply(round(next, [fill(1, 3)]), { start: OPEN, end: next, primed: true })));                /* 上一轮的成交后来不带了 */
        output(seen);
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    let nothing = json!({"fresh": [], "opening": [], "lean": null});
    let told = |fresh: Value| json!({"fresh": fresh, "opening": [], "lean": null});
    assert_eq!(found, json!([nothing, nothing, told(json!([5])), nothing, nothing, told(json!(["上一轮 9", 1])), nothing, nothing]));
}

/// 看板重启(这一轮重新拉, 有几秒是空的)、断线几分钟、电脑睡了一觉、刚打开页面时这一轮还没拉好: 旧的不当新的又报一遍, 新的不漏。
#[test]
fn restarts_gaps_and_late_starts_neither_repeat_nor_miss() {
    let body = r#"
        const out = {}, two = [fill(2, 20), fill(1, 10)], next = OPEN + 300;
        let feed = PB.calc.alertFeed();
        read(feed, reply(round(OPEN, two)));
        out.restart = [read(feed, reply(round(OPEN, [], { primed: false }))), read(feed, reply(round(OPEN, two))), read(feed, reply(round(OPEN, [fill(3, 60)].concat(two))))].map((got) => got.fresh);
        /* 重启正好碰上换轮: 上一轮要过一会儿才补拉回来, 重启那会儿的(第 3 笔)照样报, 只报一次 */
        feed = PB.calc.alertFeed();
        read(feed, reply(round(OPEN, two)));
        const tail = round(OPEN, [fill(3, 290)].concat(two));
        out.rolled = [reply(round(next, [], { primed: false })), reply(round(next, [fill(1, 4)])), reply(round(next, [fill(1, 4)]), tail), reply(round(next, [fill(1, 4)]), tail)]
          .map((data) => read(feed, data).fresh);
        feed = PB.calc.alertFeed();
        read(feed, reply(round(OPEN, [fill(3, 60)].concat(two))));
        /* 断了几分钟, 回来已经是下一轮: 上一轮断线那会儿的补报, 新一轮的都算新的 */
        out.gap = read(feed, reply(round(next, [fill(1, 5)]), round(OPEN, [fill(8, 290), fill(3, 60)].concat(two)))).fresh;
        /* 睡了一觉, 隔了好几轮: 没看过的那个上一轮不翻旧账, 新一轮的照报 */
        out.slept = read(feed, reply(round(next + 3000, [fill(4, 40)]), round(next + 2700, [fill(50, 290)]))).fresh;
        /* 睡之前看过的轮次早就忘了也不要紧 */
        feed = PB.calc.alertFeed();
        out.late = [
          read(feed, { now: 1, round: null, prev: null }),
          read(feed, reply(round(OPEN, [], { primed: false }), round(OPEN - 300, [fill(7, 280)]))),      /* 打开页面: 这一轮还没拉好 */
          read(feed, reply(round(OPEN, two), round(OPEN - 300, [fill(7, 280)]))),                        /* 拉好的这一份是以前就有的 */
          read(feed, reply(round(OPEN, [fill(3, 60)].concat(two)), round(OPEN - 300, [fill(9, 299), fill(7, 280)])))
        ].map((got) => got.fresh.concat(got.opening));
        /* 打开页面以后、看板还在拉这一轮的那几秒里成交的(第 3 笔, 开盘后 55 秒), 算新的; 之前的(第 2 笔)不算 */
        const opened = (feed, data) => { const got = feed.read(data, 3, OPEN + 50); return seqs(got.fresh.concat(got.opening)); };
        feed = PB.calc.alertFeed();
        out.opened = [
          opened(feed, reply(round(OPEN, [], { primed: false }))),
          opened(feed, reply(round(OPEN, [fill(3, 55), fill(2, 49.5), fill(1, -20)]))),
          opened(feed, reply(round(OPEN, [fill(4, 58), fill(3, 55), fill(2, 49.5), fill(1, -20)])))
        ];
        feed = PB.calc.alertFeed();
        out.straight = opened(feed, reply(round(OPEN, [fill(2, 51), fill(1, 10)]), round(OPEN - 300, [fill(7, 299)])));
        /* 中途才收藏一个地址: 它刚才的成交(第 12、35 笔)跟着出现在里面, 不是新的; 之后的才是 */
        feed = PB.calc.alertFeed();
        out.added = [
          read(feed, reply(round(OPEN, two, { legs: 30 }))),
          read(feed, reply(round(OPEN, two, { legs: 40 }))),
          read(feed, reply(round(OPEN, [fill(35, 80), fill(12, 40)].concat(two), { legs: 41 }))),
          read(feed, reply(round(OPEN, [fill(42, 90), fill(35, 80), fill(12, 40)].concat(two), { legs: 44 })))
        ].map((got) => got.fresh.concat(got.opening));
        /* 重新打开提醒: 从头来 */
        feed.reset();
        out.again = [read(feed, reply(round(OPEN, [fill(3, 60)].concat(two)))).fresh, read(feed, reply(round(OPEN, [fill(4, 90), fill(3, 60)].concat(two)))).fresh];
        out.none = read(feed, null);
        output(out);
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found["restart"], json!([[], [], [3]]));
    assert_eq!(found["rolled"], json!([[], [1], ["上一轮 3"], []]));
    assert_eq!(found["gap"], json!(["上一轮 8", 1]));
    assert_eq!(found["slept"], json!([4]));
    assert_eq!(found["late"], json!([[], [], [], ["上一轮 9", 3]]));
    assert_eq!(found["opened"], json!([[], [3], [4]]));
    assert_eq!(found["straight"], json!([2]));
    assert_eq!(found["added"], json!([[], [], [], [42]]));
    assert_eq!(found["again"], json!([[], [4]]));
    assert_eq!(found["none"], json!({"fresh": [], "opening": [], "lean": null}));
}

/// 换到新一轮时, 它开盘前就有的成交(预挂的单成交了)单独归一堆, 合成一句; 之后才来的、开盘后的都照一笔一笔报。
#[test]
fn trades_before_the_open_come_as_one_line() {
    let body = r#"
        PB.names.set(input.a.toLowerCase(), '甲');
        const feed = PB.calc.alertFeed(), next = OPEN + 300, rules = PB.calc.alertRules({ watch: true, watchMin: 20, big: true, bigMin: 1000 });
        read(feed, reply(round(OPEN, [])));
        const c = (n) => '0x' + String(n).repeat(40).slice(0, 40), pre = [
          fill(9, -8.4, { usd: 1500 * M, shares: 3000 * M, price: 0.5, group: '', address: c(9) }),        /* 别人的大单, 开盘前 8 秒 */
          fill(8, -900, { usd: 2000 * M, shares: 4000 * M, price: 0.5, group: '', address: c(8) }),        /* 开盘前 15 分钟的: 太早, 不说 */
          fill(7, -30, { usd: 10 * M }),                                                                   /* 不到门槛 */
          fill(6, -1080, { side: 1, usd: 90 * M }),
          fill(5, -3600, { address: c(5), usd: 40 * M }), fill(4, -3600, { address: c(4), usd: 30 * M }), fill(3, -3600, { address: c(3), usd: 25 * M }),
          fill(1, -7200, { usd: 200 * M })
        ];
        const got = feed.read(reply(round(next, [fill(10, 2, { usd: 60 * M, shares: 100 * M, price: 0.6 })].concat(pre))), 3);
        const later = feed.read(reply(round(next, [fill(11, -1), fill(10, 2)].concat(pre))), 3);
        output({
          split: [seqs(got.opening), seqs(got.fresh)],
          groups: PB.calc.alertGroups(got, rules, 28800, next + 4).map((g) => [g.kind, g.title, g.lines, g.count]),
          only: PB.calc.alertGroups({ fresh: [], opening: got.opening, lean: null }, rules, 28800, next + 4).map((g) => g.title),
          later: [seqs(later.opening), seqs(later.fresh)]
        });
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found["split"], json!([[9, 8, 7, 6, 5, 4, 3, 1], [10]]));
    assert_eq!(
        found["groups"],
        json!([
            ["watch", "观察的地址成交了", [
                "这一轮开盘前就成交了 5 笔(USDT): 甲 买 Up 200、买 Down 90; 0x5555…5555 买 Up 40; 0x4444…4444 买 Up 30; 另外 1 个地址。最后一笔 12-02 23:47:00, 开盘前 18 分",
                "甲 吃单买入 Up 100 份 @0.60(60.00 USDT) · 00:05:02, 离收盘 4 分 58 秒"
            ], 1],
            ["big", "大单成交", ["0x9999…9999 吃单买入 Up 3,000 份 @0.50(1,500.00 USDT) · 00:04:51, 开盘前 8.4 秒"], 1]
        ])
    );
    assert_eq!(found["only"], json!(["观察的地址开盘前就成交了", "大单成交"]));
    assert_eq!(found["later"], json!([[], [11]]), "晚到的一笔照常报");
}

/// 一下来了好几笔: 提示里只写最新的 3 笔, 按成交先后(最新的在最下面), 更早的合成一句; 不管看板给的是什么顺序都一样。
/// 每一笔都写着是几点几分几秒、离收盘多远, 收盘以后才拉到的写明是上一轮的。
#[test]
fn a_batch_shows_the_newest_three_with_their_times() {
    let body = r#"
        PB.names.set(input.a.toLowerCase(), '甲');
        const rules = PB.calc.alertRules({ watch: true });
        const now = OPEN + 120, here = round(OPEN, []), item = (f, last) => ({ fill: f, round: last ? round(OPEN - 300, []) : here, last: !!last });
        const one = (seq) => item(fill(seq, seq * 20, { address: seq % 2 ? input.a : input.b, buy: seq !== 4, side: seq % 2 ? 0 : 1, shares: seq * 10 * M, price: 0.5, usd: seq * 5 * M, maker: seq === 5 }));
        const say = (list, more) => PB.calc.alertGroups({ fresh: list, opening: [], lean: null }, Object.assign({}, rules, more), 28800, now).map((g) => [g.title, g.lines, g.count, g.rows.length]);
        const day = 86400, long = { start: OPEN - 3 * 3600, end: OPEN + 9 * 3600 };
        output({
          five: say([5, 4, 3, 2, 1].map(one)),
          same: JSON.stringify(say([2, 5, 1, 3, 4].map(one))) === JSON.stringify(say([5, 4, 3, 2, 1].map(one))),
          least: say([5, 4, 3, 2, 1].map(one), { watchMin: 20 }),
          off: say([one(1)], { watch: false }),
          last: say([item(fill(9, 299, { price: 0.985 }), true), item(fill(1, 3))]),
          when: [
            PB.calc.fillWhen({ t: 10 }, here, false, 28800, now), PB.calc.fillWhen({ t: 239.6 }, here, false, 28800, now), PB.calc.fillWhen({ t: 299.2 }, here, true, 28800, now),
            PB.calc.fillWhen({ t: 303 }, here, true, 28800, now), PB.calc.fillWhen({ t: -2.4 }, here, false, 28800, now), PB.calc.fillWhen({ t: -40 }, here, true, 28800, now),
            PB.calc.fillWhen({ t: 60 }, long, false, 28800, OPEN), PB.calc.fillWhen({ t: 60 }, { start: OPEN - day, end: OPEN + day }, false, 28800, OPEN)
          ]
        });
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A, "b": B})) else {
        return;
    };
    let short_b = "0xb2b2…b2b2";
    let fourth = format!("{short_b} 吃单卖出 Down 40 份 @0.50(20.00 USDT) · 00:01:20, 离收盘 3 分 40 秒");
    let fifth = "甲 挂单买入 Up 50 份 @0.50(25.00 USDT) · 00:01:40, 离收盘 3 分 20 秒";
    assert_eq!(
        found["five"],
        json!([["观察的地址成交了 5 笔", ["另外还有 2 笔更早的, 到\"实时监控\"看全部", "甲 吃单买入 Up 30 份 @0.50(15.00 USDT) · 00:01:00, 离收盘 4 分", fourth, fifth], 5, 5]])
    );
    assert_eq!(found["same"], json!(true));
    assert_eq!(found["least"], json!([["观察的地址成交了 2 笔", [fourth, fifth], 2, 2]]));
    assert_eq!(found["off"], json!([]));
    assert_eq!(
        found["last"],
        json!([["观察的地址成交了 2 笔", [
            "甲 吃单买入 Up 200 份 @0.985(110.00 USDT) · 12-02 23:59:59, 上一轮收盘前 1 秒",
            "甲 吃单买入 Up 200 份 @0.55(110.00 USDT) · 00:00:03, 离收盘 4 分 57 秒"
        ], 2, 2]]),
        "昨天的写上日期"
    );
    assert_eq!(
        found["when"],
        json!([
            "00:00:10, 离收盘 4 分 50 秒",
            "00:03:59, 离收盘 60 秒",
            "00:04:59, 上一轮收盘前 1 秒",
            "00:05:03, 上一轮收盘后 3 秒",
            "12-02 23:59:57, 开盘前 2.4 秒",
            "12-02 23:59:20, 上一轮开盘前 40 秒",
            "12-02 21:01:00, 离收盘 12 小时",
            "12-02 00:01:00, 离收盘 48 小时"
        ])
    );
}

/// 一笔成交有好几腿(一个吃单、几个挂单): 同一个地址的合成一条; 大单一笔只说一次(写吃单的那一腿); 观察的地址成交了大单, 不再按"大单"重复说一遍。
#[test]
fn one_trade_is_told_once() {
    let body = r#"
        PB.names.set(input.a.toLowerCase(), '甲');
        const now = OPEN + 60, here = round(OPEN, []), item = (f) => ({ fill: f, round: here, last: false });
        const other = (n) => '0x' + String(n).repeat(40).slice(0, 40);
        const legs = [      /* 第 7 笔成交: 9 号吃单 1,800, 吃到 8 号 1,100 和 5 号 700 */
          fill(20, 30, { event: 7, address: other(9), group: '', usd: 1800 * M, shares: 3000 * M, price: 0.6 }),
          fill(21, 30, { event: 7, address: other(8), group: '', maker: true, side: 1, usd: 1100 * M, shares: 2000 * M, price: 0.55 }),
          fill(22, 30, { event: 7, address: other(5), group: 'smart', maker: true, side: 1, usd: 700 * M, shares: 1000 * M, price: 0.7 })
        ];
        const mine = [      /* 第 8 笔: 甲吃单, 两腿都是甲的挂单被另一个人吃到(第 9 笔) */
          fill(30, 40, { event: 8, usd: 1200 * M, shares: 2000 * M, price: 0.6 }),
          fill(31, 40, { event: 8, address: other(6), group: '', maker: true, side: 1, usd: 800 * M, shares: 2000 * M, price: 0.4 }),
          fill(40, 50, { event: 9, address: other(6), group: '', usd: 900 * M, shares: 1500 * M, price: 0.6 }),
          fill(41, 50, { event: 9, maker: true, usd: 300 * M, shares: 600 * M, price: 0.5 }), fill(42, 50, { event: 9, maker: true, usd: 600 * M, shares: 1000 * M, price: 0.6 })
        ];
        const say = (list, rules) => PB.calc.alertGroups({ fresh: list.map(item), opening: [], lean: null }, PB.calc.alertRules(rules), 28800, now).map((g) => [g.kind, g.lines.map((line) => line.split(' · ')[0])]);
        output({
          big: say(legs, { big: true, bigMin: 1000 }),
          small: say(legs, { big: true, bigMin: 1900 }),
          maker: say(legs.slice(1), { big: true, bigMin: 500 }),
          both: say(legs.concat(mine), { watch: true, big: true, bigMin: 500 }),
          high: say(mine, { watch: true, watchMin: 5000, big: true, bigMin: 1000 })
        });
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found["big"], json!([["big", ["0x9999…9999 吃单买入 Up 3,000 份 @0.60(1,800.00 USDT)"]]]));
    assert_eq!(found["small"], json!([]));
    assert_eq!(found["maker"], json!([["big", ["0x8888…8888 挂单买入 Down 2,000 份 @0.55(1,100.00 USDT)"]]]), "吃单的那一腿没给出来时写最大的挂单");
    assert_eq!(
        found["both"],
        json!([
            ["watch", ["甲 吃单买入 Up 2,000 份 @0.60(1,200.00 USDT)", "甲 挂单买入 Up 1,600 份 @0.563(900.00 USDT)"]],
            ["big", ["0x9999…9999 吃单买入 Up 3,000 份 @0.60(1,800.00 USDT)"]]
        ]),
        "甲的两笔都够大, 但已经按观察的地址说过了"
    );
    assert_eq!(found["high"], json!([["big", ["甲 吃单买入 Up 2,000 份 @0.60(1,200.00 USDT)"]]]), "没到观察的门槛、够得上大单的照大单说");
}

/// 聪明钱: 够几个、而且是另一边的两倍以上, 才算一致; 一轮里变成一致时说一次, 换了边再说一次; 打开页面时已经一致的不说。
/// 快收盘: 每一轮只说一次。
#[test]
fn smart_money_and_closing_are_told_once_a_round() {
    let body = r#"
        const crowd = (up, down) => Array(up).fill({ group: 'smart', sharesA: 5 * M, sharesB: 1 * M }).concat(Array(down).fill({ group: 'smart', sharesA: 0, sharesB: 2 * M }),
          [{ group: 'watch', sharesA: 9 * M, sharesB: 0 }, { group: 'smart', sharesA: 3 * M, sharesB: 3 * M }]);
        const lean = PB.calc.smartLean, feed = PB.calc.alertFeed(), at = (start, up, down) => { const got = feed.read(reply(round(start, [], { positions: crowd(up, down) })), 3); return got.lean && [got.lean.side, got.lean.up, got.lean.down]; };
        const seen = [at(OPEN, 4, 0), at(OPEN, 4, 1), at(OPEN, 0, 4), at(OPEN, 0, 5), at(OPEN + 300, 2, 0), at(OPEN + 300, 3, 0), at(OPEN + 300, 3, 0), at(OPEN + 300, 3, 2), at(OPEN + 300, 6, 2)];
        const groups = PB.calc.alertGroups({ fresh: [], opening: [], lean: { side: 1, up: 1, down: 4 } }, PB.calc.alertRules({ smart: true }), 28800, OPEN).map((g) => [g.kind, g.title, g.lines]);
        const bell = PB.calc.alertFeed(), left = (now) => { const got = bell.closing(now, 30); return got && Math.round(got.left); };
        const rings = [left(OPEN)];
        bell.read(reply(round(OPEN, [])), 3);
        rings.push(left(OPEN + 200), left(OPEN + 271), left(OPEN + 272), left(OPEN + 299), left(OPEN + 301));
        bell.read(reply(round(OPEN + 300, [])), 3);
        rings.push(left(OPEN + 569), left(OPEN + 570), left(OPEN + 580));
        output({ lean: [lean(crowd(3, 1), 3), lean(crowd(3, 2), 3), lean(crowd(2, 0), 3), lean(crowd(1, 3), 3), lean([], 1), lean(null, 1)].map((l) => l.side), seen, groups, rings });
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found["lean"], json!([0, null, null, 1, null, null]));
    assert_eq!(found["seen"], json!([null, null, [1, 0, 4], null, null, [0, 3, 0], null, null, null]), "已经一致的、没换边的不再说");
    assert_eq!(found["groups"], json!([["smart", "聪明钱方向一致", ["都在看 Down: 1 个偏 Up, 4 个偏 Down"]]]));
    assert_eq!(found["rings"], json!([null, null, 29, null, null, null, null, 30, null]));
}

/// 加了星的聪明钱还是聪明钱: 算方向时照样算进去; 至少 3 个偏同一边、而且是另一边的两倍以上才写"一致",
/// 2 个对 1 个只说人数太少(以前也写"多头一致")。
#[test]
fn starred_smart_money_and_small_crowds() {
    let body = r#"
        const smart = (net, starred) => ({ group: starred ? 'watch' : 'smart', smart: true, sharesA: Math.max(net, 0) * M, sharesB: Math.max(-net, 0) * M });
        const watched = (net) => ({ group: 'watch', smart: false, sharesA: Math.max(net, 0) * M, sharesB: Math.max(-net, 0) * M });
        const pick = (lean) => [lean.side, lean.up, lean.down, lean.look];
        const plain = [smart(5), smart(5), smart(-5), smart(-5)], starred = [smart(5), smart(5), smart(-5), smart(-5, true)];
        const looks = [[3, 0], [3, 1], [4, 2], [0, 3], [2, 1], [2, 0], [1, 1], [2, 2], [3, 2], [1, 0], [0, 0]].map(([up, down]) =>
          PB.calc.leanOf(Array(up).fill(smart(5)).concat(Array(down).fill(smart(-5)), [smart(0)]), 3).look);
        output({ plain: pick(PB.calc.smartLean(plain, 3)), starred: pick(PB.calc.smartLean(starred.concat(watched(9), watched(9), watched(9)), 3)), looks,
          who: [smart(1), smart(1, true), watched(1), { group: 'smart' }, { group: null }, null].map(PB.calc.isSmart) });
    "#;
    let Some(found) = run_node(&alerts(body), &json!({"a": A})) else {
        return;
    };
    assert_eq!(found["plain"], json!([null, 2, 2, "split"]));
    assert_eq!(found["starred"], found["plain"], "给其中一个加了星, 方向不变; 只在观察列表里的不算");
    assert_eq!(found["looks"], json!(["up", "up", "up", "down", "few", "few", "few", "split", "split", null, null]));
    assert_eq!(found["who"], json!([true, true, false, true, false, false]));
}

/// 接到页面上的几处写法: 实时数据每来一份都交给提醒看(不管在看哪一页); 页面在后台时由单独线程喊着去问;
/// 没在看这个窗口就发系统通知(以前要页面完全看不见才发), 安卓上经后台小程序发; 那两个小文件打进程序里、不缓存任何页面。
#[test]
fn page_glue_for_alerts_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    expect(
        "js/app.js",
        &[
            "      [function () { PB.alerts.read(data); }, function () { PB.emit('live', data); }].forEach(function (work) {",
            "    return PB.meta.online && ((view && view.wantsLive) || PB.alerts.on());",
            "    if (!liveWanted() || (document.hidden && !PB.alerts.on())) return;",
            // 一打开页面就问(以前在排行榜上要等 7 秒, 这几秒里的成交都当成旧的); 看板还没取好这一轮的, 2 秒以后再问
            "    if (PB.liveData && !(round && round.primed)) wait = Math.min(wait, 2000);",
            "    if (Date.now() - liveAt > wait) wait = 150;       // 刚打开页面、刚切到要看实时数据的页面: 马上问一次",
            "        ticker = new Worker('js/ticker.js');",
            "        ticker.onmessage = function () { if (document.hidden) beat(); };",
            "      if (liveDue && now >= liveDue) pollLive();",
            "    PB.alerts.beat();",
            "    if (event.key === 'predict-board.alerts') { PB.alerts.reload(); return; }",
            "      left.appendChild(PB.alertSetting(close));",
        ],
    );
    expect(
        "js/alerts.js",
        &[
            "  PB.away = function () { return document.hidden || (!!document.hasFocus && !document.hasFocus()); };",
            "    if (!PB.canNotify() || !PB.away()) return;",
            "    helper = helper || navigator.serviceWorker.register('js/sw.js').then(function (registration) {",
            "      helperReady().then(function (registration) { return registration.showNotification(title, options); })",
        ],
    );
    let index = embedded("index.html");
    assert!(index.contains("<script src=\"js/alerts.js\"></script>"));
    let helper = embedded("js/sw.js");
    assert!(!helper.contains("'fetch'") && !helper.contains("caches"), "后台小程序不拦请求、不缓存页面");
    assert!(embedded("js/ticker.js").contains("setInterval(function () { postMessage(0); }, 1000);"));
    for file in ["js/alerts.js", "js/app.js", "js/live.js", "js/sw.js"] {
        assert!(!embedded(file).contains("innerHTML"), "{file} 不用 innerHTML");
    }
}
