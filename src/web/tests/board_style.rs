//! 排行榜每一行里判断交易类型用的几项(STYLE_FIELDS)和算超额胜率用的三项(EDGE_FIELDS): 看板一轮一轮加出来的, 和这个地址逐轮的记录
//! (/api/address 给页面的那份)照原来页面的算法数出来的一样; 两边均价加起来正好是门槛时不算偏低; 夏令时结束那天两次 1 点算一个钟点;
//! 页面写的门槛和看板一样。

use std::collections::BTreeSet;

use jiff::civil::Date;
use serde_json::{json, Value};

use super::page::{page, run_node};
use super::support::*;
use crate::clock::{resolve_zone, Zone};
use crate::rounds::{f, lean_price, RoundResult, State, FIELDS};
use crate::web::engine::{add_edge, add_style, Engine};
use crate::web::{eg, st, EDGE_FIELDS, PAIR_LOW, STYLE_FIELDS, TAKER_SLACK};

/// 一个地址逐轮的记录照原来页面上的算法(calc.styleMetrics 以前就是这么数的)数出 STYLE_FIELDS:
/// 两边都有成交、卖出过、两边都买了、其中两边均价(小数)加起来不到 0.97、有成交的钟点有几个、有主动吃单的轮数
/// (成交额比挂单成交额多出 3 个百万分之一以上)。
fn counted(records: &[Vec<i64>], zone: &Zone) -> Vec<i64> {
    let get = |values: &Vec<i64>, name: &str| values[record(name)];
    let (mut both, mut sold, mut pairs, mut low, mut hours, mut taker) = (0, 0, 0, 0, BTreeSet::new(), 0);
    for values in records {
        let (buy_a, sell_a, buy_b, sell_b) = (get(values, "buy_a"), get(values, "sell_a"), get(values, "buy_b"), get(values, "sell_b"));
        let (shares_a, shares_b) = (get(values, "buy_shares_a"), get(values, "buy_shares_b"));
        if buy_a + sell_a > 0 && buy_b + sell_b > 0 {
            both += 1;
        }
        if sell_a + sell_b > 0 {
            sold += 1;
        }
        if buy_a > 0 && buy_b > 0 && shares_a > 0 && shares_b > 0 {
            pairs += 1;
            if (buy_a as f64 / shares_a as f64 + buy_b as f64 / shares_b as f64) < 0.97 {
                low += 1;
            }
        }
        hours.insert(zone.hour_of(get(values, "start") * 1_000_000));
        if buy_a + sell_a + buy_b + sell_b - get(values, "maker_volume") > 3 {
            taker += 1;
        }
    }
    vec![both, sold, pairs, low, hours.len() as i64, taker]
}

/// 榜单(/api/day 的 rows)里每个地址的 STYLE_FIELDS: 小写地址 -> 那几格。
fn style_of(data: &Value) -> Vec<(String, Vec<i64>)> {
    data["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let cells = STYLE_FIELDS.iter().map(|name| line[row(name)].as_i64().unwrap()).collect();
            (line[0].as_str().unwrap().to_lowercase(), cells)
        })
        .collect()
}

/// 一轮里的几笔成交(都在开盘后第 60 ~ 120 秒), 存进缓存。
fn trades(bench: &Bench, start: i64, winner: Option<&'static str>, make: impl Fn(&dyn Fn() -> Value, &dyn Fn(i64) -> String) -> Vec<Value>) {
    let market = move || make_market(market_id_of(start), start, winner);
    let when = move |second: i64| iso(start + second);
    settle_events(&bench.cache, start, make(&market, &when));
}

/// 北京时间 12 月 3 日, ME:
/// 0 点两轮两边都买(一轮两边均价加起来 0.95, 偏低; 一轮 1.07), 5 点买了 Up 又卖掉一部分, 12 点买 Up、挂着的 Down 卖单被人吃掉
/// (两边都有成交, 但不是两边都买), 23 点只买 Down; 还有一轮没开出来。对手 OTHER / OTHER2 / ME2 各自也有记录。
/// 看板每一行的那几格要和各自逐轮的记录数出来的一样。
#[test]
fn style_counts_on_the_board_match_the_rounds() {
    let bench = Bench::new("board-style");
    trades(&bench, MIDNIGHT, Some("Up"), |market, when| {
        vec![
            taker_buy_at(market(), ME, UP, "100", "0.45", &when(60)),
            taker_buy_from(market(), ME, DOWN, "100", "0.48", OTHER2, &when(70)),
        ]
    });
    trades(&bench, MIDNIGHT + 300, Some("Down"), |market, when| {
        vec![
            taker_buy_at(market(), ME, UP, "100", "0.55", &when(60)),
            taker_buy_from(market(), ME, DOWN, "100", "0.5", OTHER2, &when(80)),
        ]
    });
    trades(&bench, MIDNIGHT + 5 * 3600 + 600, Some("Up"), |market, when| {
        vec![
            taker_buy_at(market(), ME, UP, "100", "0.5", &when(60)),
            make_match_at(market(), leg(ME, "sell", UP, "40", "0.6", &d("0.32")), vec![free(OTHER2, "buy", UP, "40", "0.6")], &when(100)),
        ]
    });
    trades(&bench, MIDNIGHT + 12 * 3600, Some("tie"), |market, when| {
        vec![
            taker_buy_at(market(), ME, UP, "20", "0.5", &when(60)),
            make_match_at(market(), leg(ME2, "buy", DOWN, "40", "0.25", &d("0.5")), vec![free(ME, "sell", DOWN, "40", "0.25")], &when(120)),
        ]
    });
    settle(&bench.cache, MIDNIGHT + 23 * 3600 + 3300, &Trade { winner: Some("Down"), outcome: DOWN, ..Trade::default() });
    bench.cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 1200, State::Missing), (MIDNIGHT + 2000) as f64).unwrap();

    let engine = bench.engine();
    let data = engine.day_data(day()).unwrap();
    let board = style_of(&data);
    let addresses: Vec<String> = board.iter().map(|(address, _)| address.clone()).collect();
    assert_eq!(addresses.len(), 4, "ME、ME2、OTHER、OTHER2: {addresses:?}");
    let records = engine.address_days(day(), &addresses).unwrap();
    for (address, cells) in &board {
        assert_eq!(cells, &counted(&records[address], &shanghai()), "{address} 的那几格");
    }
    let mine = &board.iter().find(|(address, _)| address == ME).unwrap().1;
    // 两边都做: 0 点两轮 + 12 点那一轮; 卖出过: 5 点、12 点; 两边都买: 0 点两轮, 其中一轮偏低; 有成交的钟点: 0、5、12、23 点;
    // 有主动吃单的: 5 轮都有(12 点那一轮还有挂着的卖单被吃, 也照样算)
    assert_eq!(mine, &vec![3, 2, 2, 1, 4, 5]);
    let other2 = &board.iter().find(|(address, _)| address == OTHER2).unwrap().1;
    assert_eq!(other2[st::SOLD_ROUNDS], 2, "OTHER2 在 0 点两轮挂单卖了 Down: {other2:?}");
    assert_eq!(other2[st::TAKER_ROUNDS], 0, "OTHER2 全是挂单成交: {other2:?}");
    let fields: Vec<&str> = data["fields"].as_array().unwrap().iter().map(|name| name.as_str().unwrap()).collect();
    let tail: Vec<&str> = std::iter::once("last").chain(STYLE_FIELDS).chain(EDGE_FIELDS).collect();
    assert_eq!(fields[fields.len() - tail.len()..], tail[..], "这几格接在 last 后面, 算超额胜率的三格在最后");

    // 算超额胜率的三格: 逐轮的记录里数出来的(卖得比买得多的份数、毛利的平方、净仓位 × 净仓位 × p × (1 − p))加起来
    let edge_of = |address: &str| {
        let line = data["rows"].as_array().unwrap().iter().find(|line| line[0].as_str().unwrap().eq_ignore_ascii_case(address)).unwrap();
        [line[row("oversold")].as_f64().unwrap() / 1e6, line[row("edge_sq")].as_f64().unwrap() / 100.0, line[row("edge_var")].as_f64().unwrap() / 100.0]
    };
    // 每一轮的毛利 = 净盈亏 + 手续费 − 返佣, 逐轮的记录里都有
    let squares = |address: &str| -> f64 {
        let get = |values: &Vec<i64>, name: &str| values[record(name)] as f64 / 1e6;
        records[&address.to_lowercase()].iter().map(|values| (get(values, "pnl") + get(values, "fees") - get(values, "rebates")).powi(2)).sum()
    };
    // 每一轮四舍五入到 0.01
    let close = |found: f64, expected: f64, what: &str| assert!((found - expected).abs() < 0.03, "{what}: {found} / {expected}");
    // ME: 12 点卖 40 份 Down(拆分来的, 等于再买 40 份 Up); 5 点卖的 40 份 Up 是先买的, 不算
    let [oversold, square, var] = edge_of(ME);
    assert_eq!(oversold, 40.0, "ME 卖得比买得多的份数");
    close(square, squares(ME), "ME 毛利的平方");
    assert!(square > 0.0 && var > 0.0, "{square} {var}");
    // OTHER2: 0 点两轮挂单卖 Down 100 份(收 0.48 / 0.5, 等于花 0.52 / 0.5 买 100 份 Up); 5 点买 40 份 Up @ 0.6
    let [oversold, square, var] = edge_of(OTHER2);
    assert_eq!(oversold, 200.0, "OTHER2 卖得比买得多的份数");
    close(square, squares(OTHER2), "OTHER2 毛利的平方");
    close(var, 100.0 * 100.0 * (0.52 * 0.48 + 0.25) + 40.0 * 40.0 * 0.24, "OTHER2 价格公平时的方差");
}

/// 押的那一边平均一份花了多少: 只买的就是均价; 卖另一边的按 1 − 卖价算; 两样都有的按份额平均; 两边一样多的没有净方向。
/// 四舍五入差出来的不会跑出 0 ~ 1。算超额胜率的三项照着加。
#[test]
fn the_implied_price_follows_the_net_side() {
    let values = |pairs: &[(&str, i64)]| {
        let mut all = vec![0; FIELDS.len()];
        for (name, value) in pairs {
            all[FIELDS.iter().position(|field| field == name).unwrap()] = *value;
        }
        all
    };
    let bought = values(&[("buy_a", 30_000_000), ("buy_shares_a", 100_000_000)]);
    assert_eq!(lean_price(&bought), Some(300_000));
    let minted = values(&[("sell_b", 40_000_000), ("sell_shares_b", 100_000_000)]);
    assert_eq!(lean_price(&minted), Some(600_000), "卖 Down 收 0.4 = 花 0.6 押 Up");
    let both = values(&[("buy_b", 20_000_000), ("buy_shares_b", 100_000_000), ("sell_a", 210_000_000), ("sell_shares_a", 300_000_000)]);
    assert_eq!(lean_price(&both), Some(275_000), "(100 份 @ 0.2 + 300 份 @ 0.3) ÷ 400");
    let hedged = values(&[("buy_a", 30_000_000), ("buy_shares_a", 100_000_000), ("buy_b", 60_000_000), ("buy_shares_b", 50_000_000)]);
    assert_eq!(lean_price(&hedged), Some(300_000), "Down 买得少: 净押 Up, 按 Up 的均价");
    let flat = values(&[("buy_a", 30_000_000), ("buy_shares_a", 100_000_000), ("buy_b", 60_000_000), ("buy_shares_b", 100_000_000)]);
    assert_eq!(lean_price(&flat), None);
    let rounded = values(&[("buy_a", 100_000_001), ("buy_shares_a", 100_000_000)]);
    assert_eq!(lean_price(&rounded), Some(1_000_000));
    let huge = values(&[("buy_a", 4_500_000_000_000), ("buy_shares_a", 9_000_000_000_000)]);
    assert_eq!(lean_price(&huge), Some(500_000), "几百万 USDT 的也不溢出");

    // 每一轮都算, 平局、两边一样多的也算
    let mut won = bought.clone();
    (won[f::PNL], won[f::FEES], won[f::REBATES]) = (69_000_000, 1_500_000, 500_000); // 没扣手续费、没加返佣的是 70
    let mut edge = [0; EDGE_FIELDS.len()];
    add_edge(&mut edge, &won);
    assert_eq!(edge, [0, 490_000, 210_000], "买的不用再记; 70² ; 100² × 0.3 × 0.7, 单位 0.01 USDT²");
    add_edge(&mut edge, &minted);
    assert_eq!(edge, [100_000_000, 490_000, 450_000], "卖 100 份 Down = 买 100 份 Up @ 0.6");
    add_edge(&mut edge, &both);
    add_edge(&mut edge, &flat);
    assert_eq!(edge, [400_000_000, 490_000, 450_000 + 3_190_000], "又多卖了 300 份 Up; 两边一样多的没有净仓位, 不加");
    // 加满了也不溢出
    let mut whale = huge.clone();
    whale[f::PNL] = i64::MAX / 4;
    let mut edge = [0, i64::MAX - 5, 0];
    add_edge(&mut edge, &whale);
    assert_eq!((edge[eg::OVERSOLD], edge[eg::SQUARE], edge[eg::VAR] > 0), (0, i64::MAX, true), "{edge:?}");
}

/// 两边均价加起来正好是门槛(0.47 + 0.50 = 0.97)不算偏低, 差一点点(小于 0.97)才算; 乘开了比整数, 不受小数误差影响。
/// 没成交的一边不算两边都买; 只卖不买的一边也算"这一边有成交"。钟点越界的当 0 点、23 点。
#[test]
fn the_pair_edge_is_exact() {
    let values = |pairs: &[(&str, i64)]| {
        let mut all = vec![0; FIELDS.len()];
        for (name, value) in pairs {
            all[FIELDS.iter().position(|field| field == name).unwrap()] = *value;
        }
        all
    };
    let run = |records: &[Vec<i64>], hours: &[i64]| {
        let mut style = vec![0; STYLE_FIELDS.len()];
        for (record, hour) in records.iter().zip(hours) {
            add_style(&mut style, record, *hour);
        }
        style
    };
    let edge = values(&[("buy_a", 47_000_000), ("buy_shares_a", 100_000_000), ("buy_b", 50_000_000), ("buy_shares_b", 100_000_000)]);
    let below = values(&[("buy_a", 46_999_999), ("buy_shares_a", 100_000_000), ("buy_b", 50_000_000), ("buy_shares_b", 100_000_000)]);
    let one_side = values(&[("buy_a", 30_000_000), ("buy_shares_a", 100_000_000), ("sell_b", 1_000_000)]);
    let big = values(&[("buy_a", 4_000_000_000_000), ("buy_shares_a", 9_000_000_000_000), ("buy_b", 4_000_000_000_000), ("buy_shares_b", 9_000_000_000_000)]);
    // 这几轮都没有挂单成交: 都算有主动吃单(最后一格)
    assert_eq!(run(std::slice::from_ref(&edge), &[3]), vec![1, 0, 1, 0, 1 << 3, 1], "正好 0.97 不算偏低");
    assert_eq!(run(&[below], &[3]), vec![1, 0, 1, 1, 1 << 3, 1], "差一点点就算");
    assert_eq!(run(std::slice::from_ref(&one_side), &[-5]), vec![1, 1, 0, 0, 1, 1], "Up 买、Down 卖: 两边都有成交、卖出过, 不算两边都买; 钟点小于 0 的当 0 点");
    assert_eq!(run(&[big], &[30]), vec![1, 0, 1, 1, 1 << 23, 1], "几百万 USDT 的也不溢出(0.89); 钟点超过 23 的当 23 点");
    assert_eq!(run(&[edge, one_side], &[7, 7]), vec![2, 1, 1, 0, 1 << 7, 2], "同一个钟点两轮: 钟点只算一个");
    assert_eq!(PAIR_LOW, (97, 100));
}

/// 有主动吃单的轮数一轮一轮地数: 成交额比挂单成交额多出 3 个百万分之一以内的(各项四舍五入差出来的)算没有,
/// 多出 4 个就算有。轮数再多也不会把小的吃单放过去(以前按"轮数 × 3"放宽, 三轮里有一轮吃了 5 个就看不出来)。
#[test]
fn taker_rounds_are_counted_round_by_round() {
    let values = |volume: i64, maker: i64| {
        let mut all = vec![0; FIELDS.len()];
        all[FIELDS.iter().position(|field| *field == "buy_a").unwrap()] = volume;
        all[FIELDS.iter().position(|field| *field == "maker_volume").unwrap()] = maker;
        all
    };
    let taker_rounds = |records: &[Vec<i64>]| {
        let mut style = vec![0; STYLE_FIELDS.len()];
        for record in records {
            add_style(&mut style, record, 9);
        }
        style[st::TAKER_ROUNDS]
    };
    let maker_only = values(50_000_003, 50_000_000);
    assert_eq!(taker_rounds(&[maker_only.clone(), maker_only.clone(), values(50_000_000, 50_000_001)]), 0, "只差四舍五入");
    assert_eq!(taker_rounds(&[maker_only.clone(), maker_only.clone(), values(50_000_005, 50_000_000)]), 1, "一轮吃了 5 个百万分之一");
    assert_eq!(taker_rounds(&[values(20_000_000, 0), values(30_000_000, 10_000_000), maker_only]), 2);
    assert_eq!(STYLE_FIELDS[st::TAKER_ROUNDS], "taker_rounds");
    assert_eq!(TAKER_SLACK, 3);
}

/// 夏令时结束那天(纽约 11 月 1 日有 25 个小时): 两次 1:30 都算 1 点, 有成交的钟点是 1 点和 3 点两个(开盘后 4 个小时是冬令时 3 点)。
#[test]
fn hours_on_the_day_summer_time_ends() {
    let bench = Bench::new("board-style-dst");
    let midnight = 1_793_505_600; // 2026-11-01 00:00, 纽约(夏令时, 比 UTC 慢 4 小时)
    for start in [midnight + 5400, midnight + 9000, midnight + 4 * 3600] {
        settle(&bench.cache, start, &Trade::default());
    }
    let zone = resolve_zone("America/New_York").unwrap();
    let engine = Engine::new(bench.cache.clone(), SERIES, zone.clone(), 300, 0, bench.clock.clock());
    let date = Date::constant(2026, 11, 1);
    let board = style_of(&engine.day_data(date).unwrap());
    let mine = &board.iter().find(|(address, _)| address == ME).unwrap().1;
    assert_eq!(mine[st::ACTIVE_HOURS], 2);
    let records = engine.address_days(date, &[ME.to_string()]).unwrap();
    assert_eq!(mine, &counted(&records[ME], &zone));
}

/// 页面判断类型时写的"两边均价加起来不到多少算在锁利润", 和看板数"偏低"用的门槛一样。
#[test]
fn the_page_uses_the_same_pair_edge() {
    let Some(found) = run_node(&page("output(PB.calc.STYLE.pair);"), &json!({})) else {
        return;
    };
    assert_eq!(found.as_f64().unwrap(), PAIR_LOW.0 as f64 / PAIR_LOW.1 as f64);
}
