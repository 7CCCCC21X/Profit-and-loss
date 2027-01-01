//! 平局提醒: 看板管的各个市场最近几天判了平局的轮次。
//!
//! 一轮收盘价和开盘价一样就判平局, 两个方向每份各兑 0.5: 吃单付的手续费白付, 只押了一边的按 0.5 结算。正常行情里平局很少;
//! 一连几轮平局、几个市场同一时刻收盘的都平, 多半是价格源停了(一直报同一个价, 或者干脆不报), 页面据此提醒先别下单。
//! 只读本地缓存(后台同步写进来的结果), 不另外问 predict.fun。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::cache::parse_meta;
use crate::clock;

use super::app::{market_asset, Market};
use super::engine::Engine;
use super::{locked, Out};

/// 最多看几天
pub const MAX_TIE_DAYS: usize = 30;
/// 页面没说看几天时: 今天和昨天
pub const TIE_DAYS: usize = 2;
/// 每个市场每一天的那两个数: 结算了几轮、其中平局几轮
pub const TIE_DAY_FIELDS: [&str; 2] = ["settled", "ties"];
/// 平局的每一轮: 开始时间、开始价、结束价(价格是这一轮的市场信息里写的, 没写是 null)
pub const TIE_FIELDS: [&str; 3] = ["start", "startPrice", "endPrice"];
/// 算好的回答几秒内直接用(每个开着的页面都在定时问)
const FRESH: f64 = 2.0;

/// 看哪一段的平局。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TieSpan {
    /// 到今天(看板的时区)为止几天
    Days(usize),
    /// 滚动近几个小时: 每个市场算哪几轮, 和它自己的近 N 小时榜(/api/recent)一样
    Hours(i64),
}

/// 一个市场用于查询平局的轻量句柄(后台 Telegram 提醒线程也能直接持有, 不循环引用 App)。
#[derive(Clone)]
pub struct TieSource {
    pub engine: Arc<Engine>,
    pub label: String,
}

impl TieSource {
    pub fn from_market(market: &Market) -> TieSource {
        TieSource { engine: market.engine.clone(), label: market.label.clone() }
    }
}

/// 一轮平局记录。
#[derive(Clone, Debug, PartialEq)]
pub struct TieRound {
    pub start: i64,
    pub start_price: Option<f64>,
    pub end_price: Option<f64>,
}

/// 一个市场最近几天的结算和平局汇总。
#[derive(Clone, Debug)]
pub struct MarketTies {
    pub series: String,
    pub label: String,
    pub group: &'static str,
    pub interval: i64,
    pub latest: Option<i64>,
    pub days: Vec<[i64; 2]>,
    pub ties: Vec<TieRound>,
}

/// 全部市场最近几天的平局快照。
#[derive(Clone, Debug)]
pub struct TieSnapshot {
    pub now: f64,
    pub today: Date,
    pub dates: Vec<Date>,
    pub markets: Vec<MarketTies>,
}

/// 从本地缓存收集各市场最近 `days` 天的结算和平局轮次(不请求外部接口)。
pub fn collect_ties(sources: &[TieSource], days: usize) -> Out<TieSnapshot> {
    collect_ties_in(sources, TieSpan::Days(days))
}

/// 同 [`collect_ties`], 但看的是 `span` 这一段。滚动近几个小时的也按天分开数: 从这几个小时里最早的那一轮所在的那天, 到今天。
pub fn collect_ties_in(sources: &[TieSource], span: TieSpan) -> Out<TieSnapshot> {
    let Some(primary) = sources.first().map(|source| &source.engine) else {
        return Ok(TieSnapshot { now: 0.0, today: Date::constant(1970, 1, 1), dates: Vec::new(), markets: Vec::new() });
    };
    let today = primary.today();
    // 滚动的: 各个市场的起止时间(和 sources 一一对应)
    let windows: Option<Vec<(i64, i64)>> = match span {
        TieSpan::Days(_) => None,
        TieSpan::Hours(hours) => Some(sources.iter().map(|source| source.engine.recent_window(hours)).collect()),
    };
    let dates: Vec<Date> = match (&windows, span) {
        (None, TieSpan::Days(days)) => (0..days as i64).rev().filter_map(|back| clock::shift_date(today, -back)).collect(),
        (windows, _) => {
            let first = windows.iter().flatten().map(|(first, _)| primary.day_of(*first)).min().unwrap_or(today);
            std::iter::successors(Some(first), |day| clock::shift_date(*day, 1)).take_while(|day| *day <= today).collect()
        }
    };
    let mut list = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let engine = &source.engine;
        let window = windows.as_ref().map(|windows| windows[index]);
        // 每一天的本地日历起止秒 [begin, end_excl): 既包含常规 day_slots, 也兼容夏令时换时/日线偏移
        let mut bounds: Vec<(i64, i64)> = Vec::with_capacity(dates.len());
        for day in &dates {
            let begin = engine.zone.day_start_plus(*day, 0).unwrap_or(0).div_euclid(1_000_000);
            let end_excl = clock::shift_date(*day, 1)
                .and_then(|next| engine.zone.day_start_plus(next, 0))
                .map(|us| us.div_euclid(1_000_000))
                .unwrap_or_else(|| begin.saturating_add(86400));
            // 滚动的: 每天只数落在这一段里的(一天都不在这一段里的, 起止一样, 一轮也没有)
            let (begin, end_excl) = window.map_or((begin, end_excl), |(first, until)| (begin.max(first), end_excl.min(until)));
            bounds.push((begin, end_excl.max(begin)));
        }
        let mut daily = vec![[0i64; 2]; dates.len()];
        let (mut ties, mut latest) = (Vec::new(), None::<i64>);
        if let (Some((first, _)), Some((_, last_excl))) = (bounds.first().copied(), bounds.last().copied()) {
            if last_excl > first {
                let mut at = 0;
                for (start, meta) in engine.cache.settled_ties(&engine.series, first, last_excl - 1)? {
                    while at < bounds.len() && start >= bounds[at].1 {
                        at += 1;
                    }
                    let Some(&(day_begin, _)) = bounds.get(at) else {
                        break;
                    };
                    if start < day_begin {
                        continue;
                    }
                    latest = Some(start);
                    daily[at][0] += 1;
                    if let Some(meta) = meta {
                        daily[at][1] += 1;
                        let meta = parse_meta(&meta).unwrap_or_default();
                        let price = |key: &str| meta.get(key).and_then(Value::as_f64).filter(|value| value.is_finite());
                        ties.push(TieRound { start, start_price: price("startPrice"), end_price: price("endPrice") });
                    }
                }
            }
        }
        let (_, group) = market_asset(&engine.series);
        list.push(MarketTies {
            series: engine.series.clone(),
            label: source.label.clone(),
            group,
            interval: engine.interval,
            latest,
            days: daily,
            ties,
        });
    }
    Ok(TieSnapshot { now: primary.now(), today, dates, markets: list })
}

#[derive(Default)]
pub struct Ties {
    /// 哪一段 -> (算的时间, 回答)
    cache: Mutex<HashMap<TieSpan, (Instant, Arc<Value>)>>,
}

impl Ties {
    /// `span` 这一段里, 看板管的每个市场: 每天结算了几轮、平了几轮(各列见 dayFields), 和这几天里平局的那几轮
    /// (各列见 tieFields, 从早到晚)。`latest` 是这几天里最近结算的那一轮的开始时间(一轮都没有是 null): 页面拿它算"最近连着几轮
    /// 都是平局"、哪些平局是新出来的。
    ///
    /// 回答: `{"now", "today", "dates", "dayFields", "tieFields", "markets": [{"series", "label", "group", "interval", "latest",
    /// "days", "ties"}]}`。dates 从早到晚, days 和它一一对应; markets 按看板管的先后, group 是标的的分组(crypto 是加密货币)。
    /// 滚动近几个小时的另外带着 `"hours"`, 头一天和最后一天只数落在这一段里的。
    pub fn recent(&self, markets: &[Market], span: TieSpan) -> Out<Arc<Value>> {
        if let Some((stamp, cached)) = locked(&self.cache).get(&span) {
            if stamp.elapsed().as_secs_f64() < FRESH {
                return Ok(cached.clone());
            }
        }
        let began = Instant::now();
        if markets.is_empty() {
            return Ok(Arc::new(json!({"markets": []})));
        }
        let sources: Vec<TieSource> = markets.iter().map(TieSource::from_market).collect();
        let snap = collect_ties_in(&sources, span)?;
        let list: Vec<Value> = snap
            .markets
            .iter()
            .map(|market| {
                let ties: Vec<Value> = market
                    .ties
                    .iter()
                    .map(|tie| json!([tie.start, tie.start_price, tie.end_price]))
                    .collect();
                json!({
                    "series": market.series,
                    "label": market.label,
                    "group": market.group,
                    "interval": market.interval,
                    "latest": market.latest,
                    "days": market.days,
                    "ties": ties,
                })
            })
            .collect();
        let mut reply = json!({
            "now": snap.now,
            "today": snap.today.to_string(),
            "dates": snap.dates.iter().map(|day| day.to_string()).collect::<Vec<_>>(),
            "dayFields": TIE_DAY_FIELDS,
            "tieFields": TIE_FIELDS,
            "markets": list,
        });
        if let TieSpan::Hours(hours) = span {
            reply["hours"] = json!(hours);
        }
        let data = Arc::new(reply);
        locked(&self.cache).insert(span, (began, data.clone()));
        Ok(data)
    }

    /// 让下一次重新算(后台新结算了轮次时立即失效)。
    pub fn invalidate(&self) {
        locked(&self.cache).clear();
    }

    /// 让下一次重新算(测试里用)。
    #[cfg(test)]
    pub fn forget(&self) {
        self.invalidate();
    }
}
