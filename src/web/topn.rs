//! 榜单 Top N 批量提取与按日导出引擎(纯本地缓存计算, 不发外部网络请求):
//! - 支持单市场(如 btc-updown-5m)、按标的聚合(如 asset:BTC)、按大类聚合(如 group:crypto)及全站聚合(all)
//! - 支持按日模式(每天各取前 N 名, 如 10 天 × 每日盈利前 10 = 100 行)与区间合并模式(区间总榜前 N 名)
//! - 自动输出去重高频汇总(上榜天数、最佳/平均名次、上榜日盈亏 vs 完整区间总盈亏), 识别长期稳定赢家而非单日偶发暴富

use std::cmp::Ordering;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::cache::find_records;
use crate::clock::shift_date;
use crate::rounds::{f, State};

use super::app::{market_asset, market_symbol, App, Market};
use super::engine::PersonDay;
use super::{Fail, Out, TAKER_SLACK};

/// 单市场或单标的(如全部 BTC 市场)一次最多提取的天数
pub const MAX_TOPN_DAYS: usize = 60;
/// 跨全市场或大类一次最多提取的天数(与总览页一致, 控制内存和响应时间)
pub const MAX_TOPN_MULTI_DAYS: usize = 30;
/// 每天/区间最多取前多少名
pub const MAX_TOPN: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopMode {
    Daily,
    Range,
}

impl TopMode {
    pub fn parse(raw: &str) -> Out<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "daily" => Ok(Self::Daily),
            "range" => Ok(Self::Range),
            _ => Err(Fail::bad("mode 应当是 daily(每天各前 N 名) 或 range(区间合并前 N 名)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Range => "range",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopMetric {
    Pnl,
    Loss,
    Roi,
    Volume,
    WinRate,
}

impl TopMetric {
    pub fn parse(raw: &str) -> Out<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "pnl" => Ok(Self::Pnl),
            "loss" => Ok(Self::Loss),
            "roi" => Ok(Self::Roi),
            "volume" => Ok(Self::Volume),
            "winrate" | "win_rate" => Ok(Self::WinRate),
            _ => Err(Fail::bad("metric 应当是 pnl、loss、roi、volume 或 winRate")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pnl => "pnl",
            Self::Loss => "loss",
            Self::Roi => "roi",
            Self::Volume => "volume",
            Self::WinRate => "winRate",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiFilter {
    All,
    NoApi,
    Human,
    Api,
}

impl ApiFilter {
    pub fn parse(raw: &str) -> Out<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "no_api" | "noapi" => Ok(Self::NoApi),
            "human" | "no" => Ok(Self::Human),
            "api" | "yes" => Ok(Self::Api),
            _ => Err(Fail::bad("api 应当是 all、no_api、human 或 api")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::NoApi => "no_api",
            Self::Human => "human",
            Self::Api => "api",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleFilter {
    All,
    Taker,
    Maker,
    PureMaker,
}

impl RoleFilter {
    pub fn parse(raw: &str) -> Out<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "taker" => Ok(Self::Taker),
            "maker" => Ok(Self::Maker),
            "pure" | "pure_maker" => Ok(Self::PureMaker),
            _ => Err(Fail::bad("role 应当是 all、taker、maker 或 pure")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Taker => "taker",
            Self::Maker => "maker",
            Self::PureMaker => "pure",
        }
    }
}

pub struct TopRequest {
    pub scope: String,
    pub start: Date,
    pub end: Date,
    pub top: usize,
    pub mode: TopMode,
    pub metric: TopMetric,
    pub only_profit: bool,
    pub min_rounds: i64,
    pub max_rounds: i64,
    pub min_volume: i64,
    pub api: ApiFilter,
    pub role: RoleFilter,
}

#[derive(Clone, Default)]
struct Acc {
    address: String,
    pnl: i64,
    invested: i64,
    volume: i64,
    rounds: i64,
    wins: i64,
    losses: i64,
    fees: i64,
    rebates: i64,
    fills: i64,
    maker_volume: i64,
    dir_rounds: i64,
    dir_wins: i64,
    last: i64,
    active_days: u32,
}

impl Acc {
    fn from_person(row: &PersonDay) -> Self {
        Self {
            address: row.address.clone(),
            pnl: row.pnl,
            invested: row.invested,
            volume: row.volume,
            rounds: row.rounds,
            wins: row.wins,
            losses: row.losses,
            fees: row.fees,
            rebates: row.rebates,
            fills: row.fills,
            maker_volume: row.maker_volume,
            dir_rounds: row.dir_rounds,
            dir_wins: row.dir_wins,
            last: row.last,
            active_days: 1,
        }
    }

    fn absorb_person(&mut self, row: &PersonDay) {
        if self.address.is_empty() {
            self.address = row.address.clone();
        }
        self.pnl = self.pnl.saturating_add(row.pnl);
        self.invested = self.invested.saturating_add(row.invested);
        self.volume = self.volume.saturating_add(row.volume);
        self.rounds = self.rounds.saturating_add(row.rounds);
        self.wins = self.wins.saturating_add(row.wins);
        self.losses = self.losses.saturating_add(row.losses);
        self.fees = self.fees.saturating_add(row.fees);
        self.rebates = self.rebates.saturating_add(row.rebates);
        self.fills = self.fills.saturating_add(row.fills);
        self.maker_volume = self.maker_volume.saturating_add(row.maker_volume);
        self.dir_rounds = self.dir_rounds.saturating_add(row.dir_rounds);
        self.dir_wins = self.dir_wins.saturating_add(row.dir_wins);
        if row.last > self.last {
            self.last = row.last;
        }
    }

    fn absorb_day(&mut self, day: &Acc) {
        if self.address.is_empty() {
            self.address = day.address.clone();
        }
        self.pnl = self.pnl.saturating_add(day.pnl);
        self.invested = self.invested.saturating_add(day.invested);
        self.volume = self.volume.saturating_add(day.volume);
        self.rounds = self.rounds.saturating_add(day.rounds);
        self.wins = self.wins.saturating_add(day.wins);
        self.losses = self.losses.saturating_add(day.losses);
        self.fees = self.fees.saturating_add(day.fees);
        self.rebates = self.rebates.saturating_add(day.rebates);
        self.fills = self.fills.saturating_add(day.fills);
        self.maker_volume = self.maker_volume.saturating_add(day.maker_volume);
        self.dir_rounds = self.dir_rounds.saturating_add(day.dir_rounds);
        self.dir_wins = self.dir_wins.saturating_add(day.dir_wins);
        if day.last > self.last {
            self.last = day.last;
        }
        self.active_days = self.active_days.saturating_add(1);
    }

    fn roi(&self) -> Option<f64> {
        (self.invested > 0).then(|| self.pnl as f64 / self.invested as f64)
    }

    fn win_rate(&self) -> Option<f64> {
        (self.rounds > 0).then(|| self.wins as f64 / self.rounds as f64)
    }

    fn dir_rate(&self) -> Option<f64> {
        (self.dir_rounds > 0).then(|| self.dir_wins as f64 / self.dir_rounds as f64)
    }

    fn maker_share(&self) -> Option<f64> {
        (self.volume > 0).then(|| (self.maker_volume as f64 / self.volume as f64).clamp(0.0, 1.0))
    }
}

struct PickSummary {
    appearances: usize,
    best_rank: usize,
    rank_sum: usize,
    top_days_pnl: i64,
    dates: Vec<(Date, usize, i64)>,
}

struct DailyPick {
    date: Date,
    rank: usize,
    key: String,
    acc: Acc,
}

fn group_label(group: &str) -> &'static str {
    match group {
        "crypto" => "全部加密货币市场",
        "commodity" => "全部大宗商品市场",
        "asia" => "全部亚洲个股市场",
        "us" => "全部美股/ETF市场",
        _ => "其他市场",
    }
}

pub struct ResolvedScope<'a> {
    pub markets: Vec<&'a Market>,
    pub canonical: String,
    pub label: String,
    pub kind: &'static str,
    pub wide: bool,
}

/// 解析提取范围: 单市场(series)、按标的(asset:BTC)、按大类(group:crypto)或全站(all)。
pub fn resolve_scope<'a>(app: &'a App, raw: &str) -> Out<ResolvedScope<'a>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        let m = app.primary();
        return Ok(ResolvedScope {
            markets: vec![m],
            canonical: m.series().to_string(),
            label: m.label.clone(),
            kind: "market",
            wide: false,
        });
    }
    if trimmed.eq_ignore_ascii_case("all") {
        let markets: Vec<&Market> = app.markets.iter().collect();
        return Ok(ResolvedScope {
            wide: markets.len() > 4,
            markets,
            canonical: "all".to_string(),
            label: "全部市场".to_string(),
            kind: "all",
        });
    }
    if let Some(rest) = trimmed.strip_prefix("asset:").or_else(|| trimmed.strip_prefix("ASSET:")) {
        let sym = rest.trim().to_ascii_uppercase();
        if sym.is_empty() || sym.len() > 20 || !sym.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(Fail::bad("标的格式无效"));
        }
        let markets: Vec<&Market> = app.markets.iter().filter(|m| market_symbol(m.series()).eq_ignore_ascii_case(&sym)).collect();
        if markets.is_empty() {
            return Err(Fail::bad(format!("看板没有管 {sym} 相关的市场")));
        }
        let (asset_name, _) = market_asset(markets[0].series());
        let label = format!("全部 {asset_name} 市场");
        return Ok(ResolvedScope {
            wide: markets.len() > 4,
            markets,
            canonical: format!("asset:{sym}"),
            label,
            kind: "asset",
        });
    }
    if let Some(rest) = trimmed.strip_prefix("group:").or_else(|| trimmed.strip_prefix("GROUP:")) {
        let grp = rest.trim().to_ascii_lowercase();
        let markets: Vec<&Market> = app.markets.iter().filter(|m| market_asset(m.series()).1 == grp).collect();
        if markets.is_empty() {
            return Err(Fail::bad("看板没有这个大类的市场"));
        }
        return Ok(ResolvedScope {
            wide: markets.len() > 4,
            markets,
            canonical: format!("group:{grp}"),
            label: group_label(&grp).to_string(),
            kind: "group",
        });
    }
    let market = app.market(trimmed)?;
    Ok(ResolvedScope {
        markets: vec![market],
        canonical: market.series().to_string(),
        label: market.label.clone(),
        kind: "market",
        wide: false,
    })
}

fn passes_filter(acc: &Acc, req: &TopRequest, flag: Option<i64>) -> bool {
    if acc.rounds < req.min_rounds || (req.max_rounds > 0 && acc.rounds > req.max_rounds) || acc.volume < req.min_volume {
        return false;
    }
    match req.metric {
        TopMetric::Pnl => {
            if req.only_profit && acc.pnl <= 0 {
                return false;
            }
        }
        TopMetric::Loss => {
            if req.only_profit && acc.pnl >= 0 {
                return false;
            }
        }
        TopMetric::Roi => {
            if acc.invested <= 0 {
                return false;
            }
            if req.only_profit && acc.pnl <= 0 {
                return false;
            }
        }
        TopMetric::Volume => {
            if acc.volume <= 0 {
                return false;
            }
            if req.only_profit && acc.pnl <= 0 {
                return false;
            }
        }
        TopMetric::WinRate => {
            if acc.rounds <= 0 {
                return false;
            }
            if req.only_profit && acc.pnl <= 0 {
                return false;
            }
        }
    }
    match req.api {
        ApiFilter::All => {}
        ApiFilter::Api => {
            if flag != Some(1) {
                return false;
            }
        }
        ApiFilter::Human => {
            if flag != Some(0) {
                return false;
            }
        }
        ApiFilter::NoApi => {
            if flag == Some(1) {
                return false;
            }
        }
    }
    match req.role {
        RoleFilter::All => {}
        RoleFilter::Taker => {
            if acc.volume <= 0 || acc.maker_volume.saturating_mul(2) >= acc.volume {
                return false;
            }
        }
        RoleFilter::Maker => {
            if acc.volume <= 0 || acc.maker_volume.saturating_mul(2) < acc.volume {
                return false;
            }
        }
        RoleFilter::PureMaker => {
            if acc.volume <= 0 || acc.volume.saturating_sub(acc.maker_volume) > TAKER_SLACK {
                return false;
            }
        }
    }
    true
}

fn cmp_metric(metric: TopMetric, lk: &str, left: &Acc, rk: &str, right: &Acc) -> Ordering {
    match metric {
        TopMetric::Pnl => (Reverse(left.pnl), Reverse(left.volume), lk).cmp(&(Reverse(right.pnl), Reverse(right.volume), rk)),
        TopMetric::Loss => (left.pnl, Reverse(left.volume), lk).cmp(&(right.pnl, Reverse(right.volume), rk)),
        TopMetric::Roi => {
            let lr = left.roi().unwrap_or(f64::NEG_INFINITY);
            let rr = right.roi().unwrap_or(f64::NEG_INFINITY);
            rr.total_cmp(&lr)
                .then_with(|| (Reverse(left.pnl), Reverse(left.volume), lk).cmp(&(Reverse(right.pnl), Reverse(right.volume), rk)))
        }
        TopMetric::Volume => (Reverse(left.volume), Reverse(left.pnl), lk).cmp(&(Reverse(right.volume), Reverse(right.pnl), rk)),
        TopMetric::WinRate => {
            let lw = left.win_rate().unwrap_or(f64::NEG_INFINITY);
            let rw = right.win_rate().unwrap_or(f64::NEG_INFINITY);
            rw.total_cmp(&lw)
                .then_with(|| (Reverse(left.rounds), Reverse(left.pnl), lk).cmp(&(Reverse(right.rounds), Reverse(right.pnl), rk)))
        }
    }
}

/// 读取某一天的聚合地址表(单市场直接零拷贝借用, 多市场按小写地址累加)。
struct DayLoaded {
    settled: i64,
    total: usize,
    complete: bool,
    failed: Option<String>,
    rows: HashMap<String, Acc>,
}

fn load_day(markets: &[&Market], day: Date) -> DayLoaded {
    let mut settled = 0i64;
    let mut total = 0usize;
    let mut all_complete = true;
    let mut any_ok = false;
    let mut first_err: Option<String> = None;
    let mut merged: HashMap<String, Acc> = HashMap::new();

    for market in markets {
        match market.engine.day_people(day, true) {
            Ok(Some(found)) => {
                any_ok = true;
                settled = settled.saturating_add(found.info.settled);
                total = total.saturating_add(found.info.total);
                if !found.info.complete {
                    all_complete = false;
                }
                if found.rows.is_empty() {
                    continue;
                }
                if merged.is_empty() {
                    merged.reserve(found.rows.len());
                }
                for row in found.rows.iter() {
                    let key = row.address.to_ascii_lowercase();
                    match merged.get_mut(&key) {
                        Some(acc) => acc.absorb_person(row),
                        None => {
                            merged.insert(key, Acc::from_person(row));
                        }
                    }
                }
            }
            Ok(None) => {
                all_complete = false;
            }
            Err(fail) => {
                all_complete = false;
                if first_err.is_none() {
                    first_err = Some(fail.to_string());
                }
            }
        }
    }

    DayLoaded {
        settled,
        total,
        complete: any_ok && all_complete && first_err.is_none(),
        failed: (!any_ok).then_some(first_err).flatten(),
        rows: merged,
    }
}

/// 执行按日/区间 Top N 批量提取。
pub fn daily_top(app: &App, req: &TopRequest) -> Out<Value> {
    if req.start > req.end {
        return Err(Fail::bad("开始日期不能晚于结束日期"));
    }
    if req.top == 0 || req.top > MAX_TOPN {
        return Err(Fail::bad(format!("top 应当是 1 ~ {MAX_TOPN}")));
    }
    let resolved = resolve_scope(app, &req.scope)?;
    let max_days = if resolved.wide { MAX_TOPN_MULTI_DAYS } else { MAX_TOPN_DAYS };

    let mut dates: Vec<Date> = Vec::new();
    let mut cur = req.start;
    while cur <= req.end {
        dates.push(cur);
        if dates.len() > max_days {
            return Err(Fail::bad(if resolved.wide {
                format!("跨全部市场或大类一次最多提取 {MAX_TOPN_MULTI_DAYS} 天")
            } else {
                format!("一次最多提取 {MAX_TOPN_DAYS} 天")
            }));
        }
        match shift_date(cur, 1) {
            Some(next) => cur = next,
            None => break,
        }
    }

    // 若需要按 API 标记前置筛选, 一次性读全表标记(通常几万条 < 5ms); 否则最后只查入围地址
    let all_flags = if req.api != ApiFilter::All {
        Some(app.engine.cache.get_flags::<&str>(None)?)
    } else {
        None
    };

    let mut range_acc: HashMap<String, Acc> = HashMap::new();
    let mut day_stats: Vec<Value> = Vec::with_capacity(dates.len());
    let mut empty_days: Vec<String> = Vec::new();
    let mut incomplete_days: Vec<String> = Vec::new();
    let mut failed_days: Vec<Value> = Vec::new();
    let mut counted_days = 0usize;

    let mut daily_picks: Vec<DailyPick> = Vec::new();
    let mut summary_meta: HashMap<String, PickSummary> = HashMap::new();

    for &day in &dates {
        let loaded = load_day(&resolved.markets, day);
        if let Some(err) = loaded.failed {
            failed_days.push(json!({"date": day.to_string(), "error": err}));
            day_stats.push(json!({
                "date": day.to_string(),
                "settled": 0,
                "total": loaded.total,
                "complete": false,
                "traders": 0,
                "picked": 0,
                "error": true,
            }));
            continue;
        }
        if loaded.settled == 0 || loaded.rows.is_empty() {
            empty_days.push(day.to_string());
            day_stats.push(json!({
                "date": day.to_string(),
                "settled": loaded.settled,
                "total": loaded.total,
                "complete": loaded.complete,
                "traders": 0,
                "picked": 0,
            }));
            continue;
        }
        counted_days += 1;
        if !loaded.complete {
            incomplete_days.push(day.to_string());
        }

        let traders = loaded.rows.len();
        for (key, acc) in &loaded.rows {
            match range_acc.get_mut(key) {
                Some(total) => total.absorb_day(acc),
                None => {
                    range_acc.insert(key.clone(), acc.clone());
                }
            }
        }

        let mut picked_today = 0usize;
        if req.mode == TopMode::Daily {
            let mut ranked: Vec<(&String, &Acc)> = loaded
                .rows
                .iter()
                .filter(|(key, acc)| {
                    let flag = all_flags.as_ref().and_then(|m| m.get(key.as_str()).map(|e| e.0));
                    passes_filter(acc, req, flag)
                })
                .collect();
            ranked.sort_unstable_by(|(lk, la), (rk, ra)| cmp_metric(req.metric, lk, la, rk, ra));
            for (idx, (key, acc)) in ranked.into_iter().take(req.top).enumerate() {
                let rank = idx + 1;
                picked_today += 1;
                daily_picks.push(DailyPick { date: day, rank, key: key.clone(), acc: acc.clone() });
                match summary_meta.get_mut(key) {
                    Some(meta) => {
                        meta.appearances += 1;
                        meta.best_rank = meta.best_rank.min(rank);
                        meta.rank_sum += rank;
                        meta.top_days_pnl = meta.top_days_pnl.saturating_add(acc.pnl);
                        meta.dates.push((day, rank, acc.pnl));
                    }
                    None => {
                        summary_meta.insert(
                            key.clone(),
                            PickSummary {
                                appearances: 1,
                                best_rank: rank,
                                rank_sum: rank,
                                top_days_pnl: acc.pnl,
                                dates: vec![(day, rank, acc.pnl)],
                            },
                        );
                    }
                }
            }
        }

        day_stats.push(json!({
            "date": day.to_string(),
            "settled": loaded.settled,
            "total": loaded.total,
            "complete": loaded.complete,
            "traders": traders,
            "picked": picked_today,
        }));
    }

    // 区间合并模式: 先从 range_acc 选出总榜前 N 名, 再从 LRU 缓存读取它们的逐日明细
    let summary_order: Vec<String> = match req.mode {
        TopMode::Daily => {
            let mut order: Vec<String> = summary_meta.keys().cloned().collect();
            order.sort_unstable_by(|lk, rk| {
                let lm = &summary_meta[lk];
                let rm = &summary_meta[rk];
                let la = &range_acc[lk];
                let ra = &range_acc[rk];
                Reverse(lm.appearances)
                    .cmp(&Reverse(rm.appearances))
                    .then_with(|| cmp_metric(req.metric, lk, la, rk, ra))
                    .then_with(|| lm.best_rank.cmp(&rm.best_rank))
                    .then_with(|| lk.cmp(rk))
            });
            order
        }
        TopMode::Range => {
            let mut ranked: Vec<(&String, &Acc)> = range_acc
                .iter()
                .filter(|(key, acc)| {
                    let flag = all_flags.as_ref().and_then(|m| m.get(key.as_str()).map(|e| e.0));
                    passes_filter(acc, req, flag)
                })
                .collect();
            ranked.sort_unstable_by(|(lk, la), (rk, ra)| cmp_metric(req.metric, lk, la, rk, ra));
            let order: Vec<String> = ranked.into_iter().take(req.top).map(|(k, _)| k.clone()).collect();
            let picked_set: HashSet<&str> = order.iter().map(String::as_str).collect();
            if !picked_set.is_empty() {
                for (day_idx, &day) in dates.iter().enumerate() {
                    let loaded = load_day(&resolved.markets, day);
                    if loaded.settled == 0 || loaded.rows.is_empty() {
                        continue;
                    }
                    let mut present: Vec<(&String, &Acc)> = loaded.rows.iter().filter(|(k, _)| picked_set.contains(k.as_str())).collect();
                    if present.is_empty() {
                        continue;
                    }
                    // 计算当天全体中各入围钱包的名次(按当前 metric 排序)
                    let mut all_day: Vec<(&String, &Acc)> = loaded.rows.iter().collect();
                    all_day.sort_unstable_by(|(lk, la), (rk, ra)| cmp_metric(req.metric, lk, la, rk, ra));
                    let mut day_ranks: HashMap<&str, usize> = HashMap::with_capacity(present.len());
                    for (idx, (k, _)) in all_day.iter().enumerate() {
                        if picked_set.contains(k.as_str()) {
                            day_ranks.insert(k.as_str(), idx + 1);
                            if day_ranks.len() == present.len() {
                                break;
                            }
                        }
                    }
                    present.sort_unstable_by_key(|(k, _)| day_ranks.get(k.as_str()).copied().unwrap_or(usize::MAX));
                    let picked_count = present.len();
                    for (key, acc) in present {
                        let rank = day_ranks.get(key.as_str()).copied().unwrap_or(0);
                        daily_picks.push(DailyPick { date: day, rank, key: key.clone(), acc: acc.clone() });
                        match summary_meta.get_mut(key) {
                            Some(meta) => {
                                meta.appearances += 1;
                                if rank > 0 {
                                    meta.best_rank = meta.best_rank.min(rank);
                                    meta.rank_sum += rank;
                                }
                                meta.top_days_pnl = meta.top_days_pnl.saturating_add(acc.pnl);
                                meta.dates.push((day, rank, acc.pnl));
                            }
                            None => {
                                summary_meta.insert(
                                    key.clone(),
                                    PickSummary {
                                        appearances: 1,
                                        best_rank: rank,
                                        rank_sum: rank,
                                        top_days_pnl: acc.pnl,
                                        dates: vec![(day, rank, acc.pnl)],
                                    },
                                );
                            }
                        }
                    }
                    if let Some(stat) = day_stats.get_mut(day_idx).and_then(Value::as_object_mut) {
                        stat.insert("picked".into(), json!(picked_count));
                    }
                }
            }
            order
        }
    };

    let overall_rank: HashMap<&str, usize> = summary_order.iter().enumerate().map(|(i, k)| (k.as_str(), i + 1)).collect();
    let names = if summary_order.is_empty() {
        HashMap::new()
    } else {
        app.engine.cache.names_of(&summary_order)?
    };
    let flags_subset = if all_flags.is_none() && !summary_order.is_empty() {
        Some(app.engine.cache.get_flags(Some(&summary_order))?)
    } else {
        None
    };
    let flag_of = |key: &str| -> Option<i64> {
        if let Some(map) = &all_flags {
            map.get(key).map(|e| e.0)
        } else if let Some(map) = &flags_subset {
            map.get(key).map(|e| e.0)
        } else {
            None
        }
    };

    let top3_gains = collect_top3_round_gains(&resolved.markets, &dates, &summary_order);

    let summary_json: Vec<Value> = summary_order
        .iter()
        .enumerate()
        .filter_map(|(idx, key)| {
            let total = range_acc.get(key)?;
            let meta = summary_meta.get(key);
            let appearances = meta.map(|m| m.appearances).unwrap_or(total.active_days as usize);
            let best_rank = meta.map(|m| m.best_rank).unwrap_or(0);
            let avg_rank = meta
                .filter(|m| m.appearances > 0 && m.rank_sum > 0)
                .map(|m| (m.rank_sum as f64 / m.appearances as f64 * 100.0).round() / 100.0);
            let top_days_pnl = meta.map(|m| m.top_days_pnl).unwrap_or(total.pnl);
            let non_top_days_pnl = (req.mode == TopMode::Daily).then(|| total.pnl.saturating_sub(top_days_pnl));
            let (top3_rounds_pnl, ex_top3_rounds_pnl, top3_rounds_count) = match top3_gains.as_ref() {
                Some(map) => {
                    let (sum3, cnt3) = map.get(key).copied().unwrap_or((0, 0));
                    (Some(sum3), Some(total.pnl.saturating_sub(sum3)), Some(cnt3))
                }
                None => (None, None, None),
            };
            let mut dates_list: Vec<(Date, usize, i64)> = meta.map(|m| m.dates.clone()).unwrap_or_default();
            dates_list.sort_unstable_by_key(|a| Reverse(a.0));
            let dates_json: Vec<Value> = dates_list
                .into_iter()
                .map(|(d, r, p)| json!({"date": d.to_string(), "rank": r, "pnl": p}))
                .collect();
            Some(json!({
                "overallRank": idx + 1,
                "address": total.address,
                "name": names.get(key).cloned().unwrap_or_default(),
                "apiFlag": flag_of(key),
                "appearances": appearances,
                "activeDays": total.active_days,
                "bestRank": best_rank,
                "avgRank": avg_rank,
                "topDaysPnl": top_days_pnl,
                "nonTopDaysPnl": non_top_days_pnl,
                "totalRangePnl": total.pnl,
                "top3RoundsPnl": top3_rounds_pnl,
                "exTop3RoundsPnl": ex_top3_rounds_pnl,
                "top3RoundsCount": top3_rounds_count,
                "invested": total.invested,
                "roi": total.roi(),
                "volume": total.volume,
                "rounds": total.rounds,
                "wins": total.wins,
                "losses": total.losses,
                "winRate": total.win_rate(),
                "dirRounds": total.dir_rounds,
                "dirWins": total.dir_wins,
                "dirRate": total.dir_rate(),
                "makerShare": total.maker_share(),
                "fees": total.fees,
                "rebates": total.rebates,
                "lastTrade": total.last,
                "dates": dates_json,
            }))
        })
        .collect();

    // 逐日明细按日期降序、名次升序(同日内第 1..N 名)
    daily_picks.sort_unstable_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| a.rank.cmp(&b.rank))
            .then_with(|| overall_rank.get(a.key.as_str()).cmp(&overall_rank.get(b.key.as_str())))
    });

    let daily_json: Vec<Value> = daily_picks
        .iter()
        .map(|item| {
            let total = range_acc.get(&item.key);
            let appearances = summary_meta.get(&item.key).map(|m| m.appearances).unwrap_or(1);
            json!({
                "date": item.date.to_string(),
                "rank": item.rank,
                "overallRank": overall_rank.get(item.key.as_str()).copied().unwrap_or(0),
                "address": item.acc.address,
                "name": names.get(&item.key).cloned().unwrap_or_default(),
                "apiFlag": flag_of(&item.key),
                "appearances": appearances,
                "pnl": item.acc.pnl,
                "invested": item.acc.invested,
                "roi": item.acc.roi(),
                "volume": item.acc.volume,
                "rounds": item.acc.rounds,
                "wins": item.acc.wins,
                "losses": item.acc.losses,
                "winRate": item.acc.win_rate(),
                "dirRounds": item.acc.dir_rounds,
                "dirWins": item.acc.dir_wins,
                "dirRate": item.acc.dir_rate(),
                "makerShare": item.acc.maker_share(),
                "fees": item.acc.fees,
                "rebates": item.acc.rebates,
                "lastTrade": item.acc.last,
                "totalRangePnl": total.map(|t| t.pnl).unwrap_or(item.acc.pnl),
            })
        })
        .collect();

    let utc_offset = resolved.markets[0].engine.utc_offset(req.end);
    let markets_meta: Vec<Value> = resolved.markets.iter().map(|m| m.json()).collect();

    Ok(json!({
        "meta": {
            "scope": resolved.canonical,
            "scopeLabel": resolved.label,
            "scopeKind": resolved.kind,
            "markets": markets_meta,
            "start": req.start.to_string(),
            "end": req.end.to_string(),
            "days": dates.len(),
            "countedDays": counted_days,
            "emptyDays": empty_days,
            "incompleteDays": incomplete_days,
            "failedDays": failed_days,
            "mode": req.mode.as_str(),
            "metric": req.metric.as_str(),
            "top": req.top,
            "onlyProfit": req.only_profit,
            "minRounds": req.min_rounds,
            "maxRounds": req.max_rounds,
            "minVolume": req.min_volume,
            "api": req.api.as_str(),
            "role": req.role.as_str(),
            "utcOffset": utc_offset,
            "timezone": app.engine.zone.label,
            "uniqueCount": summary_json.len(),
            "dailyRowCount": daily_json.len(),
        },
        "dayStats": day_stats,
        "summary": summary_json,
        "daily": daily_json,
    }))
}

/// 快速统计入围钱包在选定日期内「最赚的 3 轮盈利合计」(用于计算剔除最赚 3 轮后是否仍盈利)。
/// 仅对匹配到的钱包键做增量扫描(`find_records`), 不反序列化其余地址; 超过时间预算(1.5s)或跨全站超长区间时优雅降级返回 None。
fn collect_top3_round_gains(markets: &[&Market], dates: &[Date], keys: &[String]) -> Option<HashMap<String, (i64, usize)>> {
    if keys.is_empty() || keys.len() > 250 || markets.len().saturating_mul(dates.len()) > 60 {
        return None;
    }
    let began = Instant::now();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    // 每个钱包保留最高 3 个单轮正盈利(降序)及命中正盈利轮数
    let mut best: HashMap<String, ([i64; 3], usize)> = HashMap::with_capacity(keys.len());

    for market in markets {
        let engine = &market.engine;
        let mut all_starts: Vec<i64> = Vec::new();
        for &day in dates {
            let slots = engine.slots(day).ok()?;
            let (Some(&first), Some(&last)) = (slots.first(), slots.last()) else { continue };
            let stamps = engine.cache.round_stamps(&engine.series, first, last).ok()?;
            for (start, (_, state, _)) in stamps {
                if state == State::Settled.as_str() {
                    all_starts.push(start);
                }
            }
        }
        all_starts.sort_unstable();
        all_starts.dedup();
        for chunk in all_starts.chunks(100) {
            if began.elapsed().as_secs_f64() > 1.5 {
                return None;
            }
            let rows = engine.cache.raw_rounds(&engine.series, chunk, true).ok()?;
            for row in rows {
                if row.state != State::Settled.as_str() {
                    continue;
                }
                let Some(blob) = row.data.as_deref().filter(|b| !b.is_empty()) else { continue };
                let found = find_records(blob, &key_refs).ok()?;
                for (k, vals) in found {
                    let pnl = vals.get(f::PNL).copied().unwrap_or(0);
                    if pnl <= 0 {
                        continue;
                    }
                    let slot = best.entry(k).or_insert(([0; 3], 0));
                    slot.1 = slot.1.saturating_add(1).min(3);
                    if pnl > slot.0[2] {
                        slot.0[2] = pnl;
                        if slot.0[2] > slot.0[1] {
                            slot.0.swap(1, 2);
                        }
                        if slot.0[1] > slot.0[0] {
                            slot.0.swap(0, 1);
                        }
                    }
                }
            }
        }
    }

    let mut out = HashMap::with_capacity(best.len());
    for (k, (top3, cnt)) in best {
        out.insert(k, (top3[0].saturating_add(top3[1]).saturating_add(top3[2]), cnt));
    }
    Some(out)
}

