//! 异常盈利检测历史回放与全站 7 天回测引擎(`predict anomaly backtest`)。
//!
//! 严格按每轮结算时间(`close_at = start + interval`)顺序推进状态机:
//! - 每次评估仅可见 `close_at <= t` 的已结算轮次, 绝不使用未来数据;
//! - 复用线上同一套 [`evaluate_wallet`] 规则与冷却/升级/新增盈利状态机, 禁止针对任何地址硬编码;
//! - 回放结束后, 按事后真实已结算轮次统计每次报警后 +1h / +6h / +24h 的新增盈亏、每日各级报警数量与误报情况。

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::cache::Cache;
use crate::clock::{shift_date, Zone};
use crate::error::Res;
use crate::web::anomaly::{
    compute_metrics, evaluate_wallet, index_round_from_raw, parse_window_secs, AnomalySettings, WalletRound,
};

const MICRO: f64 = 1_000_000.0;

#[derive(Clone, Debug)]
pub struct ReplayAlert {
    pub triggered_at: i64,
    pub local_time: String,
    pub day: String,
    pub address: String,
    pub level: i64,
    pub rules: Vec<String>,
    pub strategy: String,
    pub window_pnl: i64,
    pub roi: Option<f64>,
    pub post_1h_pnl: Option<i64>,
    pub post_6h_pnl: Option<i64>,
    pub post_24h_pnl: Option<i64>,
    pub false_positive: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct DailySummary {
    pub day: String,
    pub tier1: usize,
    pub tier2: usize,
    pub tier3: usize,
    pub special: usize,
    pub unique_wallets: usize,
    pub evaluated_fp: usize,
    pub false_positives: usize,
    pub avg_post_1h_u: Option<f64>,
    pub avg_post_6h_u: Option<f64>,
    pub avg_post_24h_u: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct BacktestReport {
    pub from_ts: i64,
    pub to_ts: i64,
    pub rounds_replayed: usize,
    pub wallets_seen: usize,
    pub total_alerts: usize,
    pub target_address: Option<String>,
    pub target_alerts: Vec<ReplayAlert>,
    pub daily: Vec<DailySummary>,
    pub all_alerts: Vec<ReplayAlert>,
}

impl BacktestReport {
    pub fn to_json(&self) -> Value {
        let alert_json = |a: &ReplayAlert| {
            json!({
                "triggeredAt": a.triggered_at,
                "localTime": a.local_time,
                "day": a.day,
                "address": a.address,
                "level": a.level,
                "rules": a.rules,
                "strategy": a.strategy,
                "windowPnlU": round2(a.window_pnl as f64 / MICRO),
                "roiPct": a.roi.map(|r| round2(r * 100.0)),
                "post1hPnlU": a.post_1h_pnl.map(|p| round2(p as f64 / MICRO)),
                "post6hPnlU": a.post_6h_pnl.map(|p| round2(p as f64 / MICRO)),
                "post24hPnlU": a.post_24h_pnl.map(|p| round2(p as f64 / MICRO)),
                "falsePositive": a.false_positive,
            })
        };
        json!({
            "fromTs": self.from_ts,
            "toTs": self.to_ts,
            "roundsReplayed": self.rounds_replayed,
            "walletsSeen": self.wallets_seen,
            "totalAlerts": self.total_alerts,
            "targetAddress": self.target_address,
            "targetAlerts": self.target_alerts.iter().map(alert_json).collect::<Vec<_>>(),
            "daily": self.daily.iter().map(|d| json!({
                "day": d.day,
                "tier1": d.tier1,
                "tier2": d.tier2,
                "tier3": d.tier3,
                "special": d.special,
                "uniqueWallets": d.unique_wallets,
                "evaluatedFp": d.evaluated_fp,
                "falsePositives": d.false_positives,
                "avgPost1hU": d.avg_post_1h_u.map(round2),
                "avgPost6hU": d.avg_post_6h_u.map(round2),
                "avgPost24hU": d.avg_post_24h_u.map(round2),
            })).collect::<Vec<_>>(),
            "alerts": self.all_alerts.iter().take(200).map(alert_json).collect::<Vec<_>>(),
        })
    }

    pub fn render_text(&self) -> String {
        let mut lines = Vec::new();
        lines.push(format!(
            "== 异常盈利回测报告: 回放 {} 轮 · 覆盖 {} 个钱包 · 共触发 {} 次报警 ==",
            self.rounds_replayed, self.wallets_seen, self.total_alerts
        ));
        if let Some(target) = &self.target_address {
            lines.push(String::new());
            lines.push(format!("目标钱包 {target} 报警时间线({} 次):", self.target_alerts.len()));
            if self.target_alerts.is_empty() {
                lines.push("  (所选回测区间内未触发报警)".into());
            } else {
                for a in &self.target_alerts {
                    let badge = match a.level { 3 => "三级", 2 => "二级", _ => "一级/策略" };
                    lines.push(format!(
                        "  {} [{}] {} | 策略: {} | 净利 {:+.0}U | ROI {} | +1h {} | +6h {} | +24h {}",
                        a.local_time,
                        badge,
                        a.rules.join("、"),
                        a.strategy,
                        a.window_pnl as f64 / MICRO,
                        a.roi.map(|r| format!("{:.1}%", r * 100.0)).unwrap_or_else(|| "-".into()),
                        fmt_opt_u(a.post_1h_pnl),
                        fmt_opt_u(a.post_6h_pnl),
                        fmt_opt_u(a.post_24h_pnl),
                    ));
                }
            }
        }
        lines.push(String::new());
        lines.push("全站逐日汇总:".into());
        lines.push("日期         | 一级 | 二级 | 三级 | 特殊 | 钱包数 | 误报/可评 | +1h均值  | +6h均值  | +24h均值".into());
        for d in &self.daily {
            lines.push(format!(
                "{} | {:>4} | {:>4} | {:>4} | {:>4} | {:>6} | {:>4}/{:<4} | {:>8} | {:>8} | {:>8}",
                d.day,
                d.tier1,
                d.tier2,
                d.tier3,
                d.special,
                d.unique_wallets,
                d.false_positives,
                d.evaluated_fp,
                fmt_opt_f64_u(d.avg_post_1h_u),
                fmt_opt_f64_u(d.avg_post_6h_u),
                fmt_opt_f64_u(d.avg_post_24h_u),
            ));
        }
        lines.join("\n")
    }
}

/// 从本地 SQLite 缓存加载 `[from_ts - 8d, to_ts + 24h]` 已结算轮次并严格按时间轴回放 `[from_ts, to_ts]`。
pub fn replay_from_cache(
    cache: &Cache,
    series_intervals: &[(String, i64)],
    zone: &Zone,
    from_ts: i64,
    to_ts: i64,
    target_address: Option<&str>,
    settings: &AnomalySettings,
) -> Res<BacktestReport> {
    let load_since = from_ts.saturating_sub(8 * 86400);
    let load_until = to_ts.saturating_add(86400);
    let mut all_entries: Vec<(i64, String, WalletRound)> = Vec::new();
    let mut round_count = 0usize;

    for (series, interval) in series_intervals {
        let headers = cache.settled_round_headers(series, load_since.saturating_sub(*interval))?;
        let wanted_starts: Vec<i64> = headers
            .iter()
            .map(|(s, _)| *s)
            .filter(|&s| s + *interval >= load_since && s + *interval <= load_until)
            .collect();
        if wanted_starts.is_empty() {
            continue;
        }
        let raw_rows = cache.raw_rounds_exact(series, &wanted_starts, true)?;
        let sig_map = cache.round_signals(series, &wanted_starts).unwrap_or_default();
        for raw in raw_rows {
            if raw.state != "settled" {
                continue;
            }
            if let Some((ir, rows)) = index_round_from_raw(
                series,
                *interval,
                raw.start,
                0,
                &raw.meta,
                raw.data.as_deref(),
                sig_map.get(&raw.start),
            ) {
                if ir.close_at >= from_ts && ir.close_at <= to_ts {
                    round_count += 1;
                }
                for (addr, _, wr) in rows {
                    all_entries.push((ir.close_at, addr, wr));
                }
            }
        }
    }

    let first_trades = cache.all_first_trades().unwrap_or_default();
    Ok(replay_entries(all_entries, &first_trades, zone, from_ts, to_ts, round_count, target_address, settings))
}

/// 纯内存时间轴回放(供 CLI 与单元测试共用)。
#[allow(clippy::too_many_arguments)]
pub fn replay_entries(
    mut entries: Vec<(i64, String, WalletRound)>,
    first_trades: &HashMap<String, i64>,
    zone: &Zone,
    from_ts: i64,
    to_ts: i64,
    rounds_replayed: usize,
    target_address: Option<&str>,
    settings: &AnomalySettings,
) -> BacktestReport {
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.start.cmp(&b.2.start)).then_with(|| a.2.series().cmp(b.2.series())));

    // 供事后统计 +1h / +6h / +24h 新增盈亏用(绝不参与回放过程中的决策)
    let mut future_lookup: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
    for (close_at, addr, wr) in &entries {
        future_lookup.entry(addr.clone()).or_default().push((*close_at, wr.pnl()));
    }

    // 按 close_at 批次推进时间轴
    let mut by_wallet: HashMap<String, Vec<WalletRound>> = HashMap::new();
    struct TrackState {
        last_alert_at: i64,
        last_level: i64,
        last_pnl: i64,
        last_strategy: String,
        last_rules: String,
    }
    let mut tracked: HashMap<String, TrackState> = HashMap::new();
    let cooldown_secs = settings.cooldown_mins.max(0) * 60;
    let delta_micro = (settings.delta_pnl_u * MICRO) as i64;
    let mut alerts: Vec<ReplayAlert> = Vec::new();

    let mut i = 0usize;
    while i < entries.len() {
        let t = entries[i].0;
        let mut touched: HashSet<String> = HashSet::new();
        while i < entries.len() && entries[i].0 == t {
            let (_, addr, wr) = entries[i].clone();
            touched.insert(addr.clone());
            by_wallet.entry(addr).or_default().push(wr);
            i += 1;
        }
        if t < from_ts || t > to_ts {
            continue;
        }
        for addr in touched {
            let Some(list) = by_wallet.get(&addr) else {
                continue;
            };
            let refs: Vec<&WalletRound> = list.iter().collect();
            let ft = first_trades.get(&addr).copied();
            let eval = evaluate_wallet(&refs, ft, t, settings);
            if !eval.triggered() {
                continue;
            }
            let win_secs = parse_window_secs(&eval.primary_window).map(|(_, s)| s).unwrap_or(86400);
            let floor = t.saturating_sub(win_secs);
            let win_refs: Vec<&WalletRound> = refs.iter().copied().filter(|r| r.close_at() > floor && r.close_at() <= t).collect();
            let metrics = compute_metrics(&win_refs, settings);
            let eff_level = eval.effective_level();
            let rules_csv = eval.rule_codes_csv();
            let should_emit = match tracked.get(&addr) {
                None => true,
                Some(prev) => {
                    let level_up = eff_level > prev.last_level || (rules_csv != prev.last_rules && rules_csv.len() > prev.last_rules.len());
                    let pnl_jump = metrics.pnl - prev.last_pnl >= delta_micro && delta_micro > 0;
                    let strategy_shift = settings.alert_on_strategy_change && prev.last_strategy != eval.strategy && metrics.pnl > 0;
                    let cooled_with_gain = t.saturating_sub(prev.last_alert_at) >= cooldown_secs
                        && metrics.pnl > prev.last_pnl
                        && metrics.last_trade > prev.last_alert_at;
                    level_up || pnl_jump || strategy_shift || cooled_with_gain
                }
            };
            if !should_emit {
                continue;
            }
            let prev_max_lvl = tracked.get(&addr).map(|p| p.last_level).unwrap_or(0);
            tracked.insert(
                addr.clone(),
                TrackState {
                    last_alert_at: t,
                    last_level: prev_max_lvl.max(eff_level),
                    last_pnl: metrics.pnl,
                    last_strategy: eval.strategy.clone(),
                    last_rules: rules_csv,
                },
            );

            // 事后评估 +1h/+6h/+24h 新增盈亏
            let max_seen_ts = future_lookup.get(&addr).and_then(|v| v.last()).map(|(ts, _)| *ts).unwrap_or(to_ts).max(to_ts);
            let post_sum = |horizon: i64| -> Option<i64> {
                if t + horizon > max_seen_ts {
                    return None;
                }
                let sum: i64 = future_lookup
                    .get(&addr)
                    .map(|v| v.iter().filter(|(ts, _)| *ts > t && *ts <= t + horizon).map(|(_, p)| *p).sum())
                    .unwrap_or(0);
                Some(sum)
            };
            let post_1h = post_sum(3600);
            let post_6h = post_sum(6 * 3600);
            let post_24h = post_sum(86400);
            let false_positive = post_24h.map(|p| p < 0);

            alerts.push(ReplayAlert {
                triggered_at: t,
                local_time: zone.format(t * 1_000_000, "%Y-%m-%d %H:%M:%S"),
                day: zone.date_of(t * 1_000_000).to_string(),
                address: addr,
                level: eff_level,
                rules: eval.rules.into_iter().map(|r| r.label).collect(),
                strategy: eval.strategy,
                window_pnl: metrics.pnl,
                roi: metrics.roi,
                post_1h_pnl: post_1h,
                post_6h_pnl: post_6h,
                post_24h_pnl: post_24h,
                false_positive,
            });
        }
    }

    let target_lower = target_address.map(str::to_ascii_lowercase);
    let target_alerts: Vec<ReplayAlert> = match &target_lower {
        Some(target) => alerts.iter().filter(|a| a.address == *target).cloned().collect(),
        None => Vec::new(),
    };

    // 按日期聚合每日统计
    let mut by_day: BTreeMap<String, Vec<&ReplayAlert>> = BTreeMap::new();
    let mut d = zone.date_of(from_ts * 1_000_000);
    let end_day = zone.date_of(to_ts * 1_000_000);
    while d <= end_day {
        by_day.entry(d.to_string()).or_default();
        match shift_date(d, 1) {
            Some(next) if next > d => d = next,
            _ => break,
        }
    }
    for a in &alerts {
        by_day.entry(a.day.clone()).or_default().push(a);
    }

    let daily: Vec<DailySummary> = by_day
        .into_iter()
        .map(|(day, list)| {
            let mut tier1 = 0;
            let mut tier2 = 0;
            let mut tier3 = 0;
            let mut special = 0;
            let mut uniq: HashSet<&str> = HashSet::new();
            let mut eval_fp = 0;
            let mut fp = 0;
            let (mut s1, mut n1) = (0.0, 0usize);
            let (mut s6, mut n6) = (0.0, 0usize);
            let (mut s24, mut n24) = (0.0, 0usize);
            for a in list {
                uniq.insert(&a.address);
                match a.level {
                    3 => tier3 += 1,
                    2 => tier2 += 1,
                    1 => tier1 += 1,
                    _ => {}
                }
                if a.rules.iter().any(|r| !r.contains("小时异常盈利")) {
                    special += 1;
                }
                if let Some(is_fp) = a.false_positive {
                    eval_fp += 1;
                    if is_fp { fp += 1; }
                }
                if let Some(p) = a.post_1h_pnl { s1 += p as f64 / MICRO; n1 += 1; }
                if let Some(p) = a.post_6h_pnl { s6 += p as f64 / MICRO; n6 += 1; }
                if let Some(p) = a.post_24h_pnl { s24 += p as f64 / MICRO; n24 += 1; }
            }
            DailySummary {
                day,
                tier1,
                tier2,
                tier3,
                special,
                unique_wallets: uniq.len(),
                evaluated_fp: eval_fp,
                false_positives: fp,
                avg_post_1h_u: (n1 > 0).then(|| s1 / n1 as f64),
                avg_post_6h_u: (n6 > 0).then(|| s6 / n6 as f64),
                avg_post_24h_u: (n24 > 0).then(|| s24 / n24 as f64),
            }
        })
        .collect();

    BacktestReport {
        from_ts,
        to_ts,
        rounds_replayed,
        wallets_seen: by_wallet.len(),
        total_alerts: alerts.len(),
        target_address: target_lower,
        target_alerts,
        daily,
        all_alerts: alerts,
    }
}

pub fn day_bounds_ts(zone: &Zone, from_day: Date, to_day: Date) -> (i64, i64) {
    let from_us = zone.day_start_plus(from_day, 0).unwrap_or(0);
    let next_day = shift_date(to_day, 1).unwrap_or(to_day);
    let to_us = zone.day_start_plus(next_day, 0).unwrap_or(from_us + 86400 * 1_000_000);
    (from_us.div_euclid(1_000_000), to_us.div_euclid(1_000_000))
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

fn fmt_opt_u(val: Option<i64>) -> String {
    match val {
        Some(v) => format!("{:+.0}U", v as f64 / MICRO),
        None => "-".into(),
    }
}

fn fmt_opt_f64_u(val: Option<f64>) -> String {
    match val {
        Some(v) => format!("{v:+.1}U"),
        None => "-".into(),
    }
}
