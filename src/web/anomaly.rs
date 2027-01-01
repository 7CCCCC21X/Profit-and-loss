//! 全站异常盈利钱包检测、10 窗口实时统计、15 维自动策略分析与持续追踪引擎。
//!
//! 特点:
//! - 复用本地 SQLite `rounds` + `anomaly_signals` 增量维护最近 8 天全站短周期市场轮次索引(内存有界、无重算抖动);
//! - 严格按完整小写钱包地址跨市场归一化, 昵称变化不重复计算;
//! - 结算后由 `on_settled` 防抖唤醒增量刷新, 支持 10 个滚动窗口、3 级预警 + 6 条特殊策略 + 剔除最高开盘时间组校验;
//! - 首次触发自动纳入 `anomaly_watch` 重点追踪名单, 持久化报警快照至 `anomaly_alerts`, 并复用 [`TelegramNotifier`] 实时推送;
//! - 策略分析严格遵循因果约束(禁止使用成交时刻之后的数据推断入场条件), 并区分撮合时间(`executedAt`)与可选链上确认时间。

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};

use crate::cache::{decode_stats, parse_meta, AnomalyAlertRecord, AnomalyWatchRecord, Cache, WalletFundingRecord};
use crate::client::{Query, PAGE_SIZE};
use crate::clock::Zone;
use crate::dec::Dec;
use crate::ledger::{from_wei, outcome_payouts, taker_fill_price, taker_notional, Market as LedgerMarket};
use crate::py::{self, dumps, float_of, int_of, text_of, text_or_empty, Json};
use crate::rounds::{exposure, f, micro, record_buy, record_sell, record_volume, win_of, RoundBook, RoundSignal};

use super::account::Accounts;
use super::app::{market_asset, market_label, market_symbol, Market};
use super::telegram::TelegramNotifier;
use super::watch::write_json;
use super::{guarded, locked, Fail, Log, Out, SharedApi, Signal};

/// 10 个滚动统计窗口: (前端/接口代号, 中文名, 秒数)。
pub const WINDOWS: [(&str, &str, i64); 10] = [
    ("15m", "15 分钟", 15 * 60),
    ("30m", "30 分钟", 30 * 60),
    ("1h", "1 小时", 3600),
    ("2h", "2 小时", 2 * 3600),
    ("4h", "4 小时", 4 * 3600),
    ("6h", "6 小时", 6 * 3600),
    ("12h", "12 小时", 12 * 3600),
    ("24h", "24 小时", 24 * 3600),
    ("3d", "3 天", 3 * 86400),
    ("7d", "7 天", 7 * 86400),
];

/// 内存保留 8 天轮次: 7 天主窗口 + 对比过去 7 天基线所需的 24h 前置窗口
pub const KEEP_WINDOW_SECS: i64 = 8 * 86400;
const MICRO: f64 = 1_000_000.0;
const DEBOUNCE_SECS: f64 = 3.0;
const SWEEP_SECS: f64 = 60.0;
const FILL_CACHE_TTL: i64 = 300;
const FILL_MAX_PAGES: usize = 6;
/// 增量/冷启动加载轮次的分批大小, 限制单次内存峰值并避免长时占锁
const SYNC_CHUNK_ROUNDS: usize = 200;
/// 评估/徽章快照在数据与配置未变更时的复用时间桶(秒)
const EVAL_CACHE_BUCKET_SECS: i64 = 10;
/// 外部未结算持仓与链上信息短期缓存(秒)
const PROFILE_EXT_CACHE_TTL: i64 = 60;
const PROFILE_EXT_CACHE_CAP: usize = 64;
/// Binance 公开 K 线超时与失败熔断冷却(避免受限网络反复阻塞详情页)
const BINANCE_TIMEOUT_MS: u64 = 1200;
const BINANCE_COOLDOWN_SECS: i64 = 300;
const BINANCE_MAX_SAMPLES: usize = 3;
const BSC_USDT_CONTRACT: &str = "0x55d398326f99059fF775485246999027B3197955";
const DEFAULT_ETHERSCAN_V2_URL: &str = "https://api.etherscan.io/v2/api";
const FUNDING_CACHE_OK_TTL: i64 = 1800;
const FUNDING_CACHE_ERR_TTL: i64 = 180;
const FUNDING_PAGE_SIZE: usize = 200;
const FUNDING_MAX_PAGES: usize = 5;
const FUNDING_MAX_KEEP: usize = 100;

pub const BSC_RPC_ENV: &str = "PREDICT_BSC_RPC_URL";
pub const BSCSCAN_KEY_ENV: &str = "PREDICT_BSCSCAN_API_KEY";
pub const ETHERSCAN_KEY_ENV: &str = "PREDICT_ETHERSCAN_API_KEY";
pub const ETHERSCAN_V2_URL_ENV: &str = "PREDICT_ETHERSCAN_V2_URL";
pub const PROTOCOL_CONTRACTS_ENV: &str = "PREDICT_PROTOCOL_CONTRACTS";
pub const BINANCE_KLINE_ENV: &str = "PREDICT_BINANCE_KLINE";

/// 常见 BSC 主流交易所热钱包/公开资金池地址(用于外部充提打标与集群降噪, 同交易所热钱包出金不作为强关联证据)。
pub fn known_cex_hot_wallet(addr_lower: &str) -> Option<&'static str> {
    match addr_lower {
        "0x8894e0a0c962cb723c1976a4421c95949be2d4e3"
        | "0xe2fc31f816a9b94326492132018c3aecc4a93ae1"
        | "0xf977814e90da44bfa03b6295a0616a897441acec"
        | "0x28c6c06298d514db089934071355e5743bf21d60"
        | "0xa180fe01b906a1be37be6c534a3300785b20d947"
        | "0x5a52e96bacdabb82fd05763e25335261b270efcb"
        | "0x3c783c21a0383057d128bae431894a5c19f9cf06" => Some("Binance"),
        "0x6cc5f688a315f3dc28a7781717a9a798a59fda7b"
        | "0x98ec059dc3adfbdd63429454aeb0c990fba4a128"
        | "0x236f9f97e0e62388479bf9e5ba4889e46b0273c3" => Some("OKX"),
        "0xf89d7b9c864f589bbf53a82105107622b35eaa40" => Some("Bybit"),
        "0x0d0707963952f2fba59dd06f2b425ace40b492fe" => Some("Gate"),
        "0x1ab4973a48dc892cd9971ece8e01dcc7688f8f23" => Some("Bitget"),
        "0x1692e170361cefd1eb7240ec13d048fd9af6d667" => Some("KuCoin"),
        "0x75e89d5979e4f6fba9f97c104c2f0afb3f1dcb88" => Some("MEXC"),
        _ => None,
    }
}

/// 市场系列名/标的名/显示标签的轻量驻留池(全站几十个市场共享同一份 `Arc<str>`, 省去几十万次重复 String 分配)。
static STR_INTERN: LazyLock<Mutex<HashMap<String, Arc<str>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn intern_str(s: &str) -> Arc<str> {
    let mut pool = STR_INTERN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(hit) = pool.get(s) {
        return Arc::clone(hit);
    }
    let arc: Arc<str> = Arc::from(s);
    if pool.len() < 4096 {
        pool.insert(s.to_string(), Arc::clone(&arc));
    }
    arc
}

/// 解析窗口代号 -> 秒数。
pub fn parse_window_secs(code: &str) -> Option<(&'static str, i64)> {
    let key = py::strip(code).to_ascii_lowercase();
    WINDOWS.iter().find(|(c, _, _)| *c == key).map(|(c, _, s)| (*c, *s))
}

#[derive(Clone, Debug, PartialEq)]
pub struct TierRule {
    pub window_secs: i64,
    pub min_rounds: usize,
    pub min_open_times: usize,
    pub min_pnl_u: f64,
    pub min_roi_pct: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewWalletRule {
    pub enabled: bool,
    pub max_age_hours: i64,
    pub min_rounds: usize,
    pub min_pnl_u: f64,
    pub min_roi_pct: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LowReversalRule {
    pub enabled: bool,
    pub max_price: f64,
    pub max_offset_secs: i64,
    pub min_rounds: usize,
    pub min_win_rate_pct: f64,
    pub min_pnl_u: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UltraLowRule {
    pub enabled: bool,
    pub max_price: f64,
    pub min_rounds: usize,
    pub min_win_rate_pct: f64,
    pub min_pnl_u: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreakRule {
    pub enabled: bool,
    pub min_streak: usize,
    pub min_pnl_u: f64,
    pub max_avg_price: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShortBurstRule {
    pub enabled: bool,
    pub window_secs: i64,
    pub min_pnl_u: f64,
    pub min_rounds: usize,
    pub min_open_times: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OldShiftRule {
    pub enabled: bool,
    pub min_pnl_u: f64,
    pub min_rounds: usize,
    pub speed_ratio: f64,
    pub size_ratio: f64,
    pub freq_ratio: f64,
    pub win_rate_delta_pct: f64,
    pub roi_delta_pct: f64,
    pub min_baseline_rounds: usize,
}

/// 全部支持后台修改并持久化的异常检测参数。
#[derive(Clone, Debug, PartialEq)]
pub struct AnomalySettings {
    pub enabled: bool,
    pub tg_enabled: bool,
    pub tier1: TierRule,
    pub tier2: TierRule,
    pub tier3: TierRule,
    pub require_ex_top_open: bool,
    pub new_wallet: NewWalletRule,
    pub low_reversal: LowReversalRule,
    pub ultra_low: UltraLowRule,
    pub streak: StreakRule,
    pub short_burst: ShortBurstRule,
    pub old_shift: OldShiftRule,
    pub cooldown_mins: i64,
    pub delta_pnl_u: f64,
    pub alert_on_strategy_change: bool,
    /// `all` / `taker` / `maker`
    pub role_filter: String,
}

impl Default for AnomalySettings {
    fn default() -> Self {
        AnomalySettings {
            enabled: true,
            tg_enabled: false,
            tier1: TierRule { window_secs: 3600, min_rounds: 6, min_open_times: 4, min_pnl_u: 500.0, min_roi_pct: 20.0 },
            tier2: TierRule { window_secs: 6 * 3600, min_rounds: 12, min_open_times: 6, min_pnl_u: 1500.0, min_roi_pct: 15.0 },
            tier3: TierRule { window_secs: 24 * 3600, min_rounds: 20, min_open_times: 10, min_pnl_u: 3000.0, min_roi_pct: 10.0 },
            require_ex_top_open: true,
            new_wallet: NewWalletRule { enabled: true, max_age_hours: 72, min_rounds: 5, min_pnl_u: 500.0, min_roi_pct: 25.0 },
            low_reversal: LowReversalRule {
                enabled: true,
                max_price: 0.50,
                max_offset_secs: 60,
                min_rounds: 5,
                min_win_rate_pct: 75.0,
                min_pnl_u: 800.0,
            },
            ultra_low: UltraLowRule { enabled: true, max_price: 0.30, min_rounds: 5, min_win_rate_pct: 60.0, min_pnl_u: 500.0 },
            streak: StreakRule { enabled: true, min_streak: 6, min_pnl_u: 500.0, max_avg_price: 0.70 },
            short_burst: ShortBurstRule { enabled: true, window_secs: 1800, min_pnl_u: 1000.0, min_rounds: 5, min_open_times: 3 },
            old_shift: OldShiftRule {
                enabled: true,
                min_pnl_u: 500.0,
                min_rounds: 5,
                speed_ratio: 3.0,
                size_ratio: 2.5,
                freq_ratio: 3.0,
                win_rate_delta_pct: 15.0,
                roi_delta_pct: 15.0,
                min_baseline_rounds: 10,
            },
            cooldown_mins: 60,
            delta_pnl_u: 500.0,
            alert_on_strategy_change: true,
            role_filter: "all".into(),
        }
    }
}

impl AnomalySettings {
    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "tgEnabled": self.tg_enabled,
            "requireExTopOpen": self.require_ex_top_open,
            "cooldownMins": self.cooldown_mins,
            "deltaPnlU": self.delta_pnl_u,
            "alertOnStrategyChange": self.alert_on_strategy_change,
            "roleFilter": self.role_filter,
            "tier1": {
                "windowSecs": self.tier1.window_secs,
                "minRounds": self.tier1.min_rounds,
                "minOpenTimes": self.tier1.min_open_times,
                "minPnlU": self.tier1.min_pnl_u,
                "minRoiPct": self.tier1.min_roi_pct,
            },
            "tier2": {
                "windowSecs": self.tier2.window_secs,
                "minRounds": self.tier2.min_rounds,
                "minOpenTimes": self.tier2.min_open_times,
                "minPnlU": self.tier2.min_pnl_u,
                "minRoiPct": self.tier2.min_roi_pct,
            },
            "tier3": {
                "windowSecs": self.tier3.window_secs,
                "minRounds": self.tier3.min_rounds,
                "minOpenTimes": self.tier3.min_open_times,
                "minPnlU": self.tier3.min_pnl_u,
                "minRoiPct": self.tier3.min_roi_pct,
            },
            "newWallet": {
                "enabled": self.new_wallet.enabled,
                "maxAgeHours": self.new_wallet.max_age_hours,
                "minRounds": self.new_wallet.min_rounds,
                "minPnlU": self.new_wallet.min_pnl_u,
                "minRoiPct": self.new_wallet.min_roi_pct,
            },
            "lowReversal": {
                "enabled": self.low_reversal.enabled,
                "maxPrice": self.low_reversal.max_price,
                "maxOffsetSecs": self.low_reversal.max_offset_secs,
                "minRounds": self.low_reversal.min_rounds,
                "minWinRatePct": self.low_reversal.min_win_rate_pct,
                "minPnlU": self.low_reversal.min_pnl_u,
            },
            "ultraLow": {
                "enabled": self.ultra_low.enabled,
                "maxPrice": self.ultra_low.max_price,
                "minRounds": self.ultra_low.min_rounds,
                "minWinRatePct": self.ultra_low.min_win_rate_pct,
                "minPnlU": self.ultra_low.min_pnl_u,
            },
            "streak": {
                "enabled": self.streak.enabled,
                "minStreak": self.streak.min_streak,
                "minPnlU": self.streak.min_pnl_u,
                "maxAvgPrice": self.streak.max_avg_price,
            },
            "shortBurst": {
                "enabled": self.short_burst.enabled,
                "windowSecs": self.short_burst.window_secs,
                "minPnlU": self.short_burst.min_pnl_u,
                "minRounds": self.short_burst.min_rounds,
                "minOpenTimes": self.short_burst.min_open_times,
            },
            "oldShift": {
                "enabled": self.old_shift.enabled,
                "minPnlU": self.old_shift.min_pnl_u,
                "minRounds": self.old_shift.min_rounds,
                "speedRatio": self.old_shift.speed_ratio,
                "sizeRatio": self.old_shift.size_ratio,
                "freqRatio": self.old_shift.freq_ratio,
                "winRateDeltaPct": self.old_shift.win_rate_delta_pct,
                "roiDeltaPct": self.old_shift.roi_delta_pct,
                "minBaselineRounds": self.old_shift.min_baseline_rounds,
            },
        })
    }

    pub fn apply_patch(&mut self, patch: &Value) -> Out<()> {
        let Some(obj) = patch.as_object() else {
            return Err(Fail::bad("配置应当是一个 JSON 对象"));
        };
        if let Some(v) = obj.get("enabled") {
            self.enabled = v.as_bool().ok_or_else(|| Fail::bad("enabled 应当是布尔值"))?;
        }
        if let Some(v) = obj.get("tgEnabled") {
            let _ = v.as_bool().ok_or_else(|| Fail::bad("tgEnabled 应当是布尔值"))?;
            // 异常盈利报警已固定为仅看板存档追踪、不发 Telegram 私信
            self.tg_enabled = false;
        }
        if let Some(v) = obj.get("requireExTopOpen") {
            self.require_ex_top_open = v.as_bool().ok_or_else(|| Fail::bad("requireExTopOpen 应当是布尔值"))?;
        }
        if let Some(v) = obj.get("alertOnStrategyChange") {
            self.alert_on_strategy_change = v.as_bool().ok_or_else(|| Fail::bad("alertOnStrategyChange 应当是布尔值"))?;
        }
        if let Some(v) = obj.get("cooldownMins") {
            let n = int_of(v).filter(|n| (0..=1440).contains(n)).ok_or_else(|| Fail::bad("cooldownMins 应在 0 ~ 1440 之间"))?;
            self.cooldown_mins = n;
        }
        if let Some(v) = obj.get("deltaPnlU") {
            let x = float_of(v).filter(|x| x.is_finite() && (0.0..=1_000_000.0).contains(x)).ok_or_else(|| Fail::bad("deltaPnlU 应在 0 ~ 1000000 之间"))?;
            self.delta_pnl_u = x;
        }
        if let Some(v) = obj.get("roleFilter") {
            let s = v.as_str().map(str::to_ascii_lowercase).unwrap_or_default();
            if !matches!(s.as_str(), "all" | "taker" | "maker") {
                return Err(Fail::bad("roleFilter 应当是 all、taker 或 maker"));
            }
            self.role_filter = s;
        }
        fn patch_tier(rule: &mut TierRule, val: &Value, name: &str) -> Out<()> {
            let Some(m) = val.as_object() else {
                return Err(Fail::bad(format!("{name} 应当是一个对象")));
            };
            if let Some(v) = m.get("windowSecs") {
                rule.window_secs = int_of(v).filter(|n| (300..=7 * 86400).contains(n)).ok_or_else(|| Fail::bad(format!("{name}.windowSecs 不合法")))?;
            }
            if let Some(v) = m.get("minRounds") {
                rule.min_rounds = int_of(v).filter(|n| (1..=1000).contains(n)).ok_or_else(|| Fail::bad(format!("{name}.minRounds 不合法")))? as usize;
            }
            if let Some(v) = m.get("minOpenTimes") {
                rule.min_open_times = int_of(v).filter(|n| (1..=1000).contains(n)).ok_or_else(|| Fail::bad(format!("{name}.minOpenTimes 不合法")))? as usize;
            }
            if let Some(v) = m.get("minPnlU") {
                rule.min_pnl_u = float_of(v).filter(|x| x.is_finite() && (1.0..=10_000_000.0).contains(x)).ok_or_else(|| Fail::bad(format!("{name}.minPnlU 不合法")))?;
            }
            if let Some(v) = m.get("minRoiPct") {
                rule.min_roi_pct = float_of(v).filter(|x| x.is_finite() && (0.0..=1000.0).contains(x)).ok_or_else(|| Fail::bad(format!("{name}.minRoiPct 不合法")))?;
            }
            Ok(())
        }
        if let Some(v) = obj.get("tier1") { patch_tier(&mut self.tier1, v, "tier1")?; }
        if let Some(v) = obj.get("tier2") { patch_tier(&mut self.tier2, v, "tier2")?; }
        if let Some(v) = obj.get("tier3") { patch_tier(&mut self.tier3, v, "tier3")?; }
        if let Some(m) = obj.get("newWallet").and_then(Value::as_object) {
            if let Some(v) = m.get("enabled").and_then(Value::as_bool) { self.new_wallet.enabled = v; }
            if let Some(v) = m.get("maxAgeHours").and_then(int_of).filter(|n| (1..=720).contains(n)) { self.new_wallet.max_age_hours = v; }
            if let Some(v) = m.get("minRounds").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.new_wallet.min_rounds = v as usize; }
            if let Some(v) = m.get("minPnlU").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.new_wallet.min_pnl_u = v; }
            if let Some(v) = m.get("minRoiPct").and_then(float_of).filter(|x| x.is_finite() && *x >= 0.0) { self.new_wallet.min_roi_pct = v; }
        }
        if let Some(m) = obj.get("lowReversal").and_then(Value::as_object) {
            if let Some(v) = m.get("enabled").and_then(Value::as_bool) { self.low_reversal.enabled = v; }
            if let Some(v) = m.get("maxPrice").and_then(float_of).filter(|x| x.is_finite() && (0.05..=0.95).contains(x)) { self.low_reversal.max_price = v; }
            if let Some(v) = m.get("maxOffsetSecs").and_then(int_of).filter(|n| (5..=600).contains(n)) { self.low_reversal.max_offset_secs = v; }
            if let Some(v) = m.get("minRounds").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.low_reversal.min_rounds = v as usize; }
            if let Some(v) = m.get("minWinRatePct").and_then(float_of).filter(|x| x.is_finite() && (1.0..=100.0).contains(x)) { self.low_reversal.min_win_rate_pct = v; }
            if let Some(v) = m.get("minPnlU").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.low_reversal.min_pnl_u = v; }
        }
        if let Some(m) = obj.get("ultraLow").and_then(Value::as_object) {
            if let Some(v) = m.get("enabled").and_then(Value::as_bool) { self.ultra_low.enabled = v; }
            if let Some(v) = m.get("maxPrice").and_then(float_of).filter(|x| x.is_finite() && (0.02..=0.50).contains(x)) { self.ultra_low.max_price = v; }
            if let Some(v) = m.get("minRounds").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.ultra_low.min_rounds = v as usize; }
            if let Some(v) = m.get("minWinRatePct").and_then(float_of).filter(|x| x.is_finite() && (1.0..=100.0).contains(x)) { self.ultra_low.min_win_rate_pct = v; }
            if let Some(v) = m.get("minPnlU").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.ultra_low.min_pnl_u = v; }
        }
        if let Some(m) = obj.get("streak").and_then(Value::as_object) {
            if let Some(v) = m.get("enabled").and_then(Value::as_bool) { self.streak.enabled = v; }
            if let Some(v) = m.get("minStreak").and_then(int_of).filter(|n| (2..=200).contains(n)) { self.streak.min_streak = v as usize; }
            if let Some(v) = m.get("minPnlU").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.streak.min_pnl_u = v; }
            if let Some(v) = m.get("maxAvgPrice").and_then(float_of).filter(|x| x.is_finite() && (0.10..=0.99).contains(x)) { self.streak.max_avg_price = v; }
        }
        if let Some(m) = obj.get("shortBurst").and_then(Value::as_object) {
            if let Some(v) = m.get("enabled").and_then(Value::as_bool) { self.short_burst.enabled = v; }
            if let Some(v) = m.get("windowSecs").and_then(int_of).filter(|n| (300..=86400).contains(n)) { self.short_burst.window_secs = v; }
            if let Some(v) = m.get("minPnlU").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.short_burst.min_pnl_u = v; }
            if let Some(v) = m.get("minRounds").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.short_burst.min_rounds = v as usize; }
            if let Some(v) = m.get("minOpenTimes").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.short_burst.min_open_times = v as usize; }
        }
        if let Some(m) = obj.get("oldShift").and_then(Value::as_object) {
            if let Some(v) = m.get("enabled").and_then(Value::as_bool) { self.old_shift.enabled = v; }
            if let Some(v) = m.get("minPnlU").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.old_shift.min_pnl_u = v; }
            if let Some(v) = m.get("minRounds").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.old_shift.min_rounds = v as usize; }
            if let Some(v) = m.get("speedRatio").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.2) { self.old_shift.speed_ratio = v; }
            if let Some(v) = m.get("sizeRatio").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.2) { self.old_shift.size_ratio = v; }
            if let Some(v) = m.get("freqRatio").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.2) { self.old_shift.freq_ratio = v; }
            if let Some(v) = m.get("winRateDeltaPct").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.old_shift.win_rate_delta_pct = v; }
            if let Some(v) = m.get("roiDeltaPct").and_then(float_of).filter(|x| x.is_finite() && *x >= 1.0) { self.old_shift.roi_delta_pct = v; }
            if let Some(v) = m.get("minBaselineRounds").and_then(int_of).filter(|n| (1..=500).contains(n)) { self.old_shift.min_baseline_rounds = v as usize; }
        }
        Ok(())
    }

    /// 改了却没改进去的: 特殊规则里超出范围的数, `apply_patch` 会跳过(手工改过的配置文件里有一个不对的数, 看板不能就起不来)。
    /// 从页面上改的要说出来, 不能当成存好了。返回的是 "lowReversal.maxPrice" 这样的名字。
    fn left_out(&self, patch: &Value) -> Vec<String> {
        let now = self.to_json();
        let mut names = Vec::new();
        for rule in ["newWallet", "lowReversal", "ultraLow", "streak", "shortBurst", "oldShift"] {
            let Some(wanted) = patch.get(rule).and_then(Value::as_object) else { continue };
            for (key, value) in wanted {
                let Some(kept) = now[rule].get(key) else { continue };
                let same = match kept.as_f64() {
                    Some(kept) => float_of(value).is_some_and(|value| (value - kept).abs() < 1e-9),
                    None => value == kept,
                };
                if !same {
                    names.push(format!("{rule}.{key}"));
                }
            }
        }
        names
    }

    pub fn load(path: &Path) -> Result<AnomalySettings, String> {
        let mut cfg = AnomalySettings::default();
        if !path.exists() {
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(path).map_err(|err| format!("异常检测配置 {} 读不了: {err}", path.display()))?;
        let val: Value = serde_json::from_str(&text).map_err(|err| format!("异常检测配置 {} 不是合法 JSON: {err}", path.display()))?;
        cfg.apply_patch(&val).map_err(|err| format!("异常检测配置 {} 字段不对: {err}", path.display()))?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Out<()> {
        write_json(path, &self.to_json(), "anomaly")
            .map_err(|err| Fail::internal(format!("异常检测配置写不进 {}: {err}", path.display())))
    }
}

/// 一轮的元数据(跨该轮所有地址共享一份, 省内存)。
#[derive(Clone, Debug)]
pub struct IndexedRound {
    pub series: Arc<str>,
    pub asset: Arc<str>,
    pub start: i64,
    pub close_at: i64,
    pub fetched_at: i64,
    pub win: Option<i64>,
    pub start_price: Option<f64>,
    pub end_price: Option<f64>,
    /// 开盘初期盘口价格(`path[1]`), 用于同条件未买入场次对比(省去每轮整条 path Vec 的堆分配)
    pub path_early: Option<f64>,
}

/// 一轮索引结果: 元数据 + 本轮全部地址的紧凑记录。
pub type IndexedRoundBundle = (IndexedRound, Vec<(String, String, WalletRound)>);
type KlineCache = HashMap<(String, i64), Vec<(i64, f64)>>;
type ProfileExtCache = HashMap<String, (i64, Value, Value, Value)>;

/// 一轮所在的市场(同一轮的几百上千条钱包记录共用一份, 每条只存一个指针)。
#[derive(Debug)]
pub struct RoundMarket {
    pub series: Arc<str>,
    pub asset: Arc<str>,
    pub label: Arc<str>,
    pub interval: i64,
}

/// `WalletRound` 里各个数存放的位置。
mod slot {
    pub const PNL: usize = 0;
    pub const MAKER_VOLUME: usize = 1;
    pub const FILLS: usize = 2;
    pub const TAKER_FILLS: usize = 3;
    pub const BUY_A: usize = 4;
    pub const BUY_SHARES_A: usize = 5;
    pub const SELL_A: usize = 6;
    pub const SELL_SHARES_A: usize = 7;
    pub const BUY_B: usize = 8;
    pub const BUY_SHARES_B: usize = 9;
    pub const SELL_B: usize = 10;
    pub const SELL_SHARES_B: usize = 11;
    pub const T_FIRST: usize = 12;
    pub const T_LAST: usize = 13;
    pub const BUY_PRE: usize = 14;
    pub const SIG_EARLY_A_USD: usize = 15;
    pub const SIG_EARLY_A_SHARES: usize = 16;
    pub const SIG_EARLY_B_USD: usize = 17;
    pub const SIG_EARLY_B_SHARES: usize = 18;
    pub const SIG_LOW_A_USD: usize = 19;
    pub const SIG_LOW_A_SHARES: usize = 20;
    pub const SIG_LOW_B_USD: usize = 21;
    pub const SIG_LOW_B_SHARES: usize = 22;
    pub const COUNT: usize = 23;
}

/// 造一条 `WalletRound` 用的数(和以前的字段一一对应)。投入、成交额、收盘时间由这些数算出来, 不再单存。
#[derive(Clone, Debug, Default)]
pub struct WalletRoundParts {
    pub start: i64,
    pub win: Option<i64>,
    pub pnl: i64,
    pub maker_volume: i64,
    pub fills: i64,
    pub taker_fills: i64,
    pub buy_a: i64,
    pub buy_shares_a: i64,
    pub sell_a: i64,
    pub sell_shares_a: i64,
    pub buy_b: i64,
    pub buy_shares_b: i64,
    pub sell_b: i64,
    pub sell_shares_b: i64,
    pub t_first: i64,
    pub t_last: i64,
    pub buy_pre: i64,
    pub signal: Option<RoundSignal>,
}

/// 一个钱包在单轮里的数据, 压紧存放(索引里 8 天的 BTC 5 分钟就有两百多万条):
/// 各个数平时用 4 字节存; 有一个放不下的(单轮金额或份额超过 2147), 整条另存一份 8 字节的, 读出来和存进去的一模一样。
/// 投入(买入 + 拆分本金)、成交额(买入 + 卖出)、收盘时间(开始 + 周期)读的时候现算, 和以前存进去之前的算法一样。
/// 一条从 256 字节省到 120 字节。
#[derive(Clone, Debug)]
pub struct WalletRound {
    pub market: Arc<RoundMarket>,
    pub start: i64,
    /// 结果: 0 Up / 1 Down / 2 平局, -1 没有结果
    win_code: i8,
    has_signal: bool,
    small: [i32; slot::COUNT],
    big: Option<Box<[i64; slot::COUNT]>>,
}

impl WalletRound {
    pub fn new(market: Arc<RoundMarket>, parts: WalletRoundParts) -> WalletRound {
        let sig = parts.signal.as_ref();
        let values: [i64; slot::COUNT] = [
            parts.pnl,
            parts.maker_volume,
            parts.fills,
            parts.taker_fills,
            parts.buy_a,
            parts.buy_shares_a,
            parts.sell_a,
            parts.sell_shares_a,
            parts.buy_b,
            parts.buy_shares_b,
            parts.sell_b,
            parts.sell_shares_b,
            parts.t_first,
            parts.t_last,
            parts.buy_pre,
            sig.map_or(0, |s| s.early60_rev_a_usd),
            sig.map_or(0, |s| s.early60_rev_a_shares),
            sig.map_or(0, |s| s.early60_rev_b_usd),
            sig.map_or(0, |s| s.early60_rev_b_shares),
            sig.map_or(0, |s| s.low30_a_usd),
            sig.map_or(0, |s| s.low30_a_shares),
            sig.map_or(0, |s| s.low30_b_usd),
            sig.map_or(0, |s| s.low30_b_shares),
        ];
        let mut small = [0i32; slot::COUNT];
        let mut fits = true;
        for (cell, value) in small.iter_mut().zip(values) {
            match i32::try_from(value) {
                Ok(narrow) => *cell = narrow,
                Err(_) => {
                    fits = false;
                    break;
                }
            }
        }
        WalletRound {
            market,
            start: parts.start,
            win_code: parts.win.and_then(|w| i8::try_from(w).ok()).filter(|w| *w >= 0).unwrap_or(-1),
            has_signal: parts.signal.is_some(),
            small: if fits { small } else { [0; slot::COUNT] },
            big: (!fits).then(|| Box::new(values)),
        }
    }

    #[inline]
    fn value(&self, index: usize) -> i64 {
        match &self.big {
            Some(wide) => wide[index],
            None => i64::from(self.small[index]),
        }
    }

    pub fn win(&self) -> Option<i64> {
        (self.win_code >= 0).then_some(i64::from(self.win_code))
    }

    pub fn close_at(&self) -> i64 {
        self.start + self.market.interval
    }

    pub fn pnl(&self) -> i64 {
        self.value(slot::PNL)
    }

    /// 投入 = 买入 + 拆分本金(卖出的份额比买入的多出来的部分, 两边取大的)。
    pub fn invested(&self) -> i64 {
        let minted = (self.sell_shares_a() - self.buy_shares_a()).max(self.sell_shares_b() - self.buy_shares_b()).max(0);
        self.buy_total() + minted
    }

    /// 成交额 = 买入 + 卖出。
    pub fn volume(&self) -> i64 {
        self.buy_total() + self.sell_total()
    }

    pub fn maker_volume(&self) -> i64 {
        self.value(slot::MAKER_VOLUME)
    }

    pub fn fills(&self) -> i64 {
        self.value(slot::FILLS)
    }

    pub fn taker_fills(&self) -> i64 {
        self.value(slot::TAKER_FILLS)
    }

    pub fn buy_a(&self) -> i64 {
        self.value(slot::BUY_A)
    }

    pub fn buy_shares_a(&self) -> i64 {
        self.value(slot::BUY_SHARES_A)
    }

    pub fn sell_a(&self) -> i64 {
        self.value(slot::SELL_A)
    }

    pub fn sell_shares_a(&self) -> i64 {
        self.value(slot::SELL_SHARES_A)
    }

    pub fn buy_b(&self) -> i64 {
        self.value(slot::BUY_B)
    }

    pub fn buy_shares_b(&self) -> i64 {
        self.value(slot::BUY_SHARES_B)
    }

    pub fn sell_b(&self) -> i64 {
        self.value(slot::SELL_B)
    }

    pub fn sell_shares_b(&self) -> i64 {
        self.value(slot::SELL_SHARES_B)
    }

    pub fn t_first(&self) -> i64 {
        self.value(slot::T_FIRST)
    }

    pub fn t_last(&self) -> i64 {
        self.value(slot::T_LAST)
    }

    pub fn buy_pre(&self) -> i64 {
        self.value(slot::BUY_PRE)
    }

    /// 这一轮的细粒度信号(没有的旧轮次是 None)。吃单笔数和记录里的是同一个数。
    pub fn signal(&self) -> Option<RoundSignal> {
        self.has_signal.then(|| RoundSignal {
            taker_fills: self.taker_fills(),
            early60_rev_a_usd: self.value(slot::SIG_EARLY_A_USD),
            early60_rev_a_shares: self.value(slot::SIG_EARLY_A_SHARES),
            early60_rev_b_usd: self.value(slot::SIG_EARLY_B_USD),
            early60_rev_b_shares: self.value(slot::SIG_EARLY_B_SHARES),
            low30_a_usd: self.value(slot::SIG_LOW_A_USD),
            low30_a_shares: self.value(slot::SIG_LOW_A_SHARES),
            low30_b_usd: self.value(slot::SIG_LOW_B_USD),
            low30_b_shares: self.value(slot::SIG_LOW_B_SHARES),
        })
    }

    pub fn series(&self) -> &Arc<str> {
        &self.market.series
    }

    pub fn asset(&self) -> &Arc<str> {
        &self.market.asset
    }

    pub fn label(&self) -> &Arc<str> {
        &self.market.label
    }

    pub fn interval(&self) -> i64 {
        self.market.interval
    }

    pub fn buy_total(&self) -> i64 {
        self.buy_a() + self.buy_b()
    }

    pub fn sell_total(&self) -> i64 {
        self.sell_a() + self.sell_b()
    }

    pub fn buy_shares_total(&self) -> i64 {
        self.buy_shares_a() + self.buy_shares_b()
    }

    pub fn taker_volume(&self) -> i64 {
        (self.volume() - self.maker_volume()).max(0)
    }

    pub fn avg_buy_price(&self) -> Option<f64> {
        let sh = self.buy_shares_total();
        if sh > 0 { Some(self.buy_total() as f64 / sh as f64) } else { None }
    }

    /// 净方向: `Some(0)` 净看涨, `Some(1)` 净看跌, `None` 中性。
    pub fn net_side(&self) -> Option<usize> {
        let net = (self.buy_shares_a() - self.sell_shares_a()) - (self.buy_shares_b() - self.sell_shares_b());
        if net > 0 { Some(0) } else if net < 0 { Some(1) } else { None }
    }

    /// 是否两边都买且均价和 < 0.97(双边锁利套利)。
    pub fn is_pair_low(&self) -> bool {
        if self.buy_shares_a() <= 0 || self.buy_shares_b() <= 0 {
            return false;
        }
        let pa = self.buy_a() as f64 / self.buy_shares_a() as f64;
        let pb = self.buy_b() as f64 / self.buy_shares_b() as f64;
        pa + pb < 0.97
    }

    /// 开盘后 `max_offset` 秒内主动逆向低价(< `max_price`)买入的 (是否匹配, 是否盈利, 该部分估算净盈亏 micro)。
    /// 优先用精确 `RoundSignal`; 旧缓存轮次无 `signal` 时退化用轮次均值近似(不引入未来数据)。
    pub fn early_reversal(&self, max_price: f64, max_offset: i64) -> Option<(bool, i64)> {
        if let Some(sig) = &self.signal() {
            // 仅当默认 60s/<0.50 或兼容门槛时直接使用精确信号
            if max_offset >= 60 && max_price >= 0.499 {
                let cost = sig.early60_rev_a_usd + sig.early60_rev_b_usd;
                if cost <= 0 {
                    return None;
                }
                let payout = match self.win() {
                    Some(0) => sig.early60_rev_a_shares,
                    Some(1) => sig.early60_rev_b_shares,
                    Some(2) => (sig.early60_rev_a_shares + sig.early60_rev_b_shares) / 2,
                    _ => return None,
                };
                let pnl = payout - cost;
                return Some((pnl > 0, pnl));
            }
        }
        // 旧轮回退: 首笔在 [0, max_offset] 秒, 以吃单为主, 单边净买入均价 < max_price
        if self.t_first() < 0 || self.t_first() > max_offset || self.taker_volume() <= self.maker_volume() {
            return None;
        }
        let side = self.net_side()?;
        let (usd, sh) = if side == 0 { (self.buy_a(), self.buy_shares_a()) } else { (self.buy_b(), self.buy_shares_b()) };
        if sh <= 0 || usd <= 0 {
            return None;
        }
        let avg = usd as f64 / sh as f64;
        if avg >= max_price {
            return None;
        }
        Some((self.pnl() > 0, self.pnl()))
    }

    /// 成交价 <= `max_price`(默认 0.30) 参与的 (是否盈利, 该部分净盈亏 micro)。
    pub fn ultra_low(&self, max_price: f64) -> Option<(bool, i64)> {
        if let Some(sig) = &self.signal() {
            if (max_price - 0.30).abs() < 0.005 {
                let cost = sig.low30_a_usd + sig.low30_b_usd;
                if cost <= 0 {
                    return None;
                }
                let payout = match self.win() {
                    Some(0) => sig.low30_a_shares,
                    Some(1) => sig.low30_b_shares,
                    Some(2) => (sig.low30_a_shares + sig.low30_b_shares) / 2,
                    _ => return None,
                };
                let pnl = payout - cost;
                return Some((pnl > 0, pnl));
            }
        }
        let avg = self.avg_buy_price()?;
        if avg <= max_price && self.buy_total() > 0 {
            Some((self.pnl() > 0, self.pnl()))
        } else {
            None
        }
    }
}

/// 一个钱包在某个滚动窗口内的完整统计(覆盖需求第二节全部指标)。
#[derive(Clone, Debug, Default)]
pub struct WindowMetrics {
    pub fills: i64,
    pub taker_fills: i64,
    pub rounds: usize,
    pub open_times: usize,
    pub wins: usize,
    pub losses: usize,
    pub flats: usize,
    pub win_rate: Option<f64>,
    pub invested: i64,
    pub volume: i64,
    pub maker_volume: i64,
    pub pnl: i64,
    pub roi: Option<f64>,
    pub ex_top_open_pnl: i64,
    pub top_open_pnl: i64,
    pub max_win: i64,
    pub max_loss: i64,
    pub max_drawdown: i64,
    pub max_streak: usize,
    pub best_same_series_streak: usize,
    pub best_same_series_pnl: i64,
    pub best_same_series_avg_price: Option<f64>,
    pub best_same_series_label: String,
    pub maker_share: Option<f64>,
    pub taker_share: Option<f64>,
    pub up_share: Option<f64>,
    pub down_share: Option<f64>,
    pub avg_price: Option<f64>,
    pub avg_fill_usd: Option<f64>,
    pub last_trade: i64,
    pub buy_pre: i64,
    pub buy_total: i64,
    pub sold_rounds: usize,
    pub both_rounds: usize,
    pub pair_low_rounds: usize,
    pub early_rev_rounds: usize,
    pub early_rev_wins: usize,
    pub early_rev_pnl: i64,
    pub ultra_low_rounds: usize,
    pub ultra_low_wins: usize,
    pub ultra_low_pnl: i64,
    pub by_market: Vec<MarketBreakdown>,
}

#[derive(Clone, Debug)]
pub struct MarketBreakdown {
    pub series: String,
    pub asset: String,
    pub label: String,
    pub interval: i64,
    pub pnl: i64,
    pub invested: i64,
    pub volume: i64,
    pub rounds: usize,
    pub wins: usize,
    pub losses: usize,
}

/// 计算单钱包在指定轮次切片上的全部窗口指标(`rounds` 需按 `close_at, start, series` 升序)。
pub fn compute_metrics(rounds: &[&WalletRound], settings: &AnomalySettings) -> WindowMetrics {
    compute_metrics_impl(rounds, settings, true)
}

fn compute_metrics_impl<R: Borrow<WalletRound>>(rounds: &[R], settings: &AnomalySettings, with_by_market: bool) -> WindowMetrics {
    if rounds.is_empty() {
        return WindowMetrics::default();
    }
    let mut fills = 0i64;
    let mut taker_fills = 0i64;
    let mut wins = 0usize;
    let mut losses = 0usize;
    let mut flats = 0usize;
    let mut invested = 0i64;
    let mut volume = 0i64;
    let mut maker_volume = 0i64;
    let mut pnl = 0i64;
    let mut max_win = 0i64;
    let mut max_loss = 0i64;
    let mut cum = 0i64;
    let mut peak = 0i64;
    let mut max_drawdown = 0i64;
    let mut streak = 0usize;
    let mut max_streak = 0usize;
    let mut buy_a = 0i64;
    let mut buy_b = 0i64;
    let mut buy_shares = 0i64;
    let mut buy_pre = 0i64;
    let mut last_trade = 0i64;
    let mut sold_rounds = 0usize;
    let mut both_rounds = 0usize;
    let mut pair_low_rounds = 0usize;

    let mut open_group_pnl: HashMap<i64, i64> = HashMap::with_capacity(rounds.len().min(64));
    let mut by_series: HashMap<&str, MarketBreakdown> = HashMap::new();
    // 同标的同周期连胜追踪: (cur_streak, cur_pnl, cur_buy, cur_shares, label)
    let mut series_streak: HashMap<&str, (usize, i64, i64, i64, &str)> = HashMap::new();
    let mut best_same_series_streak = 0usize;
    let mut best_same_series_pnl = 0i64;
    let mut best_same_series_avg_price: Option<f64> = None;
    let mut best_same_series_label: &str = "";

    let mut early_rev_rounds = 0usize;
    let mut early_rev_wins = 0usize;
    let mut early_rev_pnl = 0i64;

    let mut ultra_low_rounds = 0usize;
    let mut ultra_low_wins = 0usize;
    let mut ultra_low_pnl = 0i64;

    for item in rounds {
        let r: &WalletRound = item.borrow();
        fills += r.fills();
        taker_fills += r.taker_fills();
        invested += r.invested();
        volume += r.volume();
        maker_volume += r.maker_volume();
        pnl += r.pnl();
        buy_a += r.buy_a();
        buy_b += r.buy_b();
        buy_shares += r.buy_shares_total();
        buy_pre += r.buy_pre();
        let t = r.start + r.t_last();
        if t > last_trade {
            last_trade = t;
        }
        if r.sell_total() > 0 {
            sold_rounds += 1;
        }
        if (r.buy_a() + r.sell_a()) > 0 && (r.buy_b() + r.sell_b()) > 0 {
            both_rounds += 1;
        }
        if r.is_pair_low() {
            pair_low_rounds += 1;
        }

        if r.pnl() > 0 {
            wins += 1;
            if r.pnl() > max_win {
                max_win = r.pnl();
            }
            streak += 1;
            if streak > max_streak {
                max_streak = streak;
            }
        } else if r.pnl() < 0 {
            losses += 1;
            if r.pnl() < max_loss {
                max_loss = r.pnl();
            }
            streak = 0;
        } else {
            flats += 1;
            streak = 0;
        }

        cum += r.pnl();
        if cum > peak {
            peak = cum;
        }
        let dd = peak - cum;
        if dd > max_drawdown {
            max_drawdown = dd;
        }

        *open_group_pnl.entry(r.start).or_insert(0) += r.pnl();

        if with_by_market {
            let mb = by_series.entry(r.series().as_ref()).or_insert_with(|| MarketBreakdown {
                series: r.series().to_string(),
                asset: r.asset().to_string(),
                label: r.label().to_string(),
                interval: r.interval(),
                pnl: 0,
                invested: 0,
                volume: 0,
                rounds: 0,
                wins: 0,
                losses: 0,
            });
            mb.pnl += r.pnl();
            mb.invested += r.invested();
            mb.volume += r.volume();
            mb.rounds += 1;
            if r.pnl() > 0 {
                mb.wins += 1;
            } else if r.pnl() < 0 {
                mb.losses += 1;
            }
        }

        let ss = series_streak.entry(r.series().as_ref()).or_insert((0, 0, 0, 0, r.label().as_ref()));
        if r.pnl() > 0 {
            ss.0 += 1;
            ss.1 += r.pnl();
            ss.2 += r.buy_total();
            ss.3 += r.buy_shares_total();
            let avg_p = if ss.3 > 0 { Some(ss.2 as f64 / ss.3 as f64) } else { None };
            let qualifies = ss.0 > best_same_series_streak || (ss.0 == best_same_series_streak && ss.1 > best_same_series_pnl);
            if qualifies {
                best_same_series_streak = ss.0;
                best_same_series_pnl = ss.1;
                best_same_series_avg_price = avg_p;
                best_same_series_label = ss.4;
            }
        } else {
            ss.0 = 0;
            ss.1 = 0;
            ss.2 = 0;
            ss.3 = 0;
        }

        if let Some((won, epnl)) = r.early_reversal(settings.low_reversal.max_price, settings.low_reversal.max_offset_secs) {
            early_rev_rounds += 1;
            if won {
                early_rev_wins += 1;
            }
            early_rev_pnl += epnl;
        }
        if let Some((won, upnl)) = r.ultra_low(settings.ultra_low.max_price) {
            ultra_low_rounds += 1;
            if won {
                ultra_low_wins += 1;
            }
            ultra_low_pnl += upnl;
        }
    }

    let top_open_pnl = open_group_pnl.values().copied().max().unwrap_or(0).max(0);
    let ex_top_open_pnl = pnl - top_open_pnl;
    let buy_total = buy_a + buy_b;
    let mut by_market: Vec<MarketBreakdown> = if with_by_market {
        by_series.into_values().collect()
    } else {
        Vec::new()
    };
    if by_market.len() > 1 {
        by_market.sort_by(|a, b| b.pnl.cmp(&a.pnl).then_with(|| a.series.cmp(&b.series)));
    }

    WindowMetrics {
        fills,
        taker_fills,
        rounds: rounds.len(),
        open_times: open_group_pnl.len(),
        wins,
        losses,
        flats,
        win_rate: Some(wins as f64 / rounds.len() as f64),
        invested,
        volume,
        maker_volume,
        pnl,
        roi: (invested > 0).then(|| pnl as f64 / invested as f64),
        ex_top_open_pnl,
        top_open_pnl,
        max_win,
        max_loss,
        max_drawdown,
        max_streak,
        best_same_series_streak,
        best_same_series_pnl,
        best_same_series_avg_price,
        best_same_series_label: best_same_series_label.to_string(),
        maker_share: (volume > 0).then(|| maker_volume as f64 / volume as f64),
        taker_share: (volume > 0).then(|| (volume - maker_volume).max(0) as f64 / volume as f64),
        up_share: (buy_total > 0).then(|| buy_a as f64 / buy_total as f64),
        down_share: (buy_total > 0).then(|| buy_b as f64 / buy_total as f64),
        avg_price: (buy_shares > 0).then(|| buy_total as f64 / buy_shares as f64),
        avg_fill_usd: (fills > 0).then(|| volume as f64 / fills as f64 / MICRO),
        last_trade,
        buy_pre,
        buy_total,
        sold_rounds,
        both_rounds,
        pair_low_rounds,
        early_rev_rounds,
        early_rev_wins,
        early_rev_pnl,
        ultra_low_rounds,
        ultra_low_wins,
        ultra_low_pnl,
        by_market,
    }
}

/// 一条命中的预警/特殊策略规则。
#[derive(Clone, Debug, PartialEq)]
pub struct RuleHit {
    pub code: String,
    pub label: String,
    pub detail: String,
    /// 1/2/3 对应三级预警; 0 对应特殊策略独立报警
    pub tier: i64,
}

#[derive(Clone, Debug)]
pub struct WalletEvaluation {
    pub level: i64,
    pub rules: Vec<RuleHit>,
    pub strategy: String,
    pub score: i64,
    pub shift_metrics: Vec<String>,
    pub shift_insufficient_history: bool,
    pub primary_window: String,
}

impl WalletEvaluation {
    pub fn triggered(&self) -> bool {
        !self.rules.is_empty()
    }

    pub fn effective_level(&self) -> i64 {
        if self.level > 0 { self.level } else if !self.rules.is_empty() { 1 } else { 0 }
    }

    pub fn rule_codes_csv(&self) -> String {
        let mut codes: Vec<&str> = self.rules.iter().map(|r| r.code.as_str()).collect();
        codes.sort_unstable();
        codes.dedup();
        codes.join(",")
    }
}

/// 推断简明策略标签(用于榜单、TG 推送与策略变化检测)。
pub fn infer_strategy(m: &WindowMetrics, rules: &[RuleHit]) -> String {
    let buy_total = m.buy_total.max(1) as f64;
    let pre_share = m.buy_pre as f64 / buy_total;
    let taker_share = m.taker_share.unwrap_or(0.5);
    let maker_share = m.maker_share.unwrap_or(0.0);
    if m.rounds >= 3 && m.pair_low_rounds * 2 >= m.rounds {
        return "双边锁利套利".into();
    }
    if maker_share >= 0.70 && m.rounds >= 3 && m.both_rounds * 2 >= m.rounds {
        return "双边做市".into();
    }
    if rules.iter().any(|r| r.code == "low_price_reversal") {
        return "开盘低价反转".into();
    }
    if rules.iter().any(|r| r.code == "ultra_low_price") {
        return "超低价搏高赔率".into();
    }
    if pre_share >= 0.65 {
        return if maker_share >= 0.70 { "盘前挂单策略".into() } else { "盘前方向布局".into() };
    }
    if m.rounds >= 4 && m.both_rounds * 2 >= m.rounds {
        return "双边对冲交易".into();
    }
    if m.rounds >= 4 && m.sold_rounds * 2 >= m.rounds {
        return "盘中波段倒手".into();
    }
    if taker_share >= 0.75 {
        return "盘中方向交易".into();
    }
    if maker_share >= 0.70 {
        return "被动挂单押方向".into();
    }
    "混合方向交易".into()
}

fn check_tier(m: &WindowMetrics, rule: &TierRule, require_ex_top: bool) -> bool {
    if m.rounds < rule.min_rounds || m.open_times < rule.min_open_times {
        return false;
    }
    let pnl_u = m.pnl as f64 / MICRO;
    let roi_pct = m.roi.unwrap_or(0.0) * 100.0;
    if pnl_u < rule.min_pnl_u || roi_pct < rule.min_roi_pct {
        return false;
    }
    if require_ex_top && m.ex_top_open_pnl <= 0 {
        return false;
    }
    true
}

/// 在已按 `close_at` 升序排列的轮次切片上做零分配二分窗口截取(`from < close_at <= to`)。
fn slice_sorted_between<R: Borrow<WalletRound>>(sorted: &[R], from: i64, to: i64) -> &[R] {
    if sorted.is_empty() || to <= from {
        return &[];
    }
    let lo = sorted.partition_point(|r| r.borrow().close_at() <= from);
    let hi = lo + sorted[lo..].partition_point(|r| r.borrow().close_at() <= to);
    &sorted[lo..hi]
}

/// 严格按时间切片 `close_at <= now` 评估一个钱包的全部预警与特殊策略(在线与历史回测共用同一函数, 杜绝任何硬编码)。
pub fn evaluate_wallet(
    all_rounds: &[&WalletRound],
    first_trade_ms: Option<i64>,
    now: i64,
    settings: &AnomalySettings,
) -> WalletEvaluation {
    evaluate_wallet_with_history(all_rounds, first_trade_ms, now, settings, None)
}

/// 同 [`evaluate_wallet`]; `history_from` 是手上的数据从什么时候开始有(最早一轮的收盘时间, 不知道是 None):
/// "老账户突然异常"拿前 7 天当基线, 实际只有一两天数据时(看板刚部署、只补拉了一两天)按实际有的天数算平均。
pub fn evaluate_wallet_with_history(
    all_rounds: &[&WalletRound],
    first_trade_ms: Option<i64>,
    now: i64,
    settings: &AnomalySettings,
    history_from: Option<i64>,
) -> WalletEvaluation {
    if all_rounds.windows(2).all(|w| w[0].close_at() <= w[1].close_at()) {
        return evaluate_wallet_sorted(all_rounds, first_trade_ms, now, settings, history_from);
    }
    let mut sorted: Vec<&WalletRound> = all_rounds.to_vec();
    sorted.sort_by(|a, b| (a.close_at(), a.start, a.series().as_ref()).cmp(&(b.close_at(), b.start, b.series().as_ref())));
    evaluate_wallet_sorted(&sorted, first_trade_ms, now, settings, history_from)
}

/// 针对已按 `(close_at, start, series)` 排序切片的零分配快速评估(数学口径与全量扫描 100% 等价)。
fn evaluate_wallet_sorted<R: Borrow<WalletRound>>(
    all_rounds: &[R],
    first_trade_ms: Option<i64>,
    now: i64,
    settings: &AnomalySettings,
    history_from: Option<i64>,
) -> WalletEvaluation {
    let slice_win = |secs: i64| -> &[R] { slice_sorted_between(all_rounds, now.saturating_sub(secs), now) };

    let s_24 = slice_win(86400);
    let s_t1 = slice_win(settings.tier1.window_secs);
    let s_t2 = slice_win(settings.tier2.window_secs);
    let s_t3 = if settings.tier3.window_secs == 86400 { s_24 } else { slice_win(settings.tier3.window_secs) };
    let s_30m = slice_win(settings.short_burst.window_secs);

    // 若 24h 及所有预设窗口都没有已结算轮次, 且不满足新钱包暴利条件, 直接快速返回
    let new_wallet_age_ok = if settings.new_wallet.enabled {
        first_trade_ms.and_then(|ft_ms| {
            let age_secs = now.saturating_sub(ft_ms.div_euclid(1000));
            let max_age_secs = settings.new_wallet.max_age_hours * 3600;
            (age_secs >= 0 && age_secs <= max_age_secs).then_some(age_secs)
        })
    } else {
        None
    };

    if s_24.is_empty() && s_t1.is_empty() && s_t2.is_empty() && s_t3.is_empty() && s_30m.is_empty() && new_wallet_age_ok.is_none() {
        return WalletEvaluation {
            level: 0,
            rules: Vec::new(),
            strategy: "混合方向交易".into(),
            score: 0,
            shift_metrics: Vec::new(),
            shift_insufficient_history: false,
            primary_window: "24h".into(),
        };
    }

    // 仅在某窗口轮次数可能达标时才计算其指标(不达 min_rounds 的窗口数学上不可能触发也不作为 primary_window)
    let w_24 = compute_metrics_impl(s_24, settings, false);
    let w_t3_opt = if settings.tier3.window_secs == 86400 {
        None
    } else if s_t3.len() >= settings.tier3.min_rounds {
        Some(compute_metrics_impl(s_t3, settings, false))
    } else {
        None
    };
    let w_t3_ref: Option<&WindowMetrics> = if settings.tier3.window_secs == 86400 {
        (w_24.rounds >= settings.tier3.min_rounds).then_some(&w_24)
    } else {
        w_t3_opt.as_ref()
    };
    let w_t2_opt = (s_t2.len() >= settings.tier2.min_rounds).then(|| compute_metrics_impl(s_t2, settings, false));
    let w_t1_opt = (s_t1.len() >= settings.tier1.min_rounds).then(|| compute_metrics_impl(s_t1, settings, false));
    let w_30m_opt = (settings.short_burst.enabled && s_30m.len() >= settings.short_burst.min_rounds)
        .then(|| compute_metrics_impl(s_30m, settings, false));

    // 角色过滤(若后台配置只看吃单或只看挂单)
    let role_ok = |m: &WindowMetrics| -> bool {
        match settings.role_filter.as_str() {
            "taker" => m.taker_share.unwrap_or(0.0) >= 0.5,
            "maker" => m.maker_share.unwrap_or(0.0) >= 0.5,
            _ => true,
        }
    };

    let mut rules: Vec<RuleHit> = Vec::new();
    let mut level = 0i64;
    let mut primary_window = "24h".to_string();

    if let Some(w_t3) = w_t3_ref {
        if role_ok(w_t3) && check_tier(w_t3, &settings.tier3, settings.require_ex_top_open) {
            level = 3;
            primary_window = "24h".into();
            rules.push(RuleHit {
                code: "tier3".into(),
                label: "24小时异常盈利".into(),
                detail: format!(
                    "已结算 {} 场 / {} 独立开盘 · 净利 {:+.0} U · ROI {:.1}%",
                    w_t3.rounds,
                    w_t3.open_times,
                    w_t3.pnl as f64 / MICRO,
                    w_t3.roi.unwrap_or(0.0) * 100.0
                ),
                tier: 3,
            });
        }
    }
    if let Some(w_t2) = &w_t2_opt {
        if role_ok(w_t2) && check_tier(w_t2, &settings.tier2, settings.require_ex_top_open) {
            if level < 2 {
                level = 2;
                primary_window = "6h".into();
            }
            rules.push(RuleHit {
                code: "tier2".into(),
                label: "6小时异常盈利".into(),
                detail: format!(
                    "已结算 {} 场 / {} 独立开盘 · 净利 {:+.0} U · ROI {:.1}%",
                    w_t2.rounds,
                    w_t2.open_times,
                    w_t2.pnl as f64 / MICRO,
                    w_t2.roi.unwrap_or(0.0) * 100.0
                ),
                tier: 2,
            });
        }
    }
    if let Some(w_t1) = &w_t1_opt {
        if role_ok(w_t1) && check_tier(w_t1, &settings.tier1, settings.require_ex_top_open) {
            if level < 1 {
                level = 1;
                primary_window = "1h".into();
            }
            rules.push(RuleHit {
                code: "tier1".into(),
                label: "1小时异常盈利".into(),
                detail: format!(
                    "已结算 {} 场 / {} 独立开盘 · 净利 {:+.0} U · ROI {:.1}%",
                    w_t1.rounds,
                    w_t1.open_times,
                    w_t1.pnl as f64 / MICRO,
                    w_t1.roi.unwrap_or(0.0) * 100.0
                ),
                tier: 1,
            });
        }
    }

    // 四.1 新钱包暴利
    if let Some(age_secs) = new_wallet_age_ok {
        let s_72h = slice_win(settings.new_wallet.max_age_hours.max(1) * 3600);
        if s_72h.len() >= settings.new_wallet.min_rounds {
            let w_72h = compute_metrics_impl(s_72h, settings, false);
            if role_ok(&w_72h) {
                let pnl_u = w_72h.pnl as f64 / MICRO;
                let roi_pct = w_72h.roi.unwrap_or(0.0) * 100.0;
                if w_72h.rounds >= settings.new_wallet.min_rounds
                    && pnl_u >= settings.new_wallet.min_pnl_u
                    && roi_pct >= settings.new_wallet.min_roi_pct
                {
                    rules.push(RuleHit {
                        code: "new_wallet_surge".into(),
                        label: "新钱包暴利".into(),
                        detail: format!(
                            "首笔交易距今 {:.1} 小时 · {} 场净利 {:+.0} U · ROI {:.1}%",
                            age_secs as f64 / 3600.0,
                            w_72h.rounds,
                            pnl_u,
                            roi_pct
                        ),
                        tier: 0,
                    });
                }
            }
        }
    }

    // 四.2 低价反转异常盈利
    if settings.low_reversal.enabled && role_ok(&w_24) && w_24.early_rev_rounds >= settings.low_reversal.min_rounds {
        let wr_pct = w_24.early_rev_wins as f64 * 100.0 / w_24.early_rev_rounds as f64;
        let pnl_u = w_24.early_rev_pnl as f64 / MICRO;
        if wr_pct >= settings.low_reversal.min_win_rate_pct && pnl_u >= settings.low_reversal.min_pnl_u {
            rules.push(RuleHit {
                code: "low_price_reversal".into(),
                label: "低价反转异常盈利".into(),
                detail: format!(
                    "24h 开盘 {}s 内低价主动买 {} 场 · 胜率 {:.1}% · 净利 {:+.0} U",
                    settings.low_reversal.max_offset_secs, w_24.early_rev_rounds, wr_pct, pnl_u
                ),
                tier: 0,
            });
        }
    }

    // 四.3 超低价高赔率盈利
    if settings.ultra_low.enabled && role_ok(&w_24) && w_24.ultra_low_rounds >= settings.ultra_low.min_rounds {
        let wr_pct = w_24.ultra_low_wins as f64 * 100.0 / w_24.ultra_low_rounds as f64;
        let pnl_u = w_24.ultra_low_pnl as f64 / MICRO;
        if wr_pct >= settings.ultra_low.min_win_rate_pct && pnl_u >= settings.ultra_low.min_pnl_u {
            rules.push(RuleHit {
                code: "ultra_low_price".into(),
                label: "超低价高赔率盈利".into(),
                detail: format!(
                    "≤{:.0}¢ 参与 {} 场 · 胜率 {:.1}% · 净利 {:+.0} U",
                    settings.ultra_low.max_price * 100.0,
                    w_24.ultra_low_rounds,
                    wr_pct,
                    pnl_u
                ),
                tier: 0,
            });
        }
    }

    // 四.4 连续高胜率(同标的同周期, 且近 24h 净盈亏仍为正, 避免连胜后暴亏仍误报)
    if settings.streak.enabled && role_ok(&w_24) && w_24.pnl > 0 && w_24.best_same_series_streak >= settings.streak.min_streak {
        let spnl_u = w_24.best_same_series_pnl as f64 / MICRO;
        let avg_ok = w_24.best_same_series_avg_price.is_some_and(|p| p <= settings.streak.max_avg_price);
        if spnl_u >= settings.streak.min_pnl_u && avg_ok {
            rules.push(RuleHit {
                code: "high_win_streak".into(),
                label: "连续高胜率".into(),
                detail: format!(
                    "{} 连续盈利 {} 场 · 累计 {:+.0} U · 均价 {:.0}¢",
                    w_24.best_same_series_label,
                    w_24.best_same_series_streak,
                    spnl_u,
                    w_24.best_same_series_avg_price.unwrap_or(0.0) * 100.0
                ),
                tier: 0,
            });
        }
    }

    // 四.5 短时间暴利(30m)
    if let Some(w_30m) = &w_30m_opt {
        if role_ok(w_30m) {
            let pnl_u = w_30m.pnl as f64 / MICRO;
            if pnl_u >= settings.short_burst.min_pnl_u
                && w_30m.rounds >= settings.short_burst.min_rounds
                && w_30m.open_times >= settings.short_burst.min_open_times
            {
                if level == 0 {
                    primary_window = "30m".into();
                }
                rules.push(RuleHit {
                    code: "short_burst".into(),
                    label: "短时间暴利".into(),
                    detail: format!(
                        "{} 分钟内 {} 场 / {} 独立开盘 · 净利 {:+.0} U",
                        settings.short_burst.window_secs / 60,
                        w_30m.rounds,
                        w_30m.open_times,
                        pnl_u
                    ),
                    tier: 0,
                });
            }
        }
    }

    // 四.6 老账户突然异常(对比过去 7 天基线; 先校验当日净利门槛再算 7 天基线, 省去 99% 无效计算)
    let mut shift_metrics: Vec<String> = Vec::new();
    let mut shift_insufficient_history = false;
    if settings.old_shift.enabled && role_ok(&w_24) && w_24.rounds >= settings.old_shift.min_rounds {
        let pnl_24_u = w_24.pnl as f64 / MICRO;
        if pnl_24_u >= settings.old_shift.min_pnl_u {
            let is_old_account =
                first_trade_ms.is_some_and(|ft| now.saturating_sub(ft.div_euclid(1000)) > settings.new_wallet.max_age_hours * 3600);
            let prior_rounds = slice_sorted_between(all_rounds, now.saturating_sub(8 * 86400), now.saturating_sub(86400));
            let base = compute_metrics_impl(prior_rounds, settings, false);
            // 基线实际有几天的数据(最多 7 天; 不知道按 7 天): 以前不管有没有都除以 7, 只有一天数据时平时水平被算小了 7 倍,
            // 稳定赚钱的钱包几乎都会被当成"突然异常"
            let base_days = history_from.map_or(7.0, |from| ((now.saturating_sub(86400) - from) as f64 / 86400.0).clamp(0.0, 7.0));
            let days_text = if base_days >= 6.95 { "7".to_string() } else { format!("{base_days:.1}") };
            if base_days >= 1.0 && base.rounds >= settings.old_shift.min_baseline_rounds {
                let base_daily_pnl = (base.pnl as f64 / MICRO / base_days).max(50.0);
                if pnl_24_u / base_daily_pnl >= settings.old_shift.speed_ratio {
                    shift_metrics.push(format!("盈利速度 {:.1}×", pnl_24_u / base_daily_pnl));
                }
                if let (Some(cur_sz), Some(base_sz)) = (w_24.avg_fill_usd, base.avg_fill_usd) {
                    if base_sz > 1.0 && cur_sz / base_sz >= settings.old_shift.size_ratio {
                        shift_metrics.push(format!("单笔金额 {:.1}×", cur_sz / base_sz));
                    }
                }
                let base_daily_rounds = (base.rounds as f64 / base_days).max(1.0);
                if w_24.rounds as f64 / base_daily_rounds >= settings.old_shift.freq_ratio {
                    shift_metrics.push(format!("交易频率 {:.1}×", w_24.rounds as f64 / base_daily_rounds));
                }
                if let (Some(cw), Some(bw)) = (w_24.win_rate, base.win_rate) {
                    let diff = (cw - bw) * 100.0;
                    if diff >= settings.old_shift.win_rate_delta_pct && cw >= 0.55 {
                        shift_metrics.push(format!("胜率 +{diff:.1}pp"));
                    }
                }
                if let (Some(cr), Some(br)) = (w_24.roi, base.roi) {
                    let diff = (cr - br) * 100.0;
                    if diff >= settings.old_shift.roi_delta_pct && cr >= 0.12 {
                        shift_metrics.push(format!("ROI +{diff:.1}pp"));
                    }
                }
                if !shift_metrics.is_empty() {
                    rules.push(RuleHit {
                        code: "old_account_shift".into(),
                        label: "老账户突然异常".into(),
                        detail: format!("对比前 {days_text} 天基线: {}", shift_metrics.join("、")),
                        tier: 0,
                    });
                }
            } else if base_days >= 3.0 && (is_old_account || !prior_rounds.is_empty()) {
                // 休眠老号(如沉睡多日只有几笔历史甚至亏损, 当日突然暴赚)。至少要有 3 天数据才说得上"休眠":
                // 刚部署时手上没有之前的数据, 不能把每个老号都当成刚醒过来
                let roi_pct = w_24.roi.unwrap_or(0.0) * 100.0;
                if roi_pct >= 12.0 {
                    shift_insufficient_history = true;
                    shift_metrics.push("休眠/低频老号突增".into());
                    rules.push(RuleHit {
                        code: "old_account_shift".into(),
                        label: "老账户突然异常(历史样本不足)".into(),
                        detail: format!(
                            "前 {} 天仅 {} 场基线 · 当日 {} 场净利 {:+.0} U · ROI {:.1}%",
                            days_text, base.rounds, w_24.rounds, pnl_24_u, roi_pct
                        ),
                        tier: 0,
                    });
                }
            }
        }
    }

    let ref_m = match primary_window.as_str() {
        "30m" => w_30m_opt.as_ref().unwrap_or(&w_24),
        "1h" => w_t1_opt.as_ref().unwrap_or(&w_24),
        "6h" => w_t2_opt.as_ref().unwrap_or(&w_24),
        _ => &w_24,
    };
    let strategy = infer_strategy(ref_m, &rules);
    let mut score = level * 25 + (rules.iter().filter(|r| r.tier == 0).count() as i64) * 15;
    if let Some(roi) = w_24.roi {
        score += (roi * 40.0).clamp(0.0, 20.0) as i64;
    }
    score = score.clamp(0, 100);

    WalletEvaluation {
        level,
        rules,
        strategy,
        score,
        shift_metrics,
        shift_insufficient_history,
        primary_window,
    }
}

/// 解析 `rounds` 表的一条 `RawRound` 进内存结构。
pub fn index_round_from_raw(
    series: &str,
    interval: i64,
    start: i64,
    fetched_at: i64,
    raw_meta: &str,
    raw_data: Option<&[u8]>,
    signals: Option<&HashMap<String, RoundSignal>>,
) -> Option<IndexedRoundBundle> {
    let meta = parse_meta(raw_meta).ok()?;
    let win = win_of(&meta).or_else(|| meta.get("win").and_then(int_of).filter(|w| *w == 2));
    let stats = decode_stats(raw_data).ok()?;
    let (asset_str, _) = market_asset(series);
    let label_str = market_label(series, interval);
    let series_arc = intern_str(series);
    let asset_arc = intern_str(&asset_str);
    let label_arc = intern_str(&label_str);
    let market_arc = Arc::new(RoundMarket { series: Arc::clone(&series_arc), asset: Arc::clone(&asset_arc), label: label_arc, interval });
    let path_early = meta
        .get("path")
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(1))
        .and_then(float_of);
    let round = IndexedRound {
        series: Arc::clone(&series_arc),
        asset: Arc::clone(&asset_arc),
        start,
        close_at: start + interval,
        fetched_at,
        win,
        start_price: meta.get("startPrice").and_then(float_of),
        end_price: meta.get("endPrice").and_then(float_of),
        path_early,
    };
    let mut rows = Vec::with_capacity(stats.len());
    for (spelling, vals) in stats {
        if vals.len() < 21 {
            continue;
        }
        let key = spelling.to_ascii_lowercase();
        let buy = record_buy(&vals);
        let sell = record_sell(&vals);
        let volume = buy + sell;
        let sig = signals.and_then(|m| m.get(&key)).cloned();
        let taker_fills = sig.as_ref().map(|s| s.taker_fills).unwrap_or_else(|| {
            if volume > 0 && vals[f::MAKER_VOLUME] == 0 {
                vals[f::FILLS]
            } else if volume > 0 && vals[f::MAKER_VOLUME] >= volume {
                0
            } else {
                ((vals[f::FILLS] as f64) * ((volume - vals[f::MAKER_VOLUME]).max(0) as f64 / volume.max(1) as f64)).round() as i64
            }
        });
        rows.push((
            key,
            spelling,
            WalletRound::new(Arc::clone(&market_arc), WalletRoundParts {
                start,
                win,
                pnl: vals[f::PNL],
                maker_volume: vals[f::MAKER_VOLUME],
                fills: vals[f::FILLS],
                taker_fills,
                buy_a: vals[f::BUY_A],
                buy_shares_a: vals[f::BUY_SHARES_A],
                sell_a: vals[f::SELL_A],
                sell_shares_a: vals[f::SELL_SHARES_A],
                buy_b: vals[f::BUY_B],
                buy_shares_b: vals[f::BUY_SHARES_B],
                sell_b: vals[f::SELL_B],
                sell_shares_b: vals[f::SELL_SHARES_B],
                t_first: vals[f::T_FIRST],
                t_last: vals[f::T_LAST],
                buy_pre: vals[f::BUY_PRE],
                signal: sig,
            }),
        ));
    }
    Some((round, rows))
}

#[derive(Default)]
struct IndexState {
    /// `(series, start)` -> `IndexedRound`
    rounds: HashMap<(Arc<str>, i64), IndexedRound>,
    /// 小写地址 -> 原始大小写拼写
    spellings: HashMap<String, String>,
    /// 小写地址 -> 按 `(close_at, start, series)` 排序的近 8 天轮次记录
    by_wallet: HashMap<String, Vec<WalletRound>>,
    /// 缓存已知首次交易时间(Unix ms)
    first_trades: HashMap<String, i64>,
    /// 重点追踪名单(镜像 SQLite `anomaly_watch`)
    watch: HashMap<String, AnomalyWatchRecord>,
    /// 每个市场已同步到的 `Cache::series_version`
    synced_series_ver: HashMap<String, u64>,
    synced_rounds_ver: u64,
    synced_accts_ver: u64,
    seeded_index: bool,
    last_evict_at: i64,
    /// 索引内容变更代数(增改/淘汰轮次或首次交易时间变化时递增)
    index_gen: u64,
    /// 重点追踪名单变更代数(增改/删 watch 时递增)
    watch_gen: u64,
    /// 启动后首轮水位是否建立(首次启动把已有历史记入基线, 不对重启前旧轮次刷屏推送)
    seeded: bool,
}

impl IndexState {
    fn upsert_round(&mut self, round: IndexedRound, rows: Vec<(String, String, WalletRound)>) {
        let key = (Arc::clone(&round.series), round.start);
        let existed = self.rounds.insert(key.clone(), round).is_some();
        if existed {
            // 这一轮重拉过(核对、补拉): 先去掉旧的记录。以前另存了一份"每一轮有哪些钱包"(每条记录多一个地址字符串,
            // 8 天的 BTC 5 分钟就是几百万条), 重拉不常有, 直接把各个钱包的记录过一遍
            self.by_wallet.retain(|_, list| {
                list.retain(|r| !(r.start == key.1 && r.series().as_ref() == key.0.as_ref()));
                !list.is_empty()
            });
        }
        for (addr, spelling, row) in rows {
            if !self.spellings.contains_key(&addr) {
                self.spellings.insert(addr.clone(), spelling);
            }
            let list = self.by_wallet.entry(addr).or_default();
            // 一个钱包 8 天可能有上千条, 每条约 300 字节: 满了只多留八分之一(默认是翻倍, 空着的能占到一半)
            if list.len() == list.capacity() {
                list.reserve_exact(list.len() / 8 + 4);
            }
            // 常规冷启动与增量拉取均按时间升序到达, O(1) 尾插快路径
            let append = list.last().is_none_or(|x| {
                (x.close_at(), x.start, x.series().as_ref()) <= (row.close_at(), row.start, row.series().as_ref())
            });
            if append {
                list.push(row);
            } else {
                let pos = list.partition_point(|x| {
                    (x.close_at(), x.start, x.series().as_ref()) <= (row.close_at(), row.start, row.series().as_ref())
                });
                list.insert(pos, row);
            }
        }
    }

    fn evict_before(&mut self, cutoff: i64) -> bool {
        let before = self.rounds.len();
        self.rounds.retain(|_, r| r.close_at >= cutoff);
        if self.rounds.len() == before {
            return false;
        }
        // 每个钱包的记录按收盘时间从早到晚排着: 去掉前面过期的那一段; 一条都不剩的钱包连同它的拼写一起去掉
        // (以前拼写表只进不出, 见过的钱包越攒越多)
        let spellings = &mut self.spellings;
        self.by_wallet.retain(|addr, list| {
            let stale = list.partition_point(|r| r.close_at() < cutoff);
            if stale > 0 {
                list.drain(..stale);
                if list.capacity() > 2 * list.len() + 8 {
                    list.shrink_to_fit();
                }
            }
            if list.is_empty() {
                spellings.remove(addr);
                return false;
            }
            true
        });
        true
    }
}

/// 独立于重索引锁的轻量运行态摘要(供 `/api/meta` 与 `/api/anomalysettings` 零阻塞读取)。
#[derive(Clone, Debug, Default)]
struct EngineStatus {
    alerts_sent: u64,
    last_alert_at: Option<i64>,
    last_sync_at: i64,
    last_error: Option<String>,
    tracked_count: usize,
    ignored_count: usize,
}

/// 全站钱包评估缓存快照(按 `index_gen + settings_gen + 10s 时间桶` 复用)。
struct EvalSnapshot {
    index_gen: u64,
    settings_gen: u64,
    now_bucket: i64,
    evals: HashMap<String, WalletEvaluation>,
    tier1: usize,
    tier2: usize,
    tier3: usize,
    special: usize,
    active: usize,
    assets: Vec<String>,
    total_wallets: usize,
    indexed_rounds: usize,
}

/// 市场元信息(给后台线程和增量刷新用, 不持有 `&Market` 生命周期)。
#[derive(Clone, Debug)]
pub struct MarketMeta {
    pub series: String,
    pub interval: i64,
}

/// 列表查询参数(对应第九节筛选与排序)。
#[derive(Clone, Debug)]
pub struct ListFilter {
    pub window: String,
    pub asset: String,
    pub interval: Option<i64>,
    pub role: String,
    pub age: String,
    pub min_pnl_u: Option<f64>,
    pub status: String,
    pub sort: String,
    pub dir: String,
    pub only_alerted: bool,
    pub limit: usize,
}

impl Default for ListFilter {
    fn default() -> Self {
        ListFilter {
            window: "24h".into(),
            asset: String::new(),
            interval: None,
            role: "all".into(),
            age: "all".into(),
            min_pnl_u: None,
            status: "all".into(),
            sort: "pnl".into(),
            dir: "desc".into(),
            only_alerted: false,
            limit: 120,
        }
    }
}

type BadgesCache = Option<(u64, u64, u64, i64, Arc<Value>)>;
type CohortsCache = HashMap<(String, String), (u64, i64, Value)>;

pub struct AnomalyEngine {
    cache: Arc<Cache>,
    api: Option<SharedApi>,
    accounts: Arc<Accounts>,
    telegram: Arc<TelegramNotifier>,
    zone: Zone,
    log: Log,
    settings_path: Option<PathBuf>,
    settings: Mutex<AnomalySettings>,
    settings_gen: AtomicU64,
    /// 串行合并并发 `sync_index`(防止冷启动时多个线程同时全量扫库并重复 upsert)
    sync_lock: Mutex<()>,
    state: Mutex<IndexState>,
    status_meta: Mutex<EngineStatus>,
    eval_cache: Mutex<Option<Arc<EvalSnapshot>>>,
    badges_cache: Mutex<BadgesCache>,
    markets: Mutex<Vec<MarketMeta>>,
    http_agent: Mutex<Option<ureq::Agent>>,
    binance_cache: Mutex<KlineCache>,
    binance_down_until: AtomicI64,
    profile_ext_cache: Mutex<ProfileExtCache>,
    cohorts_cache: Mutex<CohortsCache>,
    bsc_rpc_url: Option<String>,
    bscscan_key: Option<String>,
    etherscan_v2_url: String,
    protocol_contracts: HashSet<String>,
    binance_enabled: bool,
    signal: Arc<Signal>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl AnomalyEngine {
    pub fn new(
        cache: Arc<Cache>,
        api: Option<SharedApi>,
        accounts: Arc<Accounts>,
        telegram: Arc<TelegramNotifier>,
        zone: Zone,
        settings_path: Option<PathBuf>,
        log: Log,
    ) -> AnomalyEngine {
        let settings = match &settings_path {
            Some(path) => match AnomalySettings::load(path) {
                Ok(cfg) => cfg,
                Err(err) => {
                    (log)(&format!("[注意] {err}, 已回退到默认异常检测阈值"));
                    AnomalySettings::default()
                }
            },
            None => AnomalySettings::default(),
        };
        let watch = cache.load_anomaly_watch().unwrap_or_default();
        let tracked_count = watch.values().filter(|w| w.status != "ignored").count();
        let ignored_count = watch.values().filter(|w| w.status == "ignored").count();
        let accts_ver = cache.accounts_version();
        let first_trades = cache.all_first_trades().unwrap_or_default();
        let env_non_empty = |name: &str| {
            std::env::var(name).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        };
        let bsc_rpc_url = env_non_empty(BSC_RPC_ENV);
        let bscscan_key = env_non_empty(ETHERSCAN_KEY_ENV).or_else(|| env_non_empty(BSCSCAN_KEY_ENV));
        let etherscan_v2_url = env_non_empty(ETHERSCAN_V2_URL_ENV)
            .map(|s| s.trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_ETHERSCAN_V2_URL.to_string());
        let mut protocol_contracts: HashSet<String> = HashSet::from([
            "0x0000000000000000000000000000000000000000".to_string(),
            "0x000000000000000000000000000000000000dead".to_string(),
        ]);
        if let Ok(extra) = std::env::var(PROTOCOL_CONTRACTS_ENV) {
            for item in extra.split(|c: char| c == ',' || c.is_whitespace()) {
                let addr = item.trim().to_ascii_lowercase();
                if addr.starts_with("0x") && addr.len() == 42 {
                    protocol_contracts.insert(addr);
                }
            }
        }
        let binance_enabled = std::env::var(BINANCE_KLINE_ENV)
            .ok()
            .map(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
            .unwrap_or(true);
        let init = IndexState {
            watch,
            first_trades,
            synced_accts_ver: accts_ver,
            index_gen: 1,
            watch_gen: 1,
            ..Default::default()
        };
        let status_meta = EngineStatus {
            tracked_count,
            ignored_count,
            ..Default::default()
        };
        AnomalyEngine {
            cache,
            api,
            accounts,
            telegram,
            zone,
            log,
            settings_path,
            settings: Mutex::new(settings),
            settings_gen: AtomicU64::new(1),
            sync_lock: Mutex::new(()),
            state: Mutex::new(init),
            status_meta: Mutex::new(status_meta),
            eval_cache: Mutex::new(None),
            badges_cache: Mutex::new(None),
            markets: Mutex::new(Vec::new()),
            http_agent: Mutex::new(None),
            binance_cache: Mutex::new(HashMap::new()),
            binance_down_until: AtomicI64::new(0),
            profile_ext_cache: Mutex::new(HashMap::new()),
            cohorts_cache: Mutex::new(HashMap::new()),
            bsc_rpc_url,
            bscscan_key,
            etherscan_v2_url,
            protocol_contracts,
            binance_enabled,
            signal: Arc::new(Signal::new()),
            thread: Mutex::new(None),
        }
    }

    fn shared_agent(&self) -> Option<ureq::Agent> {
        let mut slot = locked(&self.http_agent);
        if let Some(agent) = slot.as_ref() {
            return Some(agent.clone());
        }
        let built = crate::api::build_agent(true).ok()?;
        *slot = Some(built.clone());
        Some(built)
    }

    fn refresh_watch_counts(&self, watch: &HashMap<String, AnomalyWatchRecord>) {
        let tracked = watch.values().filter(|w| w.status != "ignored").count();
        let ignored = watch.values().filter(|w| w.status == "ignored").count();
        let mut meta = locked(&self.status_meta);
        meta.tracked_count = tracked;
        meta.ignored_count = ignored;
    }

    pub fn bind_markets(&self, markets: &[Market]) {
        let list: Vec<MarketMeta> = markets
            .iter()
            .map(|m| MarketMeta { series: m.series().to_string(), interval: m.engine.interval })
            .collect();
        *locked(&self.markets) = list;
        locked(&self.state).seeded_index = false;
    }

    /// 新轮次结算入库时唤醒后台增量检测(不阻塞同步线程)。
    pub fn notify_settled(&self) {
        self.signal.wake();
    }

    pub fn start(self: &Arc<Self>, clock: Arc<dyn Fn() -> f64 + Send + Sync>) {
        let mut slot = locked(&self.thread);
        if slot.is_some() {
            return;
        }
        let me = Arc::clone(self);
        let handle = std::thread::Builder::new()
            .name("anomaly-monitor".into())
            .spawn(move || me.run_loop(clock))
            .ok();
        *slot = handle;
    }

    pub fn stop(&self) {
        self.signal.stop();
        if let Some(handle) = locked(&self.thread).take() {
            let _ = handle.join();
        }
    }

    fn run_loop(&self, clock: Arc<dyn Fn() -> f64 + Send + Sync>) {
        // 启动时先建立基线(把历史已有触发记入 watch 而不对旧轮刷屏发 TG)
        let now = clock() as i64;
        let _ = guarded(|| self.sync_and_scan(now, true));
        // 连着出错几次了: 出错以后等得越来越久(1、2、4 分钟, 最多 5 分钟), 不一直重试、不刷屏
        let mut failures = 0u32;
        while !self.signal.stopped() {
            let wait = if failures == 0 { SWEEP_SECS } else { (SWEEP_SECS * f64::from(1u32 << failures.min(3))).min(300.0) };
            if self.signal.wait(wait) {
                break;
            }
            // 被叫醒(有轮次结算了): 整点常有几个市场同时结算, 稍等 3 秒合并成一次增量扫描。
            // 叫醒的记号要清掉 —— 以前没清, 第一次被叫醒以后每一次等待都立刻返回, 这个线程就一直空转、占满一个核
            if self.signal.woken() && self.signal.pause(DEBOUNCE_SECS) {
                break;
            }
            self.signal.clear();
            if self.signal.stopped() {
                break;
            }
            let now = clock() as i64;
            let outcome = match guarded(|| self.sync_and_scan(now, false)) {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(fail)) => Err(fail.to_string()),
                Err(panic) => Err(panic),
            };
            match outcome {
                Ok(()) => failures = 0,
                Err(err) => {
                    failures = failures.saturating_add(1);
                    if failures <= 3 || failures.is_multiple_of(10) {
                        (self.log)(&format!("[注意] 异常盈利检测后台线程出错(连着第 {failures} 次): {err}"));
                    }
                    locked(&self.status_meta).last_error = Some(err);
                }
            }
        }
    }

    pub fn settings(&self) -> AnomalySettings {
        locked(&self.settings).clone()
    }

    pub fn update_settings(&self, patch: &Value) -> Out<Value> {
        let mut next = locked(&self.settings).clone();
        next.apply_patch(patch)?;
        let left_out = next.left_out(patch);
        if !left_out.is_empty() {
            return Err(Fail::bad(format!("这几项超出范围, 没有保存: {}", left_out.join("、"))));
        }
        if let Some(path) = &self.settings_path {
            next.save(path)?;
        }
        *locked(&self.settings) = next.clone();
        self.settings_gen.fetch_add(1, Ordering::Release);
        *locked(&self.eval_cache) = None;
        *locked(&self.badges_cache) = None;
        self.signal.wake();
        Ok(self.settings_payload(&next))
    }

    fn settings_payload(&self, cfg: &AnomalySettings) -> Value {
        let meta = locked(&self.status_meta).clone();
        json!({
            "settings": cfg.to_json(),
            "persisted": self.settings_path.is_some(),
            "tgConfigured": self.telegram.is_configured(),
            "bscRpcConfigured": self.bsc_rpc_url.is_some(),
            "bscscanConfigured": self.bscscan_key.is_some(),
            "binanceEnabled": self.binance_enabled,
            "alertsSent": meta.alerts_sent,
            "lastAlertAt": meta.last_alert_at,
            "lastSyncAt": meta.last_sync_at,
            "lastError": meta.last_error,
            "trackedCount": meta.tracked_count,
            "ignoredCount": meta.ignored_count,
        })
    }

    pub fn status_summary(&self) -> Value {
        let cfg = self.settings();
        self.settings_payload(&cfg)
    }

    /// 增量同步 SQLite 最近 8 天内新增或重新核对过的已结算轮次(并发合并 + 分批落内存 + 无变更零 SQLite 快速路径)。
    pub fn sync_index(&self, now: i64) -> Out<usize> {
        // 零 SQLite 快速路径: 仅当本进程缓存版本号未变且未到定期淘汰周期时直接返回
        let rounds_ver = self.cache.rounds_version();
        let accts_ver = self.cache.accounts_version();
        {
            let st = locked(&self.state);
            if st.seeded_index
                && st.synced_rounds_ver == rounds_ver
                && st.synced_accts_ver == accts_ver
                && now >= st.last_evict_at
                && now.saturating_sub(st.last_evict_at) < 300
            {
                return Ok(0);
            }
        }

        // 串行合并并发冷启动/增量刷新, 杜绝双线程重复解码同一批轮次
        let _sync_guard = locked(&self.sync_lock);
        let rounds_ver = self.cache.rounds_version();
        let accts_ver = self.cache.accounts_version();
        let markets = locked(&self.markets).clone();
        if markets.is_empty() {
            return Ok(0);
        }
        let cutoff = now.saturating_sub(KEEP_WINDOW_SECS);

        let (seeded_index, prev_rounds_ver, prev_accts_ver, prev_evict_at, series_vers_prev) = {
            let st = locked(&self.state);
            if st.seeded_index
                && st.synced_rounds_ver == rounds_ver
                && st.synced_accts_ver == accts_ver
                && now >= st.last_evict_at
                && now.saturating_sub(st.last_evict_at) < 300
            {
                return Ok(0);
            }
            (
                st.seeded_index,
                st.synced_rounds_ver,
                st.synced_accts_ver,
                st.last_evict_at,
                st.synced_series_ver.clone(),
            )
        };

        let mut total_added = 0usize;
        let mut updated_series_vers: Vec<(String, u64)> = Vec::new();

        if !seeded_index || prev_rounds_ver != rounds_ver {
            // 仅检查发生写入(或尚未首次建索引)的市场, 避免每次扫全部 29 个系列
            let dirty_markets: Vec<(MarketMeta, u64)> = markets
                .iter()
                .filter_map(|m| {
                    let cur_v = self.cache.series_version(&m.series);
                    let prev_v = series_vers_prev.get(&m.series).copied();
                    if !seeded_index || prev_v != Some(cur_v) {
                        Some((m.clone(), cur_v))
                    } else {
                        None
                    }
                })
                .collect();

            for (m, cur_v) in dirty_markets {
                let series_arc = intern_str(&m.series);
                let headers = self.cache.settled_round_headers(&m.series, cutoff.saturating_sub(m.interval))?;
                let changed: Vec<(i64, i64)> = {
                    let st = locked(&self.state);
                    headers
                        .into_iter()
                        .filter(|&(start, fetched_at)| {
                            start + m.interval >= cutoff
                                && st.rounds.get(&(Arc::clone(&series_arc), start)).map(|r| r.fetched_at) != Some(fetched_at)
                        })
                        .collect()
                };

                // 分批读取、解压并插入, 每次只在落内存时短时持有 `state` 锁, 限制冷启动峰值 RSS
                for chunk in changed.chunks(SYNC_CHUNK_ROUNDS) {
                    let starts: Vec<i64> = chunk.iter().map(|(s, _)| *s).collect();
                    let fetched_map: HashMap<i64, i64> = chunk.iter().copied().collect();
                    let raw_rows = self.cache.raw_rounds_exact(&m.series, &starts, true)?;
                    let sig_map = self.cache.round_signals(&m.series, &starts).unwrap_or_default();
                    let mut batch: Vec<IndexedRoundBundle> = Vec::with_capacity(raw_rows.len());
                    for raw in raw_rows {
                        if raw.state != "settled" {
                            continue;
                        }
                        let fetched_at = fetched_map.get(&raw.start).copied().unwrap_or(now);
                        if let Some(item) = index_round_from_raw(
                            &m.series,
                            m.interval,
                            raw.start,
                            fetched_at,
                            &raw.meta,
                            raw.data.as_deref(),
                            sig_map.get(&raw.start),
                        ) {
                            batch.push(item);
                        }
                    }
                    if !batch.is_empty() {
                        total_added += batch.len();
                        let mut st = locked(&self.state);
                        for (round, rows) in batch {
                            st.upsert_round(round, rows);
                        }
                        st.index_gen = st.index_gen.wrapping_add(1);
                    }
                }
                updated_series_vers.push((m.series, cur_v));
            }
        }

        let fresh_first_trades = if !seeded_index || prev_accts_ver != accts_ver {
            Some(self.cache.all_first_trades().unwrap_or_default())
        } else {
            None
        };

        let need_evict = !seeded_index || now < prev_evict_at || now.saturating_sub(prev_evict_at) >= 300;
        {
            let mut st = locked(&self.state);
            let mut changed_any = total_added > 0;
            for (s, v) in updated_series_vers {
                st.synced_series_ver.insert(s, v);
            }
            if let Some(ft) = fresh_first_trades {
                if ft != st.first_trades {
                    changed_any = true;
                }
                st.first_trades = ft;
                st.synced_accts_ver = accts_ver;
            }
            if need_evict {
                if st.evict_before(cutoff) {
                    changed_any = true;
                }
                st.last_evict_at = now;
            }
            st.synced_rounds_ver = rounds_ver;
            st.seeded_index = true;
            if changed_any {
                st.index_gen = st.index_gen.wrapping_add(1);
            }
        }
        locked(&self.status_meta).last_sync_at = now;
        Ok(total_added)
    }

    /// 读取或重算全站钱包评估快照(在索引/配置/10秒时间桶未变时 O(1) 复用)。
    fn eval_snapshot(&self, cfg: &AnomalySettings, now: i64) -> Arc<EvalSnapshot> {
        let settings_gen = self.settings_gen.load(Ordering::Acquire);
        let now_bucket = now.div_euclid(EVAL_CACHE_BUCKET_SECS);
        let index_gen = locked(&self.state).index_gen;
        if let Some(hit) = locked(&self.eval_cache).as_ref() {
            if hit.index_gen == index_gen && hit.settings_gen == settings_gen && hit.now_bucket == now_bucket {
                return Arc::clone(hit);
            }
        }
        let st = locked(&self.state);
        let cur_index_gen = st.index_gen;
        let history_from = st.rounds.values().map(|round| round.close_at).min();
        let mut evals = HashMap::with_capacity(st.by_wallet.len());
        let mut tier1 = 0usize;
        let mut tier2 = 0usize;
        let mut tier3 = 0usize;
        let mut special = 0usize;
        let mut active = 0usize;
        for (addr, rounds) in &st.by_wallet {
            let ft = st.first_trades.get(addr).copied();
            let eval = evaluate_wallet_sorted(rounds, ft, now, cfg, history_from);
            if eval.level == 3 {
                tier3 += 1;
            } else if eval.level == 2 {
                tier2 += 1;
            } else if eval.level == 1 {
                tier1 += 1;
            }
            if eval.rules.iter().any(|r| r.tier == 0) {
                special += 1;
            }
            if eval.triggered() {
                active += 1;
            }
            evals.insert(addr.clone(), eval);
        }
        let mut assets_set: HashSet<&str> = HashSet::new();
        for r in st.rounds.values() {
            assets_set.insert(r.asset.as_ref());
        }
        let mut assets: Vec<String> = assets_set.into_iter().map(str::to_string).collect();
        assets.sort();
        let snap = Arc::new(EvalSnapshot {
            index_gen: cur_index_gen,
            settings_gen,
            now_bucket,
            evals,
            tier1,
            tier2,
            tier3,
            special,
            active,
            assets,
            total_wallets: st.by_wallet.len(),
            indexed_rounds: st.rounds.len(),
        });
        drop(st);
        *locked(&self.eval_cache) = Some(Arc::clone(&snap));
        snap
    }

    /// 同步增量轮次并执行一次全站异常扫描; `seed_only = true` 时仅建立基线不推送 Telegram。
    pub fn sync_and_scan(&self, now: i64, seed_only: bool) -> Out<usize> {
        let _ = self.sync_index(now)?;
        let cfg = self.settings();
        if !cfg.enabled {
            return Ok(0);
        }
        let snap = self.eval_snapshot(&cfg, now);
        let candidates: Vec<(String, String, WalletEvaluation, WindowMetrics, Option<i64>)> = {
            let st = locked(&self.state);
            let mut hits = Vec::new();
            for (addr, eval) in &snap.evals {
                if !eval.triggered() {
                    continue;
                }
                let Some(rounds) = st.by_wallet.get(addr) else {
                    continue;
                };
                let ft = st.first_trades.get(addr).copied();
                let win_secs = parse_window_secs(&eval.primary_window).map(|(_, s)| s).unwrap_or(86400);
                let win_slice = slice_sorted_between(rounds, now.saturating_sub(win_secs), now);
                let metrics = compute_metrics_impl(win_slice, &cfg, true);
                let spelling = st.spellings.get(addr).cloned().unwrap_or_else(|| addr.clone());
                hits.push((addr.clone(), spelling, eval.clone(), metrics, ft));
            }
            hits
        };

        let mut pushed = 0usize;
        let cooldown_secs = cfg.cooldown_mins.max(0) * 60;
        let delta_micro = (cfg.delta_pnl_u * MICRO) as i64;
        let cand_addrs: Vec<&str> = candidates.iter().map(|(a, _, _, _, _)| a.as_str()).collect();
        let names = self.cache.names_of(&cand_addrs).unwrap_or_default();

        for (addr, spelling, eval, metrics, first_trade_ms) in candidates {
            let eff_level = eval.effective_level();
            let rules_csv = eval.rule_codes_csv();
            let prev = locked(&self.state).watch.get(&addr).cloned();
            if let Some(w) = &prev {
                if w.status == "ignored" {
                    continue;
                }
            }
            let should_alert = match &prev {
                None => true,
                Some(w) if w.last_alert_at == 0 => true,
                Some(w) => {
                    let level_up = eff_level > w.last_level
                        || (!rules_csv.is_empty() && rules_csv != w.last_rules && rules_csv.len() > w.last_rules.len());
                    let pnl_jump = metrics.pnl - w.last_pnl >= delta_micro && delta_micro > 0;
                    let strategy_shift =
                        cfg.alert_on_strategy_change && !w.last_strategy.is_empty() && w.last_strategy != eval.strategy && metrics.pnl > 0;
                    let cooled_with_gain = now.saturating_sub(w.last_alert_at) >= cooldown_secs
                        && metrics.pnl > w.last_pnl
                        && metrics.last_trade > w.last_alert_at;
                    level_up || pnl_jump || strategy_shift || cooled_with_gain
                }
            };
            if !should_alert {
                continue;
            }
            let watch_rec = AnomalyWatchRecord {
                address: addr.clone(),
                status: prev.as_ref().map(|w| w.status.clone()).unwrap_or_else(|| "auto".into()),
                first_alert_at: prev.as_ref().map(|w| w.first_alert_at).unwrap_or(now),
                last_alert_at: now,
                last_level: prev.as_ref().map(|w| w.last_level.max(eff_level)).unwrap_or(eff_level),
                last_pnl: metrics.pnl,
                last_strategy: eval.strategy.clone(),
                last_rules: rules_csv.clone(),
                note: prev.as_ref().map(|w| w.note.clone()).unwrap_or_default(),
            };
            let _ = self.cache.upsert_anomaly_watch(&watch_rec);
            {
                let mut st = locked(&self.state);
                st.watch.insert(addr.clone(), watch_rec);
                st.watch_gen = st.watch_gen.wrapping_add(1);
                self.refresh_watch_counts(&st.watch);
            }

            if seed_only {
                continue;
            }

            // 首次触发时顺便异步查精确首笔时间(不阻塞)
            if first_trade_ms.is_none() && self.api.is_some() {
                let _ = self.accounts.lookup(&addr);
            }
            let name = names.get(&addr).cloned().unwrap_or_default();
            let snapshot = json!({
                "address": spelling,
                "name": name,
                "triggeredAt": now,
                "level": eff_level,
                "window": eval.primary_window,
                "strategy": eval.strategy,
                "rules": eval.rules.iter().map(|r| json!({"code": r.code, "label": r.label, "detail": r.detail, "tier": r.tier})).collect::<Vec<_>>(),
                "pnl": metrics.pnl,
                "invested": metrics.invested,
                "roi": metrics.roi,
                "rounds": metrics.rounds,
                "wins": metrics.wins,
                "losses": metrics.losses,
                "openTimes": metrics.open_times,
                "winRate": metrics.win_rate,
                "takerShare": metrics.taker_share,
                "byMarket": metrics.by_market.iter().take(6).map(|m| json!({"series": m.series, "label": m.label, "pnl": m.pnl, "rounds": m.rounds})).collect::<Vec<_>>(),
            });

            // 异常盈利报警仅写入看板存档与持续追踪，不发送 Telegram 私信（平局提醒仍正常推送）
            let alert_rec = AnomalyAlertRecord {
                id: 0,
                address: addr.clone(),
                level: eff_level,
                rules: eval.rules.iter().map(|r| r.label.as_str()).collect::<Vec<_>>().join(" / "),
                strategy: eval.strategy.clone(),
                triggered_at: now,
                window_pnl: metrics.pnl,
                roi: metrics.roi,
                tg_sent: false,
                snapshot: dumps(&snapshot, Json::COMPACT),
            };
            if self.cache.save_anomaly_alert(&alert_rec).is_ok() {
                pushed += 1;
                let mut meta = locked(&self.status_meta);
                meta.alerts_sent += 1;
                meta.last_alert_at = Some(now);
            }
        }
        if seed_only {
            locked(&self.state).seeded = true;
        }
        Ok(pushed)
    }

    pub fn send_test_alert(&self, _now: i64) -> Out<Value> {
        Err(Fail::bad("异常盈利监控已改为仅在看板存档展示，不再发送 Telegram 私信（平局提醒不受影响）"))
    }

    /// 供现有排行榜/汇总页/地址页使用的轻量异常摘要表(小写地址 -> {level, score, strategy, rules})。
    pub fn badges(&self, now: i64) -> Out<Value> {
        let _ = self.sync_index(now)?;
        let settings_gen = self.settings_gen.load(Ordering::Acquire);
        let now_bucket = now.div_euclid(EVAL_CACHE_BUCKET_SECS);
        let (index_gen, watch_gen) = {
            let st = locked(&self.state);
            (st.index_gen, st.watch_gen)
        };
        if let Some((ig, sg, wg, nb, cached)) = locked(&self.badges_cache).as_ref() {
            if *ig == index_gen && *sg == settings_gen && *wg == watch_gen && *nb == now_bucket {
                return Ok((**cached).clone());
            }
        }

        let cfg = self.settings();
        let snap = self.eval_snapshot(&cfg, now);
        let (map, cur_watch_gen) = {
            let st = locked(&self.state);
            let mut map = serde_json::Map::new();
            for (addr, eval) in &snap.evals {
                let watch = st.watch.get(addr);
                if !eval.triggered() && watch.is_none_or(|w| w.status != "pinned") {
                    continue;
                }
                map.insert(
                    addr.clone(),
                    json!({
                        "level": eval.effective_level(),
                        "score": eval.score,
                        "strategy": eval.strategy,
                        "status": watch.map(|w| w.status.as_str()).unwrap_or(""),
                        "rules": eval.rules.iter().map(|r| &r.label).collect::<Vec<_>>(),
                    }),
                );
            }
            for (addr, w) in &st.watch {
                if w.status == "pinned" && !map.contains_key(addr) {
                    map.insert(
                        addr.clone(),
                        json!({
                            "level": w.last_level,
                            "score": 0,
                            "strategy": w.last_strategy,
                            "status": "pinned",
                            "rules": [],
                        }),
                    );
                }
            }
            (Value::Object(map), st.watch_gen)
        };
        let arc = Arc::new(map);
        *locked(&self.badges_cache) = Some((snap.index_gen, snap.settings_gen, cur_watch_gen, snap.now_bucket, Arc::clone(&arc)));
        Ok((*arc).clone())
    }

    /// 异常盈利排行榜(`/api/anomalies`)。
    pub fn list(&self, filter: &ListFilter, now: i64) -> Out<Value> {
        let _ = self.sync_index(now)?;
        let cfg = self.settings();
        let (win_code, win_secs) = parse_window_secs(&filter.window).unwrap_or(("24h", 86400));
        let floor = now.saturating_sub(win_secs);
        let snap = self.eval_snapshot(&cfg, now);
        let recent_alerts = self.cache.list_anomaly_alerts(None, 30).unwrap_or_default();

        struct RowOut {
            address: String,
            key: String,
            status: String,
            level: i64,
            score: i64,
            strategy: String,
            rules: Vec<RuleHit>,
            metrics: WindowMetrics,
            first_trade_ms: Option<i64>,
            age_hours: Option<f64>,
        }

        let has_market_filter = !filter.asset.is_empty() || filter.interval.is_some();

        let (mut rows, summary, assets_seen) = {
            let st = locked(&self.state);
            let mut list: Vec<RowOut> = Vec::new();
            let mut filtered_buf: Vec<&WalletRound> = Vec::new();
            for (addr, rounds) in &st.by_wallet {
                let Some(eval) = snap.evals.get(addr) else {
                    continue;
                };
                let watch = st.watch.get(addr);
                let status_str = watch.map(|w| w.status.as_str()).unwrap_or("");

                // 先用 O(1) 状态/账龄过滤剪枝, 再算窗口指标
                match filter.status.as_str() {
                    "alerted" => if !eval.triggered() { continue; },
                    "pinned" => if status_str != "pinned" { continue; },
                    "tracked" => if status_str != "auto" && status_str != "pinned" { continue; },
                    "ignored" => if status_str != "ignored" { continue; },
                    _ => {
                        if filter.only_alerted && !eval.triggered() && status_str != "pinned" {
                            continue;
                        }
                    }
                }
                let ft = st.first_trades.get(addr).copied();
                let age_hours = ft.map(|ms| now.saturating_sub(ms.div_euclid(1000)).max(0) as f64 / 3600.0);
                match filter.age.as_str() {
                    "new" if !age_hours.is_some_and(|h| h <= cfg.new_wallet.max_age_hours as f64) => continue,
                    "old" if !age_hours.is_some_and(|h| h > cfg.new_wallet.max_age_hours as f64) => continue,
                    _ => {}
                }

                // 零分配二分截取时间窗口
                let win_slice = slice_sorted_between(rounds, floor, now);
                if win_slice.is_empty() {
                    continue;
                }

                let metrics = if !has_market_filter {
                    compute_metrics_impl(win_slice, &cfg, false)
                } else {
                    filtered_buf.clear();
                    for r in win_slice {
                        if (filter.asset.is_empty()
                            || r.asset().eq_ignore_ascii_case(&filter.asset)
                            || market_symbol(r.series()).eq_ignore_ascii_case(&filter.asset))
                            && filter.interval.is_none_or(|iv| r.interval() == iv)
                        {
                            filtered_buf.push(r);
                        }
                    }
                    if filtered_buf.is_empty() {
                        continue;
                    }
                    compute_metrics_impl(&filtered_buf, &cfg, false)
                };

                // Maker / Taker 过滤
                match filter.role.as_str() {
                    "taker" => if metrics.taker_share.unwrap_or(0.0) < 0.5 { continue; },
                    "maker" => if metrics.maker_share.unwrap_or(0.0) < 0.5 { continue; },
                    "mixed" => {
                        let t = metrics.taker_share.unwrap_or(0.0);
                        if !(0.2..=0.8).contains(&t) { continue; }
                    }
                    _ => {}
                }
                // 最低盈利过滤
                if let Some(min_u) = filter.min_pnl_u {
                    if (metrics.pnl as f64 / MICRO) < min_u {
                        continue;
                    }
                }
                // 列表无筛选时避免把亏损/零头全吐出来(最多只留已触发或有正盈利的)
                if filter.status == "all" && filter.min_pnl_u.is_none() && !eval.triggered() && status_str != "pinned" && metrics.pnl <= 0 {
                    continue;
                }

                let spelling = st.spellings.get(addr).cloned().unwrap_or_else(|| addr.clone());
                list.push(RowOut {
                    address: spelling,
                    key: addr.clone(),
                    status: status_str.to_string(),
                    level: eval.effective_level(),
                    score: eval.score,
                    strategy: eval.strategy.clone(),
                    rules: eval.rules.clone(),
                    metrics,
                    first_trade_ms: ft,
                    age_hours,
                });
            }
            (
                list,
                json!({
                    "totalWallets": snap.total_wallets,
                    "indexedRounds": snap.indexed_rounds,
                    "tier1": snap.tier1,
                    "tier2": snap.tier2,
                    "tier3": snap.tier3,
                    "special": snap.special,
                    "active": snap.active,
                    "tracked": st.watch.values().filter(|w| w.status == "auto" || w.status == "pinned").count(),
                    "pinned": st.watch.values().filter(|w| w.status == "pinned").count(),
                    "ignored": st.watch.values().filter(|w| w.status == "ignored").count(),
                }),
                snap.assets.clone(),
            )
        };

        let asc = filter.dir.eq_ignore_ascii_case("asc");
        rows.sort_by(|a, b| {
            let cmp = match filter.sort.as_str() {
                "roi" => cmp_opt_f64(a.metrics.roi, b.metrics.roi),
                "winRate" | "winrate" => cmp_opt_f64(a.metrics.win_rate, b.metrics.win_rate),
                "maxStreak" | "streak" => a.metrics.max_streak.cmp(&b.metrics.max_streak),
                "age" => cmp_opt_f64(a.age_hours, b.age_hours),
                "volume" => a.metrics.volume.cmp(&b.metrics.volume),
                "lastTrade" | "last" => a.metrics.last_trade.cmp(&b.metrics.last_trade),
                "score" | "level" => a.level.cmp(&b.level).then(a.score.cmp(&b.score)).then(a.metrics.pnl.cmp(&b.metrics.pnl)),
                _ => a.metrics.pnl.cmp(&b.metrics.pnl),
            };
            let directed = if asc { cmp } else { cmp.reverse() };
            directed.then_with(|| b.level.cmp(&a.level)).then_with(|| b.metrics.pnl.cmp(&a.metrics.pnl)).then_with(|| a.key.cmp(&b.key))
        });

        let total_matched = rows.len();
        rows.truncate(filter.limit.clamp(10, 500));

        // 仅对截断后的前 N 行补算 `topMarkets`, 避免对被淘汰的上千行建市场明细表
        {
            let st = locked(&self.state);
            for r in &mut rows {
                if let Some(wrounds) = st.by_wallet.get(&r.key) {
                    let win_slice = slice_sorted_between(wrounds, floor, now);
                    let mut by_s: HashMap<&str, MarketBreakdown> = HashMap::new();
                    for wr in win_slice {
                        if has_market_filter {
                            if !filter.asset.is_empty()
                                && !wr.asset().eq_ignore_ascii_case(&filter.asset)
                                && !market_symbol(wr.series()).eq_ignore_ascii_case(&filter.asset)
                            {
                                continue;
                            }
                            if filter.interval.is_some_and(|iv| wr.interval() != iv) {
                                continue;
                            }
                        }
                        let mb = by_s.entry(wr.series().as_ref()).or_insert_with(|| MarketBreakdown {
                            series: wr.series().to_string(),
                            asset: wr.asset().to_string(),
                            label: wr.label().to_string(),
                            interval: wr.interval(),
                            pnl: 0,
                            invested: 0,
                            volume: 0,
                            rounds: 0,
                            wins: 0,
                            losses: 0,
                        });
                        mb.pnl += wr.pnl();
                        mb.invested += wr.invested();
                        mb.volume += wr.volume();
                        mb.rounds += 1;
                        if wr.pnl() > 0 { mb.wins += 1; } else if wr.pnl() < 0 { mb.losses += 1; }
                    }
                    let mut bm: Vec<MarketBreakdown> = by_s.into_values().collect();
                    bm.sort_by(|a, b| b.pnl.cmp(&a.pnl).then_with(|| a.series.cmp(&b.series)));
                    r.metrics.by_market = bm;
                }
            }
        }

        // 仅按主键批量查展示行与报警日志涉及的昵称(不扫全表 names)
        let mut need_names: Vec<&str> = Vec::with_capacity(rows.len() + recent_alerts.len());
        for r in &rows {
            need_names.push(&r.key);
        }
        for a in &recent_alerts {
            need_names.push(&a.address);
        }
        let names = self.cache.names_of(&need_names).unwrap_or_default();

        let rows_json: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                let name = names.get(&r.key).cloned().unwrap_or_default();
                let rules_json: Vec<Value> = r
                    .rules
                    .iter()
                    .map(|h| json!({"code": h.code, "label": h.label, "detail": h.detail, "tier": h.tier}))
                    .collect();
                let top_markets: Vec<Value> = r
                    .metrics
                    .by_market
                    .iter()
                    .take(3)
                    .map(|m| {
                        json!({
                            "series": m.series, "asset": m.asset, "label": m.label, "interval": m.interval,
                            "pnl": m.pnl, "invested": m.invested, "rounds": m.rounds, "wins": m.wins, "losses": m.losses
                        })
                    })
                    .collect();
                let mut obj = serde_json::Map::with_capacity(32);
                obj.insert("address".into(), json!(r.address));
                obj.insert("name".into(), json!(name));
                obj.insert("status".into(), json!(r.status));
                obj.insert("level".into(), json!(r.level));
                obj.insert("score".into(), json!(r.score));
                obj.insert("strategy".into(), json!(r.strategy));
                obj.insert("rules".into(), Value::Array(rules_json));
                obj.insert("pnl".into(), json!(r.metrics.pnl));
                obj.insert("invested".into(), json!(r.metrics.invested));
                obj.insert("volume".into(), json!(r.metrics.volume));
                obj.insert("roi".into(), json!(r.metrics.roi));
                obj.insert("rounds".into(), json!(r.metrics.rounds));
                obj.insert("openTimes".into(), json!(r.metrics.open_times));
                obj.insert("wins".into(), json!(r.metrics.wins));
                obj.insert("losses".into(), json!(r.metrics.losses));
                obj.insert("flats".into(), json!(r.metrics.flats));
                obj.insert("winRate".into(), json!(r.metrics.win_rate));
                obj.insert("fills".into(), json!(r.metrics.fills));
                obj.insert("maxWin".into(), json!(r.metrics.max_win));
                obj.insert("maxLoss".into(), json!(r.metrics.max_loss));
                obj.insert("maxDrawdown".into(), json!(r.metrics.max_drawdown));
                obj.insert("maxStreak".into(), json!(r.metrics.max_streak));
                obj.insert("sameSeriesStreak".into(), json!(r.metrics.best_same_series_streak));
                obj.insert("exTopOpenPnl".into(), json!(r.metrics.ex_top_open_pnl));
                obj.insert("makerShare".into(), json!(r.metrics.maker_share));
                obj.insert("takerShare".into(), json!(r.metrics.taker_share));
                obj.insert("upShare".into(), json!(r.metrics.up_share));
                obj.insert("downShare".into(), json!(r.metrics.down_share));
                obj.insert("avgPrice".into(), json!(r.metrics.avg_price));
                obj.insert("avgFillUsd".into(), json!(r.metrics.avg_fill_usd));
                obj.insert("firstTrade".into(), json!(r.first_trade_ms.map(|ms| ms.div_euclid(1000))));
                obj.insert("ageHours".into(), json!(r.age_hours));
                obj.insert("lastTrade".into(), json!(r.metrics.last_trade));
                obj.insert("topMarkets".into(), Value::Array(top_markets));
                Value::Object(obj)
            })
            .collect();

        let alerts_json: Vec<Value> = recent_alerts
            .into_iter()
            .map(|a| {
                json!({
                    "id": a.id,
                    "address": a.address,
                    "name": names.get(&a.address).cloned().unwrap_or_default(),
                    "level": a.level,
                    "rules": a.rules,
                    "strategy": a.strategy,
                    "triggeredAt": a.triggered_at,
                    "windowPnl": a.window_pnl,
                    "roi": a.roi,
                    "tgSent": a.tg_sent,
                })
            })
            .collect();

        Ok(json!({
            "now": now,
            "window": win_code,
            "windows": WINDOWS.iter().map(|(c, l, s)| json!({"code": c, "label": l, "secs": s})).collect::<Vec<_>>(),
            "assets": assets_seen,
            "summary": summary,
            "total": total_matched,
            "rows": rows_json,
            "alerts": alerts_json,
            "config": self.settings_payload(&cfg),
        }))
    }

    /// 重点追踪状态变更: `pin` / `ignore` / `auto` / `remove`。
    pub fn update_watch(&self, address: &str, action: &str, note: Option<&str>, now: i64) -> Out<Value> {
        let key = address.to_ascii_lowercase();
        if action == "remove" {
            self.cache.delete_anomaly_watch(&key)?;
            {
                let mut st = locked(&self.state);
                st.watch.remove(&key);
                st.watch_gen = st.watch_gen.wrapping_add(1);
                self.refresh_watch_counts(&st.watch);
            }
            *locked(&self.badges_cache) = None;
            return Ok(json!({ "ok": true, "address": key, "status": "" }));
        }
        let status = match action {
            "pin" | "pinned" => "pinned",
            "ignore" | "ignored" => "ignored",
            "auto" => "auto",
            _ => return Err(Fail::bad("action 应当是 pin、ignore、auto 或 remove")),
        };
        let mut rec = locked(&self.state).watch.get(&key).cloned().unwrap_or(AnomalyWatchRecord {
            address: key.clone(),
            status: status.into(),
            first_alert_at: now,
            last_alert_at: 0,
            last_level: 0,
            last_pnl: 0,
            last_strategy: String::new(),
            last_rules: String::new(),
            note: String::new(),
        });
        rec.status = status.into();
        if let Some(text) = note {
            rec.note = py::head(py::strip(text), 200).to_string();
        }
        self.cache.upsert_anomaly_watch(&rec)?;
        {
            let mut st = locked(&self.state);
            st.watch.insert(key.clone(), rec.clone());
            st.watch_gen = st.watch_gen.wrapping_add(1);
            self.refresh_watch_counts(&st.watch);
        }
        *locked(&self.badges_cache) = None;
        Ok(json!({ "ok": true, "address": key, "status": rec.status, "note": rec.note }))
    }

    /// 单钱包 10 窗口全量指标 + 15 维自动策略分析 + 未结算仓位与历史快照(`/api/anomalyprofile`)。
    pub fn profile(&self, address: &str, markets: &[Market], now: i64) -> Out<Value> {
        let _ = self.sync_index(now)?;
        let key = address.to_ascii_lowercase();
        let cfg = self.settings();
        let name = self.cache.names_of(&[key.as_str()]).ok().and_then(|mut m| m.remove(&key)).unwrap_or_default();

        let (spelling, wallet_rounds, skipped_stats, first_trade_ms, watch, history_from) = {
            let st = locked(&self.state);
            let history_from = st.rounds.values().map(|round| round.close_at).min();
            let spelling = st.spellings.get(&key).cloned().unwrap_or_else(|| address.to_string());
            let wr = st.by_wallet.get(&key).cloned().unwrap_or_default();
            let ft = st.first_trades.get(&key).copied();
            let watch = st.watch.get(&key).cloned();

            // 直接在读锁内统计"同条件未买入场次"(不克隆全站 IndexedRound)
            let r24_slice = slice_sorted_between(&wr, now.saturating_sub(86400), now);
            let target_rounds: &[WalletRound] = if !r24_slice.is_empty() { r24_slice } else { &wr };
            let active_series: HashSet<&str> = wr.iter().map(|r| r.series().as_ref()).collect();
            let traded_keys: HashSet<(&str, i64)> = target_rounds.iter().map(|r| (r.series().as_ref(), r.start)).collect();
            let mut skipped_low_rounds = 0usize;
            let mut skipped_low_reversals = 0usize;
            if !active_series.is_empty() {
                for ir in st.rounds.values() {
                    if ir.close_at <= now - 86400 || ir.close_at > now || !active_series.contains(ir.series.as_ref()) {
                        continue;
                    }
                    if traded_keys.contains(&(ir.series.as_ref(), ir.start)) {
                        continue;
                    }
                    if let Some(p1) = ir.path_early {
                        if !p1.is_nan() && !(0.48..=0.52).contains(&p1) {
                            skipped_low_rounds += 1;
                            let underdog_won = (p1 < 0.48 && ir.win == Some(0)) || (p1 > 0.52 && ir.win == Some(1));
                            if underdog_won {
                                skipped_low_reversals += 1;
                            }
                        }
                    }
                }
            }
            (spelling, wr, (skipped_low_rounds, skipped_low_reversals), ft, watch, history_from)
        };

        let eval = evaluate_wallet_sorted(&wallet_rounds, first_trade_ms, now, &cfg, history_from);

        // 10 个滚动窗口全量指标(零分配二分截取)
        let mut windows_map = serde_json::Map::new();
        for &(code, label, secs) in &WINDOWS {
            let sub = slice_sorted_between(&wallet_rounds, now.saturating_sub(secs), now);
            let m = compute_metrics_impl(sub, &cfg, true);
            windows_map.insert(code.into(), metrics_to_json(code, label, &m));
        }

        // 按需拉取或读缓存逐笔成交(用于秒级分布、固定金额/份额、买入前行情、最近成交列表)
        let fills = self.load_or_fetch_fills(&key, now);
        // 15 维深度策略分析(以 24h 为主, 若 24h 无数据则回退 7d)
        let r24 = slice_sorted_between(&wallet_rounds, now.saturating_sub(86400), now);
        let analysis_rounds: &[WalletRound] = if !r24.is_empty() { r24 } else { &wallet_rounds };
        let analysis = self.analyze_strategy(&key, analysis_rounds, skipped_stats, &fills, markets, now);

        // 未结算持仓 + 数据完整性 + 链上信息(60s 短期缓存, 避免反复切换详情页阻塞外部接口)
        let (open_positions, integrity, onchain) = self.load_or_fetch_profile_ext(&key, &fills, now);

        // 历史报警快照
        let alerts: Vec<Value> = self
            .cache
            .list_anomaly_alerts(Some(&key), 40)
            .unwrap_or_default()
            .into_iter()
            .map(|a| {
                let snap: Value = serde_json::from_str(&a.snapshot).unwrap_or(Value::Null);
                json!({
                    "id": a.id,
                    "level": a.level,
                    "rules": a.rules,
                    "strategy": a.strategy,
                    "triggeredAt": a.triggered_at,
                    "windowPnl": a.window_pnl,
                    "roi": a.roi,
                    "tgSent": a.tg_sent,
                    "snapshot": snap,
                })
            })
            .collect();

        Ok(json!({
            "now": now,
            "address": spelling,
            "name": name,
            "firstTrade": first_trade_ms.map(|ms| ms.div_euclid(1000)),
            "ageHours": first_trade_ms.map(|ms| now.saturating_sub(ms.div_euclid(1000)).max(0) as f64 / 3600.0),
            "watch": watch.map(|w| json!({
                "status": w.status, "firstAlertAt": w.first_alert_at, "lastAlertAt": w.last_alert_at,
                "lastLevel": w.last_level, "lastPnl": w.last_pnl, "lastStrategy": w.last_strategy, "note": w.note
            })),
            "evaluation": {
                "level": eval.effective_level(),
                "score": eval.score,
                "strategy": eval.strategy,
                "primaryWindow": eval.primary_window,
                "shiftMetrics": eval.shift_metrics,
                "shiftInsufficientHistory": eval.shift_insufficient_history,
                "rules": eval.rules.iter().map(|r| json!({"code": r.code, "label": r.label, "detail": r.detail, "tier": r.tier})).collect::<Vec<_>>(),
            },
            "windows": windows_map,
            "analysis": analysis,
            "recentFills": fills.iter().take(25).cloned().collect::<Vec<_>>(),
            "openPositions": open_positions,
            "dataIntegrity": integrity,
            "onchain": onchain,
            "alerts": alerts,
        }))
    }

    fn load_or_fetch_profile_ext(&self, addr_lower: &str, fills: &[Value], now: i64) -> (Value, Value, Value) {
        if let Some((at, pos, integ, onchain)) = locked(&self.profile_ext_cache).get(addr_lower).cloned() {
            if now.saturating_sub(at) <= PROFILE_EXT_CACHE_TTL {
                return (pos, integ, onchain);
            }
        }
        let (open_positions, integrity) = self.fetch_positions_and_integrity(addr_lower);
        let onchain = self.fetch_onchain_info(addr_lower, fills, now);
        let mut cache = locked(&self.profile_ext_cache);
        if cache.len() >= PROFILE_EXT_CACHE_CAP {
            cache.retain(|_, (at, _, _, _)| now.saturating_sub(*at) <= PROFILE_EXT_CACHE_TTL);
            if cache.len() >= PROFILE_EXT_CACHE_CAP {
                cache.clear();
            }
        }
        cache.insert(addr_lower.to_string(), (now, open_positions.clone(), integrity.clone(), onchain.clone()));
        (open_positions, integrity, onchain)
    }

    /// 读取或按需拉取单钱包近 24h 逐笔成交(带 5 分钟缓存, 限制最多 6 页防占限流)。
    fn load_or_fetch_fills(&self, addr_lower: &str, now: i64) -> Vec<Value> {
        if let Ok(Some((fetched_at, _, Value::Array(cached)))) = self.cache.load_wallet_fills(addr_lower) {
            if now.saturating_sub(fetched_at) <= FILL_CACHE_TTL {
                return cached;
            }
        }
        let Some(api) = &self.api else {
            return self
                .cache
                .load_wallet_fills(addr_lower)
                .ok()
                .flatten()
                .and_then(|(_, _, v)| v.as_array().cloned())
                .unwrap_or_default();
        };
        let from_ts = now.saturating_sub(86400);
        let mut query = Query::new()
            .with("signerAddress", addr_lower)
            .with("executedAfter", from_ts * 1000)
            .with("first", PAGE_SIZE);
        let mut out: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut failed = false;
        for _ in 0..FILL_MAX_PAGES {
            let Ok(payload) = api.get("/orders/matches", &query) else {
                failed = true;
                break;
            };
            let events = payload["data"].as_array().map(Vec::as_slice).unwrap_or_default();
            for event in events {
                let key = RoundBook::key(event);
                if !seen.insert(key) {
                    continue;
                }
                if let Some(item) = extract_wallet_fill(event, addr_lower) {
                    out.push(item);
                }
            }
            let cursor = payload["cursor"].as_str().filter(|c| !c.is_empty());
            match cursor {
                Some(c) if !events.is_empty() => {
                    query = Query::new()
                        .with("signerAddress", addr_lower)
                        .with("executedAfter", from_ts * 1000)
                        .with("first", PAGE_SIZE)
                        .with("after", c);
                }
                _ => break,
            }
        }
        out.sort_by(|a, b| b["executedAt"].as_i64().cmp(&a["executedAt"].as_i64()));
        // 接口出错、没拉全的不存: 以前一次出错就当成"这 24 小时没有成交"记 5 分钟, 链上资金那边靠成交哈希去掉结算合约的转账,
        // 这时就去不掉了(还会照样存下来 30 分钟)。没拉全时先用上次存下的(如果有)
        if failed {
            if out.is_empty() {
                if let Ok(Some((_, _, Value::Array(cached)))) = self.cache.load_wallet_fills(addr_lower) {
                    return cached;
                }
            }
            return out;
        }
        let _ = self.cache.save_wallet_fills(addr_lower, now, from_ts, &Value::Array(out.clone()));
        out
    }

    /// 第五节 1–15 项全自动策略分析(严格禁止使用成交时刻之后的数据推断入场条件)。
    fn analyze_strategy(
        &self,
        addr_lower: &str,
        rounds: &[WalletRound],
        skipped_stats: (usize, usize),
        fills: &[Value],
        markets: &[Market],
        now: i64,
    ) -> Value {
        let cfg = self.settings();
        let m = compute_metrics_impl(rounds, &cfg, false);
        let buy_total = m.buy_total.max(1) as f64;
        let pre_share = m.buy_pre as f64 / buy_total;

        // 1. 盘前 vs 盘中
        let entry_phase_label = if pre_share >= 0.7 {
            "盘前买入为主"
        } else if pre_share <= 0.15 {
            "盘中买入为主"
        } else {
            "盘前+盘中混合"
        };

        // 2. 开盘前后成交秒数分布(有逐笔用逐笔, 否则用每轮 t_first)
        let bucket_names = ["盘前(<0s)", "0–15s", "15–30s", "30–60s", "60–120s", "120–240s", "240s+"];
        let mut bucket_counts = [0usize; 7];
        let mut bucket_usd = [0.0f64; 7];
        let bucket_idx = |off: i64| -> usize {
            if off < 0 { 0 }
            else if off < 15 { 1 }
            else if off < 30 { 2 }
            else if off < 60 { 3 }
            else if off < 120 { 4 }
            else if off < 240 { 5 }
            else { 6 }
        };
        let offset_source;
        if !fills.is_empty() {
            offset_source = "fills";
            for fill in fills {
                if let Some(off) = fill["offsetSecs"].as_i64() {
                    let b = bucket_idx(off);
                    bucket_counts[b] += 1;
                    bucket_usd[b] += fill["usd"].as_f64().unwrap_or(0.0);
                }
            }
        } else {
            offset_source = "rounds";
            for r in rounds {
                let b = bucket_idx(r.t_first());
                bucket_counts[b] += 1;
                bucket_usd[b] += r.buy_total() as f64 / MICRO;
            }
        }
        let offset_dist: Vec<Value> = (0..7)
            .map(|i| json!({"bucket": bucket_names[i], "count": bucket_counts[i], "usd": round2(bucket_usd[i])}))
            .collect();

        // 3. 主动吃单 vs 被动挂单
        let taker_usd_share = m.taker_share.unwrap_or(0.0);
        let taker_fill_share = if m.fills > 0 { m.taker_fills as f64 / m.fills as f64 } else { taker_usd_share };

        // 4. 固定金额 vs 固定份额识别
        let (usd_samples, share_samples): (Vec<f64>, Vec<f64>) = if !fills.is_empty() {
            let buys: Vec<&Value> = fills.iter().filter(|f| f["buying"].as_bool() == Some(true)).collect();
            (
                buys.iter().filter_map(|f| f["usd"].as_f64()).filter(|x| *x > 1.0).collect(),
                buys.iter().filter_map(|f| f["shares"].as_f64()).filter(|x| *x > 1.0).collect(),
            )
        } else {
            (
                rounds.iter().map(|r| r.buy_total() as f64 / MICRO).filter(|x| *x > 1.0).collect(),
                rounds.iter().map(|r| r.buy_shares_total() as f64 / MICRO).filter(|x| *x > 1.0).collect(),
            )
        };
        let cv_usd = coeff_variation(&usd_samples);
        let cv_shares = coeff_variation(&share_samples);
        let sizing_mode = match (cv_usd, cv_shares) {
            (Some(cu), Some(cs)) if cu < 0.25 && cu < cs * 0.8 => "固定金额倾向",
            (Some(cu), Some(cs)) if cs < 0.25 && cs < cu * 0.8 => "固定份额倾向",
            (Some(cu), Some(cs)) if cu < 0.25 && cs < 0.25 => "固定仓位(金额与份额均稳定)",
            (Some(cu), Some(cs)) if cu < 0.45 && cs >= 0.45 => "偏固定金额分档",
            (Some(cu), Some(cs)) if cs < 0.45 && cu >= 0.45 => "偏固定份额分档",
            _ => "动态仓位 / 多档下单",
        };
        let (p25_u, p75_u) = quantiles_25_75(&usd_samples);

        // 5. 多标的同时买同一方向
        let mut by_open: HashMap<i64, Vec<(&str, usize, i64)>> = HashMap::new();
        for r in rounds {
            if let Some(side) = r.net_side() {
                by_open.entry(r.start).or_default().push((r.asset().as_ref(), side, r.pnl()));
            }
        }
        let mut multi_asset_groups = 0usize;
        let mut multi_asset_same_dir = 0usize;
        let mut multi_asset_same_dir_pnl = 0i64;
        for group in by_open.values() {
            let distinct_assets: HashSet<&str> = group.iter().map(|(a, _, _)| *a).collect();
            if distinct_assets.len() >= 2 {
                multi_asset_groups += 1;
                let first_side = group[0].1;
                if group.iter().all(|(_, s, _)| *s == first_side) {
                    multi_asset_same_dir += 1;
                    multi_asset_same_dir_pnl += group.iter().map(|(_, _, p)| *p).sum::<i64>();
                }
            }
        }

        // 6 & 7. 单边持有到结算 & 双边对冲 / 锁利
        let hold_single_rounds = rounds
            .iter()
            .filter(|r| r.sell_total() == 0 && !((r.buy_a() > 0) && (r.buy_b() > 0)))
            .count();

        // 8. 连续加仓 / 亏损后翻倍(马丁)
        let multi_fill_rounds = rounds.iter().filter(|r| r.fills() >= 3 && r.buy_total() > 0 && r.sell_total() == 0).count();
        let mut martingale_hits = 0usize;
        let mut post_loss_next = 0usize;
        for pair in rounds.windows(2) {
            if pair[0].pnl() < 0 && pair[0].invested() > 0 {
                post_loss_next += 1;
                if pair[1].invested() as f64 >= pair[0].invested() as f64 * 1.7 {
                    martingale_hits += 1;
                }
            }
        }

        // 9. 特定时间段盈利集中度(按看板时区 24 小时)
        let mut hour_pnl = [0i64; 24];
        let mut hour_rounds = [0usize; 24];
        for r in rounds {
            let h = self.zone.hour_of(r.start * 1_000_000).clamp(0, 23) as usize;
            hour_pnl[h] += r.pnl();
            hour_rounds[h] += 1;
        }
        let mut top_hours: Vec<(usize, i64, usize)> = (0..24)
            .filter(|&h| hour_rounds[h] > 0)
            .map(|h| (h, hour_pnl[h], hour_rounds[h]))
            .collect();
        top_hours.sort_by_key(|a| std::cmp::Reverse(a.1));
        let pos_hour_total: i64 = hour_pnl.iter().copied().filter(|&p| p > 0).sum();
        let top3_hour_pnl: i64 = top_hours.iter().take(3).map(|(_, p, _)| (*p).max(0)).sum();
        let top3_hour_share = if pos_hour_total > 0 { Some(top3_hour_pnl as f64 / pos_hour_total as f64) } else { None };

        // 10. 特定价格区间盈利集中度
        let price_labels = ["≤30¢", "30–50¢", "50–70¢", ">70¢"];
        let mut p_rounds = [0usize; 4];
        let mut p_wins = [0usize; 4];
        let mut p_pnl = [0i64; 4];
        let mut p_buy = [0i64; 4];
        for r in rounds {
            if let Some(avg) = r.avg_buy_price() {
                let b = if avg <= 0.30 { 0 } else if avg < 0.50 { 1 } else if avg <= 0.70 { 2 } else { 3 };
                p_rounds[b] += 1;
                if r.pnl() > 0 { p_wins[b] += 1; }
                p_pnl[b] += r.pnl();
                p_buy[b] += r.buy_total();
            }
        }
        let price_bands: Vec<Value> = (0..4)
            .map(|i| json!({
                "band": price_labels[i],
                "rounds": p_rounds[i],
                "wins": p_wins[i],
                "winRate": if p_rounds[i] > 0 { Some(p_wins[i] as f64 / p_rounds[i] as f64) } else { None },
                "pnl": p_pnl[i],
                "buy": p_buy[i],
            }))
            .collect();

        // 11. 少数大额盈利场次依赖度
        let mut sorted_gains: Vec<i64> = rounds.iter().map(|r| r.pnl()).filter(|&p| p > 0).collect();
        sorted_gains.sort_unstable_by(|a, b| b.cmp(a));
        let gross_gain: i64 = sorted_gains.iter().sum();
        let top1_gain = sorted_gains.first().copied().unwrap_or(0);
        let top3_gain: i64 = sorted_gains.iter().take(3).sum();

        // 12. 开盘后逆向低价买入明细
        let mut early_by_series: BTreeMap<&str, (usize, usize, i64)> = BTreeMap::new();
        for r in rounds {
            if let Some((won, epnl)) = r.early_reversal(cfg.low_reversal.max_price, cfg.low_reversal.max_offset_secs) {
                let slot = early_by_series.entry(r.label().as_ref()).or_insert((0, 0, 0));
                if won { slot.0 += 1; } else { slot.1 += 1; }
                slot.2 += epnl;
            }
        }

        // 13. 买入前 5s/10s/30s/1m/5m/10m/15m 严格因果行情对比(绝不用成交后数据)
        let pre_entry_context = self.build_pre_entry_market_context(rounds, fills, now);

        // 14. 同条件未买入场次对比(已在读锁内零克隆算出)
        let (skipped_low_rounds, skipped_low_reversals) = skipped_stats;

        // 15. 关联钱包(复用现有 analytics::cohorts + 本地高频对手方)
        let associated = self.find_associated_wallets(addr_lower, rounds, markets, now);

        json!({
            "entryPhase": {
                "label": entry_phase_label,
                "preShare": pre_share,
                "inRoundShare": 1.0 - pre_share,
            },
            "offsetDistribution": {
                "source": offset_source,
                "buckets": offset_dist,
            },
            "execution": {
                "takerUsdShare": taker_usd_share,
                "makerUsdShare": m.maker_share.unwrap_or(0.0),
                "takerFillShare": taker_fill_share,
                "makerFillShare": 1.0 - taker_fill_share,
                "label": if taker_usd_share >= 0.75 { "主动吃单为主" } else if taker_usd_share <= 0.25 { "被动挂单为主" } else { "吃挂混合" },
            },
            "sizing": {
                "mode": sizing_mode,
                "cvUsd": cv_usd,
                "cvShares": cv_shares,
                "typicalUsdLow": p25_u.map(round2),
                "typicalUsdHigh": p75_u.map(round2),
                "avgFillUsd": m.avg_fill_usd.map(round2),
            },
            "multiAssetSync": {
                "multiAssetOpenGroups": multi_asset_groups,
                "sameDirectionGroups": multi_asset_same_dir,
                "sameDirectionShare": if multi_asset_groups > 0 { Some(multi_asset_same_dir as f64 / multi_asset_groups as f64) } else { None },
                "sameDirectionPnl": multi_asset_same_dir_pnl,
            },
            "holdingStyle": {
                "holdSingleRounds": hold_single_rounds,
                "holdSingleShare": if m.rounds > 0 { Some(hold_single_rounds as f64 / m.rounds as f64) } else { None },
                "soldRounds": m.sold_rounds,
                "bothSidesRounds": m.both_rounds,
                "pairLowArbRounds": m.pair_low_rounds,
            },
            "scalingAndMartingale": {
                "multiFillScaleRounds": multi_fill_rounds,
                "postLossNextRounds": post_loss_next,
                "martingaleDoublingHits": martingale_hits,
                "martingaleRate": if post_loss_next > 0 { Some(martingale_hits as f64 / post_loss_next as f64) } else { None },
            },
            "timeConcentration": {
                "top3HourShare": top3_hour_share,
                "topHours": top_hours.iter().take(5).map(|(h, p, n)| json!({"hour": h, "pnl": p, "rounds": n})).collect::<Vec<_>>(),
            },
            "priceConcentration": price_bands,
            "concentrationRisk": {
                "grossGain": gross_gain,
                "top1Share": if gross_gain > 0 { Some(top1_gain as f64 / gross_gain as f64) } else { None },
                "top3Share": if gross_gain > 0 { Some(top3_gain as f64 / gross_gain as f64) } else { None },
                "exTopOpenPnl": m.ex_top_open_pnl,
                "passesExTopOpen": m.ex_top_open_pnl > 0,
            },
            "earlyReversal": {
                "totalRounds": m.early_rev_rounds,
                "wins": m.early_rev_wins,
                "losses": m.early_rev_rounds.saturating_sub(m.early_rev_wins),
                "winRate": if m.early_rev_rounds > 0 { Some(m.early_rev_wins as f64 / m.early_rev_rounds as f64) } else { None },
                "pnl": m.early_rev_pnl,
                "byMarket": early_by_series.into_iter().map(|(label, (w, l, p))| json!({"label": label, "wins": w, "losses": l, "pnl": p})).collect::<Vec<_>>(),
            },
            "preEntryMarket": pre_entry_context,
            "untradedComparison": {
                "sameConditionSkipped": skipped_low_rounds,
                "skippedUnderdogWinRate": if skipped_low_rounds > 0 { Some(skipped_low_reversals as f64 / skipped_low_rounds as f64) } else { None },
                "walletReversalWinRate": if m.early_rev_rounds > 0 { Some(m.early_rev_wins as f64 / m.early_rev_rounds as f64) } else { None },
            },
            "associatedWallets": associated,
        })
    }

    /// 买入前 5s/10s/30s/1m/5m/10m/15m 严格因果行情对比(只用 `<= fill_ts` 数据, 绝不用成交后数据; 带 Binance 失败熔断)。
    fn build_pre_entry_market_context(&self, rounds: &[WalletRound], fills: &[Value], now: i64) -> Value {
        let horizons: [(&str, i64); 7] = [("5s", 5), ("10s", 10), ("30s", 30), ("1m", 60), ("5m", 300), ("10m", 600), ("15m", 900)];
        let mut samples: Vec<Value> = Vec::new();
        let mut source = "predict_path_causal";
        let binance_ready = self.binance_enabled
            && self.api.is_some()
            && now >= self.binance_down_until.load(Ordering::Relaxed);
        if binance_ready {
            let crypto_fills: Vec<&Value> = fills
                .iter()
                .filter(|f| f["buying"].as_bool() == Some(true) && binance_symbol_for(f["series"].as_str().unwrap_or("")).is_some())
                .take(BINANCE_MAX_SAMPLES)
                .collect();
            for fill in crypto_fills {
                let series = fill["series"].as_str().unwrap_or("");
                let Some(symbol) = binance_symbol_for(series) else {
                    continue;
                };
                let Some(fill_ts) = fill["executedAt"].as_i64() else {
                    continue;
                };
                match self.fetch_binance_pre_changes(symbol, fill_ts, &horizons, now) {
                    Some(changes) => {
                        source = "binance_klines_causal";
                        samples.push(json!({
                            "series": series,
                            "executedAt": fill_ts,
                            "side": fill["sideLabel"],
                            "price": fill["price"],
                            "changesPct": changes,
                        }));
                    }
                    None => {
                        // 首笔失败即触发熔断冷却并立刻降级本地价格, 避免逐笔超时拖慢详情页
                        if now < self.binance_down_until.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                }
            }
        }
        // 回退/补充: 用 Predict 本地前序已结算轮次收盘价(仅取 close_at <= r.start + r.t_first, 严格因果)
        if samples.is_empty() {
            let st = locked(&self.state);
            for r in rounds.iter().rev().take(6) {
                let fill_ts = r.start + r.t_first();
                let prev_end = st
                    .rounds
                    .get(&(Arc::clone(r.series()), r.start - r.interval()))
                    .filter(|pr| pr.close_at <= fill_ts)
                    .and_then(|pr| pr.end_price);
                let cur_start = st.rounds.get(&(Arc::clone(r.series()), r.start)).and_then(|cr| cr.start_price);
                let mut ch = serde_json::Map::new();
                if let (Some(a), Some(b)) = (prev_end, cur_start) {
                    if a > 0.0 {
                        let key = if r.interval() <= 300 { "5m" } else { "15m" };
                        ch.insert(key.into(), json!(round4((b - a) / a * 100.0)));
                    }
                }
                samples.push(json!({
                    "series": r.series().as_ref(),
                    "executedAt": fill_ts,
                    "side": if r.net_side() == Some(0) { "Up" } else { "Down" },
                    "price": r.avg_buy_price().map(round4),
                    "changesPct": Value::Object(ch),
                }));
            }
        }
        json!({
            "source": source,
            "causalOnly": true,
            "note": if source == "binance_klines_causal" {
                "使用 Binance 公开 1s/1m K 线(严格截断在成交时刻之前, 禁止使用未来数据); 非加密标的自动降级为 Predict 盘口前序价格"
            } else {
                "基于本地已结算前序轮次与成交前盘口轨迹(严格截断在成交时刻之前; 未拉取到外部秒级现价)"
            },
            "samples": samples,
        })
    }

    fn fetch_binance_pre_changes(&self, symbol: &str, fill_ts: i64, horizons: &[(&str, i64)], now: i64) -> Option<Value> {
        let bucket = fill_ts / 60;
        let pts_1s = self.cached_binance_klines(symbol, "1s", fill_ts - 70, fill_ts, bucket, now)?;
        let pts_1m = self.cached_binance_klines(symbol, "1m", fill_ts - 960, fill_ts, bucket, now)?;
        let ref_price = pts_1s.iter().rev().find(|(t, _)| *t <= fill_ts).map(|(_, p)| *p)
            .or_else(|| pts_1m.iter().rev().find(|(t, _)| *t <= fill_ts).map(|(_, p)| *p))?;
        if ref_price <= 0.0 {
            return None;
        }
        let mut map = serde_json::Map::new();
        for &(label, secs) in horizons {
            let target = fill_ts - secs;
            let base = if secs <= 60 {
                pts_1s.iter().rev().find(|(t, _)| *t <= target).map(|(_, p)| *p)
            } else {
                pts_1m.iter().rev().find(|(t, _)| *t <= target).map(|(_, p)| *p)
            };
            if let Some(p0) = base.filter(|p| *p > 0.0) {
                map.insert(label.into(), json!(round4((ref_price - p0) / p0 * 100.0)));
            }
        }
        Some(Value::Object(map))
    }

    fn cached_binance_klines(&self, symbol: &str, interval: &str, from_ts: i64, to_ts: i64, bucket: i64, now: i64) -> Option<Vec<(i64, f64)>> {
        let cache_key = (format!("{symbol}:{interval}"), bucket);
        if let Some(hit) = locked(&self.binance_cache).get(&cache_key).cloned() {
            return Some(hit);
        }
        let agent = self.shared_agent()?;
        let url = format!(
            "https://api.binance.com/api/v3/klines?symbol={symbol}&interval={interval}&startTime={}&endTime={}&limit=120",
            from_ts * 1000,
            to_ts * 1000
        );
        let Ok(mut resp) = agent.get(&url).config().timeout_global(Some(Duration::from_millis(BINANCE_TIMEOUT_MS))).build().call() else {
            self.binance_down_until.store(now.saturating_add(BINANCE_COOLDOWN_SECS), Ordering::Relaxed);
            return None;
        };
        if resp.status().as_u16() != 200 {
            self.binance_down_until.store(now.saturating_add(BINANCE_COOLDOWN_SECS), Ordering::Relaxed);
            return None;
        }
        let text = resp.body_mut().read_to_string().ok()?;
        let arr: Value = serde_json::from_str(&text).ok()?;
        let mut pts = Vec::new();
        for row in arr.as_array()? {
            let open_ms = row.get(0)?.as_i64()?;
            let close_px = row.get(4)?.as_str()?.parse::<f64>().ok()?;
            let close_s = open_ms / 1000;
            if close_s <= to_ts {
                pts.push((close_s, close_px));
            }
        }
        let mut cache = locked(&self.binance_cache);
        if cache.len() >= 120 {
            cache.clear();
        }
        cache.insert(cache_key, pts.clone());
        Some(pts)
    }

    fn find_associated_wallets(&self, addr_lower: &str, rounds: &[WalletRound], markets: &[Market], now: i64) -> Value {
        // 找该钱包最活跃的市场, 复用现有 analytics::cohorts(按索引代数与 120s 短期缓存, 避免反复扫 3 天明细)
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for r in rounds {
            *counts.entry(r.series().as_ref()).or_insert(0) += 1;
        }
        let top_series = counts.into_iter().max_by_key(|(_, n)| *n).map(|(s, _)| s);
        let mut cohort_rows = Value::Array(Vec::new());
        if let Some(series) = top_series {
            let cur_gen = locked(&self.state).index_gen;
            let cache_key = (addr_lower.to_string(), series.to_string());
            if let Some((gen, at, rows)) = locked(&self.cohorts_cache).get(&cache_key).cloned() {
                if gen == cur_gen && now.saturating_sub(at) <= 120 {
                    return json!({
                        "primarySeries": top_series,
                        "cohorts": rows,
                    });
                }
            }
            if let Some(market) = markets.iter().find(|m| m.series() == series) {
                let end = market.engine.day_of(now);
                if let Ok(reply) = super::analytics::cohorts(&market.engine, addr_lower, end, 3, None) {
                    if let Some(rows) = reply.get("rows") {
                        cohort_rows = rows.clone();
                    }
                }
            }
            let mut cache = locked(&self.cohorts_cache);
            if cache.len() >= PROFILE_EXT_CACHE_CAP {
                cache.clear();
            }
            cache.insert(cache_key, (cur_gen, now, cohort_rows.clone()));
        }
        json!({
            "primarySeries": top_series,
            "cohorts": cohort_rows,
        })
    }

    /// 复用 Predict `/positions/{address}` 与 `/account/{address}/activity` 核查未结算仓位与数据完整性(第六节)。
    fn fetch_positions_and_integrity(&self, addr_lower: &str) -> (Value, Value) {
        let Some(api) = &self.api else {
            return (
                json!([]),
                json!({ "checked": false, "incomplete": false, "warnings": ["离线模式未核对未结算持仓与链上转入"] }),
            );
        };
        let mut open_positions = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = false;
        let query = Query::new().with("first", 50);
        if let Ok(payload) = api.get(&format!("/positions/{addr_lower}"), &query) {
            if let Some(items) = payload["data"].as_array() {
                for item in items.iter().take(30) {
                    let market = &item["market"];
                    let status = text_or_empty(&market["status"]).to_ascii_uppercase();
                    if status == "RESOLVED" {
                        continue;
                    }
                    let shares = from_wei(&item["amount"]).ok().map(|d| d.to_f64()).unwrap_or(0.0);
                    if shares.abs() < 0.01 {
                        continue;
                    }
                    open_positions.push(json!({
                        "marketId": market["id"],
                        "title": market["title"].as_str().or_else(|| market["question"].as_str()).unwrap_or(""),
                        "outcome": item["outcome"]["name"],
                        "shares": round2(shares),
                        "valueUsd": item["valueUsd"].as_f64(),
                    }));
                }
            }
        }
        // 检查是否存在非成交来源的大额拆分/转换/未知转入
        let act_query = Query::new().with("eventTypes", "SPLIT,MERGE,CONVERT").with("first", 20);
        if let Ok(payload) = api.get(&format!("/account/{addr_lower}/activity"), &act_query) {
            let cnt = payload["data"].as_array().map(|a| a.len()).unwrap_or(0);
            if cnt > 0 {
                warnings.push(format!("近期检测到 {cnt} 条拆分/合并/转换链上活动(已结算盈亏不受影响, 未结算仓位需结合成本核对)"));
            }
        }
        // 若存在未结算仓位且本地无成交记录, 标记成本可能不明
        if !open_positions.is_empty() && locked(&self.state).by_wallet.get(addr_lower).is_none_or(Vec::is_empty) {
            incomplete = true;
            warnings.push("存在未结算持仓但近 8 天无本地成交记录, 可能含转入仓位(成本不明)".into());
        }
        (
            Value::Array(open_positions),
            json!({ "checked": true, "incomplete": incomplete, "warnings": warnings }),
        )
    }

    /// 联网自检: 配置的 Etherscan Key 能不能查 BNB 链(问一次)。
    pub fn etherscan_selfcheck(&self) -> Value {
        let Some(key) = self.bscscan_key.as_deref() else {
            return json!({"state": "off", "text": "没配置 Etherscan Key(PREDICT_ETHERSCAN_API_KEY): 钱包画像里的链上资金一栏不会有数据"});
        };
        if self.api.is_none() {
            return json!({"state": "off", "text": "离线模式: 不连外部接口"});
        }
        let Some(agent) = self.shared_agent() else {
            return json!({"state": "bad", "text": "建不了 HTTP 客户端"});
        };
        let (ok, text, detail) = etherscan_check(&agent, &self.etherscan_v2_url, key);
        json!({"state": if ok { "ok" } else { "bad" }, "text": text, "detail": detail})
    }

    /// 是否已配置 Etherscan V2 / BscScan API Key。
    pub fn has_etherscan_key(&self) -> bool {
        self.bscscan_key.is_some()
    }

    /// 查询并缓存单个钱包的 BSC 外部 USDT 充提与转账流水(Etherscan V2 `chainid=56`, 自动过滤 Predict 合约交互)。
    /// 返回 `(记录, 本次是否实际发起外网请求)`；离线模式(`api.is_none()`)绝不发外网请求。
    pub fn fetch_funding_if_needed(&self, addr_lower: &str, fills: &[Value], now: i64) -> (WalletFundingRecord, bool) {
        let cached = self.cache.load_wallet_funding(addr_lower).ok().flatten();
        if let Some(ref c) = cached {
            let ttl = if c.status == "ok" { FUNDING_CACHE_OK_TTL } else { FUNDING_CACHE_ERR_TTL };
            if now.saturating_sub(c.fetched_at) <= ttl {
                return (c.clone(), false);
            }
        }
        if self.api.is_none() {
            if let Some(c) = cached {
                return (c, false);
            }
            return (
                WalletFundingRecord {
                    address: addr_lower.to_string(),
                    fetched_at: now,
                    status: "offline".into(),
                    error: "离线模式不请求外部链上接口".into(),
                    scanned: 0,
                    filtered: 0,
                    flows: Value::Array(Vec::new()),
                },
                false,
            );
        }
        let Some(key) = &self.bscscan_key else {
            return (
                WalletFundingRecord {
                    address: addr_lower.to_string(),
                    fetched_at: now,
                    status: "unconfigured".into(),
                    error: String::new(),
                    scanned: 0,
                    filtered: 0,
                    flows: Value::Array(Vec::new()),
                },
                false,
            );
        };
        let Some(agent) = self.shared_agent() else {
            return (
                WalletFundingRecord {
                    address: addr_lower.to_string(),
                    fetched_at: now,
                    status: "error".into(),
                    error: "HTTP 客户端未初始化".into(),
                    scanned: 0,
                    filtered: 0,
                    flows: Value::Array(Vec::new()),
                },
                false,
            );
        };
        // 若调用方(如批量集群扫描)未传 fills，自动从本地 SQLite wallet_fills 补读已缓存成交 txHash，确保协议结算合约过滤不失效
        let owned_fills: Vec<Value> = if fills.is_empty() {
            self.cache
                .load_wallet_fills(addr_lower)
                .ok()
                .flatten()
                .and_then(|(_, _, v)| v.as_array().cloned())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let use_fills = if fills.is_empty() { owned_fills.as_slice() } else { fills };
        let fill_txs: HashSet<String> = use_fills
            .iter()
            .filter_map(|f| f["txHash"].as_str())
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| s.starts_with("0x") && s.len() == 66)
            .collect();
        let rec = fetch_etherscan_v2_funding(&agent, &self.etherscan_v2_url, key, addr_lower, &fill_txs, &self.protocol_contracts, now);
        let _ = self.cache.save_wallet_funding(&rec);
        (rec, true)
    }

    /// 兼容包装: 直接返回资金流水缓存记录。
    pub fn fetch_funding_cached(&self, addr_lower: &str, fills: &[Value], now: i64) -> WalletFundingRecord {
        self.fetch_funding_if_needed(addr_lower, fills, now).0
    }

    /// 可选链上余额、区块确认时间(对比撮合时间)与外部资金来源去向查询(Etherscan V2 `chainid=56`)。
    fn fetch_onchain_info(&self, addr_lower: &str, fills: &[Value], now: i64) -> Value {
        let mut usdt_balance: Option<f64> = None;
        let mut bnb_balance: Option<f64> = None;
        let mut tx_confirm_samples: Vec<Value> = Vec::new();

        if self.api.is_some() {
            if let Some(rpc) = &self.bsc_rpc_url {
                if let Some(agent) = self.shared_agent() {
                    usdt_balance = rpc_usdt_balance(&agent, rpc, addr_lower);
                    bnb_balance = rpc_bnb_balance(&agent, rpc, addr_lower);
                    for fill in fills.iter().take(5) {
                        if let Some(tx) = fill["txHash"].as_str().filter(|t| t.starts_with("0x") && t.len() == 66) {
                            if let Some(block_ts) = rpc_tx_block_time(&agent, rpc, tx) {
                                let match_ts = fill["executedAt"].as_i64().unwrap_or(0);
                                tx_confirm_samples.push(json!({
                                    "txHash": tx,
                                    "matchedAt": match_ts,
                                    "confirmedAt": block_ts,
                                    "lagSecs": block_ts.saturating_sub(match_ts),
                                }));
                            }
                        }
                    }
                }
            }
        }
        let funding = self.fetch_funding_cached(addr_lower, fills, now);
        let funding_arr = funding.flows.as_array().cloned().unwrap_or_default();
        let note = if self.api.is_none() && funding.status == "offline" {
            "离线模式：仅展示本地已缓存的链上资金与同频/对手方关联，不发起外部网络查询".to_string()
        } else if self.bsc_rpc_url.is_none() && self.bscscan_key.is_none() && funding.status == "unconfigured" {
            "未配置 PREDICT_BSC_RPC_URL / PREDICT_ETHERSCAN_API_KEY (或 PREDICT_BSCSCAN_API_KEY), 当前仅展示撮合时间与同频/对手方关联".to_string()
        } else if funding.status == "error" {
            format!("链上外部资金查询失败(Etherscan V2 BSC): {}", funding.error)
        } else if funding.status == "partial" {
            format!(
                "链上外部资金仅拿到前段样本(已提 {} 条，后续分页中断: {})，3 分钟后自动重试",
                funding_arr.len(),
                funding.error
            )
        } else if funding.status == "ok" {
            format!(
                "已启用 Etherscan V2 (BSC chainid=56) 链上核验：扫描 {} 条 USDT 转账，过滤 {} 条协议/合约交互，提取 {} 条外部充提",
                funding.scanned,
                funding.filtered,
                funding_arr.len()
            )
        } else {
            "已启用 BSC RPC 余额与区块确认时间核验(未配置 Etherscan V2 API Key, 暂不查外部充提)".to_string()
        };
        json!({
            "rpcConfigured": self.bsc_rpc_url.is_some(),
            "bscscanConfigured": self.bscscan_key.is_some(),
            "apiVersion": "etherscan-v2-bsc56",
            "usdtBalance": usdt_balance.map(round2),
            "bnbBalance": bnb_balance.map(round4),
            "txConfirmSamples": tx_confirm_samples,
            "fundingStatus": funding.status,
            "fundingError": if funding.error.is_empty() { Value::Null } else { Value::String(funding.error) },
            "fundingScanned": funding.scanned,
            "fundingFiltered": funding.filtered,
            "fundingFetchedAt": funding.fetched_at,
            "fundingFlows": funding_arr,
            "note": note,
        })
    }
}

fn metrics_to_json(code: &str, label: &str, m: &WindowMetrics) -> Value {
    let by_market: Vec<Value> = m
        .by_market
        .iter()
        .map(|b| {
            json!({
                "series": b.series, "asset": b.asset, "label": b.label, "interval": b.interval,
                "pnl": b.pnl, "invested": b.invested, "volume": b.volume, "rounds": b.rounds, "wins": b.wins, "losses": b.losses,
                "roi": if b.invested > 0 { Some(b.pnl as f64 / b.invested as f64) } else { None },
            })
        })
        .collect();
    let mut obj = serde_json::Map::with_capacity(32);
    obj.insert("window".into(), json!(code));
    obj.insert("label".into(), json!(label));
    obj.insert("fills".into(), json!(m.fills));
    obj.insert("takerFills".into(), json!(m.taker_fills));
    obj.insert("rounds".into(), json!(m.rounds));
    obj.insert("openTimes".into(), json!(m.open_times));
    obj.insert("wins".into(), json!(m.wins));
    obj.insert("losses".into(), json!(m.losses));
    obj.insert("flats".into(), json!(m.flats));
    obj.insert("winRate".into(), json!(m.win_rate));
    obj.insert("invested".into(), json!(m.invested));
    obj.insert("volume".into(), json!(m.volume));
    obj.insert("makerVolume".into(), json!(m.maker_volume));
    obj.insert("pnl".into(), json!(m.pnl));
    obj.insert("roi".into(), json!(m.roi));
    obj.insert("exTopOpenPnl".into(), json!(m.ex_top_open_pnl));
    obj.insert("topOpenPnl".into(), json!(m.top_open_pnl));
    obj.insert("maxWin".into(), json!(m.max_win));
    obj.insert("maxLoss".into(), json!(m.max_loss));
    obj.insert("maxDrawdown".into(), json!(m.max_drawdown));
    obj.insert("maxStreak".into(), json!(m.max_streak));
    obj.insert("sameSeriesStreak".into(), json!(m.best_same_series_streak));
    obj.insert("makerShare".into(), json!(m.maker_share));
    obj.insert("takerShare".into(), json!(m.taker_share));
    obj.insert("upShare".into(), json!(m.up_share));
    obj.insert("downShare".into(), json!(m.down_share));
    obj.insert("avgPrice".into(), json!(m.avg_price));
    obj.insert("avgFillUsd".into(), json!(m.avg_fill_usd));
    obj.insert("lastTrade".into(), json!(m.last_trade));
    obj.insert("byMarket".into(), Value::Array(by_market));
    Value::Object(obj)
}

pub(crate) fn extract_wallet_fill(event: &Value, addr_lower: &str) -> Option<Value> {
    let executed_us = crate::rounds::event_micros(&event["executedAt"]).ok()?;
    let executed_s = executed_us.div_euclid(1_000_000);
    let tx_hash = text_or_empty(&event["transactionHash"]);
    let market = &event["market"];
    let series = text_or_empty(&market["seriesSlug"]);
    let category = text_or_empty(&market["categorySlug"]);
    let title = market["title"].as_str().or_else(|| market["question"].as_str()).unwrap_or(&category);
    let start = crate::clock::slug_start(&category);
    let offset = start.map(|s| executed_s - s);
    let taker = &event["taker"];
    let makers = event["makers"].as_array().map(Vec::as_slice).unwrap_or_default();

    // 优先看是不是吃单腿, 再看挂单腿
    if text_or_empty(&taker["signer"]).eq_ignore_ascii_case(addr_lower) {
        let shares = from_wei(&taker["amount"]).ok()?;
        let raw_px = from_wei(&taker["price"]).ok()?;
        let (usd, px) = match taker_notional(taker, makers).ok().flatten() {
            Some(n) if shares.is_positive() => {
                let p = &n / &shares;
                (n, p)
            }
            _ => (&shares * &raw_px, raw_px),
        };
        let buying = text_or_empty(&taker["quoteType"]).eq_ignore_ascii_case("bid");
        let side_label = text_or_empty(&taker["outcome"]["name"]);
        return Some(json!({
            "txHash": tx_hash,
            "executedAt": executed_s,
            "offsetSecs": offset,
            "series": series,
            "category": category,
            "marketTitle": title,
            "marketId": market["id"],
            "role": "taker",
            "buying": buying,
            "sideLabel": if buying { format!("买 {side_label}") } else { format!("卖 {side_label}") },
            "price": round4(px.to_f64()),
            "shares": round2(shares.to_f64()),
            "usd": round2(usd.to_f64()),
        }));
    }
    for maker in makers {
        if text_or_empty(&maker["signer"]).eq_ignore_ascii_case(addr_lower) {
            let shares = from_wei(&maker["amount"]).ok()?;
            let px = from_wei(&maker["price"]).ok()?;
            let usd = &shares * &px;
            let buying = text_or_empty(&maker["quoteType"]).eq_ignore_ascii_case("bid");
            let side_label = text_or_empty(&maker["outcome"]["name"]);
            return Some(json!({
                "txHash": tx_hash,
                "executedAt": executed_s,
                "offsetSecs": offset,
                "series": series,
                "category": category,
                "marketTitle": title,
                "marketId": market["id"],
                "role": "maker",
                "buying": buying,
                "sideLabel": if buying { format!("挂买 {side_label}") } else { format!("挂卖 {side_label}") },
                "price": round4(px.to_f64()),
                "shares": round2(shares.to_f64()),
                "usd": round2(usd.to_f64()),
            }));
        }
    }
    let _ = (LedgerMarket::slim, outcome_payouts, taker_fill_price, micro, exposure, record_volume, Dec::zero);
    None
}

fn binance_symbol_for(series: &str) -> Option<&'static str> {
    let head = series.split('-').next().unwrap_or("");
    match head {
        "btc" => Some("BTCUSDT"),
        "eth" => Some("ETHUSDT"),
        "bnb" => Some("BNBUSDT"),
        "sol" => Some("SOLUSDT"),
        "xrp" => Some("XRPUSDT"),
        "doge" => Some("DOGEUSDT"),
        _ => None,
    }
}

fn rpc_post(agent: &ureq::Agent, rpc: &str, payload: &Value) -> Option<Value> {
    let body = dumps(payload, Json::COMPACT);
    let mut resp = agent
        .post(rpc)
        .config()
        .timeout_global(Some(Duration::from_millis(2500)))
        .build()
        .header("content-type", "application/json")
        .send(body.as_bytes())
        .ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let text = resp.body_mut().read_to_string().ok()?;
    serde_json::from_str(&text).ok()
}

fn parse_hex_u128(hex: &str) -> Option<u128> {
    let clean = hex.trim().trim_start_matches("0x");
    if clean.is_empty() {
        return Some(0);
    }
    u128::from_str_radix(clean.trim_start_matches('0').max("0"), 16).ok()
}

fn rpc_usdt_balance(agent: &ureq::Agent, rpc: &str, addr_lower: &str) -> Option<f64> {
    let bare = addr_lower.strip_prefix("0x")?;
    if bare.len() != 40 {
        return None;
    }
    let data = format!("0x70a08231000000000000000000000000{bare}");
    let reply = rpc_post(agent, rpc, &json!({"jsonrpc":"2.0","id":1,"method":"eth_call","params":[{"to":BSC_USDT_CONTRACT,"data":data},"latest"]}))?;
    let raw = parse_hex_u128(reply["result"].as_str()?)?;
    Some(raw as f64 / 1e18)
}

fn rpc_bnb_balance(agent: &ureq::Agent, rpc: &str, addr_lower: &str) -> Option<f64> {
    let reply = rpc_post(agent, rpc, &json!({"jsonrpc":"2.0","id":1,"method":"eth_getBalance","params":[addr_lower,"latest"]}))?;
    let raw = parse_hex_u128(reply["result"].as_str()?)?;
    Some(raw as f64 / 1e18)
}

fn rpc_tx_block_time(agent: &ureq::Agent, rpc: &str, tx_hash: &str) -> Option<i64> {
    let rec = rpc_post(agent, rpc, &json!({"jsonrpc":"2.0","id":1,"method":"eth_getTransactionReceipt","params":[tx_hash]}))?;
    let block_hex = rec["result"]["blockNumber"].as_str()?;
    let blk = rpc_post(agent, rpc, &json!({"jsonrpc":"2.0","id":1,"method":"eth_getBlockByNumber","params":[block_hex,false]}))?;
    let ts_hex = blk["result"]["timestamp"].as_str()?;
    Some(parse_hex_u128(ts_hex)? as i64)
}

struct RawTokenTx {
    direction: &'static str,
    counterparty: String,
    amount_usdt: f64,
    timestamp: i64,
    tx_hash: String,
}


/// Etherscan 常见的英文出错说明换成看得懂的中文(连同该怎么办); 认不出来的回答 None。
pub(crate) fn etherscan_hint(detail: &str) -> Option<&'static str> {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("not supported for this chain") || lower.contains("upgrade your api plan") {
        Some("Etherscan 免费版的 Key 查不了 BNB 链(chainid 56), 链上资金一栏没有数据; 要 Etherscan 付费套餐(Lite 及以上)的 Key")
    } else if lower.contains("invalid api key") || lower.contains("missing/invalid") || lower.contains("missing or invalid") {
        Some("Etherscan API Key 无效(检查 PREDICT_ETHERSCAN_API_KEY 有没有抄错、是不是已经删掉)")
    } else if lower.contains("rate limit") || lower.contains("too many") {
        Some("Etherscan 限流了(调用太频繁或当天额度用完), 过一会儿再试")
    } else {
        None
    }
}

/// 用这个 Key 问 Etherscan 一次(BNB 链上 USDT 合约自己的转账, 只要 1 条): (能不能用, 中文说明, Etherscan 的原话)。
/// "没有转账"也算能用 —— 要看的只是这个 Key 能不能查 BNB 链。
pub(crate) fn etherscan_check(agent: &ureq::Agent, base_url: &str, api_key: &str) -> (bool, String, Option<String>) {
    let sep = if base_url.contains('?') { '&' } else { '?' };
    let url = format!(
        "{base_url}{sep}chainid=56&module=account&action=tokentx&contractaddress={BSC_USDT_CONTRACT}&address={BSC_USDT_CONTRACT}&page=1&offset=1&sort=desc&apikey={api_key}"
    );
    let mut resp = match agent.get(&url).config().timeout_global(Some(Duration::from_millis(6000))).build().call() {
        Ok(resp) => resp,
        Err(err) => return (false, "连不上 Etherscan".into(), Some(redact_api_key(&err.to_string(), api_key))),
    };
    let status = resp.status().as_u16();
    if status != 200 {
        return (false, format!("Etherscan 回答 HTTP {status}"), None);
    }
    let parsed: Value = match resp.body_mut().read_to_string().ok().and_then(|text| serde_json::from_str(&text).ok()) {
        Some(parsed) => parsed,
        None => return (false, "Etherscan 的回答读不懂(不是 JSON)".into(), None),
    };
    let message = parsed["message"].as_str().unwrap_or("");
    let result_text = parsed["result"].as_str().unwrap_or("");
    if parsed["result"].is_array() || message.eq_ignore_ascii_case("No transactions found") || result_text.eq_ignore_ascii_case("No transactions found") {
        return (true, "Key 能用, BNB 链查得到".into(), None);
    }
    let detail = redact_api_key(if result_text.is_empty() { message } else { result_text }, api_key);
    let detail: String = detail.chars().take(160).collect();
    match etherscan_hint(&detail) {
        Some(hint) => (false, hint.to_string(), Some(detail)),
        None => (false, "Etherscan 拒绝了这次查询".into(), Some(detail)),
    }
}

/// 把出错信息里的 API Key 抹掉: `apikey=…` 这一段和 Key 本身都换成 `***`。
pub(crate) fn redact_api_key(text: &str, api_key: &str) -> String {
    let mut out = if api_key.is_empty() { text.to_string() } else { text.replace(api_key, "***") };
    let lower = out.to_ascii_lowercase();
    if let Some(at) = lower.find("apikey=") {
        let value_from = at + "apikey=".len();
        let value_to = out[value_from..].find(|c: char| c == '&' || c.is_whitespace() || c == '"' || c == '\'').map_or(out.len(), |n| value_from + n);
        out.replace_range(value_from..value_to, "***");
    }
    out
}

/// 通过 Etherscan Multichain API V2 (`chainid=56`, BSC) 分页抓取钱包的 USDT 转账流水:
/// 1) 绝不静默吞错: HTTP 非 200、超时、JSON 异常或 API 返回 `status == "0"` 错误消息时显式返回 `status = "error"` 与原因;
/// 2) 最多翻页 5 页 × 200 条 (= 1,000 条) 以穿透高频合约结算日志, 拿到真正靠后的外部充提与私下转账;
/// 3) 自动识别并过滤 Predict 协议结算合约(命中已知成交 txHash 的对手方 + 高频双向结算合约 + 零/黑洞地址 + 粉尘 <0.01U);
/// 4) 标记主流交易所热钱包(`isExchangeHot` / `exchangeName`), 供外部充提展示与后续集群降噪复用。
pub(crate) fn fetch_etherscan_v2_funding(
    agent: &ureq::Agent,
    base_url: &str,
    api_key: &str,
    addr_lower: &str,
    fill_txs: &HashSet<String>,
    base_contracts: &HashSet<String>,
    now: i64,
) -> WalletFundingRecord {
    let mut raw_txs: Vec<RawTokenTx> = Vec::new();
    let mut seen_keys: HashSet<(String, String, i64)> = HashSet::new();
    let mut err_msg: Option<String> = None;

    let is_loopback = base_url.contains("127.0.0.1") || base_url.contains("localhost");
    for page in 1..=FUNDING_MAX_PAGES {
        if page > 1 && !is_loopback {
            std::thread::sleep(Duration::from_millis(220));
        }
        let sep = if base_url.contains('?') { '&' } else { '?' };
        let url = format!(
            "{base_url}{sep}chainid=56&module=account&action=tokentx&contractaddress={BSC_USDT_CONTRACT}&address={addr_lower}&page={page}&offset={FUNDING_PAGE_SIZE}&sort=desc&apikey={api_key}"
        );
        let mut resp = match agent.get(&url).config().timeout_global(Some(Duration::from_millis(4500))).build().call() {
            Ok(r) => r,
            Err(err) => {
                // 有的出错信息会带上完整的请求地址(里面有 apikey=…): 存下来、在页面上显示之前先把 Key 抹掉
                err_msg = Some(format!("网络请求失败(第 {page} 页): {}", redact_api_key(&err.to_string(), api_key)));
                break;
            }
        };
        let status_code = resp.status().as_u16();
        if status_code != 200 {
            err_msg = Some(format!("HTTP {status_code} (第 {page} 页)"));
            break;
        }
        let text = match resp.body_mut().read_to_string() {
            Ok(t) => t,
            Err(err) => {
                err_msg = Some(format!("读取响应失败: {err}"));
                break;
            }
        };
        let parsed: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(err) => {
                err_msg = Some(format!("响应 JSON 无效: {err}"));
                break;
            }
        };
        let api_status = parsed["status"].as_str().unwrap_or("");
        let api_message = parsed["message"].as_str().unwrap_or("");
        if let Some(arr) = parsed["result"].as_array() {
            if arr.is_empty() {
                break;
            }
            let page_count = arr.len();
            for tx in arr {
                let Some(from) = tx["from"].as_str().map(str::to_ascii_lowercase) else { continue };
                let Some(to) = tx["to"].as_str().map(str::to_ascii_lowercase) else { continue };
                let decimals = tx["tokenDecimal"]
                    .as_str()
                    .and_then(|s| s.parse::<u32>().ok())
                    .or_else(|| tx["tokenDecimal"].as_u64().map(|n| n as u32))
                    .unwrap_or(18)
                    .min(30);
                let Some(val_raw) = tx["value"].as_str().and_then(|s| s.parse::<u128>().ok()) else { continue };
                let Some(ts) = tx["timeStamp"].as_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
                let tx_hash = tx["hash"].as_str().unwrap_or("").to_ascii_lowercase();
                let direction = if to == addr_lower { "in" } else { "out" };
                let counterparty = if to == addr_lower { from } else { to };
                let denom = 10f64.powi(decimals as i32);
                let amount_usdt = val_raw as f64 / denom;
                let dedup = (tx_hash.clone(), counterparty.clone(), (amount_usdt * 100.0).round() as i64);
                if seen_keys.insert(dedup) {
                    raw_txs.push(RawTokenTx { direction, counterparty, amount_usdt, timestamp: ts, tx_hash });
                }
            }
            if page_count < FUNDING_PAGE_SIZE {
                break;
            }
        } else {
            let result_str = parsed["result"].as_str().unwrap_or("");
            let no_tx = api_message.eq_ignore_ascii_case("No transactions found")
                || result_str.eq_ignore_ascii_case("No transactions found");
            if no_tx || (api_status == "0" && result_str.is_empty() && api_message.contains("No transactions")) {
                break;
            }
            let detail = if !result_str.is_empty() {
                result_str
            } else if !api_message.is_empty() {
                api_message
            } else {
                "未知错误(result 非数组)"
            };
            let detail: String = redact_api_key(detail, api_key).chars().take(160).collect();
            err_msg = Some(match etherscan_hint(&detail) {
                Some(hint) => format!("{hint}(Etherscan: {detail})"),
                None => detail,
            });
            break;
        }
    }

    if raw_txs.is_empty() {
        if let Some(error) = err_msg {
            return WalletFundingRecord {
                address: addr_lower.to_string(),
                fetched_at: now,
                status: "error".into(),
                error,
                scanned: 0,
                filtered: 0,
                flows: Value::Array(Vec::new()),
            };
        }
    }

    // 自动识别 Predict 内部结算合约:
    // 1) 与该钱包已知成交 txHash 相同的 USDT 转账对手方必为协议结算合约;
    // 2) 非已知交易所热钱包且在单次扫描样本内超高频双向往来(总次数 >= 50 且转入 >= 15、转出 >= 15)的地址视为协议/路由合约，避免误删高频私库/冷钱包。
    let mut contracts: HashSet<String> = base_contracts.clone();
    let mut cp_counts: HashMap<String, (usize, usize)> = HashMap::new();
    for tx in &raw_txs {
        if fill_txs.contains(&tx.tx_hash) && known_cex_hot_wallet(&tx.counterparty).is_none() {
            contracts.insert(tx.counterparty.clone());
        }
        let slot = cp_counts.entry(tx.counterparty.clone()).or_insert((0, 0));
        if tx.direction == "in" { slot.0 += 1; } else { slot.1 += 1; }
    }
    for (cp, (in_c, out_c)) in cp_counts {
        if in_c + out_c >= 50 && in_c >= 15 && out_c >= 15 && known_cex_hot_wallet(&cp).is_none() {
            contracts.insert(cp);
        }
    }

    let scanned = raw_txs.len() as i64;
    let mut filtered = 0i64;
    let mut external: Vec<Value> = Vec::new();
    for tx in raw_txs {
        if contracts.contains(&tx.counterparty) || tx.counterparty == addr_lower || tx.amount_usdt < 0.01 {
            filtered += 1;
            continue;
        }
        if external.len() < FUNDING_MAX_KEEP {
            let cex = known_cex_hot_wallet(&tx.counterparty);
            external.push(json!({
                "direction": tx.direction,
                "counterparty": tx.counterparty,
                "amountUsdt": round2(tx.amount_usdt),
                "timestamp": tx.timestamp,
                "txHash": tx.tx_hash,
                "isExchangeHot": cex.is_some(),
                "exchangeName": cex,
            }));
        }
    }

    let status = match (&err_msg, external.is_empty()) {
        (Some(_), true) => "error",
        (Some(_), false) => "partial",
        (None, _) => "ok",
    };
    WalletFundingRecord {
        address: addr_lower.to_string(),
        fetched_at: now,
        status: status.into(),
        error: err_msg.unwrap_or_default(),
        scanned,
        filtered,
        flows: Value::Array(external),
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

fn cmp_opt_f64(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn coeff_variation(values: &[f64]) -> Option<f64> {
    if values.len() < 3 {
        return None;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    if mean <= 1e-9 {
        return None;
    }
    let var = values.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / values.len() as f64;
    Some(var.sqrt() / mean)
}

fn quantiles_25_75(values: &[f64]) -> (Option<f64>, Option<f64>) {
    if values.is_empty() {
        return (None, None);
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = sorted.len();
    (Some(sorted[n / 4]), Some(sorted[(n * 3) / 4]))
}

#[allow(dead_code)]
fn _keep_text_of_ref() {
    let _ = text_of;
}
