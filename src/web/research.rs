//! 钱包研究后台模块:
//! - 阶段 2: 我的亏损对手反查 / 疑似毒流与盘口异动检测 (`/api/researchconfig`, `/api/predators`)
//! - 阶段 3: 聪明钱 4 类分榜 (`/api/smartmoney`) + 报警后收益追踪 (`/api/postalert`)
//! - 阶段 4: 批量钱包集群发现与链上资金关联 (`/api/clusters`)

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::RwLock;

use indexmap::IndexMap;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::book::{scale_of, Book, Outcome, QTY_SCALE};
use crate::clock::{shift_date, Zone};
use crate::rounds::{f, l, p, record_buy, record_volume};
use crate::store::{Snapshot, Store};

use super::app::{market_label, App, Market};
use super::versus::{legacy_matches, record_basis, Want};
use super::watch::write_json;
use super::{is_address, Fail, Log, Out};

/// 最多保存多少个"我的地址"用于亏损对手反查
/// 钱包研究的接口一次最多去网上查几个昵称(其余的用缓存里有的, 下次再补; 见 [`App::names_limited`](super::app::App::names_limited))
pub const RESEARCH_NAME_FETCH: usize = 60;
pub const MAX_MY_ADDRESSES: usize = 20;
/// 最多持久化多少条线索复核记录（超出时优先保留观察中与最近更新的记录）
pub const MAX_REVIEW_ENTRIES: usize = 2000;
const MAX_REVIEW_REASON_CHARS: usize = 300;
const MAX_REVIEW_HISTORY: usize = 20;
/// 盘口 Markout 与深度骤降单次最多读取多少轮录制订单簿(避免慢磁盘阻塞接口)
const MAX_BOOK_ROUNDS: usize = 60;
/// 深度骤降阈值: 单侧前 5 档总量在 <=3 秒内骤降 >= 40% 且至少减少 500 份
const DEPTH_DROP_RATIO: f64 = 0.40;
const DEPTH_DROP_MIN_SHARES: f64 = 500.0;

/// 严格 Point-in-Time 截断基准:
/// 返回 `(as_of_sec, as_of_ms)` = `min(now_s, zone 里 end 次日 00:00:00)`。
/// 保证历史回看 `end` 日时，所有晚于该日终的链上资金流水、建号时间、异常报警均不参与评分与展示。
pub fn as_of_cutoff(zone: &Zone, end: Date, now_s: i64) -> (i64, i64) {
    let next_day_sec = shift_date(end, 1)
        .map(|d| zone.instant(d.at(0, 0, 0, 0)).div_euclid(1_000_000))
        .unwrap_or(now_s);
    let as_of_sec = next_day_sec.min(now_s);
    (as_of_sec, as_of_sec.saturating_mul(1000))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewHistoryItem {
    pub status: String,
    #[serde(default)]
    pub reason: String,
    pub at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewEntry {
    pub id: String,
    #[serde(default = "default_review_kind")]
    pub kind: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    /// `"pending"` | `"watching"` | `"dismissed"`
    pub status: String,
    #[serde(default)]
    pub reason: String,
    pub updated_at: i64,
    #[serde(default)]
    pub snapshot_behavior_score: u32,
    #[serde(default)]
    pub snapshot_evidence_codes: Vec<String>,
    #[serde(default)]
    pub history: Vec<ReviewHistoryItem>,
}

fn default_review_kind() -> String {
    "wallet".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchConfig {
    #[serde(default)]
    pub my_addresses: Vec<String>,
    #[serde(default)]
    pub default_series: Option<String>,
    #[serde(default = "default_days")]
    pub default_days: u32,
    #[serde(default)]
    pub reviews: BTreeMap<String, ReviewEntry>,
}

fn default_days() -> u32 {
    14
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self { my_addresses: Vec::new(), default_series: None, default_days: 14, reviews: BTreeMap::new() }
    }
}

pub struct ResearchStore {
    path: Option<PathBuf>,
    config: RwLock<ResearchConfig>,
    log: Log,
    /// 警报后追踪: 已经走完全部观察期的报警, 各个观察期的 (轮数, 赢的轮数, 盈亏, 投入) 算一次就记住
    /// (报警编号 -> (触发时间, 小写地址, 四个观察期)); 报警表最多 2000 条, 这里跟着清
    post_alert_done: std::sync::Mutex<HashMap<i64, DoneAlert>>,
}

/// 一条报警在一个观察期里: (轮数, 赢的轮数, 净盈亏, 投入)
type HorizonSums = (usize, usize, i64, i64);
/// 走完观察期的一条报警: (触发时间, 小写地址, 四个观察期)
type DoneAlert = (i64, String, [HorizonSums; 4]);

impl ResearchStore {
    pub fn open(path: Option<PathBuf>, log: Log) -> Self {
        let mut cfg = ResearchConfig::default();
        if let Some(ref p) = path {
            if p.exists() {
                match std::fs::read_to_string(p)
                    .ok()
                    .and_then(|s| serde_json::from_str::<ResearchConfig>(&s).ok())
                {
                    Some(loaded) => cfg = sanitize_config(loaded),
                    None => {
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let backup = p.with_extension(format!("json.corrupt.{ts}"));
                        let _ = std::fs::copy(p, &backup);
                        log(&format!(
                            "[注意] 研究配置 {} 读取失败(已尝试备份到 {}), 先使用默认配置",
                            p.display(),
                            backup.display()
                        ));
                    }
                }
            }
        }
        Self { path, config: RwLock::new(cfg), log, post_alert_done: std::sync::Mutex::default() }
    }

    pub fn config(&self) -> ResearchConfig {
        self.config.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn reviews(&self) -> BTreeMap<String, ReviewEntry> {
        self.config.read().unwrap_or_else(|p| p.into_inner()).reviews.clone()
    }

    pub fn config_json(&self) -> Value {
        let cfg = self.config();
        let (mut watching, mut dismissed) = (0usize, 0usize);
        for r in cfg.reviews.values() {
            match r.status.as_str() {
                "watching" => watching += 1,
                "dismissed" => dismissed += 1,
                _ => {}
            }
        }
        json!({
            "myAddresses": cfg.my_addresses,
            "defaultSeries": cfg.default_series,
            "defaultDays": cfg.default_days,
            "reviewCounts": {
                "total": cfg.reviews.len(),
                "watching": watching,
                "dismissed": dismissed,
            },
            "persisted": self.path.is_some(),
        })
    }

    pub fn update_config(&self, body: &Value) -> Out<Value> {
        let Some(obj) = body.as_object() else {
            return Err(Fail::bad("请求体应当是一个 JSON 对象"));
        };
        let mut guard = self.config.write().unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        if let Some(raw_addrs) = obj.get("myAddresses") {
            let Some(arr) = raw_addrs.as_array() else {
                return Err(Fail::bad("myAddresses 应当是钱包地址数组"));
            };
            if arr.len() > MAX_MY_ADDRESSES {
                return Err(Fail::bad(format!("最多保存 {MAX_MY_ADDRESSES} 个我的地址")));
            }
            let mut clean = Vec::new();
            let mut seen = HashSet::new();
            for item in arr {
                let Some(text) = item.as_str() else {
                    return Err(Fail::bad("myAddresses 里的每一项都应当是字符串"));
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !is_address(trimmed) {
                    return Err(Fail::bad(format!("无效的钱包地址: {trimmed}")));
                }
                let lower = trimmed.to_ascii_lowercase();
                if seen.insert(lower) {
                    clean.push(trimmed.to_string());
                }
            }
            next.my_addresses = clean;
        }
        if let Some(series_val) = obj.get("defaultSeries") {
            match series_val {
                Value::Null => next.default_series = None,
                Value::String(s) => {
                    let t = s.trim();
                    next.default_series = (!t.is_empty()).then(|| t.to_string());
                }
                _ => return Err(Fail::bad("defaultSeries 应当是字符串或 null")),
            }
        }
        if let Some(days_val) = obj.get("defaultDays") {
            let Some(d) = days_val.as_u64() else {
                return Err(Fail::bad("defaultDays 应当是 1~30 的整数"));
            };
            if !(1..=30).contains(&d) {
                return Err(Fail::bad("defaultDays 应当在 1 到 30 之间"));
            }
            next.default_days = d as u32;
        }
        let next = sanitize_config(next);
        if let Some(ref path) = self.path {
            let doc = serde_json::to_value(&next).map_err(|e| Fail::internal(e.to_string()))?;
            if let Err(err) = write_json(path, &doc, "research") {
                (self.log)(&format!("[注意] 保存研究配置 {} 失败: {err}", path.display()));
                return Err(Fail::internal(format!("保存研究配置失败: {err}")));
            }
        }
        *guard = next.clone();
        drop(guard);
        Ok(json!({
            "myAddresses": next.my_addresses,
            "defaultSeries": next.default_series,
            "defaultDays": next.default_days,
            "persisted": self.path.is_some(),
        }))
    }

    /// 更新单条疑似操控线索的复核状态(`pending` / `watching` / `dismissed`)并原子落盘到 `research.json`。
    pub fn update_review(&self, body: &Value, now_s: i64) -> Out<Value> {
        let Some(obj) = body.as_object() else {
            return Err(Fail::bad("请求体应当是一个 JSON 对象"));
        };
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !matches!(status, "pending" | "watching" | "dismissed") {
            return Err(Fail::bad("status 应当是 pending、watching 或 dismissed"));
        }
        let raw_kind = match obj.get("kind").and_then(Value::as_str).map(str::trim) {
            None | Some("") => None,
            Some(k @ ("wallet" | "cluster")) => Some(k),
            Some(_) => return Err(Fail::bad("kind 应当是 wallet 或 cluster")),
        };
        let mut addrs: Vec<String> = Vec::new();
        let mut seen_a: HashSet<String> = HashSet::new();
        if let Some(arr) = obj.get("addresses").and_then(Value::as_array) {
            if arr.len() > 50 {
                return Err(Fail::bad("addresses 最多 50 个地址"));
            }
            for v in arr {
                let Some(s) = v.as_str() else {
                    return Err(Fail::bad("addresses 里每一项都应当是字符串"));
                };
                let t = s.trim();
                if !is_address(t) {
                    return Err(Fail::bad(format!("无效的钱包地址: {t}")));
                }
                let low = t.to_ascii_lowercase();
                if seen_a.insert(low) {
                    addrs.push(t.to_string());
                }
            }
        }
        let id = if let Some(raw_id) = obj.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            normalize_review_id(raw_id)?
        } else if !addrs.is_empty() {
            let inferred = raw_kind.unwrap_or(if addrs.len() > 1 { "cluster" } else { "wallet" });
            if inferred == "cluster" && addrs.len() < 2 {
                return Err(Fail::bad("cluster 线索至少需要 2 个不同钱包地址"));
            }
            canonical_review_id(inferred, &addrs)
        } else {
            return Err(Fail::bad("请提供线索 id 或 addresses"));
        };
        let id_kind = if id.starts_with("cluster:") { "cluster" } else { "wallet" };
        let kind = id_kind;
        if addrs.is_empty() {
            if let Some(rest) = id.strip_prefix("wallet:") {
                if is_address(rest) {
                    addrs.push(rest.to_string());
                }
            } else if let Some(rest) = id.strip_prefix("cluster:") {
                for part in rest.split(',') {
                    if is_address(part) {
                        addrs.push(part.to_string());
                    }
                }
            }
        }
        let reason: String = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(MAX_REVIEW_REASON_CHARS)
            .collect();
        let snap_score = obj
            .get("snapshotBehaviorScore")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(100) as u32;
        let mut snap_codes: Vec<String> = Vec::new();
        if let Some(arr) = obj.get("snapshotEvidenceCodes").and_then(Value::as_array) {
            let mut seen_c: HashSet<String> = HashSet::new();
            for v in arr.iter().take(32) {
                if let Some(c) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    // new_cluster_member 为每次扩容动态产生的提醒码，不得持久化为已排除快照码，否则后续再次扩容无法自动重提
                    if c == "new_cluster_member" {
                        continue;
                    }
                    let cs: String = c.chars().take(48).collect();
                    if seen_c.insert(cs.clone()) {
                        snap_codes.push(cs);
                    }
                }
            }
        }

        let mut guard = self.config.write().unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        let mut hist = next
            .reviews
            .get(&id)
            .map(|e| e.history.clone())
            .unwrap_or_default();
        hist.push(ReviewHistoryItem { status: status.to_string(), reason: reason.clone(), at: now_s });
        if hist.len() > MAX_REVIEW_HISTORY {
            let drop_n = hist.len() - MAX_REVIEW_HISTORY;
            hist.drain(0..drop_n);
        }
        let entry = ReviewEntry {
            id: id.clone(),
            kind: kind.to_string(),
            addresses: addrs,
            status: status.to_string(),
            reason,
            updated_at: now_s,
            snapshot_behavior_score: snap_score,
            snapshot_evidence_codes: snap_codes,
            history: hist,
        };
        next.reviews.insert(id.clone(), entry.clone());
        let next = sanitize_config(next);
        if let Some(ref path) = self.path {
            let doc = serde_json::to_value(&next).map_err(|e| Fail::internal(e.to_string()))?;
            if let Err(err) = write_json(path, &doc, "research") {
                (self.log)(&format!("[注意] 保存复核记录 {} 失败: {err}", path.display()));
                return Err(Fail::internal(format!("保存复核记录失败: {err}")));
            }
        }
        *guard = next;
        drop(guard);
        Ok(json!({
            "entry": entry,
            "persisted": self.path.is_some(),
        }))
    }
}

pub fn canonical_review_id(kind: &str, addresses: &[String]) -> String {
    let mut lowers: Vec<String> = addresses
        .iter()
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| is_address(a))
        .collect();
    lowers.sort();
    lowers.dedup();
    if kind == "cluster" || lowers.len() > 1 {
        format!("cluster:{}", lowers.join(","))
    } else {
        format!("wallet:{}", lowers.first().map(String::as_str).unwrap_or(""))
    }
}

fn normalize_review_id(raw: &str) -> Out<String> {
    let t = raw.trim();
    if t.len() > 2600 {
        return Err(Fail::bad("线索 id 过长"));
    }
    if let Some(rest) = t.strip_prefix("wallet:") {
        let a = rest.trim();
        if !is_address(a) {
            return Err(Fail::bad("无效的 wallet 线索 id"));
        }
        return Ok(format!("wallet:{}", a.to_ascii_lowercase()));
    }
    if let Some(rest) = t.strip_prefix("cluster:") {
        let mut parts: Vec<String> = Vec::new();
        for p in rest.split(',') {
            let a = p.trim();
            if !is_address(a) {
                return Err(Fail::bad("无效的 cluster 线索 id"));
            }
            parts.push(a.to_ascii_lowercase());
        }
        parts.sort();
        parts.dedup();
        if parts.len() < 2 || parts.len() > 50 {
            return Err(Fail::bad("cluster 线索 id 至少需要 2 个且不超过 50 个不同地址"));
        }
        return Ok(format!("cluster:{}", parts.join(",")));
    }
    if is_address(t) {
        return Ok(format!("wallet:{}", t.to_ascii_lowercase()));
    }
    Err(Fail::bad("id 应当是 wallet:0x... 或 cluster:0x...,0x..."))
}

fn sanitize_config(mut cfg: ResearchConfig) -> ResearchConfig {
    let mut seen = HashSet::new();
    let mut clean_my = Vec::new();
    for a in cfg.my_addresses {
        let t = a.trim();
        if is_address(t) && seen.insert(t.to_ascii_lowercase()) {
            clean_my.push(t.to_string());
        }
    }
    clean_my.truncate(MAX_MY_ADDRESSES);
    cfg.my_addresses = clean_my;
    cfg.default_days = cfg.default_days.clamp(1, 30);
    // 清理非法复核记录并控制容量上限
    let mut clean_reviews = BTreeMap::new();
    for (k, mut v) in cfg.reviews {
        if !matches!(v.status.as_str(), "pending" | "watching" | "dismissed") {
            continue;
        }
        let Ok(norm_id) = normalize_review_id(&k) else { continue };
        v.id = norm_id.clone();
        v.kind = if norm_id.starts_with("cluster:") {
            "cluster".to_string()
        } else {
            "wallet".to_string()
        };
        let mut seen_va = HashSet::new();
        let mut clean_va = Vec::new();
        for a in v.addresses {
            let t = a.trim();
            if is_address(t) && seen_va.insert(t.to_ascii_lowercase()) {
                clean_va.push(t.to_string());
            }
        }
        if clean_va.is_empty() || (v.kind == "cluster" && clean_va.len() < 2) {
            clean_va.clear();
            if let Some(rest) = norm_id.strip_prefix("wallet:") {
                clean_va.push(rest.to_string());
            } else if let Some(rest) = norm_id.strip_prefix("cluster:") {
                for p in rest.split(',') {
                    if is_address(p) {
                        clean_va.push(p.to_string());
                    }
                }
            }
        }
        v.addresses = clean_va;
        v.snapshot_evidence_codes.retain(|c| c != "new_cluster_member");
        v.reason = v.reason.trim().chars().take(MAX_REVIEW_REASON_CHARS).collect();
        if v.history.len() > MAX_REVIEW_HISTORY {
            let drop_n = v.history.len() - MAX_REVIEW_HISTORY;
            v.history.drain(0..drop_n);
        }
        clean_reviews.insert(norm_id, v);
    }
    if clean_reviews.len() > MAX_REVIEW_ENTRIES {
        let mut keys: Vec<(bool, i64, String)> = clean_reviews
            .iter()
            .map(|(k, v)| (v.status == "watching", v.updated_at, k.clone()))
            .collect();
        keys.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let keep: HashSet<String> = keys.into_iter().take(MAX_REVIEW_ENTRIES).map(|(_, _, k)| k).collect();
        clean_reviews.retain(|k, _| keep.contains(k));
    }
    cfg.reviews = clean_reviews;
    cfg
}

// --------------------------------------------------------------------------- //
// 阶段 2: 我的亏损对手反查 / 疑似毒流与盘口异动检测
// --------------------------------------------------------------------------- //

#[derive(Default)]
struct PeerAgg {
    spelling: String,
    meetings: usize,
    fills: i64,
    gain_from_me: i64, // -edge (micro USDT): 对手从我身上赚走多少
    my_maker_usd: i64, // 我挂单被对方主动吃掉的成交额
    my_taker_usd: i64, // 我吃对方挂单的成交额
    my_buy_usd: i64,
    shares: i64,
    peer_won: usize,
    peer_lost: usize,
    maker_loss_rounds: usize,
    // 吃单时间桶 (基于 pairs 的 p::T_FIRST, 距开盘秒数)
    pre300: usize, // <= -300s
    pre120: usize, // -300..-120s
    pre60: usize,  // -120..-60s
    pre20: usize,  // -60..-20s
    pre0: usize,   // -20..0s
    in_round: usize,
    offsets: Vec<i64>,
    // 价格档位特征 (以我成交的均价近似, 核验是否集中在 46-49¢ 预挂区)
    price_weighted_sum: f64,
    price_shares_sum: f64,
    band46_49_usd: i64,
    band46_49_rounds: usize,
    // 逐轮明细 (用于盘口 Markout 与详情展开)
    rounds: Vec<MeetingSample>,
}

#[derive(Clone)]
struct MeetingSample {
    start: i64,
    gain_from_me: i64,
    my_maker_usd: i64,
    my_taker_usd: i64,
    fills: i64,
    t_first: i64,
    t_last: i64,
    my_price: Option<f64>,
    win: Option<i64>,
}

#[derive(Default)]
struct MarkoutStats {
    samples: usize,
    book_covered_rounds: usize,
    sum_1s: f64,
    cnt_1s: usize,
    sum_3s: f64,
    cnt_3s: usize,
    fav_3s: usize,
    sum_5s: f64,
    cnt_5s: usize,
    fav_5s: usize,
    sum_10s: f64,
    cnt_10s: usize,
    fav_10s: usize,
    depth_drop_events: usize,
    during_drop_events: usize,
    depth_drop_samples: Vec<Value>,
}

#[derive(Clone)]
struct WalletRoundLite {
    side: Option<usize>, // 0 = Up, 1 = Down
    t_first: i64,
}

fn net_exposure_side_lite(values: &[i64]) -> Option<usize> {
    if values.len() <= f::SELL_SHARES_B {
        return None;
    }
    let net_a = values[f::BUY_SHARES_A] - values[f::SELL_SHARES_A];
    let net_b = values[f::BUY_SHARES_B] - values[f::SELL_SHARES_B];
    let total = net_a.abs() + net_b.abs();
    if total <= 0 {
        return None;
    }
    let diff = net_a - net_b;
    if diff.abs() * 5 < total {
        return None;
    }
    Some(if diff > 0 { 0 } else { 1 })
}

pub(crate) fn top_k_depth_shares(book: &Book, is_bid: bool, k: usize) -> f64 {
    let sum_qty: u64 = if is_bid {
        book.bids.iter().rev().take(k).map(|lv| lv.qty).sum()
    } else {
        book.asks.iter().take(k).map(|lv| lv.qty).sum()
    };
    sum_qty as f64 / QTY_SCALE
}

fn mid_price_for(book: &Book, outcome: Outcome, scale: u16) -> Option<f64> {
    let bid = book.best_bid_for(outcome, scale).map(|l| l.tick as f64 / scale as f64);
    let ask = book.best_ask_for(outcome, scale).map(|l| l.tick as f64 / scale as f64);
    match (bid, ask) {
        (Some(b), Some(a)) => Some((b + a) * 0.5),
        (Some(b), None) => Some(b),
        (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// 统计一轮录制快照里的最小时钟偏移 `min(recv_ms - upd_ms)`（仅计 `upd_ms > 0`），用于抵消本机与交易所时钟差。
pub(crate) fn round_min_lag(snaps: &[Snapshot]) -> Option<i64> {
    snaps.iter().filter(|s| s.upd_ms > 0).map(|s| s.recv_ms - s.upd_ms).min()
}

/// 与 `analyze.rs` 一致的盘口新鲜度判定:
/// - `upd_ms == 0`(交易所未提供源时间戳)视为可用；
/// - 盘前帧(`recv_ms < round_start_ms`)安静挂单可能 10s+ 不变动，视为可用；
/// - 盘中帧在扣除本轮 `min_lag` 时钟偏差后，源延迟 <= 10s 视为新鲜。
pub(crate) fn snap_is_fresh(snap: &Snapshot, round_start_ms: i64, min_lag: Option<i64>) -> bool {
    if snap.upd_ms <= 0 || snap.recv_ms < round_start_ms {
        return true;
    }
    match min_lag {
        Some(base) => (snap.recv_ms - snap.upd_ms) - base <= 10_000,
        None => true,
    }
}

/// 在已排序快照列表里找距离 `target_ms` 最近、处于 `[target_ms - max_before_ms, target_ms + max_after_ms]`
/// 且满足新鲜度判定的帧。
fn find_snap_near(
    snaps: &[Snapshot],
    target_ms: i64,
    max_before_ms: i64,
    max_after_ms: i64,
    round_start_ms: i64,
    min_lag: Option<i64>,
) -> Option<&Snapshot> {
    let lo = target_ms - max_before_ms;
    let hi = target_ms + max_after_ms;
    let idx = snaps.partition_point(|s| s.recv_ms < lo);
    let mut best: Option<(&Snapshot, i64)> = None;
    for snap in &snaps[idx..] {
        if snap.recv_ms > hi {
            break;
        }
        if !snap_is_fresh(snap, round_start_ms, min_lag) {
            continue;
        }
        let dist = (snap.recv_ms - target_ms).abs();
        if best.is_none_or(|(_, d)| dist < d) {
            best = Some((snap, dist));
        }
    }
    best.map(|(s, _)| s)
}

pub(crate) struct DepthTriphase {
    /// 严格成交前 `[t0 - 5000ms, t0]` 内发生的 >=40% 且 >=500 份深度骤降: `(before, after, drop_ratio, is_bid, side_name)`
    pub(crate) pre_drop: Option<(f64, f64, f64, bool, &'static str)>,
    /// 成交瞬间 `(t0, t0 + 800ms]` 相对成交前锚点的深度变化百分比(负值表示消耗/减少)
    pub(crate) during_delta_pct: Option<f64>,
    /// 成交瞬间是否发生 >=40% 且 >=500 份深度消耗
    pub(crate) during_drop: bool,
    /// 成交后 `(t0 + 800ms, t0 + 10000ms]` 相对成交瞬间的深度变化百分比
    pub(crate) post_delta_pct: Option<f64>,
}

/// 严谨三段盘口深度分析:
/// 1) 吃单前 `pre`: 严格限定 `recv_ms <= t0_ms` (`[t0-5s, t0]`)，彻底排除吃单自身打掉深度的干扰；
/// 2) 成交同期 `during`: 对比 `<= t0_ms` 最后一帧与 `(t0_ms, t0_ms + 800ms]` 内的消耗变化；
/// 3) 吃单后 `post`: 对比 `(t0_ms + 800ms, t0_ms + 10s]` 内的深度恢复或继续撤离。
pub(crate) fn detect_depth_triphase(
    snaps: &[Snapshot],
    t0_ms: i64,
    round_start_ms: i64,
    min_lag: Option<i64>,
) -> DepthTriphase {
    let start_ms = t0_ms - 5_000;
    let idx = snaps.partition_point(|s| s.recv_ms < start_ms);
    let mut pre_win: Vec<&Snapshot> = Vec::new();
    let mut during_first: Option<&Snapshot> = None;
    let mut post_ref: Option<&Snapshot> = None;
    for snap in &snaps[idx..] {
        if snap.recv_ms > t0_ms + 10_000 {
            break;
        }
        if !snap_is_fresh(snap, round_start_ms, min_lag) {
            continue;
        }
        if snap.recv_ms <= t0_ms {
            pre_win.push(snap);
        } else if snap.recv_ms <= t0_ms + 800 {
            if during_first.is_none() {
                during_first = Some(snap);
            }
        } else {
            // 取最接近 t0 + 5000ms 的成交后参考帧
            let dist = (snap.recv_ms - (t0_ms + 5_000)).abs();
            if post_ref.is_none_or(|p| (p.recv_ms - (t0_ms + 5_000)).abs() > dist) {
                post_ref = Some(snap);
            }
        }
    }

    let mut best_pre: Option<(f64, f64, f64, bool, &'static str)> = None;
    if pre_win.len() >= 2 {
        for i in 0..pre_win.len() {
            let a = pre_win[i];
            for b in &pre_win[i + 1..] {
                if b.recv_ms - a.recv_ms > 3_000 {
                    break;
                }
                for (is_bid, side_name) in [(true, "买盘前5档"), (false, "卖盘前5档")] {
                    let before = top_k_depth_shares(&a.book, is_bid, 5);
                    let after = top_k_depth_shares(&b.book, is_bid, 5);
                    if before >= DEPTH_DROP_MIN_SHARES && before > after {
                        let drop = before - after;
                        let ratio = drop / before;
                        if drop >= DEPTH_DROP_MIN_SHARES
                            && ratio >= DEPTH_DROP_RATIO
                            && best_pre.is_none_or(|(_, _, prev_r, _, _)| ratio > prev_r)
                        {
                            best_pre = Some((before, after, ratio, is_bid, side_name));
                        }
                    }
                }
            }
        }
    }

    let pre_anchor = pre_win.last().copied();
    let track_bid = best_pre.map(|(_, _, _, is_bid, _)| is_bid);
    let mut during_drop = false;
    let mut during_delta_pct: Option<f64> = None;
    if let (Some(a), Some(d)) = (pre_anchor, during_first) {
        let sides: &[(bool, &str)] = match track_bid {
            Some(true) => &[(true, "买盘前5档")],
            Some(false) => &[(false, "卖盘前5档")],
            None => &[(true, "买盘前5档"), (false, "卖盘前5档")],
        };
        let mut worst_pct: Option<f64> = None;
        for &(is_bid, _) in sides {
            let b0 = top_k_depth_shares(&a.book, is_bid, 5);
            let b1 = top_k_depth_shares(&d.book, is_bid, 5);
            if b0 >= 1.0 {
                let pct = ((b1 - b0) / b0 * 1000.0).round() / 10.0;
                if b0 >= DEPTH_DROP_MIN_SHARES && (b0 - b1) >= DEPTH_DROP_MIN_SHARES && (b0 - b1) / b0 >= DEPTH_DROP_RATIO {
                    during_drop = true;
                }
                if worst_pct.is_none_or(|w| pct < w) {
                    worst_pct = Some(pct);
                }
            }
        }
        during_delta_pct = worst_pct;
    }

    let post_anchor = during_first.or(pre_anchor);
    let post_delta_pct = match (post_anchor, post_ref) {
        (Some(a), Some(p)) => {
            let is_bid = track_bid.unwrap_or(false);
            let b0 = top_k_depth_shares(&a.book, is_bid, 5);
            let b1 = top_k_depth_shares(&p.book, is_bid, 5);
            if b0 >= 1.0 {
                Some(((b1 - b0) / b0 * 1000.0).round() / 10.0)
            } else {
                None
            }
        }
        _ => None,
    };

    DepthTriphase { pre_drop: best_pre, during_delta_pct, during_drop, post_delta_pct }
}

fn median_i64(mut vals: Vec<i64>) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_unstable();
    let n = vals.len();
    Some(if n % 2 == 1 {
        vals[n / 2] as f64
    } else {
        (vals[n / 2 - 1] + vals[n / 2]) as f64 / 2.0
    })
}

fn cosine_24(a: &[usize; 24], b: &[usize; 24]) -> f64 {
    let (mut dot, mut na, mut nb) = (0.0, 0.0, 0.0);
    for i in 0..24 {
        let x = a[i] as f64;
        let y = b[i] as f64;
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 0.0 || nb <= 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

/// 阶段 2 核心接口: `GET /api/predators`
/// 从指定"我的地址"的已缓存对手方往来反查: 谁赚走我的钱最多、是否持续吃我挂单、吃单时间/价格档位、
/// 录制盘口 Markout (+1/+3/+5/+10s) 与大额深度骤降紧随事件、以及对手背后的关联集群规模。
pub fn predators(
    app: &App,
    market: &Market,
    address_opt: Option<&str>,
    end: Date,
    days: usize,
    trigger_fetch: bool,
    limit: usize,
) -> Out<Value> {
    let cfg = app.research.config();
    let addr_raw = match address_opt {
        Some(a) if !a.trim().is_empty() => a.trim().to_string(),
        _ => match cfg.my_addresses.first() {
            Some(first) => first.clone(),
            None => {
                return Ok(json!({
                    "configured": false,
                    "myAddresses": cfg.my_addresses,
                    "series": market.series(),
                    "marketLabel": market_label(market.series(), market.engine.interval),
                    "end": end.to_string(),
                    "days": days,
                    "rows": [],
                    "myMakerLevels": [],
                    "coverage": { "totalRounds": 0, "cachedRounds": 0, "missingRounds": 0, "missingDates": [], "canFetch": app.api.is_some(), "fetching": false },
                    "book": { "available": false, "matchedRounds": 0 },
                    "disclaimer": "盘口快照仅记录各价位总挂单量，无法直接识别未成交挂单归属；本功能用于识别高危毒流与疑似盘口异动，不作为操盘定论。",
                }));
            }
        },
    };
    if !is_address(&addr_raw) {
        return Err(Fail::bad("钱包地址格式不正确"));
    }
    let me_key = addr_raw.to_ascii_lowercase();
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }

    // 1. 收集"我的地址"在该区间内全部已结算轮次记录
    let mut my_rounds: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut round_day: HashMap<i64, Date> = HashMap::new();
    let mut my_total_pnl: i64 = 0;
    let mut my_total_vol: i64 = 0;
    let mut my_maker_vol: i64 = 0;
    for &day in &dates {
        if market.engine.day_info(day)?.settled == 0 {
            continue;
        }
        let mut found = market.engine.address_days(day, std::slice::from_ref(&me_key))?;
        if let Some(rows) = found.swap_remove(&me_key) {
            for row in rows {
                if row.len() <= f::BUY_P5 + 1 {
                    continue;
                }
                let start = row[0];
                let vals = row[1..].to_vec();
                my_total_pnl += vals[f::PNL];
                my_total_vol += record_volume(&vals);
                my_maker_vol += vals[f::MAKER_VOLUME];
                my_rounds.insert(start, vals);
                round_day.insert(start, day);
            }
        }
    }

    let all_starts: Vec<i64> = my_rounds.keys().copied().collect();
    let wins = if all_starts.is_empty() {
        BTreeMap::new()
    } else {
        market.engine.cache.settled_wins_for(market.series(), &all_starts)?
    };

    // 2. 读取本地已缓存的 pairs 与 pair_levels (严格校验 basis, 过滤过期旧缓存)
    // 若用户点击"补拉缺失对手方缓存"(trigger_fetch=true), 先检查缺失日期并同步触发最新 2 天拉取，然后重读新鲜缓存!
    let mut pairs_map = if all_starts.is_empty() {
        IndexMap::new()
    } else {
        market.engine.cache.get_pairs(market.series(), &me_key, &all_starts)?
    };
    let mut triggered_days: Vec<String> = Vec::new();
    let mut fetching = false;
    if trigger_fetch && app.api.is_some() && !all_starts.is_empty() {
        let mut pre_missing_days: BTreeMap<Date, usize> = BTreeMap::new();
        for &start in &all_starts {
            let Some(my_rec) = my_rounds.get(&start) else { continue };
            let valid = match pairs_map.get(&start) {
                Some((ok, peer_stats, basis)) if *ok => match basis {
                    Some(b) => *b == record_basis(my_rec),
                    None => legacy_matches(peer_stats, my_rec),
                },
                _ => false,
            };
            if !valid {
                if let Some(&d) = round_day.get(&start) {
                    *pre_missing_days.entry(d).or_insert(0) += 1;
                }
            }
        }
        if !pre_missing_days.is_empty() {
            for &day in pre_missing_days.keys().rev().take(2) {
                if let Ok(reply) = market.versus.day(day, &addr_raw, None, true, Want { levels: true, levels_only: false, peek: false }) {
                    triggered_days.push(day.to_string());
                    if reply["done"].as_bool() == Some(false) {
                        fetching = true;
                    }
                }
            }
            if !triggered_days.is_empty() {
                pairs_map = market.engine.cache.get_pairs(market.series(), &me_key, &all_starts)?;
            }
        }
    }
    let levels_map = if all_starts.is_empty() {
        IndexMap::new()
    } else {
        market.engine.cache.get_levels(market.series(), &me_key, &all_starts)?
    };

    let mut valid_starts: Vec<i64> = Vec::new();
    let mut missing_starts: Vec<i64> = Vec::new();
    let mut missing_days_set: BTreeMap<Date, usize> = BTreeMap::new();
    let mut peers: HashMap<String, PeerAgg> = HashMap::new();
    let mut total_loss_to_predators: i64 = 0;
    let mut total_maker_usd_cached: i64 = 0;
    let mut total_taker_usd_cached: i64 = 0;
    let my_own_set: HashSet<String> = app
        .research
        .config()
        .my_addresses
        .into_iter()
        .map(|a| a.to_ascii_lowercase())
        .collect();

    for &start in &all_starts {
        let Some(my_rec) = my_rounds.get(&start) else { continue };
        let valid = match pairs_map.get(&start) {
            Some((ok, peer_stats, basis)) if *ok => match basis {
                Some(b) => *b == record_basis(my_rec),
                None => legacy_matches(peer_stats, my_rec),
            },
            _ => false,
        };
        if !valid {
            missing_starts.push(start);
            if let Some(&d) = round_day.get(&start) {
                *missing_days_set.entry(d).or_insert(0) += 1;
            }
            continue;
        }
        valid_starts.push(start);
        let (_, peer_stats, _) = &pairs_map[&start];
        let win = wins.get(&start).copied();
        for (peer_addr, vals) in peer_stats {
            let pkey = peer_addr.to_ascii_lowercase();
            if pkey == me_key || my_own_set.contains(&pkey) || vals.len() <= p::T_LAST {
                continue;
            }
            let fills = vals[p::FILLS];
            let my_taker = vals[p::TAKER_USD];
            let my_maker = vals[p::MAKER_USD];
            let my_buy = vals[p::BUY_USD];
            let shares = vals[p::SHARES];
            let edge = vals[p::EDGE];
            let t_first = vals[p::T_FIRST];
            let t_last = vals[p::T_LAST];
            let gain = -edge; // 对手从我身上赚走多少
            let vol = my_taker + my_maker;
            total_maker_usd_cached += my_maker;
            total_taker_usd_cached += my_taker;

            let agg = peers.entry(pkey).or_insert_with(|| PeerAgg { spelling: peer_addr.clone(), ..Default::default() });
            agg.meetings += 1;
            agg.fills += fills;
            agg.gain_from_me += gain;
            agg.my_maker_usd += my_maker;
            agg.my_taker_usd += my_taker;
            agg.my_buy_usd += my_buy;
            agg.shares += shares;
            if gain > 0 {
                agg.peer_won += 1;
                if my_maker > 0 {
                    agg.maker_loss_rounds += 1;
                }
            } else if gain < 0 {
                agg.peer_lost += 1;
            }
            agg.offsets.push(t_first);
            if t_first <= -300 {
                agg.pre300 += 1;
            } else if t_first <= -120 {
                agg.pre120 += 1;
            } else if t_first <= -60 {
                agg.pre60 += 1;
            } else if t_first <= -20 {
                agg.pre20 += 1;
            } else if t_first < 0 {
                agg.pre0 += 1;
            } else {
                agg.in_round += 1;
            }
            let my_price = if shares > 0 && vol > 0 {
                let px = (vol as f64 / shares as f64).clamp(0.0, 1.0);
                agg.price_weighted_sum += px * shares as f64;
                agg.price_shares_sum += shares as f64;
                if (0.455..=0.495).contains(&px) {
                    agg.band46_49_usd += vol;
                    agg.band46_49_rounds += 1;
                }
                Some(px)
            } else {
                None
            };
            agg.rounds.push(MeetingSample {
                start,
                gain_from_me: gain,
                my_maker_usd: my_maker,
                my_taker_usd: my_taker,
                fills,
                t_first,
                t_last,
                my_price,
                win,
            });
        }
    }

    // 3. 汇总我自己的挂单按价位盈亏(特别是 49¢ / 48¢ / 47¢ / 46¢ 档位)
    let mut maker_lvl_map: BTreeMap<Reverse<i64>, (usize, i64, i64, i64)> = BTreeMap::new(); // price_milli -> (rounds, shares, usd, pnl)
    for &start in &valid_starts {
        let Some(my_rec) = my_rounds.get(&start) else { continue };
        let Some((basis, rows)) = levels_map.get(&start) else { continue };
        if *basis != record_basis(my_rec) {
            continue;
        }
        let mut seen_price_round: HashSet<i64> = HashSet::new();
        for row in rows {
            if row.len() <= l::TAKER || row[l::BUY] != 1 || row[l::SHARES] <= 0 {
                continue;
            }
            let maker_sh = (row[l::SHARES] - row[l::TAKER]).max(0);
            if maker_sh <= 0 {
                continue;
            }
            let scale = maker_sh as f64 / row[l::SHARES] as f64;
            let usd = (row[l::USD] as f64 * scale).round() as i64;
            let worth = (row[l::WORTH] as f64 * scale).round() as i64;
            let pnl = worth - usd;
            let entry = maker_lvl_map.entry(Reverse(row[l::PRICE])).or_default();
            if seen_price_round.insert(row[l::PRICE]) {
                entry.0 += 1;
            }
            entry.1 += maker_sh;
            entry.2 += usd;
            entry.3 += pnl;
        }
    }
    let my_maker_levels: Vec<Value> = maker_lvl_map
        .into_iter()
        .map(|(Reverse(price), (rounds, shares, usd, pnl))| {
            let roi = if usd > 0 { Some(pnl as f64 / usd as f64) } else { None };
            json!({
                "price": price,
                "rounds": rounds,
                "shares": shares,
                "usd": usd,
                "pnl": pnl,
                "roi": roi,
                "isBand46_49": (455..=495).contains(&price),
            })
        })
        .collect();

    // 4. 排序: 按从我身上赚走最多(gainFromMe desc)排前 N
    let mut ranked: Vec<(String, PeerAgg)> = peers.into_iter().collect();
    for (_, agg) in &ranked {
        if agg.gain_from_me > 0 {
            total_loss_to_predators += agg.gain_from_me;
        }
    }
    ranked.sort_unstable_by(|a, b| {
        b.1.gain_from_me
            .cmp(&a.1.gain_from_me)
            .then_with(|| b.1.my_maker_usd.cmp(&a.1.my_maker_usd))
            .then_with(|| b.1.meetings.cmp(&a.1.meetings))
            .then_with(|| a.0.cmp(&b.0))
    });
    let total_peers = ranked.len();
    let focus_n = ranked.len().min(25);
    let focus_keys: Vec<String> = ranked.iter().take(focus_n).map(|(k, _)| k.clone()).collect();
    let scan_keys: Vec<String> = ranked.iter().take(ranked.len().min(80)).map(|(k, _)| k.clone()).collect();

    // 5. 读取这批高危对手在同市场同区间的全部轮次表现 -> 计算:
    //    (a) 盈利来源集中度(从我身上赚的占它总盈利的比例)
    //    (b) 同伴集群数量(同场同步/相邻轮换)
    //    (c) 供盘口 Markout 使用的每轮净方向
    let mut peer_total_pnl: HashMap<String, i64> = HashMap::new();
    let mut peer_total_rounds: HashMap<String, usize> = HashMap::new();
    let mut peer_total_buy: HashMap<String, i64> = HashMap::new();
    let mut peer_round_map: HashMap<String, BTreeMap<i64, WalletRoundLite>> = HashMap::new();
    let mut peer_hours: HashMap<String, [usize; 24]> = HashMap::new();

    if !scan_keys.is_empty() {
        for &day in &dates {
            if market.engine.day_info(day)?.settled == 0 {
                continue;
            }
            let found = market.engine.address_days(day, &scan_keys)?;
            for (addr, rows) in found {
                let k = addr.to_ascii_lowercase();
                let rmap = peer_round_map.entry(k.clone()).or_default();
                let hrs = peer_hours.entry(k.clone()).or_insert([0; 24]);
                for row in rows {
                    if row.len() <= f::T_LAST + 1 {
                        continue;
                    }
                    let start = row[0];
                    let vals = &row[1..];
                    *peer_total_pnl.entry(k.clone()).or_insert(0) += vals[f::PNL];
                    *peer_total_rounds.entry(k.clone()).or_insert(0) += 1;
                    *peer_total_buy.entry(k.clone()).or_insert(0) += record_buy(vals);
                    let hr = market.engine.zone.hour_of(start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
                    hrs[hr] += 1;
                    rmap.insert(start, WalletRoundLite { side: net_exposure_side_lite(vals), t_first: vals[f::T_FIRST] });
                }
            }
        }
    }

    // 计算前 focus_n 个高危对手的关联集群数量(与 scan_keys 中其他对手对比)
    let mut assoc_map: HashMap<String, Vec<(String, &'static str, usize)>> = HashMap::new();
    let interval = market.engine.interval.max(1);
    for a in &focus_keys {
        let Some(ma) = peer_round_map.get(a) else { continue };
        if ma.len() < 3 {
            continue;
        }
        let ha = peer_hours.get(a).copied().unwrap_or([0; 24]);
        let mut links: Vec<(String, &'static str, usize)> = Vec::new();
        for b in &scan_keys {
            if a == b {
                continue;
            }
            let Some(mb) = peer_round_map.get(b) else { continue };
            if mb.len() < 3 {
                continue;
            }
            let (mut overlap, mut dir_overlap, mut same_side, mut sync15) = (0usize, 0usize, 0usize, 0usize);
            for (&st, ra) in ma {
                if let Some(rb) = mb.get(&st) {
                    overlap += 1;
                    if let (Some(sa), Some(sb)) = (ra.side, rb.side) {
                        dir_overlap += 1;
                        if sa == sb {
                            same_side += 1;
                        }
                    }
                    if (ra.t_first - rb.t_first).abs() <= 15 {
                        sync15 += 1;
                    }
                }
            }
            if overlap >= 3
                && sync15 * 2 >= overlap
                && (dir_overlap == 0 || same_side * 10 >= dir_overlap * 7)
            {
                links.push((b.clone(), "同向同步", sync15));
                continue;
            }
            // 检测相邻场次轮换(重合极低但紧邻轮交替出场且作息一致, 仅统计双方互斥轮次)
            if overlap <= 1 {
                let mut adj_switches = 0usize;
                for &st in ma.keys() {
                    if mb.contains_key(&st) {
                        continue;
                    }
                    if mb.contains_key(&(st + interval)) && !ma.contains_key(&(st + interval)) {
                        adj_switches += 1;
                    }
                    if mb.contains_key(&(st - interval)) && !ma.contains_key(&(st - interval)) {
                        adj_switches += 1;
                    }
                }
                let hb = peer_hours.get(b).copied().unwrap_or([0; 24]);
                if adj_switches >= 4 && cosine_24(&ha, &hb) >= 0.72 {
                    links.push((b.clone(), "相邻轮换", adj_switches));
                }
            }
        }
        links.sort_unstable_by(|x, y| y.2.cmp(&x.2).then_with(|| x.0.cmp(&y.0)));
        assoc_map.insert(a.clone(), links);
    }

    // 6. 结合录制订单簿(predict_book.sqlite3)计算吃单后 +1/+3/+5/+10s Markout、三段盘口深度变化(吃单前/同期/吃单后)与同轮普通钱包基线对比
    let mut markouts: HashMap<String, MarkoutStats> = HashMap::new();
    let mut book_available = false;
    let mut book_matched_rounds = 0usize;
    let mut baseline_pre_drop_hits = 0usize;
    let mut baseline_samples = 0usize;
    let store_path = market.lab.store_path();
    if !focus_keys.is_empty() && store_path.exists() {
        if let Ok(store) = Store::open_readonly(&store_path) {
            if let (Some(&first_st), Some(&last_st)) = (valid_starts.first(), valid_starts.last()) {
                if let Ok(stored_rounds) = store.rounds(market.series(), first_st, last_st.saturating_add(1)) {
                    book_available = !stored_rounds.is_empty();
                    let stored_by_start: HashMap<i64, _> = stored_rounds.into_iter().map(|r| (r.start, r)).collect();
                    // 收集前 focus_n 个对手在已录制轮次中的相遇样本(最新优先, 最多处理 MAX_BOOK_ROUNDS 轮)
                    let mut round_targets: BTreeMap<i64, Vec<(String, i64, i64)>> = BTreeMap::new(); // start -> [(peer, t_first, my_maker_usd)]
                    for (pkey, agg) in ranked.iter().take(focus_n) {
                        for m in &agg.rounds {
                            if stored_by_start.contains_key(&m.start) {
                                round_targets.entry(m.start).or_default().push((pkey.clone(), m.t_first, m.my_maker_usd));
                            }
                        }
                    }
                    let target_starts: Vec<i64> = round_targets.keys().rev().take(MAX_BOOK_ROUNDS).copied().collect();
                    let loaded_book_rounds: HashMap<i64, crate::rounds::Stats> = market
                        .engine
                        .cache
                        .raw_rounds_exact(market.series(), &target_starts, true)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|rr| {
                            crate::cache::decode_stats(rr.data.as_deref())
                                .ok()
                                .map(|st| (rr.start, st))
                        })
                        .collect();
                    let focus_set: HashSet<&str> = focus_keys.iter().map(String::as_str).collect();
                    for start in target_starts {
                        let Some(entries) = round_targets.get(&start) else { continue };
                        let Some(sr) = stored_by_start.get(&start) else { continue };
                        let Ok(snaps) = store.snapshots(sr.market_id) else { continue };
                        if snaps.is_empty() {
                            continue;
                        }
                        book_matched_rounds += 1;
                        let scale = scale_of(sr.precision);
                        let round_start_ms = start.saturating_mul(1000);
                        let min_lag = round_min_lag(&snaps);
                        // 同轮普通钱包基线: 抽样该轮非重点对手钱包的首笔入场时刻, 计算其在吃单前 5s 碰到同等盘口骤降的自然基线率
                        if let Some(rr_stats) = loaded_book_rounds.get(&start) {
                            for (w_addr, w_vals) in rr_stats.iter().take(24) {
                                let wl = w_addr.to_ascii_lowercase();
                                if wl == me_key || focus_set.contains(wl.as_str()) || w_vals.len() <= f::T_FIRST {
                                    continue;
                                }
                                let wt0 = (start + w_vals[f::T_FIRST]) * 1000;
                                let tri_base = detect_depth_triphase(&snaps, wt0, round_start_ms, min_lag);
                                baseline_samples += 1;
                                if tri_base.pre_drop.is_some() {
                                    baseline_pre_drop_hits += 1;
                                }
                            }
                        }
                        for (pkey, t_first, my_maker_usd) in entries {
                            let t0_ms = (start + *t_first) * 1000;
                            let ms = markouts.entry(pkey.clone()).or_default();
                            ms.book_covered_rounds += 1;
                            // 1) Markout: s0 限定在 [t0-2.0s, t0+0.3s]，与 +1s [t0+0.6s, t0+2.2s] 严格互斥，避免重复命中同一帧产生虚假 0 漂移
                            if let Some(side) = peer_round_map.get(pkey).and_then(|m| m.get(&start)).and_then(|r| r.side) {
                                let outcome = if side == 0 { Outcome::Up } else { Outcome::Down };
                                if let Some(s0) = find_snap_near(&snaps, t0_ms, 2_000, 300, round_start_ms, min_lag) {
                                    if let Some(m0) = mid_price_for(&s0.book, outcome, scale) {
                                        let mut any = false;
                                        for (dt_ms, before_ms, after_ms, sum, cnt, fav_opt) in [
                                            (1_000i64, 400i64, 1_200i64, &mut ms.sum_1s, &mut ms.cnt_1s, None),
                                            (3_000i64, 800i64, 1_500i64, &mut ms.sum_3s, &mut ms.cnt_3s, Some(&mut ms.fav_3s)),
                                            (5_000i64, 1_000i64, 1_500i64, &mut ms.sum_5s, &mut ms.cnt_5s, Some(&mut ms.fav_5s)),
                                            (10_000i64, 1_500i64, 2_000i64, &mut ms.sum_10s, &mut ms.cnt_10s, Some(&mut ms.fav_10s)),
                                        ] {
                                            if let Some(s1) = find_snap_near(&snaps, t0_ms + dt_ms, before_ms, after_ms, round_start_ms, min_lag) {
                                                if s1.recv_ms > s0.recv_ms {
                                                    if let Some(m1) = mid_price_for(&s1.book, outcome, scale) {
                                                        let drift_c = (m1 - m0) * 100.0;
                                                        *sum += drift_c;
                                                        *cnt += 1;
                                                        if let Some(fav) = fav_opt {
                                                            if drift_c > 0.25 {
                                                                *fav += 1;
                                                            }
                                                        }
                                                        any = true;
                                                    }
                                                }
                                            }
                                        }
                                        if any {
                                            ms.samples += 1;
                                        }
                                    }
                                }
                            }
                            // 2) 严谨三段盘口深度变化: 严格分离「吃单前骤降 (<=t0)」「成交同期消耗 (t0, t0+0.8s]」「吃单后变化 (+0.8s..+10s]」
                            if *my_maker_usd > 0 {
                                let tri = detect_depth_triphase(&snaps, t0_ms, round_start_ms, min_lag);
                                if tri.during_drop {
                                    ms.during_drop_events += 1;
                                }
                                if let Some((before_sh, after_sh, ratio, _is_bid, side_name)) = tri.pre_drop {
                                    ms.depth_drop_events += 1;
                                    if ms.depth_drop_samples.len() < 8 {
                                        ms.depth_drop_samples.push(json!({
                                            "start": start,
                                            "offsetSec": *t_first,
                                            "side": side_name,
                                            "beforeShares": (before_sh * 10.0).round() / 10.0,
                                            "afterShares": (after_sh * 10.0).round() / 10.0,
                                            "dropPct": (ratio * 1000.0).round() / 10.0,
                                            "duringDeltaPct": tri.during_delta_pct,
                                            "postDeltaPct": tri.post_delta_pct,
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let baseline_pre_drop_rate = if baseline_samples > 0 {
        Some((baseline_pre_drop_hits as f64 / baseline_samples as f64 * 1000.0).round() / 1000.0)
    } else {
        None
    };

    // 7. 组装返回列表(查昵称、备注、观察列表状态)
    let out_n = ranked.len().min(limit.clamp(1, 200));
    let mut name_addrs: Vec<String> = ranked.iter().take(out_n).map(|(k, _)| k.clone()).collect();
    name_addrs.push(me_key.clone());
    for links in assoc_map.values() {
        for (a, _, _) in links.iter().take(3) {
            name_addrs.push(a.clone());
        }
    }
    let names_map = app.names_limited(&name_addrs, RESEARCH_NAME_FETCH).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app
        .watchlist
        .addresses()
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut rows: Vec<Value> = Vec::with_capacity(out_n);
    for (pkey, mut agg) in ranked.into_iter().take(out_n) {
        let total_usd = agg.my_maker_usd + agg.my_taker_usd;
        let peer_taker_share = if total_usd > 0 { agg.my_maker_usd as f64 / total_usd as f64 } else { 0.0 };
        let pre_count = agg.pre300 + agg.pre120 + agg.pre60 + agg.pre20 + agg.pre0;
        let pre_open_share = if agg.meetings > 0 { pre_count as f64 / agg.meetings as f64 } else { 0.0 };
        let avg_my_price = if agg.price_shares_sum > 0.0 {
            Some(agg.price_weighted_sum / agg.price_shares_sum)
        } else {
            None
        };
        let band46_49_share = if total_usd > 0 { agg.band46_49_usd as f64 / total_usd as f64 } else { 0.0 };
        let med_offset = median_i64(agg.offsets.clone());
        let p_total_pnl = peer_total_pnl.get(&pkey).copied();
        let share_of_peer_pnl = match p_total_pnl {
            Some(tp) if tp > 0 && agg.gain_from_me > 0 => Some((agg.gain_from_me as f64 / tp as f64).min(9.99)),
            _ => None,
        };
        let links = assoc_map.get(&pkey).cloned().unwrap_or_default();
        let assoc_count = links.len();
        let assoc_preview: Vec<Value> = links
            .iter()
            .take(5)
            .map(|(a, kind, cnt)| {
                json!({
                    "address": a,
                    "name": remarks_map.get(a).or_else(|| names_map.get(a)).cloned(),
                    "kind": kind,
                    "count": cnt,
                })
            })
            .collect();

        let mk = markouts.get(&pkey);
        let mk_json = mk.map(|m| {
            let avg = |sum: f64, cnt: usize| if cnt > 0 { Some((sum / cnt as f64 * 100.0).round() / 100.0) } else { None };
            let rate = |fav: usize, cnt: usize| if cnt > 0 { Some(fav as f64 / cnt as f64) } else { None };
            let book_cov = if agg.meetings > 0 {
                (m.book_covered_rounds as f64 / agg.meetings as f64 * 1000.0).round() / 1000.0
            } else {
                0.0
            };
            let pre_drop_rate = if m.book_covered_rounds > 0 {
                Some((m.depth_drop_events as f64 / m.book_covered_rounds as f64 * 1000.0).round() / 1000.0)
            } else {
                None
            };
            let lift_ratio = match (pre_drop_rate, baseline_pre_drop_rate) {
                (Some(pr), Some(br)) if br > 0.001 => Some((pr / br * 100.0).round() / 100.0),
                _ => None,
            };
            json!({
                "samples": m.samples,
                "bookCoveredRounds": m.book_covered_rounds,
                "bookCoverageRate": book_cov,
                "drift1s": avg(m.sum_1s, m.cnt_1s),
                "drift3s": avg(m.sum_3s, m.cnt_3s),
                "drift5s": avg(m.sum_5s, m.cnt_5s),
                "drift10s": avg(m.sum_10s, m.cnt_10s),
                "fav3sRate": rate(m.fav_3s, m.cnt_3s),
                "fav5sRate": rate(m.fav_5s, m.cnt_5s),
                "fav10sRate": rate(m.fav_10s, m.cnt_10s),
                "depthDropEvents": m.depth_drop_events,
                "preDropEvents": m.depth_drop_events,
                "preDropRate": pre_drop_rate,
                "duringDropEvents": m.during_drop_events,
                "baselinePreDropRate": baseline_pre_drop_rate,
                "baselineSamples": baseline_samples,
                "liftRatio": lift_ratio,
                "depthDropSamples": m.depth_drop_samples,
            })
        });

        // 透明、可解释的毒流/疑似针对风险评分(0..100)与原因标签
        let mut score: u32 = 0;
        let mut flags: Vec<&'static str> = Vec::new();
        if agg.gain_from_me >= 100_000_000 && agg.meetings >= 5 {
            score += 20;
        }
        if peer_taker_share >= 0.85 && agg.my_maker_usd >= 200_000_000 {
            score += 22;
            flags.push("持续主动吃我挂单");
        }
        if pre_open_share >= 0.70 && agg.meetings >= 5 {
            score += 14;
            flags.push("开盘前集中吃单");
        }
        if band46_49_share >= 0.60 && agg.band46_49_rounds >= 3 {
            score += 12;
            flags.push("专吃46-49¢档位");
        }
        if let Some(m) = mk {
            if m.cnt_5s >= 3 && (m.sum_5s / m.cnt_5s as f64) >= 1.5 {
                score += 16;
                flags.push("吃单后行情显著同向");
            }
            if m.depth_drop_events >= 2 {
                score += 16;
                flags.push("深度骤降紧随吃单");
            }
        }
        if assoc_count >= 2 {
            score += 10;
            flags.push("存在关联集群号");
        }
        if share_of_peer_pnl.is_some_and(|r| r >= 0.45 && agg.gain_from_me >= 200_000_000) {
            score += 10;
            flags.push("盈利高度来自我");
        }
        let risk_score = score.min(100);

        // 逐轮明细按对手盈利最高排前 30 条
        agg.rounds.sort_unstable_by(|a, b| b.gain_from_me.cmp(&a.gain_from_me).then_with(|| b.start.cmp(&a.start)));
        let recent_meetings: Vec<Value> = agg
            .rounds
            .iter()
            .take(30)
            .map(|m| {
                json!({
                    "start": m.start,
                    "gainFromMe": m.gain_from_me,
                    "myMakerUsd": m.my_maker_usd,
                    "myTakerUsd": m.my_taker_usd,
                    "fills": m.fills,
                    "tFirst": m.t_first,
                    "tLast": m.t_last,
                    "myPrice": m.my_price,
                    "win": m.win,
                })
            })
            .collect();

        rows.push(json!({
            "address": agg.spelling,
            "name": names_map.get(&pkey).cloned(),
            "remark": remarks_map.get(&pkey).cloned(),
            "watched": watch_set.contains(&pkey),
            "gainFromMe": agg.gain_from_me,
            "myPnlVsPeer": -agg.gain_from_me,
            "meetings": agg.meetings,
            "fills": agg.fills,
            "myMakerUsd": agg.my_maker_usd,
            "myTakerUsd": agg.my_taker_usd,
            "totalUsd": total_usd,
            "peerTakerShare": peer_taker_share,
            "peerWonRounds": agg.peer_won,
            "peerLostRounds": agg.peer_lost,
            "makerLossRounds": agg.maker_loss_rounds,
            "peerWinRate": if agg.peer_won + agg.peer_lost > 0 { Some(agg.peer_won as f64 / (agg.peer_won + agg.peer_lost) as f64) } else { None },
            "avgMyPrice": avg_my_price,
            "band46_49Share": band46_49_share,
            "band46_49Usd": agg.band46_49_usd,
            "timing": {
                "pre300": agg.pre300,
                "pre120": agg.pre120,
                "pre60": agg.pre60,
                "pre20": agg.pre20,
                "pre0": agg.pre0,
                "inRound": agg.in_round,
                "preOpenShare": pre_open_share,
                "medianOffsetSec": med_offset,
            },
            "peerTotalPnl": p_total_pnl,
            "peerTotalRounds": peer_total_rounds.get(&pkey).copied(),
            "peerTotalBuy": peer_total_buy.get(&pkey).copied(),
            "shareOfPeerPnl": share_of_peer_pnl,
            "associatedCount": assoc_count,
            "associatedPeers": assoc_preview,
            "markout": mk_json,
            "riskScore": risk_score,
            "flags": flags,
            "recentMeetings": recent_meetings,
        }));
    }

    let (as_of_sec, _) = as_of_cutoff(&market.engine.zone, end, app.engine.now() as i64);
    let missing_dates: Vec<String> = missing_days_set.keys().map(|d| d.to_string()).collect();
    Ok(json!({
        "configured": true,
        "address": addr_raw,
        "addressName": remarks_map.get(&me_key).or_else(|| names_map.get(&me_key)).cloned(),
        "myAddresses": cfg.my_addresses,
        "series": market.series(),
        "marketLabel": market_label(market.series(), market.engine.interval),
        "interval": market.engine.interval,
        "start": dates.first().map(|d| d.to_string()),
        "end": end.to_string(),
        "asOf": as_of_sec,
        "days": days,
        "summary": {
            "myTotalPnl": my_total_pnl,
            "myTotalVolume": my_total_vol,
            "myMakerVolume": my_maker_vol,
            "myMakerShare": if my_total_vol > 0 { my_maker_vol as f64 / my_total_vol as f64 } else { 0.0 },
            "totalLossToPredators": total_loss_to_predators,
            "cachedMakerUsd": total_maker_usd_cached,
            "cachedTakerUsd": total_taker_usd_cached,
            "totalPeers": total_peers,
        },
        "coverage": {
            "totalRounds": all_starts.len(),
            "cachedRounds": valid_starts.len(),
            "missingRounds": missing_starts.len(),
            "missingDates": missing_dates,
            "canFetch": app.api.is_some(),
            "fetching": fetching,
            "triggeredDays": triggered_days,
        },
        "book": {
            "available": book_available,
            "matchedRounds": book_matched_rounds,
            "baselinePreDropRate": baseline_pre_drop_rate,
            "baselineSamples": baseline_samples,
        },
        "myMakerLevels": my_maker_levels,
        "rows": rows,
        "disclaimer": "盘口快照仅记录各价位总挂单量，无法直接识别未成交挂单归属；「深度骤降紧随吃单」严格按成交前(<=t0)计算并与同轮普通钱包基线对比，仅提示疑似毒流或盘口异动特征，不作为操盘定论。",
    }))
}

// --------------------------------------------------------------------------- //
// 阶段 3A: 聪明钱 4 类分榜 (/api/smartmoney)
// --------------------------------------------------------------------------- //

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmartMoneyKind {
    Steady,
    Direction,
    Reversal,
    NewBurst,
}

impl SmartMoneyKind {
    pub fn parse(raw: &str) -> Out<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "steady" => Ok(Self::Steady),
            "direction" | "dir" => Ok(Self::Direction),
            "reversal" | "lowprice" => Ok(Self::Reversal),
            "newburst" | "new" => Ok(Self::NewBurst),
            _ => Err(Fail::bad("type 应当是 steady、direction、reversal 或 newburst")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steady => "steady",
            Self::Direction => "direction",
            Self::Reversal => "reversal",
            Self::NewBurst => "newburst",
        }
    }
}

#[derive(Debug)]
pub struct SmartMoneyRequest {
    pub scope: String,
    pub end: Date,
    pub days: usize,
    pub kind: SmartMoneyKind,
    // 稳定盈利型
    pub min_days: usize,
    pub min_win_day_pct: f64,
    pub require_ex_top3: bool,
    // 方向预测型
    pub min_taker_pct: f64,
    pub min_dir_rounds: i64,
    // 低价反转型
    pub max_price_cents: f64,
    pub min_rounds: i64,
    // 新号爆发型
    pub max_age_hours: f64,
    pub min_pnl_usd: f64,
    pub min_roi_pct: f64,
    /// 只要超额胜率明显超出误差的(见 [`SmAcc::clear_edge`])
    pub clear_edge: bool,
    pub limit: usize,
}

#[derive(Default)]
struct SmAcc {
    spelling: String,
    pnl: i64,
    rounds: i64,
    wins: i64,
    losses: i64,
    fees: i64,
    rebates: i64,
    fills: i64,
    volume: i64,
    invested: i64,
    maker_volume: i64,
    dir_rounds: i64,
    dir_wins: i64,
    // 算超额胜率用的三项(见 EDGE_FIELDS): 卖得比买得多的份数、每一轮毛利的平方、价格公平时每一轮输赢的方差
    oversold: i64,
    edge_sq: i64,
    edge_var: i64,
    buy_usd: i64,
    buy_shares: i64,
    last: i64,
    active_days: usize,
    profit_days: usize,
    top10_days: usize,
    top10_days_pnl: i64,
    // 按日期升序的每日净盈亏(用于计算区间最大回撤)
    daily_pnls: Vec<i64>,
}

impl SmAcc {
    fn taker_share(&self) -> f64 {
        if self.volume > 0 {
            ((self.volume - self.maker_volume).max(0) as f64 / self.volume as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn avg_buy_price(&self) -> Option<f64> {
        (self.buy_shares > 0 && self.buy_usd > 0).then(|| (self.buy_usd as f64 / self.buy_shares as f64).clamp(0.0, 1.0))
    }

    fn roi(&self) -> Option<f64> {
        (self.invested > 0).then(|| self.pnl as f64 / self.invested as f64)
    }

    fn win_rate(&self) -> Option<f64> {
        let total = self.wins + self.losses;
        (total > 0).then(|| self.wins as f64 / total as f64)
    }

    fn dir_rate(&self) -> Option<f64> {
        (self.dir_rounds > 0).then(|| self.dir_wins as f64 / self.dir_rounds as f64)
    }

    fn profit_day_ratio(&self) -> f64 {
        if self.active_days > 0 { self.profit_days as f64 / self.active_days as f64 } else { 0.0 }
    }

    fn max_drawdown(&self) -> i64 {
        let (mut cum, mut peak, mut max_dd) = (0i64, 0i64, 0i64);
        for &d in &self.daily_pnls {
            cum += d;
            if cum > peak {
                peak = cum;
            }
            let dd = peak - cum;
            if dd > max_dd {
                max_dd = dd;
            }
        }
        max_dd
    }

    /// 超额胜率: 合计毛利(没扣手续费) ÷ 一共买进的份数, 平均每买 1 份比成交价多拿回多少(和页面的 calc.edgeOf 一样)。
    fn price_edge(&self) -> Option<f64> {
        let shares = self.buy_shares + self.oversold;
        (shares > 0).then(|| (self.pnl + self.fees - self.rebates) as f64 / shares as f64)
    }

    /// 超额胜率的误差(1 个标准差): 价格完全公平时, 光凭运气会差这么多。实际每轮的起伏和按价格推出来的取大的那个。
    fn price_edge_error(&self) -> Option<f64> {
        let shares = self.buy_shares + self.oversold;
        (shares > 0).then(|| (self.edge_sq.max(self.edge_var).max(0) as f64 / 100.0).sqrt() * 1e6 / shares as f64)
    }

    /// 轮数够不够看超额胜率: 至少 30 轮、误差算得出来(和页面的 calc.EDGE 一样)。
    fn enough(&self) -> bool {
        self.rounds >= 30 && self.price_edge_error().is_some_and(|error| error > 0.0)
    }

    /// 超额胜率是正的, 而且多半不是运气: 超过 3 个标准差(和页面的 calc.clearEdge 一样, 那里写了为什么是 3 个)。
    fn clear_edge(&self) -> bool {
        self.enough() && matches!((self.price_edge(), self.price_edge_error()), (Some(edge), Some(error)) if edge >= 3.0 * error)
    }
}

type SmTop3Scan = (HashMap<String, (i64, usize)>, HashSet<String>);

/// 扫描候选地址在区间内的最高 3 轮单轮盈利之和(用于核算剔除最赚 3 轮后盈亏, 控制扫描上限与时间预算)。
/// 超过时间预算(1800ms)或读取异常时返回 `None`，绝不返回残缺数据假冒精确值；同时返回实际扫描集合 `scanned_set`。
fn collect_sm_top3_gains(
    markets: &[&Market],
    dates: &[Date],
    keys: &[String],
) -> Option<SmTop3Scan> {
    if keys.is_empty() || markets.is_empty() || dates.is_empty() {
        return Some((HashMap::new(), HashSet::new()));
    }
    let capped: Vec<String> = keys.iter().take(200).cloned().collect();
    let scanned_set: HashSet<String> = capped.iter().cloned().collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1800);
    let mut top3: HashMap<String, Vec<i64>> = HashMap::with_capacity(capped.len());
    for market in markets {
        for &day in dates {
            if std::time::Instant::now() >= deadline {
                return None;
            }
            let info = market.engine.day_info(day).ok()?;
            if info.settled == 0 {
                continue;
            }
            let found = market.engine.address_days(day, &capped).ok()?;
            for (addr, rows) in found {
                let k = addr.to_ascii_lowercase();
                let list = top3.entry(k).or_default();
                for row in rows {
                    if row.len() <= 1 + f::PNL {
                        continue;
                    }
                    let pnl = row[1 + f::PNL];
                    if pnl <= 0 {
                        continue;
                    }
                    if list.len() < 3 {
                        list.push(pnl);
                        list.sort_unstable_by_key(|&v| Reverse(v));
                    } else if pnl > list[2] {
                        list[2] = pnl;
                        list.sort_unstable_by_key(|&v| Reverse(v));
                    }
                }
            }
        }
    }
    let out = top3.into_iter().map(|(k, v)| (k, (v.iter().sum(), v.len()))).collect();
    Some((out, scanned_set))
}

pub fn smart_money(app: &App, req: &SmartMoneyRequest) -> Out<Value> {
    let resolved = super::topn::resolve_scope(app, &req.scope)?;
    let days = req.days.clamp(1, 30);
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(req.end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }

    #[derive(Default)]
    struct DayRow {
        spelling: String,
        pnl: i64,
        rounds: i64,
        wins: i64,
        losses: i64,
        fees: i64,
        rebates: i64,
        fills: i64,
        volume: i64,
        invested: i64,
        maker_volume: i64,
        dir_rounds: i64,
        dir_wins: i64,
        oversold: i64,
        edge_sq: i64,
        edge_var: i64,
        buy_usd: i64,
        buy_shares: i64,
        last: i64,
    }

    // 先几个线程一起把这些天各个市场的每日汇总算好(第一次要读库、解压每一轮; 算好的记在引擎里, 下面直接用)
    let warm: Vec<(&Market, Date)> = dates.iter().flat_map(|day| resolved.markets.iter().map(move |market| (*market, *day))).collect();
    super::par_map(warm, super::heavy_threads(), |(market, day)| {
        let _ = market.engine.day_people(day, true);
    });

    // 1. 单次遍历全区间按日缓存(engine.day_people 零开销复用内存/SQLite 汇总), 同步统计每日 Top 10 以核算"未上榜日盈亏"
    let mut accs: HashMap<String, SmAcc> = HashMap::new();
    let mut valid_days = 0usize;
    for &day in &dates {
        let mut day_map: HashMap<String, DayRow> = HashMap::new();
        let mut any_settled = false;
        for market in &resolved.markets {
            if let Ok(Some(found)) = market.engine.day_people(day, true) {
                if found.info.settled > 0 {
                    any_settled = true;
                }
                for row in found.rows.iter() {
                    let key = row.address.to_ascii_lowercase();
                    let e = day_map.entry(key).or_insert_with(|| DayRow { spelling: row.address.clone(), ..Default::default() });
                    e.pnl += row.pnl;
                    e.rounds += row.rounds;
                    e.wins += row.wins;
                    e.losses += row.losses;
                    e.fees += row.fees;
                    e.rebates += row.rebates;
                    e.fills += row.fills;
                    e.volume += row.volume;
                    e.invested += row.invested;
                    e.maker_volume += row.maker_volume;
                    e.dir_rounds += row.dir_rounds;
                    e.dir_wins += row.dir_wins;
                    e.oversold += row.oversold;
                    e.edge_sq = e.edge_sq.saturating_add(row.edge_sq);
                    e.edge_var = e.edge_var.saturating_add(row.edge_var);
                    e.buy_usd += row.buy_usd;
                    e.buy_shares += row.buy_shares;
                    if row.last > e.last {
                        e.last = row.last;
                    }
                }
            }
        }
        if !any_settled || day_map.is_empty() {
            continue;
        }
        valid_days += 1;

        // 找出当日盈利 Top 10(用于核算未上榜日盈亏)
        let mut day_rank: Vec<(&String, i64)> = day_map.iter().filter(|(_, v)| v.pnl > 0).map(|(k, v)| (k, v.pnl)).collect();
        day_rank.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let top10_set: HashSet<&String> = day_rank.iter().take(10).map(|(k, _)| *k).collect();

        for (key, d) in &day_map {
            let acc = accs.entry(key.clone()).or_insert_with(|| SmAcc { spelling: d.spelling.clone(), ..Default::default() });
            acc.pnl += d.pnl;
            acc.rounds += d.rounds;
            acc.wins += d.wins;
            acc.losses += d.losses;
            acc.fees += d.fees;
            acc.rebates += d.rebates;
            acc.fills += d.fills;
            acc.volume += d.volume;
            acc.invested += d.invested;
            acc.maker_volume += d.maker_volume;
            acc.dir_rounds += d.dir_rounds;
            acc.dir_wins += d.dir_wins;
            acc.oversold += d.oversold;
            acc.edge_sq = acc.edge_sq.saturating_add(d.edge_sq);
            acc.edge_var = acc.edge_var.saturating_add(d.edge_var);
            acc.buy_usd += d.buy_usd;
            acc.buy_shares += d.buy_shares;
            if d.last > acc.last {
                acc.last = d.last;
            }
            acc.active_days += 1;
            if d.pnl > 0 {
                acc.profit_days += 1;
            }
            if top10_set.contains(key) {
                acc.top10_days += 1;
                acc.top10_days_pnl += d.pnl;
            }
            acc.daily_pnls.push(d.pnl);
        }
    }

    let (as_of_sec, as_of_ms) = as_of_cutoff(&app.engine.zone, req.end, app.engine.now() as i64);
    let min_pnl_micro = (req.min_pnl_usd * 1e6).round() as i64;
    // 只看明显超出误差的: 4 类都先去掉别的(在截到前几名、核算"剔除最赚 3 轮"之前, 不然够格的排不进来)
    let wanted = |acc: &SmAcc| !req.clear_edge || acc.clear_edge();

    // 2. 分别初筛 4 类候选, 并计算每类数量给前端切换标签展示(非当前页签使用该类默认门槛, 避免切换至新号500U门槛时误伤其他3类计数)
    let steady_min_pnl = if req.kind == SmartMoneyKind::Steady { min_pnl_micro } else { 0 };
    let steady_pre: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.active_days >= req.min_days
                && a.profit_day_ratio() * 100.0 >= req.min_win_day_pct - 1e-9
                && a.pnl > steady_min_pnl
                && wanted(a)
        })
        .map(|(k, _)| k.clone())
        .collect();

    let dir_min_pnl = if req.kind == SmartMoneyKind::Direction { min_pnl_micro } else { 0 };
    let dir_cands: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.taker_share() * 100.0 >= req.min_taker_pct - 1e-9
                && a.dir_rounds >= req.min_dir_rounds
                && a.pnl > dir_min_pnl
                && a.price_edge().is_some_and(|e| e > 0.0)
                && wanted(a)
        })
        .map(|(k, _)| k.clone())
        .collect();

    let rev_min_pnl = if req.kind == SmartMoneyKind::Reversal { min_pnl_micro } else { 0 };
    let rev_min_rounds = if req.kind == SmartMoneyKind::Reversal { req.min_rounds } else { 20 };
    let rev_cands: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.rounds >= rev_min_rounds
                && a.pnl > rev_min_pnl
                && a.avg_buy_price().is_some_and(|p| p * 100.0 <= req.max_price_cents + 1e-9)
                && wanted(a)
        })
        .map(|(k, _)| k.clone())
        .collect();

    // 新号爆发型: 先按轮次/净利/ROI 初筛, 再一次性批量读本地缓存的首次交易时间(accounts)
    // 严格按 as_of_ms(end 日终与当前时刻的较小值)核算当时账龄, 防止历史回看时间穿越
    let nb_min_pnl = if req.kind == SmartMoneyKind::NewBurst { min_pnl_micro } else { 500_000_000 };
    let nb_min_rounds = if req.kind == SmartMoneyKind::NewBurst { req.min_rounds } else { 5 };
    let nb_pre: Vec<String> = accs
        .iter()
        .filter(|(_, a)| {
            a.rounds >= nb_min_rounds
                && a.pnl >= nb_min_pnl
                && a.roi().is_some_and(|r| r * 100.0 >= req.min_roi_pct - 1e-9)
                && wanted(a)
        })
        .map(|(k, _)| k.clone())
        .collect();
    let first_trades_nb = app.engine.cache.get_first_trades_batch(&nb_pre).unwrap_or_default();
    let mut nb_age_known = 0usize;
    let mut nb_age_unknown = 0usize;
    let mut nb_cands: Vec<String> = Vec::new();
    for k in &nb_pre {
        if let Some(&first_ms) = first_trades_nb.get(k).filter(|&&ms| ms > 0 && ms < as_of_ms) {
            nb_age_known += 1;
            let age_h = (as_of_ms - first_ms) as f64 / 3_600_000.0;
            if (0.0..=req.max_age_hours).contains(&age_h) {
                nb_cands.push(k.clone());
            }
        } else {
            nb_age_unknown += 1;
        }
    }

    // 3. 根据当前选中的类别做精确二次核验(如稳健型的剔除最赚3轮后仍盈利)并排序
    let mut active_keys: Vec<String> = match req.kind {
        SmartMoneyKind::Steady => steady_pre.clone(),
        SmartMoneyKind::Direction => dir_cands.clone(),
        SmartMoneyKind::Reversal => rev_cands.clone(),
        SmartMoneyKind::NewBurst => nb_cands.clone(),
    };
    active_keys.sort_unstable_by(|a, b| {
        let pa = accs.get(a).map(|x| x.pnl).unwrap_or(0);
        let pb = accs.get(b).map(|x| x.pnl).unwrap_or(0);
        pb.cmp(&pa).then_with(|| a.cmp(b))
    });

    // 为当前榜单的前 200 名核算"剔除最赚 3 轮后盈亏"（超时返回 None，绝不伪造 top3=0）
    let top3_res = collect_sm_top3_gains(&resolved.markets, &dates, &active_keys);
    let ex_top3_timed_out = top3_res.is_none();
    // 只核算了盈利最多的前 200 个: 没核算到的不再直接去掉(以前第 201 名以后的一律丢掉, "入围"永远不超过 200,
    // 前 200 里被筛掉的多了, 后面够格的也补不上), 留着、表里这一项写 –, 回答里写明有几个没核算
    let mut ex_top3_unchecked = 0usize;
    if req.kind == SmartMoneyKind::Steady && req.require_ex_top3 {
        if let Some((ref map, ref scanned)) = top3_res {
            active_keys.retain(|k| {
                if !scanned.contains(k) {
                    ex_top3_unchecked += 1;
                    return true;
                }
                let pnl = accs.get(k).map(|a| a.pnl).unwrap_or(0);
                let t3 = map.get(k).map(|x| x.0).unwrap_or(0);
                pnl - t3 > 0
            });
        }
    }
    let matched_total = active_keys.len();
    let clear_total = active_keys.iter().filter(|key| accs.get(*key).is_some_and(SmAcc::clear_edge)).count();
    active_keys.truncate(req.limit.clamp(1, 200));

    let first_trades_all = app.engine.cache.get_first_trades_batch(&active_keys).unwrap_or_default();
    let names_map = app.names_limited(&active_keys, RESEARCH_NAME_FETCH).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();
    let flags_map = app.engine.cache.get_flags(Some(&active_keys)).unwrap_or_default();

    let mut rows: Vec<Value> = Vec::with_capacity(active_keys.len());
    for k in &active_keys {
        let Some(a) = accs.get(k) else { continue };
        let (top3_pnl, top3_cnt, ex_top3) = match top3_res.as_ref() {
            Some((map, scanned)) if scanned.contains(k) => {
                let (t3, cnt) = map.get(k).copied().unwrap_or((0, 0));
                (Some(t3), Some(cnt), Some(a.pnl - t3))
            }
            _ => (None, None, None),
        };
        let non_top_days_pnl = a.pnl - a.top10_days_pnl;
        let age_hours = first_trades_all
            .get(k)
            .filter(|&&ms| ms > 0 && ms < as_of_ms)
            .map(|&ms| ((as_of_ms - ms) as f64 / 3_600_000.0).max(0.0));
        let api_flag = flags_map.get(k).map(|(flag, _, _)| if *flag == 1 { "api" } else { "human" });
        rows.push(json!({
            "address": a.spelling,
            "name": names_map.get(k).cloned(),
            "remark": remarks_map.get(k).cloned(),
            "watched": watch_set.contains(k),
            "apiFlag": api_flag,
            "pnl": a.pnl,
            "invested": a.invested,
            "roi": a.roi(),
            "volume": a.volume,
            "fees": a.fees,
            "rebates": a.rebates,
            "rounds": a.rounds,
            "wins": a.wins,
            "losses": a.losses,
            "winRate": a.win_rate(),
            "dirRounds": a.dir_rounds,
            "dirWins": a.dir_wins,
            "dirRate": a.dir_rate(),
            "takerShare": a.taker_share(),
            "makerShare": 1.0 - a.taker_share(),
            "avgBuyPrice": a.avg_buy_price(),
            "priceEdge": a.price_edge(),
            "priceEdgeError": a.price_edge_error(),
            "activeDays": a.active_days,
            "profitDays": a.profit_days,
            "profitDayRatio": a.profit_day_ratio(),
            "top10Days": a.top10_days,
            "top10DaysPnl": a.top10_days_pnl,
            "nonTopDaysPnl": non_top_days_pnl,
            "top3RoundsPnl": top3_pnl,
            "top3RoundsCount": top3_cnt,
            "exTop3RoundsPnl": ex_top3,
            "maxDrawdown": a.max_drawdown(),
            "ageHours": age_hours,
            "lastTrade": a.last,
        }));
    }

    Ok(json!({
        "type": req.kind.as_str(),
        "scope": resolved.canonical,
        "scopeLabel": resolved.label,
        "marketCount": resolved.markets.len(),
        "start": dates.first().map(|d| d.to_string()),
        "end": req.end.to_string(),
        "asOf": as_of_sec,
        "days": days,
        "validDays": valid_days,
        "totalWalletsScanned": accs.len(),
        "matchedTotal": matched_total,
        // 入围的里面, 超额胜率明显超出误差的有几个(只看这些的时候两个数一样)
        "clearEdge": clear_total,
        // 扫描的全部地址里: 够 30 轮的几个, 明显多拿回的几个(页面拿来写"光凭运气最多有几个")
        "edgeTally": {
            "enough": accs.values().filter(|acc| acc.enough()).count(),
            "good": accs.values().filter(|acc| acc.clear_edge()).count(),
        },
        "exTop3TimedOut": ex_top3_timed_out,
        "exTop3Unchecked": ex_top3_unchecked,
        "counts": {
            "steady": if req.kind == SmartMoneyKind::Steady { matched_total } else { steady_pre.len() },
            "direction": dir_cands.len(),
            "reversal": rev_cands.len(),
            "newburst": nb_cands.len(),
        },
        "newBurstAgeCoverage": {
            "candidates": nb_pre.len(),
            "ageKnown": nb_age_known,
            "ageUnknown": nb_age_unknown,
        },
        "params": {
            "minDays": req.min_days,
            "minWinDayPct": req.min_win_day_pct,
            "requireExTop3": req.require_ex_top3,
            "minTakerPct": req.min_taker_pct,
            "minDirRounds": req.min_dir_rounds,
            "maxPriceCents": req.max_price_cents,
            "minRounds": req.min_rounds,
            "maxAgeHours": req.max_age_hours,
            "minPnlUsd": req.min_pnl_usd,
            "minRoiPct": req.min_roi_pct,
            "clearEdge": req.clear_edge,
        },
        "rows": rows,
    }))
}

// --------------------------------------------------------------------------- //
// 阶段 3B: 报警后收益追踪 (+1h / +6h / +24h / +7d, /api/postalert)
// --------------------------------------------------------------------------- //

const HORIZONS: [(&str, i64); 4] = [("1h", 3_600), ("6h", 21_600), ("24h", 86_400), ("7d", 604_800)];

#[derive(Clone, Copy)]
struct ForwardRound {
    start: i64,
    pnl: i64,
    invested: i64,
    is_win: bool,
}

#[derive(Default)]
struct HorizonRollup {
    completed: usize,
    pending: usize,
    active: usize,
    profitable: usize,
    total_pnl: i64,
    pnls: Vec<i64>,
}

impl HorizonRollup {
    fn record(&mut self, pending: bool, rounds: usize, pnl: i64) {
        if pending {
            self.pending += 1;
            return;
        }
        self.completed += 1;
        if rounds > 0 {
            self.active += 1;
            self.total_pnl += pnl;
            self.pnls.push(pnl);
            if pnl > 0 {
                self.profitable += 1;
            }
        }
    }

    fn to_json(&self) -> Value {
        let med = median_i64(self.pnls.clone()).map(|m| m.round() as i64);
        let avg = (self.active > 0).then(|| (self.total_pnl as f64 / self.active as f64).round() as i64);
        let rate = (self.active > 0).then(|| self.profitable as f64 / self.active as f64);
        json!({
            "completed": self.completed,
            "pending": self.pending,
            "active": self.active,
            "profitable": self.profitable,
            "profitableRate": rate,
            "totalPnl": self.total_pnl,
            "avgPnl": avg,
            "medianPnl": med,
        })
    }
}

fn split_alert_rules(raw: &str) -> Vec<String> {
    raw.split(" / ")
        .flat_map(|part| part.split([';', '；']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn post_alert_tracking(app: &App, days: usize, level_filter: Option<i64>, rule_filter: Option<&str>, limit: usize) -> Out<Value> {
    let now = app.engine.now() as i64;
    let days = days.clamp(1, 60);
    let since = now - (days as i64) * 86_400;
    let raw_alerts = app.engine.cache.list_anomaly_alerts_window(level_filter, Some(since), None, 2000)?;
    let rule_q = rule_filter.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());

    let mut alerts = Vec::new();
    for a in raw_alerts {
        if a.triggered_at < since {
            continue;
        }
        if let Some(lv) = level_filter {
            if a.level != lv {
                continue;
            }
        }
        if let Some(ref rq) = rule_q {
            if !a.rules.to_ascii_lowercase().contains(rq) {
                continue;
            }
        }
        alerts.push(a);
    }
    let total_alerts = alerts.len();
    let row_limit = limit.clamp(1, 300);

    if alerts.is_empty() {
        let empty_h = HorizonRollup::default().to_json();
        return Ok(json!({
            "days": days,
            "now": now,
            "totalAlerts": 0,
            "shownAlerts": 0,
            "uniqueWallets": 0,
            "summary": { "1h": empty_h, "6h": empty_h, "24h": empty_h, "7d": empty_h },
            "byLevel": [],
            "byRule": [],
            "rows": [],
            "note": "只统计报警触发时刻之后新开盘并已结算的轮次(start >= triggeredAt)，未走完且尚未结算完毕的观察窗口标为进行中且不计入胜率分母。",
        }));
    }

    let mut unique_addrs: Vec<String> = Vec::new();
    let mut seen_addr: HashSet<String> = HashSet::new();
    for a in &alerts {
        let k = a.address.to_ascii_lowercase();
        if seen_addr.insert(k.clone()) {
            unique_addrs.push(k);
        }
    }

    // 预留最后一轮的结算缓冲时长(按当前市场最大周期，限制在 5~15 分钟 + 60s 结算入库余量)，
    // 防止在 cutoff 刚过 10 秒、最后一轮尚未结算时就提前标为 completed。
    let settle_grace = app
        .markets
        .iter()
        .map(|m| m.engine.interval)
        .max()
        .unwrap_or(300)
        .clamp(300, 900)
        + 60;
    let longest = HORIZONS[HORIZONS.len() - 1].1;

    // 已经走完全部观察期、以前算过的报警直接用记下的; 其余的每条只看它往后 7 天那几天、只查这些地址
    // (以前从最早一条报警那天起, 每一天都把全部报警地址查一遍; 报警多的时候第一次要几十秒)
    let mut sums_by_id: HashMap<i64, [HorizonSums; 4]> = HashMap::new();
    {
        let mut done = super::locked(&app.research.post_alert_done);
        let live_ids: HashSet<i64> = alerts.iter().map(|a| a.id).collect();
        done.retain(|id, _| live_ids.contains(id));
        for a in &alerts {
            if let Some((at, addr, sums)) = done.get(&a.id) {
                if *at == a.triggered_at && addr.eq_ignore_ascii_case(&a.address) {
                    sums_by_id.insert(a.id, *sums);
                }
            }
        }
    }
    let end_day = app.engine.today();
    let mut wanted: BTreeMap<Date, Vec<String>> = BTreeMap::new();
    let mut first_trigger: HashMap<String, i64> = HashMap::new();
    for a in alerts.iter().filter(|a| !sums_by_id.contains_key(&a.id)) {
        let k = a.address.to_ascii_lowercase();
        let first = first_trigger.entry(k.clone()).or_insert(a.triggered_at);
        *first = (*first).min(a.triggered_at);
        let mut day = app.engine.day_of(a.triggered_at);
        let last = app.engine.day_of((a.triggered_at + longest - 1).min(now)).min(end_day);
        while day <= last {
            let list = wanted.entry(day).or_default();
            if !list.contains(&k) {
                list.push(k.clone());
            }
            let Some(next) = shift_date(day, 1) else { break };
            day = next;
        }
    }
    let jobs: Vec<(&Market, Date, &Vec<String>)> =
        app.markets.iter().flat_map(|market| wanted.iter().map(move |(day, addrs)| (market, *day, addrs))).collect();
    let found_days = super::par_map(jobs, super::heavy_threads(), |(market, day, addrs)| {
        let settled = market.engine.day_info(day).map(|info| info.settled > 0).unwrap_or(false);
        if !settled {
            return None;
        }
        market.engine.address_days(day, addrs).ok()
    });
    let mut wallet_rounds: HashMap<String, Vec<ForwardRound>> = HashMap::new();
    for found in found_days.into_iter().flatten() {
        for (addr, rows) in found {
            let k = addr.to_ascii_lowercase();
            let floor = first_trigger.get(&k).copied().unwrap_or(i64::MAX);
            let list = wallet_rounds.entry(k).or_default();
            for row in rows {
                if row.len() <= 1 + f::SELL_SHARES_B {
                    continue;
                }
                let start = row[0];
                if start < floor {
                    continue;
                }
                let vals = &row[1..];
                let pnl = vals[f::PNL];
                let buy = record_buy(vals);
                let minted = (vals[f::SELL_SHARES_A] - vals[f::BUY_SHARES_A])
                    .max(vals[f::SELL_SHARES_B] - vals[f::BUY_SHARES_B])
                    .max(0);
                list.push(ForwardRound { start, pnl, invested: buy + minted, is_win: pnl > 0 });
            }
        }
    }
    for list in wallet_rounds.values_mut() {
        list.sort_unstable_by_key(|r| r.start);
    }
    {
        let mut done = super::locked(&app.research.post_alert_done);
        let todo: Vec<&crate::cache::AnomalyAlertRecord> = alerts.iter().filter(|a| !sums_by_id.contains_key(&a.id)).collect();
        for a in todo {
            let k = a.address.to_ascii_lowercase();
            let rounds = wallet_rounds.get(&k).map(Vec::as_slice).unwrap_or(&[]);
            let forward = &rounds[rounds.partition_point(|r| r.start < a.triggered_at)..];
            let mut sums: [HorizonSums; 4] = [(0, 0, 0, 0); 4];
            for (h_idx, &(_, h_secs)) in HORIZONS.iter().enumerate() {
                let cutoff = a.triggered_at + h_secs;
                for fr in forward {
                    if fr.start >= cutoff {
                        break;
                    }
                    sums[h_idx].0 += 1;
                    if fr.is_win {
                        sums[h_idx].1 += 1;
                    }
                    sums[h_idx].2 += fr.pnl;
                    sums[h_idx].3 += fr.invested;
                }
            }
            if now >= a.triggered_at + longest + settle_grace {
                done.insert(a.id, (a.triggered_at, k, sums));
            }
            sums_by_id.insert(a.id, sums);
        }
    }

    let names_map = app.names_limited(&unique_addrs, RESEARCH_NAME_FETCH).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();

    let mut overall: [HorizonRollup; 4] = Default::default();
    let mut by_level: BTreeMap<i64, (usize, [HorizonRollup; 4])> = BTreeMap::new();
    let mut by_rule: BTreeMap<String, (usize, [HorizonRollup; 4])> = BTreeMap::new();
    let mut rows: Vec<Value> = Vec::with_capacity(alerts.len().min(row_limit));

    for (idx, a) in alerts.iter().enumerate() {
        let k = a.address.to_ascii_lowercase();
        let sums = sums_by_id.get(&a.id).copied().unwrap_or([(0, 0, 0, 0); 4]);

        let mut h_map = serde_json::Map::new();
        let rule_list = split_alert_rules(&a.rules);
        by_level.entry(a.level).or_default().0 += 1;
        for rule_name in &rule_list {
            by_rule.entry(rule_name.clone()).or_default().0 += 1;
        }

        for (h_idx, &(h_label, h_secs)) in HORIZONS.iter().enumerate() {
            let cutoff = a.triggered_at + h_secs;
            let pending = now < cutoff + settle_grace;
            let (r_cnt, w_cnt, pnl_sum, inv_sum) = sums[h_idx];
            let roi = (inv_sum > 0).then(|| pnl_sum as f64 / inv_sum as f64);
            overall[h_idx].record(pending, r_cnt, pnl_sum);
            by_level.entry(a.level).or_default().1[h_idx].record(pending, r_cnt, pnl_sum);
            for rule_name in &rule_list {
                by_rule.entry(rule_name.clone()).or_default().1[h_idx].record(pending, r_cnt, pnl_sum);
            }
            if idx < row_limit {
                h_map.insert(
                    h_label.to_string(),
                    json!({
                        "pending": pending,
                        "rounds": r_cnt,
                        "wins": w_cnt,
                        "pnl": pnl_sum,
                        "invested": inv_sum,
                        "roi": roi,
                    }),
                );
            }
        }

        if idx < row_limit {
            rows.push(json!({
                "id": a.id,
                "address": a.address,
                "name": names_map.get(&k).cloned(),
                "remark": remarks_map.get(&k).cloned(),
                "watched": watch_set.contains(&k),
                "level": a.level,
                "rules": a.rules,
                "strategy": a.strategy,
                "triggeredAt": a.triggered_at,
                "windowPnl": a.window_pnl,
                "windowRoi": a.roi,
                "tgSent": a.tg_sent,
                "horizons": Value::Object(h_map),
            }));
        }
    }

    let level_rows: Vec<Value> = by_level
        .into_iter()
        .map(|(lv, (cnt, hr))| {
            json!({
                "level": lv,
                "alerts": cnt,
                "h1": hr[0].to_json(),
                "h6": hr[1].to_json(),
                "h24": hr[2].to_json(),
                "d7": hr[3].to_json(),
            })
        })
        .collect();

    let mut rule_rows: Vec<(usize, Value)> = by_rule
        .into_iter()
        .map(|(name, (cnt, hr))| {
            (
                cnt,
                json!({
                    "rule": name,
                    "alerts": cnt,
                    "h1": hr[0].to_json(),
                    "h6": hr[1].to_json(),
                    "h24": hr[2].to_json(),
                    "d7": hr[3].to_json(),
                }),
            )
        })
        .collect();
    rule_rows.sort_unstable_by_key(|a| Reverse(a.0));

    Ok(json!({
        "days": days,
        "now": now,
        "totalAlerts": total_alerts,
        "shownAlerts": rows.len(),
        "uniqueWallets": unique_addrs.len(),
        "summary": {
            "1h": overall[0].to_json(),
            "6h": overall[1].to_json(),
            "24h": overall[2].to_json(),
            "7d": overall[3].to_json(),
        },
        "byLevel": level_rows,
        "byRule": rule_rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "rows": rows,
        "note": "严格前向口径：只统计报警触发时刻之后新开盘并已结算的轮次(start >= triggeredAt)，并预留最后一轮结算缓冲期；未走完的窗口标为进行中且不计入胜率分母。",
    }))
}

// --------------------------------------------------------------------------- //
// 阶段 4: 批量钱包集群发现 (最多 50 钱包 N×N + 链上资金共源/归集/同步充提关联)
// --------------------------------------------------------------------------- //

/// 单次集群扫描最多支持多少个钱包
pub const MAX_CLUSTER_WALLETS: usize = 50;
/// 外部充提时间同步判定阈值(秒): 5 分钟内同向充提视为同步(如 QQGE 与 79063945 的 13s~98s 同步提现)
const FUNDING_SYNC_WINDOW_SEC: i64 = 300;
/// 触发 `fetchFunding=true` 时单次请求最多外网刷新多少个未缓存钱包(避免速率限制)
const MAX_FUNDING_REFRESH_PER_CALL: usize = 12;

#[derive(Clone, Debug)]
pub(crate) struct FundingEvent {
    pub(crate) direction: String, // "in" | "out"
    pub(crate) peer: String,      // lowercase 0x...
    pub(crate) amount_usd: f64,
    pub(crate) time: i64,
    pub(crate) is_exchange_hot: bool,
}

#[derive(Clone)]
struct ClusterRound {
    side: Option<usize>,
    t_first: i64,
    t_last: i64,
    buy_usd: i64,
    basis: String,
    raw_rec: Vec<i64>,
}

/// 单个钱包在已缓存对手方里与特定对手的逐轮直接互成交记录(按轮次去重)
#[derive(Default)]
struct DirectRoundFill {
    fills: i64,
    usd: i64,
    edge_self: i64, // >0 表示 self 从 peer 身上赚钱; <0 表示 self 亏给 peer
    t_first: i64,
}

#[derive(Default)]
struct ClusterWallet {
    spelling: String,
    pnl: i64,
    volume: i64,
    last_active: i64,
    rounds: BTreeMap<i64, ClusterRound>,
    hours: [usize; 24],
    counterparties: HashSet<String>,
    cached_pair_rounds: HashSet<i64>,
    /// peer_lower -> (round_start -> DirectRoundFill)
    direct_peers: HashMap<String, BTreeMap<i64, DirectRoundFill>>,
    funding_status: String,
    funding_error: String,
    funding_events: Vec<FundingEvent>,
    funding_excluded_future: usize,
    first_trade_ms: Option<i64>,
}

struct PairEdge {
    a_idx: usize,
    b_idx: usize,
    score: u32,
    link_score: u32,
    behavior_score: u32,
    evidence_score: u32,
    priority: &'static str,       // "high" | "needs_data" | "low"
    priority_label: &'static str, // "重点复核" | "待补数据" | "低优先"
    confidence: &'static str,
    confidence_label: &'static str,
    link_confidence: &'static str,
    tags: Vec<&'static str>,
    signal_codes: Vec<&'static str>,
    overlap: usize,
    jaccard: f64,
    same_side: usize,
    opp_side: usize,
    dir_overlap: usize,
    sync15: usize,
    sync_last15: usize,
    sync_both15: usize,
    sync15_opp: usize,
    sync5_opp: usize,
    adjacent_switches: usize,
    hour_cosine: f64,
    median_size_ratio: Option<f64>,
    iqr_size_ratio: Option<f64>,
    shared_counterparties: usize,
    // 批量直接互成交与利益单向转移证据(来自本地 pairs 缓存)
    direct_rounds: usize,
    direct_cached_rounds: usize,
    direct_fills: i64,
    direct_usd: i64,
    direct_net_edge_a: i64, // >0 表示 A 从 B 净赚; <0 表示 B 从 A 净赚
    direct_a_wins: usize,
    direct_b_wins: usize,
    sample_rounds: Vec<Value>,
    // 链上资金关联证据(严格 < as_of_sec)
    direct_transfers: Vec<Value>,
    shared_in_peers: Vec<String>,
    shared_out_peers: Vec<String>,
    synced_funding_gaps: Vec<i64>,
    creation_gap_hours: Option<f64>,
}

pub(crate) fn parse_funding_events(rec: &crate::cache::WalletFundingRecord) -> Vec<FundingEvent> {
    let mut out = Vec::new();
    let Some(arr) = rec.flows.as_array() else { return out };
    for item in arr {
        let Some(dir) = item.get("direction").and_then(Value::as_str) else { continue };
        // 主口径为 anomaly.rs(Etherscan V2) 写入的 counterparty / amountUsdt / timestamp，同时兼容旧字段名
        let Some(peer) = item
            .get("counterparty")
            .or_else(|| item.get("peer"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let peer_low = peer.trim().to_ascii_lowercase();
        if peer_low.is_empty() {
            continue;
        }
        let amount_usd = item
            .get("amountUsdt")
            .or_else(|| item.get("amountUsd"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let time = item
            .get("timestamp")
            .or_else(|| item.get("time"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let is_cex = item.get("isExchangeHot").and_then(Value::as_bool).unwrap_or(false)
            || super::anomaly::known_cex_hot_wallet(&peer_low).is_some();
        out.push(FundingEvent {
            direction: dir.to_string(),
            peer: peer_low,
            amount_usd,
            time,
            is_exchange_hot: is_cex,
        });
    }
    out
}

fn quantiles_f64(mut vals: Vec<f64>) -> Option<(f64, f64)> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let pick = |p: f64| -> f64 {
        let idx = ((vals.len() - 1) as f64 * p).round() as usize;
        vals[idx]
    };
    let med = pick(0.5);
    let iqr = pick(0.75) - pick(0.25);
    Some((med, iqr))
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        parent[rb] = ra;
    }
}

fn priority_rank(p: &str) -> u8 {
    match p {
        "high" => 3,
        "needs_data" => 2,
        _ => 1,
    }
}

fn priority_label_of(p: &str) -> &'static str {
    match p {
        "high" => "重点复核",
        "needs_data" => "待补数据",
        _ => "低优先",
    }
}

/// 批量钱包集群发现 (`POST /api/clusters`):
/// 支持传入最多 50 个自定义地址, 或按 `seed` 自动选种(`auto` / `top` / `watchlist` / `predators` / `anomalies`),
/// 严格按 `end` 的 Point-in-Time 截断基准(`asOf`)过滤资金流水、建号时间与报警种子，
/// 拆分「关联分 / 异常行为分 / 证据完整度」三维评分，接入批量对敲(反向同步+直接互成交)与利益单向转移，
/// 并区分集群核心成员与外围成员。
pub fn clusters(app: &App, body: &Value) -> Out<Value> {
    let Some(obj) = body.as_object() else {
        return Err(Fail::bad("请求体应当是一个 JSON 对象"));
    };
    let series_raw = obj.get("series").and_then(Value::as_str).unwrap_or("");
    let market = app.market(series_raw)?;
    let end = match obj.get("end").and_then(Value::as_str).unwrap_or("") {
        "" => market.engine.today(),
        text => super::parse_iso_day(text)?,
    };
    let days = obj
        .get("days")
        .and_then(Value::as_u64)
        .map(|d| d.clamp(1, 30) as usize)
        .unwrap_or(14);
    let fetch_funding = obj.get("fetchFunding").and_then(Value::as_bool).unwrap_or(false);
    let seed = obj.get("seed").and_then(Value::as_str).unwrap_or("top").trim().to_ascii_lowercase();

    let mut custom_addrs: Option<Vec<String>> = None;
    match obj.get("addresses") {
        None | Some(Value::Null) => {}
        Some(Value::Array(arr)) => {
            if !arr.is_empty() {
                if arr.len() > MAX_CLUSTER_WALLETS {
                    return Err(Fail::bad(format!("单次集群分析最多支持 {MAX_CLUSTER_WALLETS} 个钱包")));
                }
                let mut list = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return Err(Fail::bad("addresses 里的每一项都应当是字符串"));
                    };
                    let t = s.trim();
                    if !t.is_empty() && !is_address(t) {
                        return Err(Fail::bad(format!("无效的钱包地址: {t}")));
                    }
                    if !t.is_empty() {
                        list.push(t.to_string());
                    }
                }
                custom_addrs = Some(list);
            }
        }
        Some(_) => return Err(Fail::bad("addresses 应当是钱包地址数组")),
    }

    clusters_for_market(app, market, end, days, &seed, custom_addrs.as_deref(), fetch_funding)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn clusters_for_market(
    app: &App,
    market: &Market,
    end: Date,
    days: usize,
    seed: &str,
    custom_addrs: Option<&[String]>,
    fetch_funding: bool,
) -> Out<Value> {
    clusters_for_market_with_seeds(app, market, end, days, seed, custom_addrs, fetch_funding, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn clusters_for_market_with_seeds(
    app: &App,
    market: &Market,
    end: Date,
    days: usize,
    seed: &str,
    custom_addrs: Option<&[String]>,
    fetch_funding: bool,
    precomputed_predators: Option<&[String]>,
) -> Out<Value> {
    let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| shift_date(end, -back)).collect();
    if dates.is_empty() {
        return Err(Fail::bad("日期范围为空"));
    }
    let now_s = app.engine.now() as i64;
    let (as_of_sec, as_of_ms) = as_of_cutoff(&market.engine.zone, end, now_s);
    let window_start_sec = market.engine.zone.instant(dates[0].at(0, 0, 0, 0)).div_euclid(1_000_000);

    // 1. 解析目标钱包集合(自定义最多 50 个, 否则按 seed 自动选种)
    let mut target_list: Vec<String> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    fn push_addr(list: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str, cap: usize) -> bool {
        if list.len() >= cap {
            return false;
        }
        let t = raw.trim();
        if !is_address(t) {
            return false;
        }
        let low = t.to_ascii_lowercase();
        if seen.insert(low) {
            list.push(t.to_string());
            true
        } else {
            false
        }
    }

    let seed_used: String = if let Some(addrs) = custom_addrs {
        for a in addrs {
            push_addr(&mut target_list, &mut seen_keys, a, MAX_CLUSTER_WALLETS);
        }
        "custom".to_string()
    } else {
        seed.to_string()
    };

    let my_addresses = app.research.config().my_addresses;
    // 自动扫描模式(auto/top/predators/anomalies)排除用户已配置的自身地址，
    // 防止自身被动预挂钱包与持续吃单的毒流因同秒互成交被误聚为同一对敲操控集群
    if seed_used != "custom" && seed_used != "watchlist" {
        for my in &my_addresses {
            seen_keys.insert(my.to_ascii_lowercase());
        }
    }

    if target_list.is_empty() {
        match seed_used.as_str() {
            "custom" => {}
            "watchlist" => {
                for a in app.watchlist.addresses() {
                    if target_list.len() >= MAX_CLUSTER_WALLETS {
                        break;
                    }
                    push_addr(&mut target_list, &mut seen_keys, &a, MAX_CLUSTER_WALLETS);
                }
            }
            "anomalies" => {
                // Point-in-Time: SQL 侧严格限定 [window_start_sec, as_of_sec) 避免新报警挤掉历史窗口报警
                if let Ok(alerts) = app
                    .engine
                    .cache
                    .list_anomaly_alerts_window(None, Some(window_start_sec), Some(as_of_sec), 200)
                {
                    for a in alerts {
                        if target_list.len() >= 30 {
                            break;
                        }
                        push_addr(&mut target_list, &mut seen_keys, &a.address, 30);
                    }
                }
            }
            "predators" => {
                if let Some(pre) = precomputed_predators {
                    for addr in pre {
                        if target_list.len() >= 30 {
                            break;
                        }
                        push_addr(&mut target_list, &mut seen_keys, addr, 30);
                    }
                } else {
                    for my_addr in my_addresses.iter().take(5) {
                        if target_list.len() >= 30 {
                            break;
                        }
                        if let Ok(pred_val) = predators(app, market, Some(my_addr), end, days, false, 30) {
                            if let Some(rows) = pred_val.get("rows").and_then(Value::as_array) {
                                for r in rows {
                                    if target_list.len() >= 30 {
                                        break;
                                    }
                                    if r.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0) > 0 {
                                        if let Some(addr) = r.get("address").and_then(Value::as_str) {
                                            push_addr(&mut target_list, &mut seen_keys, addr, 30);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "auto" => {
                // 全面扩展候选池(最多 50 钱包, 零外网请求):
                // 纳入盈利前列 + 亏损前列(配合号/对敲输钱端) + 高量低盈/微亏活跃号 + 历史异常报警 + 亏损对手 + 本地一跳对手/资金邻居
                let mut totals: HashMap<String, (String, i64, i64, i64)> = HashMap::new(); // addr, pnl, vol, rounds
                for &day in &dates {
                    if let Ok(Some(found)) = market.engine.day_people(day, true) {
                        for row in found.rows.iter() {
                            let k = row.address.to_ascii_lowercase();
                            let e = totals.entry(k).or_insert_with(|| (row.address.clone(), 0, 0, 0));
                            e.1 += row.pnl;
                            e.2 += row.volume;
                            e.3 += row.rounds;
                        }
                    }
                }
                let all_traded_set: HashSet<String> = totals.keys().cloned().collect();
                let active: Vec<(String, i64, i64, i64)> = totals.into_values().filter(|x| x.3 >= 3).collect();
                // 1) 盈利前列 (14)
                let mut by_gain: Vec<&(String, i64, i64, i64)> = active.iter().filter(|x| x.1 > 0).collect();
                by_gain.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for x in by_gain.into_iter().take(14) {
                    push_addr(&mut target_list, &mut seen_keys, &x.0, MAX_CLUSTER_WALLETS);
                }
                // 2) 亏损前列 (10 — 专门捕获对敲与利益转移的配合亏损号)
                let mut by_loss: Vec<&(String, i64, i64, i64)> = active.iter().filter(|x| x.1 < 0).collect();
                by_loss.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                for x in by_loss.into_iter().take(10) {
                    push_addr(&mut target_list, &mut seen_keys, &x.0, MAX_CLUSTER_WALLETS);
                }
                // 3) 高成交额低盈利/微亏活跃号 (8 — 专门捕获拆仓与刷量配合号)
                let mut by_vol: Vec<&(String, i64, i64, i64)> = active.iter().collect();
                by_vol.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
                let mut vol_added = 0usize;
                for x in by_vol {
                    if vol_added >= 8 {
                        break;
                    }
                    if push_addr(&mut target_list, &mut seen_keys, &x.0, MAX_CLUSTER_WALLETS) {
                        vol_added += 1;
                    }
                }
                // 4) 历史异常报警(SQL 侧严格限定 [window_start_sec, as_of_sec), 最多补 6 个)
                if let Ok(alerts) = app
                    .engine
                    .cache
                    .list_anomaly_alerts_window(None, Some(window_start_sec), Some(as_of_sec), 200)
                {
                    let mut al_added = 0usize;
                    for a in alerts {
                        if al_added >= 6 {
                            break;
                        }
                        if push_addr(&mut target_list, &mut seen_keys, &a.address, MAX_CLUSTER_WALLETS) {
                            al_added += 1;
                        }
                    }
                }
                // 5) 我的亏损对手前列(最多补 4 个; 若调用方已预计算则直接复用，避免重复扫盘口与 pairs)
                if let Some(pre) = precomputed_predators {
                    let mut pr_added = 0usize;
                    for addr in pre {
                        if pr_added >= 4 {
                            break;
                        }
                        if push_addr(&mut target_list, &mut seen_keys, addr, MAX_CLUSTER_WALLETS) {
                            pr_added += 1;
                        }
                    }
                } else {
                    let mut pr_added = 0usize;
                    for my_addr in my_addresses.iter().take(5) {
                        if pr_added >= 4 {
                            break;
                        }
                        if let Ok(pred_val) = predators(app, market, Some(my_addr), end, days, false, 10) {
                            if let Some(rows) = pred_val.get("rows").and_then(Value::as_array) {
                                for r in rows {
                                    if pr_added >= 4 {
                                        break;
                                    }
                                    if r.get("gainFromMe").and_then(Value::as_i64).unwrap_or(0) > 0 {
                                        if let Some(addr) = r.get("address").and_then(Value::as_str) {
                                            if push_addr(&mut target_list, &mut seen_keys, addr, MAX_CLUSTER_WALLETS) {
                                                pr_added += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                // 6) 本地一跳扩展(1-hop): 从已入选钱包的本地资金缓存(< as_of_sec)中把有交易记录的直接转账对手(含 1~2 轮外围号)拉入候选池
                if target_list.len() < MAX_CLUSTER_WALLETS && !target_list.is_empty() {
                    let seed_lows: Vec<String> = target_list.iter().map(|a| a.to_ascii_lowercase()).collect();
                    if let Ok(fmap) = app.engine.cache.load_wallet_funding_batch(&seed_lows) {
                        let mut hop_peers: Vec<(f64, String)> = Vec::new();
                        for rec in fmap.values() {
                            for ev in parse_funding_events(rec) {
                                if ev.time <= 0 || ev.time >= as_of_sec || ev.is_exchange_hot {
                                    continue;
                                }
                                if all_traded_set.contains(&ev.peer) && !seen_keys.contains(&ev.peer) {
                                    hop_peers.push((ev.amount_usd, ev.peer));
                                }
                            }
                        }
                        hop_peers.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                        for (_, peer) in hop_peers {
                            if target_list.len() >= MAX_CLUSTER_WALLETS {
                                break;
                            }
                            push_addr(&mut target_list, &mut seen_keys, &peer, MAX_CLUSTER_WALLETS);
                        }
                    }
                }
            }
            _ => {
                // "top": 保留原入口兼容(盈利前 30 名, 至少参与 3 轮)
                let mut totals: HashMap<String, (String, i64, i64)> = HashMap::new();
                for &day in &dates {
                    if let Ok(Some(found)) = market.engine.day_people(day, true) {
                        for row in found.rows.iter() {
                            let k = row.address.to_ascii_lowercase();
                            let e = totals.entry(k).or_insert_with(|| (row.address.clone(), 0, 0));
                            e.1 += row.pnl;
                            e.2 += row.rounds;
                        }
                    }
                }
                let mut ranked: Vec<(String, i64)> = totals
                    .into_values()
                    .filter(|(_, pnl, r)| *r >= 3 && *pnl > 0)
                    .map(|(addr, pnl, _)| (addr, pnl))
                    .collect();
                ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (addr, _) in ranked.into_iter().take(30) {
                    push_addr(&mut target_list, &mut seen_keys, &addr, 30);
                }
            }
        }
    }

    let keys: Vec<String> = target_list.iter().map(|a| a.to_ascii_lowercase()).collect();
    if keys.len() < 2 {
        return Ok(json!({
            "series": market.series(),
            "marketLabel": market_label(market.series(), market.engine.interval),
            "start": dates.first().map(|d| d.to_string()),
            "end": end.to_string(),
            "asOf": as_of_sec,
            "days": days,
            "seed": seed_used,
            "scannedWallets": keys.len(),
            "clusterCount": 0,
            "strongEdgeCount": 0,
            "clusters": [],
            "pairs": [],
            "fundingCoverage": { "cached": 0, "ok": 0, "error": 0, "refreshed": 0, "excludedFuture": 0, "hasApiKey": app.anomaly.has_etherscan_key() },
            "note": "至少需要 2 个钱包才能进行 N×N 集群关联扫描。",
        }));
    }

    // 2. 一次性载入全部钱包的逐轮行为数据、首次交易时间(< as_of_ms)、本地已缓存对手方(含直接互成交明细)、以及链上外部充提记录(< as_of_sec)
    let mut wallets: Vec<ClusterWallet> = target_list
        .iter()
        .map(|s| ClusterWallet { spelling: s.clone(), ..Default::default() })
        .collect();
    let key_to_idx: HashMap<String, usize> = keys.iter().enumerate().map(|(i, k)| (k.clone(), i)).collect();

    for &day in &dates {
        if market.engine.day_info(day)?.settled == 0 {
            continue;
        }
        let found = market.engine.address_days(day, &keys)?;
        for (addr, rows) in found {
            let Some(&idx) = key_to_idx.get(&addr.to_ascii_lowercase()) else { continue };
            let w = &mut wallets[idx];
            for row in rows {
                if row.len() <= 1 + f::T_LAST {
                    continue;
                }
                let start = row[0];
                let vals = &row[1..];
                w.pnl += vals[f::PNL];
                w.volume += record_volume(vals);
                let t_act = start + vals[f::T_LAST];
                if t_act > w.last_active {
                    w.last_active = t_act;
                }
                let hr = market.engine.zone.hour_of(start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
                w.hours[hr] += 1;
                w.rounds.insert(
                    start,
                    ClusterRound {
                        side: net_exposure_side_lite(vals),
                        t_first: vals[f::T_FIRST],
                        t_last: vals[f::T_LAST],
                        buy_usd: record_buy(vals),
                        basis: record_basis(vals),
                        raw_rec: vals.to_vec(),
                    },
                );
            }
        }
    }

    // 读取本地已缓存对手方(零外网请求): 校验 basis 与轮次记录一致后再采信，防止陈旧 pairs 缓存误判对敲/利益转移
    for (idx, k) in keys.iter().enumerate() {
        let starts: Vec<i64> = wallets[idx].rounds.keys().copied().collect();
        if starts.is_empty() {
            continue;
        }
        if let Ok(pmap) = market.engine.cache.get_pairs(market.series(), k, &starts) {
            for (st, (ok, peers, basis)) in pmap {
                if !ok {
                    continue;
                }
                let Some(round) = wallets[idx].rounds.get(&st) else { continue };
                let basis_ok = match basis {
                    Some(ref b) => *b == round.basis,
                    None => legacy_matches(&peers, &round.raw_rec),
                };
                if !basis_ok {
                    continue;
                }
                wallets[idx].cached_pair_rounds.insert(st);
                for (peer, vals) in peers {
                    let pl = peer.to_ascii_lowercase();
                    if pl == *k {
                        continue;
                    }
                    wallets[idx].counterparties.insert(pl.clone());
                    if key_to_idx.contains_key(&pl) && vals.len() > p::T_LAST {
                        let usd = vals[p::TAKER_USD] + vals[p::MAKER_USD];
                        wallets[idx].direct_peers.entry(pl).or_default().insert(
                            st,
                            DirectRoundFill {
                                fills: vals[p::FILLS],
                                usd,
                                edge_self: vals[p::EDGE],
                                t_first: vals[p::T_FIRST],
                            },
                        );
                    }
                }
            }
        }
    }

    // Point-in-Time: 首次交易时间仅采信严格早于 as_of_ms 的记录
    let first_trades = app.engine.cache.get_first_trades_batch(&keys).unwrap_or_default();
    for (idx, k) in keys.iter().enumerate() {
        wallets[idx].first_trade_ms = first_trades.get(k).copied().filter(|&ms| ms > 0 && ms < as_of_ms);
    }

    // 读取链上外部充提记录(Phase 1 wallet_funding 表); 严格按 ev.time > 0 && ev.time < as_of_sec 截断, 杜绝未来转账给历史集群加分!
    let mut funding_map = app.engine.cache.load_wallet_funding_batch(&keys).unwrap_or_default();
    let mut refreshed_funding = 0usize;
    if fetch_funding && app.api.is_some() && app.anomaly.has_etherscan_key() {
        for k in &keys {
            if refreshed_funding >= MAX_FUNDING_REFRESH_PER_CALL {
                break;
            }
            let (rec, did_net) = app.anomaly.fetch_funding_if_needed(k, &[], now_s);
            if did_net {
                funding_map.insert(k.clone(), rec);
                refreshed_funding += 1;
            }
        }
    }

    let mut funding_ok = 0usize;
    let mut funding_err = 0usize;
    let mut total_funding_excluded_future = 0usize;
    let mut ext_peer_wallet_count: HashMap<String, usize> = HashMap::new();
    for (idx, k) in keys.iter().enumerate() {
        if let Some(rec) = funding_map.get(k) {
            let raw_evs = parse_funding_events(rec);
            let mut evs = Vec::with_capacity(raw_evs.len());
            let mut excl = 0usize;
            for ev in raw_evs {
                if ev.time > 0 && ev.time < as_of_sec {
                    evs.push(ev);
                } else {
                    excl += 1;
                }
            }
            total_funding_excluded_future += excl;
            wallets[idx].funding_excluded_future = excl;
            // Point-in-Time: 若该缓存是截止日之后抓取且截断后 0 条历史记录，视作截止日时无资金证据，
            // 严禁仅因未来存在转账缓存而改变历史回看中的 evidenceScore / priorityScore!
            if !evs.is_empty() || rec.fetched_at < as_of_sec {
                wallets[idx].funding_status = rec.status.clone();
                wallets[idx].funding_error = rec.error.clone();
                if rec.status == "ok" || rec.status == "partial" {
                    funding_ok += 1;
                } else if rec.status == "error" {
                    funding_err += 1;
                }
            }
            let mut uniq_peers: HashSet<String> = HashSet::new();
            for ev in &evs {
                uniq_peers.insert(ev.peer.clone());
            }
            for p_addr in uniq_peers {
                *ext_peer_wallet_count.entry(p_addr).or_insert(0) += 1;
            }
            wallets[idx].funding_events = evs;
        }
    }

    // 3. N×N 全对关联矩阵分析(融合同向协同、反向同步+直接互成交对敲、利益单向转移、轮换、以及 Point-in-Time 资金关联)
    let interval = market.engine.interval.max(1);
    let n = wallets.len();
    let mut edges: Vec<PairEdge> = Vec::new();
    for i in 0..n {
        for j in (i + 1)..n {
            let wa = &wallets[i];
            let wb = &wallets[j];
            let ka = &keys[i];
            let kb = &keys[j];

            // --- A. 行为维度(严格拆开同向同步 vs 反向同步, 并核算直接互成交与单向利益转移) ---
            let (mut overlap, mut dir_overlap, mut same_side, mut opp_side) = (0usize, 0usize, 0usize, 0usize);
            let (mut sync15_same, mut sync_both15_same) = (0usize, 0usize);
            let (mut sync15_opp, mut sync5_opp) = (0usize, 0usize);
            let (mut sync15_any, mut sync_last15_any, mut sync_both15_any) = (0usize, 0usize, 0usize);
            let mut direct_cached_rounds = 0usize;
            let mut size_ratios: Vec<f64> = Vec::new();
            let mut log_ratios: Vec<f64> = Vec::new();
            let mut synced_round_samples: Vec<(i64, i64, i64, &'static str)> = Vec::new(); // (start, t_a, t_b, kind)

            for (&st, ra) in &wa.rounds {
                if let Some(rb) = wb.rounds.get(&st) {
                    overlap += 1;
                    if wa.cached_pair_rounds.contains(&st) || wb.cached_pair_rounds.contains(&st) {
                        direct_cached_rounds += 1;
                    }
                    let dt_first = (ra.t_first - rb.t_first).abs();
                    let dt_last = (ra.t_last - rb.t_last).abs();
                    let c_first = dt_first <= 15;
                    let c_last = dt_last <= 15;
                    if c_first {
                        sync15_any += 1;
                    }
                    if c_last {
                        sync_last15_any += 1;
                    }
                    if c_first && c_last {
                        sync_both15_any += 1;
                    }
                    if let (Some(sa), Some(sb)) = (ra.side, rb.side) {
                        dir_overlap += 1;
                        if sa == sb {
                            same_side += 1;
                            if c_first {
                                sync15_same += 1;
                            }
                            if c_first && c_last {
                                sync_both15_same += 1;
                            }
                            if c_first {
                                synced_round_samples.push((st, ra.t_first, rb.t_first, "same_sync"));
                            }
                        } else {
                            opp_side += 1;
                            if c_first {
                                sync15_opp += 1;
                                synced_round_samples.push((st, ra.t_first, rb.t_first, "opp_sync"));
                            }
                            if dt_first <= 5 {
                                sync5_opp += 1;
                            }
                        }
                    } else if c_first {
                        synced_round_samples.push((st, ra.t_first, rb.t_first, "sync"));
                    }
                    if ra.buy_usd > 0 && rb.buy_usd > 0 {
                        let ratio = rb.buy_usd as f64 / ra.buy_usd as f64;
                        size_ratios.push(ratio);
                        log_ratios.push(ratio.ln());
                    }
                }
            }

            // 合并本地 pairs 缓存里的直接互成交(按轮次去重, 避免 A/B 两侧缓存重复计数)
            let mut direct_by_round: BTreeMap<i64, (i64, i64, i64, i64)> = BTreeMap::new(); // st -> (fills, usd, edge_a, t_first)
            if let Some(ma) = wa.direct_peers.get(kb) {
                for (&st, d) in ma {
                    direct_by_round.insert(st, (d.fills, d.usd, d.edge_self, d.t_first));
                }
            }
            if let Some(mb) = wb.direct_peers.get(ka) {
                for (&st, d) in mb {
                    direct_by_round.entry(st).or_insert((d.fills, d.usd, -d.edge_self, d.t_first));
                }
            }
            let direct_rounds = direct_by_round.len();
            let mut direct_fills = 0i64;
            let mut direct_usd = 0i64;
            let mut direct_net_edge_a = 0i64;
            let mut direct_a_wins = 0usize;
            let mut direct_b_wins = 0usize;
            for (&st, &(fl, usd, edge_a, t_first)) in &direct_by_round {
                direct_fills += fl;
                direct_usd += usd;
                direct_net_edge_a += edge_a;
                if edge_a > 0 {
                    direct_a_wins += 1;
                } else if edge_a < 0 {
                    direct_b_wins += 1;
                }
                if !synced_round_samples.iter().any(|x| x.0 == st) {
                    synced_round_samples.push((st, t_first, t_first, "direct_trade"));
                }
            }

            let union_cnt = wa.rounds.len() + wb.rounds.len() - overlap;
            let jaccard = if union_cnt > 0 { overlap as f64 / union_cnt as f64 } else { 0.0 };
            let same_rate = if dir_overlap > 0 { same_side as f64 / dir_overlap as f64 } else { 0.0 };
            let opp_rate = if dir_overlap > 0 { opp_side as f64 / dir_overlap as f64 } else { 0.0 };
            let sync15_same_rate = if same_side > 0 {
                sync15_same as f64 / same_side as f64
            } else if overlap > 0 {
                sync15_any as f64 / overlap as f64
            } else {
                0.0
            };
            let sync_both_same_rate = if same_side > 0 {
                sync_both15_same as f64 / same_side as f64
            } else if overlap > 0 {
                sync_both15_any as f64 / overlap as f64
            } else {
                0.0
            };
            let size_ratio_samples = size_ratios.len();
            let med_ratio = quantiles_f64(size_ratios).map(|(m, _)| (m * 100.0).round() / 100.0);
            let rel_iqr = quantiles_f64(log_ratios).map(|(_, liqr)| (liqr * 1000.0).round() / 1000.0);

            let mut adj_switches = 0usize;
            if overlap <= 2 && wa.rounds.len() >= 3 && wb.rounds.len() >= 3 {
                for &st in wa.rounds.keys() {
                    if wb.rounds.contains_key(&st) {
                        continue;
                    }
                    if wb.rounds.contains_key(&(st + interval)) && !wa.rounds.contains_key(&(st + interval)) {
                        adj_switches += 1;
                    }
                    if wb.rounds.contains_key(&(st - interval)) && !wa.rounds.contains_key(&(st - interval)) {
                        adj_switches += 1;
                    }
                }
            }
            let h_cos = cosine_24(&wa.hours, &wb.hours);
            let shared_cp = if !wa.counterparties.is_empty() && !wb.counterparties.is_empty() {
                wa.counterparties.intersection(&wb.counterparties).count()
            } else {
                0
            };

            // --- B. 链上资金维度(已全部按 < as_of_sec 截断, 双向合并去重避免因钱包顺序丢转账) ---
            let mut direct_transfers: Vec<Value> = Vec::new();
            let mut seen_dt: HashSet<(String, String, i64, i64)> = HashSet::new();
            let mut push_dt = |from_sp: &str, to_sp: &str, amount_usd: f64, time: i64| {
                let cents = (amount_usd * 100.0).round() as i64;
                let key = (from_sp.to_ascii_lowercase(), to_sp.to_ascii_lowercase(), time, cents);
                if seen_dt.insert(key) {
                    direct_transfers.push(json!({
                        "from": from_sp,
                        "to": to_sp,
                        "amountUsd": cents as f64 / 100.0,
                        "time": time,
                    }));
                }
            };
            for ev in &wa.funding_events {
                if ev.peer == *kb {
                    let (from_sp, to_sp) = if ev.direction == "out" {
                        (wa.spelling.as_str(), wb.spelling.as_str())
                    } else {
                        (wb.spelling.as_str(), wa.spelling.as_str())
                    };
                    push_dt(from_sp, to_sp, ev.amount_usd, ev.time);
                }
            }
            for ev in &wb.funding_events {
                if ev.peer == *ka {
                    let (from_sp, to_sp) = if ev.direction == "out" {
                        (wb.spelling.as_str(), wa.spelling.as_str())
                    } else {
                        (wa.spelling.as_str(), wb.spelling.as_str())
                    };
                    push_dt(from_sp, to_sp, ev.amount_usd, ev.time);
                }
            }

            let is_private_peer = |ev: &FundingEvent| -> bool {
                !ev.is_exchange_hot
                    && ev.peer != *ka
                    && ev.peer != *kb
                    && ext_peer_wallet_count.get(&ev.peer).copied().unwrap_or(0) <= 10
            };
            let in_a: HashSet<&str> = wa.funding_events.iter().filter(|e| e.direction == "in" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let in_b: HashSet<&str> = wb.funding_events.iter().filter(|e| e.direction == "in" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let shared_in: Vec<String> = in_a.intersection(&in_b).map(|s| (*s).to_string()).collect();

            let out_a: HashSet<&str> = wa.funding_events.iter().filter(|e| e.direction == "out" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let out_b: HashSet<&str> = wb.funding_events.iter().filter(|e| e.direction == "out" && is_private_peer(e)).map(|e| e.peer.as_str()).collect();
            let shared_out: Vec<String> = out_a.intersection(&out_b).map(|s| (*s).to_string()).collect();

            // 充提时间同步匹配(同方向且时间差 <= 300s, 一对一贪心去重)
            let mut synced_gaps: Vec<i64> = Vec::new();
            let mut used_b: HashSet<usize> = HashSet::new();
            for ea in &wa.funding_events {
                if ea.time <= 0 {
                    continue;
                }
                let mut best_match: Option<(usize, i64)> = None;
                for (bi, eb) in wb.funding_events.iter().enumerate() {
                    if used_b.contains(&bi) || eb.time <= 0 || ea.direction != eb.direction {
                        continue;
                    }
                    let dt = (ea.time - eb.time).abs();
                    if dt <= FUNDING_SYNC_WINDOW_SEC && best_match.is_none_or(|(_, prev)| dt < prev) {
                        best_match = Some((bi, dt));
                    }
                }
                if let Some((bi, dt)) = best_match {
                    used_b.insert(bi);
                    synced_gaps.push(dt);
                }
            }
            synced_gaps.sort_unstable();

            let creation_gap_hours = match (wa.first_trade_ms, wb.first_trade_ms) {
                (Some(fa), Some(fb)) => Some((fa - fb).abs() as f64 / 3_600_000.0),
                _ => None,
            };

            // --- C. 三维正交打分: 关联程度(link_score) / 异常交易行为(behavior_score) / 证据完整度(evidence_score) ---
            let mut link_score: u32 = 0;
            let mut behavior_score: u32 = 0;
            let mut tags: Vec<&'static str> = Vec::new();
            let mut signal_codes: Vec<&'static str> = Vec::new();

            // 1) 关联程度分(资金/建号/作息/共同对手)
            if !direct_transfers.is_empty() {
                link_score += 48;
                tags.push("资金直转");
                signal_codes.push("funding_direct");
            }
            if !shared_in.is_empty() {
                link_score += if shared_in.len() >= 2 { 45 } else { 35 };
                tags.push("共用私人入金源");
                signal_codes.push("funding_shared_in");
            }
            if !shared_out.is_empty() {
                link_score += if shared_out.len() >= 2 { 45 } else { 35 };
                tags.push("共用私人归集");
                signal_codes.push("funding_shared_out");
            }
            if synced_gaps.len() >= 3 {
                link_score += 42;
                tags.push("充提时间同步");
                signal_codes.push("funding_sync");
            } else if synced_gaps.len() == 2 {
                link_score += 32;
                tags.push("充提时间同步");
                signal_codes.push("funding_sync");
            } else if synced_gaps.len() == 1 && synced_gaps[0] <= 120 {
                link_score += 18;
                tags.push("充提时间同步");
                signal_codes.push("funding_sync");
            }
            if creation_gap_hours.is_some_and(|h| h <= 24.0) {
                link_score += 10;
                tags.push("建号时间接近");
            }
            if shared_cp >= 2 {
                link_score += 8;
                tags.push("共同对手方");
            }

            // 2) 异常交易行为分(对敲 / 利益单向转移 / 强协同 / 固定倍仓 / 轮换)
            let reverse_sync = dir_overlap >= 3
                && opp_rate >= 0.70
                && ((opp_side > 0 && sync15_opp * 100 >= opp_side * 40) || sync5_opp >= 2);
            let wash_confirmed = reverse_sync && (direct_rounds >= 2 || (direct_rounds >= 1 && jaccard >= 0.50));
            // 未缓存对手明细的反向同步必须满足高重合 + 5秒紧同步 + 接近等额仓位(对称比例 0.70~1.43x 且低波动)，防止常规多笔做市商被误聚
            let opp_sync_unverified = reverse_sync
                && direct_rounds == 0
                && direct_cached_rounds < 3
                && dir_overlap >= 4
                && sync5_opp >= 3
                && jaccard >= 0.65
                && med_ratio.is_some_and(|m| m > 0.0 && m.ln().abs() <= 0.357)
                && rel_iqr.is_some_and(|iqr| iqr <= 0.25);
            let repeat_direct = direct_rounds >= 3 && direct_usd >= 300_000_000;
            let decided_direct = direct_a_wins + direct_b_wins;
            let one_way_rate = if decided_direct > 0 {
                direct_a_wins.max(direct_b_wins) as f64 / decided_direct as f64
            } else {
                0.0
            };
            let one_way_transfer = direct_rounds >= 4 && direct_net_edge_a.abs() >= 200_000_000 && one_way_rate >= 0.80;

            if wash_confirmed {
                behavior_score += 58;
                if direct_rounds >= 5 {
                    behavior_score += 14;
                }
                tags.push("反向同步直接对敲");
                signal_codes.push("wash_direct");
            } else if repeat_direct {
                behavior_score += 38;
                tags.push("高频直接互成交");
                signal_codes.push("wash_direct");
            } else if opp_sync_unverified {
                behavior_score += 24;
                tags.push("反向同步(待补对手缓存)");
                signal_codes.push("opp_sync_pending");
            }
            if one_way_transfer {
                behavior_score += 40;
                tags.push("利益单向转移");
                signal_codes.push("one_way_transfer");
            }

            let same_dir_ok = dir_overlap == 0 || same_rate >= 0.70;
            let sync_both_cnt = if same_side > 0 { sync_both15_same } else { sync_both15_any };
            let sync_first_cnt = if same_side > 0 { sync15_same } else { sync15_any };
            if overlap >= 3 && sync_both_cnt >= 3 && sync_both_same_rate >= 0.50 && same_dir_ok {
                behavior_score += 36;
                tags.push("首尾双同步");
                signal_codes.push("coord_sync");
            } else if overlap >= 3 && sync_first_cnt >= 3 && sync15_same_rate >= 0.55 && same_dir_ok {
                behavior_score += 28;
                tags.push("首笔同步");
                signal_codes.push("coord_sync");
            }
            if overlap >= 5 && jaccard >= 0.50 && same_dir_ok {
                behavior_score += 16;
                tags.push("场次高度重合");
                signal_codes.push("coord_overlap");
            }
            if size_ratio_samples >= 4
                && med_ratio.is_some_and(|m| m > 0.0)
                && rel_iqr.is_some_and(|liqr| liqr <= 0.22)
                && same_dir_ok
            {
                behavior_score += 14;
                tags.push("固定仓位倍数");
                signal_codes.push("coord_size");
            }
            if adj_switches >= 4 && h_cos >= 0.72 {
                behavior_score += 38;
                tags.push("相邻场次轮换");
                signal_codes.push("rotation");
            }

            let link_score = link_score.min(100);
            let behavior_score = behavior_score.min(100);

            // 3) 证据完整度分(资金缓存 + 对手方缓存 + 交易样本深度)
            let mut evidence_score: u32 = 0;
            let fa_ok = matches!(wa.funding_status.as_str(), "ok" | "partial");
            let fb_ok = matches!(wb.funding_status.as_str(), "ok" | "partial");
            if fa_ok && fb_ok {
                evidence_score += 35;
            } else if fa_ok || fb_ok {
                evidence_score += 18;
            }
            if direct_cached_rounds >= 3 || direct_rounds >= 2 {
                evidence_score += 35;
            } else if direct_cached_rounds >= 1 {
                evidence_score += 18;
            }
            let min_r = wa.rounds.len().min(wb.rounds.len());
            if overlap >= 5 || min_r >= 8 {
                evidence_score += 30;
            } else if overlap >= 3 || min_r >= 4 {
                evidence_score += 18;
            } else if overlap >= 1 {
                evidence_score += 8;
            }
            let evidence_score = evidence_score.min(100);

            // 准入门槛: 综合关联/行为分 >= 38(保持对孤立 3 轮偶发同步的严格防误聚门槛), 或强等额反向紧同步(待补缓存)
            let raw_score = (link_score + behavior_score).min(100);
            let strong_opp_pending = opp_sync_unverified && sync5_opp >= 4 && jaccard >= 0.75;
            if raw_score < 38 && !strong_opp_pending {
                continue;
            }

            // 复核优先级: 严禁把「仅资金关联、0 异常交易」误报成重点复核!
            let priority = if behavior_score >= 45 || (behavior_score >= 30 && link_score >= 45) {
                "high"
            } else if opp_sync_unverified || (behavior_score >= 20 && evidence_score < 60) {
                "needs_data"
            } else if behavior_score >= 34 {
                "high"
            } else {
                "low"
            };
            let priority_label = priority_label_of(priority);

            let link_confidence = if link_score >= 70 {
                "very_high"
            } else if link_score >= 45 {
                "high"
            } else if link_score >= 20 {
                "medium"
            } else {
                "low"
            };
            // 向后兼容 confidence: 仅当同时具备异常交易行为或行为本身极强时才标极高置信度; 纯资金关联标低优先关联
            let (confidence, confidence_label) = if behavior_score > 0 && raw_score >= 70 {
                ("very_high", "极高置信度")
            } else if (behavior_score > 0 && raw_score >= 52) || behavior_score >= 45 {
                ("high", "高置信度")
            } else if behavior_score == 0 && link_score >= 70 {
                ("link_only", "强资金关联(无异常交易)")
            } else {
                ("medium", "中置信度")
            };

            synced_round_samples.sort_unstable_by_key(|a| Reverse(a.0));
            let sample_rounds: Vec<Value> = synced_round_samples
                .into_iter()
                .take(8)
                .map(|(st, ta, tb, kind)| {
                    let direct_info = direct_by_round.get(&st);
                    json!({
                        "start": st,
                        "tA": ta,
                        "tB": tb,
                        "gapSec": (ta - tb).abs(),
                        "kind": kind,
                        "directFills": direct_info.map(|x| x.0).unwrap_or(0),
                        "directUsd": direct_info.map(|x| x.1).unwrap_or(0),
                        "directEdgeA": direct_info.map(|x| x.2).unwrap_or(0),
                    })
                })
                .collect();

            edges.push(PairEdge {
                a_idx: i,
                b_idx: j,
                score: raw_score,
                link_score,
                behavior_score,
                evidence_score,
                priority,
                priority_label,
                confidence,
                confidence_label,
                link_confidence,
                tags,
                signal_codes,
                overlap,
                jaccard,
                same_side,
                opp_side,
                dir_overlap,
                sync15: sync15_any,
                sync_last15: sync_last15_any,
                sync_both15: sync_both15_any,
                sync15_opp,
                sync5_opp,
                adjacent_switches: adj_switches,
                hour_cosine: h_cos,
                median_size_ratio: med_ratio,
                iqr_size_ratio: rel_iqr,
                shared_counterparties: shared_cp,
                direct_rounds,
                direct_cached_rounds,
                direct_fills,
                direct_usd,
                direct_net_edge_a,
                direct_a_wins,
                direct_b_wins,
                sample_rounds,
                direct_transfers,
                shared_in_peers: shared_in,
                shared_out_peers: shared_out,
                synced_funding_gaps: synced_gaps,
                creation_gap_hours,
            });
        }
    }
    edges.sort_unstable_by(|a, b| {
        priority_rank(b.priority)
            .cmp(&priority_rank(a.priority))
            .then_with(|| b.behavior_score.cmp(&a.behavior_score))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| b.overlap.cmp(&a.overlap))
    });

    // 4. 并查集(Union-Find)归并为连通分量集群, 并在集群内区分「核心成员」与「外围成员」
    let mut parent: Vec<usize> = (0..n).collect();
    for e in &edges {
        uf_union(&mut parent, e.a_idx, e.b_idx);
    }
    let mut comp_members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let root = uf_find(&mut parent, i);
        comp_members.entry(root).or_default().push(i);
    }

    let names_map = app.names_limited(&keys, RESEARCH_NAME_FETCH).unwrap_or_default();
    let remarks_map = app.remarks.get();
    let watch_set: HashSet<String> = app.watchlist.addresses().into_iter().map(|s| s.to_ascii_lowercase()).collect();

    let edge_to_json = |e: &PairEdge| -> Value {
        let wa = &wallets[e.a_idx];
        let wb = &wallets[e.b_idx];
        let ka = &keys[e.a_idx];
        let kb = &keys[e.b_idx];
        let a_name = remarks_map.get(ka).or_else(|| names_map.get(ka)).cloned();
        let b_name = remarks_map.get(kb).or_else(|| names_map.get(kb)).cloned();
        let short_disp = |name: &Option<String>, addr: &str| -> String {
            if let Some(n) = name {
                if !n.is_empty() {
                    return n.clone();
                }
            }
            if addr.len() > 12 {
                format!("{}…{}", &addr[..6], &addr[addr.len() - 4..])
            } else {
                addr.to_string()
            }
        };
        let pair_label = format!("{} ↔ {}", short_disp(&a_name, &wa.spelling), short_disp(&b_name, &wb.spelling));
        let enriched_samples: Vec<Value> = e
            .sample_rounds
            .iter()
            .map(|sr| {
                let mut cloned = sr.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    obj.insert("pairLabel".to_string(), Value::String(pair_label.clone()));
                }
                cloned
            })
            .collect();
        json!({
            "a": wa.spelling,
            "aName": a_name,
            "b": wb.spelling,
            "bName": b_name,
            "score": e.score,
            "linkScore": e.link_score,
            "behaviorScore": e.behavior_score,
            "evidenceScore": e.evidence_score,
            "priority": e.priority,
            "priorityLabel": e.priority_label,
            "confidence": e.confidence,
            "confidenceLabel": e.confidence_label,
            "linkConfidence": e.link_confidence,
            "tags": e.tags,
            "signalCodes": e.signal_codes,
            "overlap": e.overlap,
            "jaccard": (e.jaccard * 1000.0).round() / 1000.0,
            "sameSide": e.same_side,
            "oppSide": e.opp_side,
            "dirOverlap": e.dir_overlap,
            "sync15": e.sync15,
            "syncLast15": e.sync_last15,
            "syncBoth15": e.sync_both15,
            "sync15Opp": e.sync15_opp,
            "sync5Opp": e.sync5_opp,
            "adjacentSwitches": e.adjacent_switches,
            "hourCosine": (e.hour_cosine * 1000.0).round() / 1000.0,
            "medianSizeRatio": e.median_size_ratio,
            "iqrSizeRatio": e.iqr_size_ratio,
            "sharedCounterparties": e.shared_counterparties,
            "directTrade": {
                "rounds": e.direct_rounds,
                "cachedRounds": e.direct_cached_rounds,
                "fills": e.direct_fills,
                "usd": e.direct_usd,
                "netEdgeA": e.direct_net_edge_a,
                "aWins": e.direct_a_wins,
                "bWins": e.direct_b_wins,
            },
            "sampleRounds": enriched_samples,
            "funding": {
                "directTransfers": e.direct_transfers,
                "sharedInPeers": e.shared_in_peers,
                "sharedOutPeers": e.shared_out_peers,
                "syncedGapsSec": e.synced_funding_gaps,
                "creationGapHours": e.creation_gap_hours.map(|h| (h * 10.0).round() / 10.0),
            }
        })
    };

    struct ClusterOut {
        priority_rank: u8,
        max_behavior_score: u32,
        max_score: u32,
        member_count: usize,
        combined_pnl: i64,
        val: Value,
    }
    let mut cluster_list: Vec<ClusterOut> = Vec::new();
    for (root, mut members) in comp_members {
        if members.len() < 2 {
            continue;
        }
        let comp_edges: Vec<&PairEdge> = edges.iter().filter(|e| uf_find(&mut parent, e.a_idx) == root).collect();
        let max_score = comp_edges.iter().map(|e| e.score).max().unwrap_or(0);
        let max_link_score = comp_edges.iter().map(|e| e.link_score).max().unwrap_or(0);
        let max_behavior_score = comp_edges.iter().map(|e| e.behavior_score).max().unwrap_or(0);
        let avg_evidence_score = if comp_edges.is_empty() {
            0
        } else {
            (comp_edges.iter().map(|e| e.evidence_score as usize).sum::<usize>() / comp_edges.len()) as u32
        };
        let avg_score = if comp_edges.is_empty() {
            0
        } else {
            comp_edges.iter().map(|e| e.score as usize).sum::<usize>() / comp_edges.len()
        };

        // 确定集群的核心边与核心成员(避免 A←95→B←39→C 把弱外围成员 C 错判为核心高危成员)
        let has_behavior_edge = comp_edges.iter().any(|e| e.behavior_score > 0);
        let mut core_nodes: HashSet<usize> = HashSet::new();
        for e in &comp_edges {
            let is_core_edge = if has_behavior_edge {
                e.priority == "high" || e.behavior_score >= 35 || (e.behavior_score > 0 && e.score >= 65)
            } else {
                e.link_score >= 60
            };
            if is_core_edge {
                core_nodes.insert(e.a_idx);
                core_nodes.insert(e.b_idx);
            }
        }
        if core_nodes.is_empty() {
            if let Some(best_e) = comp_edges.first() {
                core_nodes.insert(best_e.a_idx);
                core_nodes.insert(best_e.b_idx);
            }
        }

        // 从核心成员出发做 BFS 计算每个成员到核心的最短跳数(区分核心 / 直连外围 / 间接外围)
        let mut adj_map: HashMap<usize, Vec<usize>> = HashMap::new();
        for e in &comp_edges {
            adj_map.entry(e.a_idx).or_default().push(e.b_idx);
            adj_map.entry(e.b_idx).or_default().push(e.a_idx);
        }
        let mut hops: HashMap<usize, usize> = HashMap::new();
        let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
        for &c in &core_nodes {
            hops.insert(c, 0);
            queue.push_back(c);
        }
        while let Some(u) = queue.pop_front() {
            let d = hops[&u];
            if let Some(nbs) = adj_map.get(&u) {
                for &v in nbs {
                    if let std::collections::hash_map::Entry::Vacant(e) = hops.entry(v) {
                        e.insert(d + 1);
                        queue.push_back(v);
                    }
                }
            }
        }

        // 每个成员的独立证据强度与自身参与标签
        let mut member_best: HashMap<usize, (u32, u32, u32, Vec<&'static str>)> = HashMap::new();
        for &m_idx in &members {
            let mut m_score = 0u32;
            let mut m_link = 0u32;
            let mut m_beh = 0u32;
            let mut m_tags_set: HashSet<&'static str> = HashSet::new();
            let mut m_tags: Vec<&'static str> = Vec::new();
            for e in &comp_edges {
                if e.a_idx == m_idx || e.b_idx == m_idx {
                    m_score = m_score.max(e.score);
                    m_link = m_link.max(e.link_score);
                    m_beh = m_beh.max(e.behavior_score);
                    for &t in &e.tags {
                        if m_tags_set.insert(t) {
                            m_tags.push(t);
                        }
                    }
                }
            }
            member_best.insert(m_idx, (m_score, m_link, m_beh, m_tags));
        }

        // 成员排序: 核心成员优先 -> 自身异常行为分高优先 -> 区间净盈亏高优先
        members.sort_unstable_by(|&a, &b| {
            let ca = core_nodes.contains(&a);
            let cb = core_nodes.contains(&b);
            let ba = member_best.get(&a).map(|x| x.2).unwrap_or(0);
            let bb = member_best.get(&b).map(|x| x.2).unwrap_or(0);
            cb.cmp(&ca)
                .then_with(|| bb.cmp(&ba))
                .then_with(|| wallets[b].pnl.cmp(&wallets[a].pnl))
                // 都一样的按地址排: 不然每次请求的先后(连同线索标题里列的头两个钱包)都可能不一样
                .then_with(|| keys[a].cmp(&keys[b]))
        });

        let clu_priority = if comp_edges.iter().any(|e| e.priority == "high") {
            "high"
        } else if comp_edges.iter().any(|e| e.priority == "needs_data") {
            "needs_data"
        } else {
            "low"
        };
        let clu_priority_label = priority_label_of(clu_priority);
        let (conf, conf_label) = if max_behavior_score > 0 && max_score >= 70 {
            ("very_high", "极高置信度")
        } else if (max_behavior_score > 0 && max_score >= 52) || max_behavior_score >= 45 {
            ("high", "高置信度")
        } else if max_behavior_score == 0 && max_link_score >= 70 {
            ("link_only", "强资金关联(无异常交易)")
        } else {
            ("medium", "中置信度")
        };

        let mut combined_pnl = 0i64;
        let mut combined_gain = 0i64;
        let mut combined_loss = 0i64;
        let mut combined_vol = 0i64;
        let mut combined_rounds = 0usize;
        let mut last_active = 0i64;
        let mut core_count = 0usize;
        let mut peripheral_count = 0usize;
        let mut member_vals: Vec<Value> = Vec::with_capacity(members.len());
        for &m_idx in &members {
            let w = &wallets[m_idx];
            let k = &keys[m_idx];
            combined_pnl += w.pnl;
            if w.pnl > 0 {
                combined_gain += w.pnl;
            } else if w.pnl < 0 {
                combined_loss += w.pnl;
            }
            combined_vol += w.volume;
            combined_rounds += w.rounds.len();
            if w.last_active > last_active {
                last_active = w.last_active;
            }
            let is_core = has_behavior_edge && core_nodes.contains(&m_idx);
            if is_core {
                core_count += 1;
            } else if has_behavior_edge {
                peripheral_count += 1;
            }
            let hop = hops.get(&m_idx).copied().unwrap_or(1);
            let link_type = if !has_behavior_edge {
                "link_only"
            } else if is_core {
                "core"
            } else if hop <= 1 {
                "direct_to_core"
            } else {
                "indirect"
            };
            let (role_str, role_lbl) = if !has_behavior_edge {
                ("link_only", "资金关联成员")
            } else if is_core {
                ("core", "核心成员")
            } else {
                ("peripheral", "外围成员")
            };
            let (ms, ml, mb, mtags) = member_best
                .get(&m_idx)
                .map(|x| (x.0, x.1, x.2, x.3.clone()))
                .unwrap_or_default();
            member_vals.push(json!({
                "address": w.spelling,
                "name": names_map.get(k).cloned(),
                "remark": remarks_map.get(k).cloned(),
                "watched": watch_set.contains(k),
                "role": role_str,
                "roleLabel": role_lbl,
                "linkType": link_type,
                "hopsFromCore": hop,
                "maxPairScore": ms,
                "maxLinkScore": ml,
                "maxBehaviorScore": mb,
                "memberEvidence": mtags,
                "pnl": w.pnl,
                "volume": w.volume,
                "rounds": w.rounds.len(),
                "lastActive": w.last_active,
                "firstTradeMs": w.first_trade_ms,
                "fundingStatus": w.funding_status,
                "fundingCount": w.funding_events.len(),
                "fundingExcludedFuture": w.funding_excluded_future,
            }));
        }

        // 去重汇总证据标签与信号代码，按证据强度优先排序资金高亮（直转 > 共入金 > 共归集 > 充提同步）
        let mut tag_set: HashSet<&'static str> = HashSet::new();
        let mut evidence_tags: Vec<&'static str> = Vec::new();
        let mut code_set: HashSet<&'static str> = HashSet::new();
        let mut signal_codes: Vec<&'static str> = Vec::new();
        let mut funding_highlights_weighted: Vec<(u8, String)> = Vec::new();
        for e in &comp_edges {
            for &t in &e.tags {
                if tag_set.insert(t) {
                    evidence_tags.push(t);
                }
            }
            for &c in &e.signal_codes {
                if code_set.insert(c) {
                    signal_codes.push(c);
                }
            }
            if !e.direct_transfers.is_empty() {
                let total_usd: f64 = e
                    .direct_transfers
                    .iter()
                    .filter_map(|v| v.get("amountUsd").and_then(Value::as_f64))
                    .sum();
                let txt = if total_usd >= 1.0 {
                    format!("钱包间直接转账 {} 笔（${:.0}）", e.direct_transfers.len(), total_usd)
                } else {
                    format!("钱包间直接转账 {} 笔", e.direct_transfers.len())
                };
                funding_highlights_weighted.push((0, txt));
            }
            if !e.shared_in_peers.is_empty() {
                funding_highlights_weighted.push((1, format!("共用 {} 个私人入金来源", e.shared_in_peers.len())));
            }
            if !e.shared_out_peers.is_empty() {
                funding_highlights_weighted.push((2, format!("共用 {} 个私人归集地址", e.shared_out_peers.len())));
            }
            if !e.synced_funding_gaps.is_empty() {
                let gaps_txt: Vec<String> = e.synced_funding_gaps.iter().take(6).map(|g| format!("{g}s")).collect();
                funding_highlights_weighted.push((
                    3,
                    format!("充提时间同步 {} 次（间隔 {}）", e.synced_funding_gaps.len(), gaps_txt.join(" / ")),
                ));
            }
        }
        funding_highlights_weighted.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        funding_highlights_weighted.dedup_by(|a, b| a.1 == b.1);
        let funding_highlights: Vec<String> = funding_highlights_weighted.into_iter().map(|(_, s)| s).collect();

        let member_addrs: Vec<String> = members.iter().map(|&idx| wallets[idx].spelling.clone()).collect();
        let canon_id = canonical_review_id("cluster", &member_addrs);
        let pair_vals: Vec<Value> = comp_edges.iter().map(|e| edge_to_json(e)).collect();
        cluster_list.push(ClusterOut {
            priority_rank: priority_rank(clu_priority),
            max_behavior_score,
            max_score,
            member_count: members.len(),
            combined_pnl,
            val: json!({
                "canonicalId": canon_id,
                "priority": clu_priority,
                "priorityLabel": clu_priority_label,
                "confidence": conf,
                "confidenceLabel": conf_label,
                "maxScore": max_score,
                "avgScore": avg_score,
                "linkScore": max_link_score,
                "behaviorScore": max_behavior_score,
                "evidenceScore": avg_evidence_score,
                "memberCount": members.len(),
                "coreCount": core_count,
                "peripheralCount": peripheral_count,
                "edgeCount": comp_edges.len(),
                "combinedPnl": combined_pnl,
                "combinedGain": combined_gain,
                "combinedLoss": combined_loss,
                "combinedVolume": combined_vol,
                "combinedRounds": combined_rounds,
                "lastActive": last_active,
                "evidenceTags": evidence_tags,
                "signalCodes": signal_codes,
                "fundingHighlights": funding_highlights,
                "members": member_vals,
                "pairs": pair_vals,
            }),
        });
    }
    cluster_list.sort_unstable_by(|a, b| {
        b.priority_rank
            .cmp(&a.priority_rank)
            .then_with(|| b.max_behavior_score.cmp(&a.max_behavior_score))
            .then_with(|| b.max_score.cmp(&a.max_score))
            .then_with(|| b.member_count.cmp(&a.member_count))
            .then_with(|| b.combined_pnl.cmp(&a.combined_pnl))
    });
    let final_clusters: Vec<Value> = cluster_list
        .into_iter()
        .enumerate()
        .map(|(i, mut c)| {
            if let Some(map) = c.val.as_object_mut() {
                map.insert("id".into(), json!(format!("C{}", i + 1)));
            }
            c.val
        })
        .collect();

    let all_pairs_json: Vec<Value> = edges.iter().take(120).map(edge_to_json).collect();
    Ok(json!({
        "series": market.series(),
        "marketLabel": market_label(market.series(), market.engine.interval),
        "start": dates.first().map(|d| d.to_string()),
        "end": end.to_string(),
        "asOf": as_of_sec,
        "days": days,
        "seed": seed_used,
        "scannedWallets": n,
        "clusterCount": final_clusters.len(),
        "strongEdgeCount": edges.len(),
        "fundingCoverage": {
            "cached": funding_map.len(),
            "ok": funding_ok,
            "error": funding_err,
            "refreshed": refreshed_funding,
            "excludedFuture": total_funding_excluded_future,
            "hasApiKey": app.anomaly.has_etherscan_key(),
        },
        "clusters": final_clusters,
        "pairs": all_pairs_json,
        "note": "链上资金与建号时间严格按所选截止日截断(杜绝未来转账给历史集群加分)，自动排除已知交易所热钱包与超高频公共池；评分已拆分为「关联分 / 异常行为分 / 证据完整度」并区分核心与外围成员。",
    }))
}


