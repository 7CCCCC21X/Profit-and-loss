//! 联网自检: 部署以后在页面"设置"里点一下, 看看 Predict 接口、Telegram 机器人、Etherscan 这几样连不连得上、配得对不对。
//!
//! Predict 问一次刚收盘的那一轮(和平局快探测同一个请求); 数据更新看各个市场的后台同步有没有停住(见 health.rs, 不请求接口);
//! Etherscan 用配置的 Key 问一次 BNB 链;
//! Telegram 不发消息, 只看配置和最近一次发送(要真发一条用旁边的"发测试消息")。15 秒内再点给上次的结果。

use std::time::Instant;

use serde_json::{json, Value};

use super::app::App;
use super::locked;
use super::telegram::{probe_category, ProbeOutcome};

/// 15 秒内再点, 给上次的结果(不重复打外部接口)
const SELFCHECK_COOLDOWN: f64 = 15.0;

fn item(state: &str, text: impl Into<String>) -> Value {
    json!({"state": state, "text": text.into()})
}

fn predict(app: &App, now: f64) -> Value {
    let Some(api) = &app.api else {
        return item("off", "离线模式: 没有连 Predict 接口");
    };
    let market = app.primary();
    let engine = &market.engine;
    // 刚收盘的那一轮(收盘已经过了 1 分钟, 一般已经结算)
    let start = engine.round_start(now - 60.0) - engine.interval;
    let began = Instant::now();
    let outcome = probe_category(api.as_ref(), market.series(), start);
    let took = began.elapsed().as_millis();
    let when = engine.zone.format(start * 1_000_000, "%H:%M");
    match outcome {
        ProbeOutcome::Tie(..) | ProbeOutcome::SettledOther => item("ok", format!("接口正常: {when} 开盘的一轮读出了结果({took} 毫秒)")),
        ProbeOutcome::Retry => item("ok", format!("接口正常: {when} 开盘的一轮读得到, 还没出结果({took} 毫秒)")),
        ProbeOutcome::Missing => item("bad", format!("接口通了, 但找不到 {when} 开盘的那一轮(市场名或周期不对?)")),
        ProbeOutcome::AuthError(detail) => item("bad", format!("API Key 被拒绝, 检查 PREDICT_API_KEY({detail})")),
        ProbeOutcome::Transient(detail) => item("bad", format!("接口出错: {detail}")),
    }
}

fn telegram(app: &App) -> Value {
    let status = app.telegram.status();
    if status["configured"] != json!(true) {
        return item("off", "没配置 Telegram 机器人(PREDICT_TG_BOT_TOKEN 和 PREDICT_TG_CHAT_ID)");
    }
    let chats = status["chats"].as_u64().unwrap_or(0);
    if let Some(error) = status["lastError"].as_str().filter(|text| !text.is_empty()) {
        return item("bad", format!("{chats} 个会话; 最近一次发送失败: {error}"));
    }
    let paused = if status["enabled"] == json!(true) { "" } else { "(现在暂停着)" };
    let sent = status["sent"].as_u64().unwrap_or(0);
    let tested = if status["lastTestAt"].is_number() { "发过测试消息" } else { "还没发过测试消息, 点\"发测试消息\"确认能收到" };
    item("ok", format!("已配置 {chats} 个会话{paused}, 推过 {sent} 次, {tested}"))
}

/// 各个市场的后台同步在不在往前走(不请求接口, 看自己的记录)。
fn updates(app: &App) -> Value {
    match app.health.summary() {
        None => item("off", "没有后台同步(离线模式)"),
        Some((true, text)) => item("ok", text),
        Some((false, text)) => item("bad", text),
    }
}

/// 跑一遍自检(15 秒内再跑给上次的)。
pub fn run(app: &App) -> Value {
    let now = app.engine.now();
    if let Some((at, last)) = locked(&app.selfcheck).as_ref() {
        if now >= *at && now - *at < SELFCHECK_COOLDOWN {
            return last.clone();
        }
    }
    let result = json!({
        "checkedAt": now as i64,
        "items": [
            {"name": "Predict 接口", "result": predict(app, now)},
            {"name": "数据更新", "result": updates(app)},
            {"name": "Telegram 机器人", "result": telegram(app)},
            {"name": "Etherscan(链上资金)", "result": app.anomaly.etherscan_selfcheck()},
        ],
    });
    *locked(&app.selfcheck) = Some((now, result.clone()));
    result
}
