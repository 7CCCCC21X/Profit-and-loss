//! 实时监控: 盯住正在进行的这一轮。

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash as _, Hasher as _};
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};

use crate::client::{paginate, parse_item, Query, PAGE_SIZE};
use crate::dec::Dec;
use crate::error::{Error, Res};
use crate::ledger::{from_wei, makers_complete, outcome_payouts, taker_notional, Market};
use crate::py::{self, float_sum, round_int, round_places};
use crate::rounds::{event_seconds, micro, price, RoundBook};

use super::engine::Engine;
use super::sync::unreached;
use super::{
    guarded, locked, Out, SharedApi, Signal, BIG_FILL, LIVE_AHEAD, LIVE_BIG, LIVE_CATCH_FROM, LIVE_CATCH_UNTIL, LIVE_LINGER, LIVE_PATIENCE, LIVE_POLL,
    LIVE_RETRY, LIVE_REWIND, LIVE_SMART, LIVE_TAIL, LIVE_WATCH,
};

/// 市场的各个方向的名字, 按 indexSet 从小到大(涨跌市场里是 Up、Down)。
pub fn outcome_names(market: Option<&Market>) -> Vec<String> {
    let mut outcomes: Vec<(i64, String)> = market
        .iter()
        .flat_map(|market| &market.outcomes)
        .filter(|outcome| !outcome.index_set.is_null())
        .map(|outcome| (py::int_of(&outcome.index_set).unwrap_or(0), py::text_or_empty(&outcome.name)))
        .collect();
    outcomes.sort_by_key(|(index, _)| *index);
    outcomes.into_iter().map(|(_, name)| name).collect()
}

/// 一笔成交里的一腿。
#[derive(Clone, Debug, PartialEq)]
pub struct Fill {
    pub seq: usize,
    /// 第几条成交事件(从 1 数): 同一条事件的几腿(吃单的一腿和被它吃到的各笔挂单)挨着记, 这个号一样
    pub event: usize,
    /// 距开盘秒数
    pub offset: f64,
    /// 小写地址
    pub signer: String,
    /// 方向: 0 / 1
    pub side: usize,
    pub buying: bool,
    pub price: f64,
    pub shares: i64,
    pub usd: i64,
    pub is_maker: bool,
    /// 对手的小写地址: 挂单的对手是吃单方; 吃单的对手是被吃到的挂单里最大的那个
    pub peer: String,
    /// 对手有几个
    pub peers: usize,
}

/// 实时监控里"对手方"那张表的列: 对手、笔数、它吃单 / 挂单的成交额、它买入 / 卖出、份数、
/// 若方向 a(Up)赢 / 若方向 b(Down)赢它和这个对手的输赢、它俩第一笔 / 最后一笔成交距开盘几秒。金额、份数是百万分之一。
pub const LIVE_PEER_FIELDS: [&str; 11] = ["address", "fills", "taker_usd", "maker_usd", "buy_usd", "sell_usd", "shares", "if_a", "if_b", "t_first", "t_last"];

/// 一个地址在一轮里和某一个对手的往来(金额、份数是百万分之一 USDT / 份)。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerLine {
    pub fills: i64,
    /// 它当吃单方 / 挂单方时的成交额
    pub taker_usd: i64,
    pub maker_usd: i64,
    pub buy_usd: i64,
    pub sell_usd: i64,
    pub shares: i64,
    /// 方向 a(Up)赢 / 方向 b(Down)赢的话, 它和这个对手的这些成交赚多少(不含手续费和返佣); 对手的正好相反
    pub if_a: i64,
    pub if_b: i64,
    pub first: f64,
    pub last: f64,
}

impl PeerLine {
    /// 记一笔: 它自己那一边是 `side` 方向、买还是卖、多少份、多少钱。赢的方向每份兑 1 USDT, 输的方向每份 0。
    fn add(&mut self, side: usize, buying: bool, shares: i64, usd: i64, as_taker: bool, offset: f64) {
        if self.fills == 0 {
            (self.first, self.last) = (offset, offset);
        }
        self.fills += 1;
        if as_taker {
            self.taker_usd += usd;
        } else {
            self.maker_usd += usd;
        }
        if buying {
            self.buy_usd += usd;
        } else {
            self.sell_usd += usd;
        }
        self.shares += shares;
        let (won, lost) = if buying { (shares - usd, -usd) } else { (usd - shares, usd) };
        if side == 0 {
            (self.if_a, self.if_b) = (self.if_a + won, self.if_b + lost);
        } else {
            (self.if_a, self.if_b) = (self.if_a + lost, self.if_b + won);
        }
        self.first = self.first.min(offset);
        self.last = self.last.max(offset);
    }
}

/// 正在进行(或刚结束)的一轮: 边拉边记账。
pub struct LiveRound {
    pub start: i64,
    pub interval: i64,
    pub book: RoundBook,
    pub fills: Vec<Fill>,
    /// (距开盘秒数, 方向 a 的价格, 份额)
    pub ticks: Vec<(f64, f64, f64)>,
    pub last_ms: i64,
    /// 第一次已经把之前的成交全部拉过了
    pub primed: bool,
    /// 结束后已经补拉过最后一次
    pub finished: bool,
    pub polled_at: f64,
    /// 状态每次变动递增(用于缓存 describe 结果)
    pub version: u64,
    /// 挂单明细还没写全、正等着的那一笔成交
    stalled: Option<Stalled>,
}

/// 接口里刚出现、挂单明细还没写全的一笔成交: 先不记, 等它写全。
struct Stalled {
    key: String,
    /// 第一次见到它没写全是什么时候
    since: f64,
    /// 它的成交时间(毫秒)
    at_ms: i64,
}

fn makers_of(event: &Value) -> &[Value] {
    event["makers"].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn lower_signer(leg: &Value) -> String {
    py::text_or_empty(&leg["signer"]).to_lowercase()
}

impl LiveRound {
    pub fn new(start: i64, interval: i64, rebate_rate: Dec) -> LiveRound {
        LiveRound {
            start,
            interval,
            book: RoundBook::new(start, rebate_rate, interval),
            fills: Vec::new(),
            ticks: Vec::new(),
            last_ms: 0,
            primed: false,
            finished: false,
            polled_at: 0.0,
            version: 0,
            stalled: None,
        }
    }

    /// 把一批成交按时间先后记下来(`fresh` 是接口的顺序: 新的在前)。
    ///
    /// 每一条给的是原文, 记到哪一条才解析哪一条: 看板在一轮中途启动时, 第一次要把这一轮已有的几千笔
    /// 成交全部拿来, 都先解析好的话要占上百 MB(原文只有十几 MB)。
    ///
    /// 遇到挂单明细还没写全的就停在那里, 它和比它新的都留给下一次(顺序不能乱); 一笔成交等了
    /// LIVE_PATIENCE 秒还是那样, 就照现在的样子记。
    pub fn absorb(&mut self, fresh: &[Box<RawValue>], now: f64) -> Res<()> {
        let mut stalled = None;
        for raw in fresh.iter().rev() {
            let event = &parse_item(raw)?;
            if self.book.has(event) {
                continue;
            }
            if !makers_complete(&event["taker"], makers_of(event))? {
                let key = RoundBook::key(event);
                let since = self.stalled.as_ref().filter(|known| known.key == key).map_or(now, |known| known.since);
                if now - since < LIVE_PATIENCE {
                    let at_ms = (event_seconds(&event["executedAt"])? * 1000.0) as i64;
                    stalled = Some(Stalled { key, since, at_ms });
                    break;
                }
            }
            if self.add(event)? {
                self.version = self.version.wrapping_add(1);
            }
        }
        self.stalled = stalled;
        Ok(())
    }

    /// 有一笔成交在等接口把它写全。
    pub fn waiting(&self) -> bool {
        self.stalled.is_some()
    }

    /// 下一次从哪一刻之后的成交问起(毫秒, 0 = 从头): 最新记下的那一笔, 但不越过正等着的那一笔。
    fn resume_ms(&self) -> i64 {
        self.stalled.as_ref().map_or(self.last_ms, |stalled| self.last_ms.min(stalled.at_ms))
    }

    pub fn add(&mut self, event: &Value) -> Res<bool> {
        if !self.book.add(event)? {
            return Ok(false);
        }
        let event_no = self.book.count() as usize;
        let Ok((side_a, _)) = self.book.sides() else {
            return Ok(true);
        };
        let moment = event_seconds(&event["executedAt"])?;
        self.last_ms = self.last_ms.max((moment * 1000.0) as i64);
        let offset = round_places(moment - self.start as f64, 1);
        let taker = &event["taker"];
        let makers = makers_of(event);
        let taker_key = lower_signer(taker);
        let maker_keys: HashSet<String> = makers.iter().map(lower_signer).filter(|key| !key.is_empty()).collect();
        let mut biggest: Option<(&Value, Dec)> = None;
        for maker in makers {
            let amount = from_wei(&maker["amount"])?;
            if biggest.as_ref().is_none_or(|(_, most)| amount > *most) {
                biggest = Some((maker, amount)); // 一样大的取排在前面的那个
            }
        }
        let taker_peer = (biggest.map(|(maker, _)| lower_signer(maker)).unwrap_or_default(), maker_keys.len());
        let legs = std::iter::once((taker, taker_notional(taker, makers)?, false)).chain(makers.iter().map(|maker| (maker, None, true)));
        for (leg, notional, is_maker) in legs {
            let signer = lower_signer(leg);
            let index = &leg["outcome"]["indexSet"];
            let shares = from_wei(&leg["amount"])?;
            if signer.is_empty() || index.is_null() || !shares.is_positive() {
                continue;
            }
            let notional = match notional {
                Some(notional) => notional,
                None => &shares * from_wei(&leg["price"])?,
            };
            let quoted = &notional / &shares;
            let index = py::int_of(index).ok_or_else(|| Error::usage(format!("方向编号不是整数: {}", py::repr(index))))?;
            let side = if index == side_a { 0 } else { 1 };
            let buying = py::text_or_empty(&leg["quoteType"]).to_lowercase() == "bid";
            let (peer, peers) = if is_maker { (taker_key.clone(), 1) } else { taker_peer.clone() };
            self.fills.push(Fill {
                seq: self.fills.len() + 1,
                event: event_no,
                offset,
                signer,
                side,
                buying,
                price: round_places(quoted.to_f64(), 4),
                shares: micro(&shares)?,
                usd: micro(&notional)?,
                is_maker,
                peer,
                peers,
            });
            if !is_maker {
                let as_side_a = if side == 0 { quoted } else { Dec::one() - quoted };
                self.ticks.push((offset, as_side_a.to_f64(), shares.to_f64()));
            }
        }
        self.version = self.version.wrapping_add(1);
        Ok(true)
    }

    /// 方向 a 的成交均价, 每 step 秒一个点(只算开盘后的成交)。
    pub fn path(&self, step: i64) -> Vec<Value> {
        let mut buckets: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
        for &(offset, quoted, shares) in &self.ticks {
            if offset < 0.0 {
                continue;
            }
            let capped = offset.min(self.interval as f64 - 0.001);
            let bucket = py::floor_div(capped, step as f64) as i64 * step;
            let slot = buckets.entry(bucket).or_insert((0.0, 0.0));
            slot.0 += quoted * shares;
            slot.1 += shares;
        }
        buckets.into_iter().map(|(bucket, (value, weight))| json!([bucket, round_places(value / weight, 4)])).collect()
    }

    fn newest(&self) -> Option<f64> {
        self.ticks.iter().map(|tick| tick.0).reduce(f64::max)
    }

    /// 最新一笔成交的时间(Unix 秒); 还没有成交时是 None。
    pub fn last_at(&self) -> Option<f64> {
        self.newest().map(|newest| round_places(self.start as f64 + newest, 1))
    }

    /// 一个地址在这一轮里和每个对手的往来, 按已经记下的成交算(和 rounds::PairBook 是同一个算法: 它吃单时,
    /// 对手是被它吃到的每一笔挂单, 各按各的数量和价格; 它挂单时, 对手是吃单方)。成交额大的对手在前。
    pub fn peers(&self, address: &str) -> Vec<(String, PeerLine)> {
        let me = address.to_lowercase();
        let mut lines: IndexMap<String, PeerLine> = IndexMap::new();
        for legs in self.fills.chunk_by(|one, next| one.event == next.event) {
            let taker = legs.iter().find(|leg| !leg.is_maker);
            for maker in legs.iter().filter(|leg| leg.is_maker) {
                if maker.signer == me && !maker.peer.is_empty() {
                    lines.entry(maker.peer.clone()).or_default().add(maker.side, maker.buying, maker.shares, maker.usd, false, maker.offset);
                }
                if let Some(taker) = taker.filter(|taker| taker.signer == me) {
                    // 它付出(收到)的钱: 和挂单同一个方向时是挂单价, 互补的方向是 1 - 挂单价
                    let usd = if taker.side == maker.side { maker.usd } else { maker.shares - maker.usd };
                    lines.entry(maker.signer.clone()).or_default().add(taker.side, taker.buying, maker.shares, usd, true, maker.offset);
                }
            }
        }
        let mut lines: Vec<(String, PeerLine)> = lines.into_iter().collect();
        lines.sort_by_key(|(_, line)| std::cmp::Reverse(line.taker_usd + line.maker_usd));
        lines
    }

    pub fn last_price(&self) -> Option<f64> {
        let newest = self.newest()?;
        let recent: Vec<&(f64, f64, f64)> = self.ticks.iter().filter(|tick| tick.0 >= newest - 3.0).collect();
        let total = float_sum(recent.iter().map(|tick| tick.2));
        (total != 0.0).then(|| round_places(float_sum(recent.iter().map(|tick| tick.1 * tick.2)) / total, 4))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Current,
    Prev,
    Upcoming,
}

#[derive(Default)]
struct Tracks {
    round: Option<LiveRound>,
    prev: Option<LiveRound>,
    /// 快收盘时预先拉着的下一轮
    upcoming: Option<LiveRound>,
}

impl Tracks {
    fn slot(&mut self, slot: Slot) -> Option<&mut LiveRound> {
        match slot {
            Slot::Current => self.round.as_mut(),
            Slot::Prev => self.prev.as_mut(),
            Slot::Upcoming => self.upcoming.as_mut(),
        }
    }
}

/// 实时监控里单独列出来的一个地址: 在不在观察列表里、是不是聪明钱。两样可以都是 —— 加了星的聪明钱还是聪明钱,
/// 算"聪明钱往哪边走"时照样算进去(以前加了星就只算观察的, 给谁加个星, 聪明钱的方向就变了)。
#[derive(Clone, Copy, Default, Hash)]
struct Tag {
    watch: bool,
    smart: bool,
}

impl Tag {
    /// 列在哪一组: 两样都是的算观察的(提醒按它认)
    fn group(self) -> &'static str {
        if self.watch {
            "watch"
        } else {
            "smart"
        }
    }
}

/// 小写地址 -> [`Tag`]
type Tagged = IndexMap<String, Tag>;

type DescribeKey = (i64, u64, u64);

#[derive(Default)]
struct DescribeCache {
    round: Option<(DescribeKey, Map<String, Value>)>,
    prev: Option<(DescribeKey, Map<String, Value>)>,
}

pub struct LiveTracker {
    engine: Arc<Engine>,
    api: SharedApi,
    rebate_rate: Dec,
    pub pause: f64,
    pub linger: f64,
    tracks: Mutex<Tracks>,
    describe_cache: Mutex<DescribeCache>,
    wanted_until: Mutex<f64>,
    error: Mutex<Option<String>>,
    signal: Signal,
}

impl LiveTracker {
    pub fn new(engine: Arc<Engine>, api: SharedApi, rebate_rate: Dec) -> LiveTracker {
        LiveTracker {
            engine,
            api,
            rebate_rate,
            pause: LIVE_POLL,
            linger: LIVE_LINGER,
            tracks: Mutex::default(),
            describe_cache: Mutex::default(),
            wanted_until: Mutex::new(0.0),
            error: Mutex::new(None),
            signal: Signal::new(),
        }
    }

    /// 页面来问实时数据了: 接下来一段时间保持轮询。
    pub fn touch(&self) {
        let now = self.engine.now();
        let resting = {
            let mut wanted_until = locked(&self.wanted_until);
            let resting = now >= *wanted_until;
            *wanted_until = now + self.linger;
            resting
        };
        if resting {
            self.signal.wake(); // 之前没有页面在看, 后台线程歇着: 叫醒它, 不用等它那一拍自己过完
        }
    }

    /// 上一轮是不是正在补拉(收盘后过了几秒, 还没补完)。
    fn catching_up(&self, previous: &LiveRound, now: f64) -> bool {
        !previous.finished && now >= (previous.start + self.engine.interval + LIVE_CATCH_FROM) as f64
    }

    fn fetch(&self, slot: Slot) -> Res<()> {
        let Some((start, primed, last_ms)) = locked(&self.tracks).slot(slot).map(|target| (target.start, target.primed, target.resume_ms())) else {
            return Ok(());
        };
        let mut query = Query::new().with("categoryId", crate::clock::round_slug(&self.engine.series, start));
        if primed && last_ms != 0 {
            query.set("executedAfter", last_ms - 2000); // 往回多要两秒, 重复的会被去掉
        }
        let fresh: Vec<Box<RawValue>> =
            paginate(self.api.as_ref(), "/orders/matches", query, PAGE_SIZE).raw().collect::<Result<_, _>>()?;
        let newest_market = fresh
            .first()
            .map(|newest| parse_item(newest).map(|item| Market::slim(&item["market"])))
            .transpose()?;
        let mut tracks = locked(&self.tracks);
        let Some(target) = tracks.slot(slot) else {
            return Ok(());
        };
        let was_resolved = target.book.market.as_ref().is_some_and(|known| known.status_upper() == "RESOLVED");
        target.absorb(&fresh, self.engine.now())?;
        if let Some(snapshot) = newest_market {
            let replace = target.book.market.as_ref().is_none_or(|known| py::equal(&snapshot.id, &known.id))
                && !(was_resolved && snapshot.status_upper() != "RESOLVED");
            if replace {
                target.book.market = Some(Arc::new(snapshot)); // 用最新的市场快照(先前已 RESOLVED 时不被旧副本覆盖)
            }
        }
        target.primed = true;
        target.polled_at = self.engine.now();
        target.version = target.version.wrapping_add(1);
        Ok(())
    }

    /// 补拉一次上一轮。最后几秒的成交要过几秒才出现在接口里: 到 LIVE_CATCH_UNTIL 为止每一拍都再问一遍;
    /// 到点了还有一笔没写全的, 下一次接着补。
    fn catch_up(&self, now: f64) -> Res<()> {
        self.fetch(Slot::Prev)?;
        if let Some(previous) = locked(&self.tracks).prev.as_mut() {
            let late_enough = now >= (previous.start + self.engine.interval + LIVE_CATCH_UNTIL) as f64;
            previous.finished = late_enough && !previous.waiting();
        }
        Ok(())
    }

    pub fn poll(&self) -> Res<()> {
        let engine = &self.engine;
        let now = engine.now();
        let start = engine.round_start(now);
        let fresh = |start: i64| LiveRound::new(start, engine.interval, self.rebate_rate.clone());
        let (behind, ahead) = {
            let mut tracks = locked(&self.tracks);
            if tracks.round.as_ref().is_none_or(|round| round.start != start) {
                let previous = tracks.round.take();
                // 看板刚启动、又刚换轮: 手上没有上一轮, 从头拉一遍
                let restarted = previous.is_none() && now < start as f64 + LIVE_REWIND;
                tracks.prev = previous
                    .or_else(|| restarted.then(|| fresh(start - engine.interval)))
                    .filter(|previous| previous.start == start - engine.interval);
                let ready = tracks.upcoming.take().filter(|upcoming| upcoming.start == start);
                tracks.round = Some(ready.unwrap_or_else(|| fresh(start)));
            }
            let ahead = now >= (start + engine.interval - LIVE_AHEAD) as f64;
            if ahead && tracks.upcoming.as_ref().is_none_or(|upcoming| upcoming.start != start + engine.interval) {
                tracks.upcoming = Some(fresh(start + engine.interval));
            }
            // 上一轮要不要补: 只差最后几秒的(true), 还是一笔都没拉到过、要从头拉的(false)
            let behind = tracks.prev.as_ref().filter(|previous| self.catching_up(previous, now)).map(|previous| previous.primed);
            (behind, ahead)
        };
        // 上一轮收盘后接着补拉, 把最后几秒的成交补齐。没拉成不耽误这一轮: 先记着, 这一轮拉完了再报, 下一拍接着补
        let mut trouble = Ok(());
        if behind == Some(true) {
            trouble = self.catch_up(now);
        }
        self.fetch(Slot::Current)?;
        if behind == Some(false) {
            trouble = self.catch_up(now); // 从头拉要十几页: 排在这一轮后面, 页面先有正在进行的这一轮
        }
        if ahead {
            // 下一轮开盘前就有成交了: 先拉好, 换轮的那一刻页面上马上有数据。没拉成不要紧, 换轮以后照常拉
            match self.fetch(Slot::Upcoming) {
                Err(Error::Api(_)) => {}
                other => other?,
            }
        }
        trouble
    }

    /// 轮完一次之后歇多久再轮下一次。
    ///
    /// 有成交在等接口写全(这一轮的, 或者正在补拉的上一轮的): 不用等到下一个整拍, 很快再问一次。
    pub fn rest(&self) -> f64 {
        let now = self.engine.now();
        let tracks = locked(&self.tracks);
        let waiting = tracks.round.as_ref().is_some_and(LiveRound::waiting)
            || tracks.prev.as_ref().is_some_and(|previous| self.catching_up(previous, now) && previous.waiting());
        if waiting {
            self.pause.min(LIVE_RETRY)
        } else {
            self.pause
        }
    }

    /// 后台线程的主循环。
    pub fn run(&self) {
        while !self.signal.stopped() {
            // 先把"被叫醒了"的记号清掉, 再看有没有页面在看: 这之后才来的页面会重新留下记号, 不会被漏掉
            self.signal.clear();
            let wanted = self.engine.now() < *locked(&self.wanted_until);
            if wanted {
                let error = match guarded(|| self.poll()) {
                    Ok(Ok(())) => None,
                    Ok(Err(Error::Api(err))) => Some(err.to_string()),
                    Ok(Err(other)) => Some(format!("实时数据出错: {other}")),
                    Err(detail) => Some(format!("实时数据出错: {detail}")),
                };
                *locked(&self.error) = error;
            }
            // 有页面在看的时候按节拍来; 没有的时候歇着, 页面一来问(`touch`)就醒
            let stop = if wanted { self.signal.pause(self.rest()) } else { self.signal.wait(3600.0) };
            if stop {
                break;
            }
        }
    }

    pub fn stop(&self) {
        self.signal.stop();
    }

    // -- 给页面的数据 ------------------------------------------------------- //
    /// 一个地址在这一轮(`prev`: 上一轮)里和每个对手的往来(实时监控的"对手方"): 用这里已经拉下来的成交算,
    /// 不另外请求接口。各列见 LIVE_PEER_FIELDS; `position` 是它自己这一轮的持仓(和"这一轮的持仓"那张表一样算)。
    pub fn peers(&self, address: &str, prev: bool) -> Out<Value> {
        let (mut info, start) = {
            let tracks = locked(&self.tracks);
            let Some(round) = (if prev { tracks.prev.as_ref() } else { tracks.round.as_ref() }) else {
                return Ok(json!({"enabled": true, "round": null, "now": self.engine.now()}));
            };
            let book = &round.book;
            let spelled = |key: &str| book.seats.get(key).map(|seat| seat.spelling.clone()).unwrap_or_else(|| key.to_string());
            let rows: Vec<Value> = round
                .peers(address)
                .into_iter()
                .map(|(key, line)| {
                    json!([spelled(&key), line.fills, line.taker_usd, line.maker_usd, line.buy_usd, line.sell_usd, line.shares, line.if_a, line.if_b, round_int(line.first), round_int(line.last)])
                })
                .collect();
            let me = address.to_lowercase();
            let position = match (book.seats.get(&me), book.sides()) {
                (Some(seat), Ok((side_a, side_b))) => {
                    let held = |side: i64| seat.book.shares.iter().find(|(index, _)| *index == side).map(|(_, shares)| shares.clone()).unwrap_or_default();
                    json!({"cash": micro(&seat.book.cash_flow())?, "sharesA": micro(&held(side_a))?, "sharesB": micro(&held(side_b))?, "fills": seat.book.fills})
                }
                _ => Value::Null,
            };
            let market = book.market.as_deref();
            let info = json!({
                "enabled": true,
                "now": self.engine.now(),
                "round": {"start": round.start, "end": round.start + round.interval, "primed": round.primed, "events": book.count(), "outcomes": outcome_names(market)},
                "address": book.seats.get(&me).map_or_else(|| address.to_string(), |seat| seat.spelling.clone()),
                "win": win_of(book),
                "position": position,
                "fields": LIVE_PEER_FIELDS,
                "rows": rows,
            });
            (info, round.start)
        };
        // 上一轮: 市场那边还没写结果的, 看看排行榜那边是不是已经结算了
        if prev && info["win"].is_null() {
            info["win"] = self.engine.round_win(start)?;
        }
        Ok(info)
    }

    pub fn view(&self, watch: &[String], smart: &[Value]) -> Out<Value> {
        let mut groups = Tagged::new();
        for item in smart {
            groups.entry(py::text_of(&item["address"]).to_lowercase()).or_default().smart = true;
        }
        for address in watch {
            groups.entry(address.to_lowercase()).or_default().watch = true;
        }
        let mut hasher = DefaultHasher::new();
        groups.len().hash(&mut hasher);
        for (key, tag) in &groups {
            key.hash(&mut hasher);
            tag.hash(&mut hasher);
        }
        let groups_hash = hasher.finish();
        let (current, mut previous) = {
            let tracks = locked(&self.tracks);
            let mut cache = locked(&self.describe_cache);
            let current = tracks
                .round
                .as_ref()
                .map(|round| -> Res<Map<String, Value>> {
                    let key = (round.start, round.version, groups_hash);
                    if let Some((cached_key, cached)) = &cache.round {
                        if *cached_key == key {
                            return Ok(cached.clone());
                        }
                    }
                    let built = describe(round, &groups, false)?;
                    cache.round = Some((key, built.clone()));
                    Ok(built)
                })
                .transpose()?;
            // 上一轮还没拉到的先不给: 给个空的, 页面会当成"谁都没参与"
            let previous = tracks
                .prev
                .as_ref()
                .filter(|round| round.primed)
                .map(|round| -> Res<Map<String, Value>> {
                    let key = (round.start, round.version, groups_hash);
                    if let Some((cached_key, cached)) = &cache.prev {
                        if *cached_key == key {
                            return Ok(cached.clone());
                        }
                    }
                    let built = describe(round, &groups, true)?;
                    cache.prev = Some((key, built.clone()));
                    Ok(built)
                })
                .transpose()?;
            (current, previous)
        };
        let now = self.engine.now();
        if let Some(previous) = previous.as_mut() {
            let win = self.engine.round_win(previous["start"].as_i64().unwrap_or(0))?;
            if !win.is_null() {
                previous.insert("win".into(), win);
            }
            // 上一轮的成交只有刚收盘时用得上(页面拿它补报最后几秒的), 早就补齐了的不再一遍遍发
            if now > previous["end"].as_f64().unwrap_or(0.0) + LIVE_TAIL {
                previous.remove("fills");
            }
        }
        // 一个请求要重试半分钟(不回应的三分多钟)才算失败: 看板启动以后一次都没通过的, 不等到那时候才说
        let error = locked(&self.error).clone().or_else(|| unreached(self.api.as_ref()).map(|(_, what)| what));
        Ok(json!({
            "enabled": true,
            "now": now,
            "error": error,
            "interval": self.engine.interval,
            "round": current,
            "prev": previous,
            "smart": smart,
        }))
    }
}

/// 这一轮的结果: 0 = 方向 a(Up)赢, 1 = 方向 b(Down)赢, 2 = 平局; 市场那边还没写结果是 null。
fn win_of(book: &RoundBook) -> Value {
    let (Some(payouts), Ok((side_a, side_b))) = (book.market.as_deref().and_then(outcome_payouts), book.sides()) else {
        return Value::Null;
    };
    let won = |side: i64| payouts.iter().any(|(index, payout)| *index == side && payout.is_positive());
    let (won_a, won_b) = (won(side_a), won(side_b));
    json!(if won_a == won_b { 2 } else if won_a { 0 } else { 1 })
}

fn describe(target: &LiveRound, groups: &Tagged, brief: bool) -> Res<Map<String, Value>> {
    let book = &target.book;
    let market = book.market.as_deref();
    let payouts = market.and_then(outcome_payouts);
    let field = |pick: fn(&Market) -> &Value| market.map(pick).cloned().unwrap_or(Value::Null);
    let info = json!({
        "start": target.start,
        "end": target.start + target.interval,
        "title": market.map(|market| market.title.as_str()).unwrap_or(""),
        "marketId": field(|market| &market.id),
        "startPrice": price(&field(|market| &market.start_price)),
        "endPrice": if payouts.is_some() { price(&field(|market| &market.end_price)) } else { Value::Null },
        "outcomes": outcome_names(market),
        "events": book.count(),
        "accounts": book.seats.len(),
        "primed": target.primed,
        "polledAt": target.polled_at,
        "legs": target.fills.len(), // 记到第几笔了(下面 fills 里的 seq 最大到这里; 只给了其中一部分)
        "win": null,
        "price": target.last_price(),
        "priceAt": target.last_at(), // 上面这个价格是哪一刻的成交(成交数据比盘口慢几秒, 页面会标出来)
        "positions": [],
        "flow": {},
        "taker": [0, 0, 0, 0],
        "volume": 0,
        "pre": 0,
        "fills": [],
        "path": [],
    });
    let Value::Object(mut info) = info else {
        return Ok(Map::new());
    };
    let Ok((side_a, side_b)) = book.sides() else {
        return Ok(info);
    };
    info.insert("win".into(), win_of(book));

    // 买 a, 买 b, 卖 a, 卖 b(USDT)
    let pairs = [(side_a, true), (side_b, true), (side_a, false), (side_b, false)];
    let mut flow: IndexMap<&str, [i64; 4]> = ["all", "watch", "smart"].into_iter().map(|name| (name, [0; 4])).collect();
    for (key, seat) in &book.seats {
        let mut amounts = [0i64; 4];
        for (slot, (index, buying)) in amounts.iter_mut().zip(pairs) {
            *slot = micro(&seat.activity.usd_of(index, buying))?;
        }
        let tag = groups.get(key).copied().unwrap_or_default();
        for (name, counted) in [("all", true), ("watch", tag.watch), ("smart", tag.smart)] {
            if let Some(total) = flow.get_mut(name).filter(|_| counted) {
                for (slot, amount) in total.iter_mut().zip(amounts) {
                    *slot += amount;
                }
            }
        }
    }
    info.insert("flow".into(), json!(flow));
    info.insert("volume".into(), json!(micro(&Dec::sum(&book.path_volume))?));
    // 其中开盘前成交的(开盘前那一段; 下一轮还没开盘时就是全部)
    info.insert("pre".into(), json!(micro(&book.path_volume[0])?));
    let mut taker = [0i64; 4]; // 吃单一侧: 买 a, 买 b, 卖 a, 卖 b(USDT) —— 看主动成交在推哪一边
    for fill in target.fills.iter().filter(|fill| !fill.is_maker) {
        taker[if fill.buying { 0 } else { 2 } + fill.side] += fill.usd;
    }
    info.insert("taker".into(), json!(taker));

    let mut positions: Vec<(i64, Value)> = Vec::new();
    for (key, tag) in groups {
        let Some(seat) = book.seats.get(key) else {
            continue;
        };
        let (ledger, activity) = (&seat.book, &seat.activity);
        let held = |side: i64| ledger.shares.iter().find(|(index, _)| *index == side).map(|(_, shares)| shares.clone()).unwrap_or_default();
        let (buy_a, buy_b) = (micro(&activity.usd_of(side_a, true))?, micro(&activity.usd_of(side_b, true))?);
        let (sell_a, sell_b) = (micro(&activity.usd_of(side_a, false))?, micro(&activity.usd_of(side_b, false))?);
        positions.push((
            buy_a + buy_b + sell_a + sell_b,
            json!({
                "address": seat.spelling,
                "group": tag.group(),
                "smart": tag.smart,
                "sharesA": micro(&held(side_a))?,
                "sharesB": micro(&held(side_b))?,
                "cash": micro(&ledger.cash_flow())?,
                "buyA": buy_a,
                "buySharesA": micro(&activity.shares_of(side_a, true))?,
                "buyB": buy_b,
                "buySharesB": micro(&activity.shares_of(side_b, true))?,
                "sellA": sell_a,
                "sellB": sell_b,
                "fills": ledger.fills,
                "first": round_int(activity.first.unwrap_or(0.0)),
                "last": round_int(activity.last.unwrap_or(0.0)),
            }),
        ));
    }
    positions.sort_by_key(|(traded, _)| std::cmp::Reverse(*traded));
    info.insert("positions".into(), Value::Array(positions.into_iter().map(|(_, position)| position).collect()));
    if !brief {
        info.insert("path".into(), Value::Array(target.path(5)));
    }
    info.insert("fills".into(), Value::Array(shown_fills(target, groups, brief)));
    Ok(info)
}

/// 给页面的成交(新的在前): 观察的地址、聪明钱、别人的大单各挑最新的几笔。分开数 —— 以前观察的地址和聪明钱合在一起留 80 笔,
/// 聪明钱一多就把观察的地址挤掉, 提醒就漏了。
///
/// `tail`(上一轮): 只给观察的地址和大单的 —— 页面拿来补报收盘前最后几秒的成交(它们要过几秒才出现在接口里, 那时候已经换轮了)。
fn shown_fills(target: &LiveRound, groups: &Tagged, tail: bool) -> Vec<Value> {
    let book = &target.book;
    let mut left = [LIVE_WATCH, if tail { 0 } else { LIVE_SMART }, LIVE_BIG];
    let shown = target.fills.iter().rev().filter(|fill| {
        let pile = match groups.get(&fill.signer) {
            Some(tag) if tag.watch => 0,
            // 上一轮里聪明钱的大单也算大单
            Some(_) if !tail => 1,
            _ if fill.usd >= BIG_FILL * 1_000_000 => 2,
            _ => return false,
        };
        let more = left[pile] > 0;
        left[pile] -= usize::from(more);
        more
    });
    let spelled = |key: &str| book.seats.get(key).map(|seat| seat.spelling.clone()).unwrap_or_else(|| key.to_string());
    shown
        .map(|fill| {
            let peer = spelled(&fill.peer);
            json!({
                "seq": fill.seq,
                "event": fill.event, // 同一笔成交的几腿这个号一样(页面提醒时一笔只报一次)
                "t": fill.offset,
                "address": spelled(&fill.signer),
                "group": groups.get(&fill.signer).map(|tag| tag.group()),
                "smart": groups.get(&fill.signer).is_some_and(|tag| tag.smart),
                "side": fill.side,
                "buy": fill.buying,
                "price": fill.price,
                "shares": fill.shares,
                "usd": fill.usd,
                "maker": fill.is_maker,
                "peer": if peer.is_empty() { Value::Null } else { Value::from(peer) },
                "peers": fill.peers,
            })
        })
        .collect()
}
