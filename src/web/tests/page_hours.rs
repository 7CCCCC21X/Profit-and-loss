//! 轮次复盘页的"每小时成交额": 页面自己按钟点加的一天和看板算的一样(夏令时结束那天也一样)、近几天每个钟点平均每天多少、
//! 最热闹和最冷清的钟点、热力图分几档、每天的合计各是什么情况、取数时记住最近几次算完了的。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。画图、点柱子筛轮次那几行在最后核对写法(界面另用无头浏览器实际走过)。

use std::collections::BTreeMap;

use jiff::civil::Date;
use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use super::support::*;
use crate::clock::{resolve_zone, shift_date};
use crate::rounds::{RoundResult, State};
use crate::web::engine::Engine;
use crate::web::HOUR_FIELDS;

/// 页面按这一天的榜单数据把各轮加到 24 个钟点里, 也说一下每一轮算在几点。
const DAY_HOURS: &str = r#"
    PB.D = {};
    input.day.roundFields.forEach((name, index) => { PB.D[name] = index; });
    const day = input.day;
    output({
      hours: PB.calc.dayHours(day),
      at: day.rounds.map((round) => PB.calc.hourOf(round[PB.D.start], day.utcOffset)),
      fields: PB.calc.HOUR_FIELDS,
      empty: PB.calc.dayHours(Object.assign({}, day, { rounds: [] }))
    });
"#;

/// 北京时间 12 月 3 日: 0 点两轮(一轮 Down 赢, 它唯一的一笔在开盘前成交)、5 点两轮(一轮平局)、12 点一轮(没记下成交额、手续费和
/// 每一段的成交额)、23 点一轮, 还有一轮没开出来。页面加出来的每个钟点(轮数、成交额、手续费、地址数、笔数、Up 赢、Down 赢、
/// 开盘前成交的)要和看板算的一模一样; 没记下的数两边都当 0。
#[test]
fn the_page_puts_rounds_into_hours_like_the_board() {
    let bench = Bench::new("page-hours");
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    settle(&bench.cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), buyer: ME2, outcome: DOWN, price: "0.4", shares: "37", second: -20, ..Trade::default() });
    settle(&bench.cache, MIDNIGHT + 5 * 3600 + 600, &Trade { buyer: OTHER2, price: "0.93", shares: "1234.5", ..Trade::default() });
    settle(&bench.cache, MIDNIGHT + 5 * 3600 + 900, &Trade { winner: Some("tie"), buyer: STRANGER, ..Trade::default() });
    settle(&bench.cache, MIDNIGHT + 23 * 3600 + 3300, &Trade { buyer: ME2, shares: "8", ..Trade::default() });
    let mut blank = settle(&bench.cache, MIDNIGHT + 12 * 3600, &Trade { second: -30, ..Trade::default() });
    blank.meta.insert("volume".into(), Value::Null);
    blank.meta.insert("fees".into(), Value::Null);
    blank.meta.insert("flow".into(), Value::Null);
    bench.cache.save_round(&blank, (MIDNIGHT + 12 * 3600 + 400) as f64).unwrap();
    bench.cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 1200, State::Missing), (MIDNIGHT + 2000) as f64).unwrap(); // 没开出来
    let engine = bench.engine();
    let totals = engine.day_totals(day(), true).unwrap().unwrap().json(day());
    let Some(found) = run_node(&page(DAY_HOURS), &json!({"day": engine.day_data(day()).unwrap()})) else {
        return;
    };
    assert_eq!(found["hours"], totals["hours"]);
    assert_eq!(found["at"], json!([0, 0, 5, 5, 12, 23]));
    assert_eq!(found["fields"], json!(HOUR_FIELDS));
    // 一轮都没结算的一天: 和看板一样是空的(不是 24 行 0)
    let before = shift_date(day(), -1).unwrap();
    assert_eq!(found["empty"], json!([]));
    assert_eq!(engine.day_totals(before, true).unwrap().unwrap().json(before)["hours"], json!([]));
    let hours = found["hours"].as_array().unwrap();
    let column = |name: &str| HOUR_FIELDS.iter().position(|field| *field == name).unwrap();
    let pick = |hour: usize, name: &str| hours[hour][column(name)].as_i64().unwrap();
    assert_eq!([pick(0, "rounds"), pick(5, "rounds"), pick(23, "rounds"), pick(12, "rounds"), pick(13, "rounds")], [2, 2, 1, 1, 0]);
    assert_eq!([pick(12, "volume"), pick(12, "fees"), pick(12, "up"), pick(12, "pre")], [0, 0, 1, 0]);
    // 开盘前成交的: 0 点那一轮开盘前 20 秒的 37 份 @0.4; 别的都在开盘以后
    assert_eq!([pick(0, "pre"), pick(5, "pre"), pick(23, "pre")], [usd("14.8"), 0, 0]);
    // 没记下每一段成交额的那一轮不算: 开盘前的是另外 5 轮的
    assert_eq!(json!([totals["pre"], totals["preRounds"], totals["settled"]]), json!([usd("14.8"), 5, 6]));
    assert_eq!([pick(0, "up"), pick(0, "down"), pick(5, "up"), pick(5, "down")], [1, 1, 1, 0]); // 平局两边都不算
    assert!(pick(5, "volume") > pick(0, "volume") && pick(0, "fees") > 0 && pick(5, "accounts") >= 2, "{found}");
}

/// 夏令时结束那天(纽约 11 月 1 日有 25 个小时): 两次 1:30 都算 1 点, 之后按冬令时算(22:55 算 22 点, 不是 23 点)。
/// 页面按每一刻的时区偏移算, 和看板一样。
#[test]
fn the_page_follows_the_clock_on_the_day_summer_time_ends() {
    let bench = Bench::new("page-hours-dst");
    let midnight = 1_793_505_600; // 2026-11-01 00:00, 纽约(夏令时, 比 UTC 慢 4 小时)
    for start in [midnight + 5400, midnight + 9000, midnight + 4 * 3600, midnight + 23 * 3600 + 3300] {
        settle(&bench.cache, start, &Trade::default());
    }
    let engine = Engine::new(bench.cache.clone(), SERIES, resolve_zone("America/New_York").unwrap(), 300, 0, bench.clock.clock());
    let date = Date::constant(2026, 11, 1);
    let totals = engine.day_totals(date, true).unwrap().unwrap().json(date);
    let body = format!("PB.meta = {{ timezone: 'America/New_York' }};{DAY_HOURS}");
    let Some(found) = run_node(&page(&body), &json!({"day": engine.day_data(date).unwrap()})) else {
        return;
    };
    assert_eq!(found["hours"], totals["hours"]);
    assert_eq!(found["at"], json!([1, 1, 3, 22]));
}

/// 近几天: 每个钟点平均每天多少只算"收齐了"的(那一天结算完了, 或者这个钟点的轮次都结算了), 没收齐的照样画在热力图上;
/// 最热闹的三个钟点(一样多的早的在前)、最冷清的一个、各钟点的平均、热力图的深浅范围(只看收齐了的格子)。
/// 每天的数是按回答里给的各列顺序认的(hourFields), 不是写死的。
#[test]
fn hours_over_several_days() {
    let body = r#"
        const fields = ['down', 'up', 'events', 'accounts', 'fees', 'volume', 'rounds'];
        // 一格: 轮数、成交额; 地址数是轮数的 2 倍、笔数 3 倍, 手续费是成交额的十分之一, Up 赢的比 Down 赢的多一轮
        const cell = (rounds, volume) => {
          const values = { rounds, volume, fees: volume / 10, accounts: rounds * 2, events: rounds * 3, up: Math.ceil(rounds / 2), down: Math.floor(rounds / 2) };
          return fields.map((name) => values[name]);
        };
        const hours = (cells) => Array.from({ length: 24 }, (_, hour) => cells[hour] || cell(0, 0));
        const days = [
          { date: '2026-12-01', state: 'done', complete: true, hours: hours({ 0: cell(12, 100), 1: cell(12, 300), 2: cell(12, 200), 3: cell(10, 50) }) },
          { date: '2026-12-02', state: 'partial', complete: false, marked: true, hours: hours({ 0: cell(12, 500), 1: cell(12, 300), 2: cell(5, 1000), 4: cell(3, 40) }) },
          { date: '2026-12-03', state: 'pending', complete: false, hours: [] },
          { date: '2026-12-04', state: 'empty', complete: false, hours: [] }
        ];
        const view = PB.calc.hourView(days, fields, 12);
        const pickHour = (sum) => [sum.hour, sum.seen, sum.days, sum.finished, sum.value, sum.partial, sum.volume, sum.rounds, sum.accounts, sum.events, sum.fees, sum.up, sum.down];
        const pickCell = (one) => one && [one.hour, one.volume, one.rounds, one.finished];
        output({
          hours: view.hours.slice(0, 6).map(pickHour),
          rest: view.hours.slice(6).every((sum) => sum.seen === 0 && sum.value === 0 && !sum.partial),
          days: view.days.map((row) => [row.date, row.state, row.marked, row.total, row.cells.length, row.cells.slice(0, 6).map(pickCell)]),
          facts: [view.counted, view.pending, view.total, view.mean, view.top, view.low, view.ranked, view.scale],
          // 只有一天、只有没收齐的数: 按有的算, 但不排名次、没有平均和深浅范围
          single: (() => {
            const only = PB.calc.hourView([{ date: '2026-12-05', state: 'partial', complete: false, marked: true, hours: hours({ 9: cell(4, 80) }) }], fields, 12);
            return [only.hours[9].value, only.hours[9].partial, only.mean, only.top, only.low, only.ranked, only.scale, only.days[0].cells[9].finished];
          })(),
          none: PB.calc.hourView([], fields, 12),
          // 一个小时 24 轮(夏令时结束那天的 1 点)也算收齐了; 换成一小时 6 轮(10 分钟一轮), 6 轮就收齐了
          long: PB.calc.hourView([{ date: '2026-11-01', state: 'partial', complete: false, hours: hours({ 1: cell(24, 10) }) }], fields, 12).hours[1].days,
          slow: PB.calc.hourView([{ date: '2026-12-06', state: 'partial', complete: false, hours: hours({ 1: cell(6, 10), 2: cell(5, 10) }) }], fields, 6).hours.slice(1, 3).map((sum) => sum.days)
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    // [钟点, 有数据的天数, 收齐了的天数, 收齐了的成交额, 平均每天, 只有没收齐的, 成交额合计, 轮数, 地址数, 笔数, 手续费, Up, Down]
    assert_eq!(
        found["hours"],
        json!([
            [0, 2, 2, 600, 300, false, 600, 24, 48, 72, 60, 12, 12],
            [1, 2, 2, 600, 300, false, 600, 24, 48, 72, 60, 12, 12],
            [2, 2, 1, 200, 200, false, 1200, 17, 34, 51, 120, 9, 8], // 12 月 2 日这个钟点只结算了 5 轮: 不算进平均
            [3, 1, 1, 50, 50, false, 50, 10, 20, 30, 5, 5, 5],     // 结算完了的一天: 只有 10 轮也算收齐(另外两轮没开出来)
            [4, 1, 0, 0, 40, true, 40, 3, 6, 9, 4, 2, 1],          // 一天都没收齐: 按有的数算, 标出来
            [5, 0, 0, 0, 0, false, 0, 0, 0, 0, 0, 0, 0],
        ])
    );
    assert_eq!(found["rest"], true);
    assert_eq!(
        found["days"],
        json!([
            ["2026-12-01", "done", false, 650, 24, [[0, 100, 12, true], [1, 300, 12, true], [2, 200, 12, true], [3, 50, 10, true], null, null]],
            ["2026-12-02", "partial", true, 1840, 24, [[0, 500, 12, true], [1, 300, 12, true], [2, 1000, 5, false], null, [4, 40, 3, false], null]],
            ["2026-12-03", "pending", false, 0, 0, []],
            ["2026-12-04", "empty", false, 0, 0, []],
        ])
    );
    // 有数据的 2 天、还在算的 1 天、成交额合计(没收齐的也算)、各钟点平均每天的平均 (300+300+200+50)/4、
    // 最热闹的三个(0 点和 1 点一样多, 早的在前)、最冷清的、排了名次的钟点数、收齐了的格子里最少和最多
    assert_eq!(found["facts"], json!([2, 1, 2490, 212.5, [0, 1, 2], 3, 4, {"low": 50, "high": 500}]));
    assert_eq!(found["single"], json!([80, true, null, [], null, 0, null, false]));
    let none = &found["none"];
    assert_eq!(
        json!([none["days"], none["counted"], none["pending"], none["total"], none["mean"], none["top"], none["low"], none["ranked"], none["scale"]]),
        json!([[], 0, 0, 0, null, [], null, 0, null])
    );
    assert_eq!(none["hours"].as_array().unwrap().len(), 24);
    assert_eq!(found["long"], 1);
    assert_eq!(found["slow"], json!([1, 0]));
}

/// 每个钟点里开盘前成交的: 和成交额一样算 —— 看近几天的是收齐了的日子平均每天多少(没收齐的不算进平均), 一天都没收齐的按有的数算;
/// 每天、几天合起来各开盘前成交了多少。看板没给开盘前的(旧版回答的 hourFields 里没有 pre): 都当 0, 页面不画那一段。
#[test]
fn pre_open_volume_by_hour() {
    let body = r#"
        const fields = ['rounds', 'volume', 'fees', 'accounts', 'events', 'up', 'down', 'pre'];
        const cell = (rounds, volume, pre) => [rounds, volume, 0, rounds, rounds, rounds, 0, pre];
        const hours = (cells) => Array.from({ length: 24 }, (_, hour) => cells[hour] || cell(0, 0, 0));
        const days = [
          { date: '2026-12-01', state: 'done', complete: true, hours: hours({ 0: cell(12, 100, 10), 1: cell(12, 300, 0) }) },
          { date: '2026-12-02', state: 'partial', complete: false, hours: hours({ 0: cell(12, 500, 90), 1: cell(5, 900, 300), 2: cell(4, 80, 20) }) }
        ];
        const view = PB.calc.hourView(days, fields, 12);
        const old = PB.calc.hourView(days.map((day) => Object.assign({}, day, { hours: day.hours.map((row) => row.slice(0, 7)) })), fields.slice(0, 7), 12);
        output({
          hours: view.hours.slice(0, 3).map((sum) => [sum.hour, sum.value, sum.preValue, sum.pre, sum.finishedPre]),
          days: view.days.map((row) => [row.date, row.total, row.pre]),
          facts: [view.hasPre, view.total, view.pre],
          old: [old.hasPre, old.pre, old.hours[0].preValue, old.hours[0].value]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    // [钟点, 平均每天, 其中开盘前的(平均每天), 开盘前合计, 收齐了的开盘前合计]
    assert_eq!(
        found["hours"],
        json!([
            [0, 300, 50, 100, 100],      // 两天都收齐了: (10 + 90) / 2
            [1, 300, 0, 300, 0],         // 12 月 2 日这个钟点只结算了 5 轮: 不算进平均, 只按 12 月 1 日的
            [2, 80, 20, 20, 0],          // 一天都没收齐: 按有的数算
        ])
    );
    assert_eq!(found["days"], json!([["2026-12-01", 400, 10], ["2026-12-02", 1480, 410]]));
    assert_eq!(found["facts"], json!([true, 1880, 420]));
    assert_eq!(found["old"], json!([false, 0, 0, 300]));
}

/// 热力图分 5 档: 收齐了的格子里最少的是 1 档、最多的是 5 档, 中间均分; 没收齐的比最少的还少也算 1 档;
/// 没有数据是 0; 所有格子一样多时都是中间那档。
#[test]
fn heat_levels() {
    let body = r#"
        const scale = { low: 50, high: 550 };
        output({
          steps: [50, 149.99, 150, 249.99, 250, 349.99, 350, 449.99, 450, 549.99, 550, 900, 10, 0].map((value) => PB.calc.heatLevel(value, scale)),
          none: [PB.calc.heatLevel(null, scale), PB.calc.heatLevel(undefined, scale), PB.calc.heatLevel(100, null)],
          flat: [PB.calc.heatLevel(70, { low: 70, high: 70 }), PB.calc.heatLevel(10, { low: 70, high: 70 })]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["steps"], json!([1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 5, 5, 1, 1]));
    assert_eq!(found["none"], json!([0, 0, 0]));
    assert_eq!(found["flat"], json!([3, 3]));
}

/// 看板给的近几天(/api/totals): 每一天是什么情况(还在算、读不出来、快照里没有、一轮都没结算、没结算完、结算完了),
/// 只有后两种带着各钟点的数; 正在看的日子标出来; 老版本的看板不给钟点的, 当没有。
#[test]
fn days_from_the_board_for_the_hour_view() {
    let body = r#"
        const row = [1, 2, 3, 4, 5, 1, 0];
        const reply = { end: '2026-12-07', pending: 1, days: [
          { date: '2026-12-01', pending: true },
          { date: '2026-12-02', error: '这一天的数据读不出来' },
          { date: '2026-12-03', absent: true },
          { date: '2026-12-04', settled: 0, complete: false, hours: [] },
          { date: '2026-12-05', settled: 100, complete: false, hours: [row] },
          { date: '2026-12-06', settled: 288, complete: true, hours: [row, row] },
          { date: '2026-12-07', settled: 288, complete: true }
        ] };
        output({
          days: PB.calc.hourDays(reply, ['2026-12-05', '2026-12-09']),
          plain: PB.calc.hourDays({ days: [{ date: '2026-12-06', settled: 1, complete: false, hours: [row] }] }),
          none: [PB.calc.hourDays(null, []), PB.calc.hourDays({}, null)]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    let row = json!([1, 2, 3, 4, 5, 1, 0]);
    let day = |date: &str, state: &str, complete: bool, hours: Value, marked: bool| {
        json!({"date": date, "state": state, "complete": complete, "hours": hours, "marked": marked})
    };
    assert_eq!(
        found["days"],
        json!([
            day("2026-12-01", "pending", false, json!([]), false),
            day("2026-12-02", "error", false, json!([]), false),
            day("2026-12-03", "absent", false, json!([]), false),
            day("2026-12-04", "empty", false, json!([]), false),
            day("2026-12-05", "partial", false, json!([row]), true),
            day("2026-12-06", "done", true, json!([row, row]), false),
            day("2026-12-07", "done", true, json!([]), false),
        ])
    );
    assert_eq!(found["plain"], json!([day("2026-12-06", "partial", false, json!([row]), false)]));
    assert_eq!(found["none"], json!([[], []]));
}

/// 取每天的合计记住最近 6 次算完了的(看板的手续费走势和复盘页的近 7、14、30 天来回切换不用重新要);
/// 再多就丢最久没用到的。
#[test]
fn totals_keep_the_last_few_replies() {
    let body = r#"
        const calls = [];
        PB.source = { totals: (end, count) => { calls.push(count); return Promise.resolve({ pending: 0, days: [count] }); } };
        PB.status = { days: [] };
        (async () => {
          const ask = async (count) => (await PB.data.totals('2026-12-03', count)).days[0];
          const seen = {};
          for (let count = 1; count <= 6; count++) await ask(count);
          seen.filled = calls.length;
          seen.kept = [];
          for (let count = 1; count <= 6; count++) seen.kept.push(await ask(count));
          seen.again = calls.length;
          await ask(1);                     // 1 刚用过, 2 成了最久没用的
          await ask(7);                     // 第 7 个: 丢掉 2
          seen.full = calls.length;
          await ask(1);
          seen.stillOne = calls.length;
          await ask(2);
          seen.twoAgain = calls.length;
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["filled"], 6);
    assert_eq!(found["kept"], json!([1, 2, 3, 4, 5, 6]));
    assert_eq!(found["again"], 6);
    assert_eq!(found["full"], 7);
    assert_eq!(found["stillOne"], 7);
    assert_eq!(found["twoAgain"], 8);
}

/// 画图、点柱子筛轮次、换日子的那几行: 跑不了浏览器, 核对写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_the_hourly_volume_card_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    expect(
        "js/rounds.js",
        &[
            // 看几天记在浏览器里
            "PB.store.set('hour-days', mapState.hourDays);",
            // 一天: 用这一天的各轮自己加; 近几天: 问看板, 画到今天(看的日子更早就画到那天)
            "render(calc.hourView([{ date: day.date, state: day.complete ? 'done' : 'partial', complete: day.complete, hours: calc.dayHours(day), marked: true }],",
            "var end = PB.data.trendEnd(day.date, PB.today(), count), dates = PB.dates.list(end, count);",
            "render(calc.hourView(calc.hourDays(reply, [day.date]), reply.hourFields || calc.HOUR_FIELDS, perHour), true, dates);",
            "if (reply.pending) me.timer = setTimeout(function () { if (hourCard === me && card.isConnected && mapState.hourDays === count) me.show(); }, 800);",
            "if (changed && changed.some(function (date) { return hourCard.dates.indexOf(date) >= 0; })) hourCard.show();",
            // 柱子: 高于平均深、低于平均浅, 没收齐的淡; 最热闹的三根写上数; 虚线是平均; 点柱子只看那个小时
            "labels: true, labelMin: 34, labelWidth: 26, guide: view.mean,",
            "cls: (view.mean != null && sum.value >= view.mean ? 'fill-vol' : 'fill-vol-soft') + (sum.partial ? ' bar-partial' : ''),",
            "text: view.top.indexOf(sum.hour) >= 0 ? shortMoney(sum.value) : null,",
            "onClick: function (item) { onPick(item.hour); }",
            // 热力图(ui.hourGrid 画): 深浅按收齐了的格子分 5 档, 没收齐的打斜纹
            "cls: 'l' + (cell ? calc.heatLevel(cell.volume, view.scale) : 0) + (cell && !cell.finished ? ' partial' : ''),",
            "label: '每天每个钟点的成交额, 颜色越深越多', current: current, onCell: onCell,",
            // 轮次表只看某个钟点; 换日子时看全部, 点热力图换过来的只看那个小时
            "return state.hour == null || calc.hourOf(r[D.start], day.utcOffset) === state.hour;",
            "mapState.hour = want && want.date === day.date ? want.hour : null;",
            "mapState.hour = mapState.hour === hour && !only ? null : hour;",
            "mapState.wantHour = { date: date, hour: hour };",
            "PB.setSpan({ end: date });",
        ],
    );
    // 格子图(地址页的每小时盈亏也用它): 点一格; 正在看的那一格标出来; 方向键归格子图(走到边上也是), 页面的"← → 换日期"不再跟着动
    expect(
        "js/ui.js",
        &[
            "(function (at) { node.addEventListener('click', function () { config.onCell(key, at); }); })(hour);",
            "var look = config.cell(row, hour), picked = !!row.marked && config.current === hour;",
            "      if (index < 0 || move == null) return;\n      event.preventDefault();",
        ],
    );
    // 页面的控件用掉了的方向键不换日期; 启动完之前地址栏变了、按了快捷键都先不管(启动时按那时的地址栏画)
    expect(
        "js/app.js",
        &[
            "if (!started || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;",
            "if (!started || window.location.hash === lastHash) return;",
            "    started = true;\n    settleLayers();               // 开着弹窗时刷新的: 弹窗没了, 垫的那条浏览记录也退掉\n    drawBanner();\n    render({});",
        ],
    );
    expect(
        "js/charts.js",
        &[
            "      if (options.guide != null) {",
            "        if (!any || options.guide > max) max = options.guide;",
            "svg.appendChild(s('line', { class: 'guide', x1: left, x2: width - right, y1: guide, y2: guide }));",
            "if (options.labels && item.text && band >= (options.labelMin || 0)) {",
            "Math.floor(plotW / (options.labelWidth || 64))",
        ],
    );
    expect(
        "app.css",
        &[
            ".fill-vol { fill: var(--vol); } .fill-vol-soft { fill: var(--vol-soft); }",
            ".chart .guide { stroke: var(--text-2); stroke-width: 1.5; stroke-dasharray: 4 3; pointer-events: none; }",
            ".hm-cell.l5 { background-color: var(--heat-5); }",
            ".daymap .hour.picked { color: var(--vol); font-weight: 700; }",
        ],
    );
    // 浅色、深色(跟系统、手动)三处都给了紫色和热力图的 5 档
    let css = embedded("app.css");
    for token in ["--vol:", "--vol-soft:", "--heat-1:", "--heat-2:", "--heat-3:", "--heat-4:", "--heat-5:"] {
        assert_eq!(css.matches(token).count(), 3, "{token}");
    }
    let mut colors = BTreeMap::new();
    for line in css.lines().filter(|line| line.contains("--heat-1:")) {
        *colors.entry(line.trim().to_string()).or_insert(0) += 1;
    }
    assert_eq!(colors.len(), 2, "深色的两处要一样, 和浅色的不一样: {colors:?}");
    let text = embedded("js/rounds.js");
    assert!(!text.contains("innerHTML") && !text.contains("insertAdjacentHTML") && !text.contains("outerHTML"));
}

/// 轮次复盘页的平局次数统计: hourView 按格子/钟点/每天/总计精确算出平局轮数, 并在 KPI、轮次地图、逐小时明细和轮次表筛选里可见。
#[test]
fn tie_counts_in_hour_view_and_rounds_page() {
    let body = r#"
        const fields = ['rounds', 'volume', 'fees', 'accounts', 'events', 'up', 'down', 'pre'];
        const cell = (rounds, up, down, volume) => [rounds, volume, 0, rounds, rounds, up, down, 0];
        const hours = (cells) => Array.from({ length: 24 }, (_, hour) => cells[hour] || cell(0, 0, 0, 0));
        const days = [
          { date: '2026-12-01', state: 'done', complete: true, hours: hours({ 0: cell(12, 5, 5, 100), 1: cell(12, 6, 6, 200) }) },
          { date: '2026-12-02', state: 'partial', complete: false, marked: true, hours: hours({ 0: cell(5, 2, 2, 50), 2: cell(3, 0, 0, 30) }) }
        ];
        const view = PB.calc.hourView(days, fields, 12);
        output({
          totalTie: view.tie,
          dayTies: view.days.map((d) => [d.date, d.tie]),
          hourTies: [0, 1, 2, 3].map((h) => view.hours[h].tie),
          cellTies: [view.days[0].cells[0].tie, view.days[0].cells[1].tie, view.days[1].cells[0].tie, view.days[1].cells[2].tie]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["totalTie"], 6);
    assert_eq!(found["dayTies"], json!([["2026-12-01", 2], ["2026-12-02", 4]]));
    assert_eq!(found["hourTies"], json!([3, 0, 3, 0]));
    assert_eq!(found["cellTies"], json!([2, 0, 1, 3]));

    let rounds = embedded("js/rounds.js");
    for needle in [
        "ui.kpi('Up : Down · 平局'",
        "jump tie-jump",
        "hasTie ? '涨 · 跌 · 平' : '涨 · 跌'",
        "{ cls: 'bg-neutral', label: '平局 ' + fmt.int(stats.tie) }",
        "{ key: 'tie', title: '平局', sort: true",
        "if (state.result === 'tie') rows = rows.filter(function (r) { return r[D.win] === 2; });",
        "seg.classList.add('result-seg');",
    ] {
        assert!(rounds.contains(needle), "rounds.js 缺少平局展示/筛选逻辑: {needle}");
    }
    let css = embedded("app.css");
    assert_eq!(css.matches("--tie-text:").count(), 3, "--tie-text 需要在浅色与两处深色主题下都定义");
}

