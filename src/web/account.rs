//! 账号: 一个地址在 Predict 上的第一笔成交是什么时候。
//!
//! 接口不给账号的注册日期(账户接口只有地址、昵称、头像和积分), 就拿第一笔成交当"注册了多久"的近似。
//! 成交接口按时间从新到旧给, 可以只要"某个时刻以前最新的那一笔"。所以二分着找: 某个时刻以前一笔都没有,
//! 第一笔就在它之后; 有的话, 第一笔不晚于查到的那一笔。每次只要一笔(几百字节), 问十几次就能定到一小时以内,
//! 最后把那一小时里的成交要来, 不多的话最旧的那一笔就是第一笔, 时间是准的。
//!
//! 查到的第一笔成交不会再变, 永久存在缓存里; 一笔成交都没有的过一天可以再查。离线时只读缓存。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::api::ApiError;
use crate::client::{Api, Query};
use crate::rounds::event_seconds;

use super::engine::Engine;
use super::{locked, Out, SharedApi, ACCOUNT_FLOOR_MS, ACCOUNT_LAST_PAGE, ACCOUNT_LOOKUPS, ACCOUNT_NONE_TTL, ACCOUNT_RETRY, ACCOUNT_STEP_MS};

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

/// 这个地址在 Predict 上的第一笔成交(Unix 毫秒); 一笔成交都没有返回 None。`now`: 现在(Unix 毫秒)。
pub fn first_trade(api: &dyn Api, address: &str, now: i64) -> Result<Option<i64>, ApiError> {
    let newest = |before: i64| -> Result<Option<i64>, ApiError> { Ok(trade_times(api, address, None, before, 1)?.first().copied()) };
    let Some(mut high) = newest(now.saturating_add(1))? else {
        return Ok(None);
    };
    // 第一笔成交在 [low, high] 里: low 以前一笔都没有, high 是一笔成交。先假定 2024 年以前没有, 不对就从头找
    let mut low = if newest(ACCOUNT_FLOOR_MS)?.is_none() { ACCOUNT_FLOOR_MS } else { 0 };
    while high - low > ACCOUNT_STEP_MS {
        let middle = low + (high - low) / 2;
        match newest(middle)? {
            Some(at) => high = at.min(high),
            None => low = middle,
        }
    }
    // 剩下的一段不长: 把里面的成交要来。一次要全了(不到一页)的话最旧的那一笔就是第一笔; 没要全的, 至少更接近了
    let times = trade_times(api, address, Some(low - 1), high.saturating_add(1), ACCOUNT_LAST_PAGE)?;
    Ok(Some(times.iter().copied().filter(|at| *at >= low).min().map_or(high, |oldest| oldest.min(high))))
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
    /// - done: 查到了, firstTrade 是第一笔成交的时间(Unix 秒), checked 是什么时候查的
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
        let answer = |first: Option<i64>, checked: i64| match first {
            Some(first) => json!({"address": key, "state": "done", "firstTrade": first.div_euclid(1000), "checked": checked}),
            None => json!({"address": key, "state": "none", "checked": checked}),
        };
        match cache.get_first_trade(&key)? {
            Some((Some(first), checked)) => return Ok(answer(Some(first), checked)),
            Some((None, checked)) if self.api.is_none() || (now as i64).saturating_sub(checked) < ACCOUNT_NONE_TTL => {
                return Ok(answer(None, checked));
            }
            _ => {}
        }
        let Some(api) = &self.api else {
            return Ok(json!({"address": key, "state": "offline"}));
        };
        let flight = {
            let mut state = locked(&self.state);
            if state.flying.contains(&key) {
                return Ok(json!({"address": key, "state": "pending"}));
            }
            if let Some((retry_at, reason)) = state.failed.get(&key).filter(|(retry_at, _)| *retry_at > now) {
                return Ok(json!({"address": key, "state": "failed", "error": reason, "retry": (retry_at - now).ceil()}));
            }
            if state.flying.len() >= ACCOUNT_LOOKUPS {
                return Ok(json!({"address": key, "state": "busy"}));
            }
            state.flying.insert(key.clone());
            Flight { state: &self.state, key: key.clone() }
        };
        let found = first_trade(api.as_ref(), &key, (now * 1000.0) as i64);
        drop(flight);
        match found {
            Ok(first) => {
                locked(&self.state).failed.remove(&key);
                cache.save_first_trade(&key, first, now)?;
                Ok(answer(first, now as i64))
            }
            Err(err) => {
                let reason = format!("接口错误: {err}");
                locked(&self.state).failed.insert(key.clone(), (now + ACCOUNT_RETRY, reason.clone()));
                Ok(json!({"address": key, "state": "failed", "error": reason, "retry": ACCOUNT_RETRY}))
            }
        }
    }
}
