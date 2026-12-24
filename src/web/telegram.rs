//! 平局 Telegram 机器人提醒: 新结算的一轮判了平局时, 自动通过 Telegram Bot API 推送到指定聊天/群组。
//!
//! 双通道发现平局:
//! - 快通道: 收盘 1 秒后直接轻量探测 Predict `/categories/{slug}` 结算结果, 不等待 `/orders/matches` 成交同步与历史补拉,
//!   一旦判平立即推送(前 30 秒每 1.5 秒重试, 30~120 秒每 3 秒重试)。
//! - 兜底通道: 与页面共用本地缓存 [`super::ties::collect_ties`], 确保任何已入库或 `peek_round` 捕获的平局都不遗漏且不重复推送。
//! - 启动时先把缓存里已经有的平局记下, 不补发历史消息; 超过 30 分钟前收盘的(后台补拉到的旧轮次)也不发。
//! - 连着两轮以上平局, 或者同一时刻收盘有多个市场同时平局, 加重提醒"疑似价格源断了, 建议先别下单"。
//! - 支持多个 chat_id(逗号或空格分隔), 支持群组话题(`chat_id:thread_id`); 每个目标单独去重和重试,
//!   429 限流按 retry_after 等待, 401/403/400 不反复重试; 日志和接口错误里始终屏蔽 Bot Token。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::client::Query;
use crate::clock::{round_slug, Zone};
use crate::ledger::{outcome_payouts, Market};
use crate::py::{self, dumps, Json};

use super::flags::{Poster, UreqPoster};
use super::ties::{collect_ties, MarketTies, TieRound, TieSnapshot, TieSource, TIE_DAYS};
use super::watch::write_json;
use super::{guarded, locked, Fail, Log, Out, SharedApi, Signal};

pub const TG_TOKEN_ENV: &str = "PREDICT_TG_BOT_TOKEN";
pub const TG_CHAT_ID_ENV: &str = "PREDICT_TG_CHAT_ID";
pub const TG_SCOPE_ENV: &str = "PREDICT_TG_TIE_SCOPE";
pub const TG_API_BASE_ENV: &str = "PREDICT_TG_API_BASE";
pub const DEFAULT_TG_API_BASE: &str = "https://api.telegram.org";

/// 最近 1 小时内的平局用来算"连着几轮"和"同一时刻多市场同时平局"
pub const TIE_RECENT: i64 = 3600;
/// 收盘 30 分钟以内的新平局才推送(避免补拉历史数据时刷屏)
pub const TIE_FRESH: i64 = 1800;
/// 已推送记录保留 48 小时, 防止内存持续增长
const SEEN_KEEP: i64 = 48 * 3600;
/// 已推送记录的文件(和 telegram.json 放在一起): 重启以后接着用, 不重推、也不漏推重启前后刚出的平局。
/// 只存市场、轮次和接收会话的指纹(不存 chat_id 本身, 更不存 Bot Token)
pub const TG_SENT_FILE: &str = "telegram_sent.json";
/// 请求 Telegram API 的超时时间(秒)
const TG_TIMEOUT: f64 = 12.0;
/// 临时网络错误 / 429 / 5xx 最多尝试次数
const TG_ATTEMPTS: usize = 3;
/// 一条平局提醒暂时发不出去时, 最多再试几轮检查(每轮之间等 30 秒、1、2、4、8 分钟), 之后放弃并记一笔。
/// 以前每轮检查(5 ~ 15 秒一次)都重试三遍、一直到收盘后 30 分钟: Telegram 其实收到了只是回答超时的话, 群里会收到几十上百条一样的
const TG_MAX_CYCLES: u32 = 5;
/// 页面上"发测试消息"的冷却时间(秒), 防止连点刷屏
const TEST_COOLDOWN: f64 = 3.0;
/// 一次最多推送几个接收会话
pub const MAX_CHATS: usize = 10;
/// 收盘后首次直接探测结算结果的等待时间(秒)
const FAST_FIRST_DELAY: f64 = 1.0;
/// 收盘后前 30 秒内的快探测重试间隔(秒)
const FAST_RETRY_EARLY: f64 = 1.5;
/// 收盘后 30~120 秒内的快探测重试间隔(秒)
const FAST_RETRY_LATE: f64 = 3.0;
/// 单个刚收盘轮次的最长快探测窗口(秒)
const FAST_PROBE_WINDOW: f64 = 120.0;
/// 网络错误或 5xx 后的快探测退避间隔(秒)
const FAST_ERR_RETRY: f64 = 5.0;
/// 一个刚收盘的轮次最多快探测几次: 间隔逐次加大(1.5、3、3、6、6、12、12 秒…), 探满了交给后台同步
/// (它收盘后一两分钟内也会把结果写进来)。以前固定 1.5 / 3 秒一直探到 120 秒, 结算慢的时候一轮一个市场就要四十多次请求,
/// 和录订单簿共用同一份接口额度
const FAST_MAX_PROBES: u32 = 8;
/// 401/403 鉴权失败时的快探测冷却时间(秒)
const FAST_AUTH_COOL: f64 = 60.0;
/// 同刻多市场同时收盘时并发探测的最大工作线程数
const FAST_PROBE_WORKERS: usize = 6;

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

impl ChatTarget {
    /// 是不是和机器人的私聊: 私聊的 id 是正数, 群和超级群、频道是负数, 公开的频道和群写成 @名字。
    pub fn is_private(&self) -> bool {
        self.chat_id.parse::<i64>().is_ok_and(|id| id > 0)
    }
}

/// 没配置机器人时, 改设置、发测试消息的回答
const NOT_CONFIGURED: &str = "尚未配置 Telegram 机器人(需要环境变量 PREDICT_TG_BOT_TOKEN 和 PREDICT_TG_CHAT_ID)";

/// Telegram 平局提醒的静态配置。
#[derive(Clone, Debug)]
pub struct TelegramConfig {
    pub token: String,
    pub chats: Vec<ChatTarget>,
    pub scope: TieScope,
    pub api_base: String,
    /// 看板对外访问地址(--public-url 第一项), 有的话在消息里附带轮次直达链接
    pub board_url: Option<String>,
    /// 运行时设置(开关、监控范围)持久化文件路径(只存非敏感偏好, 不存 Token/chat_id)
    pub settings_path: Option<PathBuf>,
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
        Ok(Some(TelegramConfig { token: token.to_string(), chats, scope, api_base, board_url, settings_path: None }))
    }

    pub fn with_settings_path(mut self, path: PathBuf) -> Self {
        self.settings_path = Some(path);
        self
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

pub fn escape_html(text: &str) -> String {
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

pub fn html_link(url: &str, label: &str) -> String {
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
    !(lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || !lower.contains('.')
        || lower.parse::<std::net::Ipv4Addr>().is_ok())
}

/// 一个市场经过分析后的平局情况。
#[derive(Clone, Debug)]
struct AnalyzedMarket<'a> {
    raw: &'a MarketTies,
    interval: i64,
    streak: usize,
    starts: HashSet<i64>,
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
        for tie in &market.ties {
            let end = tie.start + interval;
            if end <= since {
                continue;
            }
            let labels = by_end.entry(end).or_default();
            if !labels.contains(&market.label.as_str()) {
                labels.push(market.label.as_str());
            }
        }
        analyzed.push(AnalyzedMarket { raw: market, interval, streak, starts });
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
    together.sort_by_key(|a| std::cmp::Reverse(a.0));

    let fresh_consecutive = groups.iter().any(|(m, mine)| {
        m.streak >= 2
            || mine
                .iter()
                .any(|t| m.starts.contains(&(t.start - m.interval)) || m.starts.contains(&(t.start + m.interval)))
    });
    let bad = !together.is_empty() || fresh_consecutive;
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

fn price_f64(value: &Value) -> Option<f64> {
    if let Some(number) = value.as_f64() {
        return number.is_finite().then_some(number);
    }
    value.as_str().and_then(py::parse_float).filter(|number| number.is_finite())
}

#[derive(Clone, Copy, Debug)]
enum ProbeMark {
    /// (下一次什么时候探, 已经探了几次)
    Retry(f64, u32),
    Done,
}

/// 这个轮次已经快探测了几次(没探过是 0)。
fn probe_tries(mark: Option<&ProbeMark>) -> u32 {
    match mark {
        Some(ProbeMark::Retry(_, tries)) => *tries,
        _ => 0,
    }
}

#[derive(Debug)]
pub(crate) enum ProbeOutcome {
    Tie(Option<f64>, Option<f64>),
    SettledOther,
    Missing,
    Retry,
    Transient(String),
    AuthError(String),
}

pub(crate) fn probe_category(api: &dyn crate::client::Api, series: &str, start: i64) -> ProbeOutcome {
    let slug = round_slug(series, start);
    let path = format!("/categories/{slug}");
    let reply = match api.get(&path, &Query::new()) {
        Ok(reply) => reply,
        Err(err) if err.status == 404 => return ProbeOutcome::Missing,
        Err(err) if matches!(err.status, 401 | 403) => return ProbeOutcome::AuthError(err.to_string()),
        Err(err) => return ProbeOutcome::Transient(err.to_string()),
    };
    let Some(markets) = reply["data"]["markets"].as_array().or_else(|| reply["markets"].as_array()) else {
        return ProbeOutcome::Retry;
    };
    let mut any_settled = false;
    for raw in markets {
        let parsed = Market::slim(raw);
        let Some(payouts) = outcome_payouts(&parsed) else {
            continue;
        };
        any_settled = true;
        if payouts.iter().filter(|(_, payout)| payout.is_positive()).count() > 1 {
            let start_price = price_f64(&parsed.start_price);
            let end_price = price_f64(&parsed.end_price);
            return ProbeOutcome::Tie(start_price, end_price);
        }
    }
    if any_settled { ProbeOutcome::SettledOther } else { ProbeOutcome::Retry }
}

type EarlyTieMap = HashMap<(String, i64), (Option<f64>, Option<f64>, i64)>;

struct TgState {
    enabled: bool,
    scope: TieScope,
    /// 启动(或切换范围)时先扫描一次现有缓存记入 delivered, 不补发旧平局
    primed: bool,
    /// 每次开关或切换监控范围递增, 防止在途探测把旧状态写回或跨范围发送
    epoch: u64,
    /// 建立基线时刻(Unix 秒): 快探测只盯这一刻之后才收盘的轮次
    started_at: f64,
    /// 每天早上那条小结的设置(见 digest.rs)
    digest: DigestPrefs,
    /// (series, start) -> 快探测状态(等待重试 / 已出结果或过期放弃)
    probed: HashMap<(String, i64), ProbeMark>,
    /// 401/403 鉴权失败时的快探测冷却截止时刻
    probe_blocked_until: f64,
    /// (series, start, chat_index) -> end_ts(用于定期清理 48 小时以前的记录)
    delivered: HashMap<(String, i64, usize), i64>,
    /// 后台同步在 peek_round 或快探测阶段抢先看到的平局(整轮明细尚未写完 SQLite 时就先唤醒推送)
    early_ties: EarlyTieMap,
    /// (series, start, chat_index) -> (暂时发送失败了几轮, 下一次什么时候再试, end_ts)
    send_backoff: HashMap<(String, i64, usize), (u32, f64, i64)>,
    sent: u64,
    last_sent_at: Option<f64>,
    last_error: Option<String>,
    last_test_at: Option<f64>,
    /// 上次运行存下来的已推送记录(第一次建基线时用一次就清掉)
    restored: Option<RestoredSent>,
    /// 只推一次的提醒(比如某个市场要换到新协议): 名字 -> 推的是哪一轮(Unix 秒)。和已推送记录存在一起, 重启也不重复推
    notices: BTreeMap<String, i64>,
    /// delivered / notices 改过、还没写进文件
    persist_dirty: bool,
}

/// 文件里读回来的已推送记录: 当时的监控范围, 每个接收会话(指纹) -> 推过的 (市场, 轮次开始, 收盘)。
struct RestoredSent {
    scope: TieScope,
    chats: HashMap<String, Vec<(String, i64, i64)>>,
    /// 只推一次的提醒(1.15.0 起才有)
    notices: BTreeMap<String, i64>,
}

fn digest_key(target: &ChatTarget) -> String {
    format!("{DIGEST_KEY}{}", chat_fingerprint(target))
}

/// 接收会话的指纹(FNV-1a 64 位): 认得出是不是同一个会话, 文件里又看不出 chat_id。
fn chat_fingerprint(target: &ChatTarget) -> String {
    let text = match target.thread_id {
        Some(thread) => format!("{}:{thread}", target.chat_id),
        None => target.chat_id.clone(),
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("c{hash:016x}")
}

fn load_sent(path: &Path) -> Result<Option<RestoredSent>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    let data: Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
    if data.get("version").and_then(Value::as_i64) != Some(1) {
        return Err("版本不对".into());
    }
    let scope = TieScope::parse(data.get("scope").and_then(Value::as_str).unwrap_or_default())?;
    let Some(chats_raw) = data.get("chats").and_then(Value::as_object) else {
        return Err("缺少 chats".into());
    };
    let mut chats = HashMap::new();
    for (key, list) in chats_raw {
        let Some(items) = list.as_array() else {
            return Err("chats 里应当是列表".into());
        };
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let parsed = item.as_array().and_then(|row| match row.as_slice() {
                [series, start, end] => Some((series.as_str()?.to_string(), start.as_i64()?, end.as_i64()?)),
                _ => None,
            });
            match parsed {
                Some(row) => rows.push(row),
                None => return Err("推送记录应当是 [市场, 开始时间, 收盘时间]".into()),
            }
        }
        chats.insert(key.clone(), rows);
    }
    let notices = match data.get("notices").and_then(Value::as_object) {
        Some(items) => items.iter().filter_map(|(key, at)| Some((key.clone(), at.as_i64()?))).collect(),
        None => BTreeMap::new(),
    };
    Ok(Some(RestoredSent { scope, chats, notices }))
}

pub enum SendOutcome {
    Ok,
    /// 4xx 永久性失败(Token 无效、Bot 被拉黑、chat_id 不存在), 不再反复重试
    Permanent(String),
    /// 临时性网络/限流/5xx 错误, 下个周期在 30 分钟窗口内再试
    Transient(String),
}

impl SendOutcome {
    /// 没发成的话, 为什么。
    pub fn error(&self) -> Option<String> {
        match self {
            SendOutcome::Ok => None,
            SendOutcome::Permanent(err) | SendOutcome::Transient(err) => Some(err.clone()),
        }
    }
}

pub struct TelegramNotifier {
    config: Option<TelegramConfig>,
    poster: Option<Arc<dyn Poster>>,
    api: Option<SharedApi>,
    state: Mutex<TgState>,
    signal: Arc<Signal>,
    log: Log,
    zone: Zone,
    primary_series: String,
    markets_count: usize,
    /// 已推送记录文件(没配置设置文件路径时不存)
    sent_path: Option<PathBuf>,
    /// 写已推送记录文件时排队(先拿这把锁再取快照, 旧快照不会盖掉新的)
    persist_lock: Mutex<()>,
}

struct SavedPrefs {
    enabled: Option<bool>,
    scope: Option<TieScope>,
    digest: DigestPatch,
}

/// 小结默认几点发: 早上 8 点(从零点起的分钟数)
pub const DIGEST_MINUTE: i64 = 8 * 60;
/// 已推送记录里, 每个会话的小结发到哪一天了, 记在 `digest:<会话指纹>` 这个名字下(值是 20261223 这样的日期)
const DIGEST_KEY: &str = "digest:";

/// 每天早上那条小结的设置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DigestPrefs {
    pub enabled: bool,
    /// 几点发: 从零点起的分钟数(看板的时区)
    pub minute: i64,
    /// 群和频道里也写观察地址的赚亏(默认不写: 群里的人都看得到)
    pub group_watch: bool,
}

/// 小结的设置里要改的那几项(没给的不动)。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DigestPatch {
    pub enabled: Option<bool>,
    pub minute: Option<i64>,
    pub group_watch: Option<bool>,
}

impl DigestPatch {
    /// `{"enabled": bool, "time": "08:00", "groupWatch": bool}`, 都可以不给。设置文件和页面交上来的都是这个样子。
    pub fn parse(value: &Value) -> Result<DigestPatch, String> {
        let Some(map) = value.as_object() else {
            return Err("digest 应当是一个对象".into());
        };
        let switch = |key: &str| match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(on)) => Ok(Some(*on)),
            _ => Err(format!("digest.{key} 应当是 true 或 false")),
        };
        let minute = match map.get("time") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_str().and_then(parse_clock).ok_or("digest.time 应当是 08:00 这样的时间(00:00 ~ 23:59)")?),
        };
        Ok(DigestPatch { enabled: switch("enabled")?, minute, group_watch: switch("groupWatch")? })
    }

    fn apply(self, now: DigestPrefs) -> DigestPrefs {
        DigestPrefs {
            enabled: self.enabled.unwrap_or(now.enabled),
            minute: self.minute.unwrap_or(now.minute),
            group_watch: self.group_watch.unwrap_or(now.group_watch),
        }
    }
}

/// "08:00" -> 从零点起的分钟数。
fn parse_clock(text: &str) -> Option<i64> {
    let (hour, minute) = text.split_once(':')?;
    let part = |text: &str, most: i64| {
        (text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit())).then(|| text.parse::<i64>().ok()).flatten().filter(|value| *value <= most)
    };
    Some(part(hour, 23)? * 60 + part(minute, 59)?)
}

/// 从零点起的分钟数 -> "08:00"。
pub fn clock_text(minute: i64) -> String {
    format!("{:02}:{:02}", minute.div_euclid(60), minute.rem_euclid(60))
}

fn load_saved_prefs(path: &Path) -> Result<Option<SavedPrefs>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    let data: Value = serde_json::from_str(&text).map_err(|err| err.to_string())?;
    let Some(map) = data.as_object() else {
        return Err("应当是 {\"enabled\": true/false, \"scope\": \"crypto\"|\"all\"} 的样子".into());
    };
    let enabled = match map.get("enabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(on)) => Some(*on),
        _ => return Err("enabled 应当是 true 或 false".into()),
    };
    let scope = match map.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(TieScope::parse(text)?),
        _ => return Err("scope 应当是 crypto 或 all".into()),
    };
    // 1.18.0 起才有
    let digest = match map.get("digest") {
        None | Some(Value::Null) => DigestPatch::default(),
        Some(value) => DigestPatch::parse(value)?,
    };
    Ok(Some(SavedPrefs { enabled, scope, digest }))
}

fn save_prefs(path: &Path, enabled: bool, scope: TieScope, digest: DigestPrefs) -> Out<()> {
    let doc = json!({
        "enabled": enabled,
        "scope": scope.as_str(),
        "digest": { "enabled": digest.enabled, "time": clock_text(digest.minute), "groupWatch": digest.group_watch },
    });
    write_json(path, &doc, "telegram").map_err(|err| Fail::internal(format!("Telegram 设置写不进 {}: {err}", path.display())))
}

impl TelegramNotifier {
    pub fn new(
        config: Option<TelegramConfig>,
        poster: Option<Arc<dyn Poster>>,
        api: Option<SharedApi>,
        zone: Zone,
        primary_series: String,
        markets_count: usize,
        log: Log,
    ) -> TelegramNotifier {
        let mut scope = config.as_ref().map(|c| c.scope).unwrap_or(TieScope::Crypto);
        let mut enabled = config.is_some();
        let mut digest = DigestPatch::default();
        if let Some(path) = config.as_ref().and_then(|c| c.settings_path.as_deref()) {
            match load_saved_prefs(path) {
                Ok(Some(saved)) => {
                    if let Some(on) = saved.enabled {
                        enabled = on;
                    }
                    if let Some(sc) = saved.scope {
                        scope = sc;
                    }
                    digest = saved.digest;
                }
                Ok(None) => {}
                Err(err) => {
                    log(&format!("[注意] Telegram 设置文件 {} 读不了({err}), 先用默认设置", path.display()));
                }
            }
        }
        let sent_path = config.as_ref().and_then(|c| c.settings_path.as_deref()).map(|path| path.with_file_name(TG_SENT_FILE));
        let restored = match sent_path.as_deref().map(load_sent) {
            Some(Ok(found)) => found,
            Some(Err(err)) => {
                log(&format!("[注意] Telegram 已推送记录读不了({err}), 这次启动先把现有的平局都当作推过了"));
                None
            }
            None => None,
        };
        let notices = restored.as_ref().map(|saved| saved.notices.clone()).unwrap_or_default();
        let poster = match (config.is_some(), poster) {
            (true, Some(poster)) => Some(poster),
            (true, None) => UreqPoster::new().ok().map(|p| Arc::new(p) as Arc<dyn Poster>),
            (false, _) => None,
        };
        // 小结没单独设过的话, 跟着平局提醒那时的开关: 已经暂停了推送的, 更新以后不会自己开始发
        let digest = digest.apply(DigestPrefs { enabled, minute: DIGEST_MINUTE, group_watch: false });
        TelegramNotifier {
            config,
            poster,
            api,
            state: Mutex::new(TgState {
                enabled,
                scope,
                primed: false,
                epoch: 0,
                started_at: 0.0,
                digest,
                probed: HashMap::new(),
                probe_blocked_until: 0.0,
                delivered: HashMap::new(),
                early_ties: HashMap::new(),
                send_backoff: HashMap::new(),
                sent: 0,
                last_sent_at: None,
                last_error: None,
                last_test_at: None,
                restored,
                notices,
                persist_dirty: false,
            }),
            signal: Arc::new(Signal::new()),
            log,
            zone,
            primary_series,
            markets_count,
            sent_path,
            persist_lock: Mutex::new(()),
        }
    }

    /// 已推送记录有改动的话写进文件(原子替换)。写不进去时下次有改动再试, 不影响推送。
    fn persist_sent(&self, now: f64) {
        let (Some(path), Some(config)) = (self.sent_path.as_deref(), self.config.as_ref()) else {
            return;
        };
        let _queue = locked(&self.persist_lock);
        let doc = {
            let mut state = locked(&self.state);
            // 基线还没建好的时候 delivered 是空的: 先不写, 不然把上次存下来的记录盖没了(留着 dirty, 建好以后一起写)
            if !state.persist_dirty || !state.primed {
                return;
            }
            state.persist_dirty = false;
            let mut chats = serde_json::Map::new();
            for (chat_idx, target) in config.chats.iter().enumerate() {
                let mut rows: Vec<(&String, i64, i64)> = state
                    .delivered
                    .iter()
                    .filter(|((_, _, idx), _)| *idx == chat_idx)
                    .map(|((series, start, _), end)| (series, *start, *end))
                    .collect();
                rows.sort();
                chats.insert(chat_fingerprint(target), Value::from(rows.into_iter().map(|(series, start, end)| json!([series, start, end])).collect::<Vec<_>>()));
            }
            json!({ "version": 1, "savedAt": now as i64, "scope": state.scope.as_str(), "chats": chats, "notices": state.notices })
        };
        if let Err(err) = write_json(path, &doc, "telegram-sent") {
            locked(&self.state).persist_dirty = true;
            (self.log)(&format!("[注意] Telegram 已推送记录写不进 {}: {err}(重启后可能重推或漏推刚出的平局)", path.display()));
        }
    }

    pub fn is_configured(&self) -> bool {
        self.config.is_some()
    }

    /// 配置了、也没在页面上暂停推送。
    pub fn active(&self) -> bool {
        self.config.is_some() && locked(&self.state).enabled
    }

    /// 这条只推一次的提醒推过没有(重启以前推的也算)。
    pub fn noticed(&self, key: &str) -> bool {
        locked(&self.state).notices.contains_key(key)
    }

    /// 记下这几条提醒推过了。
    pub fn note(&self, items: &[(String, i64)], now: f64) {
        {
            let mut state = locked(&self.state);
            state.notices.extend(items.iter().cloned());
            state.persist_dirty = true;
        }
        self.persist_sent(now);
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
        let targets = self.config.as_ref().map(|c| c.chats.as_slice()).unwrap_or_default();
        let chats = targets.len();
        let last_day = targets.iter().filter_map(|target| state.notices.get(&digest_key(target)).copied()).max();
        json!({
            "configured": self.config.is_some(),
            "enabled": self.config.is_some() && state.enabled,
            "scope": state.scope.as_str(),
            "chats": chats,
            "sent": state.sent,
            "lastSentAt": state.last_sent_at,
            "lastError": state.last_error,
            "lastTestAt": state.last_test_at,
            // 每天早上的小结: 开着没有、几点发、群里写不写观察地址; groups 是有几个会话是群或频道, lastDay 是最近发到哪一天
            "digest": {
                "enabled": self.config.is_some() && state.digest.enabled,
                "time": clock_text(state.digest.minute),
                "groupWatch": state.digest.group_watch,
                "groups": targets.iter().filter(|target| !target.is_private()).count(),
                "lastDay": last_day.map(|day| format!("{:04}-{:02}-{:02}", day / 10_000, day / 100 % 100, day % 100)),
            },
        })
    }

    /// 平局提醒看哪些市场(小结里数平局也按它)。
    pub fn tie_scope(&self) -> TieScope {
        locked(&self.state).scope
    }

    /// 每天早上那条小结的设置(没配置 Telegram 时当作关着)。
    pub fn digest_prefs(&self) -> DigestPrefs {
        let prefs = locked(&self.state).digest;
        DigestPrefs { enabled: prefs.enabled && self.config.is_some(), ..prefs }
    }

    /// 改小结的设置, 存进设置文件(和平局提醒的开关、范围在一个文件里)。存不进去就不改。
    pub fn update_digest(&self, patch: DigestPatch) -> Out<Value> {
        let Some(config) = &self.config else {
            return Err(Fail::bad(NOT_CONFIGURED));
        };
        {
            let mut state = locked(&self.state);
            let next = patch.apply(state.digest);
            if let Some(path) = config.settings_path.as_deref() {
                if next != state.digest || !path.exists() {
                    save_prefs(path, state.enabled, state.scope, next)?;
                }
            }
            state.digest = next;
        }
        Ok(self.status())
    }

    /// 配置的每个会话是不是私聊(群和频道里, 别人也看得到)。
    pub fn private_chats(&self) -> Vec<bool> {
        self.config.as_ref().map(|config| config.chats.iter().map(ChatTarget::is_private).collect()).unwrap_or_default()
    }

    /// 这个会话(第几个)以前收到过小结没有。
    pub fn digest_known(&self, chat: usize) -> bool {
        let target = self.config.as_ref().and_then(|config| config.chats.get(chat));
        target.is_some_and(|target| self.noticed(&digest_key(target)))
    }

    /// 还没收到过 `day`(20261223 这样的日期)那天小结的会话(第几个)。
    pub fn digest_left(&self, day: i64) -> Vec<usize> {
        let Some(config) = &self.config else {
            return Vec::new();
        };
        let state = locked(&self.state);
        let done = |target: &ChatTarget| state.notices.get(&digest_key(target)).is_some_and(|last| *last >= day);
        config.chats.iter().enumerate().filter(|(_, target)| !done(target)).map(|(index, _)| index).collect()
    }

    /// 记下这几个会话的小结发到 `day` 了(重启也不再发这一天的)。
    pub fn digest_done(&self, chats: &[usize], day: i64, now: f64) {
        let Some(config) = &self.config else {
            return;
        };
        let items: Vec<(String, i64)> = chats.iter().filter_map(|index| config.chats.get(*index)).map(|target| (digest_key(target), day)).collect();
        if !items.is_empty() {
            self.note(&items, now);
        }
    }

    /// 运行时开关或切换监控范围(页面设置里操作), 并持久化到设置文件(重新部署/重启后保持生效)。
    /// 切范围后重新建立基线, 避免历史旧平局立刻刷屏。
    pub fn update(&self, enabled: Option<bool>, scope: Option<TieScope>) -> Out<Value> {
        let Some(config) = &self.config else {
            return Err(Fail::bad(NOT_CONFIGURED));
        };
        {
            let mut state = locked(&self.state);
            let next_enabled = enabled.unwrap_or(state.enabled);
            let next_scope = scope.unwrap_or(state.scope);
            let changed = next_enabled != state.enabled || next_scope != state.scope;
            if let Some(path) = config.settings_path.as_deref() {
                if changed || !path.exists() {
                    save_prefs(path, next_enabled, next_scope, state.digest)?;
                }
            }
            if next_enabled != state.enabled {
                state.epoch = state.epoch.wrapping_add(1);
                if next_enabled && !state.enabled {
                    state.primed = false;
                    state.probed.clear();
                    state.probe_blocked_until = 0.0;
                }
                state.enabled = next_enabled;
            }
            if next_scope != state.scope {
                state.epoch = state.epoch.wrapping_add(1);
                state.scope = next_scope;
                state.primed = false;
                state.probed.clear();
                state.probe_blocked_until = 0.0;
            }
        }
        self.signal.wake();
        Ok(self.status())
    }

    /// 发送一条测试消息, 验证 Bot Token 和 Chat ID 配置可用。
    pub fn send_test(&self, now: f64) -> Out<Value> {
        let Some(config) = &self.config else {
            return Err(Fail::bad(NOT_CONFIGURED));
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

    fn scope_allows(scope: TieScope, has_crypto: bool, series: &str) -> bool {
        match scope {
            TieScope::Crypto if has_crypto => super::app::market_asset(series).1 == "crypto",
            _ => true,
        }
    }

    /// 结合本地兜底周期与刚收盘轮次的快探测计划, 计算后台线程下一次唤醒等待时间(秒)。
    pub fn next_wait(&self, sources: &[TieSource]) -> f64 {
        let Some(first) = sources.first() else {
            return 15.0;
        };
        let now = first.engine.now();
        let mut wait = poll_wait(now);
        if self.config.is_none() || self.api.is_none() {
            return wait;
        }
        let state = locked(&self.state);
        if !state.enabled || !state.primed || now < state.probe_blocked_until {
            return wait;
        }
        let scope = state.scope;
        let started_at = state.started_at;
        let has_crypto = sources.iter().any(|src| super::app::market_asset(&src.engine.series).1 == "crypto");
        let mut due_soon = |target: f64| {
            let gap = target - now;
            wait = if gap <= 0.0 { wait.min(0.05) } else { wait.min((gap + 0.02).max(0.05)) };
        };
        for src in sources {
            let series = &src.engine.series;
            if !Self::scope_allows(scope, has_crypto, series) {
                continue;
            }
            let interval = if src.engine.interval > 0 { src.engine.interval } else { 300 };
            let cur_start = src.engine.round_start(now);
            let next_first = (cur_start + interval) as f64 + FAST_FIRST_DELAY;
            if next_first > now {
                due_soon(next_first);
            }
            let mut start = cur_start;
            for _ in 0..8 {
                let end_f = (start + interval) as f64;
                if end_f <= started_at {
                    break;
                }
                if end_f <= now {
                    if now - end_f > FAST_PROBE_WINDOW {
                        break;
                    }
                    match state.probed.get(&(series.clone(), start)) {
                        None => due_soon(end_f + FAST_FIRST_DELAY),
                        Some(ProbeMark::Retry(at, _)) => due_soon(*at),
                        Some(ProbeMark::Done) => {}
                    }
                }
                start -= interval;
            }
        }
        wait.clamp(0.05, 15.0)
    }

    /// 直接探测刚收盘但尚未入库的轮次 `/categories/{slug}`, 发现平局立刻写入 `early_ties`, 不等 `/orders/matches` 同步。
    fn probe_closed(&self, sources: &[TieSource], now: f64, in_db: &HashSet<(String, i64)>, run_epoch: u64) {
        let (Some(api), Some(config)) = (&self.api, &self.config) else {
            return;
        };
        let has_crypto = sources.iter().any(|src| super::app::market_asset(&src.engine.series).1 == "crypto");
        let targets: Vec<(String, i64, i64)> = {
            let mut state = locked(&self.state);
            if state.epoch != run_epoch || !state.enabled || !state.primed || now < state.probe_blocked_until {
                return;
            }
            let scope = state.scope;
            let started_at = state.started_at;
            let mut due = Vec::new();
            let mut seen_keys: HashSet<(String, i64)> = HashSet::new();
            for src in sources {
                let series = &src.engine.series;
                if !Self::scope_allows(scope, has_crypto, series) {
                    continue;
                }
                let interval = if src.engine.interval > 0 { src.engine.interval } else { 300 };
                let mut start = src.engine.round_start(now);
                for _ in 0..8 {
                    let end = start + interval;
                    let end_f = end as f64;
                    if end_f <= started_at {
                        break;
                    }
                    if end_f <= now {
                        let key = (series.clone(), start);
                        if now - end_f > FAST_PROBE_WINDOW {
                            state.probed.insert(key, ProbeMark::Done);
                            break;
                        }
                        if in_db.contains(&key)
                            || state.early_ties.contains_key(&key)
                            || (0..config.chats.len()).all(|chat_idx| state.delivered.contains_key(&(series.clone(), start, chat_idx)))
                        {
                            state.probed.insert(key, ProbeMark::Done);
                        } else if seen_keys.insert(key.clone()) {
                            let should_run = match state.probed.get(&key).copied() {
                                None => now >= end_f + FAST_FIRST_DELAY,
                                Some(ProbeMark::Retry(at, _)) => now >= at,
                                Some(ProbeMark::Done) => false,
                            };
                            if should_run {
                                due.push((series.clone(), start, end));
                            }
                        }
                    }
                    start -= interval;
                }
            }
            due
        };
        if targets.is_empty() {
            return;
        }
        let next = AtomicUsize::new(0);
        let workers = FAST_PROBE_WORKERS.min(targets.len());
        let results: Vec<(String, i64, i64, ProbeOutcome)> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                handles.push(scope.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some((series, start, end)) = targets.get(idx) else {
                            break;
                        };
                        let outcome = guarded(|| probe_category(api.as_ref(), series, *start))
                            .unwrap_or_else(|detail| ProbeOutcome::Transient(format!("快探测异常: {detail}")));
                        out.push((series.clone(), *start, *end, outcome));
                    }
                    out
                }));
            }
            let mut merged = Vec::with_capacity(targets.len());
            for handle in handles {
                if let Ok(mut part) = handle.join() {
                    merged.append(&mut part);
                }
            }
            merged
        });

        // 网络请求与失败退避可能持续数秒甚至数十秒, 重试计划基于请求完成后的时钟计算, 避免退避失效导致 50ms 空转
        let finished = sources.first().map_or(now, |src| src.engine.now()).max(now);
        let mut first_err: Option<String> = None;
        let mut hit_auth: Option<String> = None;
        {
            let mut state = locked(&self.state);
            if state.epoch != run_epoch || !state.enabled || !state.primed {
                return;
            }
            for (series, start, end, outcome) in results {
                let key = (series, start);
                let end_f = end as f64;
                let age = (finished - end_f).max(0.0);
                match outcome {
                    ProbeOutcome::Tie(sp, ep) => {
                        state.probed.insert(key.clone(), ProbeMark::Done);
                        if !in_db.contains(&key) {
                            state.early_ties.insert(key, (sp, ep, end));
                        }
                    }
                    ProbeOutcome::SettledOther | ProbeOutcome::Missing => {
                        state.probed.insert(key, ProbeMark::Done);
                    }
                    ProbeOutcome::Retry => {
                        let tries = probe_tries(state.probed.get(&key)) + 1;
                        if age >= FAST_PROBE_WINDOW || tries >= FAST_MAX_PROBES {
                            state.probed.insert(key, ProbeMark::Done);
                        } else {
                            let step = if age < 30.0 { FAST_RETRY_EARLY } else { FAST_RETRY_LATE };
                            let step = step.max(FAST_RETRY_EARLY * f64::from(1u32 << (tries / 2).min(4)));
                            state.probed.insert(key, ProbeMark::Retry(finished + step, tries));
                        }
                    }
                    ProbeOutcome::Transient(msg) => {
                        if first_err.is_none() {
                            first_err = Some(msg);
                        }
                        let tries = probe_tries(state.probed.get(&key)) + 1;
                        if age >= FAST_PROBE_WINDOW || tries >= FAST_MAX_PROBES {
                            state.probed.insert(key, ProbeMark::Done);
                        } else {
                            state.probed.insert(key, ProbeMark::Retry(finished + FAST_ERR_RETRY, tries));
                        }
                    }
                    ProbeOutcome::AuthError(msg) => {
                        if hit_auth.is_none() {
                            hit_auth = Some(msg);
                        }
                        let tries = probe_tries(state.probed.get(&key));
                        state.probed.insert(key, ProbeMark::Retry(finished + FAST_AUTH_COOL, tries));
                    }
                }
            }
            if hit_auth.is_some() {
                state.probe_blocked_until = finished + FAST_AUTH_COOL;
            }
        }
        if let Some(msg) = hit_auth {
            (self.log)(&format!("[注意] Telegram 快探测结算结果鉴权失败(60 秒后重试): {msg}"));
        } else if let Some(msg) = first_err {
            (self.log)(&format!("[注意] Telegram 快探测结算结果出错(稍后重试): {msg}"));
        }
    }

    /// 启动后台监控线程(刚收盘时轻量快探测 `/categories/{slug}`, 同时结合本地缓存兜底与去重)。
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
            // 连着出错几次了: 读缓存出错时这一轮没走到快探测, next_wait 会一直给 0.05 秒, 以前就变成每秒二十次重试、
            // 每次一行日志。出错以后至少等 5、10、20、40 秒(最多 60 秒), 日志只记前几次和之后每 20 次一次
            let mut failures = 0u32;
            while !me.signal.stopped() {
                let mut wait = me.next_wait(&sources);
                if failures > 0 {
                    wait = wait.max((5.0 * f64::from(1u32 << (failures - 1).min(4))).min(60.0));
                }
                if me.signal.wait(wait) {
                    break;
                }
                me.signal.clear();
                let problem = match guarded(|| me.check_now(&sources)) {
                    Ok(Ok(_)) => None,
                    Ok(Err(err)) => Some(format!("[注意] Telegram 平局提醒检查失败: {err}")),
                    Err(detail) => Some(format!("[注意] Telegram 平局提醒线程异常恢复: {detail}")),
                };
                match problem {
                    None => failures = 0,
                    Some(line) => {
                        failures = failures.saturating_add(1);
                        if failures <= 3 || failures.is_multiple_of(20) {
                            (me.log)(&format!("{line}(连着第 {failures} 次)"));
                        }
                    }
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
        {
            let state = locked(&self.state);
            if state.primed && !state.enabled {
                return Ok(0);
            }
        }
        let mut snap = collect_ties(sources, TIE_DAYS)?;
        let now_i64 = snap.now as i64;
        let fresh_floor = now_i64 - TIE_FRESH;
        let in_db: HashSet<(String, i64)> = snap
            .markets
            .iter()
            .flat_map(|m| m.ties.iter().map(move |t| (m.series.clone(), t.start)))
            .collect();

        let (ready, should_probe, run_epoch) = {
            let mut state = locked(&self.state);
            // 定期清理 48 小时以前的去重/快探测记录与已过期/已入库的早鸟平局
            state.delivered.retain(|_, end_ts| *end_ts >= now_i64 - SEEN_KEEP);
            state.send_backoff.retain(|_, (_, _, end_ts)| *end_ts >= now_i64 - SEEN_KEEP);
            state.probed.retain(|(_, start), _| *start >= now_i64 - SEEN_KEEP);
            state.early_ties.retain(|key, (_, _, end_ts)| *end_ts >= fresh_floor && !in_db.contains(key));
            let was_primed = state.primed;
            let mut ready = was_primed;
            if !state.primed {
                // 上次运行存下的已推送记录(监控范围没变时): 这些会话接着上次的记录走, 重启前后刚出、还没推的平局照常推;
                // 没有记录的会话(第一次启动、新加的会话、换了监控范围)照旧把现有的平局都当作推过了, 不刷历史
                let restored = state.restored.take().filter(|saved| saved.scope == state.scope);
                let mut resumed = vec![false; config.chats.len()];
                if let Some(saved) = restored {
                    for (chat_idx, target) in config.chats.iter().enumerate() {
                        if let Some(rows) = saved.chats.get(&chat_fingerprint(target)) {
                            resumed[chat_idx] = true;
                            for (series, start, end) in rows {
                                if *end >= now_i64 - SEEN_KEEP {
                                    state.delivered.insert((series.clone(), *start, chat_idx), *end);
                                }
                            }
                        }
                    }
                }
                for market in &snap.markets {
                    let interval = if market.interval > 0 { market.interval } else { 300 };
                    for tie in &market.ties {
                        let end = tie.start + interval;
                        for chat_idx in (0..config.chats.len()).filter(|idx| !resumed[*idx]) {
                            state.delivered.insert((market.series.clone(), tie.start, chat_idx), end);
                        }
                    }
                }
                let early: Vec<((String, i64), i64)> = state.early_ties.iter().map(|(key, (_, _, end))| (key.clone(), *end)).collect();
                for ((series, start), end) in early {
                    for chat_idx in (0..config.chats.len()).filter(|idx| !resumed[*idx]) {
                        state.delivered.insert((series.clone(), start, chat_idx), end);
                    }
                }
                if !resumed.iter().any(|on| *on) {
                    state.early_ties.clear();
                }
                state.primed = true;
                state.started_at = snap.now;
                state.persist_dirty = true;
                ready = resumed.iter().any(|on| *on);
            }
            (ready, ready && state.enabled, state.epoch)
        };

        // 刚建了基线的话先存一下(之后暂停推送也不会漏存)
        self.persist_sent(snap.now);
        if !ready {
            return Ok(0);
        }

        if should_probe {
            self.probe_closed(sources, snap.now, &in_db, run_epoch);
        }
        let (early_snapshot, scope, mut delivered_snapshot, backoff) = {
            let state = locked(&self.state);
            if state.epoch != run_epoch || !state.primed || !state.enabled {
                return Ok(0);
            }
            (state.early_ties.clone(), state.scope, state.delivered.clone(), state.send_backoff.clone())
        };
        // 上次没发出去、还没到再试时候的, 这一轮先当作发过了(不进这次的消息)
        for (key, (_, not_before, end_ts)) in &backoff {
            if *not_before > snap.now {
                delivered_snapshot.insert(key.clone(), *end_ts);
            }
        }
        // 重试过的消息只发一次(不在一轮里连发三遍): 上次可能其实发到了, 只是回答超时
        let attempts_for = |chat_idx: usize, keys: &[(String, i64, i64)]| -> usize {
            if keys.iter().any(|(series, start, _)| backoff.contains_key(&(series.clone(), *start, chat_idx))) {
                1
            } else {
                TG_ATTEMPTS
            }
        };

        // 把还没写进 SQLite 的早鸟平局并入当前视图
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

        type DispatchOutcome = (usize, Vec<(String, i64, i64)>, bool, SendOutcome);
        let outcomes: Vec<DispatchOutcome> =
            if alerts.len() > 1 && self.poster.as_ref().is_some_and(|p| p.supports_concurrent()) {
                std::thread::scope(|thread_scope| {
                    let handles: Vec<_> = alerts
                        .into_iter()
                        .map(|(chat_idx, alert)| {
                            let target = &config.chats[chat_idx];
                            let attempts = attempts_for(chat_idx, &alert.keys);
                            thread_scope.spawn(move || {
                                let outcome = guarded(|| self.deliver(config, target, &alert.text, &alert.buttons, attempts))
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
                        let outcome = self.deliver(config, target, &alert.text, &alert.buttons, attempts_for(chat_idx, &alert.keys));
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
                        state.send_backoff.remove(&(series.clone(), start, chat_idx));
                        state.delivered.insert((series, start, chat_idx), end);
                    }
                    state.persist_dirty = true;
                    state.sent += 1;
                    state.last_sent_at = Some(snap.now);
                }
                SendOutcome::Permanent(err) => {
                    (self.log)(&format!("[注意] Telegram 平局提醒发送失败(不再重试该轮): {err}"));
                    let mut state = locked(&self.state);
                    for (series, start, end) in keys {
                        state.send_backoff.remove(&(series.clone(), start, chat_idx));
                        state.delivered.insert((series, start, chat_idx), end);
                    }
                    state.persist_dirty = true;
                    if batch_error.is_none() {
                        batch_error = Some(err);
                    }
                }
                SendOutcome::Transient(err) => {
                    let mut state = locked(&self.state);
                    let mut gave_up = false;
                    for (series, start, end) in keys {
                        let key = (series, start, chat_idx);
                        let tries = state.send_backoff.get(&key).map_or(0, |entry| entry.0) + 1;
                        if tries >= TG_MAX_CYCLES {
                            gave_up = true;
                            state.send_backoff.remove(&key);
                            state.delivered.insert(key, end);
                            state.persist_dirty = true;
                        } else {
                            let wait = (30.0 * f64::from(1u32 << (tries - 1))).min(600.0);
                            state.send_backoff.insert(key, (tries, snap.now + wait, end));
                        }
                    }
                    drop(state);
                    if gave_up {
                        (self.log)(&format!("[注意] Telegram 平局提醒试了 {TG_MAX_CYCLES} 轮都没发出去, 不再重试: {err}"));
                    } else {
                        (self.log)(&format!("[注意] Telegram 平局提醒暂时发送失败(过一会儿再试): {err}"));
                    }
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
        self.persist_sent(snap.now);
        Ok(sent_now)
    }

    /// 看板对外访问地址(用于构造消息里的可点击链接)。
    pub fn board_url(&self) -> Option<&str> {
        self.config.as_ref().and_then(|cfg| cfg.board_url.as_deref())
    }

    /// 复用同一套 Bot Token、多会话列表、并发投递、429 退避与脱敏逻辑发送自定义 HTML 告警(停更、换协议的提醒用, 见 health.rs)。
    pub fn send_custom(&self, kind: &str, text: &str, buttons: &[Vec<(String, String)>], now: f64) -> Out<usize> {
        let Some(config) = &self.config else {
            return Err(Fail::bad("Telegram 机器人未配置(请设置 PREDICT_TG_BOT_TOKEN 和 PREDICT_TG_CHAT_ID)"));
        };
        let items: Vec<(usize, &str)> = (0..config.chats.len()).map(|index| (index, text)).collect();
        let outcomes = self.send_each(kind, &items, buttons, TG_ATTEMPTS, now);
        let ok_count = outcomes.iter().filter(|(_, outcome)| matches!(outcome, SendOutcome::Ok)).count();
        if ok_count > 0 {
            return Ok(ok_count);
        }
        Err(Fail::internal(outcomes.into_iter().find_map(|(_, outcome)| outcome.error()).unwrap_or_else(|| "发送失败".into())))
    }

    /// 往指定的几个会话(第几个, 正文)各发一条, 每个会话的正文可以不一样。返回每个会话发得怎么样;
    /// 发出去几条、最近一次的错误记进状态, 结果写进运行窗口。
    pub fn send_each(
        &self,
        kind: &str,
        items: &[(usize, &str)],
        buttons: &[Vec<(String, String)>],
        attempts: usize,
        now: f64,
    ) -> Vec<(usize, SendOutcome)> {
        let Some(config) = &self.config else {
            return Vec::new();
        };
        let safe_buttons: Vec<Vec<(String, String)>> = buttons
            .iter()
            .map(|row| row.iter().filter(|(_, url)| is_tg_button_url(url)).cloned().collect())
            .filter(|row: &Vec<(String, String)>| !row.is_empty())
            .collect();
        let send = |index: usize, text: &str| match config.chats.get(index) {
            Some(target) => guarded(|| self.deliver(config, target, text, &safe_buttons, attempts))
                .unwrap_or_else(|detail| SendOutcome::Transient(format!("发送异常: {detail}"))),
            None => SendOutcome::Permanent("没有这个会话".into()),
        };
        let outcomes: Vec<(usize, SendOutcome)> = if items.len() > 1 && self.poster.as_ref().is_some_and(|p| p.supports_concurrent()) {
            std::thread::scope(|scope| {
                let send = &send;
                let handles: Vec<_> = items.iter().map(|&(index, text)| (index, scope.spawn(move || send(index, text)))).collect();
                handles
                    .into_iter()
                    .map(|(index, handle)| (index, handle.join().unwrap_or_else(|_| SendOutcome::Transient("发送线程异常".into()))))
                    .collect()
            })
        } else {
            items.iter().map(|&(index, text)| (index, send(index, text))).collect()
        };
        let ok_count = outcomes.iter().filter(|(_, outcome)| matches!(outcome, SendOutcome::Ok)).count();
        let first_err = outcomes.iter().find_map(|(_, outcome)| outcome.error());
        if ok_count > 0 {
            (self.log)(&format!("[Telegram] 已推送{kind}({ok_count}/{} 个会话)", items.len()));
        } else {
            (self.log)(&format!("[注意] Telegram {kind}发送失败: {}", first_err.as_deref().unwrap_or("发送失败")));
        }
        let mut state = locked(&self.state);
        if ok_count > 0 {
            state.sent += ok_count as u64;
            state.last_sent_at = Some(now);
        }
        state.last_error = first_err;
        outcomes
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
                    // Telegram 自己明确拒绝的(参数不对、Token 无效、被拉黑、会话不存在、消息太长)不再重试;
                    // 别的 4xx 多半是中转服务临时出问题(408 超时、重启时的 404 页面等), 按暂时失败处理(有次数上限)
                    if matches!(reply.status, 400 | 401 | 403 | 413) || (reply.status == 404 && parsed.is_some()) {
                        return SendOutcome::Permanent(format!("Telegram 拒绝({}): {desc}", reply.status));
                    }
                    if (400..500).contains(&reply.status) {
                        last_err = format!("Telegram 中转暂时出错({}): {desc}", reply.status);
                        return SendOutcome::Transient(last_err);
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
