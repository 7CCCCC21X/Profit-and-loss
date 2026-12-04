//! 后台同步。

use std::collections::HashSet;
use std::sync::{mpsc, Arc, RwLock};
use std::time::Duration;

use serde_json::{json, Value};

use super::support::*;
use crate::clock::shift_date;
use crate::web::engine::Engine;
use crate::web::sync::{Settings, Syncer, KEEP_FINISHED, MAX_DAYS_BACK, MAX_PENDING};
use crate::web::{silent, spawn, Clock, Fail, SharedApi, RETRY_SOON, WEB_MARGIN};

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

#[test]
fn yesterday_is_backfilled_only_when_asked() {
    let bench = Bench::new("sync-yesterday");
    bench.clock.set((MIDNIGHT + WEB_MARGIN + 5) as f64); // 今天第一轮刚开始; 昨天的 288 轮都结束了
    let api = Arc::new(FakeApi::new());
    assert!(!syncer(&bench, api.clone(), 0).step().unwrap());
    assert!(api.calls().is_empty());
    assert!(!syncer(&bench, api.clone(), -1).step().unwrap());
    assert!(syncer(&bench, api.clone(), 1).step().unwrap()); // 昨天的都查不到(还没到认定不存在的时限)
    assert_eq!(api.count("/orders/matches"), 288);
}

#[test]
fn unsettled_round_is_retried_after_a_pause() {
    let bench = Bench::new("sync-unsettled");
    bench.clock.set((MIDNIGHT + 300 + WEB_MARGIN) as f64);
    let market = make_market(7, MIDNIGHT, None); // 结束了但平台还没结算
    let api = Arc::new(FakeApi::new().round(MIDNIGHT, vec![taker_buy(market, ME, UP, "100", "0.5")]));
    let syncer = syncer(&bench, api.clone(), 0);
    assert!(syncer.step().unwrap());
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::new());
    assert!(!syncer.step().unwrap()); // 刚试过, 先等等
    assert_eq!(api.count("/orders/matches"), 1);
    assert_eq!(syncer.pending(day(), false).unwrap(), [MIDNIGHT]);

    api.set_round(MIDNIGHT, usual(MIDNIGHT)); // 平台结算了
    bench.clock.advance(RETRY_SOON + 1.0);
    assert!(syncer.step().unwrap());
    assert_eq!(bench.cache.cached_starts(SERIES, &[MIDNIGHT]).unwrap(), HashSet::from([MIDNIGHT]));
}

#[test]
fn bad_api_key_stops_auto_sync_until_the_user_retries() {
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
    assert!(!syncer.step().unwrap()); // Key 有问题: 不再自动重试, 免得刷屏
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
    // 所以用 auto_days=0(这样它每圈都要看钟), 看钟时说一声: 说了就是已经在循环里, 没事可干正要去歇 30 秒, 这时候再叫停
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
    assert!(finished.recv_timeout(Duration::from_secs(5)).is_ok(), "要求停下以后线程应当马上结束, 不等歇完那 30 秒");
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
