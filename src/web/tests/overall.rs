//! 汇总页只要一部分(/api/overall 的 top、since): 前几名、合计、排第几, 都和从整份里算出来的一样; 手上的整份合上"那以后变了的",
//! 和重新要来的整份一模一样; 说不清变了什么的时候给整份。全是造的数据。

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::cli::Common;
use crate::rounds::fetch_round;
use crate::web::app::{MarketParts, OverallPart, OverallSpan};
use crate::web::engine::Engine;
use crate::web::gunzip;
use crate::web::lab::Lab;
use crate::web::overall::Top;

use super::site::*;

const QUARTER: &str = "btc-updown-15m";
const GOLD: &str = "xau-updown-15m";
const NOON: i64 = MIDNIGHT + 12 * 3600;

fn trader(number: i64) -> String {
    canonical(&format!("0x{:040x}", 0xabc000 + number))
}

/// 管三个市场的看板(第一个是 BTC 5 分钟, 另外两个都是 15 分钟一轮, 一个是 BTC、一个是黄金), 用同一份缓存。
fn three_markets(name: &str) -> Board {
    let mut kit = Kit::new(name);
    for series in [QUARTER, GOLD] {
        let common = Common {
            series: Some(series.into()),
            cache_dir: Some(kit.bench.dir.0.clone().into_os_string()),
            tz: shanghai().label,
            api_key: None,
            testnet: false,
            base_url: None,
            help: None,
        };
        kit.parts.more.push(MarketParts {
            engine: Arc::new(Engine::new(kit.bench.cache.clone(), series, shanghai(), 900, 0, kit.bench.clock.clock())),
            lab: Arc::new(Lab::new(common, false, kit.lines.log())),
            rebate_rate: rate(),
        });
    }
    kit.open()
}

/// 给一个市场结算一轮: 三到五个人各吃一笔单。谁买、买多少、谁赢都跟着 `salt` 变; 每隔几轮有两个人买得一模一样(盈亏、成交额都相同,
/// 先后靠地址分)。`salt` 到了 300, 每轮有一个只在这时候才来的新面孔。同一轮再来一次就是换了结果(重新核对过)。
fn deal(board: &Board, series: &str, interval: i64, start: i64, salt: i64) {
    let winner = ["Up", "Down", "Up", "Down", "tie"][(salt % 5) as usize];
    let market = make_market(market_id_of(start), start, Some(winner));
    let events = (0..3 + salt % 3)
        .map(|place| {
            let (shares, price) = if place == 1 && salt % 4 == 0 { (20 + salt % 7, 40) } else { (20 + salt % 7 + place * 5, 40 + place * 6) };
            let buyer = trader(if salt >= 300 && place == 2 { 40 + salt % 9 } else { (salt * 7 + place * 11) % 40 });
            taker_buy_at(market.clone(), &buyer, if place == 3 { DOWN } else { UP }, &shares.to_string(), &format!("0.{price}"), &iso(start + 30 + place * 20))
        })
        .collect();
    let mut result = fetch_round(&FakeApi::new().round(start, events), SERIES, start, &rate(), None, interval).unwrap();
    result.series = series.into();
    board.bench.cache.save_round(&result, (start + interval + 60) as f64).unwrap();
}

/// 三个市场从前天夜里到中午各结算了一些轮次。
pub(super) fn busy_board(name: &str) -> Board {
    let board = three_markets(name);
    for salt in 0..52 {
        deal(&board, SERIES, 300, NOON - 26 * 3600 + salt * 1800, salt);
    }
    for salt in 0..13 {
        deal(&board, QUARTER, 900, NOON - 26 * 3600 + salt * 7200, 100 + salt);
        deal(&board, GOLD, 900, NOON - 25 * 3600 + salt * 7200, 200 + salt * 3);
    }
    board
}

fn rows_of(reply: &Value) -> &Vec<Value> {
    reply["rows"].as_array().unwrap()
}

fn cell(row: &Value, at: usize) -> i64 {
    row[at].as_i64().unwrap()
}

fn same_address(left: &Value, right: &str) -> bool {
    left.as_str().unwrap().eq_ignore_ascii_case(right)
}

/// 整份里的一个地址, 只算选中的市场: (那一行, [盈亏, 成交额, 投入], 几个市场)。
type Line<'a> = (&'a Value, [i64; 3], usize);

fn lines<'a>(whole: &'a Value, keep: &dyn Fn(&Value) -> bool) -> Vec<Line<'a>> {
    rows_of(whole)
        .iter()
        .filter_map(|row| {
            let own: Vec<&Value> = row[9].as_array().unwrap().iter().filter(|item| keep(&whole["markets"][item[0].as_u64().unwrap() as usize])).collect();
            let sum = |at: usize| own.iter().map(|item| cell(item, at)).sum::<i64>();
            (!own.is_empty()).then(|| (row, [sum(1), sum(2), sum(9)], own.len()))
        })
        .collect()
}

/// 前几名、合计、某个地址排第几: 照哪种排法、多少门槛、哪些市场, 都和把整份拿来自己算的一样; 前几名里的每一行就是整份里的那一行。
#[test]
fn the_first_places_and_totals_agree_with_the_whole() {
    let board = busy_board("overall-top");
    let scopes: [(&str, &dyn Fn(&Value) -> bool); 6] = [
        ("", &|_| true),
        ("&interval=300", &|market| market["interval"] == 300),
        ("&interval=900", &|market| market["interval"] == 900),
        ("&group=commodity", &|market| market["group"] == "commodity"),
        ("&interval=900&group=crypto", &|market| market["interval"] == 900 && market["group"] == "crypto"),
        ("&group=asia", &|_| false),
    ];
    for span in ["hours=24", "end=2026-12-03&days=1", "end=2026-12-03&days=3"] {
        let whole = board.get_json(&format!("/api/overall?{span}"));
        assert!(whole["count"].as_u64().unwrap() > 35, "{span}: {}", whole["count"]);
        for (scope, keep) in &scopes {
            let all = lines(&whole, keep);
            let count = |test: &dyn Fn(&Line) -> bool| all.iter().filter(|line| test(line)).count();
            for (sort, dir, least, top) in [
                ("pnl", "desc", 0, 7), ("pnl", "asc", 0, 7), ("volume", "desc", 0, 3), ("volume", "asc", 30, 12), ("roi", "desc", 50, 9), ("roi", "asc", 0, 1),
                ("pnl", "desc", 0, 1000), ("roi", "desc", 100_000, 7), ("pnl", "asc", 25, 1),
            ] {
                let path = format!("/api/overall?{span}{scope}&sort={sort}&dir={dir}&least={least}&top={top}");
                let part = board.get_json(&path);
                let mut listed: Vec<&Line> = all.iter().filter(|(_, sums, _)| sums[1] >= least * 1_000_000).collect();
                let key = |line: &Line| match sort {
                    "pnl" => line.1[0] as f64,
                    "volume" => line.1[1] as f64,
                    _ => line.1[0] as f64 / line.1[2] as f64,
                };
                listed.sort_by(|left, right| {
                    let order = key(left).partial_cmp(&key(right)).unwrap();
                    (if dir == "asc" { order } else { order.reverse() }).then(right.1[0].cmp(&left.1[0])).then_with(|| left.0[0].as_str().cmp(&right.0[0].as_str()))
                });
                let wanted: Vec<&Value> = listed.iter().take(top).map(|line| line.0).collect();
                assert_eq!(part["rows"], json!(wanted), "{path}");
                let brief = json!({
                    "top": top, "accounts": all.len(), "ranked": listed.len(), "winners": count(&|line| line.1[0] > 0), "losers": count(&|line| line.1[0] < 0),
                    "several": count(&|line| line.2 > 1), "asked": null,
                });
                assert_eq!(part["brief"], brief, "{path}");
                // 别的都和整份一样(市场照旧是全部的, 页面自己挑); 多出来的只有 brief 和版本
                for (name, value) in whole.as_object().unwrap().iter().filter(|(name, _)| *name != "rows") {
                    assert_eq!(&part[name], value, "{path}: {name}");
                }
                let mut more: Vec<&String> = part.as_object().unwrap().keys().filter(|name| whole.get(name).is_none()).collect();
                more.sort();
                assert_eq!(more, ["brief", "version"], "{path}");
            }
            // 顺便要一个地址: 按总盈亏、按成交额各排第几, 它的那一行(不在前几名里也给); 在选中的市场里没有成交的只回它是谁
            for (row, sums, _) in lines(&whole, &|_| true) {
                let address = row[0].as_str().unwrap().to_uppercase().replace("0X", "0x");
                let asked = board.get_json(&format!("/api/overall?{span}{scope}&top=2&address={address}"))["brief"]["asked"].clone();
                let Some(me) = all.iter().find(|line| line.0[0] == row[0]) else {
                    assert_eq!(asked, json!({"address": address}), "{scope}");
                    continue;
                };
                let place = |first: usize, second: usize| {
                    1 + count(&|line| {
                        let order = (line.1[first], line.1[second]).cmp(&(me.1[first], me.1[second])).reverse();
                        order.then(line.0[0].as_str().cmp(&me.0[0].as_str())) == Ordering::Less
                    })
                };
                assert_eq!(asked, json!({"address": address, "rank": place(0, 1), "volumeRank": place(1, 0), "row": row}), "{span}{scope}");
                if scope.is_empty() {
                    assert_eq!((me.1, place(0, 1)), (sums, 1 + rows_of(&whole).iter().position(|other| other == row).unwrap()));
                }
            }
        }
        // 缺省: 全部市场、总盈亏多的在前
        assert_eq!(board.get_json(&format!("/api/overall?{span}&top=5"))["rows"], json!(rows_of(&whole)[..5]));
    }
}

/// 手上的整份(`held`)合上变了的(`delta`): 照接口文档写的做一遍(页面上的是 calc.mergeOverall, 见 page_overall.rs)。
fn merged(held: &Value, delta: &Value) -> Value {
    let mut rows: BTreeMap<String, (Value, BTreeMap<u64, Value>)> = rows_of(held)
        .iter()
        .map(|row| (row[0].as_str().unwrap().to_lowercase(), (row[0].clone(), row[9].as_array().unwrap().iter().map(|item| (item[0].as_u64().unwrap(), item.clone())).collect())))
        .collect();
    for address in delta["gone"].as_array().unwrap() {
        rows.remove(address.as_str().unwrap()); // 那以后才来、又走了的, 手上本来就没有
    }
    for change in rows_of(delta) {
        let entry = rows.entry(change[0].as_str().unwrap().to_lowercase()).or_default();
        entry.0 = change[0].clone();
        match change[2].as_array() {
            None => entry.1.clear(),
            Some(left) => {
                assert!(!entry.1.is_empty(), "手上没有的应当整行给: {change}");
                left.iter().for_each(|market| _ = entry.1.remove(&market.as_u64().unwrap()));
            }
        }
        entry.1.extend(change[1].as_array().unwrap().iter().map(|item| (item[0].as_u64().unwrap(), item.clone())));
    }
    let mut lines: Vec<Value> = rows
        .into_values()
        .map(|(address, markets)| {
            let mut items: Vec<Value> = markets.into_values().collect();
            items.sort_by_key(|item| (-cell(item, 1).abs(), cell(item, 0)));
            let sum = |at: usize| items.iter().map(|item| cell(item, at)).sum::<i64>();
            let last = items.iter().map(|item| cell(item, 10)).max().unwrap();
            json!([address, sum(1), sum(2), sum(3), sum(4), sum(5), sum(6), sum(7), sum(8), items, sum(9), last])
        })
        .collect();
    lines.sort_by(|left, right| (cell(right, 1), cell(right, 2)).cmp(&(cell(left, 1), cell(left, 2))).then_with(|| left[0].as_str().cmp(&right[0].as_str())));
    let mut whole = delta.clone();
    whole.as_object_mut().unwrap().retain(|name, _| name != "since" && name != "gone");
    whole["rows"] = json!(lines);
    whole
}

/// 带着版本的整份(手上什么都没有的时候页面就这样要)。
pub(super) fn fresh(board: &Board, span: &str) -> Value {
    let whole = board.get_json(&format!("/api/overall?{span}&since=0"));
    assert!(whole["version"].is_string() && whole.get("since").is_none() && whole.get("brief").is_none(), "{span}");
    whole
}

/// 一步一步往前走: 又结算了一轮、只挪了窗口、重新核对过的一轮换了结果、删掉了一轮(有的地址就此不在榜上, 后来又回来)。
/// 每走一步把 `seen` 叫一遍。
pub(super) fn walk(board: &Board, mut seen: impl FnMut(&str)) {
    let clock = &board.bench.clock;
    seen("开头");
    clock.advance(300.0);
    deal(board, SERIES, 300, NOON, 301);
    seen("中午那一轮结算了, 窗口往前挪了一格");
    deal(board, GOLD, 900, NOON - 900, 302);
    seen("黄金补了一轮, 窗口没动");
    deal(board, SERIES, 300, NOON, 309);
    seen("中午那一轮重新核对过, 换了结果");
    board.bench.cache.delete_rounds(SERIES, &[NOON]).unwrap();
    seen("中午那一轮没了");
    deal(board, SERIES, 300, NOON, 301);
    seen("中午那一轮又回来了");
    clock.advance(6.0 * 3600.0);
    seen("过了六个小时, 没有新的: 昨天的出去了一批");
    for step in 0..4 {
        deal(board, QUARTER, 900, NOON + 3600 * step, 400 + step);
        deal(board, SERIES, 300, NOON + 3600 * step + 600, 410 + step);
    }
    seen("后来又补上八轮");
    clock.advance(5.0 * 3600.0);
    seen("又过了五个小时");
}

/// 手上是哪一步的整份, 合上从那以后变了的, 都和现在的整份一模一样(各行、先后、每一格、各市场的概况); 近 24 小时、按天的都是。
/// 变了的比整份小: 没动的地址、没动的市场不给。
#[test]
fn what_changed_turns_an_old_copy_into_the_new_one() {
    for (name, span) in [("overall-since-hours", "hours=24"), ("overall-since-days", "end=2026-12-03&days=2")] {
        let board = busy_board(name);
        let mut held: Vec<(String, Value)> = Vec::new();
        let (mut moved, mut fresh_rows, mut back, mut partial, mut left, mut went) = (HashSet::new(), 0, 0, 0, 0, 0);
        walk(&board, |step| {
            let plain = board.get_json(&format!("/api/overall?{span}"));
            let now = fresh(&board, span);
            let mut stripped = now.clone();
            stripped.as_object_mut().unwrap().remove("version");
            assert_eq!(stripped, plain, "{span} {step}: 带版本的整份多的只有版本");
            for (then, old) in &held {
                let delta = board.get_json(&format!("/api/overall?{span}&since={}", old["version"].as_str().unwrap()));
                let note = format!("{span}: 从\"{then}\"到\"{step}\"");
                assert_eq!((&delta["since"], &delta["version"]), (&old["version"], &now["version"]), "{note}");
                assert_eq!(merged(old, &delta), now, "{note}");
                for row in rows_of(&delta) {
                    let was = rows_of(old).iter().find(|known| known[0] == row[0]);
                    match (row[2].as_array(), was) {
                        (None, was) => {
                            fresh_rows += usize::from(was.is_none());
                            back += usize::from(was.is_some()); // 走了又回来的: 手上那一行不能接着用, 也整行给
                        }
                        (Some(lost), Some(was)) => {
                            // 每一格都真的动过, 没有把没动的也塞进来(回到了原样的除外: 中间动过)
                            let now_row = rows_of(&now).iter().find(|known| known[0] == row[0]).unwrap();
                            partial += usize::from(row[1].as_array().unwrap().len() < now_row[9].as_array().unwrap().len());
                            left += lost.len();
                            moved.extend(row[1].as_array().unwrap().iter().filter(|item| !was[9].as_array().unwrap().contains(item)).map(|item| item[0].as_u64().unwrap()));
                        }
                        (Some(_), None) => panic!("{note}: 手上没有的地址应当整行给: {row}"),
                    }
                }
                let gone: HashSet<&str> = delta["gone"].as_array().unwrap().iter().map(|address| address.as_str().unwrap()).collect();
                assert!(rows_of(&now).iter().all(|row| !gone.contains(row[0].as_str().unwrap().to_lowercase().as_str())), "{note}: 走了的不会还在榜上");
                went += gone.len();
            }
            // 手上就是最新的: 什么都没变
            let same = board.get_json(&format!("/api/overall?{span}&since={}", now["version"].as_str().unwrap()));
            assert_eq!((&same["rows"], &same["gone"], merged(&now, &same)), (&json!([]), &json!([]), now.clone()), "{span} {step}");
            held.push((step.to_string(), now));
        });
        assert_eq!(held.len(), 9);
        assert!(fresh_rows > 0 && back > 0 && went > 0, "{span}: 新上榜的 {fresh_rows} 行, 走了又回来的 {back} 行, 走了的 {went} 个");
        assert!(partial > 20 && moved.len() == 3, "{span}: 只给了几格的 {partial} 行, 动过的市场 {moved:?}");
        if span == "hours=24" {
            assert!(left > 0, "窗口挪过去以后, 有的地址在某个市场里没有成交了");
        }
    }
}

/// 说不清从那以后变了什么的给整份: 乱写的版本、别的看板(重启以前)的、比现在还新的、另一段日期的; 榜上的人几乎都换过一遍以后
/// (不一直攒着走了的地址)另起一串, 以前的版本也不认了。
#[test]
fn an_unknown_version_gets_the_whole() {
    let board = busy_board("overall-unknown");
    let now = fresh(&board, "hours=24");
    let version = now["version"].as_str().unwrap();
    let (chain, step) = version.split_once('.').unwrap();
    assert_eq!(step, "0", "头一份");
    let day = fresh(&board, "end=2026-12-03&days=1");
    let other = busy_board("overall-unknown-other");
    for since in [
        "0", "x", ".", "1.2.3", &format!("{chain}."), &format!("{chain}.-1"), &format!("{chain}.1"), &format!("x{chain}.0"), chain,
        day["version"].as_str().unwrap(), fresh(&other, "hours=24")["version"].as_str().unwrap(),
    ] {
        assert_eq!(board.get_json(&format!("/api/overall?hours=24&since={since}")), now, "{since}");
    }
    // 一天过去了, 一轮新的都没有: 榜上空了, 走了的都说清楚
    board.bench.clock.advance(25.0 * 3600.0);
    let empty = board.get_json(&format!("/api/overall?hours=24&since={version}"));
    assert_eq!((empty["count"].clone(), empty["gone"].as_array().unwrap().len()), (json!(0), rows_of(&now).len()));
    assert_eq!(merged(&now, &empty)["rows"], json!([]));
    // 走了的比在榜上的多: 下一份另起一串
    deal(&board, SERIES, 300, NOON + 24 * 3600, 7);
    for old in [version, empty["version"].as_str().unwrap()] {
        let again = board.get_json(&format!("/api/overall?hours=24&since={old}"));
        assert_eq!((again.get("since"), again.get("gone"), again["version"].as_str().unwrap().ends_with(".0")), (None, None, true), "{old}");
        assert_eq!(again["rows"], board.get_json("/api/overall?hours=24")["rows"]);
    }
}

/// 还有市场没算完的时候, 不管要哪一种都先给前几名, 写明还差几个、不带版本(不能拿来当下一次的 since); 算完了再来就有了。
/// 整份只压一次; 参数写错的说清楚。
#[test]
fn a_part_waits_for_slow_markets_and_refuses_bad_parameters() {
    let board = busy_board("overall-pending");
    let (span, want) = (OverallSpan::Recent(24), Top { rows: 3, ..Top::default() });
    for since in [None, Some("0")] {
        let OverallPart::Piece(reply) = board.app.overall_part(&span, &want, since, 0.0).unwrap() else { panic!("{since:?}: 没算完不该给整份") };
        assert_eq!((reply.get("version"), reply.get("since"), rows_of(&reply).len()), (None, None, 3), "{since:?}");
        assert!(reply["pending"].as_u64().unwrap() > 0 && reply["brief"]["accounts"].as_u64().unwrap() > 3, "{since:?}: {}", reply["pending"]);
        if since.is_none() {
            assert_eq!(reply["markets"][2]["pending"], 1, "一次只来得及算一个市场");
        }
    }
    let whole = || match board.app.overall_part(&span, &want, Some("0"), 60.0).unwrap() {
        OverallPart::Whole(packed) => packed,
        OverallPart::Piece(reply) => panic!("应当给整份: {}", reply["pending"]),
    };
    let first = whole();
    assert!(Arc::ptr_eq(&first, &whole()), "同一份只压一次");
    let reply: Value = serde_json::from_slice(&gunzip(&first).unwrap()).unwrap();
    assert_eq!(reply, fresh(&board, "hours=24"));
    // 不带版本的那一份是分开的
    let plain: Value = serde_json::from_slice(&gunzip(&board.app.overall_gzip(&span, 60.0).unwrap()).unwrap()).unwrap();
    assert_eq!((plain.get("version"), &plain["rows"]), (None, &reply["rows"]));

    for (query, why) in [
        ("top=0", "top 应当是 1 ~ 1000"), ("top=1001", "top 应当是 1 ~ 1000"), ("top=x", "top 应当是 1 ~ 1000"),
        ("top=5&sort=rate", "sort 应当是 pnl、volume 或者 roi"), ("top=5&dir=up", "dir 应当是 desc 或者 asc"),
        ("top=5&least=-1", "least 应当是不小于 0 的整数"), ("since=0&least=1.5", "least 应当是不小于 0 的整数"),
        ("top=5&interval=5m", "interval 应当是不小于 0 的整数"), ("top=5&address=0x12", "地址应当是 0x 开头、后面 40 位十六进制字符"),
    ] {
        assert_eq!(board.ask("GET", &format!("/api/overall?hours=24&{query}")).expect(400)["error"], why, "{query}");
    }
    // 门槛大得离谱: 没有人够
    assert_eq!(board.get_json("/api/overall?hours=24&top=5&least=9223372036854775807")["brief"]["ranked"], 0);
    assert!(rows_of(&reply).iter().any(|row| same_address(&row[0], &trader(0))));
}
