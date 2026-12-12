//! 平局 Telegram 机器人提醒: 新结算的一轮判了平局时, 自动通过 Telegram Bot API 推送到指定聊天/群组。
//!
//! 和页面上的平局提醒用同一份本地缓存数据([`super::ties::collect_ties`]), 不额外请求 predict.fun:
//! - 启动时先把缓存里已经有的平局记下, 不补发历史消息; 超过 30 分钟前收盘的(后台补拉到的旧轮次)也不发。
//! - 连着两轮以上平局, 或者同一时刻收盘有多个市场同时平局, 加重提醒"疑似价格源断了, 建议先别下单"。
//! - 支持多个 chat_id(逗号或空格分隔), 支持群组话题(`chat_id:thread_id`); 每个目标单独去重和重试,
//!   429 限流按 retry_after 等待, 401/403/400 不反复重试; 日志和接口错误里始终屏蔽 Bot Token。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::clock::Zone;
use crate::py::{self, dumps, Json};

use super::flags::{Poster, UreqPoster};
use super::ties::{collect_ties, MarketTies, TieRound, TieSnapshot, TieSource, TIE_DAYS};
use super::{guarded, locked, Fail, Log, Out, Signal};

pub const TG_TOKEN_ENV: &str = "PREDICT_TG_BOT_TOKEN";
pub const TG_CHAT_ID_ENV: &str = "PREDICT_TG_CHAT_ID";
pub const TG_SCOPE_ENV: &str = "PREDICT_TG_TIE_SCOPE";
pub const TG_API_BASE_ENV: &str = "PREDICT_TG_API_BASE";
pub const DEFAULT_TG_API_BASE: &str = "https://api.telegram.org";

/// 最近 1 小时内的平局用来算"连着几轮"和"同一时刻多市场同时平"
pub const TIE_RECENT: i64 = 3600;
/// 收盘 30 分钟以内的新平局才推送(避免补拉历史数据时刷屏)
pub const TIE_FRESH: i64 = 1800;
/// 已推送记录保留 48 小时, 防止内存持续增长
const SEEN_KEEP: i64 = 48 * 3600;
/// 请求 Telegram API 的超时时间(秒)
const TG_TIMEOUT: f64 = 12.0;
/// 临时网络错误 / 429 / 5xx 最多尝试次数
const TG_ATTEMPTS: usize = 3;
/// 页面上"发测试消息"的冷却时间(秒), 防止连点刷屏
const TEST_COOLDOWN: f64 = 3.0;
/// 一次最多推送几个接收会话
pub const MAX_CHATS: usize = 10;

/// 平局提醒监控哪些市场。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TieScope {
    /// 只看加密货币市场(看板没管加密货币市场时自动退回全部市场)
    Crypto,
    /// 看板管的全部市场
    All,
}

impl TieScope {
    pub fn parse(text: &str) -> Result<TieScope, String> {
        match py::strip(text).to_ascii_lowercase().as_str() {
            "" | "crypto" => Ok(TieScope::Crypto),
            "all" => Ok(TieScope::All),
            other => Err(format!("平局提醒范围不支持 \"{other}\"(应为 crypto 或 all)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TieScope::Crypto => "crypto",
            TieScope::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TieScope::Crypto => "加密货币市场",
            TieScope::All => "全部市场",
        }
    }
}

/// 一个 Telegram 接收目标(私聊/群组 ID 或 @频道名, 可选论坛话题 thread_id)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatTarget {
    pub chat_id: String,
    pub thread_id: Option<i64>,
}

/// Telegram 平局提醒的静态配置。
#[derive(Clone, Debug)]
pub struct TelegramConfig {
    pub token: String,
    pub chats: Vec<ChatTarget>,
    pub scope: TieScope,
    pub api_base: String,
    /// 看板对外访问地址(--public-url 第一项), 有的话在消息里附带轮次直达链接
    pub board_url: Option<String>,
}

impl TelegramConfig {
    /// 从命令行参数 / 环境变量构造配置。两边都没填返回 `Ok(None)`; 只填了一半或格式不对返回明确报错。
    pub fn from_inputs(
        token: Option<&str>,
        chats: Option<&str>,
        scope: Option<&str>,
        api_base: Option<&str>,
        board_url: Option<&str>,
    ) -> Result<Option<TelegramConfig>, String> {
        let token = py::strip(token.unwrap_or_default());
        let chats_raw = py::strip(chats.unwrap_or_default());
        if token.is_empty() && chats_raw.is_empty() {
            return Ok(None);
        }
        if token.is_empty() {
            return Err(format!("已设置 {TG_CHAT_ID_ENV} / --tg-chat-id, 但缺少 Bot Token({TG_TOKEN_ENV} / --tg-bot-token)"));
        }
        if chats_raw.is_empty() {
            return Err(format!("已设置 {TG_TOKEN_ENV} / --tg-bot-token, 但缺少接收会话 ID({TG_CHAT_ID_ENV} / --tg-chat-id)"));
        }
        if token.len() > 256 || !token.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'/' | b'?' | b'#' | b'\\')) || !token.contains(':') {
            return Err("Telegram Bot Token 格式不对(应当是 BotFather 给的 数字:密钥 形式, 不能包含空白或斜杠)".into());
        }
        let chats = parse_chats(chats_raw)?;
        let scope = TieScope::parse(scope.unwrap_or_default())?;
        let base_raw = py::strip(api_base.unwrap_or_default());
        let api_base = if base_raw.is_empty() {
            DEFAULT_TG_API_BASE.to_string()
        } else {
            let trimmed = base_raw.trim_end_matches('/');
            if !(trimmed.starts_with("https://") || trimmed.starts_with("http://"))
                || trimmed.bytes().any(|b| !b.is_ascii_graphic())
            {
                return Err("Telegram API 地址应当以 https:// 或 http:// 开头(例如 https://api.telegram.org)".into());
            }
            trimmed.to_string()
        };
        let board_url = board_url
            .map(py::strip)
            .filter(|url| {
                !url.is_empty()
                    && (url.starts_with("https://") || url.starts_with("http://"))
                    && url.bytes().all(|b| b.is_ascii_graphic())
            })
            .map(|url| url.trim_end_matches('/').to_string());
        Ok(Some(TelegramConfig { token: token.to_string(), chats, scope, api_base, board_url }))
    }

    pub fn endpoint(&self) -> String {
        format!("{}/bot{}/sendMessage", self.api_base, self.token)
    }
}

/// 解析逗号或空白分隔的 chat_id 列表(支持 `-100123456:42` 话题格式和 `@channel_name`)。
pub fn parse_chats(raw: &str) -> Result<Vec<ChatTarget>, String> {
    let mut out: Vec<ChatTarget> = Vec::new();
    for part in raw.split(|ch: char| ch == ',' || py::is_space(ch)).map(py::strip).filter(|part| !part.is_empty()) {
        let (chat, thread) = match part.split_once(':') {
            Some((chat, tid)) => {
                let id = tid
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| format!("Telegram 话题 ID 不对: \"{part}\"(冒号后面应当是正整数)"))?;
                (chat, Some(id))
            }
            None => (part, None),
        };
        let numeric = !chat.is_empty()
            && chat
                .strip_prefix('-')
                .unwrap_or(chat)
                .bytes()
                .all(|b| b.is_ascii_digit())
            && chat != "-";
        let username = chat
            .strip_prefix('@')
            .is_some_and(|name| name.len() >= 5 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        if !numeric && !username {
            return Err(format!("Telegram chat_id 格式不对: \"{part}\"(应为数字 ID、群组负数 ID 或 @频道名)"));
        }
        let target = ChatTarget { chat_id: chat.to_string(), thread_id: thread };
        if !out.contains(&target) {
            out.push(target);
        }
    }
    if out.is_empty() {
        return Err("至少需要一个 Telegram chat_id".into());
    }
    if out.len() > MAX_CHATS {
        return Err(format!("Telegram 接收会话最多配置 {MAX_CHATS} 个"));
    }
    Ok(out)
}

/// 去掉错误或日志中的 Bot Token(含冒号后的密钥段, 防止 URL 编码后泄露)。
pub fn redact_token(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.to_string();
    }
    let mut out = text.replace(token, "***");
    if let Some((_, secret)) = token.split_once(':') {
        if secret.len() >= 8 {
            out = out.replace(secret, "***");
        }
    }
    out
}

pub const PREDICT_MARKET_BASE: &str = "https://predict.fun/zh-cn/market";

const URL_SEGMENT: &percent_encoding::AsciiSet =
    &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

fn encode_url_segment(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, URL_SEGMENT).to_string()
}

/// 对应 Predict.fun 网页上这一轮的直接链接(如 https://predict.fun/zh-cn/market/btc-updown-5m-1796227200)。
pub fn predict_round_url(series: &str, start: i64) -> String {
    format!("{PREDICT_MARKET_BASE}/{}", encode_url_segment(&crate::clock::round_slug(series, start)))
}

/// 看板上这一轮的复盘链接(`{base}/?market=...#/round/{start}`, 主市场不带 `?market=`)。
pub fn board_round_url(base: &str, primary_series: Option<&str>, series: &str, start: i64) -> String {
    let base = base.trim_end_matches('/');
    let market_q = if primary_series == Some(series) {
        String::new()
    } else {
        format!("?market={}", encode_url_segment(series))
    };
    format!("{base}/{market_q}#/round/{start}")
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn html_link(url: &str, label: &str) -> String {
    format!("<a href=\"{}\">{}</a>", escape_html_attr(url), escape_html(label))
}

/// 检查 URL 能否作为 Telegram inline_keyboard 按钮链接(拒绝 localhost / 内网 IP / 无点号内网主机, 防止 400 BUTTON_URL_INVALID)。
pub fn is_tg_button_url(url: &str) -> bool {
    if !url.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
        return false;
    };
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    if auth.is_empty() {
        return false;
    }
    let hostport = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    if hostport.is_empty() || hostport.starts_with('[') || hostport.ends_with(']') {
        return false;
    }
    let host = match hostport.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            h
        }
        None => hostport,
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || !lower.contains('.')
        || lower.parse::<std::net::Ipv4Addr>().is_ok()
    {
        return false;
    }
    true
}

/// 一个市场经过分析后的平局情况。
#[derive(Clone, Debug)]
struct AnalyzedMarket<'a> {
    raw: &'a MarketTies,
    interval: i64,
    streak: usize,
    run: usize,
}

/// 一次检测发现的需要推送的新平局。
#[derive(Clone, Debug)]
pub struct PendingAlert {
    pub bad: bool,
    pub text: String,
    pub buttons: Vec<Vec<(String, String)>>,
    pub keys: Vec<(String, i64, i64)>, // (series, start, end)
}

/// 全部市场在某一快照与监控范围下预计算好的平局结构(多会话共算一次)。
struct PreparedSnap<'a> {
    analyzed: Vec<AnalyzedMarket<'a>>,
    by_end: HashMap<i64, Vec<&'a str>>,
    fresh_floor: i64,
}

fn prepare_snap<'a>(snap: &'a TieSnapshot, scope: TieScope) -> Option<PreparedSnap<'a>> {
    let now = snap.now as i64;
    let since = now - TIE_RECENT;
    let fresh_floor = now - TIE_FRESH;
    let has_crypto = snap.markets.iter().any(|m| m.group == "crypto");
    let chosen: Vec<&MarketTies> = match scope {
        TieScope::Crypto if has_crypto => snap.markets.iter().filter(|m| m.group == "crypto").collect(),
        _ => snap.markets.iter().collect(),
    };
    if chosen.is_empty() {
        return None;
    }

    let mut analyzed: Vec<AnalyzedMarket<'_>> = Vec::with_capacity(chosen.len());
    let mut by_end: HashMap<i64, Vec<&str>> = HashMap::new();
    for market in &chosen {
        let interval = if market.interval > 0 { market.interval } else { 300 };
        let starts: HashSet<i64> = market.ties.iter().map(|t| t.start).collect();
        let mut streak = 0usize;
        if let Some(latest) = market.latest {
            while starts.contains(&(latest - (streak as i64) * interval)) {
                streak += 1;
            }
        }
        let (mut run, mut cur, mut prev) = (0usize, 0usize, None::<i64>);
        for tie in &market.ties {
            let end = tie.start + interval;
            if end <= since {
                continue;
            }
            cur = if prev.is_some_and(|p| tie.start - p == interval) { cur + 1 } else { 1 };
            prev = Some(tie.start);
            run = run.max(cur);
            let labels = by_end.entry(end).or_default();
            if !labels.contains(&market.label.as_str()) {
                labels.push(market.label.as_str());
            }
        }
        analyzed.push(AnalyzedMarket { raw: market, interval, streak, run });
    }
    Some(PreparedSnap { analyzed, by_end, fresh_floor })
}

fn format_alert_for_chat(
    prepared: &PreparedSnap<'_>,
    delivered: &HashMap<(String, i64, usize), i64>,
    chat_index: usize,
    zone: &Zone,
    primary_series: Option<&str>,
    board_url: Option<&str>,
) -> Option<PendingAlert> {
    let mut groups: Vec<(&AnalyzedMarket<'_>, Vec<&TieRound>)> = Vec::new();
    let mut keys: Vec<(String, i64, i64)> = Vec::new();
    let mut fresh_ends: HashSet<i64> = HashSet::new();
    for market in &prepared.analyzed {
        let mut mine = Vec::new();
        for tie in &market.raw.ties {
            let end = tie.start + market.interval;
            if end < prepared.fresh_floor {
                continue;
            }
            if delivered.contains_key(&(market.raw.series.clone(), tie.start, chat_index)) {
                continue;
            }
            mine.push(tie);
            keys.push((market.raw.series.clone(), tie.start, end));
            fresh_ends.insert(end);
        }
        if !mine.is_empty() {
            groups.push((market, mine));
        }
    }
    if groups.is_empty() {
        return None;
    }

    // 同一时刻收盘、两个以上市场都平局(包含刚在上一拍结算的同刻平局, 避免相邻轮询漏升级)
    let mut together: Vec<(i64, Vec<&str>)> = prepared
        .by_end
        .iter()
        .filter(|(end, labels)| labels.len() >= 2 && fresh_ends.contains(end))
        .map(|(end, labels)| (*end, labels.clone()))
        .collect();
    together.sort_by(|a, b| b.0.cmp(&a.0));

    let bad = !together.is_empty() || groups.iter().any(|(m, _)| m.streak >= 2 || m.run >= 2);
    let mut lines: Vec<String> = Vec::new();
    if bad {
        lines.push("🚨 <b>疑似价格源异常 · 平局提醒</b>".into());
    } else {
        lines.push("⚖️ <b>平局提醒 · Predict 盈亏看板</b>".into());
    }
    lines.push(String::new());

    let mut buttons: Vec<Vec<(String, String)>> = Vec::new();
    for (market, ties) in groups.iter().take(5) {
        let last = ties[ties.len() - 1];
        let span = format_span(last.start, last.start + market.interval, zone);
        let price = format_price_note(last);
        let label = escape_html(&market.raw.label);
        let predict_url = predict_round_url(&market.raw.series, last.start);
        let board_link = board_url.map(|base| board_round_url(base, primary_series, &market.raw.series, last.start));
        let link_line = match &board_link {
            Some(b_url) => format!(
                "  🔗 {} · {}",
                html_link(&predict_url, "Predict 本轮"),
                html_link(b_url, "看板复盘")
            ),
            None => format!("  🔗 {}", html_link(&predict_url, "打开 Predict 本轮")),
        };
        if market.streak >= 2 {
            let span_link = html_link(&predict_url, &span);
            let price_part = if price.is_empty() {
                String::new()
            } else {
                format!("，{}", escape_html(&price))
            };
            lines.push(format!("• <b>{label}</b>：连着 {} 轮平局（最近 {span_link}{price_part}）", market.streak));
            if ties.len() > 1 {
                let extra: Vec<String> = ties
                    .iter()
                    .map(|t| html_link(&predict_round_url(&market.raw.series, t.start), &format_span(t.start, t.start + market.interval, zone)))
                    .collect();
                lines.push(format!("  本次平局：{}", extra.join("、")));
            }
            lines.push(link_line);
        } else if ties.len() == 1 {
            let price_part = if price.is_empty() {
                String::new()
            } else {
                format!("\n  {}", escape_html(&price))
            };
            lines.push(format!("• <b>{label}</b>  {}{}\n{}", html_link(&predict_url, &span), price_part, link_line));
        } else {
            let spans: Vec<String> = ties
                .iter()
                .map(|t| html_link(&predict_round_url(&market.raw.series, t.start), &format_span(t.start, t.start + market.interval, zone)))
                .collect();
            let price_part = if price.is_empty() {
                String::new()
            } else {
                format!("（{}）", escape_html(&price))
            };
            lines.push(format!("• <b>{label}</b>：{} 共 {} 轮平局{price_part}\n{}", spans.join("、"), ties.len(), link_line));
        }

        let mut row = vec![(format!("Predict · {} ↗", market.raw.label), predict_url)];
        if let Some(b_url) = board_link.filter(|u| is_tg_button_url(u)) {
            row.push(("看板复盘 ↗".to_string(), b_url));
        }
        buttons.push(row);
    }
    if groups.len() > 5 {
        lines.push(format!("• 另外还有 {} 个市场出现平局", groups.len() - 5));
    }
    for (end, labels) in together.iter().take(2) {
        let close = escape_html(&zone.format(end * 1_000_000, "%H:%M"));
        let escaped_labels: Vec<String> = labels.iter().map(|l| escape_html(l)).collect();
        lines.push(format!("• {close} 收盘同时平局：{}", escaped_labels.join("、")));
    }

    lines.push(String::new());
    if bad {
        lines.push("平局时 Up / Down 每份各兑 0.5 USDT，建议先别下单，等价格源恢复正常。".into());
    } else {
        lines.push("平局时 Up / Down 每份各兑 0.5 USDT（吃单手续费白付）。".into());
    }

    Some(PendingAlert { bad, text: lines.join("\n"), buttons, keys })
}

fn format_span(start: i64, end: i64, zone: &Zone) -> String {
    let start_us = start * 1_000_000;
    let end_us = end * 1_000_000;
    if end - start >= 86400 {
        format!("{} – {}", zone.format(start_us, "%m-%d %H:%M"), zone.format(end_us, "%m-%d %H:%M"))
    } else {
        format!("{} {}–{}", zone.format(start_us, "%m-%d"), zone.format(start_us, "%H:%M"), zone.format(end_us, "%H:%M"))
    }
}

fn format_number(value: f64) -> String {
    let fixed = format!("{value:.3}");
    let trimmed = fixed.trim_end_matches('0').trim_end_matches('.');
    let (int_part, frac_part) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    let (sign, digits) = match int_part.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", int_part),
    };
    let mut with_commas = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        let rem = digits.len() - idx;
        if idx > 0 && rem % 3 == 0 {
            with_commas.push(',');
        }
        with_commas.push(ch);
    }
    if frac_part.is_empty() {
        format!("{sign}{with_commas}")
    } else {
        format!("{sign}{with_commas}.{frac_part}")
    }
}

fn format_price_note(tie: &TieRound) -> String {
    match (tie.start_price, tie.end_price) {
        (Some(start), Some(end)) if (start - end).abs() < 1e-12 => format!("起止价都是 {}（没变）", format_number(start)),
        (Some(start), Some(end)) => format!("起止价 {} → {}", format_number(start), format_number(end)),
        _ => String::new(),
    }
}

/// 轮询间隔(秒): 5 分钟边界收盘后第 8 ~ 120 秒每 5 秒检查一次, 平时 15 秒(有新平局时也会被直接唤醒)。
pub fn poll_wait(now: f64) -> f64 {
    let after = now.rem_euclid(300.0);
    if (8.0..=120.0).contains(&after) {
        5.0
    } else if after < 8.0 {
        (8.0 - after).clamp(1.0, 8.0)
    } else {
        15.0
    }
}

struct TgState {
    enabled: bool,
    scope: TieScope,
    /// 启动(或切换范围)时先扫描一次现有缓存记入 delivered, 不补发旧平局
    primed: bool,
    /// (series, start, chat_index) -> end_ts(用于定期清理 48 小时以前的记录)
    delivered: HashMap<(String, i64, usize), i64>,
    /// 后台同步在 peek_round 阶段抢先看到的平局(整轮明细尚未写完 SQLite 时就先唤醒推送)
    early_ties: HashMap<(String, i64), (Option<f64>, Option<f64>, i64)>,
    sent: u64,
    last_sent_at: Option<f64>,
    last_error: Option<String>,
    last_test_at: Option<f64>,
}

enum SendOutcome {
    Ok,
    /// 4xx 永久性失败(Token 无效、Bot 被拉黑、chat_id 不存在), 不再反复重试
    Permanent(String),
    /// 临时性网络/限流/5xx 错误, 下个周期在 30 分钟窗口内再试
    Transient(String),
}

pub struct TelegramNotifier {
    config: Option<TelegramConfig>,
    poster: Option<Arc<dyn Poster>>,
    state: Mutex<TgState>,
    signal: Arc<Signal>,
    log: Log,
    zone: Zone,
    primary_series: String,
    markets_count: usize,
}

impl TelegramNotifier {
    pub fn new(
        config: Option<TelegramConfig>,
        poster: Option<Arc<dyn Poster>>,
        zone: Zone,
        primary_series: String,
        markets_count: usize,
        log: Log,
    ) -> TelegramNotifier {
        let scope = config.as_ref().map(|c| c.scope).unwrap_or(TieScope::Crypto);
        let enabled = config.is_some();
        let poster = match (config.is_some(), poster) {
            (true, Some(poster)) => Some(poster),
            (true, None) => UreqPoster::new().ok().map(|p| Arc::new(p) as Arc<dyn Poster>),
            (false, _) => None,
        };
        TelegramNotifier {
            config,
            poster,
            state: Mutex::new(TgState {
                enabled,
                scope,
                primed: false,
                delivered: HashMap::new(),
                early_ties: HashMap::new(),
                sent: 0,
                last_sent_at: None,
                last_error: None,
                last_test_at: None,
            }),
            signal: Arc::new(Signal::new()),
            log,
            zone,
            primary_series,
            markets_count,
        }
    }

    pub fn is_configured(&self) -> bool {
        self.config.is_some()
    }

    pub fn stop(&self) {
        self.signal.stop();
    }

    /// 后台同步刚刚写入了新的已结算轮次: 立刻叫醒监控线程检查有没有平局, 不必等下一拍轮询。
    pub fn notify_settled(&self) {
        if self.config.is_some() {
            self.signal.wake();
        }
    }

    /// 后台同步在 `peek_round` 阶段抢先看到了已判平局的轮次: 记下来并立刻叫醒监控线程推送, 不用等全轮拉完落库。
    pub fn note_early_tie(&self, series: &str, start: i64, interval: i64, start_price: Option<f64>, end_price: Option<f64>) {
        if self.config.is_none() {
            return;
        }
        let end = start + interval.max(1);
        {
            let mut state = locked(&self.state);
            state.early_ties.insert((series.to_string(), start), (start_price, end_price, end));
        }
        self.signal.wake();
    }

    /// 暴露给前端的非敏感状态(绝不包含 Bot Token 或完整 chat_id)。
    pub fn status(&self) -> Value {
        let state = locked(&self.state);
        let chats = self.config.as_ref().map(|c| c.chats.len()).unwrap_or(0);
        json!({
            "configured": self.config.is_some(),
            "enabled": self.config.is_some() && state.enabled,
            "scope": state.scope.as_str(),
            "chats": chats,
            "sent": state.sent,
            "lastSentAt": state.last_sent_at,
            "lastError": state.last_error,
        })
    }

    /// 运行时开关或切换监控范围(页面设置里操作)。切范围后重新建立基线, 避免历史旧平局立刻刷屏。
    pub fn update(&self, enabled: Option<bool>, scope: Option<TieScope>) -> Out<Value> {
        if self.config.is_none() {
            return Err(Fail::bad("尚未配置 Telegram 机器人(需要环境变量 PREDICT_TG_BOT_TOKEN 和 PREDICT_TG_CHAT_ID)"));
        }
        {
            let mut state = locked(&self.state);
            if let Some(on) = enabled {
                if on && !state.enabled {
                    state.primed = false;
                }
                state.enabled = on;
            }
            if let Some(next_scope) = scope {
                if next_scope != state.scope {
                    state.scope = next_scope;
                    state.primed = false;
                }
            }
        }
        self.signal.wake();
        Ok(self.status())
    }

    /// 发送一条测试消息, 验证 Bot Token 和 Chat ID 配置可用。
    pub fn send_test(&self, now: f64) -> Out<Value> {
        let Some(config) = &self.config else {
            return Err(Fail::bad("尚未配置 Telegram 机器人(需要环境变量 PREDICT_TG_BOT_TOKEN 和 PREDICT_TG_CHAT_ID)"));
        };
        let scope = {
            let mut state = locked(&self.state);
            if let Some(last) = state.last_test_at {
                if now - last < TEST_COOLDOWN && now >= last {
                    return Err(Fail::bad("测试消息刚发过, 请过几秒再试"));
                }
            }
            state.last_test_at = Some(now);
            state.scope
        };
        let mut text = format!(
            "✅ <b>测试消息 · Predict 盈亏看板</b>\n\nTelegram 平局提醒已连通（监控范围：{}，共 {} 个市场）。\n新结算轮次判平局时会自动推送到这里，并附带可直接点开的 Predict 轮次链接{}",
            escape_html(scope.label()),
            self.markets_count,
            if config.board_url.is_some() { "与看板复盘链接。" } else { "。" }
        );
        let mut buttons: Vec<Vec<(String, String)>> = Vec::new();
        if let Some(base) = &config.board_url {
            let home = format!("{base}/");
            text.push_str(&format!("\n\n🔗 {}", html_link(&home, "打开盈亏看板")));
            if is_tg_button_url(&home) {
                buttons.push(vec![("打开盈亏看板 ↗".into(), home)]);
            }
        }
        let text = text.as_str();
        let buttons = buttons.as_slice();
        let outcomes: Vec<SendOutcome> = if config.chats.len() > 1 && self.poster.as_ref().is_some_and(|p| p.supports_concurrent()) {
            std::thread::scope(|scope| {
                let handles: Vec<_> = config
                    .chats
                    .iter()
                    .map(|target| scope.spawn(move || self.deliver(config, target, text, buttons, 1)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap_or_else(|_| SendOutcome::Transient("发送线程异常".into())))
                    .collect()
            })
        } else {
            config.chats.iter().map(|target| self.deliver(config, target, text, buttons, 1)).collect()
        };
        let mut errors = Vec::new();
        let mut ok_count = 0usize;
        for outcome in outcomes {
            match outcome {
                SendOutcome::Ok => ok_count += 1,
                SendOutcome::Permanent(err) | SendOutcome::Transient(err) => errors.push(err),
            }
        }
        if ok_count == 0 {
            let message = errors.into_iter().next().unwrap_or_else(|| "发送失败".into());
            locked(&self.state).last_error = Some(message.clone());
            return Err(Fail::bad(format!("Telegram 测试消息发送失败: {message}")));
        }
        {
            let mut state = locked(&self.state);
            state.sent += ok_count as u64;
            state.last_sent_at = Some(now);
            state.last_error = errors.first().cloned();
        }
        Ok(json!({
            "ok": true,
            "delivered": ok_count,
            "total": config.chats.len(),
            "warning": errors.first(),
            "status": self.status(),
        }))
    }

    /// 启动后台监控线程(只读本地缓存, 不增加上游 API 负担)。
    pub fn start(self: &Arc<Self>, sources: Vec<TieSource>) {
        if self.config.is_none() || sources.is_empty() {
            return;
        }
        let me = Arc::clone(self);
        let work = move || {
            // 先跑一次建立启动基线, 不推送历史平局
            me.signal.clear();
            match guarded(|| me.check_now(&sources)) {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => (me.log)(&format!("[注意] Telegram 平局提醒初始化失败: {err}")),
                Err(detail) => (me.log)(&format!("[注意] Telegram 平局提醒初始化异常: {detail}")),
            }
            while !me.signal.stopped() {
                let now = sources[0].engine.now();
                if me.signal.wait(poll_wait(now)) {
                    break;
                }
                me.signal.clear();
                match guarded(|| me.check_now(&sources)) {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => (me.log)(&format!("[注意] Telegram 平局提醒检查失败: {err}")),
                    Err(detail) => (me.log)(&format!("[注意] Telegram 平局提醒线程异常恢复: {detail}")),
                }
            }
        };
        if let Err(err) = super::spawn("predict-tg", work) {
            (self.log)(&format!("[注意] 后台线程 predict-tg 启动不了: {err}"));
        }
    }

    /// 执行一次平局检查与推送(返回本次成功发出的消息条数; 测试可直接驱动)。
    pub fn check_now(&self, sources: &[TieSource]) -> Out<usize> {
        let Some(config) = &self.config else {
            return Ok(0);
        };
        let early_snapshot = {
            let state = locked(&self.state);
            if state.primed && !state.enabled {
                return Ok(0);
            }
            state.early_ties.clone()
        };
        let mut snap = collect_ties(sources, TIE_DAYS)?;
        let now_i64 = snap.now as i64;
        let fresh_floor = now_i64 - TIE_FRESH;
        let in_db: HashSet<(String, i64)> = snap
            .markets
            .iter()
            .flat_map(|m| m.ties.iter().map(move |t| (m.series.clone(), t.start)))
            .collect();

        let was_primed = {
            let mut state = locked(&self.state);
            // 定期清理 48 小时以前的去重记录与已过期/已入库的早鸟平局
            state.delivered.retain(|_, end_ts| *end_ts >= now_i64 - SEEN_KEEP);
            state.early_ties.retain(|key, (_, _, end_ts)| *end_ts >= fresh_floor && !in_db.contains(key));
            let was_primed = state.primed;
            if !state.primed {
                for market in &snap.markets {
                    let interval = if market.interval > 0 { market.interval } else { 300 };
                    for tie in &market.ties {
                        let end = tie.start + interval;
                        for chat_idx in 0..config.chats.len() {
                            state.delivered.insert((market.series.clone(), tie.start, chat_idx), end);
                        }
                    }
                }
                state.primed = true;
            }
            was_primed
        };

        // 把还没写进 SQLite 的早鸟平局并入当前视图(启动建基线时跳过旧早鸟; 正常运行发现的新早鸟保留)
        if !early_snapshot.is_empty() {
            for ((series, start), (sp, ep, end_ts)) in &early_snapshot {
                if *end_ts < fresh_floor || in_db.contains(&(series.clone(), *start)) {
                    continue;
                }
                if let Some(market) = snap.markets.iter_mut().find(|m| m.series == *series) {
                    if let Err(pos) = market.ties.binary_search_by_key(start, |t| t.start) {
                        market.ties.insert(pos, TieRound { start: *start, start_price: *sp, end_price: *ep });
                    }
                    market.latest = Some(market.latest.map_or(*start, |latest| latest.max(*start)));
                }
            }
        }

        if !was_primed && early_snapshot.is_empty() {
            return Ok(0);
        }

        let (enabled, scope, delivered_snapshot) = {
            let state = locked(&self.state);
            if !state.enabled {
                return Ok(0);
            }
            (state.enabled, state.scope, state.delivered.clone())
        };
        let _ = enabled;
        let Some(prepared) = prepare_snap(&snap, scope) else {
            return Ok(0);
        };
        let mut alerts = Vec::new();
        for chat_idx in 0..config.chats.len() {
            if let Some(alert) = format_alert_for_chat(
                &prepared,
                &delivered_snapshot,
                chat_idx,
                &self.zone,
                Some(self.primary_series.as_str()),
                config.board_url.as_deref(),
            ) {
                alerts.push((chat_idx, alert));
            }
        }
        if alerts.is_empty() {
            return Ok(0);
        }

        let outcomes: Vec<(usize, Vec<(String, i64, i64)>, bool, SendOutcome)> =
            if alerts.len() > 1 && self.poster.as_ref().is_some_and(|p| p.supports_concurrent()) {
                std::thread::scope(|thread_scope| {
                    let handles: Vec<_> = alerts
                        .into_iter()
                        .map(|(chat_idx, alert)| {
                            let target = &config.chats[chat_idx];
                            thread_scope.spawn(move || {
                                let outcome = guarded(|| self.deliver(config, target, &alert.text, &alert.buttons, TG_ATTEMPTS))
                                    .unwrap_or_else(|detail| SendOutcome::Transient(format!("发送异常: {detail}")));
                                (chat_idx, alert.keys, alert.bad, outcome)
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .filter_map(|handle| handle.join().ok())
                        .collect()
                })
            } else {
                alerts
                    .into_iter()
                    .map(|(chat_idx, alert)| {
                        let target = &config.chats[chat_idx];
                        let outcome = self.deliver(config, target, &alert.text, &alert.buttons, TG_ATTEMPTS);
                        (chat_idx, alert.keys, alert.bad, outcome)
                    })
                    .collect()
            };

        let mut sent_now = 0usize;
        let mut batch_error: Option<String> = None;
        for (chat_idx, keys, bad, outcome) in outcomes {
            match outcome {
                SendOutcome::Ok => {
                    sent_now += 1;
                    let kind = if bad { "疑似价格源异常告警" } else { "平局提醒" };
                    (self.log)(&format!("[Telegram] 已推送{kind}({} 轮)", keys.len()));
                    let mut state = locked(&self.state);
                    for (series, start, end) in keys {
                        state.delivered.insert((series, start, chat_idx), end);
                    }
                    state.sent += 1;
                    state.last_sent_at = Some(snap.now);
                }
                SendOutcome::Permanent(err) => {
                    (self.log)(&format!("[注意] Telegram 平局提醒发送失败(不再重试该轮): {err}"));
                    let mut state = locked(&self.state);
                    for (series, start, end) in keys {
                        state.delivered.insert((series, start, chat_idx), end);
                    }
                    if batch_error.is_none() {
                        batch_error = Some(err);
                    }
                }
                SendOutcome::Transient(err) => {
                    (self.log)(&format!("[注意] Telegram 平局提醒暂时发送失败(稍后重试): {err}"));
                    if batch_error.is_none() {
                        batch_error = Some(err);
                    }
                }
            }
        }
        {
            let mut state = locked(&self.state);
            state.last_error = batch_error;
        }
        Ok(sent_now)
    }

    fn deliver(
        &self,
        config: &TelegramConfig,
        target: &ChatTarget,
        text: &str,
        buttons: &[Vec<(String, String)>],
        attempts: usize,
    ) -> SendOutcome {
        let Some(poster) = &self.poster else {
            return SendOutcome::Permanent("HTTP 客户端未初始化".into());
        };
        let url = config.endpoint();
        let mut payload = json!({
            "chat_id": target.chat_id,
            "text": text,
            "parse_mode": "HTML",
            "disable_web_page_preview": true,
        });
        if !buttons.is_empty() {
            let rows: Vec<Vec<Value>> = buttons
                .iter()
                .map(|row| row.iter().map(|(label, link)| json!({ "text": label, "url": link })).collect())
                .collect();
            payload["reply_markup"] = json!({ "inline_keyboard": rows });
        }
        if let Some(tid) = target.thread_id {
            payload["message_thread_id"] = json!(tid);
        }
        let body = dumps(&payload, Json::COMPACT).into_bytes();
        let headers = [("Content-Type", "application/json")];

        let max_attempts = attempts.max(1);
        let mut last_err = String::new();
        for attempt in 0..max_attempts {
            match poster.post(&url, &body, &headers, TG_TIMEOUT) {
                Ok(reply) => {
                    let parsed: Option<Value> = serde_json::from_slice(&reply.body).ok();
                    let ok = parsed.as_ref().and_then(|v| v.get("ok")).and_then(Value::as_bool) == Some(true);
                    if reply.status == 200 && ok {
                        return SendOutcome::Ok;
                    }
                    let desc = parsed
                        .as_ref()
                        .and_then(|v| v.get("description"))
                        .and_then(Value::as_str)
                        .map(|d| redact_token(d, &config.token))
                        .unwrap_or_else(|| format!("HTTP {}", reply.status));
                    if reply.status == 429 {
                        last_err = format!("Telegram 限流(429): {desc}");
                        let wait = parsed
                            .as_ref()
                            .and_then(|v| v.pointer("/parameters/retry_after"))
                            .and_then(Value::as_f64)
                            .unwrap_or(2.0)
                            .clamp(1.0, 30.0);
                        if attempt + 1 < max_attempts && !self.signal.pause(wait) {
                            continue;
                        }
                        return SendOutcome::Transient(last_err);
                    }
                    if (400..500).contains(&reply.status) {
                        return SendOutcome::Permanent(format!("Telegram 拒绝({}): {desc}", reply.status));
                    }
                    last_err = format!("Telegram 服务端出错({}): {desc}", reply.status);
                }
                Err(err) => {
                    last_err = format!("连不上 Telegram: {}", redact_token(&err, &config.token));
                }
            }
            if attempt + 1 < max_attempts && self.signal.pause(1.5 * (attempt as f64 + 1.0)) {
                return SendOutcome::Transient("看板正在退出".into());
            }
        }
        SendOutcome::Transient(last_err)
    }
}
