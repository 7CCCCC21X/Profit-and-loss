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

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::api::ApiError;
use crate::cache::FirstTrade;
use crate::client::{Api, Query};
use crate::rounds::event_seconds;

use super::engine::Engine;
use super::{locked, Out, SharedApi, ACCOUNT_FLOOR_MS, ACCOUNT_LAST_PAGE, ACCOUNT_LOOKUPS, ACCOUNT_NONE_TTL, ACCOUNT_RETRY, ACCOUNT_STEPS, ACCOUNT_STEP_MS};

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
            let seconds = event_seconds(&event["executedAt"]).map_err(|err| ApiError::network(format!("成交时间读不出来: {err}")))?;
            Ok((seconds * 1000.0).round() as i64)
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

#[derive(Default)]
struct State {
    /// 正在查的地址(小写)
    flying: HashSet<String>,
    /// 没查成的地址 -> (什么时候可以再查, 原因)
    failed: HashMap<String, (f64, String)>,
}

/// 查各个地址的第一笔成交, 查到的存进缓存。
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
                locked(&self.state).failed.insert(key.clone(), (self.engine.now() + ACCOUNT_RETRY, reason.clone()));
                Ok(or_rough(json!({"address": key, "state": "failed", "error": reason, "retry": ACCOUNT_RETRY})))
            }
        }
    }
}
