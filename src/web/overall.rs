//! 汇总页("全部市场")不给整份、只给一部分。
//!
//! 整份有一万多个地址、压缩后 2 MB 左右, 而几乎每过五分钟就有新的。页面要的其实是两样:
//! - 打开时: 前几名和全体的合计([`Top`] 说照什么排、算哪些市场), 见 [`OverallIndex::brief`];
//! - 手上已经有整份了: 从那以后变了的([`Edition`] 说手上的是第几版), 见 [`OverallIndex::changes`]。
//!   页面自己合进去(web/js/data.js 的 calc.mergeOverall), 合出来的和重新要来的整份一模一样。

use std::cmp::Ordering;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering as Memory};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::app::{overall_market_cells, MarketEntry, OverallIndex, OverallPerson, OverallSums};

/// 合计那九格里的这几格(先后见 OVERALL_FIELDS)
const PNL: usize = 0;
const VOLUME: usize = 1;
const INVESTED: usize = 8;

// --------------------------------------------------------------------------- //
// 前几名
// --------------------------------------------------------------------------- //
/// 榜单照什么排(和页面上 calc.overallSorters 里的这三种一样)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Pnl,
    Volume,
    Roi,
}

impl Sort {
    pub fn parse(text: &str) -> Option<Sort> {
        match text {
            "pnl" => Some(Sort::Pnl),
            "volume" => Some(Sort::Volume),
            "roi" => Some(Sort::Roi),
            _ => None,
        }
    }

    /// 一行拿来排的数; 没有投入的算不出 ROI。
    fn of(self, sums: &OverallSums) -> Option<f64> {
        match self {
            Sort::Pnl => Some(sums[PNL] as f64),
            Sort::Volume => Some(sums[VOLUME] as f64),
            Sort::Roi => (sums[INVESTED] > 0).then(|| sums[PNL] as f64 / sums[INVESTED] as f64),
        }
    }
}

/// 页面要的那一小份: 前几名, 照什么排、算哪些市场, 还要不要顺便看某一个地址。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Top {
    /// 前几名
    pub rows: usize,
    pub sort: Sort,
    /// 从小到大(不然从大到小)
    pub ascending: bool,
    /// 成交额至少这么多(USDT)的才排进来
    pub least: i64,
    /// 只算一轮这么多秒的市场
    pub interval: Option<i64>,
    /// 只算这一类资产的市场(见 [`market_asset`](super::app::market_asset))
    pub group: Option<String>,
    /// 顺便要这个地址的一行和排第几
    pub asked: Option<String>,
}

impl Default for Top {
    /// 全部市场、总盈亏最多的前 100 名。
    fn default() -> Top {
        Top { rows: 100, sort: Sort::Pnl, ascending: false, least: 0, interval: None, group: None, asked: None }
    }
}

impl Top {
    /// 这个市场(各市场概况里的一个)算不算。
    fn keeps(&self, market: &Value) -> bool {
        self.interval.is_none_or(|interval| market["interval"] == json!(interval)) && self.group.as_ref().is_none_or(|group| market["group"] == json!(group))
    }

    /// 排在前面的是小的。照选的那个数排, 没有数的排最后; 一样的总盈亏多的在前, 再按地址(和页面上 calc.sortOverall 一样)。
    fn order(&self, left: &Line, right: &Line) -> Ordering {
        let tie = right.sums[PNL].cmp(&left.sums[PNL]).then_with(|| left.person.address.cmp(&right.person.address));
        match (self.sort.of(&left.sums), self.sort.of(&right.sums)) {
            (Some(mine), Some(other)) => {
                let (first, second) = if self.ascending { (mine, other) } else { (other, mine) };
                first.partial_cmp(&second).unwrap_or(Ordering::Equal).then(tie)
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => tie,
        }
    }
}

/// 一个地址在算进来的那些市场里合起来的。
struct Line<'a> {
    person: &'a OverallPerson,
    sums: OverallSums,
    /// 在其中几个市场里有成交
    markets: usize,
}

impl Line<'_> {
    /// 是不是排在 `other` 前面: 先比 `first` 那一格, 再比 `second` 那一格, 都是多的在前, 一样的按地址。
    fn ahead(&self, other: &Line, first: usize, second: usize) -> bool {
        let key = |line: &Line| (line.sums[first], line.sums[second]);
        key(self).cmp(&key(other)).reverse().then_with(|| self.person.address.cmp(&other.person.address)) == Ordering::Less
    }
}

impl OverallIndex {
    /// 有成交的各个地址一行, 只算 `want` 要的那些市场; 一个都没玩过的不在里面。
    fn lines(&self, want: &Top) -> Vec<Line<'_>> {
        let people = self.order.iter().filter_map(|key| self.by_key.get(key));
        if want.interval.is_none() && want.group.is_none() {
            return people.map(|person| Line { person, sums: person.total, markets: person.markets.len() }).collect();
        }
        let kept: Vec<bool> = self.summaries.iter().map(|market| want.keeps(market)).collect();
        people
            .filter_map(|person| {
                let mut line = Line { person, sums: [0; 9], markets: 0 };
                for (_, own, _) in person.markets.iter().filter(|(market, _, _)| kept.get(*market) == Some(&true)) {
                    line.sums.iter_mut().zip(own).for_each(|(sum, cell)| *sum += cell);
                    line.markets += 1;
                }
                (line.markets > 0).then_some(line)
            })
            .collect()
    }

    /// 一小份: (合计, 前几名的各行)。合计是 `{"top", "accounts"(几个地址有成交), "ranked"(其中成交额够门槛的), "winners", "losers",
    /// "several"(玩了不止一个市场的), "asked"}`, 都只算 `want` 要的那些市场; `asked` 是顺便要的那个地址的
    /// `{"address", "rank"(按总盈亏排第几), "volumeRank"(按成交额), "row"}`, 它没有成交就只有 `address`, 没要是 null。
    /// 各行(asked 的也是)和整份里的一样, 带着全部市场的: 只看几个市场时页面自己从里面挑。
    pub(super) fn brief(&self, want: &Top) -> (Value, Vec<Value>) {
        let lines = self.lines(want);
        let count = |test: &dyn Fn(&Line) -> bool| lines.iter().filter(|line| test(line)).count();
        let asked = want.asked.as_ref().map(|address| match lines.iter().find(|line| line.person.address.eq_ignore_ascii_case(address)) {
            None => json!({"address": address}),
            Some(me) => {
                let place = |first, second| 1 + count(&|line| line.ahead(me, first, second));
                json!({"address": address, "rank": place(PNL, VOLUME), "volumeRank": place(VOLUME, PNL), "row": me.person.line()})
            }
        });
        let floor = want.least.saturating_mul(1_000_000);
        let mut listed: Vec<&Line> = lines.iter().filter(|line| line.sums[VOLUME] >= floor).collect();
        let brief = json!({
            "top": want.rows, "accounts": lines.len(), "ranked": listed.len(),
            "winners": count(&|line| line.sums[PNL] > 0), "losers": count(&|line| line.sums[PNL] < 0), "several": count(&|line| line.markets > 1),
            "asked": asked,
        });
        if want.rows < listed.len() {
            listed.select_nth_unstable_by(want.rows, |left, right| want.order(left, right)); // 一万多个里只要前几名, 不用全排一遍
            listed.truncate(want.rows);
        }
        listed.sort_unstable_by(|left, right| want.order(left, right));
        (brief, listed.into_iter().map(|line| line.person.line()).collect())
    }
}

// --------------------------------------------------------------------------- //
// 变了的
// --------------------------------------------------------------------------- //
/// 算好的一份是第几版: 同一段日期前后算出来的连成一串(chain), 每份比上一份多一步(step)。看板重启了、上一份没有记着了, 就另起一串。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Edition {
    chain: u64,
    step: u32,
}

impl Edition {
    /// 新的一串的第一份。
    fn first() -> Edition {
        static STARTED: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos() as u64);
        Edition { chain: now.wrapping_add(STARTED.fetch_add(1, Memory::Relaxed)), step: 0 }
    }

    fn parse(text: &str) -> Option<Edition> {
        let (chain, step) = text.split_once('.')?;
        Some(Edition { chain: u64::from_str_radix(chain, 16).ok()?, step: step.parse().ok()? })
    }
}

impl fmt::Display for Edition {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{:x}.{}", self.chain, self.step)
    }
}

/// 一个地址的那一行是哪几步动过的: 页面说手上是第几步的, 就知道要给它哪几格。
#[derive(Clone, Debug, Default)]
pub(super) struct Trail {
    /// 上榜的那一步(走了又回来的是回来那一步): 手上那一份更早的话, 整行都要给
    born: u32,
    /// 最后动过的那一步
    moved: u32,
    /// 各个市场的那一格最后是哪一步动的(没记的, 上榜以后没动过)
    cells: Vec<(usize, u32)>,
    /// 不在了的市场是哪一步没的
    left: Vec<(usize, u32)>,
}

impl Trail {
    /// 第 `step` 步这个地址从 `was` 变成了 `now`, 接着记。
    fn next(was: &OverallPerson, now: &OverallPerson, step: u32) -> Trail {
        let mut trail = was.trail.clone();
        for entry in now.markets.iter().filter(|entry| !was.markets.contains(entry)) {
            trail.cells.retain(|(market, _)| *market != entry.0);
            trail.left.retain(|(market, _)| *market != entry.0);
            trail.cells.push((entry.0, step));
            trail.moved = step;
        }
        for (gone, _, _) in was.markets.iter().filter(|(market, _, _)| !now.markets.iter().any(|(kept, _, _)| kept == market)) {
            trail.cells.retain(|(market, _)| market != gone);
            trail.left.push((*gone, step));
            trail.moved = step;
        }
        if was.address != now.address {
            trail.moved = step;
        }
        trail
    }
}

impl OverallIndex {
    /// 接在同一段日期的上一份后面: 一个一个地址对过去, 记下这一步动了哪些。没有上一份, 或者走了的比在榜上的还多了
    /// (不能一直攒着), 就另起一串 —— 手上是旧的一串的页面下次拿整份。
    pub(super) fn follow(&mut self, before: Option<&OverallIndex>) {
        let known = before.and_then(|before| before.edition.map(|edition| (before, edition)));
        let Some((before, edition)) = known.filter(|(before, edition)| edition.step < u32::MAX && before.gone.len() <= before.by_key.len()) else {
            self.edition = Some(Edition::first());
            return;
        };
        let step = edition.step + 1;
        self.edition = Some(Edition { step, ..edition });
        self.gone = before.gone.iter().filter(|(key, _)| !self.by_key.contains_key(*key)).map(|(key, at)| (key.clone(), *at)).collect();
        self.gone.extend(before.by_key.keys().filter(|key| !self.by_key.contains_key(*key)).map(|key| (key.clone(), step)));
        for (key, person) in &mut self.by_key {
            person.trail = match before.by_key.get(key) {
                Some(was) => Trail::next(was, person, step),
                None => Trail { born: step, moved: step, ..Trail::default() },
            };
        }
    }

    /// 从版本是 `since` 的那一份到现在变了的: (变了的各行, 走了的地址)。说不清的(不是这一串的, 或者写得不对)是 None, 页面拿整份。
    ///
    /// 每行是 `[地址, [动了的那几个市场各一格, 各列同 marketFields], [不在了的市场是第几个, ...]]`; 新上榜的(手上的那一行不能用)
    /// 最后一格是 null, 前面是它的全部市场。合计、最后交易、先后都能从各市场的那几格算出来, 不重复给。
    /// 走了的地址里可能有手上没有的(那以后才来、又走了)。
    pub(super) fn changes(&self, since: &str) -> Option<(Vec<Value>, Vec<&str>)> {
        let now = self.edition?;
        let step = Edition::parse(since).filter(|held| held.chain == now.chain && held.step <= now.step)?.step;
        let people = self.order.iter().filter_map(|key| self.by_key.get(key));
        let rows = people
            .filter(|person| person.trail.moved > step)
            .map(|person| {
                let trail = &person.trail;
                if trail.born > step {
                    return json!([person.address, overall_market_cells(&person.markets), null]);
                }
                let moved = |market: usize| trail.cells.iter().any(|(at, changed)| *at == market && *changed > step);
                let cells: Vec<MarketEntry> = person.markets.iter().filter(|(market, _, _)| moved(*market)).copied().collect();
                let left: Vec<usize> = trail.left.iter().filter(|(_, at)| *at > step).map(|(market, _)| *market).collect();
                json!([person.address, overall_market_cells(&cells), left])
            })
            .collect();
        let mut gone: Vec<&str> = self.gone.iter().filter(|(_, at)| **at > step).map(|(key, _)| key.as_str()).collect();
        gone.sort_unstable();
        Some((rows, gone))
    }
}
