//! 停更自愈、停更提醒和新协议保护:
//! Key 被拒绝 / 缓存写不进去以后自动再试, 一轮读不懂不拖累别的轮次, 停更满 10 分钟推一条 Telegram、恢复了再推一条,
//! 换到新协议的轮次不存成"没人交易"、提前一天提醒。全部用假接口和假 Telegram, 不访问网络。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde_json::{json, Value};

use super::site::*;
use crate::api::ApiError;
use crate::client::{Api, HttpReply, Query, Silence};
use crate::fixtures::{make_market, FakeApi};
use crate::rounds::State;
use crate::web::flags::Poster;
use crate::web::health::{span_text, Cause, Health, Source, ALERT_AFTER, ALERT_GAP, FINE_AFTER};
use crate::web::sync::{Settings, Syncer, AHEAD_EVERY, BROKEN_WAITS, KEY_WAITS, STORE_WAITS, UNREACHED_AFTER};
use crate::web::telegram::{TelegramConfig, TelegramNotifier};
use crate::web::{RETRY_LATER, WEB_MARGIN};

/// 套在假接口外面: 整个接口能一下子"坏掉"(每个请求都答同一个状态码), 分类按一条时间线写协议。
struct Line {
    api: RwLock<FakeApi>,
    /// 0 = 正常; 别的 = 每个请求都答这个状态码
    down: AtomicU16,
    /// 从哪一轮起分类里写 PREDICT; None = 一直是老协议。分类里没有单独给的轮次才照这个写
    switch: Mutex<Option<i64>>,
    /// 最多建好了到哪一轮(再往后是 404)
    built: Mutex<i64>,
    /// 客户端说的"启动以后一次都没通过"(见 Api::silent)
    silence: Mutex<Option<Silence>>,
}

impl Line {
    fn new(api: FakeApi) -> Arc<Line> {
        Arc::new(Line { api: RwLock::new(api), down: AtomicU16::new(0), switch: Mutex::new(None), built: Mutex::new(i64::MAX), silence: Mutex::default() })
    }

    /// 从发出第一个请求起 `lasted` 秒了, 一次都没通过; `None` 是通了。
    fn silent_for(&self, lasted: Option<f64>, reason: Option<&str>) {
        *self.silence.lock().unwrap() = lasted.map(|lasted| Silence { lasted, reason: reason.map(str::to_string), trades_only: false });
    }

    fn down(&self, status: u16) {
        self.down.store(status, Ordering::SeqCst);
    }

    fn set_round(&self, start: i64, events: Vec<Value>) {
        self.api.read().unwrap().set_round(start, events);
    }

    fn switch_from(&self, start: Option<i64>) {
        *self.switch.lock().unwrap() = start;
    }

    fn asked(&self, prefix: &str) -> usize {
        self.api.read().unwrap().count(prefix)
    }
}

impl Api for Line {
    fn silent(&self) -> Option<Silence> {
        self.silence.lock().unwrap().clone()
    }

    fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
        let status = self.down.load(Ordering::SeqCst);
        if status != 0 {
            return Err(ApiError { status, message: format!("HTTP {status}: 假装坏了"), reset: None });
        }
        let api = self.api.read().unwrap();
        let answer = api.get(path, query);
        let Some(slug) = path.strip_prefix("/categories/") else {
            return answer;
        };
        if answer.is_ok() {
            return answer;
        }
        let start: i64 = slug.rsplit('-').next().unwrap().parse().unwrap();
        if start > *self.built.lock().unwrap() {
            return answer; // 还没建出来
        }
        let foreign = self.switch.lock().unwrap().is_some_and(|from| start >= from);
        let market = make_market(market_id_of(start), start, Some("Up"));
        Ok(json!({"data": {"slug": slug, "protocol": if foreign { "PREDICT" } else { "LEGACY" }, "markets": [market]}}))
    }
}

/// 假 Telegram: 记下发出去的正文; `broken` 时连不上。
#[derive(Clone, Default)]
struct Phone {
    said: Arc<Mutex<Vec<String>>>,
    broken: Arc<Mutex<bool>>,
}

impl Phone {
    fn said(&self) -> Vec<String> {
        self.said.lock().unwrap().clone()
    }

    fn cut(&self, broken: bool) {
        *self.broken.lock().unwrap() = broken;
    }
}

impl Poster for Phone {
    fn post(&self, _url: &str, body: &[u8], _headers: &[(&str, &str)], _timeout: f64) -> Result<HttpReply, String> {
        if *self.broken.lock().unwrap() {
            return Ok(HttpReply { status: 400, headers: Vec::new(), body: br#"{"ok":false,"description":"unreachable"}"#.to_vec() });
        }
        let body: Value = serde_json::from_slice(body).unwrap();
        self.said.lock().unwrap().push(body["text"].as_str().unwrap().to_string());
        Ok(HttpReply { status: 200, headers: Vec::new(), body: br#"{"ok":true,"result":{"message_id":1}}"#.to_vec() })
    }
}

fn notifier(bench: &Bench, phone: &Phone, lines: &Lines) -> Arc<TelegramNotifier> {
    let mut config = TelegramConfig::from_inputs(Some("123456:HealthSecretToken"), Some("-100123"), None, Some("https://tg.test"), Some("https://board.example.com")).unwrap().unwrap();
    config.settings_path = Some(bench.dir.0.join("telegram.json"));
    Arc::new(TelegramNotifier::new(Some(config), Some(Arc::new(phone.clone())), None, shanghai(), SERIES.into(), 1, lines.log()))
}

fn syncer(bench: &Bench, api: Arc<Line>, lines: &Lines) -> Arc<Syncer> {
    let settings = Settings { workers: 2, auto_days: 0, ..Settings::new(rate()) };
    Arc::new(Syncer::new(bench.engine(), api, settings, lines.log()))
}

fn health(bench: &Bench, telegram: Arc<TelegramNotifier>, syncers: &[(&str, Arc<Syncer>)], lines: &Lines) -> Health {
    let health = Health::new(telegram, shanghai(), bench.clock.clock(), lines.log());
    health.bind(
        syncers
            .iter()
            .map(|(label, syncer)| Source { series: SERIES.into(), label: label.to_string(), interval: 300, syncer: syncer.clone() })
            .collect(),
    );
    health
}

/// 第 `index` 轮的开始时间。
fn at(index: i64) -> i64 {
    MIDNIGHT + index * 300
}

/// 钟拨到第 `index` 轮收盘、到点该去拉的时候。
fn after_close(bench: &Bench, index: i64) {
    bench.clock.set((at(index + 1) + WEB_MARGIN) as f64);
}

fn usual(start: i64) -> Vec<Value> {
    round_events(start, &Trade::default())
}

/// 一轮有 `count` 笔成交(热闹的市场)。
fn busy_round(start: i64, count: usize) -> Vec<Value> {
    (0..count).flat_map(|index| round_events(start, &Trade { second: 10 + index as i64, ..Trade::default() })).collect()
}

fn cached(bench: &Bench, starts: &[i64]) -> HashSet<i64> {
    bench.cache.cached_starts(SERIES, starts).unwrap()
}

/// 把能做的都做完。
fn drain(syncer: &Syncer) {
    for _ in 0..50 {
        if !syncer.step().unwrap() {
            return;
        }
    }
    panic!("一直有事做");
}

/// Key 被拒绝(401 / 403)以后自己再试, 不用重启: 一次比一次隔得久, 最多半小时; 好了马上接着拉, 说一声停了多久。
#[test]
fn a_refused_key_is_tried_again_by_itself() {
    let bench = Bench::new("health-key");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let syncer = syncer(&bench, api.clone(), &lines);
    after_close(&bench, 0);
    api.down(403);
    assert!(syncer.step().unwrap());
    let began = bench.clock.get();
    let mut tries = 0;
    for wait in KEY_WAITS.iter().chain([&KEY_WAITS[KEY_WAITS.len() - 1]]) {
        let status = syncer.status();
        assert_eq!(status["blocked"], "HTTP 403: 假装坏了");
        assert_eq!(status["retryAt"], json!((bench.clock.get() + wait) as i64));
        let trouble = syncer.report().trouble.unwrap();
        assert_eq!((trouble.cause, trouble.since), (Cause::Key, began), "从头一次被拒绝的时候算起");
        // 没到点: 不问
        bench.clock.advance(wait - 1.0);
        assert!(!syncer.step().unwrap(), "等 {wait} 秒的时候不该问");
        bench.clock.advance(1.0);
        assert!(syncer.step().unwrap(), "等满 {wait} 秒该再问");
        tries += 1;
    }
    assert_eq!(tries, 7);
    assert_eq!(lines.all().iter().filter(|line| line.contains("同步先停下")).count(), 1, "同一个原因只说一次: {:?}", lines.all());
    // 平台好了: 到点自己接着拉
    api.down(0);
    bench.clock.advance(KEY_WAITS[KEY_WAITS.len() - 1]);
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(0)]), HashSet::from([at(0)]));
    assert_eq!(syncer.status()["blocked"], Value::Null);
    assert_eq!(syncer.report().trouble, None);
    assert!(lines.joined().contains("同步恢复了(停了 2 小时 8 分钟)"), "{}", lines.joined());
}

/// 用户点的"拉取"碰上 Key 被拒绝: 不算失败, 留在队里, 好了自己接着拉完; 停着的时候排着的几天也不会一个个白白失败。
#[test]
fn queued_days_wait_for_the_key_instead_of_failing() {
    let bench = Bench::new("health-key-queue");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let settings = Settings { workers: 4, auto_days: -1, ..Settings::new(rate()) };
    let syncer = Syncer::new(bench.engine(), api.clone(), settings, lines.log());
    after_close(&bench, 0);
    api.down(401);
    let past = crate::clock::shift_date(day(), -2).unwrap();
    syncer.request(day()).unwrap();
    syncer.request(past).unwrap();
    assert!(syncer.step().unwrap());
    let states = |syncer: &Syncer| -> Vec<String> {
        syncer.status()["jobs"].as_array().unwrap().iter().map(|job| job["state"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(states(&syncer), ["queued", "queued"]);
    assert!(!syncer.step().unwrap(), "停着的时候不去碰排着的");
    api.down(0);
    bench.clock.advance(KEY_WAITS[0]);
    drain(&syncer);
    assert_eq!(states(&syncer), ["done", "done"]);
    assert_eq!(cached(&bench, &[at(0)]).len(), 1);
}

/// 几个市场用同一个 Key: 一个市场通了, 别的停着的马上再试; 只有一个市场不让读的话, 试过两次以后还是按自己的间隔来。
#[test]
fn another_market_getting_through_releases_a_refused_key() {
    let bench = Bench::new("health-key-shared");
    let lines = Lines::default();
    let key_ok = Arc::new(Mutex::new(f64::MIN));
    let make = |api: Arc<Line>| {
        let settings = Settings { workers: 1, auto_days: 0, ..Settings::new(rate()) };
        Syncer::new(bench.engine(), api, settings, lines.log()).with_key_ok(key_ok.clone())
    };
    let bad = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let syncer = make(bad.clone());
    after_close(&bench, 0);
    bad.down(401);
    for round in 0..3 {
        assert!(syncer.step().unwrap(), "第 {round} 次");
        assert!(!syncer.step().unwrap());
        // 别的市场通了
        bench.clock.advance(1.0);
        *key_ok.lock().unwrap() = bench.clock.get();
    }
    assert!(!syncer.step().unwrap(), "连着三次只有它不行: 到点再说");
    bench.clock.advance(KEY_WAITS[2]);
    bad.down(0);
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(0)]).len(), 1);
}

/// 一轮的成交读不懂(接口多了一种买卖方式、少了一项): 只跳过这一轮, 前后的照拉; 隔 5、15、30、60 分钟再试它, 数据好了就补上。
/// 以前一轮坏数据会让这个市场一直停着, 要重启看板。
#[test]
fn an_unreadable_round_does_not_stop_the_market() {
    let bench = Bench::new("health-broken");
    let lines = Lines::default();
    let mut odd = usual(at(1));
    odd[0]["taker"]["quoteType"] = json!("Swap");
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))).round(at(1), odd).round(at(2), usual(at(2))));
    let syncer = syncer(&bench, api.clone(), &lines);
    after_close(&bench, 2);
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(0), at(1), at(2)]), HashSet::from([at(0), at(2)]));
    let status = syncer.status();
    assert_eq!((&status["blocked"], &status["brokenCount"]), (&Value::Null, &json!(1)));
    assert_eq!(status["broken"][0]["start"], json!(at(1)));
    assert!(status["broken"][0]["reason"].as_str().unwrap().contains("读不懂"), "{status}");
    assert_eq!(syncer.report().trouble, None, "后面的轮次照常有结果: 不算停更");
    let asked = |api: &Line| api.api.read().unwrap().asked_rounds().iter().filter(|slug| **slug == slug_of(at(1))).count();
    let mut count = asked(&api);
    for wait in BROKEN_WAITS {
        bench.clock.advance(wait - 1.0);
        drain(&syncer);
        assert_eq!(asked(&api), count, "还没到点({wait} 秒)就又问了");
        bench.clock.advance(1.0);
        drain(&syncer);
        count += 1;
        assert_eq!(asked(&api), count, "到点({wait} 秒)该再问一次");
    }
    // 接口那边改好了(或者看板更新了): 下次再试就补上
    api.set_round(at(1), usual(at(1)));
    bench.clock.advance(BROKEN_WAITS[BROKEN_WAITS.len() - 1]);
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(1)]).len(), 1);
    assert_eq!(syncer.status()["brokenCount"], json!(0));
}

/// 每一轮都读不懂了(平台改了格式): 这个市场算停更, 原因写得出来。
#[test]
fn every_round_unreadable_counts_as_stopped() {
    let bench = Bench::new("health-broken-all");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let syncer = syncer(&bench, api.clone(), &lines);
    after_close(&bench, 0);
    drain(&syncer);
    for index in 1..4 {
        let mut odd = usual(at(index));
        odd[0]["taker"]["quoteType"] = json!("Swap");
        api.set_round(at(index), odd);
        after_close(&bench, index);
        drain(&syncer);
    }
    let report = syncer.report();
    let trouble = report.trouble.unwrap();
    assert_eq!((report.latest, trouble.cause), (Some(at(0)), Cause::Data));
    assert_eq!(trouble.since, (at(2) + WEB_MARGIN) as f64, "从第一轮读不懂的时候算起");
}

/// 缓存写不进去(盘满了、只读了): 停下, 到点先往库里试写一笔, 写得进去才接着拉; 其间不白问接口。
#[test]
fn a_cache_that_cannot_be_written_recovers_by_itself() {
    let bench = Bench::new("health-store");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let syncer = syncer(&bench, api.clone(), &lines);
    after_close(&bench, 0);
    for table in ["rounds", "round_checks"] {
        bench.cache.execute(&format!("CREATE TRIGGER deny_{table} BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'disk is full'); END")).unwrap();
    }
    assert!(syncer.step().unwrap());
    let trouble = syncer.report().trouble.unwrap();
    assert_eq!(trouble.cause, Cause::Store);
    assert!(trouble.reason.contains("disk is full"), "{trouble:?}");
    let asked = api.asked("/orders/matches");
    for wait in STORE_WAITS {
        bench.clock.advance(wait - 1.0);
        assert!(!syncer.step().unwrap());
        bench.clock.advance(1.0);
        assert!(!syncer.step().unwrap(), "试写还是不行: 接着等");
    }
    assert_eq!(api.asked("/orders/matches"), asked, "写不进去的时候不去问接口");
    for table in ["rounds", "round_checks"] {
        bench.cache.execute(&format!("DROP TRIGGER deny_{table}")).unwrap();
    }
    bench.clock.advance(STORE_WAITS[STORE_WAITS.len() - 1]);
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(0)]).len(), 1);
    assert_eq!(syncer.report().trouble, None);
}

/// 停更满 10 分钟推一条(几个市场合成一条), 不重复推; 恢复了再推一条。Bot Token 不出现在运行窗口里。
#[test]
fn a_stop_of_ten_minutes_is_pushed_once_and_so_is_the_recovery() {
    let bench = Bench::new("health-push");
    let (phone, lines) = (Phone::default(), Lines::default());
    let api = Line::new(FakeApi::new());
    for index in 0..40 {
        api.set_round(at(index), usual(at(index)));
    }
    let first = syncer(&bench, api.clone(), &lines);
    let other = Bench::new("health-push-other");
    let second = {
        let settings = Settings { workers: 1, auto_days: 0, ..Settings::new(rate()) };
        let engine = Arc::new(crate::web::engine::Engine::new(other.cache.clone(), SERIES, shanghai(), 300, 0, bench.clock.clock()));
        Arc::new(Syncer::new(engine, api.clone(), settings, lines.log()))
    };
    let health = health(&bench, notifier(&bench, &phone, &lines), &[("BTC 5 分钟", first.clone()), ("ETH <5> 分钟", second.clone())], &lines);
    after_close(&bench, 0);
    drain(&first);
    drain(&second);
    assert_eq!(health.look(), 0);
    let fine = health.json();
    assert_eq!(fine["markets"][0], json!({"series": SERIES, "label": "BTC 5 分钟", "interval": 300, "latest": at(1), "trouble": null, "switch": null}));

    // 00:10:08 起接口全挂
    api.down(500);
    after_close(&bench, 1);
    let mut minutes = 0;
    while phone.said().is_empty() {
        drain(&first);
        drain(&second);
        health.look();
        bench.clock.advance(30.0);
        minutes += 1;
        assert!(minutes < 60, "一直没推: {}", lines.joined());
    }
    let since = (at(2) + WEB_MARGIN) as f64;
    let waited = bench.clock.get() - 30.0 - since;
    assert!((ALERT_AFTER..ALERT_AFTER + 60.0).contains(&waited), "停更 {waited} 秒才推");
    let said = phone.said();
    assert_eq!(said.len(), 1);
    assert!(said[0].contains("看板停更了") && said[0].contains("BTC 5 分钟") && said[0].contains("ETH &lt;5&gt; 分钟"), "{said:?}");
    assert!(said[0].contains("停在 00:05") && said[0].contains("接口出错") && said[0].contains("先别照着它下单"), "{said:?}");
    let shown = health.json();
    assert_eq!(shown["markets"][1]["trouble"]["cause"], "api");
    assert_eq!(shown["markets"][1]["latest"], json!(at(1)));

    // 还没好: 半小时里不再推
    for _ in 0..40 {
        bench.clock.advance(30.0);
        drain(&first);
        drain(&second);
        health.look();
    }
    assert_eq!(phone.said().len(), 1);

    // 好了: 缺的都补上, 满一分钟推一条"恢复"
    api.down(0);
    bench.clock.advance(RETRY_LATER);
    drain(&first);
    drain(&second);
    health.look();
    assert_eq!(phone.said().len(), 1, "刚好了先看一分钟");
    bench.clock.advance(FINE_AFTER);
    health.look();
    let said = phone.said();
    assert_eq!(said.len(), 2);
    assert!(said[1].contains("恢复更新了") && said[1].contains("一共 2 个市场") && said[1].contains("分钟"), "{said:?}");
    bench.clock.advance(3600.0);
    drain(&first);
    drain(&second);
    health.look();
    assert_eq!(phone.said().len(), 2);
    assert!(!lines.joined().contains("HealthSecretToken"));
    drop(other);
}

/// 重启正好赶上接口出问题, 一次都没连上过: 满几秒就写出来, 不用等哪一轮拉失败、再满三分钟; 满 10 分钟照样推 Telegram。
/// 刚启动那几秒不说(正常的话一两秒就通了); 一通就不算了, 之后再出错照平时的规矩。
#[test]
fn a_restart_without_the_api_is_told_right_away() {
    let bench = Bench::new("health-restart");
    let (phone, lines) = (Phone::default(), Lines::default());
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))).round(at(1), usual(at(1))));
    after_close(&bench, 0);
    drain(&syncer(&bench, api.clone(), &lines));
    // 停了一个小时, 再启动
    bench.clock.advance(3600.0);
    let now = bench.clock.get();
    let syncer = syncer(&bench, api.clone(), &lines);
    let health = health(&bench, notifier(&bench, &phone, &lines), &[("BTC 5 分钟", syncer.clone())], &lines);
    let trouble = || health.json()["markets"][0]["trouble"].clone();

    // 第一个请求刚发出去: 先不说, 也不算卡住
    api.silent_for(Some(UNREACHED_AFTER - 0.5), None);
    assert_eq!((trouble(), syncer.report().trouble), (Value::Null, None));
    // 满几秒了, 还没有一轮拉失败过: 说出来, 从第一个请求算起; 每天的小结先等几分钟, 不当它卡死了
    api.silent_for(Some(UNREACHED_AFTER), None);
    let told = json!({"cause": "unreached", "since": (now - UNREACHED_AFTER) as i64, "reason": "看板启动以后还没连上 Predict 接口(一直没有回应)", "retryAt": null});
    assert_eq!(trouble(), told);
    assert!(!health.stuck(SERIES));
    // 知道原因以后写原因; 有一轮拉失败了也还是这一条, 不换来换去
    api.silent_for(Some(40.0), Some("HTTP 502: 网关出错"));
    api.down(502);
    drain(&syncer);
    assert_eq!(trouble()["cause"], "unreached");
    assert_eq!(trouble()["reason"], "看板启动以后还没连上 Predict 接口(HTTP 502: 网关出错)");
    assert_eq!(syncer.report().latest, Some(at(0)), "以前存下来的还在");
    api.silent_for(Some(200.0), Some("HTTP 502: 网关出错"));
    assert!(health.stuck(SERIES));
    let (fine, text) = health.summary().unwrap();
    assert!(!fine && text.contains("停在 00:05") && text.contains("还没连上 Predict 接口"), "{text}");

    // 满 10 分钟推一条, 不重复推
    assert_eq!((health.look(), phone.said().len()), (0, 0));
    api.silent_for(Some(ALERT_AFTER), Some("HTTP 502: 网关出错"));
    assert_eq!((health.look(), health.look()), (1, 0));
    assert!(phone.said()[0].contains("看板停更了") && phone.said()[0].contains("看板启动以后还没连上 Predict 接口"), "{:?}", phone.said());

    // 接口通了: 马上不写了, 缺的那些轮接着补上, 满一分钟推恢复
    api.silent_for(None, None);
    api.down(0);
    bench.clock.advance(RETRY_LATER);
    drain(&syncer);
    assert_eq!((trouble(), syncer.report().latest), (Value::Null, Some(at(13))));
    health.look();
    bench.clock.advance(FINE_AFTER);
    health.look();
    assert!(phone.said().last().unwrap().contains("恢复更新了"), "{:?}", phone.said());
}

/// 不自动拉的看板(--backfill -1)没有"停更"这回事: 没连上过也不说。
#[test]
fn a_board_that_never_fetches_by_itself_does_not_complain() {
    let bench = Bench::new("health-manual");
    let api = Line::new(FakeApi::new());
    let settings = Settings { workers: 1, auto_days: -1, ..Settings::new(rate()) };
    let syncer = Syncer::new(bench.engine(), api.clone(), settings, Lines::default().log());
    api.silent_for(Some(60.0), Some("HTTP 502"));
    assert_eq!(syncer.report().trouble, None);
}

/// 停更的时候 Telegram 也发不出去(多半是整个网络断了): 好了以后补一条, 说停过多久、当时为什么。
#[test]
fn a_stop_that_could_not_be_pushed_is_told_afterwards() {
    let bench = Bench::new("health-late");
    let (phone, lines) = (Phone::default(), Lines::default());
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))).round(at(1), usual(at(1))));
    let syncer = syncer(&bench, api.clone(), &lines);
    let health = health(&bench, notifier(&bench, &phone, &lines), &[("BTC 5 分钟", syncer.clone())], &lines);
    after_close(&bench, 0);
    api.down(503);
    phone.cut(true);
    for _ in 0..60 {
        drain(&syncer);
        health.look();
        bench.clock.advance(30.0);
    }
    assert!(phone.said().is_empty());
    api.down(0);
    phone.cut(false);
    bench.clock.advance(RETRY_LATER);
    drain(&syncer);
    health.look();
    bench.clock.advance(ALERT_AFTER);
    health.look();
    let said = phone.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("恢复更新了") && said[0].contains("当时的原因: 接口出错"), "{said:?}");
}

/// 接口抖几分钟自己好了: 不推, 页面上也不闪。
#[test]
fn a_short_hiccup_is_not_pushed() {
    let bench = Bench::new("health-hiccup");
    let (phone, lines) = (Phone::default(), Lines::default());
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let syncer = syncer(&bench, api.clone(), &lines);
    let health = health(&bench, notifier(&bench, &phone, &lines), &[("BTC 5 分钟", syncer.clone())], &lines);
    after_close(&bench, 0);
    api.down(502);
    drain(&syncer);
    assert_eq!(health.json()["markets"][0]["trouble"], Value::Null, "刚出错先不说");
    bench.clock.advance(170.0);
    api.down(0);
    drain(&syncer);
    for _ in 0..40 {
        drain(&syncer);
        health.look();
        bench.clock.advance(30.0);
    }
    assert!(phone.said().is_empty(), "{:?}", phone.said());
}

/// 0 笔成交、分类里写着新协议: 不存成"没人交易"; 往后看一遍找到从哪一轮起换的, 那以后的不再去问, 页面和 Telegram 都说, 只说一次。
#[test]
fn rounds_on_the_new_protocol_are_never_stored_as_empty() {
    let bench = Bench::new("health-protocol");
    let (phone, lines) = (Phone::default(), Lines::default());
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))).round(at(1), usual(at(1))));
    api.switch_from(Some(at(2)));
    let syncer = syncer(&bench, api.clone(), &lines);
    let telegram = notifier(&bench, &phone, &lines);
    let board = health(&bench, telegram.clone(), &[("BTC 5 分钟", syncer.clone())], &lines);
    after_close(&bench, 2);
    // 还没往后看过: 拉的时候自己认出来
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(0), at(1), at(2)]), HashSet::from([at(0), at(1)]), "新协议上的轮次不能存成没人交易");
    let trouble = syncer.report().trouble.unwrap();
    assert_eq!(trouble.cause, Cause::Protocol);
    syncer.look_ahead_if_due();
    assert_eq!(syncer.report().switch.unwrap().at, at(2));
    assert_eq!(syncer.report().switch.unwrap().protocol, "PREDICT");
    // 那以后的轮次不再去问
    let asked = api.asked("/orders/matches");
    after_close(&bench, 6);
    drain(&syncer);
    assert_eq!(api.asked("/orders/matches"), asked);
    let shown = board.json();
    assert_eq!(shown["markets"][0]["switch"], json!({"at": at(2), "protocol": "PREDICT"}));
    assert_eq!(shown["markets"][0]["trouble"]["cause"], "protocol");
    // 推一次; 看板重启(新的推送对象读回记录)也不再推
    telegram.check_now(&[]).unwrap();
    assert_eq!(board.look(), 1);
    assert_eq!(board.look(), 0);
    let said = phone.said();
    assert!(said[0].contains("新协议") && said[0].contains("BTC 5 分钟") && said[0].contains("00:10 开盘的一轮起已经换过去"), "{said:?}");
    let again = health(&bench, notifier(&bench, &phone, &lines), &[("BTC 5 分钟", syncer.clone())], &lines);
    assert_eq!(again.look(), 0);
    assert_eq!(phone.said().len(), 1);
}

/// 轮次提前一天建好: 每小时往后看一次, 换之前就知道从哪一轮起; 平时只多一次请求。
#[test]
fn a_switch_is_seen_a_day_ahead() {
    let bench = Bench::new("health-ahead");
    let (phone, lines) = (Phone::default(), Lines::default());
    let api = Line::new(FakeApi::new());
    let syncer = syncer(&bench, api.clone(), &lines);
    bench.clock.set((at(100) + 30) as f64);
    *api.built.lock().unwrap() = at(100 + 285);
    syncer.look_ahead_if_due();
    assert_eq!((syncer.report().switch, api.asked("/categories/")), (None, 1), "没换的时候一次请求就够");
    syncer.look_ahead_if_due();
    assert_eq!(api.asked("/categories/"), 1, "一小时里不再问");

    let changes = at(231);
    api.switch_from(Some(changes));
    bench.clock.advance(AHEAD_EVERY);
    syncer.look_ahead_if_due();
    assert_eq!(syncer.report().switch.unwrap().at, changes);
    assert!(api.asked("/categories/") <= 20, "二分找, 问了 {} 次", api.asked("/categories/"));
    assert_eq!(syncer.report().trouble, None, "还没到换的那一轮: 不算停更");
    let telegram = notifier(&bench, &phone, &lines);
    let board = health(&bench, telegram.clone(), &[("BTC 5 分钟", syncer.clone())], &lines);
    telegram.check_now(&[]).unwrap();
    assert_eq!(board.look(), 1);
    assert!(phone.said()[0].contains("19:15 开盘的一轮起要换过去"), "{:?}", phone.said());

    // 平台又不换了: 下次看的时候撤掉
    api.switch_from(None);
    bench.clock.advance(AHEAD_EVERY);
    syncer.look_ahead_if_due();
    assert_eq!(syncer.report().switch, None);
    assert!(lines.joined().contains("换回老协议"), "{}", lines.joined());
}

/// 旧版看板把换了协议的轮次存成了"0 笔成交": 往后看的时候发现已经换了, 就逐个核对、删掉那些空的, 老协议上的留着。
#[test]
fn empty_rounds_stored_after_a_switch_are_removed() {
    let bench = Bench::new("health-swept");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new());
    for index in 0..6 {
        settle_events(&bench.cache, at(index), usual(at(index)));
    }
    let empty = |index: i64| {
        let mut round = settle_events(&bench.cache, at(index), usual(at(index)));
        (round.events, round.stats) = (0, Default::default());
        bench.cache.save_round(&round, (at(index) + 400) as f64).unwrap();
    };
    (6..9).for_each(empty);
    api.switch_from(Some(at(6)));
    let syncer = syncer(&bench, api, &lines);
    after_close(&bench, 9);
    syncer.look_ahead_if_due();
    assert_eq!(syncer.report().switch.unwrap().at, at(6));
    let starts: Vec<i64> = (0..10).map(at).collect();
    assert_eq!(cached(&bench, &starts), (0..6).map(at).collect::<HashSet<_>>());
    assert!(lines.joined().contains("有 3 轮其实在新协议上成交"), "{}", lines.joined());
    assert_eq!(syncer.report().latest, Some(at(5)));
}

/// 平时每轮都有很多成交的市场突然问到 0 笔(分类里写的还是老协议): 先不存, 算"没给成交"; 后面的轮次有成交了再当真存下来。
/// 冷清的市场 0 笔是常事, 照存。
#[test]
fn a_sudden_silence_in_a_busy_market_is_doubted_first() {
    let bench = Bench::new("health-hollow");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new());
    for index in 0..12 {
        settle_events(&bench.cache, at(index), busy_round(at(index), 25));
    }
    let syncer = syncer(&bench, api.clone(), &lines);
    after_close(&bench, 13);
    drain(&syncer);
    assert!(cached(&bench, &[at(12), at(13)]).is_empty(), "先不存");
    let trouble = syncer.report().trouble.unwrap();
    assert_eq!(trouble.cause, Cause::Empty);
    // 下一轮有成交了: 前面两轮再问一次, 还是 0 笔就当真没人交易
    api.set_round(at(14), busy_round(at(14), 25));
    after_close(&bench, 14);
    drain(&syncer);
    assert_eq!(cached(&bench, &[at(12), at(13), at(14)]).len(), 3);
    assert_eq!(syncer.report().trouble, None);

    // 冷清的市场: 0 笔照存
    let quiet = Bench::new("health-quiet");
    for index in 0..12 {
        settle_events(&quiet.cache, at(index), usual(at(index)));
    }
    let settings = Settings { workers: 1, auto_days: 0, ..Settings::new(rate()) };
    let calm = Syncer::new(quiet.engine(), Line::new(FakeApi::new()), settings, lines.log());
    after_close(&quiet, 12);
    drain(&calm);
    assert_eq!(cached(&quiet, &[at(12)]).len(), 1);
}

/// 收盘后的核对: 拉的时候有成交, 核对时接口却给了空的 —— 不拿空的盖掉已经存好的那一轮。
#[test]
fn a_check_never_replaces_a_round_with_an_empty_one() {
    let bench = Bench::new("health-check");
    let lines = Lines::default();
    let api = Line::new(FakeApi::new().round(at(0), usual(at(0))));
    let syncer = syncer(&bench, api.clone(), &lines);
    after_close(&bench, 0);
    drain(&syncer);
    let before = bench.cache.load_rounds(SERIES, &[at(0)]).unwrap()[&at(0)].clone();
    assert_eq!((before.state, before.events), (State::Settled, 1));
    api.set_round(at(0), Vec::new());
    for _ in 0..8 {
        bench.clock.advance(60.0);
        syncer.step().unwrap();
    }
    assert_eq!(bench.cache.load_rounds(SERIES, &[at(0)]).unwrap()[&at(0)], before);
}

/// 后台线程很久没动静、一直出错, 也算停更; 不自动拉的看板没有"停更"这回事。
#[test]
fn a_silent_or_crashing_thread_counts_as_stopped() {
    let bench = Bench::new("health-silent");
    let lines = Lines::default();
    let wire = Tripwire::new(Arc::new(FakeApi::new().round(at(0), usual(at(0)))));
    let settings = Settings { workers: 1, auto_days: 0, pause: 0.01, ..Settings::new(rate()) };
    let syncer = Arc::new(Syncer::new(bench.engine(), wire.clone(), settings.clone(), lines.log()));
    after_close(&bench, 0);
    let worker = {
        let syncer = syncer.clone();
        crate::web::spawn("predict-sync", move || syncer.run()).unwrap()
    };
    wait_until("一直出错算停更", || syncer.report().trouble.is_some_and(|trouble| trouble.cause == Cause::Stuck && trouble.reason.contains("一直出错")));
    wire.disarm();
    wait_until("好了", || syncer.report().trouble.is_none() && !cached(&bench, &[at(0)]).is_empty());
    syncer.stop();
    worker.join().unwrap();
    let said = lines.all().iter().filter(|line| line.contains("后台同步出错")).count();
    assert!(said <= 6, "同样的错不每圈都说: 说了 {said} 次");
    // 线程没了(或者卡死了): 过一刻钟就看得出来
    bench.clock.advance(901.0);
    let trouble = syncer.report().trouble.unwrap();
    assert_eq!(trouble.cause, Cause::Stuck);
    assert!(trouble.reason.contains("没有动静"), "{trouble:?}");

    let idle = Bench::new("health-manual");
    let api = Line::new(FakeApi::new());
    api.down(500);
    let manual = Syncer::new(idle.engine(), api, Settings { auto_days: -1, ..settings }, lines.log());
    after_close(&idle, 0);
    manual.request(day()).unwrap();
    manual.step().unwrap();
    assert_eq!(manual.report().trouble, None);
}

#[test]
fn spans_read_naturally() {
    let said: Vec<String> = [10.0, 60.0, 1500.0, 3600.0, 11_100.0].iter().map(|seconds| span_text(*seconds)).collect();
    assert_eq!(said, ["不到 1 分钟", "1 分钟", "25 分钟", "1 小时", "3 小时 5 分钟"]);
    const { assert!(ALERT_GAP > ALERT_AFTER) };
}

/// 整个看板: /api/status 带着每个市场更新到几点、有没有停更; 自检里也有一行; 离线的看板没有这一项。
#[test]
fn status_and_selfcheck_show_every_market() {
    let mut kit = Kit::online("health-status", FakeApi::new().failing(slug_of(at(2)), 500));
    kit.parts.auto_days = 0;
    let board = kit.open();
    board.bench.clock.set((at(3) + WEB_MARGIN) as f64);
    let syncer = board.app.primary().syncer.clone().unwrap();
    drain(&syncer);
    board.bench.clock.advance(200.0);
    board.app.forget_status();
    let status = board.get_json("/api/status");
    let market = &status["health"]["markets"][0];
    assert_eq!((&market["series"], &market["latest"]), (&json!(SERIES), &json!(at(2))));
    assert_eq!(market["trouble"]["cause"], "api");
    assert_eq!(market["trouble"]["since"], json!(at(3) + WEB_MARGIN));
    let check = board.get_json("/api/selfcheck");
    let row = check["items"].as_array().unwrap().iter().find(|item| item["name"] == "数据更新").unwrap().clone();
    assert_eq!(row["result"]["state"], "bad");
    assert!(row["result"]["text"].as_str().unwrap().contains("停在 00:10"), "{row}");

    let offline = Board::offline("health-offline");
    assert_eq!(offline.get_json("/api/status")["health"], Value::Null);
}
