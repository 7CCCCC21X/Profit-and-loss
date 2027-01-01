//! 每天全体地址的合计(看板上"平台每天净收的手续费"): 加出来的数、算过的记住、一次算不完下次接着算、接口参数。

use jiff::civil::Date;
use serde_json::{json, Value};

use super::site::Board;
use super::support::*;
use crate::clock::{resolve_zone, shift_date};
use crate::rounds::{RoundResult, State};
use crate::web::app::OverallSpan;
use crate::web::engine::{DayTotals, Engine, HourSums};
use crate::web::HOUR_FIELDS;

/// 12 月 3 日往前数几天。
fn days_ago(days: i64) -> Date {
    shift_date(day(), -days).unwrap()
}

/// 榜单里某一列全部加起来。
fn sum(rows: &Value, name: &str) -> i64 {
    rows.as_array().unwrap().iter().map(|line| line[row(name)].as_i64().unwrap()).sum()
}

/// 照着这一天各轮的概况, 按开始时间离零点几个小时(北京时间没有夏令时, 就是几点)一轮一轮加到各个钟点里。
fn hours_of(data: &Value) -> Vec<HourSums> {
    let rounds = data["rounds"].as_array().unwrap();
    if rounds.is_empty() {
        return Vec::new();
    }
    let mut hours = vec![[0; HOUR_FIELDS.len()]; 24];
    for line in rounds {
        let cell = &mut hours[((line[round("start")].as_i64().unwrap() - data["first"].as_i64().unwrap()) / 3600) as usize];
        let win = line[round("win")].as_i64();
        let values = [1, line[round("volume")].as_i64().unwrap(), line[round("fees")].as_i64().unwrap(), line[round("accounts")].as_i64().unwrap(),
            line[round("events")].as_i64().unwrap(), i64::from(win == Some(0)), i64::from(win == Some(1)), line[round("flow")][0].as_i64().unwrap()];
        for (sum, value) in cell.iter_mut().zip(values) {
            *sum += value;
        }
    }
    hours
}

/// 照着这一天的榜单, 一行一行加出来的合计(应当和 day_totals 给的一样)。
fn added_up(engine: &Engine, day: Date) -> DayTotals {
    let data = engine.day_data(day).unwrap();
    let rows = &data["rows"];
    DayTotals {
        signature: engine.day_info(day).unwrap().signature,
        slots: data["slots"].as_i64().unwrap(),
        settled: data["settled"].as_i64().unwrap(),
        missing: data["missing"].as_array().unwrap().len() as i64,
        complete: data["complete"].as_bool().unwrap(),
        accounts: rows.as_array().unwrap().len() as i64,
        pnl: sum(rows, "pnl"),
        fees: sum(rows, "fees"),
        rebates: sum(rows, "rebates"),
        volume: sum(rows, "buy_a") + sum(rows, "sell_a") + sum(rows, "buy_b") + sum(rows, "sell_b"),
        maker: sum(rows, "maker_volume"),
        pre: data["rounds"].as_array().unwrap().iter().map(|line| line[round("flow")][0].as_i64().unwrap()).sum(),
        pre_rounds: data["rounds"].as_array().unwrap().len() as i64,
        hours: hours_of(&data),
    }
}

/// 一天 24 轮(一小时一轮)全部结算完的一天: 汇总会存进缓存。
fn whole_day(bench: &Bench) -> Vec<i64> {
    let starts: Vec<i64> = (0..24).map(|hour| MIDNIGHT + hour * 3600).collect();
    for start in &starts {
        settle_events_every(&bench.cache, *start, round_events(*start, &Trade::default()), 3600);
    }
    starts
}

#[test]
fn day_totals_add_up_the_leaderboard() {
    let bench = Bench::new("totals-sum");
    settle(&bench.cache, MIDNIGHT, &Trade::default()); // ME 买 Up 赢了
    settle(&bench.cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), ..Trade::default() }); // ME 买 Up 输了
    // 这一笔在开盘前 30 秒成交(早早挂着的单被吃了)
    settle(&bench.cache, MIDNIGHT + 600, &Trade { buyer: ME2, outcome: DOWN, price: "0.4", second: -30, ..Trade::default() });
    bench.cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 900, State::Missing), (MIDNIGHT + 2000) as f64).unwrap(); // 这一轮没开出来
    let engine = bench.engine();
    let totals = engine.day_totals(day(), true).unwrap().expect("让算就应当算出来");
    assert_eq!(totals, added_up(&engine, day()));
    assert_eq!(
        json!([totals.slots, totals.settled, totals.missing, totals.complete, totals.accounts]),
        json!([288, 3, 1, false, 3])
    );
    // 吃单的手续费按份数收, 按成交价折成 USDT; 挂单的 OTHER 拿返佣。大家的输赢抵消以后, 全体合计是亏的
    assert!(totals.fees > 0 && totals.rebates > 0, "{totals:?}");
    assert!(totals.pnl < 0, "{totals:?}");
    // 三笔成交, 每笔买卖两边都算: 50 + 50 + 40, 两倍; 其中挂单一侧(OTHER)各算一次
    assert_eq!((totals.volume, totals.maker), (2 * usd("140"), usd("140")));
    // 市场成交额里开盘前成交的: 只有开盘前 30 秒那一笔(40); 三轮都有分段的成交额
    assert_eq!((totals.pre, totals.pre_rounds), (usd("40"), 3));
    // 三轮都在 0 点那个小时: 市场成交额每笔只算吃单一侧(50 + 50 + 40); 每轮两个地址、一笔成交; Up 赢两轮、Down 赢一轮; 开盘前的 40
    let mut hours = vec![[0; HOUR_FIELDS.len()]; 24];
    hours[0] = [3, usd("140"), totals.fees, 6, 3, 2, 1, usd("40")];
    assert_eq!(totals.hours, hours);
    assert_eq!(
        totals.json(day()),
        json!({
            "date": "2026-12-03", "slots": 288, "settled": 3, "missing": 1, "complete": false, "accounts": 3,
            "pnl": totals.pnl, "fees": totals.fees, "rebates": totals.rebates, "volume": totals.volume, "maker": totals.maker,
            "pre": usd("40"), "preRounds": 3, "hours": hours,
        })
    );
    // 已经算过而且没有新数据: 不让算也拿得到
    assert_eq!(engine.day_totals(day(), false).unwrap(), Some(totals));
}

/// 钟点按看板的时区算, 是钟面上的几点: 纽约 2026-11-01 凌晨 2 点拨回 1 点, 这一天有 25 个小时;
/// 前后两次 1 点半都算在 1 点, 拨回以后的 3 点还是 3 点(不按离零点几个小时算)。
#[test]
fn hours_follow_the_clock_on_the_day_summer_time_ends() {
    let bench = Bench::new("totals-dst");
    let zone = resolve_zone("America/New_York").unwrap();
    let midnight = 1_793_505_600; // 2026-11-01 00:00, 纽约(夏令时, 比 UTC 慢 4 小时)
    let starts = [midnight + 5400, midnight + 9000, midnight + 4 * 3600, midnight + 23 * 3600 + 3300]; // 1:30、又一次 1:30、3:00、22:55(离零点已经 23 小时 55 分)
    for start in starts {
        settle(&bench.cache, start, &Trade::default());
    }
    let engine = Engine::new(bench.cache.clone(), SERIES, zone, 300, 0, bench.clock.clock());
    let date = Date::constant(2026, 11, 1);
    let totals = engine.day_totals(date, true).unwrap().unwrap();
    assert_eq!(json!([totals.slots, totals.settled]), json!([300, 4]));
    let rounds: Vec<i64> = totals.hours.iter().map(|hour| hour[0]).collect();
    let mut expected = vec![0; 24];
    expected[1] = 2;
    expected[3] = 1;
    expected[22] = 1;
    assert_eq!(rounds, expected);
}

#[test]
fn days_without_settled_rounds_are_just_zero() {
    let bench = Bench::new("totals-empty");
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    let engine = bench.engine();
    let tomorrow = shift_date(day(), 1).unwrap();
    for day in [days_ago(5), tomorrow] {
        // 不用去汇总(不让算也有), 各项都是 0
        let totals = engine.day_totals(day, false).unwrap().expect("没有数据的日子不用算");
        assert_eq!(totals, DayTotals { signature: engine.day_info(day).unwrap().signature, slots: 288, ..DayTotals::default() });
        assert_eq!(totals.json(day)["date"], day.to_string());
    }
    // 只有没开出来的轮次的一天: 也是 0, 但记着缺了几轮
    let gone = MIDNIGHT - 86400;
    bench.cache.save_round(&RoundResult::new(SERIES, gone, State::Missing), (gone + 1000) as f64).unwrap();
    let totals = engine.day_totals(days_ago(1), false).unwrap().unwrap();
    assert_eq!(json!([totals.settled, totals.missing, totals.accounts, totals.pnl]), json!([0, 1, 0, 0]));
}

#[test]
fn totals_are_remembered_until_the_day_changes() {
    let bench = Bench::new("totals-memory");
    let engine = bench.engine_every(3600);
    let starts = whole_day(&bench);
    let (first, last) = (starts[0], starts[23]);
    let totals = engine.day_totals(day(), true).unwrap().unwrap();
    assert_eq!(json!([totals.settled, totals.complete, totals.accounts]), json!([24, true, 2]));
    assert!(bench.cache.get_day(SERIES, first, last).unwrap().is_some(), "完整的一天应当存下了汇总");

    // 把存下来的汇总弄坏: 算过的(内存里记着)照样答得上来, 刚启动的看板要去读它, 就读不出来了
    assert_eq!(bench.cache.execute("UPDATE days SET payload = x'00'").unwrap(), 1);
    assert_eq!(engine.day_totals(day(), false).unwrap(), Some(totals.clone()));
    assert_eq!(engine.day_totals(day(), true).unwrap(), Some(totals.clone()));
    let fresh = bench.engine_every(3600);
    assert_eq!(fresh.day_totals(day(), false).unwrap(), None); // 没算过, 又不让算
    assert!(fresh.day_totals(day(), true).is_err());

    // 有一轮重新拉过(成交变成 200 份): 数据变了, 记着的作废, 要重新算
    let bigger = Trade { shares: "200", ..Trade::default() };
    settle_events_every(&bench.cache, first, round_events(first, &bigger), 3600);
    assert_eq!(engine.day_totals(day(), false).unwrap(), None);
    let again = engine.day_totals(day(), true).unwrap().unwrap();
    assert_ne!(again.signature, totals.signature);
    assert!(again.fees > totals.fees && again.volume > totals.volume, "{again:?}");
    assert_eq!(again, added_up(&engine, day()));
    assert_eq!(fresh.day_totals(day(), true).unwrap(), Some(again)); // 新存的汇总是好的
}

#[test]
fn days_not_counted_yet_come_in_later_requests() {
    let board = Board::offline("totals-pending");
    // 12 月 3 日有两轮(Kit 里的), 再给 1 天前、3 天前各一轮; 2 天前、4 天前没有数据
    settle(&board.bench.cache, MIDNIGHT - 86400, &Trade::default());
    settle(&board.bench.cache, MIDNIGHT - 3 * 86400, &Trade { shares: "10", ..Trade::default() });
    let dates: Vec<String> = (0..5).rev().map(|back| days_ago(back).to_string()).collect();
    let pending = |reply: &Value| -> Vec<bool> { reply["days"].as_array().unwrap().iter().map(|day| day["pending"] == true).collect() };
    let listed = |reply: &Value| -> Vec<String> { reply["days"].as_array().unwrap().iter().map(|day| day["date"].as_str().unwrap().to_string()).collect() };

    // 一点时间都不给: 每次请求只算最近的一天(没算过的), 别的留着下次
    let reply = board.app.totals(day(), 5, 0.0).unwrap();
    assert_eq!(json!([reply["end"], reply["pending"]]), json!(["2026-12-03", 2]));
    assert_eq!(listed(&reply), dates); // 从早到晚
    assert_eq!(pending(&reply), [false, true, false, true, false]);
    assert_eq!(reply["days"][1], json!({"date": days_ago(3).to_string(), "pending": true}));
    assert_eq!(json!([reply["days"][4]["settled"], reply["days"][4]["accounts"]]), json!([2, 2]));
    assert_eq!(json!([reply["days"][0]["settled"], reply["days"][0]["pnl"], reply["days"][2]["slots"]]), json!([0, 0, 288]));

    let reply = board.app.totals(day(), 5, 0.0).unwrap();
    assert_eq!((reply["pending"].clone(), pending(&reply)), (json!(1), vec![false, true, false, false, false]));
    assert_eq!(reply["days"][3]["settled"], 1);
    let reply = board.app.totals(day(), 5, 0.0).unwrap();
    assert_eq!((reply["pending"].clone(), pending(&reply)), (json!(0), vec![false; 5]));
    let expected: Vec<Value> = (0..5).rev().map(|back| added_up(&board.app.engine, days_ago(back)).json(days_ago(back))).collect();
    assert_eq!(reply["days"], json!(expected));

    // 时间够的话一次就都算完
    let other = Board::offline("totals-at-once");
    settle(&other.bench.cache, MIDNIGHT - 86400, &Trade::default());
    let reply = other.app.totals(day(), 3, 60.0).unwrap();
    assert_eq!(json!([reply["pending"], reply["days"][1]["settled"], reply["days"][2]["settled"]]), json!([0, 1, 2]));
}

#[test]
fn a_day_that_cannot_be_read_does_not_spoil_the_others() {
    let board = Board::offline("totals-broken");
    let yesterday = MIDNIGHT - 86400;
    settle(&board.bench.cache, yesterday, &Trade::default());
    let sql = format!("UPDATE rounds SET data = x'00' WHERE series = '{SERIES}' AND start = {yesterday}");
    assert_eq!(board.bench.cache.execute(&sql).unwrap(), 1);
    let reply = board.get_json("/api/totals?end=2026-12-03&days=3");
    assert_eq!(reply["pending"], 0);
    assert_eq!(reply["days"][1], json!({"date": "2026-12-02", "error": "这一天的数据读不出来, 详情见运行窗口"}));
    assert_eq!(json!([reply["days"][0]["settled"], reply["days"][2]["settled"]]), json!([0, 2]));
    // 出错的细节只记在运行窗口里
    let said = board.lines.joined();
    assert!(said.contains("[注意] 有 1 天的合计算不出来, 比如 2026-12-02: "), "{said}");
    assert_eq!(board.lines.all().len(), 1, "{said}");
}

#[test]
fn totals_endpoint_checks_its_parameters() {
    let board = Board::offline("totals-http");
    let reply = board.get_json("/api/totals?end=2026-12-03&days=3");
    let engine = &board.app.engine;
    let expected: Vec<Value> = (0..3).rev().map(|back| added_up(engine, days_ago(back)).json(days_ago(back))).collect();
    let fields = ["rounds", "volume", "fees", "accounts", "events", "up", "down", "pre"];
    assert_eq!(reply, json!({"end": "2026-12-03", "days": expected, "pending": 0, "hourFields": fields}));
    assert_eq!(reply["days"][2]["accounts"], 2);

    // 最多 60 天; 明天(时区不同, 别处可能已经到了)也可以
    assert_eq!(board.get_json("/api/totals?end=2026-12-03&days=60")["days"].as_array().unwrap().len(), 60);
    assert_eq!(board.get_json("/api/totals?end=2026-12-04&days=1")["days"][0]["settled"], 0);

    let days_wrong = "days 应当是 1 ~ 60 天";
    let cases = [
        ("/api/totals?end=2026-12-03", days_wrong),
        ("/api/totals?end=2026-12-03&days=0", days_wrong),
        ("/api/totals?end=2026-12-03&days=61", days_wrong),
        ("/api/totals?end=2026-12-03&days=-3", days_wrong),
        ("/api/totals?end=2026-12-03&days=abc", days_wrong),
        ("/api/totals?end=2026-12-03&days=3.5", days_wrong),
        ("/api/totals?end=2026-12-03&days=99999999999999999999", days_wrong),
        ("/api/totals?end=2026-12-05&days=3", "这一天还没到"),
        ("/api/totals?end=9999-12-31&days=3", "日期超出范围: 9999-12-31"),
        ("/api/totals?end=0001-01-01&days=3", "日期超出范围: 0001-01-01"),
        ("/api/totals?end=1999-12-31&days=3", "日期超出范围: 1999-12-31"),
        ("/api/totals?days=3", "日期要写成 YYYY-MM-DD"),
        ("/api/totals?end=2026-12-03%0A&days=3", "日期要写成 YYYY-MM-DD"),
        ("/api/totals?end=12/03/2026&days=3", "日期要写成 YYYY-MM-DD"),
    ];
    for (path, message) in cases {
        let answer = board.ask("GET", path).expect(400);
        assert_eq!(answer["error"].as_str().unwrap_or_default(), message, "{path}");
    }
    // 往前数到了 2000 年以前也没关系(只有 end 要在范围里)
    assert_eq!(board.get_json("/api/totals?end=2000-01-02&days=5")["days"][0]["date"], "1999-12-29");
    assert_eq!(board.post("/api/totals?end=2026-12-03&days=3", &json!({})).send().status, 404);
}

#[test]
fn overall_gzip_caches_validates_day_infos_and_matches_single_address() {
    let board = Board::offline("overall-gzip-cache");
    let first = board.app.overall_gzip(&OverallSpan::days(day(), 3), 60.0).unwrap();
    let second = board.app.overall_gzip(&OverallSpan::days(day(), 3), 60.0).unwrap();
    assert!(std::sync::Arc::ptr_eq(&first, &second), "同一份汇总应当直接命中 gzip 缓存");

    let decoded: Value = serde_json::from_slice(&crate::web::gunzip(&first).unwrap()).unwrap();
    let rows = decoded["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);

    // 单地址 O(N) 名次和未过滤总榜排出来的名次完全一致
    for target in [ME, OTHER] {
        let single = board.app.overall(&OverallSpan::days(day(), 3), Some(target), 60.0).unwrap();
        let expected_pnl_rank = rows
            .iter()
            .position(|row| row[0].as_str().unwrap().eq_ignore_ascii_case(target))
            .map(|idx| idx + 1)
            .unwrap();
        let mut by_vol = rows.clone();
        by_vol.sort_by(|a, b| {
            b[2].as_i64()
                .unwrap()
                .cmp(&a[2].as_i64().unwrap())
                .then(b[1].as_i64().unwrap().cmp(&a[1].as_i64().unwrap()))
                .then_with(|| a[0].as_str().unwrap().cmp(b[0].as_str().unwrap()))
        });
        let expected_vol_rank = by_vol
            .iter()
            .position(|row| row[0].as_str().unwrap().eq_ignore_ascii_case(target))
            .map(|idx| idx + 1)
            .unwrap();
        assert_eq!(single["rank"], json!(expected_pnl_rank), "{target} pnl rank");
        assert_eq!(single["volumeRank"], json!(expected_vol_rank), "{target} volume rank");
        assert_eq!(single["rows"][0], rows[expected_pnl_rank - 1]);
    }

    // 新结算一轮后, batched day_infos 签名变化使缓存失效并重新计算
    settle(&board.bench.cache, MIDNIGHT + 600, &Trade::default());
    // 先走单地址 overall(预热共享 OverallIndex), 再查未知地址和 overall_gzip, 均应拿到新轮次数据且一致
    let single_after = board.app.overall(&OverallSpan::days(day(), 3), Some(ME), 60.0).unwrap();
    assert_eq!(single_after["markets"][0]["settled"], json!(3));
    assert_eq!(single_after["rows"].as_array().unwrap().len(), 1);
    assert_eq!(single_after["daily"].as_array().unwrap().len(), 3);
    let absent = board.app.overall(&OverallSpan::days(day(), 3), Some("0x000000000000000000000000000000000000dead"), 60.0).unwrap();
    assert_eq!(absent["rows"], json!([]));
    assert_eq!(absent["rank"], Value::Null);
    assert_eq!(absent["daily"].as_array().unwrap().len(), 3);

    let third = board.app.overall_gzip(&OverallSpan::days(day(), 3), 60.0).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&second, &third), "新结算轮次后签名改变, 不得返回旧缓存");
    let fourth = board.app.overall_gzip(&OverallSpan::days(day(), 3), 60.0).unwrap();
    assert!(std::sync::Arc::ptr_eq(&third, &fourth), "再次请求应命中刚写入的 gzip 缓存");
    let updated: Value = serde_json::from_slice(&crate::web::gunzip(&third).unwrap()).unwrap();
    assert_eq!(updated["markets"][0]["settled"], json!(3));
    assert_eq!(updated["rows"][0], single_after["rows"][0]);
}

