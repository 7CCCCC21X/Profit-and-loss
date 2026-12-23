use serde_json::json;

use super::*;
use crate::fixtures::*;
use crate::store::tests::TempDir;

fn memory() -> Cache {
    Cache::memory().unwrap()
}

/// 一轮已结算的结果; `stats` 是 (地址, 记录)。
fn settled(series: &str, start: i64, market_id: i64, result: &str, events: i64, stats: &[(&str, Vec<i64>)], meta: Value) -> RoundResult {
    RoundResult {
        series: series.to_string(),
        start,
        state: State::Settled,
        market_id: Some(market_id),
        result: result.to_string(),
        events,
        stats: stats.iter().map(|(address, values)| (address.to_string(), values.clone())).collect(),
        meta: meta.as_object().cloned().unwrap_or_default(),
    }
}

fn pairs_of(rows: &[(&str, Vec<i64>)]) -> Stats {
    rows.iter().map(|(address, values)| (address.to_string(), values.clone())).collect()
}

#[test]
fn pairs_are_kept_per_address_and_round() {
    let cache = memory();
    let first = pairs_of(&[(OTHER, vec![2, 57_200_000, 0, 50_000_000, 110_000_000, 47_200_000, 60, 80])]);
    cache.save_pairs(SERIES, ME, MIDNIGHT, &first, true, 4, 1000.0, "1,2,3").unwrap();
    cache.save_pairs(SERIES, ME, MIDNIGHT + 300, &Stats::new(), false, 0, 1000.0, "4").unwrap(); // 对不上的也存, 只是标出来
    cache.save_pairs(SERIES, ME2, MIDNIGHT, &pairs_of(&[(ME, vec![1; 8])]), true, 1, 1000.0, "5").unwrap();
    cache.save_pairs("other-series", ME, MIDNIGHT + 600, &pairs_of(&[(OTHER, vec![1; 8])]), true, 1, 1000.0, "6").unwrap();
    let starts = [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600];
    let found = cache.get_pairs(SERIES, &recased(ME), &starts).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[&MIDNIGHT], (true, first.clone(), Some("1,2,3".to_string())), "连同拉的时候照着的那份记录");
    assert_eq!(found[&(MIDNIGHT + 300)], (false, Stats::new(), Some("4".to_string())));
    // 只要问到的那些
    let asked = cache.get_pairs(SERIES, ME, &[MIDNIGHT, MIDNIGHT + 600]).unwrap();
    assert_eq!(asked.into_iter().collect::<Vec<_>>(), [(MIDNIGHT, (true, first, Some("1,2,3".to_string())))]);
    assert!(cache.get_pairs(SERIES, OTHER, &starts).unwrap().is_empty());
    assert!(cache.get_pairs(SERIES, ME, &[]).unwrap().is_empty());
    cache.save_pairs(SERIES, ME, MIDNIGHT, &Stats::new(), true, 0, 2000.0, "7").unwrap(); // 重新拉的盖掉旧的
    assert_eq!(cache.get_pairs(SERIES, ME, &[MIDNIGHT]).unwrap()[&MIDNIGHT], (true, Stats::new(), Some("7".to_string())));
    // 旧版本存的(只有 pairs 那一条, 没有照着的记录): 照样读得出来, 记录那一项是空的
    cache.execute("INSERT OR REPLACE INTO pairs SELECT series, address, start + 900, version, ok, events, fetched_at, data FROM pairs WHERE start = 1796227200 AND address = '0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1' AND series = 'btc-updown-5m'").unwrap();
    assert_eq!(cache.get_pairs(SERIES, ME, &[MIDNIGHT + 900]).unwrap()[&(MIDNIGHT + 900)], (true, Stats::new(), None));
    cache.execute("UPDATE pairs SET version = version + 1").unwrap(); // 算法改过: 别的版本存下的不再用
    assert!(cache.get_pairs(SERIES, ME, &starts).unwrap().is_empty());
}

#[test]
fn api_user_flags() {
    let cache = memory();
    let everyone: Option<&[&str]> = None;
    assert!(cache.get_flags(everyone).unwrap().is_empty());
    cache.save_flags(&[(ME.to_string(), 1), (recased(OTHER), 0)], "auto", 1000.0).unwrap();
    cache.save_flags(&[(ME2, 2)], "import", 2000.9).unwrap();
    let all = cache.get_flags(everyone).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[ME], (1, "auto".to_string(), 1000));
    assert_eq!(all[OTHER], (0, "auto".to_string(), 1000));
    assert_eq!(all[ME2], (2, "import".to_string(), 2000));
    let some = cache.get_flags(Some(&[recased(ME), OTHER2.to_string()])).unwrap();
    assert_eq!(some.into_iter().collect::<Vec<_>>(), [(ME.to_string(), (1, "auto".to_string(), 1000))]);
    let nobody: &[&str] = &[];
    assert!(cache.get_flags(Some(nobody)).unwrap().is_empty());
    cache.save_flags(&[(ME, 0)], "browser", 3000.0).unwrap(); // 后查到的盖掉先前的
    assert_eq!(cache.get_flags(Some(&[ME])).unwrap()[ME], (0, "browser".to_string(), 3000));
    // 一次问很多个地址也行
    let many: Vec<(String, i64)> = (1..=1000).map(|index| (format!("0x{index:040x}"), index % 2)).collect();
    cache.save_flags(&many, "import", 4000.0).unwrap();
    let mut asked: Vec<String> = many.iter().map(|(address, _)| address.clone()).collect();
    asked.push(ME.to_string());
    let found = cache.get_flags(Some(&asked)).unwrap();
    assert_eq!(found.len(), 1001);
    assert_eq!(found[&format!("0x{:040x}", 7)], (1, "import".to_string(), 4000));
}

#[test]
fn round_trip() {
    let cache = memory();
    let result = settled(
        SERIES,
        MIDNIGHT,
        7,
        "Up",
        3,
        &[(ME, rec(1, &[("fees", 4), ("fills", 6), ("buy_a", 2)])), (OTHER, rec(-1, &[("maker_volume", 2), ("sell_b", 2)]))],
        json!({"win": 0, "outcomes": ["Up", "Down"], "startPrice": 100000.5, "best": [ME, 1]}),
    );
    cache.save_round(&result, 1000.0).unwrap();
    cache.save_round(&RoundResult::new(SERIES, MIDNIGHT + 300, State::Missing), 1000.0).unwrap();
    cache.save_round(&settled("other-series", MIDNIGHT + 600, 8, "Down", 1, &[], json!({})), 1000.0).unwrap();
    let starts = [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600];
    let loaded = cache.load_rounds(SERIES, &starts).unwrap();
    assert_eq!(loaded.keys().copied().collect::<Vec<_>>(), [MIDNIGHT, MIDNIGHT + 300]);
    assert_eq!(loaded[&MIDNIGHT], result);
    assert_eq!(loaded[&MIDNIGHT].meta.keys().collect::<Vec<_>>(), ["win", "outcomes", "startPrice", "best"], "各项的先后原样保留");
    assert_eq!(loaded[&(MIDNIGHT + 300)].state, State::Missing);
    assert_eq!(loaded[&(MIDNIGHT + 300)].market_id, None);
    assert_eq!(cache.cached_starts(SERIES, &starts).unwrap(), HashSet::from([MIDNIGHT, MIDNIGHT + 300]));
    assert!(cache.load_rounds(SERIES, &[]).unwrap().is_empty());
    assert!(cache.cached_starts(SERIES, &[]).unwrap().is_empty());
    // 只返回要的那些开始时间, 即使范围内还有别的
    assert_eq!(cache.load_rounds(SERIES, &[MIDNIGHT, MIDNIGHT + 600]).unwrap().keys().copied().collect::<Vec<_>>(), [MIDNIGHT]);
    // 只取某个地址的记录: 不区分大小写, 不用解析整轮
    let blob = cache.raw_rounds(SERIES, &[MIDNIGHT], true).unwrap().remove(0).data.unwrap();
    assert_eq!(find_record(&blob, &recased(ME)).unwrap().as_ref(), Some(&result.stats[ME]));
    assert_eq!(find_record(&blob, OTHER).unwrap().as_ref(), Some(&result.stats[OTHER]));
    assert_eq!(find_record(&blob, ME2).unwrap(), None);
    let found = find_records(&blob, &[recased(OTHER), ME2.to_string(), ME.to_string()]).unwrap();
    assert_eq!(found.into_iter().collect::<Vec<_>>(), [(OTHER.to_string(), result.stats[OTHER].clone()), (ME.to_string(), result.stats[ME].clone())]);
    assert_eq!(decode_stats(Some(&blob)).unwrap(), result.stats);
    assert!(decode_stats(None).unwrap().is_empty());
    assert!(decode_stats(Some(&[])).unwrap().is_empty());
    // 不要明细时不读那一大块数据
    let rows = cache.raw_rounds(SERIES, &starts, false).unwrap();
    let brief: Vec<_> = rows.iter().map(|row| (row.start, row.state(), row.accounts, row.data.clone())).collect();
    assert_eq!(brief, [(MIDNIGHT, State::Settled, 2, None), (MIDNIGHT + 300, State::Missing, 0, None)]);
    assert_eq!(rows[0].meta().unwrap()["best"], json!([ME, 1]));
    assert_eq!(rows[0].meta, format!(r#"{{"win":0,"outcomes":["Up","Down"],"startPrice":100000.5,"best":["{ME}",1]}}"#));
    // 一段时间里的概况: 已结算 1 轮、确认不存在 1 轮、最近写入时间; 别的系列不算
    let (settled_count, missing, newest, serial) = cache.span_stats(SERIES, MIDNIGHT, MIDNIGHT + 600).unwrap();
    assert_eq!((settled_count, missing, newest), (1, 1, 1000));
    assert_eq!(cache.span_stats(SERIES, MIDNIGHT + 900, MIDNIGHT + 1200).unwrap(), (0, 0, 0, 0));
    // 逐轮的写入标记: 同一轮重新写入一次, 序号就变大一次(看板靠它发现"这一轮被重拉过")
    let stamps = cache.round_stamps(SERIES, MIDNIGHT, MIDNIGHT + 600).unwrap();
    assert_eq!(stamps.len(), 2);
    assert_eq!((stamps[&MIDNIGHT].1.as_str(), stamps[&MIDNIGHT].2), ("settled", 1000));
    assert_eq!((stamps[&(MIDNIGHT + 300)].1.as_str(), stamps[&(MIDNIGHT + 300)].2), ("missing", 1000));
    assert_eq!(Some(serial), stamps.values().map(|stamp| stamp.0).max());
    assert!(cache.round_stamps(SERIES, MIDNIGHT + 900, MIDNIGHT + 1200).unwrap().is_empty());
    assert!(cache.round_stamps("nothing", MIDNIGHT, MIDNIGHT + 600).unwrap().is_empty());
    cache.save_round(&result, 1000.0).unwrap(); // 内容、时间都一样, 但确实又写了一次
    let again = cache.round_stamps(SERIES, MIDNIGHT, MIDNIGHT + 600).unwrap();
    assert!(again[&MIDNIGHT].0 > serial);
    assert_eq!(again[&(MIDNIGHT + 300)], stamps[&(MIDNIGHT + 300)]);
    assert_eq!(cache.span_stats(SERIES, MIDNIGHT, MIDNIGHT + 600).unwrap(), (1, 1, 1000, again[&MIDNIGHT].0));
    assert_eq!(cache.settled_span(SERIES).unwrap(), Some((MIDNIGHT, MIDNIGHT)));
    assert_eq!(cache.settled_span("nothing").unwrap(), None);
    cache.delete_rounds(SERIES, &[MIDNIGHT]).unwrap();
    assert_eq!(cache.cached_starts(SERIES, &starts).unwrap(), HashSet::from([MIDNIGHT + 300]));
}

#[test]
fn stored_text_is_what_python_wrote() {
    // 地址明细: 紧凑的 JSON, 非 ASCII 字符写成 \uXXXX; 压缩后用 zlib 能解开
    let stats: Stats = [("0xAbC".to_string(), vec![1, -2, 3]), ("名字".to_string(), vec![0])].into_iter().collect();
    assert_eq!(stats_json(&stats), "{\"0xAbC\":[1,-2,3],\"\\u540d\\u5b57\":[0]}");
    assert_eq!(stats_json(&Stats::new()), "{}");
    let blob = encode_stats(&stats);
    assert_eq!(blob[0], 0x78, "zlib 的头");
    assert_eq!(String::from_utf8(decompress(&blob).unwrap()).unwrap(), stats_json(&stats));
    // 读回来时, 不够长的记录补 0(更早的版本字段少)
    let decoded = decode_stats(Some(&blob)).unwrap();
    assert_eq!(decoded["0xAbC"][..4], [1, -2, 3, 0]);
    assert_eq!(decoded["0xAbC"].len(), FIELDS.len());
    // 只取某几个地址的记录时也一样补齐(以前原样返回, 按字段位置取值会越界)
    let picked = find_records(&blob, &["0xabc"]).unwrap();
    assert_eq!(picked["0xabc"], decoded["0xAbC"]);
    assert_eq!(decoded.keys().collect::<Vec<_>>(), ["0xAbC", "名字"], "地址的先后原样保留");
    assert!(decode_stats(Some(b"not zlib")).is_err());
    // 轮次信息: 中文原样写; Python 写的 NaN / Infinity 读成 null, 字符串里的不动
    let cache = memory();
    let meta = json!({"outcomes": ["涨", "跌"], "win": 2, "startPrice": null, "path": [0.55, null]});
    cache.save_round(&settled(SERIES, MIDNIGHT, 7, "平局", 0, &[], meta), 1.9).unwrap();
    let row = cache.raw_rounds(SERIES, &[MIDNIGHT], true).unwrap().remove(0);
    assert_eq!(row.meta, r#"{"outcomes":["涨","跌"],"win":2,"startPrice":null,"path":[0.55,null]}"#);
    assert_eq!(row.result, "平局");
    let odd = parse_meta(r#"{"startPrice": NaN, "endPrice": -Infinity, "note": "NaN 和 \"Infinity\" 留着", "x": [Infinity, 1]}"#).unwrap();
    assert_eq!(Value::Object(odd), json!({"startPrice": null, "endPrice": null, "note": "NaN 和 \"Infinity\" 留着", "x": [null, 1]}));
    assert!(parse_meta("[1, 2]").unwrap().is_empty());
    assert!(parse_meta("{oops").is_err());
}

#[test]
fn day_summaries() {
    let cache = memory();
    assert_eq!(cache.get_day(SERIES, MIDNIGHT, MIDNIGHT + 300).unwrap(), None);
    cache.save_day(SERIES, MIDNIGHT, MIDNIGHT + 300, "sig-1", b"payload").unwrap();
    cache.save_day(SERIES, MIDNIGHT, MIDNIGHT + 300, "sig-2", b"newer").unwrap();
    assert_eq!(cache.get_day(SERIES, MIDNIGHT, MIDNIGHT + 300).unwrap(), Some(("sig-2".to_string(), b"newer".to_vec())));
    assert_eq!(cache.get_day(SERIES, MIDNIGHT, MIDNIGHT + 600).unwrap(), None);
}

#[test]
fn saving_again_replaces_and_old_versions_are_ignored() {
    let cache = memory();
    cache.save_round(&settled(SERIES, MIDNIGHT, 7, "Up", 1, &[(ME, rec(1, &[("fills", 1)]))], json!({})), 1.0).unwrap();
    cache.save_round(&settled(SERIES, MIDNIGHT, 7, "Up", 2, &[(ME, rec(2, &[("fills", 2)]))], json!({})), 2.0).unwrap();
    assert_eq!(cache.load_rounds(SERIES, &[MIDNIGHT]).unwrap()[&MIDNIGHT].events, 2);
    cache.execute(&format!("UPDATE rounds SET version = {}", CACHE_VERSION + 1)).unwrap();
    assert!(cache.load_rounds(SERIES, &[MIDNIGHT]).unwrap().is_empty());
    assert!(cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap().is_empty());
}

#[test]
fn series_info_and_names() {
    let cache = memory();
    assert_eq!(cache.get_series_info(SERIES).unwrap(), None);
    cache.save_series_info(SERIES, 300, 0, 2500, 1234.5).unwrap();
    assert_eq!(cache.get_series_info(SERIES).unwrap(), Some((300, 0, 2500, 1234)));
    cache.save_names(&[(ME, "alice"), (OTHER, "")], 1000.0).unwrap();
    let names = cache.get_names(&[recased(ME), OTHER.to_string(), ME2.to_string()], 2000.0).unwrap();
    assert_eq!(names, HashMap::from([(ME.to_string(), "alice".to_string()), (OTHER.to_string(), String::new())]));
    assert!(cache.get_names(&[ME], (1000 + NAME_TTL + 1) as f64).unwrap().is_empty()); // 过期
    assert!(!cache.get_names(&[ME], (1000 + NAME_TTL - 1) as f64).unwrap().is_empty());
    // 过期的也给, 没有昵称的不给
    assert_eq!(cache.all_names().unwrap().into_iter().collect::<Vec<_>>(), [(ME.to_string(), "alice".to_string())]);
}

#[test]
fn file_cache_persists() {
    let folder = TempDir::new("rank-cache");
    let path = folder.0.join("nested").join("rank.sqlite3");
    let stats = [(ME, rec(5, &[("fills", 1), ("buy_a", 1)]))];
    {
        let first = Cache::open(&path).unwrap();
        first.save_round(&settled(SERIES, MIDNIGHT, 7, "Up", 1, &stats, json!({"win": 0})), 1.0).unwrap();
        first.save_round(&settled(SERIES, MIDNIGHT + 300, 8, "Up", 1, &stats, json!({})), 1.0).unwrap();
        first.execute(&format!("UPDATE rounds SET version = {} WHERE start = {}", CACHE_VERSION - 1, MIDNIGHT + 300)).unwrap();
    }
    let second = Cache::open(&path).unwrap();
    let loaded = second.load_rounds(SERIES, &[MIDNIGHT]).unwrap();
    assert_eq!(loaded[&MIDNIGHT].stats.iter().map(|(address, values)| (address.as_str(), values.clone())).collect::<Vec<_>>(), stats);
    assert_eq!(Value::Object(loaded[&MIDNIGHT].meta.clone()), json!({"win": 0}));
    // 旧版本算的轮次缺字段, 打开缓存时直接清掉, 之后会重新拉取
    let left: i64 = second.db().query_row("SELECT COUNT(*) FROM rounds", [], |row| row.get(0)).unwrap();
    let kept: i64 = second.db().query_row("SELECT start FROM rounds", [], |row| row.get(0)).unwrap();
    assert_eq!((left, kept), (1, MIDNIGHT));
}

#[test]
fn cache_written_by_an_early_version_is_rebuilt() {
    let folder = TempDir::new("rank-early");
    let path = folder.0.join("rank.sqlite3");
    {
        // 早期版本的表没有 meta 这一列
        let old = Connection::open(&path).unwrap();
        old.execute_batch(&format!(
            "CREATE TABLE rounds (series TEXT NOT NULL, start INTEGER NOT NULL, version INTEGER NOT NULL,
             state TEXT NOT NULL, market_id INTEGER, result TEXT NOT NULL, events INTEGER NOT NULL,
             accounts INTEGER NOT NULL, fetched_at INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY (series, start));
             INSERT INTO rounds VALUES ('{SERIES}', {MIDNIGHT}, 2, 'settled', 7, 'Up', 1, 1, 1, x'78');"
        ))
        .unwrap();
    }
    let cache = Cache::open(&path).unwrap();
    assert!(cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap().is_empty());
    cache.save_round(&settled(SERIES, MIDNIGHT, 7, "Up", 1, &[(ME, rec(5, &[]))], json!({"win": 0})), 1.0).unwrap();
    assert_eq!(Value::Object(cache.load_rounds(SERIES, &[MIDNIGHT]).unwrap()[&MIDNIGHT].meta.clone()), json!({"win": 0}));
}

#[test]
fn cache_can_be_shared_between_threads() {
    let cache = memory();
    std::thread::scope(|scope| {
        for offset in 0..6 {
            let cache = &cache;
            scope.spawn(move || {
                for index in 0..20 {
                    let start = MIDNIGHT + (offset * 20 + index) * 300;
                    cache.save_round(&settled(SERIES, start, 7, "Up", 1, &[(ME, rec(1, &[]))], json!({})), 1.0).unwrap();
                    cache.cached_starts(SERIES, &[start]).unwrap();
                    cache.save_names(&[(ME, "alice")], 1.0).unwrap();
                }
            });
        }
    });
    let starts: Vec<i64> = (0..120).map(|index| MIDNIGHT + index * 300).collect();
    assert_eq!(cache.cached_starts(SERIES, &starts).unwrap().len(), 120);
    // 一次读很多轮(分批读), 按时间先后给
    let mut seen = Vec::new();
    let shuffled: Vec<i64> = starts.iter().rev().copied().collect();
    cache
        .each_round(SERIES, &shuffled, |result| {
            seen.push(result.start);
            Ok(())
        })
        .unwrap();
    assert_eq!(seen, starts);
}

/// 看板和另外跑着的 predict rank 共用一个缓存文件: 一边正在写, 另一边等它写完再写(最多等 5 秒), 不报"database is locked"。
#[test]
fn two_programs_writing_the_same_cache_take_turns() {
    let folder = TempDir::new("rank-two-writers");
    let path = folder.0.join("rank.sqlite3");
    let cache = Cache::open(&path).unwrap();
    let (began, wait) = std::sync::mpsc::channel();
    let other = {
        let path = path.clone();
        std::thread::spawn(move || {
            let other = Connection::open(&path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE; INSERT INTO names VALUES ('0xabc', 'x', 1)").unwrap();
            began.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(400));
            other.execute_batch("COMMIT").unwrap();
        })
    };
    wait.recv().unwrap();
    let started = std::time::Instant::now();
    cache.save_names(&[(ME, "alice")], 1.0).unwrap();
    let waited = started.elapsed();
    other.join().unwrap();
    assert!(waited >= std::time::Duration::from_millis(300), "没有等另一边写完: {waited:?}");
    assert!(waited < std::time::Duration::from_secs(5), "{waited:?}");
    let names = cache.all_names().unwrap();
    assert_eq!((names.get("0xabc").map(String::as_str), names.len()), (Some("x"), 2));
}

#[test]
fn the_cache_file_uses_a_write_ahead_log_and_counts_the_room_freed_inside_it() {
    let folder = TempDir::new("rank-wal");
    let path = folder.0.join("rank.sqlite3");
    let cache = Cache::open(&path).unwrap();
    let mode: String = cache.db().query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
    assert_eq!(mode, "wal");
    // 日志用完以后缩回 32 MB 以内(不然清理一大批旧数据之后, 日志文件一直占着那么大)
    let limit: i64 = cache.db().query_row("PRAGMA journal_size_limit", [], |row| row.get(0)).unwrap();
    assert_eq!(limit, 32 * 1024 * 1024);
    // 写的时候, 另一个连接(比如同时跑着的 predict rank)照样能读: 不会等到 5 秒超时
    let other = Connection::open(&path).unwrap();
    cache.save_round(&settled(SERIES, MIDNIGHT, 7, "Up", 1, &[(ME, rec(5, &[]))], json!({})), 1.0).unwrap();
    {
        let db = cache.db();
        db.execute_batch("BEGIN IMMEDIATE; INSERT INTO names VALUES ('0xabc', 'x', 1)").unwrap();
        let began = std::time::Instant::now();
        let count: i64 = other.query_row("SELECT COUNT(*) FROM rounds", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 1);
        assert!(began.elapsed() < std::time::Duration::from_secs(1));
        db.execute_batch("COMMIT").unwrap();
    }
    // 磁盘的情况读得出来; 文件里空着的地方: 存了 300 轮大的、再删掉, 腾出来的算进去
    assert_eq!(cache.spare_bytes().unwrap(), 0);
    let big: Vec<(String, Vec<i64>)> = (0..400).map(|index| (format!("0x{index:040x}"), rec(index, &[("fills", index)]))).collect();
    let big: Vec<(&str, Vec<i64>)> = big.iter().map(|(address, values)| (address.as_str(), values.clone())).collect();
    let starts: Vec<i64> = (1..=300).map(|index| MIDNIGHT + index * 300).collect();
    for start in &starts {
        cache.save_round(&settled(SERIES, *start, 7, "Up", 1, &big, json!({})), 1.0).unwrap();
    }
    cache.delete_rounds(SERIES, &starts).unwrap();
    let spare = cache.spare_bytes().unwrap();
    assert!(spare > 1024 * 1024, "{spare}");
    let space = cache.space().expect("临时目录所在的盘读得出来");
    assert_eq!(space.spare, spare);
    assert!(space.total > 0);
    // 只在内存里的没有盘
    assert_eq!(memory().space(), None);
}

#[test]
fn old_rounds_can_be_pruned_a_batch_at_a_time() {
    let cache = memory();
    let day = 86_400;
    // 前天、昨天、今天各 5 轮; 前天的第 2 轮是刚重新拉的(拉的时间新)。每轮有两个地址的对手方数据
    let now = MIDNIGHT + 2 * day + 3600;
    let mut fetched = HashMap::new();
    for back in [2, 1, 0] {
        for index in 0..5 {
            let start = now - 3600 - back * day + index * 300;
            let when = if back == 2 && index == 1 { now - 60 } else { start + 400 };
            fetched.insert(start, when);
            cache.save_round(&settled(SERIES, start, 7, "Up", 1, &[(ME, rec(1, &[]))], json!({})), when as f64).unwrap();
            for address in [ME, OTHER] {
                cache.save_pairs(SERIES, address, start, &pairs_of(&[(ME2, rec(1, &[]))]), true, 1, when as f64, "1").unwrap();
                cache.save_levels(SERIES, address, start, "1", &[vec![490, 0, 1, 1, 1_000_000, 490_000, 1_000_000, 0]]).unwrap();
                cache
                    .db()
                    .execute("INSERT INTO pair_trades VALUES (?, ?, ?, '1', x'00')", params![SERIES, address.to_lowercase(), start])
                    .unwrap();
            }
        }
    }
    // 另一个系列同样早的不动
    cache.save_round(&settled("eth-updown-5m", now - 3600 - 2 * day, 9, "Up", 1, &[(ME, rec(1, &[]))], json!({})), 1.0).unwrap();
    let first_kept = now - 3600 - day; // 昨天第一轮
    let first_day = now - 3600 - 2 * day;
    cache.save_day(SERIES, first_day, first_day + 4 * 300, "sig", b"x").unwrap();
    cache.save_day(SERIES, first_kept, first_kept + 4 * 300, "sig", b"y").unwrap();
    let left = |series: &str| -> Vec<i64> {
        let all: Vec<i64> = (0..3).flat_map(|back| (0..5).map(move |index| now - 3600 - back * day + index * 300)).collect();
        let mut kept: Vec<i64> = cache.cached_starts(series, &all).unwrap().into_iter().collect();
        kept.sort_unstable();
        kept
    };
    let pairs_left = || -> i64 { cache.db().query_row("SELECT COUNT(*) FROM pairs", [], |row| row.get(0)).unwrap() };

    // 一批两轮: 前天能删的 4 轮分两批(刚重新拉的那一轮留着), 第三批什么都不剩。对手方数据在第一批里就删完了
    let fresh = now - 86_400;
    assert_eq!(cache.prune_before(SERIES, first_kept, fresh, 2).unwrap(), Pruned { rounds: 2, pairs: 8, days: 0, more: true });
    assert_eq!(cache.prune_before(SERIES, first_kept, fresh, 2).unwrap(), Pruned { rounds: 2, pairs: 0, days: 0, more: false });
    assert_eq!(cache.prune_before(SERIES, first_kept, fresh, 2).unwrap(), Pruned::default());
    let today_first = now - 3600;
    let expected: Vec<i64> = std::iter::once(first_day + 300)
        .chain((0..5).map(|index| first_kept + index * 300))
        .chain((0..5).map(|index| today_first + index * 300))
        .collect();
    assert_eq!(left(SERIES), expected);
    assert!(expected.iter().all(|start| fetched.contains_key(start)));
    assert_eq!(pairs_left(), 2 * 11);
    // 按价位的账、逐笔跟着对手方数据走: 对手方数据删了的一起删
    for table in ["pair_levels", "pair_trades"] {
        let left: i64 = cache.db().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap();
        assert_eq!(left, 2 * 11, "{table}");
    }
    assert_eq!(cache.get_levels(SERIES, ME, &[first_kept]).unwrap()[&first_kept].1, vec![vec![490, 0, 1, 1, 1_000_000, 490_000, 1_000_000, 0]]);
    assert!(cache.get_levels(SERIES, ME, &[first_day]).unwrap().is_empty());
    // 那一天还有一轮在, 整天的汇总先留着; 它也过期以后, 汇总一起删
    assert!(cache.get_day(SERIES, first_day, first_day + 4 * 300).unwrap().is_some());
    assert_eq!(cache.prune_before(SERIES, first_kept, now + 1, 10).unwrap(), Pruned { rounds: 1, pairs: 2, days: 1, more: false });
    assert!(cache.get_day(SERIES, first_day, first_day + 4 * 300).unwrap().is_none());
    assert!(cache.get_day(SERIES, first_kept, first_kept + 4 * 300).unwrap().is_some());
    assert_eq!(left(SERIES).len(), 10);
    assert_eq!(left("eth-updown-5m").len(), 1);
}

/// 对手方数据比轮次多得多(每个地址每一轮一条): 这一批删到了上限, 就说还有, 下一批接着删, 直到删完。
#[test]
fn many_counterparty_rows_take_more_than_one_batch() {
    let cache = memory();
    cache.save_round(&settled(SERIES, MIDNIGHT, 7, "Up", 1, &[(ME, rec(1, &[]))], json!({})), 1.0).unwrap();
    for index in 0..45 {
        cache.save_pairs(SERIES, &format!("0x{index:040x}"), MIDNIGHT, &pairs_of(&[(ME2, rec(1, &[]))]), true, 1, 1.0, "1").unwrap();
    }
    let later = MIDNIGHT + 86_400;
    // 一批 2 轮: 对手方数据一批最多删 40 条。轮次一批就删完了, 对手方数据还剩 5 条: 要说"还有"
    assert_eq!(cache.prune_before(SERIES, later, later, 2).unwrap(), Pruned { rounds: 1, pairs: 40, days: 0, more: true });
    assert_eq!(cache.prune_before(SERIES, later, later, 2).unwrap(), Pruned { rounds: 0, pairs: 5, days: 0, more: false });
    let left: i64 = cache.db().query_row("SELECT COUNT(*) FROM pairs", [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn many_rounds_are_read_in_batches() {
    let cache = memory();
    let starts: Vec<i64> = (0..650).map(|index| MIDNIGHT + index * 300).collect();
    for start in &starts {
        cache.save_round(&settled(SERIES, *start, 7, "Up", 1, &[(ME, rec(*start, &[]))], json!({})), 1.0).unwrap();
    }
    let loaded = cache.load_rounds(SERIES, &starts).unwrap();
    assert_eq!(loaded.len(), 650);
    assert!(loaded.iter().all(|(start, result)| result.stats[ME][0] == *start));
    assert_eq!(loaded.keys().copied().collect::<Vec<_>>(), starts);
    // 出错的那一轮会让整个读取停下来, 而不是悄悄跳过
    cache.execute(&format!("UPDATE rounds SET data = x'00' WHERE start = {}", MIDNIGHT + 300)).unwrap();
    assert!(cache.load_rounds(SERIES, &starts).is_err());
    let mut count = 0;
    let stopped = cache.each_round(SERIES, &starts[2..], |_| {
        count += 1;
        if count == 5 { Err(Error::usage("够了")) } else { Ok(()) }
    });
    assert_eq!((stopped, count), (Err(Error::usage("够了")), 5));
}

#[test]
fn read_pool_batch_space_invalidation_and_flags_version() {
    use indexmap::IndexMap;
    use std::sync::Arc;
    use crate::clock::Zone;
    use crate::fixtures::{d, make_market, taker_buy_at, FakeApi, ME, MIDNIGHT, OTHER, SERIES, UP};
    use crate::rounds::fetch_round;
    use crate::store::tests::TempDir;

    let dir = TempDir::new("cache-pool-batch");
    let cache = Arc::new(Cache::open(&dir.0.join("cache.sqlite3")).unwrap());
    let rate = d("0.25");
    let iso = |sec: i64| Zone::utc().format(sec * 1_000_000, "%Y-%m-%dT%H:%M:%S.000Z");
    let mk = |start: i64, id: i64| {
        let market = make_market(id, start, Some("Up"));
        let ev = taker_buy_at(market, ME, UP, "100", "0.5", &iso(start + 60));
        let api = FakeApi::new().round(start, vec![ev]);
        fetch_round(&api, SERIES, start, &rate, None, 300).unwrap()
    };

    let s1 = MIDNIGHT;
    let s2 = s1 + 300;
    let s3 = s1 + 7200;
    cache.save_round(&mk(s1, 101), (s1 + 400) as f64).unwrap();
    cache.save_round(&mk(s2, 102), (s2 + 400) as f64).unwrap();
    cache.save_round(&mk(s3, 103), (s3 + 400) as f64).unwrap();

    // 1. WAL 下写连接持锁开启未提交事务时, ReadPool 读连接仍可并发读取
    {
        let writer = cache.db();
        writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let reader = Arc::clone(&cache);
        let (loaded, batched) = std::thread::scope(|scope| {
            let t1 = scope.spawn(|| reader.load_rounds(SERIES, &[s1, s2, s3]));
            let t2 = scope.spawn(|| reader.span_stats_batch(SERIES, &[(s1, s2 + 300), (s3, s3 + 300)]));
            (t1.join().unwrap().unwrap(), t2.join().unwrap().unwrap())
        });
        assert_eq!(loaded.len(), 3);
        assert_eq!(batched.len(), 2);
        writer.execute_batch("ROLLBACK;").unwrap();
    }

    // 2. span_stats_batch 与逐段 span_stats 完全一致
    let spans = [(s1, s1 + 299), (s1, s2 + 299), (s3, s3 + 299), (s3 + 900, s3 + 1200)];
    let single: Vec<_> = spans.iter().map(|&(a, b)| cache.span_stats(SERIES, a, b).unwrap()).collect();
    let batch = cache.span_stats_batch(SERIES, &spans).unwrap();
    assert_eq!(batch, single);
    assert_eq!(batch[0].0, 1);
    assert_eq!(batch[1].0, 2);
    assert_eq!(batch[2].0, 1);
    assert_eq!(batch[3].0, 0);

    // 3. save_pairs_and_levels 在同一事务写入对手方、价位明细与逐笔并可读回
    let pairs = IndexMap::from([(OTHER.to_string(), vec![1, 50_000_000, 0, 50_000_000, 100_000_000, 50_000_000, 60, 60])]);
    let levels = vec![vec![500, 0, 1, 1, 100_000_000, 50_000_000, 100_000_000, 100_000_000]];
    let trades = vec![vec![60_000, 0, 1, 100_000_000, 50_000_000]];
    cache.save_pairs_and_levels(SERIES, ME, s1, &pairs, true, 1, (s1 + 400) as f64, "1", &levels, &trades).unwrap();
    let got_pairs = cache.get_pairs(SERIES, ME, &[s1]).unwrap();
    let got_levels = cache.get_levels(SERIES, ME, &[s1]).unwrap();
    assert_eq!(got_pairs.len(), 1);
    assert_eq!(got_levels.len(), 1);
    assert_eq!(cache.get_trades(SERIES, ME, &[s1, s2]).unwrap(), IndexMap::from([(s1, ("1".to_string(), trades))]));

    // 4. space() 缓存应在 delete_rounds 与 prune_before 后失效重算
    let sp0 = cache.space();
    cache.delete_rounds(SERIES, &[s3]).unwrap();
    assert_eq!(cache.load_rounds(SERIES, &[s1, s2, s3]).unwrap().len(), 2);
    assert_eq!(cache.space().is_some(), sp0.is_some());

    cache.prune_before(SERIES, s2, s1 + 1000, 10).unwrap();
    let left = cache.load_rounds(SERIES, &[s1, s2]).unwrap();
    assert_eq!(left.len(), 1);
    assert!(left.contains_key(&s2));
    assert_eq!(cache.space().is_some(), sp0.is_some());

    // 5. flags_version 随 save_flags 递增
    let v0 = cache.flags_version();
    cache.save_flags(&[(ME.to_string(), 1)], "test", 1_700_000_000.0).unwrap();
    assert!(cache.flags_version() > v0);
}

/// "更新到几点"、"这一轮空得可疑不可疑"用的几个查询: 只看已结算的, 一个市场一个市场分开。
#[test]
fn the_latest_rounds_can_be_asked_for() {
    let cache = memory();
    assert_eq!((cache.last_settled(SERIES).unwrap(), cache.traded_after(SERIES, 0).unwrap()), (None, false));
    let at = |index: i64| MIDNIGHT + index * 300;
    for (index, events) in [(0, 40), (1, 25), (2, 0), (3, 31)] {
        cache.save_round(&settled(SERIES, at(index), 7, "Up", events, &[], json!({})), 1.0).unwrap();
    }
    cache.save_round(&RoundResult::new(SERIES, at(4), State::Missing), 1.0).unwrap(); // 没有这一轮的不算
    cache.save_round(&settled("eth-updown-5m", at(9), 9, "Up", 5, &[], json!({})), 1.0).unwrap(); // 别的市场
    assert_eq!(cache.last_settled(SERIES).unwrap(), Some(at(3)));
    assert_eq!(cache.last_settled("eth-updown-5m").unwrap(), Some(at(9)));
    assert_eq!(cache.events_before(SERIES, at(3), 2).unwrap(), [0, 25], "这一轮自己不算, 新的在前");
    assert_eq!(cache.events_before(SERIES, at(9), 50).unwrap(), [31, 0, 25, 40]);
    assert!(cache.events_before(SERIES, at(0), 5).unwrap().is_empty());
    assert!(cache.traded_after(SERIES, at(1)).unwrap() && !cache.traded_after(SERIES, at(3)).unwrap());
    assert_eq!(cache.settled_since(SERIES, at(1), 2).unwrap(), [at(3), at(2)]);
    assert_eq!(cache.settled_since(SERIES, at(1), 9).unwrap(), [at(3), at(2), at(1)]);
}

/// 试写一笔: 写得进去就什么都不留下, 写不进去要报错。
#[test]
fn a_test_write_leaves_nothing_behind() {
    let dir = TempDir::new("cache-probe");
    let cache = Cache::open(&dir.0.join("probe.sqlite3")).unwrap();
    cache.probe_write().unwrap();
    let left: i64 = cache.db().query_row("SELECT COUNT(*) FROM round_checks", [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0);
    cache.db().execute_batch("PRAGMA query_only = 1").unwrap();
    assert!(cache.probe_write().is_err());
    cache.db().execute_batch("PRAGMA query_only = 0").unwrap();
    cache.probe_write().unwrap();
}
