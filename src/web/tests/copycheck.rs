//! 跟单实测(/api/copycheck)的测试: 每一轮都算, 它减仓、平仓、反手也照跟; 逐笔不全时不给结论; 盘口断了的轮次不算。

use serde_json::{json, Value};

use super::page::{page, run_node};
use super::site::*;
use super::support::{iso, settle_events};
use crate::api::{RoundInfo, RoundResult};
use crate::book::encode_frame;
use crate::fixtures::*;
use crate::rounds::f;
use crate::store::tests::book;
use crate::store::Store;
use crate::web::copycheck::{copy_steps, single_step, CopyStep};

const TRADER: &str = "0x1111111111111111111111111111111111111111";
const MAKER: &str = "0x2222222222222222222222222222222222222222";
const UNIT: i64 = 1_000_000;

/// 它在一轮里的一笔: 开盘后第几秒、哪一边(0 Up / 1 Down)、买还是卖、多少份、价格(分)。都是吃单, 手续费和平台一样(2%)。
#[derive(Clone, Copy)]
struct Deal {
    second: i64,
    side: usize,
    buying: bool,
    shares: i64,
    cents: i64,
}

fn deal(second: i64, side: usize, buying: bool, shares: i64, cents: i64) -> Deal {
    Deal { second, side, buying, shares, cents }
}

/// 接口给的成交(新的在前)。
fn events(id: i64, start: i64, up_wins: bool, deals: &[Deal]) -> Vec<Value> {
    let winner = Some(if up_wins { "Up" } else { "Down" });
    deals
        .iter()
        .rev()
        .map(|deal| {
            let (way, other) = if deal.buying { ("buy", "sell") } else { ("sell", "buy") };
            let index = [UP, DOWN][deal.side];
            let price = format!("0.{:02}", deal.cents);
            let shares = deal.shares.to_string();
            // 手续费 = 2% × min(p, 1 − p) × 份数(USDT); 买入时折成份数扣
            let usdt = 0.02 * deal.cents.min(100 - deal.cents) as f64 / 100.0 * deal.shares as f64;
            let fee = if deal.buying { usdt * 100.0 / deal.cents as f64 } else { usdt };
            make_match_at(
                make_market(id, start, winner),
                leg(TRADER, way, index, &shares, &price, &d(&format!("{fee:.6}"))),
                vec![free(MAKER, other, index, &shares, &price)],
                &iso(start + deal.second),
            )
        })
        .collect()
}

/// 录下来的一轮盘口: (开盘后第几秒, Up 的买一, Up 的卖一), 每一份都够厚。
fn record(store: &Store, id: i64, start: i64, up_wins: bool, quotes: &[(i64, u16, u16)]) {
    let info = RoundInfo {
        slug: slug_of(start),
        start,
        end: start + 300,
        market_id: id,
        title: "Copy".into(),
        precision: 2,
        fee_bps: Some(200),
        status: "RESOLVED".into(),
        trading_status: "CLOSED".into(),
        start_price: Some(98000.0),
        end_price: Some(if up_wins { 98100.0 } else { 97900.0 }),
        result: Some(if up_wins { RoundResult::Up } else { RoundResult::Down }),
    };
    store.save_round(SERIES, &info).unwrap();
    for (second, bid, ask) in quotes {
        let moment = (start + second) * 1000;
        store.add_frame(id, moment, moment - 50, &encode_frame(None, &book(&[(*bid, 1_000_000)], &[(*ask, 1_000_000)]))).unwrap();
    }
    store.finish_round(SERIES, start).unwrap();
}

/// 几轮: 编号(决定开始时间和市场 id)、谁赢、它的成交、盘口。
struct Play {
    number: i64,
    up_wins: bool,
    deals: Vec<Deal>,
    quotes: Vec<(i64, u16, u16)>,
}

impl Play {
    fn start(&self) -> i64 {
        MIDNIGHT + 600 + self.number * 300
    }
}

/// 一个看板: 排行榜的缓存里有这几轮, 盘口录下来了, 接口也查得到它的逐笔(online)。
fn board(name: &str, online: bool, plays: &[Play]) -> Board {
    let mut kit = Kit::new(name);
    let api = FakeApi::new();
    let store = Store::open(&kit.bench.dir.0.join("predict_book.sqlite3")).unwrap();
    for play in plays {
        let (id, start) = (5000 + play.number, play.start());
        let list = events(id, start, play.up_wins, &play.deals);
        settle_events(&kit.bench.cache, start, list.clone());
        api.set_round(start, list);
        record(&store, id, start, play.up_wins, &play.quotes);
    }
    drop(store);
    if online {
        kit.connect(api);
    }
    kit.open()
}

fn ask(board: &Board, more: &str) -> Value {
    board.get_json(&format!("/api/copycheck?address={TRADER}&end=2026-12-03&days=1&budget=100{more}"))
}

/// 一直问到逐笔都拉完。
fn pulled(board: &Board) -> Value {
    for _ in 0..60 {
        let reply = ask(board, "&fetch=1");
        if reply["pending"] == json!(0) {
            return reply;
        }
    }
    panic!("一直没拉完");
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_else(|| panic!("不是数: {value}"))
}

fn close(value: &Value, expected: f64, within: f64) {
    let found = number(value);
    assert!((found - expected).abs() <= within, "{found} 和 {expected} 差得多了(允许 {within})");
}

/// 每一轮的合计够不够用: 只买了一边、没卖过的就是第一笔跟进去; 别的要逐笔。
#[test]
fn only_rounds_that_bought_one_side_and_never_sold_need_no_trades() {
    let up = rec(0, &[("buy_a", 50 * UNIT), ("buy_shares_a", 100 * UNIT), ("t_first", 30)]);
    assert_eq!(single_step(&up), Some(CopyStep { at: 30_000, part: 1.0, price: 0.5 }));
    let down = rec(0, &[("buy_b", 40 * UNIT), ("buy_shares_b", 100 * UNIT), ("t_first", -7)]);
    assert_eq!(single_step(&down), Some(CopyStep { at: -7_000, part: -1.0, price: 0.4 }));
    let sold = rec(0, &[("buy_a", 50 * UNIT), ("buy_shares_a", 100 * UNIT), ("sell_a", UNIT), ("sell_shares_a", 3 * UNIT)]);
    let both = rec(0, &[("buy_a", 50 * UNIT), ("buy_shares_a", 100 * UNIT), ("buy_b", UNIT), ("buy_shares_b", 3 * UNIT)]);
    assert_eq!((single_step(&sold), single_step(&both), single_step(&rec(0, &[]))), (None, None, None));
    assert_eq!(f::T_FIRST, crate::rounds::FIELDS.iter().position(|name| *name == "t_first").unwrap());
}

/// 逐笔 -> 每一步的仓位: 减仓、平仓、加仓、反手、卖另一边。
#[test]
fn trades_become_the_positions_to_follow() {
    let row = |second: i64, side: i64, buy: i64, shares: i64, cents: i64| vec![second * 1000, side, buy, shares * UNIT, shares * cents * UNIT / 100];
    let parts = |trades: &[Vec<i64>]| -> Vec<(i64, f64, f64)> {
        copy_steps(trades).iter().map(|step| (step.at / 1000, (step.part * 1000.0).round() / 1000.0, (step.price * 1000.0).round() / 1000.0)).collect()
    };
    // 0.50 进、0.30 止损平掉
    assert_eq!(parts(&[row(10, 0, 1, 100, 50), row(60, 0, 0, 100, 30)]), [(10, 1.0, 0.5), (60, 0.0, 0.5)]);
    // 减到四成、加回八成、再加到比原来还多(又是满仓); 建仓均价只算加仓的那几笔: (100 × 0.5 + 40 × 0.6 + 40 × 0.7) ÷ 180
    let scaled = parts(&[row(10, 0, 1, 100, 50), row(20, 0, 0, 60, 55), row(30, 0, 1, 40, 60), row(40, 0, 1, 40, 70)]);
    assert_eq!(scaled, [(10, 1.0, 0.567), (20, 0.4, 0.567), (30, 0.8, 0.567), (40, 1.0, 0.567)]);
    // 先买 200 份 Down, 再买 300 份 Up: 反手成 100 份 Up, 是最大仓位的一半; 两次建仓各算各的均价
    assert_eq!(parts(&[row(10, 1, 1, 200, 40), row(240, 0, 1, 300, 50)]), [(10, -1.0, 0.4), (240, 0.5, 0.5)]);
    // 没买过就卖 Down(拆分出来的): 等于按 1 − 0.45 买了 Up; 两边一样多就是平了
    assert_eq!(parts(&[row(5, 1, 0, 100, 45), row(9, 1, 1, 100, 48)]), [(5, 1.0, 0.55), (9, 0.0, 0.55)]);
    assert!(copy_steps(&[]).is_empty() && copy_steps(&[vec![1, 2]]).is_empty());
}

/// 逐笔没拉过的先不给结论(只算剩下的会偏), 去拉了才算; 拉过的不再请求。离线的看板拉不了, 也说清楚。
#[test]
fn nothing_is_concluded_until_the_missing_trades_are_in() {
    let plays = || {
        let quotes: Vec<_> = (0..60).map(|at| (at * 5, 49, 51)).collect();
        vec![
            Play { number: 0, up_wins: true, deals: vec![deal(20, 0, true, 100, 51)], quotes: quotes.clone() },
            Play { number: 1, up_wins: false, deals: vec![deal(20, 0, true, 100, 51), deal(100, 0, false, 100, 49)], quotes: quotes.clone() },
            Play { number: 2, up_wins: false, deals: vec![deal(20, 1, true, 100, 51), deal(100, 0, true, 50, 51)], quotes },
        ]
    };
    let online = board("copycheck-missing", true, &plays());
    let calls = || online.api().count("/orders/matches");
    let before = ask(&online, "");
    assert_eq!((&before["available"], &before["complete"], &before["online"]), (&json!(true), &json!(false), &json!(true)), "{before}");
    assert_eq!((&before["totalDirectional"], &before["totalRecorded"], &before["scannedRounds"]), (&json!(3), &json!(3), &json!(3)));
    assert_eq!((&before["tradeRounds"], &before["missing"], &before["pending"]), (&json!(2), &json!(2), &json!(0)));
    assert_eq!((&before["delays"], &before["recordedMatched"]), (&json!([]), &json!(0)), "缺着止损、反手的轮次, 不能先给一个偏的数");
    assert_eq!(calls(), 0, "只是打开页面, 不占接口额度");

    let after = pulled(&online);
    assert_eq!((&after["complete"], &after["missing"], &after["recordedMatched"]), (&json!(true), &json!(0), &json!(3)), "{after}");
    assert_eq!(calls(), 2, "只拉要逐笔的那两轮");
    let first = &after["delays"][0];
    assert_eq!((&first["delay"], &first["follow"]["filled"], &first["follow"]["exits"]), (&json!(0), &json!(3), &json!(2)));
    assert_eq!(ask(&online, "")["complete"], json!(true), "拉过的以后直接用");
    assert_eq!(calls(), 2);

    // 以前的版本拉的对手方数据里没有逐笔: 再拉一次
    online.bench.cache.drop_trades(SERIES, TRADER);
    assert_eq!((&ask(&online, "")["missing"], calls()), (&json!(2), 2));
    assert_eq!((&pulled(&online)["complete"], calls()), (&json!(true), 4));

    let offline = board("copycheck-offline", false, &plays());
    let reply = ask(&offline, "&fetch=1");
    assert_eq!((&reply["complete"], &reply["online"], &reply["pending"], &reply["missing"]), (&json!(false), &json!(false), &json!(0), &json!(2)));
}

/// 手算一轮止损、一轮反手: 跟着卖、跟着反手, 手续费两头都扣, 剩下的拿到结算。
#[test]
fn the_follower_sells_and_flips_when_it_does() {
    // 第一轮: 0.50 进, 100 秒时买一 0.30, 它平掉; 后来 Up 还是赢了 —— 跟单的早就卖了, 不能算赢
    // 第二轮: 0.50 买 Down, 100 秒时(Up 的卖一 0.60)反手成一半的 Up, Up 赢
    let calm = |until: i64, bid: u16, ask: u16| (0..until).step_by(5).map(move |at| (at, bid, ask));
    let stop: Vec<_> = calm(100, 50, 50).chain((100..300).step_by(5).map(|at| (at, 30, 31))).collect();
    let flip: Vec<_> = calm(100, 50, 50).chain((100..300).step_by(5).map(|at| (at, 59, 60))).collect();
    let plays = [
        Play { number: 0, up_wins: true, deals: vec![deal(20, 0, true, 100, 50), deal(100, 0, false, 100, 30)], quotes: stop },
        Play { number: 1, up_wins: true, deals: vec![deal(20, 1, true, 200, 50), deal(100, 0, true, 300, 60)], quotes: flip },
    ];
    let desk = board("copycheck-exits", true, &plays);
    let reply = pulled(&desk);
    let follow = &reply["delays"][0]["follow"];
    // 第一轮: 100 USDT 按 0.50 买 200 份, 手续费 2% × 0.5 × 200 = 2 USDT 折 4 份, 到手 196 份; 按 0.30 卖掉得 58.8, 手续费 2% × 0.3 × 196 = 1.176
    let stopped = 196.0 * 0.30 - 0.02 * 0.30 * 196.0 - 100.0;
    // 第二轮: 100 USDT 按 0.50 买 Down 到手 196 份; 反手时 Down 的买一是 1 − 0.60 = 0.40, 卖掉; 再拿 50 USDT 按 0.60 买 Up, 押中每份 1
    let sold = 196.0 * 0.40 - 0.02 * 0.40 * 196.0;
    let shares = 50.0 / 0.60;
    let kept = shares - 0.02 * 0.40 * shares / 0.60;
    let flipped = sold + kept - 150.0;
    assert_eq!((&follow["filled"], &follow["exits"], &follow["wins"]), (&json!(2), &json!(2), &json!(1)), "Up 赢了也救不回止损的那一轮: {reply}");
    close(&follow["pnl"], stopped + flipped, 1e-6);
    close(&follow["spent"], 250.0, 1e-6);
    close(&follow["roi"], (stopped + flipped) / 250.0, 1e-9);
    // 误差: 两轮实际的起伏(第一轮平掉了, 没有拿到结算的份)比按价格推的大, 用实际的
    assert!(stopped.powi(2) + flipped.powi(2) > kept.powi(2) * 0.6 * 0.4);
    close(&follow["roiError"], (stopped.powi(2) + flipped.powi(2)).sqrt() / 250.0, 1e-9);
    // 反着做: 第一轮买 Down(1 − 0.50), 它平掉时也按 Down 的买一(1 − 0.31 = 0.69)卖; 第二轮买 Up, 再反手成一半的 Down
    let fade = &reply["delays"][0]["fade"];
    let first = 196.0 * 0.69 - 0.02 * 0.31 * 196.0 - 100.0;
    let second = 196.0 * 0.59 - 0.02 * 0.41 * 196.0 - 100.0 - 50.0; // 后来买的 Down 押错了, 一文不值
    close(&fade["pnl"], first + second, 1e-6);
    // 买贵了多少: 两轮进场都和它一个价, 反手那一次也是 0.60
    close(&follow["avgSlippage"], 0.0, 1e-9);
}

/// 0.97 买的 40 轮全押中: 每一轮都赚一样多, 实际的起伏很小, 可那只是还没碰上输的那一轮。误差按价格推, 收益率看不出好坏。
#[test]
fn a_run_of_near_certain_wins_is_not_proof() {
    let quotes: Vec<_> = (0..60).map(|at| (at * 5, 96, 97)).collect();
    let plays: Vec<Play> = (0..40).map(|number| Play { number, up_wins: true, deals: vec![deal(20, 0, true, 100, 97)], quotes: quotes.clone() }).collect();
    let desk = board("copycheck-sure", true, &plays);
    let reply = ask(&desk, "");
    let follow = &reply["delays"][0]["follow"];
    assert_eq!((&follow["filled"], &follow["wins"]), (&json!(40), &json!(40)), "{reply}");
    let shares = 100.0 / 0.97;
    let kept = shares - 0.02 * 0.03 * shares / 0.97;
    close(&follow["roi"], kept / 100.0 - 1.0, 1e-9);
    let luck = (40.0 * kept.powi(2) * 0.97 * 0.03).sqrt() / 4000.0;
    close(&follow["roiError"], luck, 1e-9);
    assert!(number(&follow["roi"]) < 2.0 * luck, "赚了 3%, 误差(两个标准差)是 5.6%");
}

/// 盘口在它平仓前就断了的轮次不算(不知道跟着卖能卖多少); 离收盘太近、那一档来不及跟的也不算。
#[test]
fn rounds_the_recording_cannot_follow_are_left_out() {
    let steady: Vec<_> = (0..60).map(|at| (at * 5, 49, 51)).collect();
    let cut: Vec<_> = (0..12).map(|at| (at * 5, 49, 51)).collect(); // 第 55 秒以后没录到
    let plays = [
        Play { number: 0, up_wins: true, deals: vec![deal(20, 0, true, 100, 51), deal(200, 0, false, 100, 49)], quotes: cut },
        Play { number: 1, up_wins: true, deals: vec![deal(20, 0, true, 100, 51), deal(200, 0, false, 100, 49)], quotes: steady.clone() },
        Play { number: 2, up_wins: true, deals: vec![deal(290, 0, true, 100, 51)], quotes: steady },
    ];
    let desk = board("copycheck-gaps", true, &plays);
    let reply = pulled(&desk);
    let filled: Vec<&Value> = reply["delays"].as_array().unwrap().iter().map(|row| &row["follow"]["filled"]).collect();
    assert_eq!(filled, [&json!(2), &json!(2), &json!(2), &json!(1)], "290 秒进的, 隔 10 秒就收盘了: {reply}");
    assert_eq!((&reply["recordedMatched"], &reply["own"]["rounds"], &reply["ownAll"]["rounds"]), (&json!(2), &json!(2), &json!(3)));
}

/// 验收: 一个公平市场(价格随机走, 按最后的价格决定输赢)里的止损型地址, 跟单算出来要和它自己差不多。
/// 只挑"没卖过"的轮次(1.14.0 的做法)会把止损的全剔掉, 显得很赚钱。
#[test]
fn a_stop_loss_wallet_in_a_fair_market_looks_like_what_it_is() {
    let mut seed = 20_261_223u64;
    let mut roll = move |sides: u64| {
        // xorshift: 固定的种子, 每次跑都一样
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) % sides
    };
    let mut plays = Vec::new();
    for number in 0..100 {
        let (mut price, mut quotes, mut deals) = (50i64, Vec::new(), Vec::new());
        let side = roll(2) as usize;
        let own = |price: i64, buying: bool| if (side == 0) == buying { price + 1 } else { price - 1 }; // Up 的盘口上动哪一头
        let cents = |quote: i64| if side == 0 { quote } else { 100 - quote };
        let (mut entered, mut left) = (0i64, false);
        for step in 0..75 {
            let second = step * 4;
            quotes.push((second, (price - 1) as u16, (price + 1) as u16));
            quotes.push((second + 2, (price - 1) as u16, (price + 1) as u16));
            if step == 5 {
                entered = cents(own(price, true));
                deals.push(deal(second, side, true, 100, entered));
            } else if step > 5 && !left && cents(own(price, false)) <= entered - 20 {
                deals.push(deal(second, side, false, 100, cents(own(price, false))));
                left = true;
            }
            if (4..=96).contains(&price) {
                price += if roll(2) == 0 { 3 } else { -3 };
            }
        }
        let up_wins = (roll(100) as i64) < price;
        plays.push(Play { number, up_wins, deals, quotes });
    }
    let stopped = plays.iter().filter(|play| play.deals.len() == 2).count();
    assert!((25..=70).contains(&stopped), "止损的轮次 {stopped} 个, 这个场景就没有意义了");
    // 只看没止损的那些(以前的做法): 每轮 1 USDT 的收益
    let kept: Vec<f64> = plays
        .iter()
        .filter(|play| play.deals.len() == 1)
        .map(|play| if (play.deals[0].side == 0) == play.up_wins { 100.0 / play.deals[0].cents as f64 - 1.0 } else { -1.0 })
        .collect();
    let picked = kept.iter().sum::<f64>() / kept.len() as f64;

    let desk = board("copycheck-fair", true, &plays);
    let reply = pulled(&desk);
    assert_eq!((&reply["complete"], &reply["recordedMatched"], &reply["tradeRounds"]), (&json!(true), &json!(100), &json!(stopped)), "{reply}");
    // 跟单每一轮都投一样多: 拿它自己的价格算, 每轮的收益率(止损的按平掉的价, 别的按结算)平均下来, 就是跟单该有的数(手续费按 2% 算)
    let even: Vec<f64> = plays
        .iter()
        .map(|play| {
            let entry = play.deals[0].cents as f64 / 100.0;
            let kept = 1.0 - 0.02 * entry.min(1.0 - entry) / entry;
            let worth = match play.deals.get(1) {
                Some(exit) => {
                    let price = exit.cents as f64 / 100.0;
                    price - 0.02 * price.min(1.0 - price)
                }
                None => f64::from(u8::from((play.deals[0].side == 0) == play.up_wins)),
            };
            kept * worth / entry - 1.0
        })
        .collect();
    let own = even.iter().sum::<f64>() / even.len() as f64;
    let rois: Vec<f64> = reply["delays"].as_array().unwrap().iter().map(|row| number(&row["follow"]["roi"])).collect();
    println!("止损 {stopped} 轮; 它自己 {own:.4}, 跟单 {rois:?}, 只挑没卖过的 {picked:.4}");
    assert!((rois[0] - own).abs() < 0.01, "同一刻、同一个盘口跟, 应该和它自己一样: {rois:?} / {own}");
    assert!(rois.iter().all(|roi| (roi - own).abs() < 0.12), "晚几秒只多一点运气的起伏: {rois:?} / {own}");
    assert!(own.abs() < 0.25 && picked - own > 0.2, "只挑没卖过的轮次会虚高: {picked} / {own}");
}

/// 页面照着回的内容说什么: 缺逐笔时不给表, 只说缺几轮; 有结果时写明按几轮算、几轮跟着卖过、样本少不少。
#[test]
fn the_page_says_what_the_numbers_cover() {
    let table = |matched: i64, more: Value| {
        let mut reply = json!({
            "available": true, "complete": true, "totalDirectional": 300, "totalRecorded": 120, "scannedRounds": 100, "recordedMatched": matched,
            "missing": 0, "delays": [{"delay": 0, "follow": {"exits": 12}}, {"delay": 2, "follow": {"exits": 11}}],
        });
        for (key, value) in more.as_object().unwrap() {
            reply[key] = value.clone();
        }
        reply
    };
    let replies = json!([
        {"available": false},
        {"available": true, "totalDirectional": 0},
        {"available": true, "totalDirectional": 7, "totalRecorded": 0},
        table(0, json!({"complete": false, "missing": 40})),
        table(0, json!({})),
        table(96, json!({})),
        table(12, json!({"totalRecorded": 100, "missing": 3, "delays": [{"delay": 0, "follow": {"exits": 0}}]})),
        null,
    ]);
    let Some(looks) = run_node(&page("output(input.map((reply) => PB.calc.copyCheckLook(reply)));"), &replies) else {
        return;
    };
    let kinds: Vec<&str> = looks.as_array().unwrap().iter().map(|look| look["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["off", "none", "none", "need", "none", "table", "table", "off"]);
    let text = |at: usize| looks[at]["text"].as_str().unwrap();
    assert!(text(2).contains("7 轮都没有录下盘口"), "{}", text(2));
    assert!(text(3).contains("要算的 100 轮里, 有 40 轮它中途卖过、或者两边都买过") && text(3).contains("先不给结论"), "{}", text(3));
    assert_eq!(text(5), "按 96 轮算(它一共成交 300 轮, 录了盘口的 120 轮, 只算最近 100 轮), 其中 12 轮跟着它中途卖过。");
    assert_eq!(text(6), "按 12 轮算(它一共成交 300 轮, 录了盘口的 100 轮) · 还缺 3 轮的逐笔。不到 30 轮, 运气成分大, 先别当真。");
}
