//! 验收: 在一个完全公平的市场里, 不管怎么加仓、止损、反手, 超额胜率、跟单参考、跟单实测算出来都得正好是 0。
//!
//! 市场只有两步, 每种走势都列全, 不用随机数: 开盘 0.50, 等可能地走到 0.25 或 0.75, 再按这个价格的概率开出 Up。
//! 一共 8 种等可能的情形(0.25 的四种里一种开 Up, 0.75 的四种里三种), 每种正好一轮: 合计就是期望, 不多不少。

use serde_json::{json, Value};

use super::page::{page, run_node};
use crate::book::Book;
use crate::rounds::{add_record, exposure, f, lean_price, tr, FIELDS, SUM_FIELDS, TRADE_FIELDS};
use crate::store::tests::book;
use crate::web::copycheck::{copy_steps, single_step, Copier, CopyStep};
use crate::web::engine::add_edge;
use crate::web::{row_fields, EDGE_FIELDS, STYLE_FIELDS};

const UNIT: i64 = 1_000_000;

/// 一笔: 第几步(0 = 开盘, 1 = 走了一步以后)、哪一边(0 Up / 1 Down)、买还是卖、多少份。价格就是那时的市价。
type Move = (usize, usize, bool, i64);

/// 一种打法: 按 Up 走到的价格(分)决定这一轮做哪几笔。
type Plan = fn(i64) -> Vec<Move>;

/// 8 种等可能的情形: (走一步以后 Up 的价格(分), Up 赢没赢)。
fn scenarios() -> Vec<(i64, bool)> {
    [25i64, 75].into_iter().flat_map(|cents| (0..4).map(move |n| (cents, n < cents / 25))).collect()
}

/// 几种打法, 都不知道最后谁赢。
fn plans() -> Vec<(&'static str, Plan)> {
    vec![
        ("拿到结算", |_| vec![(0, 0, true, 100)]),
        ("越跌越买", |up| if up < 50 { vec![(0, 0, true, 100), (1, 0, true, 100)] } else { vec![(0, 0, true, 100)] }),
        ("越涨越买", |up| if up > 50 { vec![(0, 0, true, 100), (1, 0, true, 100)] } else { vec![(0, 0, true, 100)] }),
        ("止损", |up| if up < 50 { vec![(0, 0, true, 100), (1, 0, false, 100)] } else { vec![(0, 0, true, 100)] }),
        ("止盈", |up| if up > 50 { vec![(0, 0, true, 100), (1, 0, false, 100)] } else { vec![(0, 0, true, 100)] }),
        ("减一半", |up| if up > 50 { vec![(0, 0, true, 100), (1, 0, false, 50)] } else { vec![(0, 0, true, 100)] }),
        ("跌了反手", |up| if up < 50 { vec![(0, 0, true, 100), (1, 0, false, 100), (1, 1, true, 200)] } else { vec![(0, 0, true, 100)] }),
        ("跌了买另一边对冲", |up| if up < 50 { vec![(0, 0, true, 100), (1, 1, true, 60)] } else { vec![(0, 0, true, 100)] }),
        ("等便宜了才买", |up| vec![(1, usize::from(up > 50), true, 100)]),
        ("拆分以后先卖一边", |up| if up > 50 { vec![(0, 1, false, 100), (1, 0, false, 40)] } else { vec![(0, 1, false, 100)] }),
    ]
}

fn cents(step: usize, side: usize, up: i64) -> i64 {
    let up = if step == 0 { 50 } else { up };
    if side == 0 { up } else { 100 - up }
}

/// 一轮在缓存里的记录(FIELDS), 没有手续费。
fn record(moves: &[Move], up: i64, up_wins: bool) -> Vec<i64> {
    let mut all = vec![0i64; FIELDS.len()];
    let (mut cash, mut held) = (0, [0, 0]);
    for &(step, side, buying, shares) in moves {
        let (amount, usd) = (shares * UNIT, shares * UNIT * cents(step, side, up) / 100);
        let at = if side == 0 { f::BUY_A } else { f::BUY_B } + if buying { 0 } else { 2 };
        all[at] += usd;
        all[at + 1] += amount;
        cash += if buying { -usd } else { usd };
        held[side] += if buying { amount } else { -amount };
    }
    all[f::PNL] = cash + held[usize::from(!up_wins)];
    all[f::FILLS] = moves.len() as i64;
    all
}

/// 每种打法 8 种情形各一轮, 重复 `times` 遍: (记录, 谁赢)。
fn play(plan: Plan, times: usize) -> Vec<(Vec<i64>, i64)> {
    let once: Vec<_> = scenarios().into_iter().map(|(up, up_wins)| (record(&plan(up), up, up_wins), i64::from(!up_wins))).collect();
    std::iter::repeat_n(once, times).flatten().collect()
}

/// 排行榜的一行: 看板就是这样一轮一轮加出来的。
fn row_of(rounds: &[(Vec<i64>, i64)]) -> Vec<Value> {
    let mut total = vec![0i64; SUM_FIELDS.len() + 1 + STYLE_FIELDS.len() + EDGE_FIELDS.len()];
    for (values, win) in rounds {
        add_record(&mut total, values, Some(*win));
        add_edge(&mut total[SUM_FIELDS.len() + 1 + STYLE_FIELDS.len()..], values);
    }
    std::iter::once(json!("0x")).chain(total.into_iter().map(Value::from)).collect()
}

/// 超额胜率、跟单参考(照着做、反着做)都是 0。按轮平均的算法在同样的数据上差得很远, 所以不能用。
#[test]
fn every_way_of_trading_a_fair_market_measures_zero() {
    let list: Vec<Value> = plans()
        .into_iter()
        .map(|(name, plan)| {
            let rounds = play(plan, 10);
            let items: Vec<Value> = rounds
                .iter()
                .map(|(v, win)| {
                    json!({"win": win, "buyA": v[f::BUY_A], "buySharesA": v[f::BUY_SHARES_A], "sellA": v[f::SELL_A], "sellSharesA": v[f::SELL_SHARES_A],
                        "buyB": v[f::BUY_B], "buySharesB": v[f::BUY_SHARES_B], "sellB": v[f::SELL_B], "sellSharesB": v[f::SELL_SHARES_B]})
                })
                .collect();
            json!({"name": name, "row": row_of(&rounds), "items": items})
        })
        .collect();
    let body = "PB.R = {}; input.fields.forEach((name, i) => { PB.R[name] = i; });\
        const total = (items, fade) => {\
          const each = items.map((item) => PB.calc.copyRound(item, fade, 0)), sum = PB.calc.copySum(each);\
          return {rounds: sum.n, roi: sum.roi, clear: PB.calc.beyondLuck(sum.roi, sum.error, sum.n), even: each.reduce((all, one) => all + one.profit / one.spent, 0) / each.length};\
        };\
        output(input.list.map((one) => ({name: one.name, edge: PB.calc.edgeOf(one.row), follow: total(one.items, false), fade: total(one.items, true)})));";
    let Some(found) = run_node(&page(body), &json!({"fields": row_fields(), "list": list})) else {
        return;
    };
    let mut even = std::collections::BTreeMap::new();
    for one in found.as_array().unwrap() {
        let name = one["name"].as_str().unwrap();
        let number = |value: &Value| value.as_f64().unwrap_or(f64::NAN);
        assert_eq!((&one["edge"]["rounds"], &one["follow"]["rounds"]), (&json!(80), &json!(80)), "{one}");
        assert!(number(&one["edge"]["mean"]).abs() < 1e-9, "{name}: 超额胜率 {one}");
        assert!(number(&one["edge"]["error"]) > 0.01 && one["edge"]["level"] == json!("luck"), "{name}: {one}");
        assert!(number(&one["follow"]["roi"]).abs() < 1e-9 && number(&one["fade"]["roi"]).abs() < 1e-9, "{name}: 跟单参考 {one}");
        assert_eq!((&one["follow"]["clear"], &one["fade"]["clear"]), (&json!(false), &json!(false)), "{name}: {one}");
        even.insert(name.to_string(), number(&one["follow"]["even"]));
    }
    // 把每一轮的收益率平均(1.15.0 以前"每轮 1 USDT"的算法): 同一批数据, 越跌越买的 +8.3%, 越涨越买的 −15%, 反手的 +18.8%
    assert!((even["越跌越买"] - 1.0 / 12.0).abs() < 1e-9 && (even["越涨越买"] + 0.15).abs() < 1e-9 && (even["跌了反手"] - 0.1875).abs() < 1e-9, "{even:?}");
    // 按轮平均"押没押中 − 那一轮的均价"也一样: 止损的凭空多出来 25%(押错的那些平掉了, 不算在内)
    let per_round = |plan: Plan| {
        let each: Vec<f64> = play(plan, 1)
            .iter()
            .filter_map(|(values, win)| lean_price(values).map(|price| f64::from(u8::from((exposure(values) > 0) == (*win == 0))) - price as f64 / 1e6))
            .collect();
        each.iter().sum::<f64>() / each.len() as f64
    };
    let wrong: Vec<f64> = plans().iter().filter(|(name, _)| ["越跌越买", "越涨越买", "止损", "止盈"].contains(name)).map(|(_, plan)| per_round(*plan)).collect();
    assert_eq!(wrong, [0.0625, -0.0625, 0.25, -0.25]);
}

/// 跟单实测: 它第一笔成交就跟满, 之后照它的仓位比例减仓、平仓、反手。没有价差、手续费和延迟时, 跟着做、反着做的期望都是 0;
/// 只买了一边的轮次, 只看合计(不拉逐笔)和照逐笔一步步跟是一回事。
#[test]
fn following_in_a_fair_market_earns_nothing() {
    let quote = |up: i64| -> Book { book(&[(up as u16, 1_000_000_000)], &[(up as u16, 1_000_000_000)]) };
    let run = |steps: &[CopyStep], up: i64, win: i64, fade: bool| {
        let mut copier = Copier::default();
        for step in steps {
            let (part, price) = if fade { (-step.part, 1.0 - step.price) } else { (step.part, step.price) };
            copier.follow(part, price, 100.0, &quote(if step.at == 0 { 50 } else { up }), 100, 0);
        }
        (copier.pnl(win), copier.spent)
    };
    for (name, plan) in plans() {
        for fade in [false, true] {
            let (mut pnl, mut spent) = (0.0, 0.0);
            for (up, up_wins) in scenarios() {
                let (moves, win) = (plan(up), i64::from(!up_wins));
                let trades: Vec<Vec<i64>> = moves
                    .iter()
                    .map(|&(step, side, buying, shares)| {
                        let mut row = vec![0i64; TRADE_FIELDS.len()];
                        (row[tr::AT], row[tr::SIDE], row[tr::BUY]) = (step as i64 * 1000, side as i64, i64::from(buying));
                        (row[tr::SHARES], row[tr::USD]) = (shares * UNIT, shares * UNIT * cents(step, side, up) / 100);
                        row
                    })
                    .collect();
                let one = run(&copy_steps(&trades), up, win, fade);
                let mut values = record(&moves, up, up_wins);
                values[f::T_FIRST] = moves[0].0 as i64;
                if let Some(step) = single_step(&values) {
                    let short = run(&[step], up, win, fade);
                    assert!((short.0 - one.0).abs() < 1e-6 && (short.1 - one.1).abs() < 1e-6, "{name}: 只看合计 {short:?}, 逐笔 {one:?}");
                }
                pnl += one.0;
                spent += one.1;
            }
            assert!(spent >= 800.0 - 1e-6 && (pnl / spent).abs() < 1e-9, "{name}(反着做 {fade}): 盈亏 {pnl}, 投入 {spent}");
        }
    }
}
