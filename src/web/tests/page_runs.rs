//! 轮次地图上的"连续": 哪些轮次连成一段、最长连涨/连跌几轮、地图上标出哪几段。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。地图怎么画在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::json;

use super::page::{embedded, page, run_node};

/// 造一天的数据: wins 是从第一格起每一格的结果(0 = Up, 1 = Down, 2 = 平局, null = 这一格没有结果: 没开出来、还没结算或没拉到)。
const DAY: &str = r#"
    PB.D = { start: 0, win: 1 };
    const FIRST = 1764691200, STEP = 300;
    const dayOf = (wins) => ({
      interval: STEP, first: FIRST, slots: wins.length,
      rounds: wins.map((win, index) => win === null ? null : [FIRST + index * STEP, win]).filter(Boolean)
    });
    const brief = (run) => [run.win, (run.from - FIRST) / STEP, (run.to - FIRST) / STEP, run.length];
"#;

/// 连成一段的: 时间上紧挨着、结果相同。平局、中间缺一格都把它断开; 最长的连涨、连跌分开算; 每一格都查得到所在的那一段。
#[test]
fn rounds_in_a_row() {
    let body = format!(
        r#"{DAY}
        const runs = PB.calc.runs(dayOf([0, 0, 1, 1, 1, 2, 1, 1, null, 1, 0, 0, 0, 0, null, null, 0]));
        output({{
          list: runs.list.map(brief),
          longest: runs.longest,
          of: [0, 1, 4, 5, 9, 13, 16].map((index) => {{ const run = runs.of.get(FIRST + index * STEP); return run ? brief(run) : null; }}),
          empty: PB.calc.runs(dayOf([])),
          ties: PB.calc.runs(dayOf([2, 2, null])).longest,
          single: PB.calc.runs(dayOf([1])).longest
        }});
    "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["list"],
        json!([[0, 0, 1, 2], [1, 2, 4, 3], [1, 6, 7, 2], [1, 9, 9, 1], [0, 10, 13, 4], [0, 16, 16, 1]]),
        "平局(第 5 格)、没有结果的(第 8、14、15 格)都把连续断开"
    );
    assert_eq!(found["longest"], json!({"up": 4, "down": 3}));
    assert_eq!(found["of"], json!([[0, 0, 1, 2], [0, 0, 1, 2], [1, 2, 4, 3], null, [1, 9, 9, 1], [0, 10, 13, 4], [0, 16, 16, 1]]));
    assert_eq!(found["empty"]["list"], json!([]));
    assert_eq!(found["empty"]["longest"], json!({"up": 0, "down": 0}));
    assert_eq!(found["ties"], json!({"up": 0, "down": 0}));
    assert_eq!(found["single"], json!({"up": 0, "down": 1}));
}

/// 地图上标出哪几段: "最长"是最长的连涨和最长的连跌(一样长的都标, 只有 1 轮的不算); "≥N"是连续 N 轮以上的; "不标"一段都没有。
#[test]
fn runs_to_mark_on_the_map() {
    let body = format!(
        r#"{DAY}
        //                     0  1  2  3  4  5  6  7  8  9 10 11 12 13 14 15 16 17 18
        const runs = PB.calc.runs(dayOf([1, 1, 1, 0, 0, 1, 0, 0, 1, 1, 1, 0, 1, 1, 0, 0, 0, 1, 0]));
        const pick = (mode) => PB.calc.markedRuns(runs, mode).map(brief);
        output({{
          longest: pick('longest'), three: pick('3'), number: pick(3), four: pick('4'), two: pick(2),
          none: pick('none'), one: pick('1'), junk: pick('abc'), nothing: pick(undefined),
          alone: PB.calc.markedRuns(PB.calc.runs(dayOf([0, 1, 0, 1])), 'longest'),
          upOnly: PB.calc.markedRuns(PB.calc.runs(dayOf([0, 0, 1, 0, 0, 0])), 'longest').map(brief)
        }});
    "#
    );
    let Some(found) = run_node(&page(&body), &json!({})) else {
        return;
    };
    assert_eq!(found["longest"], json!([[1, 0, 2, 3], [1, 8, 10, 3], [0, 14, 16, 3]]), "并列最长的连跌两段都标");
    assert_eq!(found["three"], json!([[1, 0, 2, 3], [1, 8, 10, 3], [0, 14, 16, 3]]));
    assert_eq!(found["number"], found["three"], "页面上存的是字符串, 数也一样");
    assert_eq!(found["four"], json!([]));
    assert_eq!(found["two"], json!([[1, 0, 2, 3], [0, 3, 4, 2], [0, 6, 7, 2], [1, 8, 10, 3], [1, 12, 13, 2], [0, 14, 16, 3]]));
    for mode in ["none", "one", "junk", "nothing"] {
        assert_eq!(found[mode], json!([]), "{mode}");
    }
    assert_eq!(found["alone"], json!([]), "涨跌交替: 没有连续的, 什么都不标");
    assert_eq!(found["upOnly"], json!([[0, 3, 5, 3]]), "连跌只有 1 轮: 只标连涨");
}

/// 地图那几行直接改页面元素, 在这里核对写法: 标出的格子加 on、段首写上几轮、地图加 focus(段太碎时不写几轮、不加 focus, 加 quiet);
/// 选择记住; 每小时一行右边是涨跌数。
#[test]
fn page_glue_for_runs_is_in_place() {
    let rounds = embedded("js/rounds.js");
    for line in [
        "var chosen = calc.markedRuns(runs, mode), on = new Set(), quiet = calc.quietRuns(runs, mode, chosen);",
        "map.classList.toggle('focus', chosen.length > 0 && !quiet);",
        "map.classList.toggle('quiet', quiet);",
        "cells.forEach(function (cell, start) { cell.classList.toggle('on', on.has(start)); });",
        "if (first && !quiet) first.appendChild(h('span', { class: 'run-len', 'aria-hidden': 'true' }, String(run.length)));",
        "PB.store.set('round-runs', value);",
        "var stats = dayStats(day), runs = calc.runs(day);",
    ] {
        assert!(rounds.contains(line), "rounds.js 里没有这一句: {line}");
    }
    assert!(!rounds.contains("innerHTML") && !rounds.contains("insertAdjacentHTML") && !rounds.contains("outerHTML"));
    let css = embedded("app.css");
    for line in [
        ".daymap.focus .cell.up:not(.on) { background: color-mix(in srgb, var(--up) 32%, var(--surface)); }",
        ".daymap.focus .cell.down:not(.on) { background: color-mix(in srgb, var(--down) 32%, var(--surface)); }",
        ".daymap .hour { grid-column: 1;",
        ".daymap .sum { grid-column: -2;",
    ] {
        assert!(css.contains(line), "app.css 里没有这一句: {line}");
    }
}
