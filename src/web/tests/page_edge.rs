//! 超额胜率(calc.edgeOf): 合计毛利 ÷ 一共买进的份数, 平均每买 1 份比成交价多拿回多少。以前拿按轮数算的胜率减按份额算的均买价,
//! 每轮下的钱一样多时便宜的那些轮份额多、把均价拉低: 没有优势的算出正数, 每一轮都买贵了的也算出正数。
//! 公平市场里随便怎么加仓、止损都是 0 的验收在 fair_market.rs。用 node 跑页面的数据层; 机器上没有 node 时跳过。

use serde_json::json;

use super::page::{page, run_node};
use crate::web::{row_fields, EDGE_FIELDS};

/// 造一行: bets 是 [押的价格, 花了多少, 几轮, 押中几轮], 都拿到结算; 每一轮手续费 1 USDT、返佣 0.25 USDT(不能算进超额胜率)
const ROWS: &str = r#"
    const fields = input.rowFields;
    PB.R = {}; fields.forEach((name, i) => { PB.R[name] = i; });
    const rowOf = (bets) => {
      const row = fields.map((name) => name === 'address' ? '0x' + 'a1'.repeat(20) : 0), add = (name, value) => { row[PB.R[name]] += value * 1e6; };
      bets.forEach(([price, usd, rounds, wins]) => {
        const shares = usd / price, won = shares - usd, gross = wins * won - (rounds - wins) * usd;
        row[PB.R.rounds] += rounds; row[PB.R.dir_rounds] += rounds; row[PB.R.dir_wins] += wins;
        add('buy_a', usd * rounds); add('buy_shares_a', shares * rounds); add('fees', rounds); add('rebates', rounds / 4); add('pnl', gross - rounds + rounds / 4);
        row[PB.R.edge_sq] += (wins * won * won + (rounds - wins) * usd * usd) * 100; row[PB.R.edge_var] += rounds * shares * shares * price * (1 - price) * 100;
      });
      return row;
    };
    const round = (value) => value == null ? null : Math.round(value * 1e4) / 1e4;
    const seen = (bets) => {
      const row = rowOf(bets), edge = PB.calc.edgeOf(row), before = PB.calc.dirRate(row) - PB.calc.avgBuy(row);
      return [round(edge.mean), round(edge.error), edge.level, round(before)];
    };
"#;

/// 每轮都下 100 USDT、价格都公平的(0.5 的赢一半, 0.8 的赢八成)超额胜率是 0, 以前会算出 +3.5%;
/// 每一轮都比机会贵 3 个百分点的(0.3 的赢 27%, 0.8 的赢 77%)是 −3%, 以前会算出 +8.4%(看着像高手)。
#[test]
fn what_comes_back_is_compared_with_what_was_paid() {
    let body = ROWS.to_string()
        + r#"
        output({
          fair: seen([[0.5, 100, 500, 250], [0.8, 100, 500, 400]]),
          dear: seen([[0.3, 100, 2000, 540], [0.8, 100, 2000, 1540]]),
          sharp: seen([[0.3, 100, 2000, 660], [0.8, 100, 2000, 1660]]),
          lucky: seen([[0.5, 100, 100, 58]]),
          few: seen([[0.5, 100, 20, 20]]),
          safe: seen([[0.97, 100, 60, 60]]),
          remote: seen([[0.05, 100, 40, 5]]),
          whale: seen([[0.5, 10, 200, 100], [0.5, 100000, 1, 1]]),
          sure: seen([[1, 100, 50, 50]])
        });
        "#;
    let Some(found) = run_node(&page(&body), &json!({"rowFields": row_fields()})) else {
        return;
    };
    assert_eq!(found["fair"], json!([0, 0.0154, "luck", 0.0346]), "价格公平: 没有优势(最后一格是以前的算法)");
    assert_eq!(found["dear"], json!([-0.03, 0.0078, "bad", 0.0836]), "每一轮都买贵了 3 个百分点");
    assert_eq!(found["sharp"], json!([0.03, 0.008, "good", 0.1436]));
    assert_eq!(found["lucky"], json!([0.08, 0.05, "luck", 0.08]), "100 轮多押中 8 轮, 还在 2 个标准差以内");
    assert_eq!(found["few"], json!([0.5, 0.1118, "few", 0.5]), "不到 30 轮的不下结论");
    assert_eq!(found["safe"], json!([0.03, 0.022, "luck", 0.03]), "0.97 买的 60 轮全中: 实际起伏很小, 其实只是还没碰上输的那一轮, 误差按价格推");
    assert_eq!(found["remote"], json!([0.075, 0.0536, "luck", 0.075]), "0.05 买的 40 轮中了 5 轮: 按价格推的误差小, 实际起伏大, 取大的");
    assert_eq!(found["whale"], json!([0.4902, 0.4902, "luck", 0.0025]), "两百轮小单打平, 一轮大单赢了: 全靠那一轮, 还是运气");
    assert_eq!(found["sure"], json!([0, 0, "few", 0]), "买在 1 的没有悬念, 误差是 0 也不出错");
}

/// 按超额胜率排: 押中一次低价的(+92%)不能排在最前面 —— 样本少的当作没有数, 升序降序都放在最后;
/// 靠一两轮大单撞上的(+49% ±98%)也不能排在真超出误差的(+15% ±7%)前面。
#[test]
fn luck_does_not_top_the_list() {
    let body = ROWS.to_string()
        + r#"
        const rows = { once: [[0.08, 1, 1, 1]], fair: [[0.5, 100, 200, 100]], good: [[0.5, 100, 200, 130]], sure: [[0.5, 100, 2000, 1240]], bad: [[0.5, 100, 200, 60]],
          short: [[0.6, 100, 29, 29]], whale: [[0.5, 10, 200, 100], [0.5, 100000, 1, 1]] };
        const list = Object.keys(rows).map((name) => ({ name: name, row: rowOf(rows[name]) }));
        const order = (dir) => PB.calc.sortBy(list, (item) => PB.calc.edgeRank(item.row), dir).map((item) => item.name);
        output({ shown: round(PB.calc.edge(list[0].row)), desc: order('desc'), asc: order('asc') });
        "#;
    let Some(found) = run_node(&page(&body), &json!({"rowFields": row_fields()})) else {
        return;
    };
    assert_eq!(found, json!({"shown": 0.92, "desc": ["sure", "good", "whale", "fair", "bad", "once", "short"], "asc": ["bad", "fair", "whale", "good", "sure", "once", "short"]}));
}

/// 一份都没买过的、以前导出的快照(行里没有这几列)算不了, 不拿旧算法凑数; 没有这一行也不出错。
#[test]
fn nothing_to_compare_is_empty() {
    let body = ROWS.to_string()
        + r#"
        const row = rowOf([[0.5, 100, 40, 20]]), none = rowOf([]);
        const now = round(PB.calc.edgeOf(row).mean);
        input.edgeFields.forEach((name) => { delete PB.R[name]; });
        output([now, PB.calc.edge(row), PB.calc.edgeOf(none), PB.calc.edge(null), PB.calc.edge(undefined)]);
        "#;
    let Some(found) = run_node(&page(&body), &json!({"rowFields": row_fields(), "edgeFields": EDGE_FIELDS})) else {
        return;
    };
    assert_eq!(found, json!([0, null, null, null, null]));
}

/// 跟单参考的收益率也带误差: 至少 30 轮、超出两个标准差才算看得出好坏。全程反着做的误差一样算。
#[test]
fn a_copy_return_says_how_much_of_it_could_be_luck() {
    let body = r#"
        // rounds 轮, 每轮 100 USDT 按 price 买 Up, 押中 wins 轮; 不算手续费
        const rounds = (price, rounds, wins) => Array.from({length: rounds}, (_, i) => ({win: i < wins ? 0 : 1,
          buyA: 100, buySharesA: 100 / price, sellA: 0, sellSharesA: 0, buyB: 0, buySharesB: 0, sellB: 0, sellSharesB: 0}));
        const round = (value) => value == null ? null : Math.round(value * 1e4) / 1e4;
        const seen = (items, fade) => {
          const sum = PB.calc.copySum(items.map((item) => PB.calc.copyRound(item, !!fade, 0)));
          return [sum.n, sum.wins, round(sum.roi), round(sum.error), PB.calc.beyondLuck(sum.roi, sum.error, sum.n)];
        };
        const stopped = {win: 1, buyA: 50, buySharesA: 100, sellA: 30, sellSharesA: 100, buyB: 0, buySharesB: 0, sellB: 0, sellSharesB: 0};
        const open = {win: null, buyA: 50, buySharesA: 100};
        output({
          sharp: seen(rounds(0.5, 100, 65)), lucky: seen(rounds(0.5, 100, 58)), few: seen(rounds(0.5, 20, 18)),
          fade: seen(rounds(0.5, 100, 65), true), sure: seen(rounds(0.97, 40, 40)), stopped: seen([stopped, open]), none: seen([open])
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["sharp"], json!([100, 65, 0.3, 0.1, true]), "0.5 买、100 轮中 65 轮: 三个标准差");
    assert_eq!(found["lucky"], json!([100, 58, 0.16, 0.1, false]), "中 58 轮的还在误差以内");
    assert_eq!(found["few"], json!([20, 18, 0.8, 0.2236, false]), "20 轮的再高也不下结论");
    assert_eq!(found["fade"], json!([100, 35, -0.3, 0.1, true]), "反着做正好反过来");
    assert_eq!(found["sure"], json!([40, 40, 0.0309, 0.0278, false]), "0.97 买的全中: 实际起伏小, 误差按价格推");
    assert_eq!(found["stopped"], json!([1, 0, -0.4, 0.4, false]), "平掉了的只有实际的起伏; 没结算的不算");
    assert_eq!(found["none"], json!([0, 0, null, null, false]));
}
