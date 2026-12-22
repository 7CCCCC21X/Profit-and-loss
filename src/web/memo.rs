//! 钱包研究这类重计算接口的结果缓存。
//!
//! 同样的参数、数据没变(没有新结算的轮次、没有新的异常报警、没改过观察列表 / 备注名 / 研究设置)、10 分钟以内再问,
//! 直接给上次算好的结果; 同样的请求同时来了几个, 只算一次, 后来的等前面的算完拿同一份。
//! 出错的结果不记。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::{locked, Out};

/// 记下的结果最多用多久(秒): 数据没变也到点重算(结果里有和当前时间有关的部分, 比如"还在观察中")。
pub const MEMO_TTL: f64 = 600.0;
/// 最多记住几种参数的结果(每份几十到几百 KB)。
const MEMO_SLOTS: usize = 48;

/// 结果依赖的数据版本: 任何一项变了就重算。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoVersion {
    /// 轮次表(新结算、补拉、重拉)
    pub rounds: u64,
    /// 异常报警表
    pub alerts: u64,
    /// 页面上的修改(观察列表、备注名、研究设置、复核、链上资金查询等)
    pub edits: u64,
    /// API 用户标记
    pub flags: u64,
}

struct Entry {
    version: MemoVersion,
    at: f64,
    value: Value,
}

type Slot = Arc<Mutex<Option<Entry>>>;

#[derive(Default)]
pub struct Memo {
    /// 参数 -> (最近用到的序号, 这份结果)
    slots: Mutex<HashMap<String, (u64, Slot)>>,
    tick: AtomicU64,
    hits: AtomicU64,
    runs: AtomicU64,
}

impl Memo {
    fn slot(&self, key: &str) -> Slot {
        let tick = self.tick.fetch_add(1, Ordering::Relaxed);
        let mut slots = locked(&self.slots);
        if let Some((used, slot)) = slots.get_mut(key) {
            *used = tick;
            return Arc::clone(slot);
        }
        if slots.len() >= MEMO_SLOTS {
            // 去掉最久没用的(正在算的那份拿在调用方手里, 算完照样交回去, 只是不再记着)
            if let Some(oldest) = slots.iter().min_by_key(|(_, (used, _))| *used).map(|(key, _)| key.clone()) {
                slots.remove(&oldest);
            }
        }
        let slot: Slot = Arc::default();
        slots.insert(key.to_string(), (tick, Arc::clone(&slot)));
        slot
    }

    fn fresh(entry: &Entry, version: MemoVersion, now: f64) -> bool {
        entry.version == version && now - entry.at < MEMO_TTL && now >= entry.at
    }

    /// 不等: 记着的结果还能用就交回去; 没有、过期了、或者正有人在算, 回答 None。
    pub fn peek(&self, key: &str, version: MemoVersion, now: f64) -> Option<Value> {
        let slot = self.slot(key);
        let guard = slot.try_lock().ok()?;
        let entry = guard.as_ref().filter(|entry| Memo::fresh(entry, version, now))?;
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(entry.value.clone())
    }

    /// 记着的能用就用; 不能用就算一次记下来。同样的参数同时来的, 后来的等前面的算完。
    pub fn get_or_compute(&self, key: &str, version: MemoVersion, now: f64, compute: impl FnOnce() -> Out<Value>) -> Out<Value> {
        let slot = self.slot(key);
        let mut guard = locked(&slot);
        if let Some(entry) = guard.as_ref().filter(|entry| Memo::fresh(entry, version, now)) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Ok(entry.value.clone());
        }
        let value = compute()?;
        self.runs.fetch_add(1, Ordering::Relaxed);
        *guard = Some(Entry { version, at: now, value: value.clone() });
        Ok(value)
    }

    /// (直接用上记着的次数, 真算的次数)
    #[cfg(test)]
    pub fn counts(&self) -> (u64, u64) {
        (self.hits.load(Ordering::Relaxed), self.runs.load(Ordering::Relaxed))
    }
}
