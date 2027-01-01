//! 策略页用的各轮概况(/api/rounds): 从一天的汇总里挑出那几项、不带地址、算过的记住、一次算不完下次接着算、接口参数。

use serde_json::{json, Value};

use super::site::{each, Board, Kit};
use super::support::*;
use crate::clock::shift_date;
use crate::rounds::{RoundResult, State};
use crate::web::engine::{Engine, PATTERN_FIELDS};
use jiff::civil::Date;

/// 12 月 3 日往前数几天。
fn days_ago(days: i64) -> Date {
    shift_date(day(), -days).unwrap()
}

/// 照着这一天的汇总(排行榜那份), 把每一轮的 PATTERN_FIELDS 那几项挑出来(应当和 day_rounds 给的一样)。
fn picked(engine: &Engine, day: Date) -> Value {
    let data = engine.day_data(day).unwrap();
    let rounds: Vec<Value> = data["rounds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| Value::Array(PATTERN_FIELDS.iter().map(|name| line[round(name)].clone()).collect()))
        .collect();
    json!({
        "date": day.to_string(), "utcOffset": data["utcOffset"], "interval": data["interval"], "slots": data["slots"],
        "settled": data["settled"], "missing": data["missing"].as_array().unwrap().len(), "complete": data["complete"], "rounds": rounds,
    })
}

#[test]
fn day_rounds_pick_the_columns_the_strategy_page_needs() {
    let bench = Bench::new("patterns-pick");
    settle(&bench.cache, MIDNIGHT, &Trade::default()); // Up 赢
    settle(&bench.cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), ..Trade::default() });
    settle(&bench.cache, MIDNIGHT + 900, &Trade { buyer: ME2, outcome: DOWN, price: "0.4", ..Trade::default() });
    let engine = bench.engine();
    let rounds = engine.day_rounds(day(), true).unwrap().expect("让算就应当算出来");
    let text = rounds.json_text(day());
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(reply, picked(&engine, day()));
    assert_eq!(json!([reply["settled"], reply["slots"], reply["interval"], reply["utcOffset"], reply["complete"]]), json!([3, 288, 300, 28800, false]));
    let starts: Vec<i64> = reply["rounds"].as_array().unwrap().iter().map(|line| line[0].as_i64().unwrap()).collect();
    assert_eq!(starts, [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 900], "从早到晚, 没开出来、没结算的轮次不在里面");
    let wins: Vec<Value> = reply["rounds"].as_array().unwrap().iter().map(|line| line[1].clone()).collect();
    assert_eq!(wins, [json!(0), json!(1), json!(0)]);
    // 每一轮的价格走势是开盘前 + 十格, 每格的成交额也是十一格
    let first = &reply["rounds"][0];
    assert_eq!((first[5].as_array().unwrap().len(), first[6].as_array().unwrap().len()), (11, 11));
    assert!(!text.contains("0x"), "不带任何地址: {text}");
    // 算过而且没有新数据: 不让算也拿得到; 有新的一轮结算了, 记着的作废
    assert_eq!(engine.day_rounds(day(), false).unwrap().unwrap().json_text(day()), text);
    settle(&bench.cache, MIDNIGHT + 1200, &Trade::default());
    assert!(engine.day_rounds(day(), false).unwrap().is_none());
    let again = engine.day_rounds(day(), true).unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&again.json_text(day())).unwrap()["settled"], 4);

    // 一轮都没结算的日子: 不用算, 没有轮次
    let empty = engine.day_rounds(days_ago(4), false).unwrap().expect("没有数据的日子不用算");
    assert_eq!(
        serde_json::from_str::<Value>(&empty.json_text(days_ago(4))).unwrap(),
        json!({"date": "2026-11-29", "utcOffset": 28800, "interval": 300, "slots": 288, "settled": 0, "missing": 0, "complete": false, "rounds": []})
    );
}

#[test]
fn rounds_not_counted_yet_come_in_later_requests() {
    let board = Board::offline("patterns-pending");
    // 12 月 3 日有两轮(Kit 里的), 再给 1 天前、3 天前各一轮; 2 天前、4 天前没有数据
    settle(&board.bench.cache, MIDNIGHT - 86400, &Trade::default());
    settle(&board.bench.cache, MIDNIGHT - 3 * 86400, &Trade { shares: "10", ..Trade::default() });
    let ask = |wait: f64| -> Value { serde_json::from_slice(&board.app.round_days(day(), 5, wait).unwrap()).unwrap() };
    let pending = |reply: &Value| -> Vec<bool> { reply["days"].as_array().unwrap().iter().map(|day| day["pending"] == true).collect() };
    let dates: Vec<Value> = (0..5).rev().map(|back| json!(days_ago(back).to_string())).collect();

    // 一点时间都不给: 每次请求只算最近的一天(没算过的), 别的留着下次
    let reply = ask(0.0);
    assert_eq!(json!([reply["end"], reply["pending"], reply["fields"]]), json!(["2026-12-03", 2, PATTERN_FIELDS]));
    let listed: Vec<Value> = reply["days"].as_array().unwrap().iter().map(|day| day["date"].clone()).collect();
    assert_eq!(listed, dates, "从早到晚");
    assert_eq!(pending(&reply), [false, true, false, true, false]);
    assert_eq!(reply["days"][1], json!({"date": days_ago(3).to_string(), "pending": true}));
    assert_eq!(reply["days"][4]["rounds"].as_array().unwrap().len(), 2);
    assert_eq!(json!([reply["days"][0]["settled"], reply["days"][0]["rounds"]]), json!([0, []]));

    let reply = ask(0.0);
    assert_eq!((reply["pending"].clone(), pending(&reply)), (json!(1), vec![false, true, false, false, false]));
    let reply = ask(0.0);
    assert_eq!((reply["pending"].clone(), pending(&reply)), (json!(0), vec![false; 5]));
    let expected: Vec<Value> = (0..5).rev().map(|back| picked(&board.app.engine, days_ago(back))).collect();
    assert_eq!(reply["days"], json!(expected));
    // 时间够的话一次就都算完
    let other = Board::offline("patterns-at-once");
    settle(&other.bench.cache, MIDNIGHT - 86400, &Trade::default());
    let reply: Value = serde_json::from_slice(&other.app.round_days(day(), 3, 60.0).unwrap()).unwrap();
    assert_eq!(json!([reply["pending"], reply["days"][1]["settled"], reply["days"][2]["settled"]]), json!([0, 1, 2]));
}

#[test]
fn a_day_that_cannot_be_read_does_not_spoil_the_other_days() {
    let board = Board::offline("patterns-broken");
    let yesterday = MIDNIGHT - 86400;
    settle(&board.bench.cache, yesterday, &Trade::default());
    let sql = format!("UPDATE rounds SET data = x'00' WHERE series = '{SERIES}' AND start = {yesterday}");
    assert_eq!(board.bench.cache.execute(&sql).unwrap(), 1);
    let reply = board.get_json("/api/rounds?end=2026-12-03&days=3");
    assert_eq!(reply["pending"], 0);
    assert_eq!(reply["days"][1], json!({"date": "2026-12-02", "error": "这一天的数据读不出来, 详情见运行窗口"}));
    assert_eq!(json!([reply["days"][0]["settled"], reply["days"][2]["settled"]]), json!([0, 2]));
    let said = board.lines.joined();
    assert!(said.contains("[注意] 有 1 天的轮次概况读不出来, 比如 2026-12-02: "), "{said}");
    assert_eq!(board.lines.all().len(), 1, "{said}");
}

/// 近 24 小时的各轮概况(策略页选"近 24H"): 和近 24 小时排行榜是同样几轮, 跨着零点也连着; 不分天, 只有一份; 写着起止时间。
/// 休市没开出来的轮次另外数(missing), 算"应有几轮"时去掉。
#[test]
fn rounds_of_the_last_24_hours_are_the_ones_on_the_board() {
    let board = Board::offline("patterns-hours");
    let (noon, day) = (MIDNIGHT + 12 * 3600, 24 * 3600);
    let cache = &board.bench.cache;
    settle(cache, noon - day - 300, &Trade::default()); // 太早
    settle(cache, noon - day, &Trade { winner: Some("Down"), ..Trade::default() });
    settle(cache, MIDNIGHT - 300, &Trade { winner: Some("tie"), ..Trade::default() });
    settle(cache, noon - 300, &Trade { shares: "7", ..Trade::default() });
    settle(cache, noon, &Trade::default()); // 还没收盘
    cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 600, State::Missing), (MIDNIGHT + 1000) as f64).unwrap();
    let check = |first: i64, starts: Value, missing: i64| {
        let reply = board.get_json("/api/rounds?hours=24");
        let recent = board.get_json("/api/recent?hours=24");
        let rounds: Vec<Value> = recent["rounds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| Value::Array(PATTERN_FIELDS.iter().map(|name| line[round(name)].clone()).collect()))
            .collect();
        let today = board.app.engine.today().to_string();
        let one = json!({
            "date": today, "utcOffset": 28800, "interval": 300, "slots": 288, "settled": rounds.len(), "missing": missing, "complete": recent["complete"],
            "rounds": rounds,
        });
        assert_eq!(reply, json!({"hours": 24, "first": first, "until": first + day, "fields": PATTERN_FIELDS, "pending": 0, "days": [one]}));
        assert_eq!(each(&reply["days"][0]["rounds"], |line| line[0].clone()), starts);
        assert!(!reply.to_string().contains("0x"), "不带任何地址");
    };
    check(noon - day, json!([noon - day, MIDNIGHT - 300, MIDNIGHT, MIDNIGHT + 300, noon - 300]), 1);
    // 又过了一轮: 往前挪一格
    board.bench.clock.advance(300.0);
    check(noon + 300 - day, json!([MIDNIGHT - 300, MIDNIGHT, MIDNIGHT + 300, noon - 300, noon]), 1);
    // 看整天的不变
    assert_eq!(board.get_json("/api/rounds?end=2026-12-03&days=1")["days"][0]["settled"], 4);

    // 这一段里一轮都没结算: 空的一份, 不是出错
    let quiet = Kit::new("patterns-hours-empty");
    quiet.bench.cache.delete_rounds(SERIES, &[MIDNIGHT, MIDNIGHT + 300]).unwrap();
    let reply = quiet.open().get_json("/api/rounds?hours=24");
    assert_eq!(json!([reply["first"], reply["days"][0]["settled"], reply["days"][0]["rounds"], reply["days"][0]["slots"]]), json!([noon - day, 0, [], 288]));
}

#[test]
fn rounds_endpoint_checks_its_parameters() {
    let board = Board::offline("patterns-http");
    let reply = board.get_json("/api/rounds?end=2026-12-03&days=3");
    let engine = &board.app.engine;
    let expected: Vec<Value> = (0..3).rev().map(|back| picked(engine, days_ago(back))).collect();
    assert_eq!(reply, json!({"end": "2026-12-03", "fields": PATTERN_FIELDS, "pending": 0, "days": expected}));
    assert_eq!(reply["days"][2]["rounds"].as_array().unwrap().len(), 2);
    // 最多 60 天; 明天(时区不同, 别处可能已经到了)也可以
    assert_eq!(board.get_json("/api/rounds?end=2026-12-03&days=60")["days"].as_array().unwrap().len(), 60);
    assert_eq!(board.get_json("/api/rounds?end=2026-12-04&days=1")["days"][0]["settled"], 0);
    let days_wrong = "days 应当是 1 ~ 60 天";
    let cases = [
        ("/api/rounds?end=2026-12-03", days_wrong),
        ("/api/rounds?end=2026-12-03&days=0", days_wrong),
        ("/api/rounds?end=2026-12-03&days=61", days_wrong),
        ("/api/rounds?end=2026-12-03&days=abc", days_wrong),
        ("/api/rounds?end=2026-12-05&days=3", "这一天还没到"),
        ("/api/rounds?end=9999-12-31&days=3", "日期超出范围: 9999-12-31"),
        ("/api/rounds?days=3", "日期要写成 YYYY-MM-DD"),
        ("/api/rounds?end=12/03/2026&days=3", "日期要写成 YYYY-MM-DD"),
        ("/api/rounds?hours=0", "hours 应当是 1 ~ 48 小时"),
        ("/api/rounds?hours=49&end=2026-12-03&days=3", "hours 应当是 1 ~ 48 小时"),
        ("/api/rounds?hours=x", "hours 应当是 1 ~ 48 小时"),
    ];
    for (path, message) in cases {
        let answer = board.ask("GET", path).expect(400);
        assert_eq!(answer["error"].as_str().unwrap_or_default(), message, "{path}");
    }
    assert_eq!(board.post("/api/rounds?end=2026-12-03&days=3", &json!({})).send().status, 404);
}
