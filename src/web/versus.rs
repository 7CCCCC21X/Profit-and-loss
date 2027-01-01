//! 对手方: 一个地址的每一笔成交是和谁做的。
//!
//! 排行榜的缓存里只有每个地址自己的账, 没有"和谁成交"。所以这里按需去拉: 只拉这个地址参与过的
//! 轮次里它自己的成交, 算好以后存进缓存, 以后直接读。页面一次次来问, 每次最多同时拉 batch 轮、
//! 最多等 wait 秒; 页面不问了, 也就不再拉了。

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{json, Value};

use crate::api::ApiError;
use crate::error::{Error, Res};
use crate::rounds::{f, fetch_pairs, l, p, record_buy, record_volume, same_trades, Stats};

use super::engine::Engine;
use super::{
    guarded, level_fields, locked, meeting_fields, round_peer_fields, versus_fields, Log, Out, SharedApi, LEVEL_EV_FIELDS, PAIR_SUMS, VERSUS_BATCH,
    VERSUS_RETRY, VERSUS_WAIT,
};

/// 问对手方时另外要什么: 按价位的账(地址页"按价位的盈亏"、一轮的价位明细), 只算哪一段时间。
#[derive(Clone, Copy, Debug, Default)]
pub struct Want {
    /// 只算这一天里、这一段时间开始的轮次(近 24 小时用): `[从, 到)`。别的轮次不算也不拉
    pub window: Option<(i64, i64)>,
    /// 要按价位的账: 只拉过对手方、还没有这份账的轮次(以前的版本拉的)也重新拉一次
    pub levels: bool,
    /// 只要按价位的账, 不要每个对手的明细
    pub levels_only: bool,
    /// 只看缓存里已经有的, 不去拉(地址页先看看现成的有多少, 要拉由人来点)
    pub peek: bool,
}

type Slot = (String, i64);

/// "预期对实际"里一轮的一边: 份数、花了多少、结算时值多少(都按整份、USDT 算, 不是百万分之一)。
#[derive(Clone, Copy, Debug, Default)]
struct EvLeg {
    shares: f64,
    usd: f64,
    worth: f64,
}

impl EvLeg {
    fn add(&mut self, other: EvLeg) {
        self.shares += other.shares;
        self.usd += other.usd;
        self.worth += other.worth;
    }

    /// 均价(一份花了多少); 没有份数的是 0
    fn price(&self) -> f64 {
        if self.shares > EV_EPS {
            self.usd / self.shares
        } else {
            0.0
        }
    }
}

/// 份数小于这个当作没有
const EV_EPS: f64 = 1e-6;

/// 一轮里买入的钱有这么多(分子 / 分母)是开盘前花的, 这一轮才按五五开算预期
const PRE_OPEN_BUYS: (i64, i64) = (95, 100);

/// 这一轮是不是几乎都在开盘前买的(record: 这个地址这一轮的记录)。开盘前谁也不知道往哪边走, 一份值 0.5;
/// 开盘以后价格里已经带着当时的胜率了(0.9 买的本来就该赢九成), 还按五五开算, 高价买的永远"比预期好"、低价买的永远"比预期差"。
fn bought_before_open(record: &[i64]) -> bool {
    let bought = record_buy(record);
    bought > 0 && record.len() > f::BUY_PRE && record[f::BUY_PRE].saturating_mul(PRE_OPEN_BUYS.1) >= bought.saturating_mul(PRE_OPEN_BUYS.0)
}

/// 几轮加起来的"预期对实际"。一轮算一次, 按这一轮是什么时候买的分两种算法:
/// - 几乎都在开盘前买的(和 huice 的"预挂按价格档位"一样算): 当一次抛硬币, 在 p 买的一份值 0.5 − p; 两边都买的配成对, 不管结果每对都拿 1
///   (盈亏是对数 × (1 − 两边的均价)), 没有风险; 多出来的那一边是押方向。所以这一轮的方差是 (Up 份数 − Down 份数)² ÷ 4。
/// - 开盘后买的: 价格就是当时的胜率, 平均下来不赚不亏, 预期是 0(没扣手续费)。方差是 q(1 − q) × (Up 份数 − Down 份数)²,
///   q 是成交价里隐含的 Up 的胜率(两边按份数平均); 配成对的赚赔是价格来回走出来的, 不是白拿的, 它的平方也算进方差。
#[derive(Clone, Copy, Debug, Default)]
struct EvSums {
    rounds: i64,
    shares: f64,
    usd: f64,
    worth: f64,
    /// Σ 每一轮 (Up 份数 − Down 份数)²
    sq: f64,
    /// 两边都成交的轮数, 和配成对那部分的盈亏
    both: i64,
    hedged: f64,
    /// 只成交一边(两边都成交但不一样多的, 算多出来的那部分)、而且分出了输赢的轮数, 其中多的那边赢了的轮数, 那部分的盈亏
    one: i64,
    won: i64,
    excess: f64,
    /// 预期的盈亏、实际盈亏的方差, 和其中按五五开算的轮数
    ev: f64,
    var: f64,
    pre: i64,
}

impl EvSums {
    /// 加上一轮: legs 是这一轮(在这个价位, 或者各价位合计)Up、Down 两边各买了多少; before_open: 这一轮几乎都在开盘前买的。
    fn window(&mut self, legs: [EvLeg; 2], before_open: bool) {
        let [up, down] = legs;
        if up.shares + down.shares <= EV_EPS {
            return;
        }
        self.rounds += 1;
        self.shares += up.shares + down.shares;
        self.usd += up.usd + down.usd;
        self.worth += up.worth + down.worth;
        self.sq += (up.shares - down.shares).powi(2);
        let mut hedged = 0.0;
        if up.shares > EV_EPS && down.shares > EV_EPS {
            hedged = up.shares.min(down.shares) * (1.0 - up.price() - down.price());
            self.both += 1;
            self.hedged += hedged;
        }
        let gap = (up.shares - down.shares).powi(2);
        if before_open {
            self.pre += 1;
            self.ev += (up.shares + down.shares) / 2.0 - up.usd - down.usd;
            self.var += gap / 4.0;
        } else {
            let chance = ((up.usd + down.shares - down.usd) / (up.shares + down.shares)).clamp(0.0, 1.0);
            self.var += chance * (1.0 - chance) * gap + hedged * hedged;
        }
        if (up.shares - down.shares).abs() > EV_EPS {
            // 多的那一边押对了没有: 押对的一份值 1, 押错的 0; 平局(一份值 0.5)分不出输赢, 不算
            let heavy = if up.shares > down.shares { up } else { down };
            let payout = heavy.worth / heavy.shares;
            if !(0.001..0.999).contains(&payout) {
                self.one += 1;
                if payout >= 0.999 {
                    self.won += 1;
                }
                self.excess += (up.worth + down.worth - up.usd - down.usd) - hedged;
            }
        }
    }

    /// 写进回答的一行(各列见 LEVEL_EV_FIELDS): 金额、份数换回百万分之一
    fn row(&self, price: i64, side: i64) -> Value {
        let micro = |value: f64| (value * 1e6).round() as i64;
        json!([
            price,
            side,
            self.rounds,
            micro(self.shares),
            micro(self.usd),
            micro(self.worth),
            (self.sq * 100.0).round() / 100.0,
            self.both,
            micro(self.hedged),
            self.one,
            self.won,
            micro(self.excess),
            micro(self.ev),
            (self.var * 1e4).round() / 1e4,
            self.pre
        ])
    }
}

/// 一个地址这几轮按价位的账里只算买入的"预期对实际": 不分方向(每个价位一行: 同一轮在这个价位 Up、Down 都买了的配成对)、
/// 分 Up / Down(每个价位每个方向一行, 一边一边单算)和各价位合计(一轮里所有价位的 Up、Down 加起来配对)。
/// before_open: 哪些轮次几乎都在开盘前买的(按五五开算预期, 其余的按成交价算, 见 [`EvSums`])。
/// maker_only: 只算它挂着的单被人吃到的那部分(同一个价位上挂单、吃单一份的价钱一样, 结算时一份值的也一样, 按份数分开)。
pub(crate) fn level_ev(levels: &IndexMap<i64, Vec<Vec<i64>>>, before_open: &HashSet<i64>, maker_only: bool) -> Value {
    let mut merged: BTreeMap<Reverse<i64>, EvSums> = BTreeMap::new();
    let mut split: BTreeMap<(Reverse<i64>, i64), EvSums> = BTreeMap::new();
    let mut total = EvSums::default();
    for (start, rows) in levels {
        let before_open = before_open.contains(start);
        let mut by_price: BTreeMap<i64, [EvLeg; 2]> = BTreeMap::new();
        for row in rows {
            if row.len() <= l::TAKER || row[l::BUY] != 1 || !(0..=1).contains(&row[l::SIDE]) || row[l::SHARES] <= 0 {
                continue;
            }
            let kept = if maker_only { (row[l::SHARES] - row[l::TAKER]).max(0) } else { row[l::SHARES] };
            if kept <= 0 {
                continue;
            }
            let scale = kept as f64 / row[l::SHARES] as f64;
            let leg = EvLeg { shares: kept as f64 / 1e6, usd: row[l::USD] as f64 * scale / 1e6, worth: row[l::WORTH] as f64 * scale / 1e6 };
            by_price.entry(row[l::PRICE]).or_default()[row[l::SIDE] as usize].add(leg);
        }
        let mut round = [EvLeg::default(); 2];
        for (price, legs) in &by_price {
            merged.entry(Reverse(*price)).or_default().window(*legs, before_open);
            for side in 0..2 {
                if legs[side].shares > EV_EPS {
                    let mut single = [EvLeg::default(); 2];
                    single[side] = legs[side];
                    split.entry((Reverse(*price), side as i64)).or_default().window(single, before_open);
                }
                round[side].add(legs[side]);
            }
        }
        total.window(round, before_open);
    }
    json!({
        "merged": merged.iter().map(|(Reverse(price), sums)| sums.row(*price, -1)).collect::<Vec<_>>(),
        "split": split.iter().map(|((Reverse(price), side), sums)| sums.row(*price, *side)).collect::<Vec<_>>(),
        "total": total.row(-1, -1),
    })
}

/// 对手 × 钟点的热力图: 一天里成交额最大的这么多个对手(不算它自己), 每个钟点各算一份
pub const HOURLY_PEERS: usize = 30;
/// 一个对手一个钟点的那一份: 成交额、它的输赢、相遇轮数
type HourCell = [i64; 3];

/// 一个对手在一天里和这个地址的往来合起来(见 [`versus_fields`](super::versus_fields))。
struct PeerDay {
    /// 地址的写法(第一次遇到时的)
    spelling: String,
    /// 遇到的轮数
    rounds: i64,
    /// PAIR_FIELDS 里可以相加的几项
    sums: [i64; PAIR_SUMS],
    /// 最近一笔、最早一笔成交的时间(Unix 秒)
    last: i64,
    first: i64,
    /// 它对这个对手赢了几轮、输了几轮(按结算价, 一轮里输赢是 0 的不算)
    won: i64,
    lost: i64,
}
/// 按价位的账合起来时的一格: (价位, 方向, 买卖) -> (有这个价位的轮数, 笔数 / 份数 / 金额 / 结算时值 / 吃单份数)
type LevelKey = (Reverse<i64>, i64, Reverse<i64>);
type LevelSums = BTreeMap<LevelKey, (i64, [i64; 5])>;

/// 一份排行记录(这个地址在一轮里的, 不带开始时间)写成一行字: 对手方数据存的时候带着它, 读的时候和现在的记录比 ——
/// 这一轮后来重拉过(收盘后又冒出来成交)、记录变了, 存着的对手方数据就是照着旧的那份拉的, 不能再用。
pub fn record_basis(record: &[i64]) -> String {
    record.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}

/// 旧版本存的对手方数据没带 basis: 按它和现在的记录的成交额、份数对不对得上来认(每个对手的数各自四舍五入过,
/// 允许差几个百万分之一)。收盘后又冒出来成交的, 成交额和份数一定对不上。
pub fn legacy_matches(pairs: &Stats, record: &[i64]) -> bool {
    let (mut volume, mut shares) = (0i64, 0i64);
    for values in pairs.values() {
        volume += values.get(p::TAKER_USD).copied().unwrap_or(0) + values.get(p::MAKER_USD).copied().unwrap_or(0);
        shares += values.get(p::SHARES).copied().unwrap_or(0);
    }
    let field = |index: usize| record.get(index).copied().unwrap_or(0);
    let record_shares = field(f::BUY_SHARES_A) + field(f::SELL_SHARES_A) + field(f::BUY_SHARES_B) + field(f::SELL_SHARES_B);
    let slack = 2 * pairs.len() as i64 + 4;
    (volume - record_volume(record)).abs() <= slack && (shares - record_shares).abs() <= slack
}

struct Task {
    address: String,
    start: i64,
    cached: Vec<i64>,
}

#[derive(Default)]
struct State {
    /// 正在拉(或排着队等着拉)的
    flying: HashSet<Slot>,
    /// 没拉成的 -> (什么时候可以再试, 原因)
    failed: HashMap<Slot, (f64, String)>,
    /// 接口不认 API Key: 不再尝试
    blocked: Option<String>,
    queue: VecDeque<Task>,
    workers: usize,
    idle: usize,
}

struct Inner {
    engine: Arc<Engine>,
    api: Option<SharedApi>,
    log: Log,
    max_workers: usize,
    state: Mutex<State>,
    /// 有一轮拉完了(不管成没成)
    landed: Condvar,
    /// 有新的活了, 或者该收工了
    queued: Condvar,
    closed: AtomicBool,
}

/// 一个地址在几轮里自己的每一笔, 连同还缺几轮(见 [`Versus::trades`])。
pub struct OwnTrades {
    /// 开始时间 -> 每一笔(TRADE_FIELDS), 早的在前
    pub rows: IndexMap<i64, Vec<Vec<i64>>>,
    /// 还没有的轮次里, 正在拉、马上会拉的有几轮
    pub pending: usize,
    /// 拉不了的原因
    pub error: Option<String>,
    /// 看板联着网(拉得了)
    pub online: bool,
}

pub struct Versus {
    inner: Arc<Inner>,
    pub batch: usize,
    pub wait: f64,
}

impl Inner {
    fn fetch(&self, api: &SharedApi, task: &Task) {
        let engine = &self.engine;
        let slot: Slot = (task.address.to_lowercase(), task.start);
        let attempt = || -> Res<()> {
            let result = fetch_pairs(api.as_ref(), &engine.series, task.start, &task.address, engine.interval, Some(&self.closed))?;
            if result.events == 0 {
                // 排行榜的缓存里它这一轮明明有成交: 没拿到就是没拉成, 不能当成"没有对手"存下来
                return Err(ApiError::network("接口没有返回这个地址在这一轮的成交").into());
            }
            if !result.settled {
                return Err(ApiError::network("接口里这一轮还没有结算结果").into());
            }
            let ok = same_trades(result.record.as_deref(), Some(&task.cached));
            // 带上拉的时候照着的那份记录: 这一轮在这之间被重拉了的话, 读的时候对不上, 这一份就当没有, 重新拉
            let basis = record_basis(&task.cached);
            // 同一次事务写入对手方数据、按价位的账和逐笔
            engine.cache.save_pairs_and_levels(
                &engine.series,
                &task.address,
                task.start,
                &result.pairs,
                ok,
                result.events,
                engine.now(),
                &basis,
                &result.levels,
                &result.trades,
            )
        };
        // 拉的过程中代码意外中断了也算没拉成: 不然这一轮会一直算"正在拉", 这个线程也就没了
        let outcome = guarded(attempt).unwrap_or_else(|detail| Err(Error::Usage(detail)));
        let now = engine.now();
        let retry_at = now + VERSUS_RETRY;
        if let Err(Error::Usage(message)) = &outcome {
            (self.log)(&format!("[注意] 拉取对手方数据时出错: {message}"));
        }
        let mut state = locked(&self.state);
        match outcome {
            Ok(()) => {
                state.failed.remove(&slot);
            }
            Err(Error::Cancelled(_)) => {}
            Err(Error::Api(err)) => {
                if matches!(err.status, 401 | 403) {
                    state.blocked = Some(err.to_string());
                }
                state.failed.insert(slot.clone(), (retry_at, err.to_string()));
            }
            Err(Error::Usage(message)) => {
                state.failed.insert(slot.clone(), (retry_at, format!("处理出错: {message}")));
            }
        }
        if state.failed.len() > 2000 {
            state.failed.retain(|_, (until, _)| *until > now);
            if state.failed.len() > 2000 {
                let mut entries: Vec<(Slot, f64)> = state.failed.iter().map(|(k, (until, _))| (k.clone(), *until)).collect();
                entries.sort_by(|a, b| a.1.total_cmp(&b.1));
                let drop_count = entries.len().saturating_sub(1000);
                for (old, _) in entries.into_iter().take(drop_count) {
                    state.failed.remove(&old);
                }
            }
        }
        state.flying.remove(&slot);
        drop(state);
        self.landed.notify_all();
    }

    fn work(&self, api: SharedApi) {
        const IDLE_EXIT: Duration = Duration::from_secs(60);
        loop {
            let task = {
                let mut state = locked(&self.state);
                loop {
                    if self.closed.load(Ordering::Relaxed) {
                        state.workers = state.workers.saturating_sub(1);
                        return;
                    }
                    if let Some(task) = state.queue.pop_front() {
                        break task;
                    }
                    state.idle += 1;
                    let (next, timeout) = self.queued.wait_timeout(state, IDLE_EXIT).unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = next;
                    state.idle -= 1;
                    if timeout.timed_out() && state.queue.is_empty() {
                        state.workers = state.workers.saturating_sub(1);
                        return;
                    }
                }
            };
            self.fetch(&api, &task);
        }
    }
}

impl Versus {
    /// `api` 为 `None`(离线)时只读缓存里已有的对手方数据。
    pub fn new(engine: Arc<Engine>, api: Option<SharedApi>, workers: usize, log: Log) -> Versus {
        Versus {
            inner: Arc::new(Inner {
                engine,
                api,
                log,
                max_workers: workers.clamp(1, 6),
                state: Mutex::default(),
                landed: Condvar::new(),
                queued: Condvar::new(),
                closed: AtomicBool::new(false),
            }),
            batch: VERSUS_BATCH,
            wait: VERSUS_WAIT,
        }
    }

    pub fn stop(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        locked(&self.inner.state).queue.clear();
        self.inner.queued.notify_all();
        self.inner.landed.notify_all();
    }

    /// 排一轮去拉(调用时已经拿着 state 的锁)。
    fn submit(&self, state: &mut State, api: &SharedApi, task: Task) {
        state.queue.push_back(task);
        if state.idle == 0 && state.workers < self.inner.max_workers {
            let (inner, api) = (self.inner.clone(), api.clone());
            if super::spawn("predict-versus", move || inner.work(api)).is_ok() {
                state.workers += 1;
            }
        }
        self.inner.queued.notify_one();
    }

    /// 把还缺的这几轮排去拉(一次最多排 batch 轮, 刚失败过的先不排), 最多等 wait 秒; 返回这段时间里拉完的(成没成都算)。
    /// records: 排行榜里这个地址这几轮的记录, 拉的时候照着它核对。没联网、接口不认 API Key 时什么也不做。
    fn pull(&self, key: &str, address: &str, missing: &[i64], records: &BTreeMap<i64, Vec<i64>>) -> Vec<i64> {
        let inner = &self.inner;
        let Some(api) = inner.api.as_ref().filter(|_| !missing.is_empty()) else {
            return Vec::new();
        };
        let now = inner.engine.now();
        let mut waiting: Vec<Slot> = Vec::new();
        let mut state = locked(&inner.state);
        if state.blocked.is_none() && !inner.closed.load(Ordering::Relaxed) {
            for start in missing {
                let Some(record) = records.get(start) else {
                    continue;
                };
                let slot: Slot = (key.to_string(), *start);
                if !state.flying.contains(&slot) {
                    if waiting.len() >= self.batch || state.failed.get(&slot).is_some_and(|(retry_at, _)| *retry_at > now) {
                        continue;
                    }
                    state.flying.insert(slot.clone());
                    self.submit(&mut state, api, Task { address: address.to_string(), start: *start, cached: record.clone() });
                }
                waiting.push(slot);
            }
        }
        let deadline = Instant::now() + Duration::from_secs_f64(self.wait.clamp(0.0, 600.0));
        while waiting.iter().any(|slot| state.flying.contains(slot)) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = inner.landed.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        waiting.into_iter().filter(|slot| !state.flying.contains(slot)).map(|(_, start)| start).collect()
    }

    /// 还缺的这几轮现在怎么样: (正在拉、马上会拉的有几轮, 拉不了的原因)。
    /// peek: 只看缓存的, 没有的就是还没拉, 不算"正在拉"。
    fn outlook(&self, key: &str, missing: &[i64], peek: bool) -> (usize, Option<String>) {
        let inner = &self.inner;
        let now = inner.engine.now();
        let state = locked(&inner.state);
        let blocked = state.blocked.clone().filter(|reason| !reason.is_empty());
        let failed_lately = |start: &i64| -> Option<&String> {
            let slot: Slot = (key.to_string(), *start);
            if state.flying.contains(&slot) {
                return None;
            }
            state.failed.get(&slot).filter(|(retry_at, _)| *retry_at > now).map(|(_, reason)| reason)
        };
        let cooling: Vec<&String> = missing.iter().filter_map(failed_lately).collect();
        let pending = if inner.api.is_some() && blocked.is_none() && !peek { missing.len() - cooling.len() } else { 0 };
        let error = blocked.or_else(|| cooling.first().map(|reason| (*reason).clone()));
        (pending, error)
    }

    /// 一个地址在这几轮里自己的每一笔(TRADE_FIELDS)。records: 开始时间 -> 排行榜里这一轮的记录。
    /// fetch: 还没有的去拉(一轮一次请求, 和对手方是同一次拉的, 一次最多排 batch 轮); 不然只看缓存里有的。
    pub fn trades(&self, address: &str, records: &BTreeMap<i64, Vec<i64>>, fetch: bool) -> Out<OwnTrades> {
        let engine = &self.inner.engine;
        let key = address.to_lowercase();
        let current = |starts: &[i64]| -> Out<IndexMap<i64, Vec<Vec<i64>>>> {
            let found = engine.cache.get_trades(&engine.series, &key, starts)?;
            Ok(found
                .into_iter()
                .filter(|(start, (basis, _))| records.get(start).is_some_and(|record| *basis == record_basis(record)))
                .map(|(start, (_, rows))| (start, rows))
                .collect())
        };
        let starts: Vec<i64> = records.keys().copied().collect();
        let mut rows = current(&starts)?;
        let absent = |rows: &IndexMap<i64, Vec<Vec<i64>>>| -> Vec<i64> { starts.iter().copied().filter(|start| !rows.contains_key(start)).collect() };
        let mut missing = absent(&rows);
        if fetch {
            let landed = self.pull(&key, address, &missing, records);
            if !landed.is_empty() {
                rows.extend(current(&landed)?);
                missing = absent(&rows);
            }
        }
        let (pending, error) = self.outlook(&key, &missing, !fetch);
        let error = error.filter(|_| !missing.is_empty());
        Ok(OwnTrades { rows, pending, error, online: self.inner.api.is_some() })
    }

    /// 某个地址在某一天的对手方。
    ///
    /// peer 给了的话, 改为返回它和这一个对手逐轮的往来。brief 为真时, 还没拉完就先不带明细(页面只要进度)。
    /// want: 另外要不要按价位的账(见 [`Want`])。
    pub fn day(&self, day: Date, address: &str, peer: Option<&str>, brief: bool, want: Want) -> Out<Value> {
        self.collect(day, address, peer, brief, None, want)
    }

    /// 某个地址在某一轮(start 开始的那一轮)里的对手方: 每个对手一行, 这一轮的各项原样给(连首末成交时间, 列见
    /// round_peer_fields), 它赢得多的在前、输得多的在后。进度那几项(rounds、done、pending……)只算这一轮;
    /// 它这一轮没有成交、或者这一轮还没结算, rounds 是 0、rows 是空的。另外带着这一轮按价位的账(levels)。
    pub fn round(&self, start: i64, address: &str) -> Out<Value> {
        let day = self.inner.engine.day_of(start);
        let mut info = self.collect(day, address, None, false, Some(start), Want { levels: true, ..Want::default() })?;
        info["start"] = json!(start);
        Ok(info)
    }

    /// day 和 round 的共同部分。only: 只看这一轮。
    fn collect(&self, day: Date, address: &str, peer: Option<&str>, brief: bool, only: Option<i64>, want: Want) -> Out<Value> {
        let inner = &self.inner;
        let engine = &inner.engine;
        let cache = &engine.cache;
        let key = address.to_lowercase();
        let cached: BTreeMap<i64, Vec<i64>> = match only {
            Some(start) => engine.address_round(start, address)?.into_iter().map(|record| (start, record)).collect(),
            None => engine
                .address_days(day, &[address.to_string()])?
                .swap_remove(&key)
                .unwrap_or_default()
                .into_iter()
                .filter(|record| record.first().is_some_and(|start| want.window.is_none_or(|(from, to)| (from..to).contains(start))))
                .map(|record| (record[0], record[1..].to_vec()))
                .collect(),
        };
        let starts: Vec<i64> = cached.keys().copied().collect();
        // 存着的对手方数据, 只要照着的还是现在这份记录的: 这一轮重拉过(记录变了)的当作没有, 下面重新拉
        let current = |found: crate::cache::PairRows| -> IndexMap<i64, (bool, Stats)> {
            found
                .into_iter()
                .filter(|(start, (_, pairs, basis))| {
                    let Some(record) = cached.get(start) else {
                        return false;
                    };
                    match basis {
                        Some(basis) => *basis == record_basis(record),
                        None => legacy_matches(pairs, record),
                    }
                })
                .map(|(start, (ok, pairs, _))| (start, (ok, pairs)))
                .collect()
        };
        let mut have = current(cache.get_pairs(&engine.series, &key, &starts)?);
        // 按价位的账: 照着的也得是现在这份记录
        let current_levels = |found: crate::cache::LevelRows| -> IndexMap<i64, Vec<Vec<i64>>> {
            found
                .into_iter()
                .filter(|(start, (basis, _))| cached.get(start).is_some_and(|record| *basis == record_basis(record)))
                .map(|(start, (_, rows))| (start, rows))
                .collect()
        };
        let mut levels = if want.levels {
            current_levels(cache.get_levels(&engine.series, &key, &starts)?)
        } else {
            IndexMap::new()
        };
        // 要拉的: 没有对手方数据的, 以及要按价位的账、但还没有这份账的
        let absent = |have: &IndexMap<i64, (bool, Stats)>, levels: &IndexMap<i64, Vec<Vec<i64>>>| -> Vec<i64> {
            starts.iter().copied().filter(|start| !have.contains_key(start) || (want.levels && !levels.contains_key(start))).collect()
        };
        let mut missing = absent(&have, &levels);
        if !want.peek {
            let landed = self.pull(&key, address, &missing, &cached);
            if !landed.is_empty() {
                for (start, pair) in current(cache.get_pairs(&engine.series, &key, &landed)?) {
                    have.insert(start, pair);
                }
                if want.levels {
                    for (start, rows) in current_levels(cache.get_levels(&engine.series, &key, &landed)?) {
                        levels.insert(start, rows);
                    }
                }
                missing = absent(&have, &levels);
            }
        }

        let online = inner.api.is_some();
        let (pending, error) = self.outlook(&key, &missing, want.peek);
        let (mut volume, mut pnl, mut fees, mut rebates) = (0i64, 0i64, 0i64, 0i64);
        for start in have.keys() {
            let Some(record) = cached.get(start) else {
                continue;
            };
            volume += record_volume(record);
            pnl += record[f::PNL];
            fees += record[f::FEES];
            rebates += record[f::REBATES];
        }
        let mut info = json!({
            "date": day.to_string(),
            "address": address,
            "online": online,
            "rounds": starts.len(),            // 这一天(只看一段时间的是这一段里)它参与过的已结算轮数
            "done": have.len(),                // 其中对手方数据已经有了的
            "pending": pending,                // 还在拉 / 马上会拉的
            "failed": missing.len() - pending, // 暂时拉不了的(出错了在等重试, 或者没有 API Key)
            "mismatch": have.values().filter(|(ok, _)| !ok).count(), // 明细和缓存里的记录对不上的轮数
            "error": if missing.is_empty() { None } else { error },
            "covered": {"volume": volume, "pnl": pnl, "fees": fees, "rebates": rebates}, // 这些轮次里这个地址自己的合计
        });
        if want.levels {
            // 按价位的账: 每个(价位, 方向, 买卖)一行, 有这个价位的轮数, 后面几项各轮加起来; 价高的在前
            let mut sums: LevelSums = BTreeMap::new();
            // 不分方向时每个(价位, 买卖)在几轮里有: 同一轮 Up、Down 都在这个价位成交的只算一轮
            let mut merged: BTreeMap<(Reverse<i64>, Reverse<i64>), i64> = BTreeMap::new();
            let (mut volume, mut pnl, mut fees, mut rebates) = (0i64, 0i64, 0i64, 0i64);
            for (start, rows) in &levels {
                let mut seen: HashSet<(i64, i64)> = HashSet::new();
                for row in rows {
                    if row.len() <= l::TAKER {
                        continue;
                    }
                    if seen.insert((row[l::PRICE], row[l::BUY])) {
                        *merged.entry((Reverse(row[l::PRICE]), Reverse(row[l::BUY]))).or_insert(0) += 1;
                    }
                    let entry = sums.entry((Reverse(row[l::PRICE]), row[l::SIDE], Reverse(row[l::BUY]))).or_insert((0, [0; 5]));
                    entry.0 += 1;
                    for (slot, value) in entry.1.iter_mut().zip(&row[l::FILLS..=l::TAKER]) {
                        *slot += value;
                    }
                }
                if let Some(record) = cached.get(start) {
                    volume += record_volume(record);
                    pnl += record[f::PNL];
                    fees += record[f::FEES];
                    rebates += record[f::REBATES];
                }
            }
            info["levelsDone"] = json!(levels.len()); // 按价位的账已经有了的轮数
            info["levelsCovered"] = json!({"volume": volume, "pnl": pnl, "fees": fees, "rebates": rebates}); // 这几轮它自己的合计
            info["levelFields"] = json!(level_fields());
            info["levels"] = sums
                .into_iter()
                .map(|((Reverse(price), side, Reverse(buy)), (rounds, values))| {
                    let mut row = vec![price, side, buy, rounds];
                    row.extend(values);
                    json!(row)
                })
                .collect();
            // 不分方向时的轮数: [价位, 买卖, 轮数]
            info["levelRounds"] = merged.into_iter().map(|((Reverse(price), Reverse(buy)), rounds)| json!([price, buy, rounds])).collect();
            // 预期对实际(只算买入的): 全部买入的, 和只算挂单被吃到的
            let before_open: HashSet<i64> = levels.keys().copied().filter(|start| cached.get(start).is_some_and(|record| bought_before_open(record))).collect();
            info["levelEv"] =
                json!({"fields": LEVEL_EV_FIELDS, "all": level_ev(&levels, &before_open, false), "maker": level_ev(&levels, &before_open, true)});
            if want.levels_only && only.is_none() {
                info["rows"] = Value::Null;
                return Ok(info);
            }
        }
        if let Some(peer) = peer {
            let peer_key = peer.to_lowercase();
            let mut order: Vec<_> = have.iter().collect();
            order.sort_by_key(|(start, _)| **start);
            let mut rows: Vec<Value> = Vec::new();
            for (start, (_, pairs)) in order {
                for (other, values) in pairs {
                    if other.to_lowercase() == peer_key {
                        rows.push(std::iter::once(*start).chain(values.iter().copied()).collect());
                    }
                }
            }
            info["peer"] = json!(peer);
            info["fields"] = json!(meeting_fields());
            info["rows"] = Value::Array(rows);
            return Ok(info);
        }
        if only.is_some() {
            // 只看一轮: 每个对手一行, 原样给这一轮的各项; 它赢得多的在前, 一样多的按地址
            let mut rows: Vec<(&String, &Vec<i64>)> = have.values().flat_map(|(_, pairs)| pairs.iter()).collect();
            rows.sort_by_cached_key(|(other, values)| (Reverse(values.get(p::EDGE).copied().unwrap_or(0)), other.to_lowercase()));
            info["fields"] = json!(round_peer_fields());
            info["rows"] = rows
                .into_iter()
                .map(|(other, values)| Value::Array(std::iter::once(Value::from(other.as_str())).chain(values.iter().map(|value| Value::from(*value))).collect()))
                .collect();
            return Ok(info);
        }
        info["fields"] = json!(versus_fields());
        if brief && pending != 0 {
            info["rows"] = Value::Null;
            return Ok(info);
        }
        // 小写地址 -> 写法, 遇到的轮数, 可相加的几项, 最近一笔、最早一笔成交的时间
        let mut totals: IndexMap<String, PeerDay> = IndexMap::new();
        for (start, (_, pairs)) in &have {
            for (other, values) in pairs {
                let first = start + values.get(p::T_FIRST).copied().unwrap_or(0);
                let row = totals.entry(other.to_lowercase()).or_insert_with(|| PeerDay { spelling: other.clone(), rounds: 0, sums: [0; PAIR_SUMS], last: 0, first, won: 0, lost: 0 });
                row.rounds += 1;
                match values.get(p::EDGE).copied().unwrap_or(0) {
                    edge if edge > 0 => row.won += 1,
                    edge if edge < 0 => row.lost += 1,
                    _ => {}
                }
                for (slot, value) in row.sums.iter_mut().zip(values) {
                    *slot += value;
                }
                row.last = row.last.max(start + values.get(p::T_LAST).copied().unwrap_or(0));
                row.first = row.first.min(first);
            }
        }
        info["hourlyFields"] = json!(["hour", "usd", "edge", "rounds"]);
        info["hourly"] = hourly(&have, &totals, &key, &engine.zone);
        let mut rows: Vec<(String, PeerDay)> = totals.into_iter().collect();
        rows.sort_by_cached_key(|(lower, row)| (Reverse(row.sums[p::TAKER_USD] + row.sums[p::MAKER_USD]), lower.clone()));
        info["rows"] = rows
            .into_iter()
            .map(|(_, row)| {
                let mut cells = vec![Value::from(row.spelling), Value::from(row.rounds)];
                cells.extend(row.sums.into_iter().map(Value::from));
                cells.push(Value::from(row.last));
                cells.push(Value::from(row.first));
                cells.push(Value::from(row.won));
                cells.push(Value::from(row.lost));
                Value::Array(cells)
            })
            .collect();
        Ok(info)
    }
}

/// 对手 × 钟点: 这一天成交额最大的 HOURLY_PEERS 个对手(不算它自己), 每个对手 `[地址, [[钟点, 成交额, 它的输赢, 相遇轮数], ...]]`,
/// 只列有成交的钟点, 成交额大的对手在前。钟点按每一轮开始的时刻、看板的时区算(和"每小时盈亏"一样)。
fn hourly(have: &IndexMap<i64, (bool, Stats)>, totals: &IndexMap<String, PeerDay>, me: &str, zone: &crate::clock::Zone) -> Value {
    let mut ranked: Vec<(&String, i64)> = totals
        .iter()
        .filter(|(lower, _)| lower.as_str() != me)
        .map(|(lower, row)| (lower, row.sums[p::TAKER_USD] + row.sums[p::MAKER_USD]))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ranked.truncate(HOURLY_PEERS);
    let picked: HashMap<&str, usize> = ranked.iter().enumerate().map(|(at, (lower, _))| (lower.as_str(), at)).collect();
    let mut cells: Vec<[HourCell; 24]> = vec![[[0; 3]; 24]; ranked.len()];
    for (start, (_, pairs)) in have {
        let hour = zone.hour_of(start.saturating_mul(1_000_000)).clamp(0, 23) as usize;
        for (other, values) in pairs {
            let Some(&at) = picked.get(other.to_lowercase().as_str()) else {
                continue;
            };
            let field = |index: usize| values.get(index).copied().unwrap_or(0);
            let cell = &mut cells[at][hour];
            cell[0] += field(p::TAKER_USD) + field(p::MAKER_USD);
            cell[1] += field(p::EDGE);
            cell[2] += 1;
        }
    }
    Value::Array(
        ranked
            .iter()
            .zip(cells)
            .map(|((lower, _), hours)| {
                let spelling = totals.get(*lower).map_or(lower.as_str(), |row| row.spelling.as_str());
                let filled: Vec<Value> = hours
                    .iter()
                    .enumerate()
                    .filter(|(_, cell)| cell[2] > 0)
                    .map(|(hour, cell)| json!([hour, cell[0], cell[1], cell[2]]))
                    .collect();
                json!([spelling, filled])
            })
            .collect(),
    )
}
