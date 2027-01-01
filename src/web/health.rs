//! 停更和新协议的提醒: 每个市场的后台同步有没有在往前走。
//!
//! 每个市场的 [`Syncer`] 自己记着卡在哪、为什么、从什么时候起(见 [`Syncer::report`]); 这里把各个市场的收到一起:
//! - 给页面: `/api/status` 里的 `health`(页头横幅, "全部市场"那张表每个市场更新到几点);
//! - 给 Telegram(配置了、没暂停的话): 停更满 10 分钟推一条, 几个市场合成一条; 恢复了再推一条。
//!   市场要换到看板读不了的新协议上时, 每个市场推一次(重启也不重复, 见 [`TelegramNotifier::noticed`])。
//!
//! 只读看板自己的记录, 不另外请求接口。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};

use crate::clock::Zone;

use super::sync::Syncer;
use super::telegram::{escape_html, is_tg_button_url, TelegramNotifier};
use super::{guarded, locked, Clock, Log, Signal};

/// 多久看一遍各个市场(秒)
pub const LOOK_EVERY: f64 = 30.0;
/// 停更满这么久(秒)才推送: 短短几分钟的接口抖动自己会好
pub const ALERT_AFTER: f64 = 600.0;
/// 好了满这么久(秒)才算恢复: 免得刚好一下又坏、来回推
pub const FINE_AFTER: f64 = 60.0;
/// 两条"停更了"至少隔这么久(秒): 几个市场一轮的长短不一样, 同一个毛病会先后停更
pub const ALERT_GAP: f64 = 1800.0;
/// 一条消息里最多列几个市场
const SHOWN: usize = 8;

/// 为什么没有新结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cause {
    /// API Key 被拒绝(401 / 403)
    Key,
    /// 缓存写不进去、读不出来
    Store,
    /// 磁盘快满了, 先不拉新的
    Disk,
    /// 接口一直报错、连不上
    Api,
    /// 看板启动以后接口(或者只是成交接口)一次都没通过: 看到的全是以前存下来的
    Unreached,
    /// 成交读不懂(接口改了格式、数据有错)
    Data,
    /// 平时每轮都有成交, 现在一笔都没问到
    Empty,
    /// 后台线程出错或者很久没动静
    Stuck,
    /// 换到看板读不了的新协议上成交了
    Protocol,
    /// 平台一直没结算
    Unsettled,
}

impl Cause {
    /// 给页面认的名字。
    pub fn key(self) -> &'static str {
        match self {
            Cause::Key => "key",
            Cause::Store => "store",
            Cause::Disk => "disk",
            Cause::Api => "api",
            Cause::Unreached => "unreached",
            Cause::Data => "data",
            Cause::Empty => "empty",
            Cause::Stuck => "stuck",
            Cause::Protocol => "protocol",
            Cause::Unsettled => "unsettled",
        }
    }

    /// 要不要推"停更了"。换协议的另外推一次; 平台没结算不是看板停了, 只在页面上写。
    fn alarming(self) -> bool {
        !matches!(self, Cause::Protocol | Cause::Unsettled)
    }

    /// 持续多久(秒)才给页面看: 接口抖一下、刚收盘还没结算这些很快就好的不用说。
    fn settle(self) -> f64 {
        match self {
            // 没连上过的满几秒才算, 见 sync.rs 的 UNREACHED_AFTER
            Cause::Key | Cause::Store | Cause::Disk | Cause::Protocol | Cause::Stuck | Cause::Unreached => 0.0,
            Cause::Api | Cause::Data | Cause::Empty => 180.0,
            Cause::Unsettled => 600.0,
        }
    }
}

/// 一个市场为什么没有新结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Trouble {
    pub cause: Cause,
    /// 从什么时候起
    pub since: f64,
    /// 给用户看的原因
    pub reason: String,
    /// 什么时候自动再试(停着等的时候才有)
    pub retry_at: Option<f64>,
}

/// 从哪一轮起换到了看板读不了的协议上。
#[derive(Clone, Debug, PartialEq)]
pub struct Switch {
    /// 换过去的第一轮的开始时间
    pub at: i64,
    pub protocol: String,
}

/// 一个市场更新到哪了。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// 存下来的最新一轮的开始时间
    pub latest: Option<i64>,
    pub trouble: Option<Trouble>,
    pub switch: Option<Switch>,
}

/// 一个市场的后台同步。
pub struct Source {
    pub series: String,
    pub label: String,
    pub interval: i64,
    pub syncer: Arc<Syncer>,
}

/// 一次停更: 从发现到恢复。
#[derive(Clone, Debug)]
struct Episode {
    trouble: Trouble,
    latest: Option<i64>,
    /// 推过"停更了"没有
    told: bool,
    /// 想推, 没发出去过
    missed: bool,
    /// 从什么时候起没毛病了
    fine_since: Option<f64>,
}

#[derive(Default)]
struct Watch {
    episodes: BTreeMap<usize, Episode>,
    /// 上一条"停更了"是什么时候推的
    told_at: Option<f64>,
    /// 没发出去: (连着几次, 什么时候再试)
    backoff: (u32, f64),
}

pub struct Health {
    sources: OnceLock<Vec<Source>>,
    watch: Mutex<Watch>,
    telegram: Arc<TelegramNotifier>,
    zone: Zone,
    clock: Clock,
    log: Log,
    signal: Signal,
}

/// 停了多久: "25 分钟"、"3 小时 5 分钟"。
pub fn span_text(seconds: f64) -> String {
    let minutes = (seconds.max(0.0) / 60.0).round() as i64;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "不到 1 分钟".to_string(),
        (0, minutes) => format!("{minutes} 分钟"),
        (hours, 0) => format!("{hours} 小时"),
        (hours, minutes) => format!("{hours} 小时 {minutes} 分钟"),
    }
}

impl Health {
    pub fn new(telegram: Arc<TelegramNotifier>, zone: Zone, clock: Clock, log: Log) -> Health {
        Health { sources: OnceLock::new(), watch: Mutex::default(), telegram, zone, clock, log, signal: Signal::new() }
    }

    /// 看板管的市场建好以后交进来(只有第一次算数)。
    pub fn bind(&self, sources: Vec<Source>) {
        let _ = self.sources.set(sources);
    }

    fn sources(&self) -> &[Source] {
        self.sources.get().map_or(&[], Vec::as_slice)
    }

    fn when(&self, at: f64) -> String {
        let at = at as i64;
        let layout = if self.zone.date_of(at * 1_000_000) == self.zone.date_of((self.clock)() as i64 * 1_000_000) { "%H:%M" } else { "%m-%d %H:%M" };
        self.zone.format(at * 1_000_000, layout)
    }

    /// 这个市场更新到几点(最新那一轮收盘的时间); 一轮都没有时是 None。
    fn reached(&self, source: &Source, latest: Option<i64>) -> Option<String> {
        latest.map(|start| self.when((start + source.interval) as f64))
    }

    /// 给页面看的(`/api/status` 的 `health`): 每个市场更新到哪、有没有停更、要不要换协议。没有后台同步时是 null。
    pub fn json(&self) -> Value {
        if self.sources().is_empty() {
            return Value::Null;
        }
        let now = (self.clock)();
        let markets: Vec<Value> = self
            .sources()
            .iter()
            .map(|source| {
                let report = source.syncer.report();
                let trouble = report.trouble.filter(|trouble| now - trouble.since >= trouble.cause.settle());
                json!({
                    "series": source.series,
                    "label": source.label,
                    "interval": source.interval,
                    // 最新一轮收盘的时间(Unix 秒)
                    "latest": report.latest.map(|start| start + source.interval),
                    "trouble": trouble.map(|trouble| json!({
                        "cause": trouble.cause.key(),
                        "since": trouble.since as i64,
                        "reason": trouble.reason,
                        "retryAt": trouble.retry_at.map(|at| at as i64),
                    })),
                    "switch": report.switch.map(|switch| json!({"at": switch.at, "protocol": switch.protocol})),
                })
            })
            .collect();
        json!({"markets": markets})
    }

    /// 这个市场的后台同步现在是不是卡着(停更了、换到了看板读不了的协议): 等也等不来新的。刚启动还没连上的先等几分钟。
    pub fn stuck(&self, series: &str) -> bool {
        let given_up = |trouble: Trouble| trouble.cause != Cause::Unreached || (self.clock)() - trouble.since >= Cause::Api.settle();
        self.sources().iter().any(|source| source.series == series && source.syncer.report().trouble.is_some_and(given_up))
    }

    /// 自检里的一行: (没毛病吗, 说明)。
    pub fn summary(&self) -> Option<(bool, String)> {
        let sources = self.sources();
        if sources.is_empty() {
            return None;
        }
        let now = (self.clock)();
        let (mut newest, mut bad, mut foreign) = (None::<(i64, &Source)>, Vec::new(), Vec::new());
        for source in sources {
            let report = source.syncer.report();
            if let Some(close) = report.latest.map(|start| start + source.interval) {
                if newest.is_none_or(|(best, _)| close > best) {
                    newest = Some((close, source));
                }
            }
            match report.trouble {
                Some(trouble) if trouble.cause == Cause::Protocol => foreign.push(source.label.as_str()),
                Some(trouble) if trouble.cause.alarming() && now - trouble.since >= trouble.cause.settle() => {
                    let reached = self.reached(source, report.latest).unwrap_or_else(|| "还没有数据".into());
                    bad.push(format!("{}(停在 {reached}: {})", source.label, trouble.reason));
                }
                _ => {}
            }
        }
        let latest = newest.map(|(close, source)| format!("最新 {} {}", source.label, self.when(close as f64))).unwrap_or_else(|| "还没有数据".into());
        let mut text = if bad.is_empty() {
            format!("{} 个市场的后台同步都在正常走; {latest}", sources.len())
        } else {
            format!("{} 个市场里有 {} 个停更了: {}; {latest}", sources.len(), bad.len(), list_some(&bad, 3, "; "))
        };
        if !foreign.is_empty() {
            text.push_str(&format!("; {} 已经换到新协议, 这一版读不了", list_some(&foreign, 3, "、")));
        }
        Some((bad.is_empty() && foreign.is_empty(), text))
    }

    /// 后台线程的主循环。
    pub fn run(&self) {
        while !self.signal.pause(LOOK_EVERY) {
            if let Err(detail) = guarded(|| self.look()) {
                (self.log)(&format!("[注意] 看各个市场有没有停更时出错: {detail}"));
            }
        }
    }

    pub fn stop(&self) {
        self.signal.stop();
    }

    /// 看一遍各个市场, 该推的推(测试里直接叫)。返回这次发出去了几条。
    pub fn look(&self) -> usize {
        let now = (self.clock)();
        let reports: Vec<Report> = self.sources().iter().map(|source| source.syncer.report()).collect();
        self.follow(&reports, now) + self.announce_switches(&reports, now)
    }

    /// 停更和恢复。
    fn follow(&self, reports: &[Report], now: f64) -> usize {
        let mut watch = locked(&self.watch);
        for (index, report) in reports.iter().enumerate() {
            let alarming = report.trouble.as_ref().filter(|trouble| trouble.cause.alarming());
            match (alarming, watch.episodes.get_mut(&index)) {
                (Some(trouble), Some(episode)) => {
                    // 刚好了一下又坏了: 还算同一次(从头一次停更的时候算起)
                    let since = trouble.since.min(episode.trouble.since);
                    episode.trouble = Trouble { since, ..trouble.clone() };
                    episode.latest = report.latest;
                    episode.fine_since = None;
                }
                (Some(trouble), None) if now - trouble.since >= ALERT_AFTER => {
                    let source = &self.sources()[index];
                    let reached = self.reached(source, report.latest).unwrap_or_else(|| "开头".into());
                    (self.log)(&format!("[注意] {} 停更满 {} 分钟了, 停在 {reached}: {}", source.label, (ALERT_AFTER / 60.0) as i64, trouble.reason));
                    let episode = Episode { trouble: trouble.clone(), latest: report.latest, told: false, missed: false, fine_since: None };
                    watch.episodes.insert(index, episode);
                }
                (None, Some(episode)) => {
                    episode.fine_since.get_or_insert(now);
                }
                _ => {}
            }
        }
        // 没推过就好了的, 不用说
        watch.episodes.retain(|_, episode| episode.told || episode.missed || episode.fine_since.is_none());
        if watch.episodes.is_empty() || !self.telegram.active() || now < watch.backoff.1 {
            return 0;
        }

        let is_fine = |episode: &Episode| episode.fine_since.is_some_and(|since| now - since >= FINE_AFTER);
        let fresh: Vec<usize> = watch.episodes.iter().filter(|(_, episode)| !episode.told && episode.fine_since.is_none()).map(|(index, _)| *index).collect();
        let gap_over = watch.told_at.is_none_or(|told_at| now - told_at >= ALERT_GAP);
        let (kind, indexes, text) = if !fresh.is_empty() && gap_over {
            ("停更提醒", fresh.clone(), self.stopped_text(&watch, &fresh))
        } else {
            // 都好了一起说; 还有没好的话, 先好的等一等, 等太久了就先说
            let fine: Vec<usize> = watch.episodes.iter().filter(|(_, episode)| is_fine(episode)).map(|(index, _)| *index).collect();
            let waited = fine.iter().filter_map(|index| watch.episodes[index].fine_since).fold(now, f64::min);
            if fine.is_empty() || (fine.len() < watch.episodes.len() && now - waited < ALERT_GAP) {
                return 0;
            }
            ("恢复提醒", fine.clone(), self.recovered_text(&watch, &fine))
        };
        let buttons = self.board_button();
        match self.telegram.send_custom(kind, &text, &buttons, now) {
            Ok(_) => {
                watch.backoff = (0, 0.0);
                if kind == "停更提醒" {
                    watch.told_at = Some(now);
                    for index in indexes {
                        if let Some(episode) = watch.episodes.get_mut(&index) {
                            episode.told = true;
                        }
                    }
                } else {
                    watch.episodes.retain(|index, _| !indexes.contains(index));
                }
                1
            }
            Err(_) => {
                // 发不出去(原因 send_custom 记在运行窗口里了): 隔 1、2、4、8、10 分钟再试; 到时候已经恢复了就只说停过多久
                let tries = watch.backoff.0 + 1;
                watch.backoff = (tries, now + (60.0 * f64::from(1u32 << (tries - 1).min(4))).min(600.0));
                for index in indexes {
                    if let Some(episode) = watch.episodes.get_mut(&index) {
                        episode.missed = true;
                    }
                }
                0
            }
        }
    }

    fn stopped_text(&self, watch: &Watch, indexes: &[usize]) -> String {
        let mut lines = vec!["🚨 <b>看板停更了</b>".to_string(), String::new()];
        // 同一个原因的放在一起
        let mut groups: Vec<(&Trouble, Vec<usize>)> = Vec::new();
        for index in indexes {
            let trouble = &watch.episodes[index].trouble;
            match groups.iter_mut().find(|(known, _)| known.cause == trouble.cause && (known.reason == trouble.reason || trouble.cause == Cause::Api)) {
                Some((_, members)) => members.push(*index),
                None => groups.push((trouble, vec![*index])),
            }
        }
        for (trouble, members) in &groups {
            let places: Vec<String> = members
                .iter()
                .map(|index| {
                    let source = &self.sources()[*index];
                    let reached = self.reached(source, watch.episodes[index].latest).map_or("还没有数据".to_string(), |at| format!("停在 {at}"));
                    format!("• <b>{}</b>: {}", escape_html(&source.label), escape_html(&reached))
                })
                .collect();
            lines.extend(places.iter().take(SHOWN).cloned());
            if places.len() > SHOWN {
                lines.push(format!("• 另外 {} 个市场", places.len() - SHOWN));
            }
            lines.push(format!("原因: {}", escape_html(&trouble.reason)));
            lines.push(String::new());
        }
        let retry = indexes.iter().filter_map(|index| watch.episodes[index].trouble.retry_at).fold(f64::INFINITY, f64::min);
        let again = if retry.is_finite() { format!("看板会自动再试(下一次 {}), ", self.when(retry)) } else { "看板会接着试, ".to_string() };
        lines.push(format!("{again}好了再告诉你。这段时间榜单和各种提醒都停在上面的时间, 先别照着它下单。"));
        lines.join("\n")
    }

    fn recovered_text(&self, watch: &Watch, indexes: &[usize]) -> String {
        let labels: Vec<&str> = indexes.iter().map(|index| self.sources()[*index].label.as_str()).collect();
        let since = indexes.iter().map(|index| watch.episodes[index].trouble.since).fold(f64::INFINITY, f64::min);
        let until = indexes.iter().filter_map(|index| watch.episodes[index].fine_since).fold(since, f64::max);
        let told = indexes.iter().any(|index| watch.episodes[index].told);
        let mut lines = vec![
            "✅ <b>看板恢复更新了</b>".to_string(),
            String::new(),
            format!(
                "{}{}停了 {}({} – {}), 现在接着更新, 缺的轮次会自动补上。",
                escape_html(&list_some(&labels, 4, "、")),
                if labels.len() > 1 { " 一共 ".to_string() + &labels.len().to_string() + " 个市场" } else { " ".into() },
                span_text(until - since),
                self.when(since),
                self.when(until)
            ),
        ];
        if !told {
            // 停更的时候没能发出去(多半是整个网络断了), 这里把原因补上
            lines.push(format!("当时的原因: {}", escape_html(&watch.episodes[&indexes[0]].trouble.reason)));
        }
        lines.join("\n")
    }

    /// 要换到新协议上的市场: 每个市场推一次。
    fn announce_switches(&self, reports: &[Report], now: f64) -> usize {
        if !self.telegram.active() || now < locked(&self.watch).backoff.1 {
            return 0;
        }
        let key = |source: &Source| format!("protocol:{}", source.series);
        let mut fresh = Vec::new();
        for (source, report) in self.sources().iter().zip(reports) {
            if let Some(switch) = &report.switch {
                if !self.telegram.noticed(&key(source)) {
                    fresh.push((source, switch));
                }
            }
        }
        if fresh.is_empty() {
            return 0;
        }
        let mut lines = vec!["⚠️ <b>有市场换到 Predict 的新协议上了</b>".to_string(), String::new()];
        for (source, switch) in fresh.iter().take(SHOWN) {
            let word = if switch.at as f64 > now { "起要换过去" } else { "起已经换过去" };
            lines.push(format!("• <b>{}</b>: {} 开盘的一轮{word}", escape_html(&source.label), escape_html(&self.when(switch.at as f64))));
        }
        if fresh.len() > SHOWN {
            lines.push(format!("• 另外 {} 个市场", fresh.len() - SHOWN));
        }
        lines.push(String::new());
        lines.push(
            "这一版看板读不到新协议上的成交: 从那一轮起, 这些市场不再有新的榜单、对手方和实时成交(以前的数据不受影响)。\
             这不是没人交易, 别照着空的榜单判断。要等看板支持新协议的版本。"
                .to_string(),
        );
        match self.telegram.send_custom("新协议提醒", &lines.join("\n"), &self.board_button(), now) {
            Ok(_) => {
                let keys: Vec<(String, i64)> = fresh.iter().map(|(source, switch)| (key(source), switch.at)).collect();
                self.telegram.note(&keys, now);
                1
            }
            Err(_) => {
                let mut watch = locked(&self.watch);
                let tries = watch.backoff.0 + 1;
                watch.backoff = (tries, now + (60.0 * f64::from(1u32 << (tries - 1).min(4))).min(600.0));
                0
            }
        }
    }

    fn board_button(&self) -> Vec<Vec<(String, String)>> {
        match self.telegram.board_url().map(|base| format!("{base}/")).filter(|url| is_tg_button_url(url)) {
            Some(url) => vec![vec![("打开看板 ↗".to_string(), url)]],
            None => Vec::new(),
        }
    }
}

/// 列出前几个, 多了写"等 N 个"。
pub fn list_some<T: AsRef<str>>(items: &[T], most: usize, between: &str) -> String {
    let shown: Vec<&str> = items.iter().take(most).map(AsRef::as_ref).collect();
    let text = shown.join(between);
    if items.len() > most { format!("{text} 等 {} 个", items.len()) } else { text }
}
