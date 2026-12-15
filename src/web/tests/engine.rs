//! 数据: 按天汇总、地址明细、单轮明细。

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::civil::Date;
use serde_json::{json, Value};

use super::support::*;
use crate::cache::Cache;
use crate::clock::shift_date;
use crate::py::{dumps, Json};
use crate::rounds::{RoundResult, State, FIELDS, PATH_BUCKETS};
use crate::web::engine::DayBoard;
use crate::web::{gunzip, record_fields, row_fields, Fail, ROUND_FIELDS};

/// 默认的那笔成交(ME 吃单买 100 份 Up @0.50), 只是这一轮的结果换一下。
fn won_by(winner: &'static str) -> Trade {
    Trade { winner: Some(winner), ..Trade::default() }
}

/// 12 月 3 日往前数几天。
fn days_ago(days: i64) -> Date {
    shift_date(day(), -days).unwrap()
}

/// 解开 day_payload 给的那份压缩数据。
fn unpack(payload: &[u8]) -> Value {
    serde_json::from_slice(&gunzip(payload).unwrap()).unwrap()
}

/// 榜单的每一行, 按地址查。
fn by_address(rows: &Value) -> HashMap<&str, &Value> {
    rows.as_array().unwrap().iter().map(|line| (line[0].as_str().unwrap(), line)).collect()
}

/// 轮次列表的每一行, 按开始时间查(从早到晚)。
fn by_start(rounds: &Value) -> BTreeMap<i64, &Value> {
    rounds.as_array().unwrap().iter().map(|line| (line[0].as_i64().unwrap(), line)).collect()
}

/// 每一行里的某一列(整数)。
fn column(rows: &Value, index: usize) -> Vec<i64> {
    rows.as_array().unwrap().iter().map(|line| line[index].as_i64().unwrap()).collect()
}

/// 把缓存里某一轮的明细弄坏, 写入标记不动: 谁再去读这一轮的明细就会报错。
///
/// 用它来看"算过的轮次没有再读": 再读就露馅。
fn spoil(cache: &Cache, start: i64) {
    let stamps = cache.round_stamps(SERIES, start, start).unwrap();
    let changed = cache.execute(&format!("UPDATE rounds SET data = x'00' WHERE series = '{SERIES}' AND start = {start}")).unwrap();
    assert_eq!(changed, 1, "缓存里应当有这一轮");
    assert_eq!(cache.round_stamps(SERIES, start, start).unwrap(), stamps, "写入标记不该变");
    assert!(cache.raw_rounds(SERIES, &[start], true).unwrap()[0].decode(SERIES).is_err(), "弄坏的明细应当读不出来");
}

#[test]
fn day_payload_has_every_address_and_round() {
    let bench = Bench::new("engine-day");
    settle(&bench.cache, MIDNIGHT, &won_by("Up")); // ME 买 Up 赢了
    settle(&bench.cache, MIDNIGHT + 300, &won_by("Down")); // ME 买 Up 输了
    settle(&bench.cache, MIDNIGHT + 600, &Trade { buyer: ME2, outcome: DOWN, price: "0.4", ..won_by("Up") });
    let data = bench.day_data(&bench.engine());
    assert_eq!(
        json!([data["date"], data["utcOffset"], data["interval"], data["first"], data["slots"]]),
        json!(["2026-12-03", 8 * 3600, 300, MIDNIGHT, 288])
    );
    assert_eq!(json!([data["settled"], data["missing"], data["complete"]]), json!([3, [], false]));
    assert_eq!(data["fields"], json!(row_fields()));
    assert_eq!(data["roundFields"], json!(ROUND_FIELDS));

    let rows = by_address(&data["rows"]);
    assert_eq!(rows.keys().copied().collect::<HashSet<_>>(), HashSet::from([ME, ME2, OTHER]));
    let me = rows[ME];
    assert_eq!(me[row("pnl")], usd("48") - usd("50")); // 一轮 +48, 一轮 -50
    assert_eq!(json!([me[row("rounds")], me[row("wins")], me[row("losses")]]), json!([2, 1, 1]));
    assert_eq!(json!([me[row("dir_rounds")], me[row("dir_wins")]]), json!([2, 1]));
    assert_eq!(me[row("gain")], usd("48"));
    assert_eq!(json!([me[row("buy_a")], me[row("buy_shares_a")]]), json!([usd("100"), usd("200")]));
    assert_eq!(me[row("buy_p2")], usd("100")); // 都是开盘后第 60 秒买的 = 第 2 段
    assert_eq!(me[row("last")], MIDNIGHT + 360); // 第 2 轮(MIDNIGHT + 300) 开盘后第 60 秒成交
    assert_eq!(rows[ME2][row("buy_b")], usd("40"));
    // 排序: 净盈亏从高到低
    let pnls = column(&data["rows"], row("pnl"));
    let mut ordered = pnls.clone();
    ordered.sort_by(|left, right| right.cmp(left));
    assert_eq!(pnls, ordered);

    let rounds = by_start(&data["rounds"]);
    assert_eq!(rounds.keys().copied().collect::<Vec<_>>(), [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600]);
    let first = rounds[&MIDNIGHT];
    assert_eq!(json!([first[round("win")], first[round("startPrice")], first[round("endPrice")]]), json!([0, 100000.5, 100100.5]));
    assert_eq!(json!([first[round("volume")], first[round("accounts")], first[round("events")]]), json!([usd("50"), 2, 1]));
    assert_eq!(json!([first[round("best")], first[round("bestPnl")]]), json!([ME, usd("48")]));
    assert_eq!(first[round("worst")], OTHER);
    assert_eq!(first[round("path")].as_array().unwrap().len(), PATH_BUCKETS);
    assert_eq!(first[round("path")][3], 0.5); // 第 60 秒落在十等分的第 3 格
    assert_eq!(rounds[&(MIDNIGHT + 300)][round("win")], 1);
}

#[test]
fn new_rounds_are_added_without_recounting_the_day() {
    let bench = Bench::new("engine-add");
    let engine = bench.engine();
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    let (first_signature, _) = engine.day_payload(day()).unwrap();
    spoil(&bench.cache, MIDNIGHT); // 从这以后, 谁再读第一轮的明细就会报错
    assert_eq!(engine.day_payload(day()).unwrap().0, first_signature); // 没有新数据: 直接用上次的结果

    settle(&bench.cache, MIDNIGHT + 300, &Trade::default());
    let (signature, payload) = engine.day_payload(day()).unwrap(); // 只读了新结算的那一轮: 没有报错
    assert_ne!(signature, first_signature);
    let data = unpack(&payload);
    assert_eq!(data["settled"], 2);
    let rows = by_address(&data["rows"]);
    assert_eq!(rows.len(), 2);
    assert_eq!(json!([rows[ME][row("rounds")], rows[OTHER][row("rounds")]]), json!([2, 2]));
    // 反过来验一下这个办法管用: 从头算就得把第一轮再读一遍, 那是会报错的
    assert!(bench.engine().day_payload(day()).is_err());
}

#[test]
fn complete_day_is_stored_and_served_from_the_cache() {
    let bench = Bench::new("engine-complete");
    let engine = bench.engine_every(3600); // 一小时一轮, 一天 24 轮
    let starts: Vec<i64> = (0..24).map(|hour| MIDNIGHT + hour * 3600).collect();
    let (first, last) = (starts[0], starts[23]);
    for start in &starts[..23] {
        settle_events_every(&bench.cache, *start, round_events(*start, &Trade::default()), 3600);
    }
    assert_eq!(engine.day_data(day()).unwrap()["complete"], false);
    assert_eq!(bench.cache.get_day(SERIES, first, last).unwrap(), None);
    let missing = RoundResult::new(SERIES, last, State::Missing); // 最后一轮没开出来
    bench.cache.save_round(&missing, (last + 7200) as f64).unwrap();

    let (signature, payload) = engine.day_payload(day()).unwrap();
    let data = unpack(&payload);
    assert_eq!(json!([data["settled"], data["missing"], data["complete"]]), json!([23, [last], true]));
    assert_eq!(bench.cache.get_day(SERIES, first, last).unwrap(), Some((signature.clone(), payload.to_vec())));
    assert!(engine.day_info(day()).unwrap().complete);

    // 先把第一轮的明细弄坏: 重算的话一读就报错
    spoil(&bench.cache, first);
    let fresh = bench.engine_every(3600); // 重启以后: 不用再算
    assert_eq!(fresh.day_payload(day()).unwrap(), (signature, payload));

    bench.cache.delete_rounds(SERIES, &[first]).unwrap(); // 缓存变了: 存下来的汇总作废
    let again = bench.engine_every(3600).day_data(day()).unwrap();
    assert_eq!(json!([again["settled"], again["complete"]]), json!([22, false]));
}

#[test]
fn rounds_fetched_again_replace_what_was_counted() {
    let bench = Bench::new("engine-again");
    let engine = bench.engine();
    let me = [ME.to_string()];
    settle(&bench.cache, MIDNIGHT, &won_by("Up"));
    bench.cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 300, State::Missing), (MIDNIGHT + 4000) as f64).unwrap(); // 当时没查到这一轮
    let before = bench.day_data(&engine);
    assert_eq!(json!([before["settled"], before["missing"]]), json!([1, [MIDNIGHT + 300]]));
    assert_eq!(engine.address_days(day(), &me).unwrap()[ME][0][record("pnl")], usd("48"));

    settle(&bench.cache, MIDNIGHT + 300, &won_by("Up")); // 后来查到了(比如另开窗口跑了 --refresh)
    settle(&bench.cache, MIDNIGHT, &won_by("Down")); // 第一轮重拉以后结果也不一样了
    let after = bench.day_data(&engine);
    assert_ne!(after["signature"], before["signature"]);
    assert_eq!(after["signature"], engine.day_info(day()).unwrap().signature);
    assert_eq!(json!([after["settled"], after["missing"]]), json!([2, []]));
    let mine = by_address(&after["rows"])[ME];
    assert_eq!(json!([mine[row("pnl")], mine[row("rounds")]]), json!([usd("48") - usd("50"), 2])); // 没有把旧的那份也算进去
    let pnls: Vec<i64> = engine.address_days(day(), &me).unwrap()[ME].iter().map(|line| line[record("pnl")]).collect();
    assert_eq!(pnls, [-usd("50"), usd("48")]);
    assert_eq!(after, bench.day_data(&bench.engine())); // 和重启后从头算的一样
}

#[test]
fn day_without_data_is_empty_not_an_error() {
    let bench = Bench::new("engine-empty");
    let data = bench.engine().day_data(jiff::civil::date(2026, 11, 20)).unwrap();
    assert_eq!(json!([data["settled"], data["rows"], data["rounds"], data["complete"]]), json!([0, [], [], false]));
}

#[test]
fn day_info_counts_rounds_that_have_ended() {
    let bench = Bench::new("engine-info");
    let engine = bench.engine();
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    let info = engine.day_info(day()).unwrap().json();
    assert_eq!(json!([info["total"], info["settled"], info["missing"], info["ended"], info["complete"]]), json!([288, 1, 0, 144, false]));
    bench.clock.set((MIDNIGHT + 299) as f64);
    assert_eq!(engine.day_info(day()).unwrap().json()["ended"], 0);
    bench.clock.set((MIDNIGHT + 300) as f64);
    assert_eq!(engine.day_info(day()).unwrap().json()["ended"], 1);
    assert_eq!(engine.round_start((MIDNIGHT + 299) as f64), MIDNIGHT);
    assert_eq!(engine.round_start((MIDNIGHT + 300) as f64), MIDNIGHT + 300);
}

#[test]
fn available_days_run_from_the_first_cached_day_to_today() {
    let bench = Bench::new("engine-days");
    let engine = bench.engine();
    // 最多往回看 120 天(看板自己就是这么调用的)
    assert_eq!(engine.available_days(120).unwrap(), [day()]);
    settle(&bench.cache, MIDNIGHT - 2 * 86400, &Trade::default());
    assert_eq!(engine.available_days(120).unwrap(), [days_ago(2), days_ago(1), day()]);
    assert_eq!(engine.available_days(2).unwrap(), [days_ago(1), day()]);
}

#[test]
fn address_days_lists_each_round_and_picks_up_new_ones() {
    let bench = Bench::new("engine-address");
    let engine = bench.engine();
    let me = [ME.to_string()];
    settle(&bench.cache, MIDNIGHT, &won_by("Up"));
    settle(&bench.cache, MIDNIGHT + 600, &won_by("Down"));
    settle(&bench.cache, MIDNIGHT + 900, &Trade { buyer: ME2, ..Trade::default() });
    let found = engine.address_days(day(), &[recased(ME), STRANGER.to_string()]).unwrap();
    assert_eq!(found.keys().map(String::as_str).collect::<HashSet<_>>(), HashSet::from([ME, STRANGER]));
    assert!(found[STRANGER].is_empty());
    let rows = &found[ME];
    assert_eq!(rows.iter().map(|line| line[record("start")]).collect::<Vec<_>>(), [MIDNIGHT, MIDNIGHT + 600]);
    assert_eq!(rows.iter().map(|line| line[record("pnl")]).collect::<Vec<_>>(), [usd("48"), -usd("50")]);
    assert_eq!((rows[0][record("t_first")], rows[0][record("buy_p2")]), (60, usd("50")));
    assert_eq!(rows[0].len(), record_fields().len());

    for start in [MIDNIGHT, MIDNIGHT + 600, MIDNIGHT + 900] {
        spoil(&bench.cache, start); // 从这以后, 谁再读这三轮的明细就会报错
    }
    assert_eq!(&engine.address_days(day(), &me).unwrap()[ME], rows); // 查过的轮次不再读

    settle(&bench.cache, MIDNIGHT + 1200, &Trade::default());
    let again = engine.address_days(day(), &me).unwrap(); // 只读了新结算的那一轮: 没有报错
    assert_eq!(again[ME].iter().map(|line| line[0]).collect::<Vec<_>>(), [MIDNIGHT, MIDNIGHT + 600, MIDNIGHT + 1200]);
    // 反过来验一下这个办法管用: 从头查就得把那三轮再读一遍, 那是会报错的
    assert!(bench.engine().address_days(day(), &me).is_err());
}

/// 好几个页面同时在看逐轮记录(不同的地址, 也有同一个地址): 读库、解压时各做各的(不再整段占着同一把锁),
/// 结果和一个一个查的一样; 之后新结算的轮次照样补上。
#[test]
fn address_days_can_be_asked_for_from_many_threads_at_once() {
    let bench = Bench::new("engine-address-threads");
    let engine = bench.engine();
    for index in 0..30 {
        let trade = if index % 2 == 0 { won_by("Up") } else { Trade { buyer: ME2, ..Trade::default() } };
        settle(&bench.cache, MIDNIGHT + index * 300, &trade);
    }
    let both = [ME.to_string(), ME2.to_string()];
    let expected = bench.engine().address_days(day(), &both).unwrap();
    assert_eq!((expected[ME].len(), expected[ME2].len()), (15, 15));
    std::thread::scope(|scope| {
        for worker in 0..8 {
            let (engine, expected) = (&engine, &expected);
            scope.spawn(move || {
                for turn in 0..10 {
                    let who = if (worker + turn) % 3 == 0 { ME2 } else { ME };
                    let found = engine.address_days(day(), &[who.to_string()]).unwrap();
                    assert_eq!(found[who], expected[who]);
                }
            });
        }
    });
    assert_eq!(engine.address_days(day(), &both).unwrap(), expected);
    settle(&bench.cache, MIDNIGHT + 30 * 300, &won_by("Up"));
    let after = engine.address_days(day(), &both).unwrap();
    assert_eq!((after[ME].len(), after[ME2].len()), (16, 15));
}

#[test]
fn address_days_recovers_when_the_cache_was_cleared() {
    let bench = Bench::new("engine-cleared");
    let engine = bench.engine();
    let me = [ME.to_string()];
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    settle(&bench.cache, MIDNIGHT + 300, &Trade::default());
    assert_eq!(engine.address_days(day(), &me).unwrap()[ME].len(), 2);
    bench.cache.delete_rounds(SERIES, &[MIDNIGHT]).unwrap();
    assert_eq!(engine.address_days(day(), &me).unwrap()[ME].iter().map(|line| line[0]).collect::<Vec<_>>(), [MIDNIGHT + 300]);
}

#[test]
fn round_detail() {
    let bench = Bench::new("engine-round");
    let engine = bench.engine();
    settle(&bench.cache, MIDNIGHT, &won_by("Down"));
    let detail = engine.round_detail(MIDNIGHT).unwrap();
    assert_eq!(
        json!([detail["start"], detail["date"], detail["utcOffset"], detail["result"]]),
        json!([MIDNIGHT, "2026-12-03", 28800, "Down"])
    );
    assert_eq!(detail["fields"], json!(std::iter::once("address").chain(FIELDS).collect::<Vec<_>>()));
    let rows = detail["rows"].as_array().unwrap();
    assert_eq!(rows.iter().map(|line| line[0].as_str().unwrap()).collect::<Vec<_>>(), [OTHER, ME]); // 按盈亏从高到低
    assert_eq!(rows[1][1], -usd("50"));
    assert_eq!(detail["meta"]["win"], 1);
    assert_eq!(detail["partial"], false);
    assert_eq!(engine.round_win(MIDNIGHT).unwrap(), 1);
    assert_eq!(engine.round_win(MIDNIGHT + 300).unwrap(), Value::Null);
    assert!(matches!(engine.round_detail(MIDNIGHT + 300), Err(Fail::NotFound(_))));
}

/// 把缓存里某一天的轮次直接加成一张榜单(不经过 Engine)。
fn board_of(cache: &Cache, first: i64) -> DayBoard {
    let stamps = cache.round_stamps(SERIES, first, first + 86400 - 300).unwrap();
    let mut starts: Vec<i64> = stamps.keys().copied().collect();
    starts.sort_unstable();
    let mut board = DayBoard::default();
    for row in cache.raw_rounds(SERIES, &starts, true).unwrap() {
        board.absorb(&row, stamps[&row.start].clone(), &shanghai()).unwrap();
    }
    board
}

#[test]
fn rows_written_straight_to_text_match_the_tree() {
    let bench = Bench::new("engine-rows-text");
    // 几个地址, 有赚有亏, 还有盈亏相同的(靠成交额和地址排先后)
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    settle(&bench.cache, MIDNIGHT + 300, &won_by("Down"));
    settle(&bench.cache, MIDNIGHT + 600, &Trade { buyer: ME2, shares: "250", price: "0.37", ..Trade::default() });
    settle(&bench.cache, MIDNIGHT + 900, &Trade { buyer: OTHER2, outcome: 2, ..won_by("tie") });
    let board = board_of(&bench.cache, MIDNIGHT);
    let rows = board.rows();
    assert!(rows.len() >= 4, "{}", rows.len());
    let mut text = String::from("前面已经有的不动");
    board.write_rows(&mut text);
    assert_eq!(text, format!("前面已经有的不动{}", dumps(&Value::Array(rows.clone()), Json::COMPACT)));

    // 给页面的那一份: 最后一个键是 rows, 整份和"先拼成一棵树再写"的一个字不差
    let (_, payload) = bench.engine().day_payload(day()).unwrap();
    let written = String::from_utf8(gunzip(&payload).unwrap()).unwrap();
    let parsed: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(parsed["rows"], Value::Array(rows));
    assert_eq!(parsed.as_object().unwrap().keys().next_back().map(String::as_str), Some("rows"));
    assert_eq!(written, dumps(&parsed, Json::COMPACT));

    // 一行都没有的时候
    let mut empty = String::new();
    DayBoard::default().write_rows(&mut empty);
    assert_eq!(empty, "[]");
}

#[test]
fn top_addresses_are_the_recent_winners() {
    let bench = Bench::new("engine-top");
    let engine = bench.engine();
    for index in 0..3 {
        // ME 赢三轮, ME2 只赢一轮
        settle(&bench.cache, MIDNIGHT + index * 300, &Trade::default());
    }
    settle(&bench.cache, MIDNIGHT + 900, &Trade { buyer: ME2, ..Trade::default() });
    settle(&bench.cache, MIDNIGHT - 86400, &Trade::default()); // 昨天 ME 还赢了一轮
    let days = [days_ago(1), day()];
    let top = engine.top_addresses(&days, 5, 3).unwrap();
    assert_eq!(*top, [json!({"address": ME, "pnl": usd("48") * 4, "rounds": 4})]); // 轮数不够的、亏钱的都不算
    let wider = engine.top_addresses(&days, 5, 1).unwrap();
    assert_eq!(wider.iter().map(|item| item["address"].as_str().unwrap()).collect::<Vec<_>>(), [ME, ME2]);
    assert_eq!(engine.top_addresses(&days, 1, 1).unwrap()[0]["address"], ME);

    // 只读三列的读法, 和把这两天的汇总整份展开来加的结果一样(这里不设轮数、名额的门槛, 赚钱的都在)
    let mut sums: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let column = |wanted: &str| row_fields().iter().position(|name| *name == wanted).unwrap();
    let (pnl_at, rounds_at) = (column("pnl"), column("rounds"));
    for day in days {
        let data = unpack(&engine.day_payload(day).unwrap().1);
        for row in data["rows"].as_array().unwrap() {
            let sum = sums.entry(row[0].as_str().unwrap().to_string()).or_default();
            sum.0 += row[pnl_at].as_i64().unwrap();
            sum.1 += row[rounds_at].as_i64().unwrap();
        }
    }
    let winners: BTreeMap<String, (i64, i64)> = sums.into_iter().filter(|(_, sum)| sum.0 > 0).collect();
    let listed: BTreeMap<String, (i64, i64)> = engine
        .top_addresses(&days, 100, 0)
        .unwrap()
        .iter()
        .map(|item| (item["address"].as_str().unwrap().to_string(), (item["pnl"].as_i64().unwrap(), item["rounds"].as_i64().unwrap())))
        .collect();
    assert!(!listed.is_empty());
    assert_eq!(listed, winners);
}

#[test]
fn row_last_tracks_exact_trade_second_including_pre_open() {
    let bench = Bench::new("engine-last-exact");
    // 第 1 轮(MIDNIGHT): ME 在开盘后第 250 秒成交 -> MIDNIGHT + 250
    settle(&bench.cache, MIDNIGHT, &Trade { second: 250, ..Trade::default() });
    // 第 2 轮(MIDNIGHT + 300): ME 仅在盘前 -120 秒成交 -> MIDNIGHT + 180 (比第 1 轮更早!)
    settle(&bench.cache, MIDNIGHT + 300, &Trade { second: -120, ..Trade::default() });
    // 第 3 轮(MIDNIGHT + 600): ME2 在开盘后第 17 秒成交 -> MIDNIGHT + 617
    settle(&bench.cache, MIDNIGHT + 600, &Trade { buyer: ME2, second: 17, ..Trade::default() });

    let engine = bench.engine();
    let data = bench.day_data(&engine);
    let rows = by_address(&data["rows"]);
    assert_eq!(rows[ME][row("last")], MIDNIGHT + 250, "盘前成交时间更早时不应覆盖第 1 轮更晚的成交时间");
    assert_eq!(rows[ME2][row("last")], MIDNIGHT + 617, "精确到秒的最后一次成交时间");

    let people = engine.day_people(day(), true).unwrap().unwrap();
    let me_person = people.rows.iter().find(|p| p.address == ME).unwrap();
    let me2_person = people.rows.iter().find(|p| p.address == ME2).unwrap();
    assert_eq!(me_person.last, MIDNIGHT + 250);
    assert_eq!(me2_person.last, MIDNIGHT + 617);
}

#[test]
fn address_days_skips_inactive_day_scan_via_cached_active_set() {
    let bench = Bench::new("engine-addr-skip");
    settle(&bench.cache, MIDNIGHT, &Trade::default());
    let engine = bench.engine();
    // 先把当天的 people_cache / active_cache 算热, 再破坏该轮明细: 只要当天未成交的地址直接走内存短路, 就不会读坏掉的 BLOB
    assert!(engine.day_people(day(), true).unwrap().is_some());
    spoil(&bench.cache, MIDNIGHT);
    let absent = "0x000000000000000000000000000000000000dead".to_string();
    let found = engine.address_days(day(), std::slice::from_ref(&absent)).unwrap();
    assert!(found[&absent].is_empty(), "当天 0 成交的地址应当直接由活跃集合短路返回空, 不扫坏掉的明细");
}


