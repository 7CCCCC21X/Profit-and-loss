//! 账号: 一个地址在 Predict 上的第一笔成交是什么时候。
//!
//! 接口不给账号的注册日期(账户接口只有地址、昵称、头像和积分), 就拿第一笔成交当"注册了多久"的近似。
//! 成交接口按时间从新到旧给, 可以只要"某个时刻以前最新的那一笔"。所以二分着找: 某个时刻以前一笔都没有,
//! 第一笔就在它之后; 有的话, 第一笔不晚于查到的那一笔。每次只要一笔(几百字节), 问十几次就能定到一小时以内,
//! 再把那一小时里的成交要来: 一页装得下, 最旧的那一笔就是第一笔; 装不下(刚开始就成交得很密), 第一笔在这一页
//! 最旧的那一笔以前, 接着二分到一分钟、一秒、一毫秒以内再要, 直到一页装得下 —— 报的总是真正的第一笔。
//!
//! 查到的第一笔成交不会再变, 永久存在缓存里; 一笔成交都没有的过一天可以再查。离线时只读缓存。
//! 以前的版本在最后一页装不下时就停了, 报的可能晚了不到一小时: 这样的旧结果联网时再核实一次(一般一个请求)。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::api::ApiError;
use crate::cache::FirstTrade;
use crate::client::{Api, Query};
use crate::clock::{shift_date, Zone};
use crate::rounds::event_micros;

use super::engine::Engine;
use super::{
    locked, Out, SharedApi, ACCOUNT_FLOOR_MS, ACCOUNT_LAST_PAGE, ACCOUNT_LOOKUPS, ACCOUNT_NONE_TTL, ACCOUNT_RETRY, ACCOUNT_STEPS, ACCOUNT_STEP_MS,
    ACCOUNT_TODAY_TTL,
};

/// 单个 /api/activity 请求最多花几秒补全缺口; 超时把已经拿到的先落盘并返回 pending, 下一次继续
const ACTIVITY_FETCH_BUDGET: f64 = 2.5;

/// 某个时刻以前(不含)这个地址最新的那几笔成交的时间(Unix 毫秒), 新的在前; `after` 给了的话只要它以后(不含)的。
fn trade_times(api: &dyn Api, address: &str, after: Option<i64>, before: i64, count: usize) -> Result<Vec<i64>, ApiError> {
    let query = Query::new()
        .with("signerAddress", address)
        .opt("executedAfter", after)
        .with("executedBefore", before)
        .with("first", count);
    let payload = api.get("/orders/matches", &query)?;
    let events = payload["data"].as_array().map(Vec::as_slice).unwrap_or_default();
    events
        .iter()
        .map(|event| {
            let micros = event_micros(&event["executedAt"]).map_err(|err| ApiError::network(format!("成交时间读不出来: {err}")))?;
            Ok(micros.div_euclid(1000))
        })
        .collect()
}

/// 某个时刻以前(不含)这个地址最新的那一笔成交。
fn newest_before(api: &dyn Api, address: &str, before: i64) -> Result<Option<i64>, ApiError> {
    Ok(trade_times(api, address, None, before, 1)?.first().copied())
}

/// 第一笔成交在 [low, high] 里(low 以前一笔都没有, high 是一笔成交的时间, 都是 Unix 毫秒), 把它找出来。
/// 先二分到一小时以内, 把这一段的成交要来; 一页装不下的话第一笔在这一页最旧的那一笔以前, 接着二分到一分钟、
/// 一秒、一毫秒以内再要。
fn first_between(api: &dyn Api, address: &str, mut low: i64, mut high: i64) -> Result<i64, ApiError> {
    for step in ACCOUNT_STEPS {
        while high - low > step {
            let middle = low + (high - low) / 2;
            match newest_before(api, address, middle)? {
                Some(at) => high = at.min(high),
                None => low = middle,
            }
        }
        // low 是 0 的时候不用给下限(没有更早的了), 也免得传个负数过去
        let after = (low > 0).then(|| low - 1);
        let times = trade_times(api, address, after, high.saturating_add(1), ACCOUNT_LAST_PAGE)?;
        if let Some(oldest) = times.iter().copied().filter(|at| *at >= low).min() {
            high = high.min(oldest);
        }
        if times.len() < ACCOUNT_LAST_PAGE {
            return Ok(high);
        }
    }
    // 同一毫秒里还有一页以上的成交: 差也差不到一毫秒
    Ok(high)
}

/// 这个地址在 Predict 上的第一笔成交(Unix 毫秒); 一笔成交都没有返回 None。`now`: 现在(Unix 毫秒)。
pub fn first_trade(api: &dyn Api, address: &str, now: i64) -> Result<Option<i64>, ApiError> {
    let Some(high) = newest_before(api, address, now.saturating_add(1))? else {
        return Ok(None);
    };
    // 先假定 2024 年以前没有, 不对就从头找
    let low = if newest_before(api, address, ACCOUNT_FLOOR_MS)?.is_none() { ACCOUNT_FLOOR_MS } else { 0 };
    first_between(api, address, low, high).map(Some)
}

/// 核实以前的版本查到的第一笔成交 `rough`(Unix 毫秒): 那时二分到一小时以内就停了, 真正的第一笔在
/// [rough − 一小时, rough] 里, 一般要一页就定了。
pub fn recheck_first_trade(api: &dyn Api, address: &str, rough: i64) -> Result<i64, ApiError> {
    first_between(api, address, rough.saturating_sub(ACCOUNT_STEP_MS).max(0), rough)
}

/// 某一天零点在 `zone` 里对应的 Unix 毫秒。
fn day_start_ms(zone: &Zone, day: Date) -> i64 {
    zone.day_start_plus(day, 0).unwrap_or(0).div_euclid(1000)
}

/// `[from, to]`(含两端)之间的每一天, 按日期先后。
fn date_span(from: Date, to: Date) -> Vec<Date> {
    let mut out = Vec::new();
    let mut day = from;
    while day <= to {
        out.push(day);
        match shift_date(day, 1) {
            Some(next) => day = next,
            None => break,
        }
    }
    out
}

/// 把排序好的缺口日期合并成连续区间 `[(起, 止), ...]`。
fn contiguous_gaps(missing: &[Date]) -> Vec<(Date, Date)> {
    let mut gaps: Vec<(Date, Date)> = Vec::new();
    for &day in missing {
        match gaps.last_mut() {
            Some((_, end)) if shift_date(*end, 1) == Some(day) => *end = day,
            _ => gaps.push((day, day)),
        }
    }
    gaps
}

/// 查一个地址在 Predict 上 `[from, to]`(按 `zone` 算, 含两端)每一天有没有成交。
///
/// 成交接口按时间从新到旧给: 先一次要 `ACCOUNT_LAST_PAGE` 笔(成交少的地址一次就查完全部日子);
/// 如果一页装不下且全在同一天(高频地址), 改成每天只要一笔, 看到某一天有成交就直接跳到这一天零点以前,
/// 跳过当天剩余成交。`to` 是今天(或更晚)时上界取 `min(now_ms + 1, (to + 1) 零点)`, 避免跨午夜边界越界。
/// 中途出错时把已经核实完的那些天随错误一起交回, 下次不用重复问。
type ActiveDays = Vec<(Date, bool)>;
type ActiveDaysResult = Result<(ActiveDays, bool), (ActiveDays, ApiError)>;

struct ActiveWindow {
    from: Date,
    to: Date,
    today: Date,
    now_ms: i64,
}

#[cfg(test)]
pub fn active_days_between(
    api: &dyn Api,
    address: &str,
    zone: &Zone,
    from: Date,
    to: Date,
    today: Date,
    now_ms: i64,
) -> Result<ActiveDays, (ActiveDays, ApiError)> {
    active_days_between_until(api, address, zone, ActiveWindow { from, to, today, now_ms }, None).map(|(days, _)| days)
}

fn active_days_between_until(
    api: &dyn Api,
    address: &str,
    zone: &Zone,
    window: ActiveWindow,
    deadline: Option<Instant>,
) -> ActiveDaysResult {
    let ActiveWindow { from, to, today, now_ms } = window;
    if from > to {
        return Ok((Vec::new(), false));
    }
    let span = date_span(from, to);
    let start_ms = day_start_ms(zone, from);
    let cap_ms = shift_date(to, 1).map(|next| day_start_ms(zone, next));
    let end_ms = if to >= today {
        let now_end = now_ms.saturating_add(1);
        cap_ms.map_or(now_end, |cap| now_end.min(cap))
    } else {
        cap_ms.unwrap_or_else(|| now_ms.saturating_add(1))
    };
    if end_ms <= start_ms {
        return Ok((span.into_iter().map(|day| (day, false)).collect(), false));
    }
    let mut done: BTreeMap<Date, bool> = BTreeMap::new();
    let mut found: HashSet<Date> = HashSet::new();
    let mut cursor = end_ms;
    let mut upper = to;
    let mut batch = if from == to { 1 } else { ACCOUNT_LAST_PAGE };
    let max_steps = span.len().saturating_add(5);

    let finish_span = |done: &mut BTreeMap<Date, bool>, lo: Date, hi: Date, found: &HashSet<Date>| {
        for day in date_span(lo, hi) {
            done.insert(day, found.contains(&day));
        }
    };

    for step in 0..max_steps {
        if step > 0 && deadline.is_some_and(|limit| Instant::now() >= limit) {
            return Ok((done.into_iter().collect(), true));
        }
        let after = (start_ms > 0).then(|| start_ms - 1);
        let times = match trade_times(api, address, after, cursor, batch) {
            Ok(times) => times,
            Err(err) => return Err((done.into_iter().collect(), err)),
        };
        let mut valid_min: Option<i64> = None;
        let mut valid_max: Option<i64> = None;
        let mut hit_before = false;
        for &at in &times {
            if at < start_ms {
                hit_before = true;
                continue;
            }
            if at >= cursor {
                continue;
            }
            valid_min = Some(valid_min.map_or(at, |cur| cur.min(at)));
            valid_max = Some(valid_max.map_or(at, |cur| cur.max(at)));
            let day = zone.date_of(at.saturating_mul(1000));
            if day >= from && day <= upper {
                found.insert(day);
            }
        }
        if times.len() < batch || hit_before {
            finish_span(&mut done, from, upper, &found);
            return Ok((done.into_iter().collect(), false));
        }
        let (Some(oldest), Some(newest)) = (valid_min, valid_max) else {
            // 整页都在 cursor 以后(接口排序/过滤异常): 不要把这段误记成没成交
            return Err((done.into_iter().collect(), ApiError::network("接口返回的成交时间超出查询区间")));
        };
        let oldest_day = zone.date_of(oldest.saturating_mul(1000)).clamp(from, upper);
        let newest_day = zone.date_of(newest.saturating_mul(1000)).clamp(from, upper);
        if oldest_day == newest_day {
            batch = 1;
        }
        // oldest_day 已经确认有成交, (oldest_day, upper] 之间的成交已经全拿完, 这一段彻底定准
        finish_span(&mut done, oldest_day, upper, &found);
        let next_cursor = day_start_ms(zone, oldest_day);
        if oldest_day <= from || next_cursor <= start_ms {
            finish_span(&mut done, from, oldest_day, &found);
            return Ok((done.into_iter().collect(), false));
        }
        if next_cursor >= cursor {
            return Err((done.into_iter().collect(), ApiError::network("接口返回的成交时间没有往前推进")));
        }
        cursor = next_cursor;
        upper = match shift_date(oldest_day, -1) {
            Some(prev) if prev >= from => prev,
            _ => break,
        };
    }
    Ok((done.into_iter().collect(), false))
}

#[derive(Default)]
struct State {
    /// 正在查第一笔成交的地址(小写)
    flying: HashSet<String>,
    /// 没查成第一笔成交的地址 -> (什么时候可以再查, 原因)
    failed: HashMap<String, (f64, String)>,
    /// 正在查全平台活跃天数的地址(小写)
    activity_flying: HashSet<String>,
    /// 没查成全平台活跃天数的地址 -> (什么时候可以再查, 原因)
    activity_failed: HashMap<String, (f64, String)>,
}

/// 查各个地址的第一笔成交及近期全平台活跃天数, 查到的存进缓存。
pub struct Accounts {
    engine: Arc<Engine>,
    /// `None`: 离线, 只读缓存
    api: Option<SharedApi>,
    state: Mutex<State>,
}

/// 查的过程中出了什么事(包括崩溃)都把"正在查"拿掉, 免得这个地址以后一直显示在查。
struct Flight<'a> {
    state: &'a Mutex<State>,
    key: String,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        locked(self.state).flying.remove(&self.key);
    }
}

struct ActivityFlight<'a> {
    state: &'a Mutex<State>,
    key: String,
}

impl Drop for ActivityFlight<'_> {
    fn drop(&mut self) {
        locked(self.state).activity_flying.remove(&self.key);
    }
}

impl Accounts {
    pub fn new(engine: Arc<Engine>, api: Option<SharedApi>) -> Accounts {
        Accounts { engine, api, state: Mutex::default() }
    }

    /// 一个地址的账号信息, state 是下面几种之一:
    /// - done: 查到了, firstTrade 是第一笔成交的时间(Unix 秒), checked 是什么时候查的; 带着 rough: true 的是以前的版本
    ///   查到的、还没核实(可能晚了不到一小时): 联网时会去核实, 核实不了(离线、正在查、太忙、刚失败过)先答这个
    /// - none: 查过, 一笔成交都没有
    /// - offline: 离线(或者没有 API Key), 缓存里也没有
    /// - pending: 别的请求正在查这个地址, 过一两秒再来问
    /// - busy: 同时在查的地址太多了, 过几秒再来问
    /// - failed: 没查成, error 是原因, retry 秒以后可以再查
    ///
    /// 缓存里没有的(联网时)当场去查: 十几个很小的请求, 一般几秒钟。
    pub fn lookup(&self, address: &str) -> Out<Value> {
        let key = address.to_lowercase();
        let cache = &self.engine.cache;
        let now = self.engine.now();
        let answer = |first: Option<i64>, checked: i64, rough: bool| match first {
            Some(first) if rough => {
                json!({"address": key, "state": "done", "firstTrade": first.div_euclid(1000), "checked": checked, "rough": true})
            }
            Some(first) => json!({"address": key, "state": "done", "firstTrade": first.div_euclid(1000), "checked": checked}),
            None => json!({"address": key, "state": "none", "checked": checked}),
        };
        let cached = cache.get_first_trade(&key)?;
        match cached {
            Some(found) if found.exact => return Ok(answer(found.first, found.checked, false)),
            Some(FirstTrade { first: None, checked, .. }) if self.api.is_none() || (now as i64).saturating_sub(checked) < ACCOUNT_NONE_TTL => {
                return Ok(answer(None, checked, false));
            }
            _ => {}
        }
        // 以前的版本查到的、还没核实的第一笔成交: 这次核实不了的话先答它
        let rough = cached.and_then(|found| found.first.map(|first| (first, found.checked)));
        let or_rough = |other: Value| rough.map_or(other, |(first, checked)| answer(Some(first), checked, true));
        let Some(api) = &self.api else {
            return Ok(or_rough(json!({"address": key, "state": "offline"})));
        };
        let flight = {
            let mut state = locked(&self.state);
            if state.flying.contains(&key) {
                return Ok(or_rough(json!({"address": key, "state": "pending"})));
            }
            if let Some((retry_at, reason)) = state.failed.get(&key).filter(|(retry_at, _)| *retry_at > now) {
                return Ok(or_rough(json!({"address": key, "state": "failed", "error": reason, "retry": (retry_at - now).ceil()})));
            }
            if state.flying.len() >= ACCOUNT_LOOKUPS {
                return Ok(or_rough(json!({"address": key, "state": "busy"})));
            }
            state.flying.insert(key.clone());
            Flight { state: &self.state, key: key.clone() }
        };
        let found = match rough {
            Some((first, _)) => recheck_first_trade(api.as_ref(), &key, first).map(Some),
            None => first_trade(api.as_ref(), &key, (now * 1000.0) as i64),
        };
        drop(flight);
        match found {
            Ok(first) => {
                locked(&self.state).failed.remove(&key);
                cache.save_first_trade(&key, first, now)?;
                Ok(answer(first, now as i64, false))
            }
            Err(err) => {
                // 等一分钟从查完(失败)的时候算起: 查了好一会儿才失败的, 也要再等满一分钟
                let reason = format!("接口错误: {err}");
                let failed_at = self.engine.now();
                let mut state = locked(&self.state);
                if state.failed.len() >= 500 {
                    state.failed.retain(|_, (until, _)| *until > failed_at);
                }
                state.failed.insert(key.clone(), (failed_at + ACCOUNT_RETRY, reason.clone()));
                Ok(or_rough(json!({"address": key, "state": "failed", "error": reason, "retry": ACCOUNT_RETRY})))
            }
        }
    }

    /// 一个地址在 Predict 上(全部市场)最近 `days` 天里哪些天有成交。
    ///
    /// 过去的日子只有在那一天的零点结束以后才永久相信 `active = false`; 当天白天记录的无成交跨过午夜后会自动复核;
    /// 今天有成交的当天也不再问, 今天没成交的过 [`ACCOUNT_TODAY_TTL`] 秒再问。
    /// 已经知道准确第一笔成交日期的, 更早的日子不用问接口; 已经确认全平台从未成交且在 TTL 内的地址直接短路。
    /// 返回 `{"state", "days", "since", "until", "covered", "dates", "checked", "firstDate", "error"?, "retry"?}`。
    pub fn activity(&self, address: &str, days: usize) -> Out<Value> {
        let days = days.max(1);
        let key = address.to_lowercase();
        let cache = &self.engine.cache;
        let zone = &self.engine.zone;
        let tz = zone.label.as_str();
        let now = self.engine.now();
        let today = self.engine.today();
        let since = shift_date(today, -(days as i64 - 1)).unwrap_or(today);

        let first_cached = cache.get_first_trade(&key)?;
        if let Some(FirstTrade { first: None, checked, .. }) = first_cached {
            let fresh = (now as i64).saturating_sub(checked) < ACCOUNT_NONE_TTL;
            if fresh {
                return Ok(json!({
                    "state": "done",
                    "days": days,
                    "since": since.to_string(),
                    "windowSince": since.to_string(),
                    "until": today.to_string(),
                    "allTime": false,
                    "covered": date_span(since, today).len(),
                    "dates": [],
                    "checked": checked,
                    "firstDate": Value::Null,
                }));
            }
        }

        // 已经查准了第一笔成交日期且落在窗口内时, 有效区间从首次成交那天起算(不把建号前算进分母或离线覆盖天数);
        // 还没核实的旧结果(rough)可能晚了不到一小时(最多跨午夜), 留一天余量
        let first_exact_day = first_cached
            .as_ref()
            .filter(|found| found.exact)
            .and_then(|found| found.first)
            .map(|ms| zone.date_of(ms.saturating_mul(1000)));
        let all_time = first_exact_day.is_some_and(|first_day| first_day >= since && first_day <= today);
        let effective_since = match first_exact_day {
            Some(first_day) if first_day > since && first_day <= today => first_day,
            _ => since,
        };
        let rough_floor = first_cached
            .as_ref()
            .filter(|found| !found.exact)
            .and_then(|found| found.first)
            .and_then(|ms| shift_date(zone.date_of(ms.saturating_mul(1000)), -1));

        let cached = cache.get_account_activity(&key, tz, effective_since, today)?;
        let mut known: BTreeMap<Date, (bool, i64)> = BTreeMap::new();
        let mut missing: Vec<Date> = Vec::new();
        for day in date_span(effective_since, today) {
            if let Some(&(active, checked)) = cached.get(&day) {
                let fresh = if day < today {
                    if active {
                        true
                    } else {
                        let day_end_s = shift_date(day, 1)
                            .map(|next| day_start_ms(zone, next).div_euclid(1000))
                            .unwrap_or(i64::MAX);
                        checked >= day_end_s.saturating_add(60)
                    }
                } else {
                    active || (now as i64).saturating_sub(checked) < ACCOUNT_TODAY_TTL
                };
                if fresh {
                    known.insert(day, (active, checked));
                    continue;
                }
            }
            if rough_floor.is_some_and(|floor| day < floor) {
                continue;
            }
            missing.push(day);
        }

        let build = |state: &str, known: &BTreeMap<Date, (bool, i64)>, error: Option<String>, retry: Option<f64>| {
            let mut merged = known.clone();
            // 离线、失败、排队时, 今天过期的缓存也照样算进已有覆盖里(但 state 仍如实标明不是最新)
            if state != "done" {
                for (&day, &val) in &cached {
                    merged.entry(day).or_insert(val);
                }
            } else if let Some(floor) = rough_floor {
                let checked = first_cached.as_ref().map(|found| found.checked).unwrap_or(now as i64);
                for day in date_span(effective_since, today) {
                    if day < floor {
                        merged.entry(day).or_insert((false, checked));
                    }
                }
            }
            let dates: Vec<String> = merged.iter().filter(|(_, (active, _))| *active).map(|(day, _)| day.to_string()).collect();
            let checked = merged.values().map(|(_, at)| *at).max();
            let mut out = json!({
                "state": state,
                "days": days,
                "since": effective_since.to_string(),
                "windowSince": since.to_string(),
                "until": today.to_string(),
                "allTime": all_time,
                "covered": merged.len(),
                "dates": dates,
                "checked": checked,
                "firstDate": first_exact_day.map(|day| day.to_string()),
            });
            if let Some(error) = error {
                out["error"] = Value::String(error);
            }
            if let Some(retry) = retry {
                out["retry"] = json!(retry);
            }
            out
        };

        if missing.is_empty() {
            return Ok(build("done", &known, None, None));
        }
        let Some(api) = &self.api else {
            return Ok(build("offline", &known, None, None));
        };
        let flight = {
            let mut state = locked(&self.state);
            if state.activity_flying.contains(&key) {
                return Ok(build("pending", &known, None, None));
            }
            if let Some((retry_at, reason)) = state.activity_failed.get(&key).filter(|(retry_at, _)| *retry_at > now) {
                return Ok(build("failed", &known, Some(reason.clone()), Some((retry_at - now).ceil())));
            }
            if state.activity_flying.len() >= ACCOUNT_LOOKUPS {
                return Ok(build("busy", &known, None, None));
            }
            state.activity_flying.insert(key.clone());
            ActivityFlight { state: &self.state, key: key.clone() }
        };

        let began = Instant::now();
        let deadline = began + std::time::Duration::from_secs_f64(ACTIVITY_FETCH_BUDGET);
        let gaps = contiguous_gaps(&missing);
        let mut trouble: Option<ApiError> = None;
        let mut timed_out = false;
        let gap_count = gaps.len();
        for (idx, (gap_from, gap_to)) in gaps.into_iter().rev().enumerate() {
            if idx > 0 && Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            let now_now = self.engine.now();
            let window = ActiveWindow { from: gap_from, to: gap_to, today, now_ms: (now_now * 1000.0) as i64 };
            match active_days_between_until(api.as_ref(), &key, zone, window, Some(deadline)) {
                Ok((entries, hit_budget)) => {
                    if !entries.is_empty() {
                        cache.save_account_activity(&key, tz, &entries, now_now)?;
                        for (day, active) in entries {
                            known.insert(day, (active, now_now as i64));
                        }
                    }
                    if hit_budget || (idx + 1 < gap_count && Instant::now() >= deadline) {
                        timed_out = true;
                        break;
                    }
                }
                Err((partial, err)) => {
                    if !partial.is_empty() {
                        let _ = cache.save_account_activity(&key, tz, &partial, now_now);
                        for (day, active) in partial {
                            known.insert(day, (active, now_now as i64));
                        }
                    }
                    trouble = Some(err);
                    break;
                }
            }
        }
        drop(flight);
        match trouble {
            None if timed_out => {
                locked(&self.state).activity_failed.remove(&key);
                Ok(build("pending", &known, None, None))
            }
            None => {
                locked(&self.state).activity_failed.remove(&key);
                Ok(build("done", &known, None, None))
            }
            Some(err) => {
                let reason = format!("接口错误: {err}");
                let failed_at = self.engine.now();
                let mut state = locked(&self.state);
                if state.activity_failed.len() >= 500 {
                    state.activity_failed.retain(|_, (until, _)| *until > failed_at);
                }
                state.activity_failed.insert(key.clone(), (failed_at + ACCOUNT_RETRY, reason.clone()));
                Ok(build("failed", &known, Some(reason), Some(ACCOUNT_RETRY)))
            }
        }
    }
}
