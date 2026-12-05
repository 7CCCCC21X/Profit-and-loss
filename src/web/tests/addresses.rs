//! 导出"这几天出现过的全部地址"(/api/addresses): 同一个地址只算一次、带着 API 用户标记、各种计数、
//! 某一天读不出来不连累别的日子、接口参数。全部是编出来的地址。

use std::collections::BTreeMap;

use jiff::civil::Date;
use serde_json::{json, Value};

use super::site::{pick, unzip, Board};
use super::support::*;
use crate::clock::shift_date;
use crate::web::flags::{FLAG_NO, FLAG_NONE, FLAG_YES};

/// 12 月 3 日往前数几天。
fn days_ago(days: i64) -> Date {
    shift_date(day(), -days).unwrap()
}

/// 一轮里 `buyer` 吃单买入, 对手 OTHER 挂单卖出。
fn bought(buyer: &'static str) -> Trade {
    Trade { buyer, ..Trade::default() }
}

/// 照着每一天的榜单(/api/day 那一份, 和导出走的不是同一条路)自己加一遍: 小写地址 -> [写法, 几天, 轮数, 盈亏, 最近一天]。
fn added_up(board: &Board, dates: &[Date]) -> BTreeMap<String, Value> {
    let mut seen: BTreeMap<String, Value> = BTreeMap::new();
    for &date in dates {
        let data = board.app.engine.day_data(date).unwrap();
        for line in data["rows"].as_array().unwrap() {
            let address = line[row("address")].as_str().unwrap();
            let (rounds, pnl) = (line[row("rounds")].as_i64().unwrap(), line[row("pnl")].as_i64().unwrap());
            let entry = seen.entry(address.to_lowercase()).or_insert_with(|| json!([address, 0, 0, 0, date.to_string()]));
            entry[1] = json!(entry[1].as_i64().unwrap() + 1);
            entry[2] = json!(entry[2].as_i64().unwrap() + rounds);
            entry[3] = json!(entry[3].as_i64().unwrap() + pnl);
            entry[4] = json!(entry[4].as_str().unwrap().max(date.to_string().as_str()));
        }
    }
    seen
}

/// 回答里每一行去掉标记那一列, 按小写地址排好: 好和 `added_up` 比。
fn without_flags(reply: &Value) -> BTreeMap<String, Value> {
    let rows = reply["rows"].as_array().unwrap();
    rows.iter().map(|line| (line[0].as_str().unwrap().to_lowercase(), json!([line[0], line[2], line[3], line[4], line[5]]))).collect()
}

/// 回答里各行的地址, 照回答的顺序。
fn order(reply: &Value) -> Vec<String> {
    reply["rows"].as_array().unwrap().iter().map(|line| line[0].as_str().unwrap().to_lowercase()).collect()
}

/// 三天有数据: 12 月 3 日两轮(Kit 里的: ME 买、OTHER 卖), 12 月 2 日一轮(ME2 买), 11 月 30 日三轮(OTHER2、ME2、STRANGER 各买一轮)。
/// 每一轮的对手都是 OTHER。
fn three_days(name: &str) -> Board {
    let board = Board::offline(name);
    let cache = &board.bench.cache;
    settle(cache, MIDNIGHT - 86400, &bought(ME2));
    let early = MIDNIGHT - 3 * 86400;
    settle(cache, early, &bought(OTHER2));
    settle(cache, early + 300, &bought(ME2));
    settle(cache, early + 600, &bought(STRANGER));
    board
}

#[test]
fn every_address_is_counted_once_with_its_flag() {
    let board = three_days("addresses-once");
    let now = board.bench.clock.get();
    // 查过的: ME 是 API 用户, ME2 不是(大写着存进去的也认), STRANGER 平台上查不到; 不在这几天里的地址不算
    let outsider = "0xf6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6";
    let flags = [(ME.to_string(), FLAG_YES), (recased(ME2), FLAG_NO), (STRANGER.to_string(), FLAG_NONE), (outsider.to_string(), FLAG_YES)];
    board.bench.cache.save_flags(&flags, "import", now).unwrap();

    let reply = board.get_json("/api/addresses?end=2026-12-03&days=7");
    let dates: Vec<Date> = (0..7).map(days_ago).collect();
    let fields = ["address", "flag", "days", "rounds", "pnl", "last"];
    let head = ["end", "days", "counted", "failed", "total", "api", "human", "none", "unknown", "fields"];
    assert_eq!(pick(&reply, &head), json!(["2026-12-03", 7, 3, [], 5, 1, 1, 1, 2, fields]));
    assert_eq!(without_flags(&reply), added_up(&board, &dates));

    // 参与轮数多的在前; 一样多的, 最近出现的在前; 再一样的按地址
    let lower = |address: &str| address.to_lowercase();
    assert_eq!(order(&reply), [lower(OTHER), lower(ME), lower(ME2), lower(OTHER2), lower(STRANGER)]);
    let rows = &reply["rows"];
    assert_eq!(rows[0], json!([OTHER, null, 3, 6, rows[0][4], "2026-12-03"])); // OTHER 三天都在, 每一轮都是它卖的
    assert_eq!(json!([rows[1][1], rows[1][2], rows[1][3], rows[1][5]]), json!([FLAG_YES, 1, 2, "2026-12-03"]));
    assert_eq!(json!([rows[2][1], rows[2][2], rows[2][3], rows[2][5]]), json!([FLAG_NO, 2, 2, "2026-12-02"])); // 两天各一轮
    assert_eq!(json!([rows[3][1], rows[4][1], rows[4][5]]), json!([null, FLAG_NONE, "2026-11-30"]));
    let pnl: i64 = rows.as_array().unwrap().iter().map(|line| line[4].as_i64().unwrap()).sum();
    let totals: i64 = dates.iter().map(|&date| board.app.engine.day_totals(date, true).unwrap().map_or(0, |totals| totals.pnl)).sum();
    assert_eq!(pnl, totals); // 和每天合计(手续费那张卡片用的)对得上

    // 只看一天、换一个结束日期; 不写 end 就是今天
    let today = board.get_json("/api/addresses?days=1");
    assert_eq!(pick(&today, &["end", "days", "counted", "total", "api", "unknown"]), json!(["2026-12-03", 1, 1, 2, 1, 1]));
    assert_eq!(order(&today), [lower(ME), lower(OTHER)]); // 都是两轮、都是今天: 按地址
    let before = board.get_json("/api/addresses?end=2026-12-02&days=2");
    assert_eq!(pick(&before, &["end", "counted", "total", "human", "unknown"]), json!(["2026-12-02", 1, 2, 1, 1]));
    assert_eq!(without_flags(&before), added_up(&board, &[days_ago(1), days_ago(2)]));
    // 一天数据都没有的日子: 什么都不列
    let empty = board.get_json("/api/addresses?end=2026-11-29&days=10");
    assert_eq!(pick(&empty, &["counted", "total", "api", "human", "none", "unknown", "rows"]), json!([0, 0, 0, 0, 0, 0, []]));

    // 后来又查了一回(浏览器里查的): 标记跟着变
    board.bench.cache.save_flags(&[(OTHER, FLAG_YES), (ME, FLAG_NO)], "browser", now).unwrap();
    let again = board.get_json("/api/addresses?end=2026-12-03&days=7");
    assert_eq!(pick(&again, &["total", "api", "human", "none", "unknown"]), json!([5, 1, 2, 1, 1]));
    assert_eq!(json!([again["rows"][0][1], again["rows"][1][1]]), json!([FLAG_YES, FLAG_NO]));
    assert!(board.lines.all().is_empty(), "{}", board.lines.joined());
}

#[test]
fn a_day_that_cannot_be_read_does_not_spoil_the_others() {
    let board = three_days("addresses-broken");
    let yesterday = MIDNIGHT - 86400;
    let sql = format!("UPDATE rounds SET data = x'00' WHERE series = '{SERIES}' AND start = {yesterday}");
    assert_eq!(board.bench.cache.execute(&sql).unwrap(), 1);
    let reply = board.get_json("/api/addresses?end=2026-12-03&days=7");
    let failed = json!([{"date": "2026-12-02", "error": "这一天的数据读不出来, 详情见运行窗口"}]);
    assert_eq!(pick(&reply, &["counted", "failed", "total"]), json!([2, failed, 5]));
    assert_eq!(without_flags(&reply), added_up(&board, &[days_ago(0), days_ago(3)]));
    assert_eq!(reply["rows"][2], json!([ME2, null, 1, 1, reply["rows"][2][4], "2026-11-30"])); // ME2 只剩 11 月 30 日那一天
    // 出错的细节只记在运行窗口里
    let said = board.lines.joined();
    assert!(said.contains("[注意] 导出地址时有 1 天的数据读不出来, 比如 2026-12-02: "), "{said}");
    assert_eq!(board.lines.all().len(), 1, "{said}");
}

#[test]
fn addresses_endpoint_checks_its_parameters() {
    let board = three_days("addresses-http");
    // 最多 120 天; 明天(时区不同, 别处可能已经到了)也可以
    assert_eq!(pick(&board.get_json("/api/addresses?end=2026-12-03&days=120"), &["days", "counted", "total"]), json!([120, 3, 5]));
    assert_eq!(pick(&board.get_json("/api/addresses?end=2026-12-04&days=2"), &["end", "counted", "total"]), json!(["2026-12-04", 1, 2]));
    // 往前数到了 2000 年以前也没关系(只有 end 要在范围里)
    assert_eq!(pick(&board.get_json("/api/addresses?end=2000-01-02&days=5"), &["counted", "failed", "total"]), json!([0, [], 0]));

    let days_wrong = "days 应当是 1 ~ 120 天";
    let cases = [
        ("/api/addresses?end=2026-12-03", days_wrong),
        ("/api/addresses", days_wrong),
        ("/api/addresses?end=2026-12-03&days=0", days_wrong),
        ("/api/addresses?end=2026-12-03&days=121", days_wrong),
        ("/api/addresses?end=2026-12-03&days=-3", days_wrong),
        ("/api/addresses?end=2026-12-03&days=abc", days_wrong),
        ("/api/addresses?end=2026-12-03&days=3.5", days_wrong),
        ("/api/addresses?end=2026-12-03&days=99999999999999999999", days_wrong),
        ("/api/addresses?end=2026-12-05&days=3", "这一天还没到"),
        ("/api/addresses?end=9999-12-31&days=3", "日期超出范围: 9999-12-31"),
        ("/api/addresses?end=1999-12-31&days=3", "日期超出范围: 1999-12-31"),
        ("/api/addresses?end=2026-12-03%0A&days=3", "日期要写成 YYYY-MM-DD"),
        ("/api/addresses?end=12/03/2026&days=3", "日期要写成 YYYY-MM-DD"),
    ];
    for (path, message) in cases {
        let answer = board.ask("GET", path).expect(400);
        assert_eq!(answer["error"].as_str().unwrap_or_default(), message, "{path}");
    }
    assert_eq!(board.post("/api/addresses?days=3", &json!({})).send().status, 404);

    // 浏览器要压缩的就压缩(十几万个地址的时候能小一半多): 12 月 1 日再来 20 个各买一轮的, 回答就超过 1 KB 了
    let spot = MIDNIGHT - 2 * 86400;
    for index in 0..20 {
        let (start, buyer) = (spot + index * 300, format!("0x{:040x}", index + 1));
        let market = make_market(market_id_of(start), start, Some("Up"));
        settle_events(&board.bench.cache, start, vec![taker_buy_at(market, &buyer, UP, "100", "0.5", &iso(start + 60))]);
    }
    assert_eq!(pick(&board.get_json("/api/addresses?end=2026-12-03&days=7"), &["counted", "total", "unknown"]), json!([4, 25, 25]));
    let packed = board.ask("GET", "/api/addresses?end=2026-12-03&days=7").header("Accept-Encoding", "gzip").send();
    assert_eq!((packed.status, packed.header("Content-Encoding")), (200, Some("gzip")));
    let plain: Value = serde_json::from_slice(&unzip(&packed.body)).unwrap();
    assert_eq!(plain, board.get_json("/api/addresses?end=2026-12-03&days=7"));
}
