//! 地址的交易类型: 从逐轮记录算出判断用的数, 再按顺序看它像哪一类(做市商、尾盘扫货、挂单押方向、套利、对冲、
//! 短线倒手、程序化押方向、大户、散户), 像到什么程度, 离门槛近的换一边会是哪一类。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。卡片怎么画在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use crate::web::{record_fields, row_fields, ROUND_FIELDS};

/// 造一个地址的逐轮记录和合计。一天 288 轮(UTC, 5 分钟一轮); `trade(slot, record)` 往一轮的记录里填数(百万分之一)。
const TRADER: &str = r#"
    PB.meta = { timezone: 'UTC' };
    const index = (names) => { const map = {}; names.forEach((name, i) => { map[name] = i; }); return map; };
    PB.R = index(input.rowFields); PB.F = index(input.recordFields); PB.D = index(input.roundFields);
    const M = 1e6, STEP = 300, FIRST = 1796083200;
    // 一天: 第 day 天(从 0 起), 有结算的是 slots 里的这些格
    const dayOf = (day, slots) => {
      const first = FIRST + day * 86400;
      const rounds = slots.map((slot) => input.roundFields.map((name) => name === 'start' ? first + slot * STEP : name === 'win' ? slot % 2 : 0));
      const roundIndex = new Map(rounds.map((round) => [round[PB.D.start], round]));
      return { date: '2026-12-0' + (day + 1), first, interval: STEP, settled: rounds.length, utcOffset: 0, rounds, roundIndex };
    };
    const ALL = Array.from({ length: 288 }, (_, slot) => slot);
    // 一个地址: 在 days 里的每一天、slots 里的每一格都有成交, 每一轮的记录由 trade(slot, put) 填
    const trader = (days, slots, trade) => {
      const items = [], records = [];
      days.forEach((day) => {
        slots.forEach((slot) => {
          const values = {};
          trade(slot, values);
          const record = input.recordFields.map((name) => name === 'start' ? day.first + slot * STEP : (values[name] || 0));
          records.push(record);
          items.push(PB.calc.join(record, day));
        });
      });
      const row = input.rowFields.map((name) => {
        if (name === 'address') return '0x' + 'a1'.repeat(20);
        if (name === 'rounds') return records.length;
        if (!(name in PB.F) || name === 'start') return 0;
        return records.reduce((sum, record) => sum + record[PB.F[name]], 0);
      });
      return { items, row, days };
    };
    // 吃单买一边: amount 金额, price 均价, phase 买在第几段(0 = 开盘前, 1 ~ 5)
    const buy = (values, side, amount, price, phase) => {
      values['buy_' + side] = (values['buy_' + side] || 0) + amount * M;
      values['buy_shares_' + side] = (values['buy_shares_' + side] || 0) + Math.round(amount / price * M);
      const key = phase === 0 ? 'buy_pre' : 'buy_p' + phase;
      values[key] = (values[key] || 0) + amount * M;
      values.fills = (values.fills || 0) + 1;
    };
    const judge = (who) => {
      const m = PB.calc.styleMetrics(who.items, who.row, who.days);
      return { m, verdict: PB.calc.style(m) };
    };
    const brief = (who) => {
      const { verdict } = judge(who);
      return [verdict.kind, verdict.level, verdict.also.map((item) => item.kind + ':' + item.checks.join('+')), verdict.tags];
    };
"#;

fn inputs() -> Value {
    json!({"rowFields": row_fields(), "recordFields": record_fields(), "roundFields": ROUND_FIELDS})
}

/// 每一类各造一个典型的地址: 都认得出来, 轮数够、离门槛远的是"很像", 不到 30 轮的最多"比较像", 不到 10 轮的"仅供参考"。
#[test]
fn each_kind_of_trader() {
    let body = format!(
        r#"{TRADER}
        const day = dayOf(0, ALL);
        const maker = trader([day], ALL.filter((slot) => slot % 8), (slot, v) => {{
          buy(v, 'a', 60, 0.5, 2); buy(v, 'b', 55, 0.5, 4);
          v.maker_volume = 109.25 * M;
        }});
        const sniper = trader([day], ALL.slice(100, 140), (slot, v) => buy(v, slot % 3 ? 'a' : 'b', 40, 0.92, 5));
        const limit = trader([day], ALL.slice(10, 50), (slot, v) => {{ buy(v, 'b', 20, 0.45, 1); v.maker_volume = 20 * M; }});
        const arb = trader([day], ALL.slice(60, 100), (slot, v) => {{ buy(v, 'a', 45, 0.45, 1); buy(v, 'b', 48, 0.48, 3); }});
        const hedge = trader([day], ALL.slice(60, 100), (slot, v) => {{ buy(v, 'a', 55, 0.55, 1); buy(v, 'b', 50, 0.5, 4); }});
        const flip = trader([day], ALL.slice(150, 190), (slot, v) => {{
          buy(v, 'a', 20, 0.5, 2);
          if (slot % 4) {{ v.sell_a = 16 * M; v.sell_shares_a = 30 * M; v.fills++; }}
        }});
        const bot = trader([day], ALL.filter((slot) => slot % 3), (slot, v) => buy(v, slot % 2 ? 'a' : 'b', 5, 0.625, 1 + slot % 3));
        const whale = trader([day], ALL.slice(200, 220), (slot, v) => buy(v, 'b', 500, 0.5, 2));
        const retail = trader([day], ALL.slice(20, 32), (slot, v) => buy(v, 'a', 5, 0.5, 2));
        const few = trader([day], [3, 9, 40], (slot, v) => buy(v, 'b', 2, 0.6, 3));
        output({{
          kinds: [maker, sniper, limit, arb, hedge, flip, bot, whale, retail, few].map(brief),
          maker: judge(maker).m,
          pair: [arb, hedge].map((who) => judge(who).m.pair)
        }});
    "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found["kinds"],
        json!([
            ["maker", "strong", [], ["allDay"]],
            ["sniper", "strong", [], []],
            ["limit", "strong", [], []],
            ["arb", "strong", [], []],
            ["hedge", "strong", [], []],
            ["flip", "strong", [], []],
            ["bot", "strong", [], []],
            ["whale", "fair", [], []],
            ["retail", "fair", [], []],
            ["retail", "weak", [], []]
        ]),
        "依次是: 做市商(参与一大半的轮次, 标上全天在线)、尾盘扫货、挂单押方向、套利、对冲、短线倒手、程序化押方向、大户(20 轮)、散户(12 轮)、只有 3 轮的"
    );
    let m = &found["maker"];
    assert_eq!(
        [&m["rounds"], &m["settled"], &m["days"], &m["hours"], &m["openHours"], &m["both"], &m["pair"], &m["pairs"], &m["sold"]],
        [&json!(252), &json!(288), &json!(1), &json!(24), &json!(24), &json!(1), &json!(1), &json!(252), &json!(0)]
    );
    let close = |key: &str, want: f64| assert!((m[key].as_f64().unwrap() - want).abs() < 1e-9, "{key}: {}", m[key]);
    close("part", 252.0 / 288.0);
    close("allDay", 1.0);
    close("maker", 0.95);
    close("stake", 115e6);
    close("late", 55.0 / 115.0);
    assert_eq!(m["early"], json!(0));
    assert_eq!(m["resell"], json!(0));
    let pair = |at: usize| found["pair"][at].as_f64().unwrap();
    assert!((pair(0) - 0.93).abs() < 1e-6 && (pair(1) - 1.05).abs() < 1e-6, "两边均价合计是两边各自的均价相加: {}", found["pair"]);
}

/// 离门槛很近的: 换到另一边会是哪一类就列出来, 这时最多算"比较像"。
/// 挂单 57%(门槛 60%)、两边都买、两边均价合计 0.99(门槛 0.97): 算对冲, 也可能是做市商或套利。
#[test]
fn near_an_edge_names_the_other_kinds() {
    let body = format!(
        r#"{TRADER}
        const day = dayOf(0, ALL);
        const near = trader([day], ALL.slice(0, 60), (slot, v) => {{
          buy(v, 'a', 50, 0.5, 1); buy(v, 'b', 49, 0.49, 2); v.maker_volume = Math.round(0.57 * 99 * M);
        }});
        // 每轮买入 180 USDT(门槛 200): 算散户, 也可能是大户
        const almost = trader([day], ALL.slice(0, 40), (slot, v) => buy(v, 'a', 180, 0.5, 2));
        // 尾盘 64%(门槛 60%)、均价 0.83(门槛 0.80): 算尾盘扫货, 两个都离门槛近, 哪个换到另一边都是散户
        const late = trader([day], ALL.slice(0, 50), (slot, v) => {{ buy(v, 'a', 16, 0.83, 5); buy(v, 'a', 9, 0.83, 3); }});
        output([near, almost, late].map(brief));
    "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found,
        json!([
            ["hedge", "fair", ["maker:maker", "arb:pair"], []],
            ["retail", "fair", ["whale:big"], []],
            ["sniper", "fair", ["retail:late+high"], []]
        ])
    );
}

/// 程序化押方向要看得出"一直在": 至少 30 轮, 参与一半以上的轮次, 或者 80% 以上的小时有成交 —— 而且看的时段要有 12 个小时以上。
/// 参与率、有成交的小时只算它有成交的那几天。
#[test]
fn being_always_there_needs_enough_rounds_and_hours() {
    let body = format!(
        r#"{TRADER}
        const one = (slot, v) => buy(v, 'a', 3, 0.6, 2);
        // 看 3 天, 只有最后一天来了, 那天 192 轮: 按那一天算参与率(67%), 不是三天平均(22%)
        const days = [dayOf(0, ALL), dayOf(1, ALL), dayOf(2, ALL)];
        const lateComer = trader([days[2]], ALL.filter((slot) => slot % 3), one);
        lateComer.days = days;
        // 一天只结算了 8 个小时(96 轮), 每个小时都有它, 共 40 轮(42%): 时段太短, 不算全天在线
        const short = dayOf(0, ALL.slice(0, 96));
        const narrow = trader([short], ALL.slice(0, 96).filter((slot) => slot % 12 < 5), one);
        // 一整天, 22 个小时里每个小时 2 轮(只参与 15%): 80% 以上的小时有成交, 算程序在跑
        const wide = trader([dayOf(0, ALL)], ALL.filter((slot) => slot < 264 && slot % 12 < 2), one);
        // 一天只结算了 40 轮, 它参与了 25 轮(62%): 不到 30 轮, 看不出是不是一直在
        const brief25 = trader([dayOf(0, ALL.slice(0, 40))], ALL.slice(0, 25), one);
        const m = judge(lateComer).m;
        output({{ kinds: [lateComer, narrow, wide, brief25].map(brief), m: [m.days, m.settled, m.part, m.openHours] }});
    "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found["kinds"],
        json!([
            ["bot", "strong", [], []],
            ["retail", "strong", [], []],
            ["bot", "strong", [], []],
            ["retail", "fair", [], []]
        ])
    );
    assert_eq!(found["m"], json!([1, 288, 192.0 / 288.0, 24]));
}

/// 没有买入、只卖(拆分后两边卖)的地址: 没有均价、尾盘占比, 卖出 ÷ 买入是无穷大, 照样判断得出来;
/// 买入多在开盘前的标"开盘前下单", 每轮买入 200 以上又不是大户的标"大资金"。
#[test]
fn odd_traders_and_tags() {
    let body = format!(
        r#"{TRADER}
        const day = dayOf(0, ALL);
        const seller = trader([day], ALL.slice(0, 40), (slot, v) => {{
          v.sell_a = 10 * M; v.sell_shares_a = 20 * M; v.sell_b = 9 * M; v.sell_shares_b = 20 * M; v.maker_volume = 19 * M; v.fills = 2;
        }});
        const early = trader([day], ALL.slice(0, 40), (slot, v) => {{ buy(v, 'a', 300, 0.5, 0); buy(v, 'b', 280, 0.5, 0); v.maker_volume = 580 * M; }});
        const m = judge(seller).m;
        output({{ kinds: [seller, early].map(brief), seller: [m.avg, m.late, m.early, m.resell === Infinity, m.stake, m.pairs, m.pair] }});
    "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(found["kinds"], json!([["maker", "strong", [], []], ["maker", "strong", [], ["big", "early"]]]));
    assert_eq!(found["seller"], json!([null, null, null, true, 0, 0, null]));
}

/// 门槛: 正好等于门槛的算够, 差一点的不够; 几类重叠时按先后(做市商 → 尾盘扫货 → 挂单押方向 → 套利 / 对冲 → 短线倒手 → 程序化押方向 → 大户);
/// "接近门槛"的范围; 轮数决定像到什么程度; 开盘前买入过半的标"开盘前下单"。直接拿造好的数判断, 不经过逐轮记录。
#[test]
fn edges_and_order_of_the_rules() {
    let body = r#"
        PB.meta = { timezone: 'UTC' };
        const base = { rounds: 100, days: 1, settled: 288, part: 0.1, hours: 5, openHours: 24, allDay: 0.2, maker: 0, both: 0, late: 0,
          avg: 0.5, pair: null, pairs: 0, sold: 0, resell: 0, early: 0, stake: 10e6 };
        const style = (patch) => PB.calc.style(Object.assign({}, base, patch));
        const kind = (patch) => style(patch).kind;
        output({
          maker: [kind({ maker: 0.6, both: 0.4 }), kind({ maker: 0.5999, both: 0.4 }), kind({ maker: 0.6, both: 0.3999 })],
          late: [kind({ late: 0.6, avg: 0.8 }), kind({ late: 0.5999, avg: 0.8 }), kind({ late: 0.6, avg: 0.7999 })],
          pair: [kind({ both: 0.5, pair: 0.9699, pairs: 3 }), kind({ both: 0.5, pair: 0.97, pairs: 3 }), kind({ both: 0.5 })],
          flip: [kind({ sold: 0.5, resell: 0.5 }), kind({ sold: 0.4999, resell: 0.5 }), kind({ sold: 0.5, resell: 0.4999 }), kind({ sold: 0.6, resell: Infinity })],
          bot: [kind({ part: 0.5 }), kind({ part: 0.4999 }), kind({ allDay: 0.8 }), kind({ allDay: 0.7999 }),
            kind({ part: 0.9, rounds: 29 }), kind({ part: 0.9, rounds: 30 }), kind({ allDay: 0.9, openHours: 11 }), kind({ allDay: 0.9, openHours: 12 })],
          big: [kind({ stake: 200e6 }), kind({ stake: 199.99e6 })],
          order: [kind({ maker: 0.9, both: 0.9, late: 0.9, avg: 0.9 }), kind({ maker: 0.9, late: 0.9, avg: 0.9 }), kind({ both: 0.5, sold: 0.9, resell: 0.9 }),
            kind({ sold: 0.9, resell: 0.9, part: 0.9 }), kind({ part: 0.9, stake: 500e6 }), kind({ maker: 0.9, sold: 0.9, resell: 0.9 })],
          near: [style({ maker: 0.515, both: 0.5 }).also, style({ maker: 0.525, both: 0.5 }).also, style({ stake: 160e6 }).also, style({ stake: 161e6 }).also,
            style({ both: 0.5, pair: 0.9401, pairs: 2 }).also, style({ both: 0.5, pair: 0.9399, pairs: 2 }).also, style({ avg: 0.751, late: 0.9 }).also,
            style({ avg: 0.74, late: 0.9 }).also],
          levels: [9, 10, 29, 30].map((rounds) => style({ rounds }).level),
          same: [style({ maker: 0.9, both: 0.9, stake: 190e6 }).also, style({ maker: 0.9, both: 0.9, stake: 190e6 }).level],
          tags: [style({ early: 0.5 }).tags, style({ early: 0.4999 }).tags, style({ early: null }).tags]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["maker"], json!(["maker", "hedge", "limit"]));
    assert_eq!(found["late"], json!(["sniper", "retail", "retail"]));
    assert_eq!(found["pair"], json!(["arb", "hedge", "hedge"]), "两边均价合计不到 0.97 才算套利; 没有两边都买的轮次算对冲");
    assert_eq!(found["flip"], json!(["flip", "retail", "retail", "flip"]));
    assert_eq!(found["bot"], json!(["bot", "retail", "bot", "retail", "retail", "bot", "retail", "bot"]));
    assert_eq!(found["big"], json!(["whale", "retail"]));
    assert_eq!(found["order"], json!(["maker", "sniper", "hedge", "flip", "bot", "limit"]));
    assert_eq!(
        found["near"],
        json!([
            [],
            [{"kind": "maker", "checks": ["maker"]}],
            [],
            [{"kind": "whale", "checks": ["big"]}],
            [{"kind": "hedge", "checks": ["pair"]}],
            [],
            [{"kind": "sniper", "checks": ["high"]}],
            []
        ]),
        "挂单占比离 60% 不到 8 个百分点、每轮买入离 200 不到两成(正好两成不算)、均价离 0.80 不到 0.05 算接近, 两边均价合计离 0.97 要不到 0.03; 列出来的是差这一条就会变成的那一类"
    );
    assert_eq!(found["levels"], json!(["weak", "fair", "fair", "strong"]));
    assert_eq!(found["same"], json!([[], "strong"]), "离门槛近、但换过去还是同一类的, 不算");
    assert_eq!(found["tags"], json!([["early"], [], []]));
}

/// 地址页上的写法: 有逐轮明细才判断, 卡片放在总盈亏下面; 九类的名字; 依据表里的几行; 不用 innerHTML。
#[test]
fn page_glue_for_trader_kinds_is_in_place() {
    let script = embedded("js/address.js");
    for line in [
        "      if (prof) box.appendChild(drawStyle(address, row, rounds, range));",
        "    var m = calc.styleMetrics(rounds, row, range.days), verdict = calc.style(m), kind = KINDS[verdict.kind];",
        "    maker: { name: '做市商',",
        "    sniper: { name: '尾盘扫货',",
        "    limit: { name: '挂单押方向',",
        "    arb: { name: '套利',",
        "    hedge: { name: '对冲',",
        "    flip: { name: '短线倒手',",
        "    bot: { name: '程序化押方向',",
        "    whale: { name: '大户',",
        "    retail: { name: '散户',",
    ] {
        assert!(script.contains(line), "js/address.js 里没有这一句: {line}");
    }
    assert!(!script.contains("innerHTML"), "地址页不用 innerHTML");
    let style = embedded("app.css");
    for line in [".style-checks tr.decide td:first-child {", ".style-name {"] {
        assert!(style.contains(line), "app.css 里没有这一句: {line}");
    }
}
