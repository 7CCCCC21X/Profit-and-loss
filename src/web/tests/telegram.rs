//! 平局 Telegram 机器人提醒的测试:
//! 配置校验、启动基线不刷历史、单轮平局、连续平局/多市场同刻平局升级告警、监控范围、
//! 超出 30 分钟的旧平局不发、429/500 重试与 401 不重试、多会话部分失败只重发失败会话、
//! Bot Token 脱敏、HTTP 接口(/api/meta、/api/telegram、POST 测试与开关)和权限保护。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::cache::Cache;
use crate::cli::{parse_web, Common};
use crate::client::HttpReply;
use crate::rounds::fetch_round;
use crate::web::app::MarketParts;
use crate::web::engine::Engine;
use crate::web::flags::Poster;
use crate::web::lab::Lab;
use crate::web::telegram::{parse_chats, redact_token, TelegramConfig, TG_CHAT_ID_ENV, TG_SCOPE_ENV, TG_TOKEN_ENV};
use crate::web::ties::TieSource;

use super::site::*;

const ETH: &str = "eth-updown-5m";
const XAU: &str = "xau-updown-15m";
const SECRET_TOKEN: &str = "123456789:AAFakeSecretTokenValueForTests999";

#[derive(Clone)]
struct RecordedCall {
    url: String,
    body: Value,
}

#[derive(Clone, Default)]
struct FakeTelegram {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    replies: Arc<Mutex<VecDeque<Result<HttpReply, String>>>>,
}

impl FakeTelegram {
    fn ok() -> FakeTelegram {
        FakeTelegram::default()
    }

    fn push_reply(&self, reply: Result<HttpReply, String>) {
        self.replies.lock().unwrap().push_back(reply);
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Poster for FakeTelegram {
    fn post(&self, url: &str, body: &[u8], _headers: &[(&str, &str)], _timeout: f64) -> Result<HttpReply, String> {
        let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        self.calls.lock().unwrap().push(RecordedCall { url: url.to_string(), body: parsed });
        if let Some(next) = self.replies.lock().unwrap().pop_front() {
            return next;
        }
        Ok(HttpReply { status: 200, headers: Vec::new(), body: br#"{"ok":true,"result":{"message_id":1}}"#.to_vec() })
    }
}

fn settle_in(cache: &Cache, series: &str, interval: i64, start: i64, winner: &'static str, start_price: f64, end_price: f64) {
    let trade = Trade { winner: Some(winner), ..Trade::default() };
    let api = FakeApi::new().round(start, round_events(start, &trade));
    let mut result = fetch_round(&api, SERIES, start, &rate(), None, interval).unwrap();
    result.series = series.into();
    result.meta["startPrice"] = json!(start_price);
    result.meta["endPrice"] = json!(end_price);
    cache.save_round(&result, (start + interval + 30) as f64).unwrap();
}

fn multi_market_board(name: &str, chats: &str, scope: &str, poster: FakeTelegram) -> Board {
    let mut kit = Kit::new(name);
    let common_for = |series: &str| Common {
        series: Some(series.into()),
        cache_dir: Some(kit.bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), ETH, shanghai(), 300, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common_for(ETH), false, kit.lines.log())),
        rebate_rate: rate(),
    });
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), XAU, shanghai(), 900, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common_for(XAU), false, kit.lines.log())),
        rebate_rate: rate(),
    });
    kit.parts.telegram = TelegramConfig::from_inputs(
        Some(SECRET_TOKEN),
        Some(chats),
        Some(scope),
        Some("https://tg.test"),
        Some("https://board.example.com"),
    )
    .unwrap();
    kit.parts.tg_poster = Some(Arc::new(poster));
    kit.open()
}

fn sources_of(board: &Board) -> Vec<TieSource> {
    board.app.markets.iter().map(TieSource::from_market).collect()
}

#[test]
fn config_validates_half_configured_and_parses_targets() {
    assert!(TelegramConfig::from_inputs(None, None, None, None, None).unwrap().is_none());
    assert!(TelegramConfig::from_inputs(Some("  "), Some(""), None, None, None).unwrap().is_none());

    let missing_chat = TelegramConfig::from_inputs(Some(SECRET_TOKEN), None, None, None, None).unwrap_err();
    assert!(missing_chat.contains(TG_CHAT_ID_ENV), "{missing_chat}");
    let missing_token = TelegramConfig::from_inputs(None, Some("12345"), None, None, None).unwrap_err();
    assert!(missing_token.contains(TG_TOKEN_ENV), "{missing_token}");

    assert!(TelegramConfig::from_inputs(Some("bad token/with/slash"), Some("123"), None, None, None).is_err());
    assert!(TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("not_valid"), None, None, None).is_err());
    assert!(TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("123"), Some("stocks"), None, None).is_err());
    assert!(TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("123"), Some("crypto"), Some("ftp://bad"), None).is_err());

    let chats = parse_chats("12345, -10099887766:42 @predict_alerts 12345").unwrap();
    assert_eq!(chats.len(), 3);
    assert_eq!(chats[0].chat_id, "12345");
    assert_eq!(chats[0].thread_id, None);
    assert_eq!(chats[1].chat_id, "-10099887766");
    assert_eq!(chats[1].thread_id, Some(42));
    assert_eq!(chats[2].chat_id, "@predict_alerts");

    let parsed = parse_web(&[], &[(TG_TOKEN_ENV, SECRET_TOKEN), (TG_CHAT_ID_ENV, "-100123:7"), (TG_SCOPE_ENV, "all")]).unwrap();
    assert_eq!(parsed.tg_bot_token.as_deref(), Some(SECRET_TOKEN));
    assert_eq!(parsed.tg_chat_id.as_deref(), Some("-100123:7"));
    assert_eq!(parsed.tg_tie_scope.as_deref(), Some("all"));

    let by_flag = parse_web(&["--tg-bot-token", SECRET_TOKEN, "--tg-chat-id", "-10099887766:42", "--tg-tie-scope", "crypto"], &[]).unwrap();
    assert_eq!(by_flag.tg_chat_id.as_deref(), Some("-10099887766:42"));
    assert_eq!(by_flag.tg_tie_scope.as_deref(), Some("crypto"));
}

#[test]
fn startup_watermark_suppresses_old_ties_then_notifies_fresh_consecutive_and_cross_market_ties() {
    let tg = FakeTelegram::ok();
    let board = multi_market_board("tg-flow", "-100123456:9", "crypto", tg.clone());
    // 当前时钟是 MIDNIGHT + 12h; 启动前已有 11:45 的一轮平局
    let now = MIDNIGHT + 12 * 3600;
    let sources = sources_of(&board);
    settle_in(&board.bench.cache, SERIES, 300, now - 900, "tie", 98000.5, 98000.5);

    // 首次检查建基线, 不推送历史平局
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert!(tg.calls().is_empty());

    // 1) 超过 30 分钟前收盘的历史补拉平局不推
    settle_in(&board.bench.cache, SERIES, 300, now - 3600, "tie", 97000.0, 97000.0);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert!(tg.calls().is_empty());

    // 2) 非加密货币(黄金)在 crypto 模式下不推
    settle_in(&board.bench.cache, XAU, 900, now - 900, "tie", 2650.25, 2650.25);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert!(tg.calls().is_empty());

    // 3) 新结算一轮单次平局(BTC 11:55-12:00, 和 11:45 不相邻): 普通平局提醒 + 话题 thread_id + 链接
    settle_in(&board.bench.cache, SERIES, 300, now - 300, "tie", 99123.45, 99123.45);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);
    let calls = tg.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, format!("https://tg.test/bot{SECRET_TOKEN}/sendMessage"));
    assert_eq!(calls[0].body["chat_id"], "-100123456");
    assert_eq!(calls[0].body["message_thread_id"], 9);
    let text1 = calls[0].body["text"].as_str().unwrap();
    assert!(text1.contains("平局提醒"), "{text1}");
    assert!(text1.contains("BTC 5 分钟"), "{text1}");
    assert!(text1.contains("99,123.45（没变）"), "{text1}");
    assert!(text1.contains("https://board.example.com/#/round/"), "{text1}");

    // 同一轮不再重复推
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), 1);

    // 4) 相邻一拍 ETH 5 分钟同一收盘时刻(12:00)也判平局: 自动升级为多市场同刻异常告警
    settle_in(&board.bench.cache, ETH, 300, now - 300, "tie", 3100.5, 3100.5);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);
    let calls = tg.calls();
    let text2 = calls[1].body["text"].as_str().unwrap();
    assert!(text2.contains("疑似价格源异常"), "{text2}");
    assert!(text2.contains("同时平局：BTC 5 分钟、ETH 5 分钟"), "{text2}");
    assert!(text2.contains("?market=eth-updown-5m#/round/"), "{text2}");

    // 5) 下一轮(12:00-12:05) BTC 连续第 2 轮平局: 升级为连续平局告警
    board.bench.clock.advance(300.0);
    settle_in(&board.bench.cache, SERIES, 300, now, "tie", 99123.45, 99123.45);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);
    let calls = tg.calls();
    let text3 = calls[2].body["text"].as_str().unwrap();
    assert!(text3.contains("疑似价格源异常"), "{text3}");
    assert!(text3.contains("连着 2 轮平局"), "{text3}");
    assert!(text3.contains("建议先别下单"), "{text3}");
}

#[test]
fn retry_on_transient_error_partial_multichat_and_secret_redaction() {
    let tg = FakeTelegram::ok();
    let board = multi_market_board("tg-retry", "111,222", "all", tg.clone());
    let now = MIDNIGHT + 12 * 3600;
    let sources = sources_of(&board);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);

    // chat 111 首次成功; chat 222 连续 3 次网络错误(含泄露的 token, 必须脱敏)
    tg.push_reply(Ok(HttpReply { status: 200, headers: Vec::new(), body: br#"{"ok":true}"#.to_vec() }));
    let leaked_err = format!("connection failed to https://tg.test/bot{SECRET_TOKEN}/sendMessage");
    tg.push_reply(Err(leaked_err.clone()));
    tg.push_reply(Err(leaked_err.clone()));
    tg.push_reply(Err(leaked_err));

    settle_in(&board.bench.cache, XAU, 900, now - 900, "tie", 2600.0, 2600.0);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);

    let status = board.app.telegram.status();
    let err_text = status["lastError"].as_str().unwrap();
    assert!(!err_text.contains(SECRET_TOKEN), "lastError 绝不能包含 Token: {err_text}");
    assert!(!err_text.contains("AAFakeSecretToken"), "Token 密钥段也必须脱敏: {err_text}");
    assert!(board.lines.all().iter().all(|line| !line.contains(SECRET_TOKEN)), "日志绝不能包含 Token");
    assert_eq!(redact_token(&format!("url/bot{SECRET_TOKEN}/send"), SECRET_TOKEN), "url/bot***/send");

    // 下一次检查只给失败的 222 补发, 不再重复发给已成功的 111
    let before = tg.calls().len();
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);
    let after_calls = tg.calls();
    assert_eq!(after_calls.len(), before + 1);
    assert_eq!(after_calls.last().unwrap().body["chat_id"], "222");
    assert!(board.app.telegram.status()["lastError"].is_null());

    // 401 永久错误不反复重试(只请求 1 次, 并且同一轮不会再次发送)
    tg.push_reply(Ok(HttpReply {
        status: 401,
        headers: Vec::new(),
        body: br#"{"ok":false,"description":"Unauthorized"}"#.to_vec(),
    }));
    tg.push_reply(Ok(HttpReply {
        status: 401,
        headers: Vec::new(),
        body: br#"{"ok":false,"description":"Unauthorized"}"#.to_vec(),
    }));
    board.bench.clock.advance(300.0);
    settle_in(&board.bench.cache, SERIES, 300, now, "tie", 99000.0, 99000.0);
    let count_before_401 = tg.calls().len();
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), count_before_401 + 2, "每个会话遇到 401 只尝试 1 次");
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), count_before_401 + 2, "401 失败的轮次不反复刷重试");
}

#[test]
fn telegram_http_api_status_toggle_scope_and_test_message() {
    let tg = FakeTelegram::ok();
    let board = multi_market_board("tg-api", "10001", "crypto", tg.clone());

    let meta = board.get_json("/api/meta");
    assert_eq!(meta["telegram"]["configured"], true);
    assert_eq!(meta["telegram"]["enabled"], true);
    assert_eq!(meta["telegram"]["scope"], "crypto");
    assert_eq!(meta["telegram"]["chats"], 1);
    assert!(!meta.to_string().contains(SECRET_TOKEN), "meta 绝不能暴露 Token");

    // 发测试消息
    let tested = board.post_json("/api/telegram", &json!({"action": "test"}));
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["delivered"], 1);
    assert_eq!(tg.calls().len(), 1);
    assert!(tg.calls()[0].body["text"].as_str().unwrap().contains("测试消息"));

    // 冷却期内连点被拒
    let cool = board.post("/api/telegram", &json!({"action": "test"})).expect(400);
    assert!(cool["error"].as_str().unwrap().contains("刚发过"));

    // 暂停与切换范围
    let paused = board.post_json("/api/telegram", &json!({"enabled": false}));
    assert_eq!(paused["enabled"], false);
    let resumed = board.post_json("/api/telegram", &json!({"enabled": true, "scope": "all"}));
    assert_eq!(resumed["enabled"], true);
    assert_eq!(resumed["scope"], "all");

    let fetched = board.get_json("/api/telegram");
    assert_eq!(fetched["scope"], "all");
    assert_eq!(fetched["sent"], 1);

    // 坏参数返回 400
    board.post("/api/telegram", &json!({"scope": "bad"})).expect(400);
    board.post("/api/telegram", &json!({})).expect(400);
}

#[test]
fn telegram_endpoints_enforce_password_and_same_origin() {
    let tg = FakeTelegram::ok();
    let board = multi_market_board("tg-auth", "10001", "crypto", tg.clone());
    let locked = board.serve(Listen { password: Some("strong-pass-123"), ..Listen::default() });

    // 未登录: GET/POST /api/telegram 均被 401 拒绝
    locked.ask("GET", "/api/telegram").expect(401);
    locked.post("/api/telegram", &json!({"action": "test"})).expect(401);
    assert!(tg.calls().is_empty());

    // 登录并验证 ?market=eth-updown-5m 在 303 重定向中被保留
    let login = locked
        .ask("POST", "/login?market=eth-updown-5m")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(b"password=strong-pass-123")
        .send();
    assert_eq!(login.status, 303);
    assert_eq!(login.header("Location"), Some("/?market=eth-updown-5m"));
    let cookie = login
        .headers
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("Set-Cookie") && v.contains("predict_session="))
        .map(|(_, v)| v.split(';').next().unwrap().to_string())
        .expect("应返回登录 Cookie");

    // 跨站 Origin 仍被 403 拦截
    let evil = locked
        .ask("POST", "/api/telegram")
        .header("Cookie", &cookie)
        .header("Origin", "https://evil.example")
        .header("Content-Type", "application/json")
        .json(&json!({"action": "test"}))
        .send();
    assert_eq!(evil.status, 403);
    assert!(tg.calls().is_empty());

    // 合法会话 + 同源 Origin 放行
    let ok = locked.post("/api/telegram", &json!({"action": "test"})).header("Cookie", &cookie).expect(200);
    assert_eq!(ok["ok"], true);
    assert_eq!(tg.calls().len(), 1);
}
