//! 平局提醒: 看板管的各个市场最近几天判了平局的轮次。
//!
//! 一轮收盘价和开盘价一样就判平局, 两个方向每份各兑 0.5: 吃单付的手续费白付, 只押了一边的按 0.5 结算。正常行情里平局很少;
//! 一连几轮平局、几个市场同一时刻收盘的都平, 多半是价格源停了(一直报同一个价, 或者干脆不报), 页面据此提醒先别下单。
//! 只读本地缓存(后台同步写进来的结果), 不另外问 predict.fun。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::clock;

use super::app::{market_asset, Market};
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

#[derive(Default)]
pub struct Ties {
    /// (算的时间, 几天, 回答)
    cache: Mutex<Option<(Instant, usize, Arc<Value>)>>,
}

impl Ties {
    /// 到今天(看板的时区)为止 `days` 天, 看板管的每个市场: 每天结算了几轮、平了几轮(各列见 dayFields), 和这几天里平局的那几轮
    /// (各列见 tieFields, 从早到晚)。`latest` 是这几天里最近结算的那一轮的开始时间(一轮都没有是 null): 页面拿它算"最近连着几轮
    /// 都是平局"、哪些平局是新出来的。
    ///
    /// 回答: `{"now", "today", "dates", "dayFields", "tieFields", "markets": [{"series", "label", "group", "interval", "latest",
    /// "days", "ties"}]}`。dates 从早到晚, days 和它一一对应; markets 按看板管的先后, group 是标的的分组(crypto 是加密货币)。
    pub fn recent(&self, markets: &[Market], days: usize) -> Out<Arc<Value>> {
        if let Some((stamp, count, cached)) = &*locked(&self.cache) {
            if *count == days && stamp.elapsed().as_secs_f64() < FRESH {
                return Ok(cached.clone());
            }
        }
        let began = Instant::now();
        let Some(primary) = markets.first().map(|market| &market.engine) else {
            return Ok(Arc::new(json!({"markets": []})));
        };
        let today = primary.today();
        let dates: Vec<Date> = (0..days as i64).rev().filter_map(|back| clock::shift_date(today, -back)).collect();
        let mut list = Vec::with_capacity(markets.len());
        for market in markets {
            let engine = &market.engine;
            // 每一天的第一轮和最后一轮(开始时间); 这一天没有轮次是 None
            let mut spans: Vec<Option<(i64, i64)>> = Vec::with_capacity(dates.len());
            for day in &dates {
                let slots = engine.slots(*day)?;
                spans.push(slots.first().copied().zip(slots.last().copied()));
            }
            let mut daily = vec![[0i64; 2]; dates.len()];
            let (mut ties, mut latest) = (Vec::new(), None::<i64>);
            let first = spans.iter().flatten().map(|span| span.0).min();
            let last = spans.iter().flatten().map(|span| span.1).max();
            if let (Some(first), Some(last)) = (first, last) {
                let mut at = 0;
                for (start, meta) in engine.cache.settled_ties(&engine.series, first, last)? {
                    // 轮次从早到晚, 日子也从早到晚: 往后找它落在哪一天
                    while at < spans.len() && spans[at].is_none_or(|(_, end)| start > end) {
                        at += 1;
                    }
                    let Some(Some((day_first, _))) = spans.get(at) else {
                        break;
                    };
                    if start < *day_first {
                        continue;
                    }
                    latest = Some(start);
                    daily[at][0] += 1;
                    if let Some(meta) = meta {
                        daily[at][1] += 1;
                        let meta: Value = serde_json::from_str(&meta).unwrap_or(Value::Null);
                        let price = |key: &str| meta.get(key).filter(|value| value.is_number()).cloned().unwrap_or(Value::Null);
                        ties.push(json!([start, price("startPrice"), price("endPrice")]));
                    }
                }
            }
            let (_, group) = market_asset(&engine.series);
            list.push(json!({
                "series": engine.series,
                "label": market.label,
                "group": group,
                "interval": engine.interval,
                "latest": latest,
                "days": daily,
                "ties": ties,
            }));
        }
        let data = Arc::new(json!({
            "now": primary.now(),
            "today": today.to_string(),
            "dates": dates.iter().map(|day| day.to_string()).collect::<Vec<_>>(),
            "dayFields": TIE_DAY_FIELDS,
            "tieFields": TIE_FIELDS,
            "markets": list,
        }));
        *locked(&self.cache) = Some((began, days, data.clone()));
        Ok(data)
    }

    /// 让下一次重新算(测试里用)。
    #[cfg(test)]
    pub fn forget(&self) {
        *locked(&self.cache) = None;
    }
}
