//! 后台同步。

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use serde_json::{json, Value};

use super::support::*;
use crate::api::ApiError;
use crate::cache::Pruned;
use crate::client::{Api, Query};
use crate::clock::shift_date;
use crate::rounds::{RoundResult, State};
use crate::space::Space;
use crate::web::engine::Engine;
use crate::web::sync::{Settings, Syncer, CHUNK, KEEP_FINISHED, MAX_DAYS_BACK, MAX_PENDING};
use crate::web::{silent, spawn, Clock, Fail, SharedApi, FRESH_FOR, RECENT_FOR, RETRY_FRESH, RETRY_LATER, RETRY_SOON, VERIFY_AFTER, WEB_MARGIN};

/// 两路并行; auto_days 是自动补拉今天往前几天(-1 表示不自动拉), 其余照默认。
fn settings(auto_days: i64) -> Settings {
    Settings { workers: 2, auto_days, ..Settings::new(rate()) }
}

fn syncer(bench: &Bench, api: SharedApi, auto_days: i64) -> Syncer {
    Syncer::new(bench.engine(), api, settings(auto_days), silent())
}

/// 某一轮默认的那笔成交(ME 吃单买 100 份 Up @0.50, Up 胜)。
fn usual(start: i64) -> Vec<Value> {
    round_events(start, &Trade::default())
}

/// status() 里最近的那个任务。
fn last_job(status: &Value) -> &Value {
    status["jobs"].as_array().unwrap().last().unwrap()
}

#[test]
fn auto_sync_fetches_rounds_that_ended() {
    let bench = Bench::new("sync-auto");
    bench.clock.set((MIDNIGHT + 2 * 300 + WEB_MARGIN) as f64); // 两轮已经结束并过了等待时间, 第三轮还在进行
    let api = FakeApi::new()
        .round(MIDNIGHT, usual(MIDNIGHT))
        .round(MIDNIGHT + 300, usual(MIDNIGHT + 300))
        .round(MIDNIGHT + 600, usual(MIDNIGHT + 600));
    let syncer = syncer(&bench, Arc::new(api), 0);
    assert_eq!(syncer.pending(day(), true).unwrap(), [MIDNIGHT, MIDNIGHT + 300]);
    assert!(syncer.step().unwrap());
    assert_eq!(
        bench.cache.cached_starts(SERIES, &[MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600]).unwrap(),
        HashSet::from([MIDNIGHT, MIDNIGHT + 300])
    );
    let status = syncer.status();
    let job = last_job(&status);
    assert_eq!(
        json!([job["date"], job["kind"], job["state"], job["total"], job["done"], job["fetched"], job["failed"]]),
        json!(["2026-12-03", "auto", "done", 2, 2, 2, 0])
    );
    assert!(!syncer.step().unwrap()); // 没有新的了
    assert_eq!(syncer.status()["jobs"].as_array().unwrap().len(), 1);
}

/// 设了保留天数(含今天): 更早的轮次连同对手方数据一批批删掉, 删了就说一声;
/// 自动补拉的那几天、刚在页面上重新拉回来的旧日子(至少一天)留着。
#[test]
fn days_older_than_the_keep_period_are_pruned() {
    let bench = Bench::new("sync-tidy");
    let noon = MIDNIGHT + 12 * 3600; // 12 月 3 日中午
    bench.clock.set(noon as f64);
    // 11 月 28 日到今天, 每天 3 轮, 每轮都有 ME 的对手方数据
    let day_s = 86_400;
    let starts: Vec<i64> = (0..=5).rev().flat_map(|back| (0..3).map(move |index| MIDNIGHT - back * day_s + index * 300)).collect();
    for start in &starts {
        settle(&bench.cache, *start, &Trade::default());
        bench.cache.save_pairs(SERIES, ME, *start, &Default::default(), true, 1, (start + 400) as f64, "1").unwrap();
    }
    // 11 月 28 日的第二轮是刚在页面上重新拉回来的
    let refetched = MIDNIGHT - 5 * day_s + 300;
    let again = bench.cache.load_rounds(SERIES, &[refetched]).unwrap()[&refetched].clone();
    bench.cache.save_round(&again, (noon - 60) as f64).unwrap();

    let lines = Lines::default();
    let keeping = |keep_days: i64, auto_days: i64| {
        let settings = Settings { workers: 2, auto_days, keep_days, ..Settings::new(rate()) };
        Syncer::new(bench.engine(), Arc::new(FakeApi::new()), settings, lines.log())
    };
    let left = || {
        let mut kept: Vec<i64> = bench.cache.cached_starts(SERIES, &starts).unwrap().into_iter().collect();
        kept.sort_unstable();
        kept
    };
    // 不设: 什么都不删
    assert_eq!(keeping(0, 1).tidy().unwrap(), Pruned::default());
    assert_eq!(left(), starts);
    // 保留 3 天(12 月 1 ~ 3 日): 之前的都删掉, 刚重新拉的那一轮除外(它的对手方数据是早先存的, 照删)
    let pruned = keeping(3, 1).tidy().unwrap();
    assert_eq!((pruned.rounds, pruned.pairs, pruned.more), (8, 9, false));
    assert_eq!(left(), [vec![refetched], starts[9..].to_vec()].concat());
    assert_eq!(lines.all(), ["清理了 2026-12-01 以前的排行缓存: 8 轮, 9 条对手方数据(保留最近 3 天)"]);
    // 保留天数比自动补拉的还短: 按自动补拉的算(不然删了马上又拉回来)
    assert_eq!(keeping(1, 2).tidy().unwrap(), Pruned::default());
    assert_eq!(lines.all().len(), 1, "什么都没删就不说");
    // 一天以后: 重新拉回来的那一轮也过期了
    bench.clock.set((noon + day_s) as f64);
    let pruned = keeping(3, 1).tidy().unwrap();
    assert_eq!((pruned.rounds, pruned.pairs), (4, 3));
    assert_eq!(left(), starts[12..]);

    // 到点才清: 第一次马上清, 之后一小时内不再清
    let syncer = keeping(2, 0);
    syncer.tidy_if_due();
    assert_eq!(left(), starts[15..]);
    settle(&bench.cache, MIDNIGHT - 3 * day_s, &Trade::default());
    bench.clock.advance(3599.0);
    syncer.tidy_if_due();
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT - 3 * day_s]).unwrap().len(), 1);
    bench.clock.advance(1.0);
    syncer.tidy_if_due();
    assert!(bench.cache.cached_starts(SERIES, &[MIDNIGHT - 3 * day_s]).unwrap().is_empty());
}

/// 攒了很多过期的: 一批批删完(一批 50 轮), 说的是一共删了多少; 被要求停下(看板要关了)就删完手上这一批先停,
/// 剩下的下次再删。后台线程的主循环一开始就会清一次(之后每小时一次)。
#[test]
fn a_big_cleanup_goes_batch_by_batch_and_stops_when_asked() {
    let bench = Bench::new("sync-tidy-big");
    bench.clock.set((MIDNIGHT + 12 * 3600) as f64);
    // 十天前的 120 轮
    let old: Vec<i64> = (0..120).map(|index| MIDNIGHT - 10 * 86_400 + index * 300).collect();
    let fill = || {
        for start in &old {
            settle(&bench.cache, *start, &Trade::default());
        }
    };
    fill();
    let left = || bench.cache.cached_starts(SERIES, &old).unwrap().len();
    let lines = Lines::default();
    let keeping = || {
        let settings = Settings { workers: 2, auto_days: -1, keep_days: 3, ..Settings::new(rate()) };
        Syncer::new(bench.engine(), Arc::new(FakeApi::new()), settings, lines.log())
    };
    let stopping = keeping();
    stopping.stop();
    let pruned = stopping.tidy().unwrap();
    assert_eq!((pruned.rounds, pruned.more), (50, true));
    assert_eq!(left(), 70);
    let pruned = keeping().tidy().unwrap();
    assert_eq!((pruned.rounds, pruned.more), (70, false));
    assert_eq!(left(), 0);
    assert_eq!(lines.all().last().map(String::as_str), Some("清理了 2026-12-01 以前的排行缓存: 70 轮(保留最近 3 天)"));

    fill();
    let syncer = keeping();
    std::thread::scope(|scope| {
        scope.spawn(|| syncer.run());
        let began = std::time::Instant::now();
        while left() > 0 && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        syncer.stop();
    });
    assert_eq!(left(), 0, "后台线程没有清理");
}

/// 磁盘快见底: 先不拉新的轮次(页面上点"拉取"也先不接), 说一次; 腾出空间以后接着拉, 再说一次。
#[test]
fn nothing_new_is_fetched_while_the_disk_is_nearly_full() {
    const MB: u64 = 1024 * 1024;
    let bench = Bench::new("sync-space");
    bench.clock.set((MIDNIGHT + 2 * 300 + WEB_MARGIN) as f64);
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)).round(MIDNIGHT + 300, usual(MIDNIGHT + 300)));
    let lines = Lines::default();
    let disk = |free: u64, spare: u64| Some(Space { total: 5120 * MB, free: free * MB, spare: spare * MB });
    let room = Arc::new(Mutex::new(disk(30, 0)));
    let probe = room.clone();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), lines.log()).with_space(Box::new(move || *probe.lock().unwrap()));
    assert!(!syncer.step().unwrap());
    assert!(api.calls().is_empty());
    assert!(syncer.held());
    assert_eq!(syncer.status()["held"], json!(true));
    let refused = syncer.request(day()).unwrap_err().to_string();
    assert!(refused.contains("磁盘快满了"), "{refused}");
    assert_eq!(
        lines.all(),
        ["[注意] 磁盘能写的空间只剩 30.0 MB 了: 先不拉新的轮次(已经缓存的照常能看), 腾出空间以后自动接着拉。\
          可以设 PREDICT_CACHE_KEEP_DAYS(排行缓存只保留最近几天), 或者换一块大一点的盘"]
    );
    // 空间回升了一点, 但还不到恢复的那条线: 照样停着, 不重复说
    *room.lock().unwrap() = disk(80, 0);
    bench.clock.advance(11.0);
    assert!(!syncer.step().unwrap() && syncer.held());
    // 清理腾出了地方(盘还是满的, 文件里有空): 十秒内不重新看; 看到了就接着拉
    *room.lock().unwrap() = disk(30, 200);
    assert!(!syncer.step().unwrap());
    bench.clock.advance(11.0);
    assert!(syncer.step().unwrap());
    assert!(!syncer.held());
    assert_eq!(lines.all()[1..], ["磁盘有空间了(能写 230.0 MB), 接着拉新的轮次", "2026-12-03: 新增 2 轮"]);
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT, MIDNIGHT + 300]).unwrap().len(), 2);
    assert!(syncer.request(day()).is_ok());
}

#[test]
fn yesterday_is_backfilled_only_when_asked() {
    let bench = Bench::new("sync-yesterday");
    bench.clock.set((MIDNIGHT + WEB_MARGIN + 5) as f64); // 今天第一轮刚开始; 昨天的 288 轮都结束了
    let api = Arc::new(FakeApi::new());
    assert!(!syncer(&bench, api.clone(), 0).step().unwrap());
    assert!(api.calls().is_empty());
    assert!(!syncer(&bench, api.clone(), -1).step().unwrap());
    assert!(syncer(&bench, api.clone(), 1).step().unwrap()); // 昨天的都查不到(还没到认定不存在的时限)
    assert_eq!(api.asked_rounds().len(), 288);
    // 刚收盘(十分钟以内)的最后两轮先问了一下(一笔成交都没有: 照常去拉全, 看分类)
    let last = starts_of(&bench, shift_date(day(), -1).unwrap()).split_off(286);
    assert_eq!(api.peeked_rounds(), last.iter().map(|start| slug_of(*start)).collect::<Vec<_>>());
}

/// 刚收盘、平台还没结算: 只问最新几笔成交(几 KB), 不白拉几千笔; 几秒后再问; 结算了马上拉全。
#[test]
fn unsettled_round_is_retried_after_a_pause() {
    let bench = Bench::new("sync-unsettled");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let market = make_market(7, MIDNIGHT, None); // 结束了但平台还没结算
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, vec![taker_buy(market, ME, UP, "100", "0.5")]));
    let syncer = syncer(&bench, api.clone(), 0);
    assert!(syncer.step().unwrap());
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::new());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (1, 0), "只问了一下, 没去拉全");
    let status = syncer.status();
    assert_eq!(json!([last_job(&status)["state"], last_job(&status)["total"], last_job(&status)["fetched"]]), json!(["done", 0, 0]));
    assert!(!syncer.step().unwrap()); // 刚问过, 先等等
    assert_eq!(syncer.pending(day(), false).unwrap(), [MIDNIGHT]);

    bench.clock.advance(RETRY_FRESH - 1.0);
    assert!(!syncer.step().unwrap());
    bench.clock.advance(1.5); // 几秒后再问: 还是没结算
    assert!(syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (2, 0));

    api.set_round(MIDNIGHT, usual(MIDNIGHT)); // 平台结算了
    bench.clock.advance(RETRY_FRESH + 0.5);
    assert!(syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (3, 1));
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::from([MIDNIGHT]));
}

/// 收盘两分钟以后还没结算的: 不再几秒一问, 隔半分钟问一次; 收盘十分钟以后的不先问, 直接拉全, 没拿到就隔五分钟。
#[test]
fn a_round_unsettled_for_long_is_asked_less_often() {
    let bench = Bench::new("sync-unsettled-long");
    bench.clock.set((MIDNIGHT + 300 + FRESH_FOR + 1) as f64);
    for start in [MIDNIGHT + 300, MIDNIGHT + 600, MIDNIGHT + 900] {
        bench.cache.save_round(&RoundResult::new(SERIES, start, State::Missing), 0.0).unwrap(); // 后面几轮不掺和
    }
    let market = make_market(7, MIDNIGHT, None);
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, vec![taker_buy(market, ME, UP, "100", "0.5")]));
    let syncer = syncer(&bench, api.clone(), 0);
    assert!(syncer.step().unwrap());
    bench.clock.advance(RETRY_FRESH + 0.5);
    assert!(!syncer.step().unwrap(), "两分钟以后不再几秒一问");
    bench.clock.advance(RETRY_SOON);
    assert!(syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (2, 0));

    bench.clock.set((MIDNIGHT + 300 + RECENT_FOR) as f64);
    assert!(syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (2, 1), "十分钟以后直接拉全");
    bench.clock.advance(RETRY_SOON + 1.0);
    assert!(!syncer.step().unwrap());
    bench.clock.advance(RETRY_LATER);
    assert!(syncer.step().unwrap());
    assert_eq!(api.asked_rounds().len(), 2);
}

/// 最新那笔成交的挂单明细还没写全(接口里刚出现的那一两秒会这样): 这次先不拉, 几秒后再问, 写全了再拉。
#[test]
fn a_round_whose_newest_fill_is_not_written_out_yet_waits_a_moment() {
    let bench = Bench::new("sync-incomplete");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let mut partial = usual(MIDNIGHT);
    partial[0]["makers"][0]["amount"] = json!(wei(&d("60"))); // 吃单 100 份, 挂单这边只写了 60 份
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, partial));
    let syncer = syncer(&bench, api.clone(), 0);
    assert!(syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (1, 0));

    api.set_round(MIDNIGHT, usual(MIDNIGHT)); // 写全了
    bench.clock.advance(RETRY_FRESH + 0.5);
    assert!(syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (2, 1));
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::from([MIDNIGHT]));
}

/// 收盘后十几秒就拉下来的轮次, 收盘后一分半再问一次最新那笔成交: 没变就算了(只多问了一下);
/// 变了(收盘后又冒出来成交)就重拉这一轮, 缓存里的换成新的, 运行窗口里说一声。各只核对一次。
#[test]
fn rounds_fetched_right_after_close_are_checked_once_more() {
    let bench = Bench::new("sync-verify");
    bench.clock.set((MIDNIGHT + 600 + WEB_MARGIN) as f64); // 两轮刚收盘不久
    let (first, second) = (usual(MIDNIGHT), usual(MIDNIGHT + 300));
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, first.clone()).round(MIDNIGHT + 300, second.clone()));
    let lines = Lines::default();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), lines.log());
    assert!(syncer.step().unwrap());
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT, MIDNIGHT + 300]).unwrap().len(), 2);
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (2, 2));
    // 第一轮收盘已经 5 分钟多了, 拉的时候就不算刚收盘(收盘后过了一分半): 不再核对; 第二轮到收盘后一分半核对
    bench.clock.set((MIDNIGHT + 600 + VERIFY_AFTER) as f64 - 0.5);
    assert!(!syncer.step().unwrap());
    assert_eq!(api.peeked_rounds().len(), 2, "还没到点");

    // 第二轮收盘后又冒出来一笔(比原来那笔新, 排在最前面)
    let late = taker_buy_at(make_market(market_id_of(MIDNIGHT + 300), MIDNIGHT + 300, Some("Up")), ME2, UP, "40", "0.5", &iso(MIDNIGHT + 599));
    api.set_round(MIDNIGHT + 300, vec![late, second[0].clone()]);
    bench.clock.advance(1.0);
    assert!(!syncer.step().unwrap(), "核对不算新的任务");
    assert_eq!(api.peeked_rounds(), [slug_of(MIDNIGHT), slug_of(MIDNIGHT + 300), slug_of(MIDNIGHT + 300)]);
    let asked = api.asked_rounds();
    assert_eq!((asked.len(), &asked[2]), (3, &slug_of(MIDNIGHT + 300)), "重拉了第二轮");
    let rounds = bench.cache.load_rounds(SERIES, &[MIDNIGHT + 300]).unwrap();
    assert_eq!(rounds[&(MIDNIGHT + 300)].events, 2);
    assert!(rounds[&(MIDNIGHT + 300)].stats.keys().any(|address| address.eq_ignore_ascii_case(ME2)));
    assert_eq!(lines.all(), ["2026-12-03: 新增 2 轮", "2026-12-03 00:05 这一轮收盘后又冒出来新的成交, 重拉了一遍"]);

    bench.clock.advance(200.0); // 下一轮收盘之前
    assert!(!syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (3, 3), "只核对一次");
}

/// 刚收盘就拉下来、还没到点核对的时候看板重启了: 要核对的那一轮存在缓存里, 起来以后照样核对(收盘后又冒出来的成交照样补上),
/// 核对完就从缓存里划掉。重启以后不用核对的轮次不会多问。
#[test]
fn a_restart_does_not_lose_a_pending_check() {
    let bench = Bench::new("sync-verify-restart");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let first = usual(MIDNIGHT);
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, first.clone()));
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), silent());
    assert!(syncer.step().unwrap());
    let saved = bench.cache.round_checks(SERIES).unwrap();
    assert_eq!(saved.iter().map(|check| (check.0, check.1, check.3)).collect::<Vec<_>>(), [(MIDNIGHT, (MIDNIGHT + 300 + VERIFY_AFTER) as f64, 0)]);
    assert!(saved[0].2.is_some(), "存着拉的时候最新那笔成交");
    drop(syncer); // 看板重启

    let late = taker_buy_at(make_market(market_id_of(MIDNIGHT), MIDNIGHT, Some("Up")), ME2, UP, "40", "0.5", &iso(MIDNIGHT + 299));
    api.set_round(MIDNIGHT, vec![late, first[0].clone()]);
    let lines = Lines::default();
    let again = Syncer::new(bench.engine(), api.clone(), settings(0), lines.log());
    bench.clock.set((MIDNIGHT + 300 + VERIFY_AFTER) as f64);
    assert!(!again.step().unwrap());
    let rounds = bench.cache.load_rounds(SERIES, &[MIDNIGHT]).unwrap();
    assert_eq!(rounds[&MIDNIGHT].events, 2, "重启以后照样核对, 重拉了这一轮");
    assert_eq!(lines.all(), ["2026-12-03 00:00 这一轮收盘后又冒出来新的成交, 重拉了一遍"]);
    assert!(bench.cache.round_checks(SERIES).unwrap().is_empty(), "核对完就划掉");

    // 再重启: 没有要核对的了, 不多问
    let peeked = api.peeked_rounds().len();
    let third = Syncer::new(bench.engine(), api.clone(), settings(0), silent());
    bench.clock.advance(30.0);
    assert!(!third.step().unwrap());
    assert_eq!(api.peeked_rounds().len(), peeked);
}

/// 核对时最新那笔没变: 不重拉, 也不说什么。
#[test]
fn a_check_that_finds_nothing_new_changes_nothing() {
    let bench = Bench::new("sync-verify-same");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)));
    let lines = Lines::default();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), lines.log());
    assert!(syncer.step().unwrap());
    let before = bench.cache.round_stamps(SERIES, MIDNIGHT, MIDNIGHT).unwrap();
    bench.clock.set((MIDNIGHT + 300 + VERIFY_AFTER) as f64);
    assert!(!syncer.step().unwrap());
    assert_eq!((api.peeked_rounds().len(), api.asked_rounds().len()), (2, 1));
    assert_eq!(bench.cache.round_stamps(SERIES, MIDNIGHT, MIDNIGHT).unwrap(), before, "缓存里的没动");
    assert_eq!(lines.all(), ["2026-12-03: 新增 1 轮"]);
}

/// 核对的时候接口出错: 过半分钟再试, 最多再试 3 次, 每次都说; Key 不被接受: 同步停下(和拉取一样), 换好 Key 以后接着核对。
#[test]
fn a_check_that_fails_is_tried_again_a_few_times() {
    let bench = Bench::new("sync-verify-error");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let api = Arc::new(Remote(RwLock::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)))));
    let lines = Lines::default();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), lines.log());
    assert!(syncer.step().unwrap());
    api.0.write().unwrap().fail.insert(slug_of(MIDNIGHT), 500);
    bench.clock.set((MIDNIGHT + 300 + VERIFY_AFTER) as f64);
    for _ in 0..4 {
        assert!(!syncer.step().unwrap());
        bench.clock.advance(RETRY_SOON + 0.5);
    }
    assert!(!syncer.step().unwrap());
    let said: Vec<String> = lines.all().into_iter().filter(|line| line.contains("核对")).collect();
    assert_eq!(said.len(), 4, "{said:?}");
    assert!(said[..3].iter().all(|line| line.starts_with("[注意] 核对 2026-12-03 00:00 这一轮时出错(过一会儿再试): ")), "{said:?}");
    assert!(said[3].starts_with("[注意] 核对 2026-12-03 00:00 这一轮时出错(不再核对了): "), "{said:?}");
    assert_eq!(api.0.read().unwrap().peeked_rounds().len(), 1 + 4);

    // 另一轮: 核对时报 401 -> 同步停下; 换好 Key(页面上点"拉取") -> 接着核对
    let bench = Bench::new("sync-verify-key");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let api = Arc::new(Remote(RwLock::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)))));
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), silent());
    assert!(syncer.step().unwrap());
    api.0.write().unwrap().fail.insert(slug_of(MIDNIGHT), 401);
    bench.clock.set((MIDNIGHT + 300 + VERIFY_AFTER) as f64);
    assert!(!syncer.step().unwrap());
    assert_eq!(syncer.status()["blocked"], "boom");
    bench.clock.advance(RETRY_SOON + 0.5);
    assert!(!syncer.step().unwrap());
    assert_eq!(api.0.read().unwrap().peeked_rounds().len(), 2, "停着的时候不核对");
    api.0.write().unwrap().fail.clear();
    syncer.request(day()).unwrap();
    assert!(syncer.step().unwrap());
    assert_eq!(syncer.status()["blocked"], Value::Null);
    assert_eq!(api.0.read().unwrap().peeked_rounds().len(), 3, "接着核对");
}

/// 闲着的时候睡到下一件该做的事: 下一轮收盘后 15 秒、某一轮该再问了、某一轮该核对了; 最多睡 pause 秒。
#[test]
fn the_thread_sleeps_until_the_next_thing_to_do() {
    let bench = Bench::new("sync-wake");
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, round_events(MIDNIGHT, &Trade { winner: None, ..Trade::default() })));
    let pause = |seconds: f64| Syncer::new(bench.engine(), api.clone(), Settings { pause: seconds, ..settings(0) }, silent());
    let near = |found: f64, expected: f64| assert!((found - expected).abs() < 0.05, "{found} vs {expected}");
    bench.clock.set((MIDNIGHT + 290) as f64); // 这一轮还有 10 秒收盘
    near(pause(60.0).idle_wait(), 10.0 + WEB_MARGIN as f64);
    near(pause(8.0).idle_wait(), 8.0);
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64 + 1.0); // 刚过收盘后 15 秒: 下一个是下一轮
    near(pause(600.0).idle_wait(), 299.0);
    // 刚问过、还没结算: 几秒后再问
    let syncer = pause(600.0);
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    assert!(syncer.step().unwrap());
    near(syncer.idle_wait(), RETRY_FRESH);
    // 结算了、拉下来了: 下一件是核对(收盘后一分半)
    api.set_round(MIDNIGHT, usual(MIDNIGHT));
    bench.clock.advance(RETRY_FRESH);
    assert!(syncer.step().unwrap());
    near(syncer.idle_wait(), (VERIFY_AFTER - WEB_MARGIN) as f64 - RETRY_FRESH);
    // 很短的 pause 也不会出错
    near(pause(0.001).idle_wait(), 0.01);
}

#[test]
fn bad_api_key_stops_auto_sync_for_a_while() {
    let bench = Bench::new("sync-key");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let api = Arc::new(Remote(RwLock::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)).failing(slug_of(MIDNIGHT), 401))));
    let logs = Lines::default();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), logs.log());
    assert!(syncer.step().unwrap());
    let status = syncer.status();
    assert_eq!(last_job(&status)["state"], "error");
    assert_eq!(status["blocked"], "boom"); // 假接口的报错文字; 真接口是"HTTP 401: API Key 无效…"
    assert!(logs.all().iter().any(|line| line.contains("boom")));
    assert!(!syncer.step().unwrap()); // Key 有问题: 先停下, 隔一阵子才自动再试(见 tests/health.rs), 免得刷屏
    assert_eq!(api.0.read().unwrap().count("/orders/matches"), 1);

    api.0.write().unwrap().fail.clear(); // 用户换好了 Key, 点"拉取数据"
    let job = syncer.request(day()).unwrap();
    assert_eq!(json!([job["kind"], job["state"]]), json!(["manual", "queued"]));
    assert_eq!(syncer.status()["blocked"], Value::Null);
    assert!(syncer.step().unwrap());
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::from([MIDNIGHT]));
}

#[test]
fn other_errors_count_as_failed_rounds() {
    let bench = Bench::new("sync-failed");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let api = FakeApi::new().failing(slug_of(MIDNIGHT), 500);
    let syncer = syncer(&bench, Arc::new(api), 0);
    assert!(syncer.step().unwrap());
    let status = syncer.status();
    let job = last_job(&status);
    assert_eq!(json!([job["state"], job["failed"], job["fetched"]]), json!(["done", 1, 0]));
    assert_eq!(syncer.status()["blocked"], Value::Null);
}

#[test]
fn manual_requests() {
    let bench = Bench::new("sync-manual");
    let syncer = syncer(&bench, Arc::new(FakeApi::new()), -1);
    assert!(matches!(syncer.request(shift_date(day(), 1).unwrap()), Err(Fail::Bad(_))));
    let first = syncer.request(day()).unwrap();
    assert_eq!(syncer.request(day()).unwrap()["id"], first["id"]); // 同一天已经在排队: 不重复排
    let other = syncer.request(shift_date(day(), -1).unwrap()).unwrap();
    assert_ne!(other["id"], first["id"]);
    let states: Vec<Value> = syncer.status()["jobs"].as_array().unwrap().iter().map(|job| job["state"].clone()).collect();
    assert_eq!(states, ["queued", "queued"]);
}

/// 页面上选"近 30 天"再点"拉取数据", 就是连着排 30 个任务: 一个都不能丢。
/// (以前队列里只留最近的 20 个, 不管做没做: 最先排的那些 —— 连同正在做的那个 —— 就被挤掉了, 永远不会做。)
#[test]
fn queued_days_are_all_fetched() {
    // 这里用半天一轮的系列: 一天只有 2 轮, 不用每天都去问 288 次
    let slow_series = |bench: &Bench, api: SharedApi| {
        let engine = Arc::new(Engine::new(bench.cache.clone(), SERIES, shanghai(), 43_200, 0, bench.clock.clock()));
        Syncer::new(engine, api, settings(-1), silent())
    };
    let bench = Bench::new("sync-queue");
    let api = Arc::new(FakeApi::new());
    let queue = slow_series(&bench, api.clone());
    const DAYS: i64 = 30; // 页面上一次最多选这么多天; 比以前"只留 20 个"多
    let days: Vec<String> = (1..=DAYS).map(|back| shift_date(day(), -back).unwrap().to_string()).collect();
    for date in &days {
        queue.request(date.parse().unwrap()).unwrap();
    }
    let listed = |state: &str| -> Vec<String> {
        let status = queue.status();
        let jobs = status["jobs"].as_array().unwrap();
        jobs.iter().filter(|job| job["state"] == state).map(|job| job["date"].as_str().unwrap().to_string()).collect()
    };
    // 排着的页面全都看得到(以前只给最近 6 个任务: 正在做的那个反而不在里面)
    assert_eq!(listed("queued"), days);
    // 一个一个做, 先排的先做; 做完的留最近 6 个给页面看
    for done in 1..=days.len() {
        assert!(queue.step().unwrap(), "第 {done} 个");
        assert_eq!(listed("queued"), days[done..], "第 {done} 个做完以后");
        assert_eq!(listed("done"), days[done.saturating_sub(6)..done], "第 {done} 个做完以后");
    }
    assert!(!queue.step().unwrap());
    // 每一天的 2 轮都去问过了
    assert_eq!(api.count("/orders/matches"), 2 * days.len());

    // 排着的太多时不再加(也不挤掉已经排着的), 说明原因; 做完一个就又能加一个
    let bench = Bench::new("sync-queue-full");
    let queue = slow_series(&bench, Arc::new(FakeApi::new()));
    assert!((MAX_PENDING, KEEP_FINISHED) == (62, 20) && MAX_PENDING >= 31 * 2, "一次选一个月的两倍都排得下");
    let back = |days: i64| shift_date(day(), -days).unwrap();
    for days in 1..=MAX_PENDING as i64 {
        queue.request(back(days)).unwrap();
    }
    let full = queue.request(back(100));
    assert!(matches!(&full, Err(Fail::Bad(message)) if message.contains("62 天在排队")), "{full:?}");
    assert_eq!(queue.status()["jobs"].as_array().unwrap().len(), MAX_PENDING);
    assert_eq!(queue.request(back(5)).unwrap()["id"], 5); // 已经排着的那一天: 还是原来那个任务
    assert!(queue.step().unwrap());
    assert_eq!(queue.request(back(100)).unwrap()["state"], "queued");
    assert_eq!(queue.status()["jobs"].as_array().unwrap().len(), MAX_PENDING + 1); // 62 个没做完的 + 1 个做完的

    // 太早的日期不排: 那时候还没有这个市场, 去拉只是白白问几百次接口
    assert_eq!(MAX_DAYS_BACK, 400);
    let bench = Bench::new("sync-queue-early");
    let queue = slow_series(&bench, Arc::new(FakeApi::new()));
    assert!(queue.request(back(MAX_DAYS_BACK)).is_ok());
    for early in [back(MAX_DAYS_BACK + 1), jiff::civil::date(2001, 1, 1)] {
        let refused = queue.request(early);
        assert!(matches!(&refused, Err(Fail::Bad(message)) if message.contains("400 天")), "{early}: {refused:?}");
    }
    assert_eq!(queue.status()["jobs"].as_array().unwrap().len(), 1);
}

#[test]
fn thread_can_be_stopped() {
    let bench = Bench::new("sync-stop");
    // 线程刚起来就叫停的话, 它多半一圈都还没转, 等于没验。
    // 所以用 auto_days=0(这样它每圈都要看钟), 看钟时说一声: 说了就是已经在循环里, 没事可干正要去歇一会儿(到下一轮收盘后), 这时候再叫停
    let (inside, entered) = mpsc::channel();
    let clock: Clock = Arc::new(move || {
        let _ = inside.send(());
        (MIDNIGHT + 5) as f64 // 今天第一轮刚开始, 没有可拉的
    });
    let engine = Arc::new(Engine::new(bench.cache.clone(), SERIES, shanghai(), 300, 0, clock));
    let syncer = Arc::new(Syncer::new(engine, Arc::new(FakeApi::new()), Settings { pause: 30.0, ..settings(0) }, silent()));
    let (done, finished) = mpsc::channel();
    let worker = {
        let syncer = syncer.clone();
        // 和看板启动时一样起线程(App::start)
        spawn("predict-sync", move || {
            syncer.run();
            let _ = done.send(());
        })
        .unwrap()
    };
    entered.recv_timeout(Duration::from_secs(5)).expect("后台线程应当已经在干活了");
    syncer.stop();
    // join 不能限时, 所以最多等 5 秒它跑完时发来的信号
    assert!(finished.recv_timeout(Duration::from_secs(5)).is_ok(), "要求停下以后线程应当马上结束, 不等歇完");
    worker.join().unwrap();
}

#[test]
fn an_unexpected_crash_is_logged_and_the_thread_goes_on() {
    let bench = Bench::new("sync-crash");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64); // 第一轮已经结束并过了等待时间
    let wire = Tripwire::new(Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT))));
    let lines = Lines::default();
    let syncer = Arc::new(Syncer::new(bench.engine(), wire.clone(), Settings { pause: 0.01, ..settings(0) }, lines.log()));
    let worker = {
        let syncer = syncer.clone();
        spawn("predict-sync", move || syncer.run()).unwrap()
    };
    assert!(eventually(|| lines.joined().contains("后台同步出错")), "{}", lines.joined());
    assert!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap().is_empty());
    // 毛病过去以后, 线程还在, 接着干
    wire.disarm();
    assert!(eventually(|| !bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap().is_empty()), "{}", lines.joined());
    syncer.stop();
    worker.join().unwrap();
}

// ---- 补拉很多天的时候, 今天(和昨天)刚结束的轮次先拉 ---- //

/// 套在假接口外面: 每拉一轮的成交(第一页)之前, 先把这一轮的 slug 交给 `hook`(测试里用它拨钟、叫停)。
struct Hooked {
    api: FakeApi,
    hook: Box<dyn Fn(&str) + Send + Sync>,
}

impl Hooked {
    fn new(api: FakeApi, hook: impl Fn(&str) + Send + Sync + 'static) -> Arc<Hooked> {
        Arc::new(Hooked { api, hook: Box::new(hook) })
    }
}

impl Api for Hooked {
    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        if path == "/orders/matches" && query.get("after").is_none() {
            (self.hook)(query.get("categoryId").unwrap_or_default());
        }
        self.api.get(path, query)
    }
}

/// 这一天的轮次(开始时间)。
fn starts_of(bench: &Bench, day: jiff::civil::Date) -> Vec<i64> {
    bench.engine().slots(day).unwrap().to_vec()
}

/// 每个任务的 [日期, 哪种, 状态, 共几轮, 拉了几轮, 新拉到几轮], 按排进来的先后。
fn jobs(syncer: &Syncer) -> Vec<Value> {
    let status = syncer.status();
    let list = status["jobs"].as_array().unwrap();
    list.iter().map(|job| json!([job["date"], job["kind"], job["state"], job["total"], job["done"], job["fetched"]])).collect()
}

/// 补拉很多天的时候(一天要好几分钟), 今天新结束的轮次不用等它们都拉完:
/// 排着的任务一段(24 轮)一段地拉, 每段之前先补今天刚结束的轮次。
#[test]
fn todays_new_rounds_go_ahead_of_a_long_backfill() {
    assert_eq!(CHUNK, 24);
    let bench = Bench::new("sync-ahead");
    bench.clock.set((MIDNIGHT + 30) as f64); // 今天第一轮还没结束
    let past = shift_date(day(), -3).unwrap();
    let starts = starts_of(&bench, past);
    assert_eq!(starts.len(), 288);
    // 拉到那天第 10 轮的时候, 今天第一轮结束了, 也过了等待时间
    let (clock, tenth) = (bench.clock.clone(), slug_of(starts[9]));
    let api = Hooked::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)), move |slug| {
        if slug == tenth {
            clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
        }
    });
    let syncer = syncer(&bench, api.clone(), 0);
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    let asked = api.api.asked_rounds();
    assert_eq!(asked.iter().position(|slug| *slug == slug_of(MIDNIGHT)), Some(CHUNK), "第一段拉完就先拉今天这一轮");
    // 那一天的每一轮都问了, 也只问了一次
    let mut expected: Vec<String> = starts.iter().map(|start| slug_of(*start)).chain([slug_of(MIDNIGHT)]).collect();
    let mut sorted = asked.clone();
    expected.sort();
    sorted.sort();
    assert_eq!(sorted, expected);
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::from([MIDNIGHT]));
    assert_eq!(jobs(&syncer), [json!([past.to_string(), "manual", "done", 288, 288, 0]), json!(["2026-12-03", "auto", "done", 1, 1, 1])]);
}

/// 刚过零点时, 昨天的最后一轮也一样不用等(今天的先拉); 再往前的(--backfill 3 自动补的那几天)不插队, 等排着的拉完再说。
#[test]
fn the_last_two_days_go_ahead_but_older_days_wait() {
    let bench = Bench::new("sync-ahead-midnight");
    bench.clock.set((MIDNIGHT + WEB_MARGIN - 5) as f64); // 零点刚过: 昨天最后一轮刚结束, 还没过等待时间
    let mut yesterday = starts_of(&bench, shift_date(day(), -1).unwrap());
    let last = yesterday.pop().unwrap();
    for start in yesterday {
        bench.cache.save_round(&RoundResult::new(SERIES, start, State::Missing), (MIDNIGHT + 30) as f64).unwrap(); // 别的轮次都拉过了
    }
    let past = shift_date(day(), -5).unwrap();
    // 拉到第二段里的一轮时, 今天第一轮也结束了: 两天都有刚结束的
    let (clock, trigger) = (bench.clock.clone(), slug_of(starts_of(&bench, past)[30]));
    let api = Hooked::new(FakeApi::new().round(last, usual(last)).round(MIDNIGHT, usual(MIDNIGHT)), move |slug| {
        if slug == trigger {
            clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
        }
    });
    let syncer = syncer(&bench, api.clone(), 3);
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    let asked = api.api.asked_rounds();
    let at = |slug: String| asked.iter().position(|asked| *asked == slug);
    assert_eq!([at(slug_of(MIDNIGHT)), at(slug_of(last))], [Some(2 * CHUNK), Some(2 * CHUNK + 1)], "第二段拉完先拉今天的, 再拉昨天的");
    assert_eq!(asked.len(), 288 + 2, "前天、大前天还没拉的轮次这时候不拉");
    assert_eq!(bench.cache.cached_starts(SERIES, &[last, MIDNIGHT]).unwrap(), HashSet::from([last, MIDNIGHT]));
}

/// API Key 有问题(先补的那一轮拉的时候报 401)以后, 就不再先补了(和自动补拉一样); 正在拉的那天照拉,
/// 拉成了说明 Key 没问题: 不再停着, 刚才没补上的马上再试。
#[test]
fn catching_up_stops_when_the_api_key_is_refused() {
    let bench = Bench::new("sync-ahead-key");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64); // 今天第一轮已经结束; 昨天的 288 轮都还没拉
    let yesterday = starts_of(&bench, shift_date(day(), -1).unwrap());
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)).failing(slug_of(MIDNIGHT), 401));
    let logs = Lines::default();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(1), logs.log());
    let past = shift_date(day(), -3).unwrap();
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    assert!(logs.joined().contains("同步先停下: boom") && logs.joined().contains("同步恢复了"), "{}", logs.joined());
    assert_eq!(syncer.status()["blocked"], Value::Null);
    let asked = api.asked_rounds();
    // 今天这一轮刚收盘: 先问了一下, 问的时候就报了 401, 没去拉全; 以后也不再先补
    assert_eq!(api.peeked_rounds(), [slug_of(MIDNIGHT)], "报了 401 就不再先补");
    assert!(!asked.contains(&slug_of(MIDNIGHT)));
    assert!(!asked.iter().any(|slug| yesterday.iter().any(|start| *slug == slug_of(*start))), "昨天的也不先补了");
    assert_eq!(asked.len(), 288, "排着的那天照拉");
    let states: Vec<Value> = jobs(&syncer).iter().map(|job| json!([job[0], job[1], job[2]])).collect();
    assert_eq!(states, [json!([past.to_string(), "manual", "done"]), json!(["2026-12-03", "auto", "error"])]);
    // 再试还是 401: 这回没有别的能拉成, 停下等到点
    assert!(syncer.step().unwrap());
    assert_eq!(syncer.status()["blocked"], "boom");
    assert!(!syncer.step().unwrap());
    assert_eq!(api.peeked_rounds().len(), 2);
}

/// 先补的那一步出了意料之外的毛病: 说一次(不是每段都说), 排着的照拉, 这个任务剩下的段就不再先补了。
#[test]
fn a_crash_while_catching_up_does_not_stop_the_backfill() {
    let bench = Bench::new("sync-ahead-crash");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64); // 今天第一轮已经结束
    let (today, tries) = (slug_of(MIDNIGHT), Arc::new(AtomicUsize::new(0)));
    let counted = tries.clone();
    let api = Hooked::new(FakeApi::new(), move |slug| {
        if slug == today {
            counted.fetch_add(1, Ordering::Relaxed);
            panic!("意料之外");
        }
    });
    let logs = Lines::default();
    let syncer = Syncer::new(bench.engine(), api.clone(), settings(0), logs.log());
    let past = shift_date(day(), -3).unwrap();
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    assert_eq!(jobs(&syncer), [json!([past.to_string(), "manual", "done", 288, 288, 0]), json!(["2026-12-03", "auto", "error", 1, 0, 0])]);
    let said: Vec<String> = logs.all().into_iter().filter(|line| line.contains("先拉今天新结束的轮次时出错")).collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(&format!("等 {past} 拉完再拉")), "{said:?}");
    assert_eq!(tries.load(Ordering::Relaxed), 1, "剩下的段不再先补");
    assert_eq!(api.api.asked_rounds().len(), 288, "排着的那天照拉(出事的那一次没到假 API)");
}

/// 不自动拉(--backfill -1)的话, 拉排着的日子时也不先补今天的: 一切照页面上排的来。
#[test]
fn no_catching_up_without_automatic_fetching() {
    let bench = Bench::new("sync-ahead-off");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64); // 今天第一轮已经结束, 也过了等待时间
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)));
    let syncer = syncer(&bench, api.clone(), -1);
    let past = shift_date(day(), -3).unwrap();
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    let asked = api.asked_rounds();
    assert!(!asked.contains(&slug_of(MIDNIGHT)), "今天的这一轮不先补");
    assert_eq!(asked.len(), 288);
    assert_eq!(jobs(&syncer), [json!([past.to_string(), "manual", "done", 288, 288, 0])]);
}

/// 今天自己的任务也分段拉: 每一轮只问一次(不会因为"先补今天的"再问一遍), 进度一直往上数; 比它早的昨天不插队。
#[test]
fn a_long_job_goes_part_by_part() {
    let bench = Bench::new("sync-parts");
    bench.clock.set((MIDNIGHT + 30 * 300 + WEB_MARGIN) as f64); // 今天已经结束了 30 轮(比一段多)
    // 第一段里拉到一轮有成交的、一轮出错的: 最后的结果要把每一段的都算上
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)).failing(slug_of(MIDNIGHT + 300), 500));
    let syncer = syncer(&bench, api.clone(), 1); // 昨天的 288 轮都还没拉
    syncer.request(day()).unwrap();
    assert!(syncer.step().unwrap());
    let mut asked = api.asked_rounds();
    let mut expected: Vec<String> = (0..30).map(|n| slug_of(MIDNIGHT + n * 300)).collect();
    asked.sort();
    expected.sort();
    assert_eq!(asked, expected, "每一轮只问一次");
    assert_eq!(jobs(&syncer), [json!(["2026-12-03", "manual", "done", 30, 30, 1])]);
    assert_eq!(syncer.status()["jobs"][0]["failed"], 1);
}

/// 排满了(62 天)也照样先补今天的: 自动的任务不占排队的名额。
#[test]
fn catching_up_needs_no_free_place_in_the_queue() {
    let bench = Bench::new("sync-ahead-full");
    // 半天一轮的系列(一天只有 2 轮, 在当地 8 点和 20 点开始): 今天第一轮已经结束, 也过了等待时间
    let engine = Arc::new(Engine::new(bench.cache.clone(), SERIES, shanghai(), 43_200, 0, bench.clock.clock()));
    let first = engine.slots(day()).unwrap()[0];
    bench.clock.set((first + 43_200 + WEB_MARGIN) as f64);
    assert_eq!(engine.today(), day());
    let api = Arc::new(FakeApi::new());
    let queue = Syncer::new(engine, api.clone(), settings(0), silent());
    for back in 1..=MAX_PENDING as i64 {
        queue.request(shift_date(day(), -back).unwrap()).unwrap();
    }
    assert!(queue.step().unwrap());
    assert_eq!(api.asked_rounds().first(), Some(&slug_of(first)), "先补今天的");
    let caught: Vec<Value> = jobs(&queue).into_iter().filter(|job| job[1] == "auto").collect();
    assert_eq!(caught, [json!(["2026-12-03", "auto", "done", 1, 1, 0])]);
}

/// 叫停以后不再开始下一段。
#[test]
fn stopping_takes_effect_before_the_next_part() {
    let bench = Bench::new("sync-parts-stop");
    bench.clock.set((MIDNIGHT + 30) as f64);
    let past = shift_date(day(), -3).unwrap();
    let later: Arc<OnceLock<Weak<Syncer>>> = Arc::default();
    let api = {
        let (clock, later, tenth) = (bench.clock.clone(), later.clone(), slug_of(starts_of(&bench, past)[9]));
        Hooked::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)), move |slug| {
            if slug == tenth {
                clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
            }
            // 第一段拉完、先补今天这一轮的时候(先问一下结算了没有那一下)叫停
            if slug == slug_of(MIDNIGHT) {
                later.get().and_then(Weak::upgrade).expect("还在").stop();
            }
        })
    };
    let syncer = Arc::new(syncer(&bench, api.clone(), 0));
    assert!(later.set(Arc::downgrade(&syncer)).is_ok());
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    assert_eq!(api.api.asked_rounds().len(), CHUNK, "叫停以后没再开始下一段, 今天那一轮也没去拉全");
    assert_eq!(api.api.peeked_rounds(), [slug_of(MIDNIGHT)]);
    let states: Vec<Value> = jobs(&syncer).iter().map(|job| json!([job[1], job[2]])).collect();
    assert_eq!(states, [json!(["manual", "cancelled"]), json!(["auto", "cancelled"])]);
}

/// 先补今天那一轮的时候叫停: 昨天刚结束的那一轮也不再先补(不再排新的任务), 排着的也停下。
#[test]
fn stopping_while_catching_up_stops_it_too() {
    let bench = Bench::new("sync-ahead-stop");
    bench.clock.set((MIDNIGHT + WEB_MARGIN - 5) as f64); // 零点刚过: 昨天最后一轮刚结束, 还没过等待时间
    let mut yesterday = starts_of(&bench, shift_date(day(), -1).unwrap());
    let last = yesterday.pop().unwrap();
    for start in yesterday {
        bench.cache.save_round(&RoundResult::new(SERIES, start, State::Missing), (MIDNIGHT + 30) as f64).unwrap(); // 别的轮次都拉过了
    }
    let past = shift_date(day(), -3).unwrap();
    let later: Arc<OnceLock<Weak<Syncer>>> = Arc::default();
    let api = {
        let (clock, later, tenth) = (bench.clock.clone(), later.clone(), slug_of(starts_of(&bench, past)[9]));
        Hooked::new(FakeApi::new().round(last, usual(last)).round(MIDNIGHT, usual(MIDNIGHT)), move |slug| {
            if slug == tenth {
                clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64); // 今天第一轮、昨天最后一轮都过了等待时间
            }
            if slug == slug_of(MIDNIGHT) {
                later.get().and_then(Weak::upgrade).expect("还在").stop();
            }
        })
    };
    let syncer = Arc::new(syncer(&bench, api.clone(), 1));
    assert!(later.set(Arc::downgrade(&syncer)).is_ok());
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    let asked = api.api.asked_rounds();
    assert_eq!(asked.len(), CHUNK, "{asked:?}");
    assert_eq!(api.api.peeked_rounds(), [slug_of(MIDNIGHT)], "昨天那一轮没再去问、去拉");
    let states: Vec<Value> = jobs(&syncer).iter().map(|job| json!([job[0], job[1], job[2]])).collect();
    assert_eq!(states, [json!([past.to_string(), "manual", "cancelled"]), json!(["2026-12-03", "auto", "cancelled"])]);
}

/// 拉的时候代码里出了意料之外的毛病(panic): 这个任务算出错, 不会一直挂着"正在拉取"(页面上的进度就停在那里了);
/// 原因交给外面记进运行窗口。毛病过去以后照常拉。
#[test]
fn a_crash_while_fetching_ends_the_job_with_an_error() {
    let bench = Bench::new("sync-crash-job");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let wire = Tripwire::new(Arc::new(FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT))));
    let syncer = syncer(&bench, wire.clone(), 0);
    let crashed = syncer.step();
    assert!(matches!(crashed, Err(Fail::Internal(_))), "{crashed:?}");
    let status = syncer.status();
    assert_eq!(json!([last_job(&status)["state"], last_job(&status)["error"]]), json!(["error", "意外中断了, 详情见运行窗口"]));
    wire.disarm();
    assert!(syncer.step().unwrap());
    let states: Vec<Value> = jobs(&syncer).iter().map(|job| job[2].clone()).collect();
    assert_eq!(states, ["error", "done"]);
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::from([MIDNIGHT]));
}

#[test]
fn sync_rounds_tracking_propagates_yielding_into_worker_threads() {
    let bench = Bench::new("sync-yield-workers");
    let flags: Arc<Mutex<Vec<bool>>> = Arc::default();
    let seen = flags.clone();
    let api = Hooked::new(
        FakeApi::new().round(MIDNIGHT, usual(MIDNIGHT)).round(MIDNIGHT + 300, usual(MIDNIGHT + 300)),
        move |_| {
            seen.lock().unwrap().push(crate::client::is_yielding());
        },
    );
    let engine = bench.engine();
    let rebate = rate();
    let job = crate::rank::Sync {
        cache: &engine.cache,
        api: api.as_ref(),
        series: &engine.series,
        rebate_rate: &rebate,
        interval: engine.interval,
        now_ts: engine.now(),
        workers: 2,
    };
    let report = crate::client::yielding(|| {
        crate::rank::sync_rounds_tracking(&job, &[MIDNIGHT, MIDNIGHT + 300], None, None, None, None).unwrap()
    });
    assert_eq!(report.fetched, 2);
    let recorded = flags.lock().unwrap();
    assert!(!recorded.is_empty());
    assert!(recorded.iter().all(|v| *v), "子工作线程必须继承 client::yielding 状态: {recorded:?}");
}
