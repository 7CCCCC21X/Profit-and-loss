//! 地址的交易类型: 从排行榜那一行(合计 + 看板数好的几项, 见 board_style)算出判断用的数, 再按顺序看它像哪一类(盘前预挂、做市商、
//! 尾盘扫货、挂单押方向、套利、对冲、短线倒手、程序化押方向、大户、散户), 像到什么程度, 离门槛近的换一边会是哪一类。
//! 用 node 跑页面的数据层; 机器上没有 node 时跳过。卡片、排行榜那一列怎么画在最后核对写法(界面另用无头浏览器实际走过)。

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
    // 一个地址: 在 days 里的每一天、slots 里的每一格都有成交, 每一轮的记录由 trade(slot, put) 填。
    // 排行榜那一行: 各项合计, 判断类型用的几列照看板的算法(服务端 add_style)数; 它来了的那几天, 当天的榜单里有它
    const ADDRESS = '0x' + 'a1'.repeat(20);
    const trader = (days, slots, trade) => {
      const records = [];
      days.forEach((day) => {
        slots.forEach((slot) => {
          const values = {};
          trade(slot, values);
          records.push(input.recordFields.map((name) => name === 'start' ? day.first + slot * STEP : (values[name] || 0)));
        });
      });
      const get = (record, name) => record[PB.F[name]];
      const style = { both_rounds: 0, sold_rounds: 0, pair_rounds: 0, pair_low: 0, taker_rounds: 0 }, hours = new Set();
      records.forEach((record) => {
        const a = get(record, 'buy_a'), b = get(record, 'buy_b'), sa = get(record, 'sell_a'), sb = get(record, 'sell_b');
        const xa = get(record, 'buy_shares_a'), xb = get(record, 'buy_shares_b');
        if (a + sa > 0 && b + sb > 0) style.both_rounds++;
        if (sa + sb > 0) style.sold_rounds++;
        if (a > 0 && b > 0 && xa > 0 && xb > 0) { style.pair_rounds++; if (a / xa + b / xb < 0.97) style.pair_low++; }
        if (a + sa + b + sb - get(record, 'maker_volume') > 3) style.taker_rounds++;
        hours.add(Math.floor(get(record, 'start') / 3600));
      });
      style.active_hours = hours.size;
      const row = input.rowFields.map((name) => {
        if (name === 'address') return ADDRESS;
        if (name === 'rounds') return records.length;
        if (name in style) return style[name];
        if (!(name in PB.F) || name === 'start') return 0;
        return records.reduce((sum, record) => sum + record[PB.F[name]], 0);
      });
      days.forEach((day) => { day.index = day.index || new Map(); day.index.set(ADDRESS, row); });
      return { row, days };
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
      const m = PB.calc.styleMetrics(who.row, who.days);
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
        // 盘前预挂: 每轮开盘前挂单买一边(0.49), 开盘以后不再买
        const pre = trader([day], ALL.slice(230, 270), (slot, v) => {{ buy(v, slot % 2 ? 'a' : 'b', 10, 0.49, 0); v.maker_volume = 10 * M; }});
        output({{
          kinds: [pre, maker, sniper, limit, arb, hedge, flip, bot, whale, retail, few].map(brief),
          pre: (() => {{ const m = judge(pre).m; return [m.early, m.maker, m.both]; }})(),
          maker: judge(maker).m,
          pair: [arb, hedge].map((who) => {{ const m = judge(who).m; return [m.pair, m.pairLow, m.pairs]; }})
        }});
    "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found["kinds"],
        json!([
            ["pre", "strong", [], []],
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
        "依次是: 盘前预挂、做市商(参与一大半的轮次, 标上全天在线)、尾盘扫货、挂单押方向、套利、对冲、短线倒手、程序化押方向、大户(20 轮)、散户(12 轮)、只有 3 轮的"
    );
    assert_eq!(found["pre"], json!([1, 1, 0]), "盘前预挂的那个: 买入全在开盘前、全是挂单、每轮只买一边(不然就是挂单押方向)");
    let m = &found["maker"];
    assert_eq!(
        [&m["rounds"], &m["settled"], &m["days"], &m["hours"], &m["openHours"], &m["both"], &m["pair"], &m["pairs"], &m["sold"]],
        [&json!(252), &json!(288), &json!(1), &json!(24), &json!(24), &json!(1), &json!(0), &json!(252), &json!(0)]
    );
    let close = |key: &str, want: f64| assert!((m[key].as_f64().unwrap() - want).abs() < 1e-9, "{key}: {}", m[key]);
    close("part", 252.0 / 288.0);
    close("allDay", 1.0);
    close("maker", 0.95);
    close("stake", 115e6);
    close("late", 55.0 / 115.0);
    assert_eq!(m["early"], json!(0));
    assert_eq!(m["resell"], json!(0));
    // 两边均价加起来: 套利每一轮都是 0.93(不到 0.97), 对冲每一轮都是 1.05
    assert_eq!(found["pair"], json!([[1, 40, 40], [0, 0, 40]]), "两边都买的轮次里, 两边均价合计不到 0.97 的占多少");
}

/// 离门槛很近的: 换到另一边会是哪一类就列出来, 这时最多算"比较像"。
/// 挂单 57%(门槛 60%)、两边都买、两边均价合计不到 0.97 的轮次正好一半(过半才算套利): 算对冲, 也可能是做市商或套利。
#[test]
fn near_an_edge_names_the_other_kinds() {
    let body = format!(
        r#"{TRADER}
        const day = dayOf(0, ALL);
        const near = trader([day], ALL.slice(0, 60), (slot, v) => {{
          const price = slot % 2 ? 0.45 : 0.49;      // 一半的轮次两边均价合计 0.95, 一半 0.99
          buy(v, 'a', 50, 0.5, 1); buy(v, 'b', 49, price, 2); v.maker_volume = Math.round(0.57 * 99 * M);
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
/// 买入全在开盘前的(两边挂单, 本来像做市商)算盘前预挂, 不再标"开盘前下单"; 每轮买入 200 以上又不是大户的标"大资金"。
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
    assert_eq!(found["kinds"], json!([["maker", "strong", [], []], ["pre", "strong", [], ["big"]]]));
    assert_eq!(found["seller"], json!([null, null, null, true, 0, 0, null]));
}

/// 门槛: 正好等于门槛的算够, 差一点的不够; 几类重叠时按先后(盘前预挂 → 做市商 → 尾盘扫货 → 挂单押方向 → 套利 / 对冲 → 短线倒手 → 程序化押方向 → 大户);
/// "接近门槛"的范围; 轮数决定像到什么程度; 开盘前买入过半(还不到盘前预挂)的标"开盘前下单"。直接拿造好的数判断, 不经过逐轮记录。
#[test]
fn edges_and_order_of_the_rules() {
    let body = r#"
        PB.meta = { timezone: 'UTC' };
        const base = { rounds: 100, days: 1, settled: 288, part: 0.1, hours: 5, openHours: 24, allDay: 0.2, maker: 0, taker: 0, takerShare: 0, both: 0, late: 0,
          avg: 0.5, pair: null, pairs: 0, sold: 0, resell: 0, early: 0, stake: 10e6 };
        const style = (patch) => PB.calc.style(Object.assign({}, base, patch));
        const kind = (patch) => style(patch).kind;
        output({
          pre: [kind({ early: 0.9 }), kind({ early: 0.8999 }), kind({ early: 0.95, maker: 0.9, both: 0.9, late: 0.9, avg: 0.9 }), kind({ early: null })],
          // 主动吃过单的不算盘前预挂: 吃得不多(不到成交额的 3%)的算"接近"
          taken: [kind({ early: 0.95, taker: 5e6, takerShare: 0.01 }), style({ early: 0.95, taker: 5e6, takerShare: 0.01 }).also,
            style({ early: 0.95, taker: 50e6, takerShare: 0.03 }).also, kind({ early: 0.95, maker: 0.97, taker: 5e6, takerShare: 0.03 }),
            style({ early: 0.95, taker: 5e6, takerShare: 0.01 }).tags, style({ early: 0.95, taker: null, takerShare: null }).kind],
          preNear: [style({ early: 0.86 }).also, style({ early: 0.94 }).also, style({ early: 0.85 }).also, style({ early: 0.86, maker: 0.9 }).also],
          maker: [kind({ maker: 0.6, both: 0.4 }), kind({ maker: 0.5999, both: 0.4 }), kind({ maker: 0.6, both: 0.3999 })],
          late: [kind({ late: 0.6, avg: 0.8 }), kind({ late: 0.5999, avg: 0.8 }), kind({ late: 0.6, avg: 0.7999 })],
          pair: [kind({ both: 0.5, pair: 0.51, pairs: 100 }), kind({ both: 0.5, pair: 0.5, pairs: 2 }), kind({ both: 0.5 })],
          flip: [kind({ sold: 0.5, resell: 0.5 }), kind({ sold: 0.4999, resell: 0.5 }), kind({ sold: 0.5, resell: 0.4999 }), kind({ sold: 0.6, resell: Infinity })],
          bot: [kind({ part: 0.5 }), kind({ part: 0.4999 }), kind({ allDay: 0.8 }), kind({ allDay: 0.7999 }),
            kind({ part: 0.9, rounds: 29 }), kind({ part: 0.9, rounds: 30 }), kind({ allDay: 0.9, openHours: 11 }), kind({ allDay: 0.9, openHours: 12 })],
          big: [kind({ stake: 200e6 }), kind({ stake: 199.99e6 })],
          order: [kind({ maker: 0.9, both: 0.9, late: 0.9, avg: 0.9 }), kind({ maker: 0.9, late: 0.9, avg: 0.9 }), kind({ both: 0.5, sold: 0.9, resell: 0.9 }),
            kind({ sold: 0.9, resell: 0.9, part: 0.9 }), kind({ part: 0.9, stake: 500e6 }), kind({ maker: 0.9, sold: 0.9, resell: 0.9 })],
          near: [style({ maker: 0.515, both: 0.5 }).also, style({ maker: 0.525, both: 0.5 }).also, style({ stake: 160e6 }).also, style({ stake: 161e6 }).also,
            style({ both: 0.5, pair: 0.579, pairs: 100 }).also, style({ both: 0.5, pair: 0.581, pairs: 100 }).also, style({ avg: 0.751, late: 0.9 }).also,
            style({ avg: 0.74, late: 0.9 }).also],
          levels: [9, 10, 29, 30].map((rounds) => style({ rounds }).level),
          same: [style({ maker: 0.9, both: 0.9, stake: 190e6 }).also, style({ maker: 0.9, both: 0.9, stake: 190e6 }).level],
          tags: [style({ early: 0.5 }).tags, style({ early: 0.4999 }).tags, style({ early: null }).tags, style({ early: 0.9 }).tags, style({ early: 0.8999 }).tags]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["pre"], json!(["pre", "retail", "pre", "retail"]), "开盘前的买入正好 90% 算盘前预挂, 差一点不算; 同时像做市商、尾盘扫货的也先算盘前预挂; 没买过的不算");
    assert_eq!(
        found["taken"],
        json!(["retail", [{"kind": "pre", "checks": ["pure"]}], [], "limit", ["early"], "retail"]),
        "开盘前买入够了、但主动吃过单的不算盘前预挂(落到别的类, 标上开盘前下单); 吃单不到成交额 3% 的算接近, 正好 3% 不算; 不知道吃单多少的也不算"
    );
    assert_eq!(
        found["preNear"],
        json!([[{"kind": "pre", "checks": ["pre"]}], [{"kind": "retail", "checks": ["pre"]}], [], [{"kind": "pre", "checks": ["pre"]}]]),
        "离 90% 不到 5 个百分点算接近(两边都是), 正好差 5 个不算; 挂单为主的(本来是挂单押方向)差一点就是盘前预挂"
    );
    assert_eq!(found["maker"], json!(["maker", "hedge", "limit"]));
    assert_eq!(found["late"], json!(["sniper", "retail", "retail"]));
    assert_eq!(found["pair"], json!(["arb", "hedge", "hedge"]), "两边均价合计不到 0.97 的轮次过半才算套利(正好一半不算); 没有两边都买的轮次算对冲");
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
        "挂单占比离 60% 不到 8 个百分点、每轮买入离 200 不到两成(正好两成不算)、均价离 0.80 不到 0.05 算接近, 两边均价合计偏低的轮次离一半要不到 8 个百分点; 列出来的是差这一条就会变成的那一类"
    );
    assert_eq!(found["levels"], json!(["weak", "fair", "fair", "strong"]));
    assert_eq!(found["same"], json!([[], "strong"]), "离门槛近、但换过去还是同一类的, 不算");
    assert_eq!(found["tags"], json!([["early"], [], [], [], ["early"]]), "开盘前下单的标签: 过半就标; 算成盘前预挂的不再标");
}

/// 地址页上的写法: 按排行榜那一行判断(和排行榜同一份, 没有逐轮明细也能看), 卡片放在总盈亏下面; 十类的名字; 不用 innerHTML。
/// 排行榜: "类型"一列(在最前面)、按类型筛选、导出里有类型、"谁在赚钱"按类型分组(点一行只看这一类)。
#[test]
fn page_glue_for_trader_kinds_is_in_place() {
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
            "      box.appendChild(targets.style = drawStyle(address, row, range));",
            "    var S = calc.STYLE, judged = range.styleOf(row), m = judged.m, verdict = judged.verdict, kind = KINDS[verdict.kind], name = calc.STYLE_NAMES[verdict.kind];",
        ],
    );
    expect(
        "js/data.js",
        &[
            "  calc.STYLE_NAMES = { pre: '盘前预挂', maker: '做市商', sniper: '尾盘扫货', limit: '挂单押方向', arb: '套利', hedge: '对冲', flip: '短线倒手', bot: '程序化押方向', whale: '大户', retail: '散户' };",
            "    if (pass.pre && pass.pure) return 'pre';",
            "      pure: m.taker == null ? UNMET : { pass: m.taker === 0, near: m.taker > 0 && m.takerShare != null && m.takerShare < STYLE.pureNear },",
            "      var m = PB.calc.styleMetrics(row, this.days);",
            "          for (var j = lastAt + 1; j < extra; j++) total[j] += row[j];",
        ],
    );
    expect(
        "js/board.js",
        &[
            "        value: function (r) { return calc.STYLE_KINDS.indexOf(kindOf(range, r)); }, cell: function (r) { return kindTag(range, r); } },",
            "        if (state.kind !== 'all' && kindOf(range, row) !== state.kind) return false;",
            "    var key = [range.key, state.sort, state.dir, state.quick, state.query, state.minRounds, state.minDir, state.minVolume, state.role, state.kind,",
            "        calc.STYLE_NAMES[kindOf(range, row)] + (range.styleOf(row).verdict.level === 'weak' ? '(仅供参考)' : ''),",
            "        tally(groups, function (row) { return byKind[kindOf(range, row)]; });",
            "        onRow: state.who === 'kind' ? function (g) { pickKind(g.kind); } : null,",
            "    change({ kind: picking ? kind : 'all' });",
        ],
    );
    let style = embedded("app.css");
    for line in [".style-checks tr.decide td:first-child {", ".style-name {", ".kind-tag {", ".kind-tag.weak {"] {
        assert!(style.contains(line), "app.css 里没有这一句: {line}");
    }
}

/// "谁在赚钱"那张表: 点表头按地址数、盈利占比、合计盈亏、平均每个排(先从大到小, 再点倒过来), 第一列回到本来的顺序
/// (再点倒过来); 一样大的照本来的顺序; 一个地址都没有的组按数排时总在最后; 没选过、认不得的照本来的顺序; 不改原来的数组。
#[test]
fn the_who_table_sorts_by_any_column() {
    let body = r#"
        const calc = PB.calc;
        const g = (name, count, winners, pnl) => ({ name, count, winners, pnl });
        // C 一个地址都没有(按成交方式分时会有); A 和 E 合计盈亏一样
        const groups = [g('A', 52, 31, 2911), g('B', 118, 47, -7007), g('C', 0, 0, 0), g('D', 420, 273, -6582), g('E', 44, 28, 2911)];
        const names = (sort) => calc.sortGroups(groups, sort).map((x) => x.name).join('');
        let sort = null;
        const clicks = [];
        ['pnl', 'pnl', 'pnl', 'count', 'order', 'order', 'each'].forEach((key) => { sort = calc.nextGroupSort(sort, key); clicks.push(sort.key + ':' + sort.dir); });
        output({
          plain: [names(null), names({ key: 'nope', dir: 'desc' }), names({})],
          order: [names({ key: 'order', dir: 'asc' }), names({ key: 'order', dir: 'desc' })],
          count: [names({ key: 'count', dir: 'desc' }), names({ key: 'count', dir: 'asc' })],
          win: [names({ key: 'win', dir: 'desc' }), names({ key: 'win', dir: 'asc' })],
          pnl: [names({ key: 'pnl', dir: 'desc' }), names({ key: 'pnl', dir: 'asc' })],
          each: [names({ key: 'each', dir: 'desc' }), names({ key: 'each', dir: 'asc' })],
          untouched: groups.map((x) => x.name).join(''),
          sorts: calc.GROUP_SORTS,
          clicks
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["plain"], json!(["ABCDE", "ABCDE", "ABCDE"]), "没选过、认不得的: 本来的顺序");
    assert_eq!(found["order"], json!(["ABCDE", "EDCBA"]), "第一列: 本来的顺序, 倒过来");
    assert_eq!(found["count"], json!(["DBAEC", "EABDC"]), "地址数: 没有地址的 C 两个方向都在最后");
    assert_eq!(found["win"], json!(["DEABC", "BAEDC"]));
    assert_eq!(found["pnl"], json!(["AEDBC", "BDAEC"]), "一样大的(A、E)照本来的顺序");
    assert_eq!(found["each"], json!(["EADBC", "BDAEC"]));
    assert_eq!(found["untouched"], json!("ABCDE"));
    assert_eq!(found["sorts"], json!(["order", "count", "win", "pnl", "each"]));
    assert_eq!(
        found["clicks"],
        json!(["pnl:desc", "pnl:asc", "pnl:desc", "count:desc", "order:asc", "order:desc", "each:desc"]),
        "换一列: 数先从大到小、第一列先本来的顺序; 点同一列倒过来"
    );
}

/// "谁在赚钱"那张表的写法: 每一列表头能点, 按 calc.sortGroups 排; 排法记在本机(和榜单每页几行、走势看哪一项放在一起),
/// 读回来时认不得的不用; 点一行只看这一类照旧。界面另用无头浏览器实际走过(造的数据)。
#[test]
fn page_glue_for_sorting_who_earns_is_in_place() {
    let board = embedded("js/board.js");
    for line in [
        "  var whoSort = saved.whoSort && calc.GROUP_SORTS.indexOf(saved.whoSort.key) >= 0 && (saved.whoSort.dir === 'asc' || saved.whoSort.dir === 'desc')",
        "    PB.store.set('board', { size: state.size, hidden: state.hidden, roi: true, overviewWide: overviewWide, overviewPhone: overviewPhone, trend: trendMetric, whoSort: whoSort });",
        "        { key: 'count', title: '地址数', sort: true, cell: function (g) { return fmt.int(g.count); } },",
        "        { key: 'pnl', title: '合计盈亏', sort: true, cell: function (g) { return ui.pnl(g.pnl); } },",
        "        columns.unshift({ key: 'order', title: '类型', sort: true, tip: '点一下回到本来的顺序, 再点一下倒过来', align: 'left', cls: 'left', cell: function (g) {",
        "        columns: columns, rows: calc.sortGroups(groups, whoSort), sort: whoSort,",
        "        onSort: function (key) { whoSort = calc.nextGroupSort(whoSort, key); persist(); show(); },",
        "        onRow: state.who === 'kind' ? function (g) { pickKind(g.kind); } : null,",
        "      table.classList.add('who-table');",
    ] {
        assert!(board.contains(line), "board.js 里没有这一句: {line}");
    }
    assert!(!board.contains("innerHTML"));
    // 手机上 5 列加上排序的箭头也放得下: 没在排的列不给箭头留位置, 格子左右窄一点
    let style = embedded("app.css");
    for line in [".who-table th .arrow:empty { display: none; }", "  .who-table th, .who-table td { padding-left: 6px; padding-right: 6px; }"] {
        assert!(style.contains(line), "app.css 里没有这一句: {line}");
    }
}

/// 看几天时: 排行榜那一行的合计里, 判断类型用的几列(两边都做的轮数、卖出过的轮数、两边都买的轮数、其中偏低的、有成交的钟点、
/// 有主动吃单的轮数)也是按天相加,
/// 最近一次成交取最晚的那天; 判断时的参与率、全天候只看这个地址来过的那几天(没来的那天的轮次、钟点不算进去), 算过的记着。
#[test]
fn several_days_add_up_the_kind_counts() {
    let body = r#"
        const fields = input.rowFields, roundFields = input.roundFields;
        const index = (names) => { const map = {}; names.forEach((name, i) => { map[name] = i; }); return map; };
        PB.meta = { timezone: 'UTC', fields, roundFields };
        PB.R = index(fields); PB.D = index(roundFields);
        PB.R.daysActive = fields.length; PB.R.daysWon = fields.length + 1;
        PB.status = { days: [] };
        const FIRST = 1796083200, A = '0x' + 'a1'.repeat(20), B = '0x' + 'b2'.repeat(20), C = '0x' + 'c3'.repeat(20);
        // 一个地址一天的那一行: 每个合计列是 列号 × scale(盈亏可以另给), last 和判断类型的几列照给的
        const rowOf = (address, scale, last, style, pnl) => fields.map((name, i) =>
          name === 'address' ? address : name === 'last' ? last : name in style ? style[name] : name === 'pnl' && pnl != null ? pnl : i * scale);
        const style = (both, sold, pairs, low, hours, taker) => ({ both_rounds: both, sold_rounds: sold, pair_rounds: pairs, pair_low: low, active_hours: hours, taker_rounds: taker });
        // 第 n 天: 有结算的轮次在这些钟点(同一个钟点可以有几轮)
        const dayOf = (n, hours, rows) => {
          const first = FIRST + (n - 1) * 86400;
          const rounds = hours.map((hour, i) => roundFields.map((name) => name === 'start' ? first + hour * 3600 + (i % 2) * 300 : 0));
          return { date: '2026-12-0' + n, signature: 'v' + n, first, slots: 288, interval: 300, missing: [], settled: rounds.length, utcOffset: 0, rows, rounds };
        };
        const days = {
          '2026-12-01': dayOf(1, [0, 1, 2, 3, 4, 5, 5], [rowOf(A, 1, 100, style(2, 1, 3, 1, 4, 1)), rowOf(C, 10, 500, style(1, 0, 1, 0, 2, 0))]),
          '2026-12-02': dayOf(2, [0, 1, 2], [rowOf(B, 2, 200, style(0, 2, 0, 0, 1, 0)), rowOf(C, 20, 400, style(2, 2, 2, 2, 2, 1), -500)]),
          '2026-12-03': dayOf(3, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9], [rowOf(A, 3, 50, style(5, 0, 4, 3, 7, 2)), rowOf(C, 30, 600, style(0, 1, 0, 0, 3, 0))])
        };
        PB.source = { day: (date) => Promise.resolve(JSON.parse(JSON.stringify(days[date]))) };
        const metrics = (range, address) => {
          const m = range.styleOf(range.row(address)).m;
          return [m.days, m.settled, m.openHours, m.hours, m.rounds, m.pairs, m.pairLow];
        };
        (async () => {
          const range = await PB.data.range('2026-12-03', 3), single = await PB.data.range('2026-12-03', 1);
          output({
            rows: [A, B, C].map((address) => range.row(address)),
            metrics: [A, B, C].map((address) => metrics(range, address)),
            remembered: range.styleOf(range.row(A)) === range.styleOf(range.row(A)),
            allDay: range.styleOf(range.row(A)).m.allDay,
            single: [single.row(A), metrics(single, A)]
          });
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let fields = row_fields();
    let Some(found) = run_node(&page(body), &json!({"rowFields": fields, "roundFields": ROUND_FIELDS})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    let at = |name: &str| fields.iter().position(|field| *field == name).unwrap();
    let (last, style_at) = (at("last"), at("both_rounds"));
    // 合计列(连同 last 后面算超额胜率的三列)是 列号 × (各天的 scale 加起来); 判断类型的几列是各天的相加; 最后两格是有成交的天数、盈利的天数
    let merged = |address: &str, scales: i64, pnl: i64, last_trade: i64, style: [i64; 6], active: i64, won: i64| {
        let mut row = vec![json!(address)];
        row.extend((1..last).map(|i| json!(if i == at("pnl") { pnl } else { i as i64 * scales })));
        row.push(json!(last_trade));
        row.extend(style.iter().map(|value| json!(value)));
        row.extend((at("oversold")..fields.len()).map(|i| json!(i as i64 * scales)));
        row.extend([json!(active), json!(won)]);
        row
    };
    let (a, b, c) = ("0x".to_string() + &"a1".repeat(20), "0x".to_string() + &"b2".repeat(20), "0x".to_string() + &"c3".repeat(20));
    assert_eq!(style_at, last + 1, "判断类型的几列接在 last 后面");
    assert_eq!(found["rows"][0], json!(merged(&a, 4, at("pnl") as i64 * 4, 100, [7, 1, 7, 4, 11, 3], 2, 2)), "A: 第 1、3 天");
    assert_eq!(found["rows"][1], json!(merged(&b, 2, at("pnl") as i64 * 2, 200, [0, 2, 0, 0, 1, 0], 1, 1)), "B: 只有第 2 天");
    assert_eq!(found["rows"][2], json!(merged(&c, 60, at("pnl") as i64 * 40 - 500, 600, [3, 3, 3, 2, 7, 1], 3, 2)), "C: 三天, 第 2 天亏");
    let rounds = at("rounds") as i64;
    // 来过的天数、那几天结算的轮数、那几天有结算的钟点数(第 1 天 5 点两轮算一个钟点)、有成交的钟点、轮数、两边都买的轮数、其中偏低的
    assert_eq!(found["metrics"][0], json!([2, 7 + 10, 6 + 10, 11, rounds * 4, 7, 4]));
    assert_eq!(found["metrics"][1], json!([1, 3, 3, 1, rounds * 2, 0, 0]));
    assert_eq!(found["metrics"][2], json!([3, 7 + 3 + 10, 6 + 3 + 10, 7, rounds * 60, 3, 2]));
    assert_eq!(found["remembered"], json!(true));
    assert_eq!(found["allDay"].as_f64().unwrap(), 11.0 / 16.0);
    // 只看一天: 就是当天那一行(不加天数那两格), 只算那一天
    let mut day3 = vec![json!(a)];
    day3.extend((1..last).map(|i| json!(i as i64 * 3)));
    day3.extend([json!(50), json!(5), json!(0), json!(4), json!(3), json!(7), json!(2)]);
    day3.extend((at("oversold")..fields.len()).map(|i| json!(i as i64 * 3)));
    assert_eq!(found["single"], json!([day3, [1, 10, 10, 7, rounds * 3, 4, 3]]));
}

/// 盘前预挂要一笔主动吃单都没有: 全是挂单的算; 每轮开盘前偶尔主动吃一笔的不算(落到挂单押方向, 标上开盘前下单);
/// 只吃了很少一点的算"接近"。主动吃单额 = 成交额 − 挂单额, 每一轮四舍五入差出来的几个百万分之一不算吃单。
#[test]
fn pre_open_makers_never_take() {
    let body = format!(
        r#"{TRADER}
        const day = dayOf(0, ALL);
        const slots = ALL.slice(230, 270);
        // 全是开盘前挂单买一边; drift: 每轮挂单额比成交额少几个百万分之一(四舍五入差出来的)
        const pre = (drift) => trader([day], slots, (slot, v) => {{ buy(v, slot % 2 ? 'a' : 'b', 10, 0.49, 0); v.maker_volume = 10 * M - drift(slot); }});
        const pure = pre(() => 0), rounding = pre(() => 3), edge = pre((slot) => slot === slots[0] ? 4 : 3);
        // 只有一轮吃了 50 个百万分之一: 按轮数一轮一轮地看算吃过单; 以前按"轮数 × 3"放宽(40 轮就是 120)看不出来
        const tiny = pre((slot) => slot === slots[0] ? 50 : 0);
        // 每 5 轮里有一轮是开盘前主动去吃的单
        const taker = trader([day], slots, (slot, v) => {{ buy(v, slot % 2 ? 'a' : 'b', 10, 0.49, 0); v.maker_volume = slot % 5 ? 10 * M : 0; }});
        // 只有一轮多吃了 1 USDT
        const once = trader([day], slots, (slot, v) => {{
          buy(v, slot % 2 ? 'a' : 'b', 10, 0.49, 0); v.maker_volume = 10 * M;
          if (slot === slots[0]) buy(v, 'a', 1, 0.49, 0);
        }});
        const everyone = [pure, rounding, edge, taker, once, tiny];
        const kinds = everyone.map(brief), shares = everyone.map((who) => {{ const m = judge(who).m; return [m.taker, m.takerShare == null ? null : Math.round(m.takerShare * 1e4) / 1e4, m.takerRounds]; }});
        const roles = everyone.map((who) => PB.calc.roleOf(who.row)), split = everyone.map((who) => PB.fmt.part(PB.calc.makerShare(who.row), 0) + ' / ' + PB.fmt.part(1 - PB.calc.makerShare(who.row), 0));
        // 以前导出的快照: 行里没有 taker_rounds 这一列, 照旧按"轮数 × 3"放宽
        const full = PB.R;
        PB.R = Object.assign({{}}, full);
        delete PB.R.taker_rounds;
        const legacy = [PB.calc.takerVolume(tiny.row), PB.calc.takerVolume(edge.row), PB.calc.takerRounds(tiny.row)];
        PB.R = full;
        output({{ kinds, taker: shares, volume: PB.calc.takerVolume(taker.row), roles, split, legacy }});
    "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found["kinds"],
        json!([
            ["pre", "strong", [], []],
            ["pre", "strong", [], []],
            ["limit", "fair", ["pre:pure"], ["early"]],
            ["limit", "strong", [], ["early"]],
            ["limit", "fair", ["pre:pure"], ["early"]],
            ["limit", "fair", ["pre:pure"], ["early"]]
        ]),
        "全是挂单的、只差四舍五入的(每轮 3 个百万分之一以内)算盘前预挂; 有一轮多出一个百万分之一就算吃过单(接近); 常主动吃单的是挂单押方向, 标开盘前下单"
    );
    assert_eq!(found["taker"], json!([[0, 0, 0], [0, 0, 0], [121, 0, 1], [80_000_000, 0.2, 8], [1_000_000, 0.0025, 1], [50, 0, 1]]));
    assert_eq!(found["volume"], json!(80_000_000));
    // 成交方式: 一笔没吃的是"只挂单", 吃得很少的是"挂单为主"; 挂单 / 主动吃单不会把一点点写成 100% / 0%
    assert_eq!(found["roles"], json!(["pure", "pure", "maker", "mixed", "maker", "maker"]), "正好 80% 算两种都有(和以前的分组一样)");
    assert_eq!(found["split"], json!(["100% / 0%", "100% / 0%", ">99% / <1%", "80% / 20%", ">99% / <1%", ">99% / <1%"]));
    assert_eq!(found["legacy"], json!([0, 121, null]), "旧快照: 50 个百万分之一没超过 40 × 3, 当作没吃");
}

/// 挂单 / 主动吃单写得更直白: 地址页那一格写着两边各占多少(一笔没吃的说"一笔主动吃单都没有"); 排行榜"成交方式"能只看
/// "只挂单"、"谁在赚钱"按成交方式分四组(只挂单单独一组)、挂单占比一列 100% 的就是一笔没吃。
#[test]
fn page_glue_for_maker_and_taker_shares_is_in_place() {
    let address = embedded("js/address.js");
    for line in [
        "    return ui.kpi('挂单 / 主动吃单', share == null ? '–' : fmt.part(share, 0) + ' / ' + fmt.part(1 - share, 0),",
        "      (taker ? '主动吃单 ' + fmt.compact(taker) : '一笔主动吃单都没有') + ' · 手续费 ' + fmt.compact(row[R.fees]) + ' · 返佣 ' + fmt.compact(row[R.rebates]),",
        "      makerKpi(row)",
        "  var DECIDING = { pre: ['pre', 'pure'], maker: ['maker', 'both'],",
    ] {
        assert!(address.contains(line), "address.js 里没有这一句: {line}");
    }
    let board = embedded("js/board.js");
    for line in [
        "  var QUICKS = ['all', 'watch', 'win', 'lose'], ROLES = ['all', 'taker', 'mixed', 'maker', 'pure'];",
        "        if (state.role !== 'all' && calc.roleOf(row) !== state.role) return false;     // 和\"谁在赚钱\"按成交方式分的组一样",
        "          var role = calc.roleOf(row);",
        "          { value: 'pure', label: '只挂单(没主动吃过)' }],",
    ] {
        assert!(board.contains(line), "board.js 里没有这一句: {line}");
    }
    assert!(!address.contains("innerHTML") && !board.contains("innerHTML"));
}
