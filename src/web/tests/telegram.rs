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
pub(super) const SECRET_TOKEN: &str = "123456789:AAFakeSecretTokenValueForTests999";

#[derive(Clone)]
pub(super) struct RecordedCall {
    pub url: String,
    pub body: Value,
}

#[derive(Clone, Default)]
pub(super) struct FakeTelegram {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    replies: Arc<Mutex<VecDeque<Result<HttpReply, String>>>>,
}

impl FakeTelegram {
    pub fn ok() -> FakeTelegram {
        FakeTelegram::default()
    }

    pub fn push_reply(&self, reply: Result<HttpReply, String>) {
        self.replies.lock().unwrap().push_back(reply);
    }

    pub fn calls(&self) -> Vec<RecordedCall> {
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

pub(super) fn settle_in(cache: &Cache, series: &str, interval: i64, start: i64, winner: &'static str, start_price: f64, end_price: f64) {
    let trade = Trade { winner: Some(winner), ..Trade::default() };
    let api = FakeApi::new().round(start, round_events(start, &trade));
    let mut result = fetch_round(&api, SERIES, start, &rate(), None, interval).unwrap();
    result.series = series.into();
    result.meta["startPrice"] = json!(start_price);
    result.meta["endPrice"] = json!(end_price);
    cache.save_round(&result, (start + interval + 30) as f64).unwrap();
}

pub(super) fn multi_market_board(name: &str, chats: &str, scope: &str, poster: FakeTelegram) -> Board {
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
    assert_eq!(calls[0].body["parse_mode"], "HTML");
    assert_eq!(calls[0].body["disable_web_page_preview"], true);
    let btc_start = now - 300;
    let btc_predict = format!("https://predict.fun/zh-cn/market/{SERIES}-{btc_start}");
    let btc_board = format!("https://board.example.com/#/round/{btc_start}");
    let text1 = calls[0].body["text"].as_str().unwrap();
    assert!(text1.contains("平局提醒"), "{text1}");
    assert!(text1.contains("BTC 5 分钟"), "{text1}");
    assert!(text1.contains("99,123.45（没变）"), "{text1}");
    assert!(text1.contains(&format!("<a href=\"{btc_predict}\">")), "{text1}");
    assert!(text1.contains(&format!("<a href=\"{btc_board}\">")), "{text1}");
    assert_eq!(
        calls[0].body["reply_markup"]["inline_keyboard"],
        json!([[
            {"text": "Predict · BTC 5 分钟 ↗", "url": btc_predict},
            {"text": "看板复盘 ↗", "url": btc_board}
        ]])
    );

    // 同一轮不再重复推
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), 1);

    // 4) 相邻一拍 ETH 5 分钟同一收盘时刻(12:00)也判平局: 自动升级为多市场同刻异常告警
    settle_in(&board.bench.cache, ETH, 300, now - 300, "tie", 3100.5, 3100.5);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);
    let calls = tg.calls();
    assert_eq!(calls[1].body["parse_mode"], "HTML");
    let eth_predict = format!("https://predict.fun/zh-cn/market/{ETH}-{btc_start}");
    let eth_board = format!("https://board.example.com/?market={ETH}#/round/{btc_start}");
    let text2 = calls[1].body["text"].as_str().unwrap();
    assert!(text2.contains("疑似价格源异常"), "{text2}");
    assert!(text2.contains("同时平局：BTC 5 分钟、ETH 5 分钟"), "{text2}");
    assert!(text2.contains(&eth_predict), "{text2}");
    assert!(text2.contains(&eth_board), "{text2}");
    assert_eq!(
        calls[1].body["reply_markup"]["inline_keyboard"],
        json!([[
            {"text": "Predict · ETH 5 分钟 ↗", "url": eth_predict},
            {"text": "看板复盘 ↗", "url": eth_board}
        ]])
    );

    // 5) 下一轮(12:00-12:05) BTC 连续第 2 轮平局: 升级为连续平局告警
    board.bench.clock.advance(300.0);
    settle_in(&board.bench.cache, SERIES, 300, now, "tie", 99123.45, 99123.45);
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 1);
    let calls = tg.calls();
    let text3 = calls[2].body["text"].as_str().unwrap();
    assert!(text3.contains("疑似价格源异常"), "{text3}");
    assert!(text3.contains("连着 2 轮平局"), "{text3}");
    assert!(text3.contains("建议先别下单"), "{text3}");
    assert!(text3.contains(&format!("https://predict.fun/zh-cn/market/{SERIES}-{now}")), "{text3}");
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

    // 紧接着的下一次检查: 失败以后先等 30 秒再试, 这次不发(以前每次检查都连发三遍, 回答超时的话群里会收到一堆一样的)
    let before = tg.calls().len();
    assert_eq!(board.app.telegram.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), before);
    // 过了 30 秒: 只给失败的 222 补发(只发一次), 不再重复发给已成功的 111
    board.bench.clock.advance(31.0);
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
    let test_call = &tg.calls()[0].body;
    assert_eq!(test_call["parse_mode"], "HTML");
    let test_text = test_call["text"].as_str().unwrap();
    assert!(test_text.contains("测试消息"), "{test_text}");
    assert!(test_text.contains("<a href=\"https://board.example.com/\">打开盈亏看板</a>"), "{test_text}");
    assert_eq!(
        test_call["reply_markup"]["inline_keyboard"],
        json!([[{"text": "打开盈亏看板 ↗", "url": "https://board.example.com/"}]])
    );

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

#[test]
fn tie_links_cover_dated_series_no_board_url_local_button_guard_and_railway_env() {
    use crate::web::telegram::{is_tg_button_url, predict_round_url};

    // 1) 不同周期系列的 Predict.fun 轮次链接(5m / 15m / 1h / 1d)
    assert_eq!(predict_round_url("btc-updown-5m", 1_796_227_200), "https://predict.fun/zh-cn/market/btc-updown-5m-1796227200");
    assert_eq!(predict_round_url("xau-updown-15m", 1_796_227_200), "https://predict.fun/zh-cn/market/xau-updown-15m-1796227200");
    assert_eq!(
        predict_round_url("btc-updown-1h", 1_796_540_400),
        "https://predict.fun/zh-cn/market/bitcoin-up-or-down-december-6-2026-2am-et"
    );
    assert_eq!(
        predict_round_url("btc-updown-1d", 1_796_403_600),
        "https://predict.fun/zh-cn/market/bitcoin-up-or-down-on-december-5-2026"
    );

    // 2) inline_keyboard 按钮 URL 安全过滤(拒绝 localhost / 内网 IP / 单段内网域名)
    assert!(is_tg_button_url("https://predict.fun/zh-cn/market/btc-updown-5m-1796227200"));
    assert!(is_tg_button_url("https://board.example.com/#/round/1796227200"));
    assert!(is_tg_button_url("https://demo.up.railway.app:8443/"));
    for bad in [
        "http://localhost:8787/#/round/1",
        "http://app.localhost:8787/#/round/1",
        "http://127.0.0.1:8787/#/round/1",
        "http://192.168.1.5/#/round/1",
        "http://[::1]:8787/#/round/1",
        "http://intranet/x",
        "https://box.local/x",
        "https://svc.internal/x",
    ] {
        assert!(!is_tg_button_url(bad), "不应允许作为 TG 按钮 URL: {bad}");
    }

    // 3) 未配置 public_url 时: 仍带 Predict HTML 链接与单按钮行, 并支持同刻多市场双行按钮
    let build_with_url = |name: &str, board_url: Option<&str>, tg: FakeTelegram| -> Board {
        let mut kit = Kit::new(name);
        let common_eth = Common {
            series: Some(ETH.into()),
            cache_dir: Some(kit.bench.dir.0.clone().into_os_string()),
            tz: shanghai().label,
            api_key: None,
            testnet: false,
            base_url: None,
            help: None,
        };
        kit.parts.more.push(MarketParts {
            engine: Arc::new(Engine::new(kit.bench.cache.clone(), ETH, shanghai(), 300, 0, kit.bench.clock.clock())),
            lab: Arc::new(Lab::new(common_eth, false, kit.lines.log())),
            rebate_rate: rate(),
        });
        kit.parts.telegram = TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("10001"), Some("crypto"), Some("https://tg.test"), board_url).unwrap();
        kit.parts.tg_poster = Some(Arc::new(tg));
        kit.open()
    };

    let now = MIDNIGHT + 12 * 3600;
    let tg_none = FakeTelegram::ok();
    let board_none = build_with_url("tg-no-board-url", None, tg_none.clone());
    let src_none = sources_of(&board_none);
    assert_eq!(board_none.app.telegram.check_now(&src_none).unwrap(), 0);
    settle_in(&board_none.bench.cache, SERIES, 300, now - 300, "tie", 98000.0, 98000.0);
    settle_in(&board_none.bench.cache, ETH, 300, now - 300, "tie", 3200.0, 3200.0);
    assert_eq!(board_none.app.telegram.check_now(&src_none).unwrap(), 1);
    let call_none = &tg_none.calls()[0].body;
    let text_none = call_none["text"].as_str().unwrap();
    let s = now - 300;
    let btc_u = format!("https://predict.fun/zh-cn/market/{SERIES}-{s}");
    let eth_u = format!("https://predict.fun/zh-cn/market/{ETH}-{s}");
    assert!(text_none.contains(&format!("<a href=\"{btc_u}\">打开 Predict 本轮</a>")), "{text_none}");
    assert!(text_none.contains(&format!("<a href=\"{eth_u}\">打开 Predict 本轮</a>")), "{text_none}");
    assert!(!text_none.contains("看板复盘"), "{text_none}");
    assert_eq!(
        call_none["reply_markup"]["inline_keyboard"],
        json!([
            [{"text": "Predict · BTC 5 分钟 ↗", "url": btc_u}],
            [{"text": "Predict · ETH 5 分钟 ↗", "url": eth_u}]
        ])
    );

    // 4) 本地回环 board_url: 消息正文保留可点击看板链接, 但 inline_keyboard 自动跳过本机 URL(防止 TG 返回 400)
    let tg_local = FakeTelegram::ok();
    let board_local = build_with_url("tg-local-board-url", Some("http://127.0.0.1:8787"), tg_local.clone());
    let src_local = sources_of(&board_local);
    assert_eq!(board_local.app.telegram.check_now(&src_local).unwrap(), 0);
    settle_in(&board_local.bench.cache, SERIES, 300, now - 300, "tie", 98000.0, 98000.0);
    assert_eq!(board_local.app.telegram.check_now(&src_local).unwrap(), 1);
    let call_local = &tg_local.calls()[0].body;
    let text_local = call_local["text"].as_str().unwrap();
    assert!(text_local.contains(&format!("<a href=\"http://127.0.0.1:8787/#/round/{s}\">看板复盘</a>")), "{text_local}");
    assert_eq!(
        call_local["reply_markup"]["inline_keyboard"],
        json!([[{"text": "Predict · BTC 5 分钟 ↗", "url": btc_u}]])
    );

    // 5) RAILWAY_PUBLIC_DOMAIN 只为 tg_board_url 兜底, 不污染 public_urls
    let railway = parse_web(&[], &[("RAILWAY_PUBLIC_DOMAIN", "demo.up.railway.app")]).unwrap();
    assert!(railway.public_urls.is_empty());
    assert_eq!(railway.tg_board_url.as_deref(), Some("https://demo.up.railway.app"));
}

#[test]
fn fast_category_probe_pushes_ties_without_trade_records_and_dedups_with_sync() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, RwLock};
    use serde_json::{json, Value};

    use crate::api::ApiError;
    use crate::client::{Api, HttpReply, Query};
    use crate::clock::round_slug;
    use crate::web::engine::Engine;
    use crate::web::flags::Poster;
    use crate::web::telegram::{TelegramConfig, TelegramNotifier};
    use crate::web::ties::TieSource;
    use crate::web::SharedApi;

    #[derive(Default)]
    struct MockProbeApi {
        categories: RwLock<HashMap<String, Value>>,
        fails: RwLock<HashMap<String, u16>>,
        calls: Mutex<Vec<String>>,
    }

    impl MockProbeApi {
        fn set_category(&self, series: &str, start: i64, markets: Vec<Value>) {
            let slug = round_slug(series, start);
            self.categories.write().unwrap().insert(slug.clone(), json!({"slug": slug, "markets": markets}));
        }

        fn set_fail(&self, path: &str, status: u16) {
            self.fails.write().unwrap().insert(path.to_string(), status);
        }

        fn path_count(&self, path: &str) -> usize {
            self.calls.lock().unwrap().iter().filter(|called| *called == path).count()
        }

        fn prefix_count(&self, prefix: &str) -> usize {
            self.calls.lock().unwrap().iter().filter(|called| called.starts_with(prefix)).count()
        }

        fn contains_count(&self, needle: &str) -> usize {
            self.calls.lock().unwrap().iter().filter(|called| called.contains(needle)).count()
        }
    }

    impl Api for MockProbeApi {
        fn get(&self, path: &str, _query: &Query) -> Result<Value, ApiError> {
            self.calls.lock().unwrap().push(path.to_string());
            if let Some(&status) = self.fails.read().unwrap().get(path) {
                return Err(ApiError { status, message: format!("mock status {status}"), reset: None });
            }
            if let Some(slug) = path.strip_prefix("/categories/") {
                return match self.categories.read().unwrap().get(slug) {
                    Some(category) => Ok(json!({"data": category.clone()})),
                    None => Err(ApiError { status: 404, message: "not found".into(), reset: None }),
                };
            }
            if path == "/orders/matches" {
                return Ok(json!({"success": true, "cursor": null, "data": []}));
            }
            Err(ApiError { status: 404, message: "unexpected".into(), reset: None })
        }
    }

    #[derive(Clone, Default)]
    struct CapturePoster(Arc<Mutex<Vec<Value>>>);

    impl CapturePoster {
        fn sent(&self) -> Vec<Value> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Poster for CapturePoster {
        fn post(&self, _url: &str, body: &[u8], _headers: &[(&str, &str)], _timeout: f64) -> Result<HttpReply, String> {
            let payload: Value = serde_json::from_slice(body).expect("TG body should be JSON");
            self.0.lock().unwrap().push(payload);
            answer(json!({"ok": true, "result": {"message_id": 1}}))
        }
    }

    let bench = Bench::new("tg_fast_probe");
    let clock = FakeClock::new((MIDNIGHT + 300 - 10) as f64);
    let btc = Arc::new(Engine::new(bench.cache.clone(), SERIES, shanghai(), 300, 0, clock.clock()));
    let eth = Arc::new(Engine::new(bench.cache.clone(), "eth-updown-5m", shanghai(), 300, 0, clock.clock()));
    let nvda = Arc::new(Engine::new(bench.cache.clone(), "nvda-updown-15m", shanghai(), 900, 0, clock.clock()));
    let sources = vec![
        TieSource { engine: btc, label: "BTC 5 分钟".into() },
        TieSource { engine: eth, label: "ETH 5 分钟".into() },
        TieSource { engine: nvda, label: "NVDA 15 分钟".into() },
    ];

    let api = Arc::new(MockProbeApi::default());
    let poster = CapturePoster::default();
    let lines = Lines::default();
    let config = TelegramConfig::from_inputs(
        Some("123456:FastProbeToken"),
        Some("-100999"),
        Some("crypto"),
        None,
        Some("https://board.example"),
    )
    .unwrap()
    .unwrap();
    let tg = TelegramNotifier::new(
        Some(config),
        Some(Arc::new(poster.clone())),
        Some(api.clone() as SharedApi),
        shanghai(),
        SERIES.into(),
        sources.len(),
        lines.log(),
    );

    // 1) 启动首次 check_now 仅建基线, 不推送也不请求 /categories/
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(api.prefix_count("/categories/"), 0);
    assert_eq!(poster.sent().len(), 0);

    // 2) 收盘后 0.5s (尚未到 FAST_FIRST_DELAY = 1.0s): next_wait < 0.7s 且尚不发请求
    clock.set(MIDNIGHT as f64 + 300.5);
    let wait_before_first = tg.next_wait(&sources);
    assert!(wait_before_first < 0.7, "expected next_wait < 0.7s, got {wait_before_first}");
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(api.prefix_count("/categories/"), 0);

    // 3) 放入未结算的 BTC 与已分出胜负的 ETH (无任何 /orders/matches 成交数据); 收盘后 1.2s 探测
    let btc_slug_path = format!("/categories/{}", round_slug(SERIES, MIDNIGHT));
    let eth_slug_path = format!("/categories/{}", round_slug("eth-updown-5m", MIDNIGHT));
    api.set_category(SERIES, MIDNIGHT, vec![make_market(2001, MIDNIGHT, None)]);
    api.set_category(
        "eth-updown-5m",
        MIDNIGHT,
        vec![market(MarketSpec { id: 2002, start: MIDNIGHT, winner: Some("Up"), series: "eth-updown-5m", status: None })],
    );
    clock.set(MIDNIGHT as f64 + 301.2);
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(poster.sent().len(), 0);
    assert_eq!(api.path_count(&btc_slug_path), 1);
    assert_eq!(api.path_count(&eth_slug_path), 1);
    assert_eq!(api.contains_count("nvda-updown-15m"), 0, "TieScope::Crypto should skip nvda-updown-15m");
    let wait_retry = tg.next_wait(&sources);
    assert!((1.3..=1.7).contains(&wait_retry), "expected early retry ~1.5s, got {wait_retry}");

    // 4) 收盘后 2.8s BTC 结算为平局(99,500.25 没变), 立刻推 TG, 全程零 /orders/matches 请求且不再重复问 ETH
    let mut btc_tie = make_market(2001, MIDNIGHT, Some("tie"));
    btc_tie["variantData"] = json!({"startPrice": 99500.25, "endPrice": 99500.25});
    api.set_category(SERIES, MIDNIGHT, vec![btc_tie.clone()]);
    clock.set(MIDNIGHT as f64 + 302.8);
    assert_eq!(tg.check_now(&sources).unwrap(), 1);
    assert_eq!(api.prefix_count("/orders/matches"), 0, "should not query trade records");
    assert_eq!(api.path_count(&btc_slug_path), 2);
    assert_eq!(api.path_count(&eth_slug_path), 1, "settled ETH round should stay Done");

    let sent = poster.sent();
    assert_eq!(sent.len(), 1);
    let payload_str = sent[0].to_string();
    assert!(payload_str.contains("BTC") && payload_str.contains("平局"), "unexpected payload: {payload_str}");
    assert!(payload_str.contains("99,500.25（没变）"), "missing unchanged price: {payload_str}");
    assert!(
        payload_str.contains("https://predict.fun/zh-cn/market/btc-updown-5m-1796227200"),
        "missing Predict link: {payload_str}"
    );
    assert!(
        payload_str.contains("https://board.example/#/round/1796227200"),
        "missing board link: {payload_str}"
    );

    // 5) 随后 Syncer 把同一轮写入 SQLite 缓存, check_now 不得重复推送也不会再快探测该轮
    settle_events(
        &bench.cache,
        MIDNIGHT,
        vec![taker_buy_at(btc_tie, ME, UP, "100", "0.5", &iso(MIDNIGHT + 60))],
    );
    clock.set(MIDNIGHT as f64 + 315.0);
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(poster.sent().len(), 1);
    assert_eq!(api.path_count(&btc_slug_path), 2);

    // 6) 下一轮(MIDNIGHT + 300, 收盘于 MIDNIGHT + 600): BTC 缺货 404 立刻停止, ETH 返回 401 触发 60 秒冷却
    let btc_next_path = format!("/categories/{}", round_slug(SERIES, MIDNIGHT + 300));
    let eth_next_path = format!("/categories/{}", round_slug("eth-updown-5m", MIDNIGHT + 300));
    api.set_fail(&eth_next_path, 401);
    clock.set(MIDNIGHT as f64 + 601.5);
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(api.path_count(&btc_next_path), 1);
    assert_eq!(api.path_count(&eth_next_path), 1);

    clock.set(MIDNIGHT as f64 + 606.5);
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(api.path_count(&btc_next_path), 1, "404 round should stop fast polling");
    assert_eq!(api.path_count(&eth_next_path), 1, "401 should cool down for 60s");

    // 7) 再下一轮(收盘于 MIDNIGHT + 900)一直没结算: 收盘后两分钟里每 0.5 秒检查一次, 这一轮最多只探 8 次,
    //    间隔越来越长(以前固定 1.5 / 3 秒, 要探四十多次)
    let btc_slow_path = format!("/categories/{}", round_slug(SERIES, MIDNIGHT + 600));
    api.set_category(SERIES, MIDNIGHT + 600, vec![make_market(2003, MIDNIGHT + 600, None)]);
    let mut asked_at = Vec::new();
    for step in 0..=240 {
        let at = MIDNIGHT as f64 + 900.0 + f64::from(step) * 0.5;
        clock.set(at);
        let before = api.path_count(&btc_slow_path);
        assert_eq!(tg.check_now(&sources).unwrap(), 0);
        if api.path_count(&btc_slow_path) > before {
            asked_at.push(at - (MIDNIGHT + 900) as f64);
        }
    }
    assert!((6..=8).contains(&asked_at.len()), "unresolved round should be probed at most 8 times: {asked_at:?}");
    let gaps: Vec<f64> = asked_at.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(gaps.windows(2).all(|pair| pair[1] + 0.01 >= pair[0]), "gaps should not shrink: {gaps:?}");
    assert!(gaps.last().copied().unwrap_or(0.0) >= 6.0, "later gaps should be long: {gaps:?}");
}

#[test]
fn fast_probe_covers_non_crypto_fallback_post_http_clock_epoch_and_no_stale_run_escalation() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, RwLock};
    use serde_json::{json, Value};

    use crate::api::ApiError;
    use crate::client::{Api, HttpReply, Query};
    use crate::clock::round_slug;
    use crate::web::engine::Engine;
    use crate::web::flags::Poster;
    use crate::web::telegram::{TelegramConfig, TelegramNotifier, TieScope};
    use crate::web::ties::TieSource;
    use crate::web::SharedApi;

    struct SlowClockProbeApi {
        clock: FakeClock,
        advance_on_get: Mutex<f64>,
        categories: RwLock<HashMap<String, Value>>,
    }

    impl Api for SlowClockProbeApi {
        fn get(&self, path: &str, _query: &Query) -> Result<Value, ApiError> {
            let step = *self.advance_on_get.lock().unwrap();
            if step > 0.0 {
                self.clock.advance(step);
            }
            if let Some(slug) = path.strip_prefix("/categories/") {
                return match self.categories.read().unwrap().get(slug) {
                    Some(cat) => Ok(json!({"data": cat.clone()})),
                    None => Err(ApiError { status: 404, message: "not found".into(), reset: None }),
                };
            }
            Err(ApiError { status: 404, message: "unexpected".into(), reset: None })
        }
    }

    #[derive(Clone, Default)]
    struct CapturePoster(Arc<Mutex<Vec<Value>>>);

    impl CapturePoster {
        fn sent(&self) -> Vec<Value> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Poster for CapturePoster {
        fn post(&self, _url: &str, body: &[u8], _headers: &[(&str, &str)], _timeout: f64) -> Result<HttpReply, String> {
            self.0.lock().unwrap().push(serde_json::from_slice(body).unwrap());
            answer(json!({"ok": true, "result": {"message_id": 1}}))
        }
    }

    // 1) 只有非加密货币市场时 TieScope::Crypto 自动回退全部市场; 且慢接口推进时钟后按请求结束时间安排重试
    let bench = Bench::new("tg-non-crypto-fallback");
    let clock = FakeClock::new((MIDNIGHT + 900 - 5) as f64);
    let xau = Arc::new(Engine::new(bench.cache.clone(), XAU, shanghai(), 900, 0, clock.clock()));
    let sources = vec![TieSource { engine: xau, label: "黄金 15 分钟".into() }];
    let slug_0 = round_slug(XAU, MIDNIGHT);
    let mut cats = HashMap::new();
    cats.insert(
        slug_0.clone(),
        json!({"slug": slug_0, "markets": [market(MarketSpec { id: 3001, start: MIDNIGHT, winner: None, series: XAU, status: None })]}),
    );
    let api = Arc::new(SlowClockProbeApi {
        clock: clock.clone(),
        advance_on_get: Mutex::new(4.0),
        categories: RwLock::new(cats),
    });
    let poster = CapturePoster::default();
    let cfg = TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("-1001"), Some("crypto"), None, None)
        .unwrap()
        .unwrap();
    let tg = TelegramNotifier::new(
        Some(cfg),
        Some(Arc::new(poster.clone())),
        Some(api.clone() as SharedApi),
        shanghai(),
        XAU.into(),
        1,
        Lines::default().log(),
    );

    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    clock.set((MIDNIGHT + 900) as f64 + 1.2);
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    // 请求期间 clock 推进了 4s, next_wait 仍应是 ~1.5s(而不是按请求前时间算成 0.05s 死循环)
    let wait = tg.next_wait(&sources);
    assert!((1.3..=1.7).contains(&wait), "expected post-HTTP retry ~1.5s, got {wait}");

    *api.advance_on_get.lock().unwrap() = 0.0;
    let mut xau_tie = market(MarketSpec { id: 3001, start: MIDNIGHT, winner: Some("tie"), series: XAU, status: None });
    xau_tie["variantData"] = json!({"startPrice": 2650.0, "endPrice": 2650.0});
    api.categories.write().unwrap().insert(slug_0.clone(), json!({"slug": slug_0, "markets": [xau_tie]}));
    clock.advance(1.6);
    assert_eq!(tg.check_now(&sources).unwrap(), 1, "TieScope::Crypto 无 crypto 时快探测也应触发并推送");
    assert!(poster.sent()[0]["text"].as_str().unwrap().contains("黄金 15 分钟"));

    // 2) 暂停并重开时提前记下的 early_ties 应随重建立基线被吸收, 不得泄漏推送
    tg.update(Some(false), None).unwrap();
    tg.note_early_tie(XAU, MIDNIGHT + 900, 900, Some(2651.0), Some(2651.0));
    tg.update(Some(true), Some(TieScope::All)).unwrap();
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.check_now(&sources).unwrap(), 0);
    assert_eq!(poster.sent().len(), 1);

    // 3) 40 分钟前的连平历史已结束, 之后单轮平局只按普通平局提醒, 不误报"疑似价格源异常"
    let bench2 = Bench::new("tg-no-stale-run");
    let t_base = MIDNIGHT + 11 * 3600;
    bench2.clock.set((t_base + 50 * 60 + 10) as f64); // 11:50:10
    settle_in(&bench2.cache, SERIES, 300, t_base, "tie", 98000.0, 98000.0);
    settle_in(&bench2.cache, SERIES, 300, t_base + 300, "tie", 98000.0, 98000.0);
    let btc = Arc::new(Engine::new(bench2.cache.clone(), SERIES, shanghai(), 300, 0, bench2.clock.clock()));
    let btc_sources = vec![TieSource { engine: btc, label: "BTC 5 分钟".into() }];
    let poster2 = CapturePoster::default();
    let cfg2 = TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("-1002"), Some("crypto"), None, None)
        .unwrap()
        .unwrap();
    let tg2 = TelegramNotifier::new(
        Some(cfg2),
        Some(Arc::new(poster2.clone())),
        None,
        shanghai(),
        SERIES.into(),
        1,
        Lines::default().log(),
    );
    assert_eq!(tg2.check_now(&btc_sources).unwrap(), 0); // 基线记下 11:00 与 11:05 两轮旧连平
    settle_in(&bench2.cache, SERIES, 300, t_base + 45 * 60, "tie", 98100.0, 98100.0); // 11:45 孤立单次平局
    assert_eq!(tg2.check_now(&btc_sources).unwrap(), 1);
    let body = poster2.sent()[0]["text"].as_str().unwrap().to_string();
    assert!(body.contains("平局提醒") && !body.contains("疑似价格源异常"), "不应受 40 分钟前旧连平误升级: {body}");
}

#[test]
fn telegram_settings_persist_across_restart_and_handle_errors() {
    use crate::web::run::Options;
    use crate::web::telegram::{TelegramConfig, TelegramNotifier, TieScope};

    let bench = Bench::new("tg-persist");
    let root = &bench.dir.0;
    let path = root.join("telegram.json");
    let make_notifier = |env_scope: Option<&str>, settings: std::path::PathBuf, lines: &Lines| {
        let cfg = TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some("-10099"), env_scope, None, None)
            .unwrap()
            .unwrap()
            .with_settings_path(settings);
        TelegramNotifier::new(Some(cfg), None, None, shanghai(), SERIES.into(), 2, lines.log())
    };

    // 1) 首次启动无设置文件: 采用环境变量/默认值(crypto, enabled=true), 不提前写空文件
    let log1 = Lines::default();
    let tg1 = make_notifier(Some("crypto"), path.clone(), &log1);
    assert_eq!(tg1.status()["enabled"], true);
    assert_eq!(tg1.status()["scope"], "crypto");
    assert!(!path.exists());

    // 2) 页面切到"全部市场": 原子写入 telegram.json, 且绝不落盘 Bot Token 或 chat_id
    let updated = tg1.update(None, Some(TieScope::All)).unwrap();
    assert_eq!(updated["enabled"], true);
    assert_eq!(updated["scope"], "all");
    let saved_text = std::fs::read_to_string(&path).unwrap();
    assert!(!saved_text.contains(SECRET_TOKEN), "设置文件不能包含 Bot Token");
    assert!(!saved_text.contains("-10099"), "设置文件不能包含 chat_id");
    let saved_json: Value = serde_json::from_str(&saved_text).unwrap();
    assert_eq!(saved_json, json!({"enabled": true, "scope": "all", "digest": {"enabled": true, "time": "08:00", "groupWatch": false}}));

    // 3) 模拟重新部署/重启(环境变量仍为默认 crypto): 自动恢复"全部市场"
    let log2 = Lines::default();
    let tg2 = make_notifier(Some("crypto"), path.clone(), &log2);
    assert_eq!(tg2.status()["enabled"], true);
    assert_eq!(tg2.status()["scope"], "all");

    // 4) 页面暂停推送: 持久化 enabled=false, 再次重启仍保持暂停 + 全部市场
    tg2.update(Some(false), None).unwrap();
    let log3 = Lines::default();
    let tg3 = make_notifier(None, path.clone(), &log3);
    assert_eq!(tg3.status()["enabled"], false);
    assert_eq!(tg3.status()["scope"], "all");

    // 5) 设置文件损坏时: 记日志告警并回退默认值, 不阻断看板启动
    std::fs::write(&path, "{broken json").unwrap();
    let log4 = Lines::default();
    let tg4 = make_notifier(Some("crypto"), path.clone(), &log4);
    assert_eq!(tg4.status()["enabled"], true);
    assert_eq!(tg4.status()["scope"], "crypto");
    assert!(log4.all().iter().any(|line| line.contains("Telegram 设置文件")));

    // 6) 磁盘不可写时: 返回错误且不改动内存状态(保持内存与磁盘一致)
    let dir_as_file = root.join("cannot-overwrite-dir");
    std::fs::create_dir_all(&dir_as_file).unwrap();
    let tg5 = make_notifier(Some("crypto"), dir_as_file, &Lines::default());
    assert!(tg5.update(Some(false), Some(TieScope::All)).is_err());
    assert_eq!(tg5.status()["enabled"], true);
    assert_eq!(tg5.status()["scope"], "crypto");

    // 7) Options::telegram_settings_path 与 watchlist.json 同目录, 冲突时回退 cache_dir
    let opts = Options { watchlist: root.join("watchlist.json"), cache_dir: root.join("cache"), ..Options::default() };
    assert_eq!(opts.telegram_settings_path(), root.join("telegram.json"));
    let opts_clash = Options { watchlist: root.join("telegram.json"), cache_dir: root.join("cache"), ..Options::default() };
    assert_eq!(opts_clash.telegram_settings_path(), root.join("cache").join("telegram.json"));
}



/// 重启前后: 推过哪些轮存在 telegram_sent.json(和 telegram.json 放在一起), 重启后接着用 ——
/// 推过的不重推, 重启期间刚出的(收盘 30 分钟内)照常推; 第一次启动、新加的会话、换了监控范围、文件坏了的照旧不刷历史;
/// 文件里没有 chat_id, 也没有 Bot Token。
#[test]
fn sent_records_survive_restart_without_duplicates_or_misses() {
    use crate::web::telegram::{TelegramNotifier, TG_SENT_FILE};

    let board = multi_market_board("tg-restart", "-100123456:9", "crypto", FakeTelegram::ok());
    let sources = sources_of(&board);
    let cache = &board.bench.cache;
    let root = board.bench.dir.0.clone();
    let settings = root.join("telegram.json");
    let sent_file = root.join(TG_SENT_FILE);
    let tg = FakeTelegram::ok();
    let make = |chats: &str, scope: &str, lines: &Lines| {
        let cfg = TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some(chats), Some(scope), Some("https://tg.test"), None)
            .unwrap()
            .unwrap()
            .with_settings_path(settings.clone());
        TelegramNotifier::new(Some(cfg), Some(Arc::new(tg.clone())), None, shanghai(), SERIES.into(), sources.len(), lines.log())
    };
    let now = MIDNIGHT + 12 * 3600;
    let texts = || tg.calls().iter().map(|call| (call.body["chat_id"].as_str().unwrap_or("").to_string(), call.body["text"].as_str().unwrap_or("").to_string())).collect::<Vec<_>>();

    // 1) 第一次启动(没有记录文件): 启动前就有的平局当作推过了, 不推; 记录文件写好, 里面没有 chat_id 和 Token
    settle_in(cache, SERIES, 300, now - 1200, "tie", 97000.0, 97000.0);
    let first = make("-100123456:9", "crypto", &Lines::default());
    assert_eq!(first.check_now(&sources).unwrap(), 0);
    assert!(tg.calls().is_empty());
    let saved = std::fs::read_to_string(&sent_file).unwrap();
    assert!(!saved.contains("-100123456") && !saved.contains(SECRET_TOKEN), "{saved}");
    assert!(saved.contains(&(now - 1200).to_string()), "{saved}");

    // 2) 新出一轮平局: 推一次, 记进文件
    settle_in(cache, SERIES, 300, now - 600, "tie", 98000.0, 98000.0);
    assert_eq!(first.check_now(&sources).unwrap(), 1);
    assert_eq!(tg.calls().len(), 1);
    assert!(std::fs::read_to_string(&sent_file).unwrap().contains(&(now - 600).to_string()));
    drop(first);

    // 3) 重启: 停着的时候又出了一轮平局(ETH 11:55-12:00)。重启后第一次检查就推它, 已经推过的 BTC 11:50 不再推
    settle_in(cache, ETH, 300, now - 300, "tie", 3100.5, 3100.5);
    let second = make("-100123456:9", "crypto", &Lines::default());
    assert_eq!(second.check_now(&sources).unwrap(), 1, "重启期间刚出的平局要推");
    let sent = texts();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].1.contains("ETH 5 分钟"), "{}", sent[1].1);
    assert_eq!(second.check_now(&sources).unwrap(), 0, "推过的不重推");
    assert_eq!(tg.calls().len(), 2);
    drop(second);

    // 4) 重启时多加了一个会话: 原来的会话接着走(没有新平局就不推), 新会话不补推以前的平局; 之后的新平局两个会话都推
    let third = make("-100123456:9, -100777", "crypto", &Lines::default());
    assert_eq!(third.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), 2);
    board.bench.clock.advance(600.0);
    settle_in(cache, SERIES, 300, now + 300, "tie", 99000.0, 99000.0);
    assert_eq!(third.check_now(&sources).unwrap(), 2);
    let sent = texts();
    assert_eq!(sent.len(), 4);
    let mut chats: Vec<&str> = sent[2..].iter().map(|(chat, _)| chat.as_str()).collect();
    chats.sort_unstable();
    assert_eq!(chats, vec!["-100123456", "-100777"]);
    drop(third);

    // 5) 换了监控范围(全部市场)以后重启: 当作第一次, 不刷历史(包括黄金 15 分钟里还没推过的平局)
    settle_in(cache, XAU, 900, now - 300, "tie", 2650.25, 2650.25);
    let fourth = make("-100123456:9, -100777", "all", &Lines::default());
    assert_eq!(fourth.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), 4);
    drop(fourth);

    // 6) 记录文件坏了: 记一笔日志, 照旧当作第一次(不刷历史), 之后把文件重新写好
    std::fs::write(&sent_file, "{broken").unwrap();
    let lines = Lines::default();
    let fifth = make("-100123456:9, -100777", "all", &lines);
    assert_eq!(fifth.check_now(&sources).unwrap(), 0);
    assert_eq!(tg.calls().len(), 4);
    assert!(lines.all().iter().any(|line| line.contains("已推送记录读不了")), "{:?}", lines.all());
    let rewritten: Value = serde_json::from_str(&std::fs::read_to_string(&sent_file).unwrap()).unwrap();
    assert_eq!(rewritten["version"], 1);
    assert_eq!(rewritten["scope"], "all");
    assert_eq!(rewritten["chats"].as_object().unwrap().len(), 2);
}
