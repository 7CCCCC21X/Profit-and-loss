//! 订单簿: 页面在看的时候, 每秒拉一次这一轮(或下一轮)市场的盘口。
//!
//! 接口里的盘口按第一个方向(Up)报价: bids 是想买 Up 的挂单, asks 是想卖 Up 的挂单。另一个方向不用
//! 另外拉 —— 想卖 Up 的挂单同时也就是想买 Down 的(价格是 1 - p), 由页面去换算。
//! 盘口只有每个价位的总量, 看不到是谁挂的。

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::api::ApiError;
use crate::client::Query;
use crate::ledger::Market;
use crate::py::{self, round_places};

use super::engine::Engine;
use super::live::outcome_names;
use super::{guarded, locked, SharedApi, Signal, BOOK_LEVELS, BOOK_LINGER, BOOK_POLL};

/// 接口给的一边盘口 -> [[价格, 份数], ...], 最优的一档在前; 看不懂的档位丢掉。
pub fn book_levels(raw: &Value, best_high: bool) -> Vec<[f64; 2]> {
    let mut levels: Vec<[f64; 2]> = Vec::new();
    for item in raw.as_array().map(Vec::as_slice).unwrap_or_default() {
        let Some(item) = item.as_array() else {
            continue;
        };
        let (Some(quoted), Some(size)) = (item.first().and_then(py::float_of), item.get(1).and_then(py::float_of)) else {
            continue;
        };
        let size = round_places(size, 2);
        if 0.0 < quoted && quoted < 1.0 && 0.0 < size && size < 1e15 {
            levels.push([round_places(quoted, 4), size]);
        }
    }
    // 价格一样的档位保持接口给的先后
    levels.sort_by(|left, right| if best_high { right[0].total_cmp(&left[0]) } else { left[0].total_cmp(&right[0]) });
    levels.truncate(BOOK_LEVELS);
    levels
}

#[derive(Default)]
struct Books {
    /// 0 = 这一轮, 1 = 下一轮 -> 页面要看到什么时候
    wanted: HashMap<i64, f64>,
    /// 开始时间 -> (查的时间, 市场)
    markets: HashMap<i64, (f64, Option<Market>)>,
    /// 开始时间 -> 最近一次的盘口
    books: HashMap<i64, Value>,
    /// 开始时间 -> 这一轮的盘口为什么没拉到
    errors: HashMap<i64, String>,
    /// 最近一次轮询整个没跑完的原因(代码里意料之外的毛病)
    trouble: Option<String>,
}

pub struct BookTracker {
    engine: Arc<Engine>,
    api: SharedApi,
    pub pause: f64,
    pub linger: f64,
    state: Mutex<Books>,
    updated: Condvar,
    signal: Signal,
}

impl BookTracker {
    pub fn new(engine: Arc<Engine>, api: SharedApi) -> BookTracker {
        BookTracker {
            engine,
            api,
            pause: BOOK_POLL,
            linger: BOOK_LINGER,
            state: Mutex::default(),
            updated: Condvar::new(),
            signal: Signal::new(),
        }
    }

    /// 页面来问盘口了: 接下来一段时间保持轮询; 之前没在拉的话马上拉一次。
    pub fn touch(&self, ahead: i64) {
        let now = self.engine.now();
        let fresh = {
            let mut state = locked(&self.state);
            let fresh = state.wanted.get(&ahead).copied().unwrap_or(0.0) <= now;
            state.wanted.insert(ahead, now + self.linger);
            fresh
        };
        if fresh {
            self.signal.wake();
        }
    }

    /// 这一轮的市场(只要 id 和方向名); 还没建出来返回 None, 过几秒再查。
    fn market(&self, start: i64) -> Result<Option<Market>, ApiError> {
        let now = self.engine.now();
        if let Some((asked, market)) = locked(&self.state).markets.get(&start) {
            if market.is_some() || now - asked < 5.0 {
                return Ok(market.clone());
            }
        }
        let category = match self.api.get(&format!("/categories/{}", crate::clock::round_slug(&self.engine.series, start)), &Query::new()) {
            Ok(mut payload) => payload["data"].take(),
            Err(err) if err.status == 404 => Value::Null,
            Err(err) => return Err(err),
        };
        let market = category["markets"].get(0).filter(|market| !market["id"].is_null()).map(Market::slim);
        locked(&self.state).markets.insert(start, (now, market.clone()));
        Ok(market)
    }

    /// 拉一轮的盘口; 没拉到(市场还没建出来、接口报错)时返回原因。
    fn fetch(&self, start: i64) -> Result<Value, String> {
        let Some(market) = self.market(start).map_err(|err| err.to_string())? else {
            return Err("这一轮的市场还没有建出来".into());
        };
        let mut payload = self
            .api
            .get(&format!("/markets/{}/orderbook", py::text_of(&market.id)), &Query::new())
            .map_err(|err| err.to_string())?;
        let data = payload["data"].take();
        let updated = py::float_of(&data["updateTimestampMs"]).map(|stamp| stamp / 1000.0);
        Ok(json!({
            "bids": book_levels(&data["bids"], true),
            "asks": book_levels(&data["asks"], false),
            "updatedAt": updated,
            "fetchedAt": self.engine.now(),
        }))
    }

    pub fn poll(&self) {
        let engine = &self.engine;
        let now = engine.now();
        let current = engine.round_start(now);
        let mut wanted: Vec<i64> = locked(&self.state).wanted.iter().filter(|(_, until)| **until > now).map(|(ahead, _)| *ahead).collect();
        wanted.sort_unstable();
        for ahead in wanted {
            let start = current + ahead * engine.interval;
            match self.fetch(start) {
                Ok(book) => {
                    let mut state = locked(&self.state);
                    state.books.insert(start, book);
                    state.errors.remove(&start);
                    self.updated.notify_all();
                }
                Err(reason) => {
                    locked(&self.state).errors.insert(start, reason);
                    self.updated.notify_all();
                }
            }
        }
        let mut state = locked(&self.state); // 过去的轮次不用留着
        state.markets.retain(|start, _| *start >= current);
        state.books.retain(|start, _| *start >= current);
        state.errors.retain(|start, _| *start >= current);
    }

    /// 后台线程的主循环。
    pub fn run(&self) {
        while !self.signal.stopped() {
            let began = Instant::now();
            self.signal.clear();
            let now = self.engine.now();
            let has_wanted = locked(&self.state).wanted.values().any(|until| *until > now);
            if has_wanted {
                let trouble = guarded(|| self.poll()).err().map(|detail| format!("订单簿出错: {detail}"));
                let mut state = locked(&self.state);
                state.trouble = trouble;
                self.updated.notify_all();
                drop(state);
                if self.signal.wait((self.pause - began.elapsed().as_secs_f64()).max(0.2)) {
                    break;
                }
            } else if self.signal.wait(3600.0) {
                break;
            }
        }
    }

    pub fn stop(&self) {
        self.signal.stop();
        let _state = locked(&self.state);
        self.updated.notify_all();
    }

    /// 这一轮(ahead = 0)或下一轮(1)的盘口。还没拉到第一份时最多等 wait 秒, 免得页面先看到一片空白。
    pub fn view(&self, ahead: i64, wait: f64) -> Value {
        let engine = &self.engine;
        let deadline = Instant::now() + Duration::from_secs_f64(wait.clamp(0.0, 60.0));
        let mut state = locked(&self.state);
        loop {
            let now = engine.now();
            let start = engine.round_start(now) + ahead * engine.interval;
            let error = state.errors.get(&start).filter(|reason| !reason.is_empty()).or(state.trouble.as_ref()).cloned();
            let book = state.books.get(&start).cloned();
            let market = state.markets.get(&start).and_then(|(_, market)| market.clone());
            let left = deadline.saturating_duration_since(Instant::now());
            if book.is_some() || error.is_some() || left.is_zero() || self.signal.stopped() {
                return json!({
                    "enabled": true,
                    "now": now,
                    "ahead": ahead,
                    "start": start,
                    "end": start + engine.interval,
                    "marketId": market.as_ref().map(|market| market.id.clone()),
                    "title": market.as_ref().map(|market| market.title.as_str()).unwrap_or(""),
                    "outcomes": outcome_names(market.as_ref()),
                    "book": book,
                    "error": error,
                });
            }
            let (guard, _) = self.updated.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }
}
