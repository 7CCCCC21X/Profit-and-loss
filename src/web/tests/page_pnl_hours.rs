//! 地址页的"每小时盈亏": 一个地址的逐轮按开始时刻是几点(看板的时区)加到 24 个钟点里, 看近几天时再按日期 × 钟点分格;
//! 格子图的深浅怎么分级; 哪些钟点还没结算完。用 node 跑页面的数据层; 机器上没有 node 时跳过。
//! 卡片、柱子、筛选怎么画在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 北京时间 12 月 2 日、3 日的几轮(每一轮: 日期, 开始是几点几分, 盈亏, 买入, 成交额; 金额是 USDT)。
const ROUNDS: &str = r#"
    PB.meta = { timezone: 'Asia/Shanghai' };
    const M = 1e6, OFFSET = 8 * 3600;
    const MIDNIGHT = { '2026-12-02': 1796140800, '2026-12-03': 1796227200, '2026-12-04': 1796313600 };   // 北京时间零点
    const round = (date, hour, minute, pnl, buy, volume) =>
      ({ date, start: MIDNIGHT[date] + hour * 3600 + minute * 60, offset: OFFSET, pnl: pnl * M, buy: buy * M, volume: volume * M });
    const ROUNDS = [
      round('2026-12-02', 3, 0, -1, 2, 2),
      round('2026-12-02', 14, 20, 7, 10, 12),
      round('2026-12-03', 0, 0, 5, 10, 10),
      round('2026-12-03', 0, 5, -2, 4, 6),
      round('2026-12-03', 0, 10, 0, 1, 1),
      round('2026-12-03', 14, 0, 30, 50, 80),
      round('2026-12-03', 14, 55, -10, 20, 20),
      round('2026-12-03', 23, 55, -40, 60, 60)
    ];
    const usd = (value) => value / M;
    const brief = (sum) => sum && [sum.hour, usd(sum.pnl), sum.rounds, sum.wins, sum.losses, usd(sum.buy), usd(sum.volume), sum.partial];
"#;

/// 按钟点合计: 盈亏、轮数、赚了 / 亏了的轮数(不赚不亏的不算进哪一边)、买入额、成交额、有成交的天数;
/// 赚得最多 / 亏得最多的钟点, 有成交 / 赚 / 亏的钟点数; 每天一行、一格一个钟点; 格子里盈亏绝对值最大的。
/// 那个钟点还没结算完的格子和钟点标出来。一轮都没有时什么都是空的。
#[test]
fn hourly_pnl_adds_up_by_clock_hour() {
    let body = format!(
        "{ROUNDS}{}",
        r#"
        const done = (date, hour) => !(date === '2026-12-03' && hour === 23);
        const view = PB.calc.addressHours(ROUNDS, ['2026-12-02', '2026-12-03'], done);
        const empty = PB.calc.addressHours([], ['2026-12-03']);
        // 不在给的日期里的一轮(不该有, 有了也单独成一行, 按日期排好)
        const stray = PB.calc.addressHours([round('2026-12-04', 1, 0, 3, 3, 3)].concat(ROUNDS), ['2026-12-02', '2026-12-03']);
        // 一样多的两个钟点: 早的算"最多"
        const tie = PB.calc.addressHours([round('2026-12-03', 5, 0, 8, 1, 1), round('2026-12-03', 2, 0, 8, 1, 1)], ['2026-12-03']);
        output({
          hours: [0, 3, 14, 23].map((hour) => brief(view.hours[hour]).concat([view.hours[hour].days])),
          quiet: view.hours.filter((sum) => !sum.rounds).length,
          facts: [view.active, view.up, view.down, view.best.hour, view.worst.hour, usd(view.peak)],
          days: view.days.map((row) => [row.date, usd(row.pnl), row.rounds, row.cells.filter(Boolean).map((cell) => cell.hour)]),
          cells: [brief(view.days[0].cells[14]), brief(view.days[1].cells[23]), view.days[1].cells[5]],
          empty: [empty.active, empty.best, empty.worst, empty.peak, empty.days.map((row) => [row.date, row.rounds, row.cells.length])],
          stray: stray.days.map((row) => row.date),
          tie: [tie.best.hour, tie.worst, tie.up]
        });
        "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    // 0 点: +5、-2、0 三轮; 3 点: 12-02 的一轮; 14 点: 两天都有(12-02 的 +7, 12-03 的 +30、-10); 23 点: 还没结算完
    assert_eq!(found["hours"], json!([
        [0, 3, 3, 1, 1, 15, 17, false, 1],
        [3, -1, 1, 0, 1, 2, 2, false, 1],
        [14, 27, 3, 2, 1, 80, 112, false, 2],
        [23, -40, 1, 0, 1, 60, 60, true, 1]
    ]));
    assert_eq!(found["quiet"], json!(20));
    assert_eq!(found["facts"], json!([4, 2, 2, 14, 23, 40]));
    assert_eq!(found["days"], json!([["2026-12-02", 6, 2, [3, 14]], ["2026-12-03", -17, 6, [0, 14, 23]]]));
    assert_eq!(found["cells"], json!([[14, 7, 1, 1, 0, 10, 12, false], [23, -40, 1, 0, 1, 60, 60, true], null]));
    assert_eq!(found["empty"], json!([0, null, null, 0, [["2026-12-03", 0, 24]]]));
    assert_eq!(found["stray"], json!(["2026-12-02", "2026-12-03", "2026-12-04"]));
    assert_eq!(found["tie"], json!([2, null, 2]));
}

/// 夏令时结束那天(纽约 11 月 1 日): 两次 1:30 都算 1 点(和看板一样按 PB.offsetAt 逐个时刻改正), 3 点(冬令时)单独一个钟点。
#[test]
fn hourly_pnl_on_the_day_summer_time_ends() {
    let body = r#"
        PB.meta = { timezone: 'America/New_York' };
        const midnight = 1793505600, offset = -4 * 3600;     // 2026-11-01 00:00, 纽约(那天零点还是夏令时)
        const at = (seconds, pnl) => ({ date: '2026-11-01', start: midnight + seconds, offset, pnl: pnl * 1e6, buy: 0, volume: 0 });
        const view = PB.calc.addressHours([at(5400, 1), at(9000, 2), at(4 * 3600, 4)], ['2026-11-01']);
        output(view.hours.filter((sum) => sum.rounds).map((sum) => [sum.hour, sum.rounds, sum.pnl / 1e6]));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found, json!([[1, 2, 3], [3, 1, 4]]));
}

/// 格子的深浅: 按占最大那一格的比例开平方分 4 级, 1/16、1/4、9/16 正好在边上的算浅的那一级; 赚 g、亏 n, 不赚不亏 z, 没成交的空着。
#[test]
fn heat_levels_split_by_square_root() {
    let body = r#"
        const level = (value, peak) => PB.calc.pnlLevel(value == null ? null : value * 1e6, peak * 1e6);
        output([
          level(null, 1600), level(0, 1600), level(5, 0),
          level(1, 1600), level(100, 1600), level(100.01, 1600), level(400, 1600), level(400.01, 1600),
          level(900, 1600), level(900.01, 1600), level(1600, 1600), level(5000, 1600),
          level(-100, 1600), level(-100.01, 1600), level(-1600, 1600)
        ]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found, json!(["", "z", "z", "g1", "g1", "g2", "g2", "g3", "g3", "g4", "g4", "g4", "n1", "n2", "n4"]));
}

/// 哪些钟点结算完了: 结算完了的日子都算; 没结算完的那天, 一个钟点里结算了的 + 没开出来的轮数够一个小时的才算(5 分钟一轮是 12 轮);
/// 不认识的日子算结算完了; 一轮多长不知道时按 12 轮一小时。
#[test]
fn hours_still_settling() {
    let body = r#"
        PB.meta = { timezone: 'UTC' };
        PB.D = { start: 0 };
        const first = 1796256000;          // 2026-12-03 00:00 UTC
        const slots = (hour, count) => Array.from({ length: count }, (_, i) => first + hour * 3600 + i * 300);
        const done = { date: '2026-12-02', complete: true, utcOffset: 0, rounds: [], missing: [] };
        const open = {
          date: '2026-12-03', complete: false, utcOffset: 0,
          rounds: slots(0, 12).concat(slots(1, 11), slots(2, 5)).map((start) => [start]),
          missing: [first + 3600 + 11 * 300]
        };
        const check = PB.calc.doneHours([done, open], 300), fallback = PB.calc.doneHours([open], 0);
        output({
          done: [0, 1, 2, 3, 23].map((hour) => check('2026-12-02', hour)),
          open: [0, 1, 2, 3, 23].map((hour) => check('2026-12-03', hour)),
          other: check('2026-12-01', 5),
          fallback: [fallback('2026-12-03', 0), fallback('2026-12-03', 2)]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["done"], json!([true, true, true, true, true]));
    assert_eq!(found["open"], json!([true, true, false, false, false]), "0 点 12 轮; 1 点 11 轮 + 1 轮没开出来; 2 点只有 5 轮");
    assert_eq!(found["other"], json!(true));
    assert_eq!(found["fallback"], json!([true, false]));
}

/// 卡片、柱子、格子图、只看某个钟点: 跑不了浏览器, 核对写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_hourly_pnl_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/address.js",
        &[
            "    var done = calc.doneHours(range.days, PB.meta.interval), view = calc.addressHours(rounds, range.dates, done);",
            "      var hourly = drawHourly(range, rounds, pickHour, pickCell);",
            "      box.appendChild(targets.hourly = hourly.card);",
            "      if (!inHour(item)) return false;",
            "    return calc.hourOf(item.start, item.offset) === state.hour;",
            "      if (state.dates !== range.dates.join(',')) Object.assign(state, { dates: range.dates.join(','), hour: null, hourDate: null, hourDay: null, hourScope: 'all', page: 1 });",
            "          cls: cell ? calc.pnlLevel(cell.pnl, view.peak) + (cell.partial ? ' partial' : '') : 'l0',",
            "    var card = ui.card('每小时盈亏', sub, body);",
        ],
    );
    expect("js/ui.js", &["  ui.hourGrid = function (config) {", "      event.preventDefault();      // 方向键归这张图: 走到边上就停在那儿, 不会变成\"换日期\"、也不滚页面"]);
    expect("js/rounds.js", &["    return ui.hourGrid({", "  var hourSpan = ui.hourSpan;"]);
    let style = embedded("app.css");
    for line in [
        ".hm-cell.g1 { background-color: var(--gain-1); }",
        ".hm-cell.n4 { background-color: var(--loss-4); }",
        ".hm-cell.n1::after, .hm-cell.n2::after, .hm-cell.n3::after, .hm-cell.n4::after {",
        "  --gain-1: var(--red-1); --gain-2: var(--red-2); --gain-3: var(--red-3); --gain-4: var(--red-4);",
    ] {
        assert!(style.contains(line), "app.css 里没有这一句: {line}");
    }
}
