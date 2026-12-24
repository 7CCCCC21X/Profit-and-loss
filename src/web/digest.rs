//! 每天早上的小结: 到点往 Telegram 发一条昨天的 —— 各市场成交额、观察地址的赚亏、平局几轮。
//!
//! - 昨天是看板时区里的前一天。数都来自缓存里已经有的每日汇总(和"全部市场"页那一天的一样), 不另外请求 predict.fun。
//! - 该发的时候昨天还有收了盘没更新到的轮次, 等一等(最多 [`WAIT_FOR_DATA`]); 还没齐就照发, 写明差几轮。
//!   从看板第一次看到该发了算起: 夜里停过、上午才开起来的, 也先等它把昨天缺的补上。
//! - 每个会话单独记着发到哪一天了(和平局的已推送记录在一个文件里, 见 [`TelegramNotifier::digest_done`]): 看板重启不重发;
//!   到点时看板没开着的, [`LATEST`] 以内开起来会补发。
//! - 观察地址的赚亏只写给私聊: 群和频道里别人也看得到, 在设置里勾上才写。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use jiff::civil::Date;
use serde_json::{json, Value};

use crate::clock::{shift_date, Zone};

use super::health::{list_some, Health};
use super::remarks::Remarks;
use super::telegram::{board_round_url, clock_text, escape_html, html_link, SendOutcome, TelegramNotifier, TieScope};
use super::ties::{collect_ties, MarketTies, TieSource, TIE_DAYS};
use super::watch::Watchlist;
use super::{guarded, locked, Clock, Fail, Log, Out, Signal};

/// 多久看一次到点没有(秒)
pub const LOOK_EVERY: f64 = 20.0;
/// 过了点这么久(秒)就不补发了, 等明天的
pub const LATEST: f64 = 6.0 * 3600.0;
/// 该发的时候昨天的数据还没齐, 最多等这么久(秒)
pub const WAIT_FOR_DATA: f64 = 1800.0;
/// 一个会话一天最多试几次。每次只发一遍: 上次可能其实发到了, 只是回答超时
pub const MAX_TRIES: u32 = 5;
/// "现在发一条"两次之间至少隔这么久(秒)
const NOW_COOLDOWN: f64 = 3.0;
/// 成交额最多列几个市场, 其余的合在一起
const MARKETS_SHOWN: usize = 6;
/// 观察地址最多列几个: 比这多时只列赚得最多、亏得最多的各一半
const WATCH_SHOWN: usize = 10;
/// 平局最多列几个市场; 一个市场最多列几段(连着平的算一段)
const TIE_MARKETS_SHOWN: usize = 8;
const TIES_SHOWN: usize = 6;
/// 名字最多写几个字
const NAME_CHARS: usize = 20;

const MICRO: f64 = 1e6;

/// 群和频道第一次收到小结时加的一句(只说一次)
const WATCH_HINT: &str = "观察地址的赚亏没写: 群里别人也看得到。想写的话, 在看板右上角\"设置\"里勾上。";

/// 今天这一条走到哪一步了。
#[derive(Default)]
struct Progress {
    /// 哪一天的(见 [`day_key`])
    key: i64,
    /// 看板第一次看到该发了是什么时候(等数据从这时算起)
    since: Option<f64>,
    /// 没发出去的会话: 试了几次、什么时候再试
    tries: HashMap<usize, (u32, f64)>,
}

pub struct Digest {
    telegram: Arc<TelegramNotifier>,
    health: Arc<Health>,
    sources: Vec<TieSource>,
    watchlist: Arc<Watchlist>,
    remarks: Arc<Remarks>,
    zone: Zone,
    clock: Clock,
    log: Log,
    progress: Mutex<Progress>,
    /// 上一次点"现在发一条"是什么时候
    asked_at: Mutex<Option<f64>>,
    signal: Signal,
}

/// 昨天的一个市场。
struct MarketDay {
    label: String,
    volume: i64,
    pre: i64,
    pre_base: i64,
    /// 收了盘、还没更新到的轮数
    behind: i64,
    /// 还没收盘的轮数(日涨跌这种一轮跨两天的)
    open: i64,
    settled: i64,
}

/// 观察列表里的一个地址昨天在所有市场的合计。
#[derive(Default)]
struct WatchDay {
    pnl: i64,
    rounds: i64,
    wins: i64,
}

/// 写好的各段(HTML)。
#[derive(Default)]
struct Draft {
    head: String,
    volume: Vec<String>,
    watch: Vec<String>,
    ties: Vec<String>,
    notes: Vec<String>,
}

impl Draft {
    /// `with_watch`: 写不写观察地址那一段。
    fn text(&self, with_watch: bool) -> String {
        let watch = if with_watch { self.watch.as_slice() } else { &[] };
        let parts = [std::slice::from_ref(&self.head), &self.volume, watch, &self.ties, &self.notes];
        parts.iter().filter(|part| !part.is_empty()).map(|part| part.join("\n")).collect::<Vec<_>>().join("\n\n")
    }
}

/// 日期写成 20261223(存"发到哪一天了"用)。
fn day_key(day: Date) -> i64 {
    i64::from(day.year()) * 10_000 + i64::from(day.month()) * 100 + i64::from(day.day())
}

/// 整数加千分位: 1234567 -> "1,234,567"。
fn grouped(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('−');
    }
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// 百万分之一 USDT 写成整数: 1,234,567。
fn whole(micros: i64) -> String {
    grouped((micros as f64 / MICRO).round() as i64)
}

/// 赚亏: 带正负号, 不到一千的留一位小数。
fn signed(micros: i64) -> String {
    let tenths = (micros as f64 / MICRO * 10.0).round() as i64;
    let sign = match tenths {
        0 => return "0".into(),
        1.. => "+",
        _ => "−",
    };
    if tenths.abs() >= 10_000 {
        return format!("{sign}{}", grouped((micros as f64 / MICRO).round().abs() as i64));
    }
    format!("{sign}{}.{}", tenths.abs() / 10, tenths.abs() % 10)
}

/// 占比: "37%"; 不到 1% 又不是 0 的写"<1%"。
fn share(part: i64, total: i64) -> String {
    let percent = part as f64 / total as f64 * 100.0;
    if part > 0 && percent < 1.0 { "&lt;1%".into() } else { format!("{percent:.0}%") }
}

fn short(address: &str) -> String {
    let chars: Vec<char> = address.chars().collect();
    if chars.len() <= 12 {
        return address.to_string();
    }
    chars[..6].iter().collect::<String>() + "…" + &chars[chars.len() - 4..].iter().collect::<String>()
}

fn weekday(day: Date) -> &'static str {
    ["周一", "周二", "周三", "周四", "周五", "周六", "周日"][(day.weekday().to_monday_one_offset() - 1) as usize]
}

impl Digest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        telegram: Arc<TelegramNotifier>,
        health: Arc<Health>,
        sources: Vec<TieSource>,
        watchlist: Arc<Watchlist>,
        remarks: Arc<Remarks>,
        zone: Zone,
        clock: Clock,
        log: Log,
    ) -> Digest {
        let progress = Mutex::new(Progress::default());
        Digest { telegram, health, sources, watchlist, remarks, zone, clock, log, progress, asked_at: Mutex::new(None), signal: Signal::new() }
    }

    /// 后台线程的主循环。
    pub fn run(&self) {
        while !self.signal.pause(LOOK_EVERY) {
            if let Err(detail) = guarded(|| self.look()) {
                (self.log)(&format!("[注意] 每天的 Telegram 小结出错: {detail}"));
            }
        }
    }

    pub fn stop(&self) {
        self.signal.stop();
    }

    fn today(&self, now: f64) -> Date {
        self.zone.date_of((now * MICRO) as i64)
    }

    /// 该发了没有: 该发的话, 是什么时候第一次看到的。过了点太久才看到的([`LATEST`])等明天的;
    /// 已经在等数据、在重试的接着做完, 但时间往后改了就重新等。
    fn since(&self, progress: &mut Progress, now: f64, minute: i64) -> Option<f64> {
        let at = self.zone.day_start_plus(self.today(now), minute * 60_000_000)? as f64 / MICRO;
        if now < at || (now > at + LATEST && progress.since.is_none()) {
            progress.since = None;
            return None;
        }
        Some(*progress.since.get_or_insert(now))
    }

    /// 看一眼该不该发, 该发就发(测试里直接叫)。返回这次发出去了几条。
    pub fn look(&self) -> usize {
        let prefs = self.telegram.digest_prefs();
        if !prefs.enabled {
            return 0;
        }
        let now = (self.clock)();
        let Some(day) = shift_date(self.today(now), -1) else {
            return 0;
        };
        let key = day_key(day);
        let mut progress = locked(&self.progress);
        if progress.key != key {
            *progress = Progress { key, ..Progress::default() };
        }
        let Some(since) = self.since(&mut progress, now, prefs.minute) else {
            return 0;
        };
        let left: Vec<usize> = self.telegram.digest_left(key).into_iter().filter(|chat| progress.tries.get(chat).is_none_or(|(_, again)| now >= *again)).collect();
        if left.is_empty() || (now - since < WAIT_FOR_DATA && self.still_coming(day)) {
            return 0;
        }
        let outcomes = match self.compose(day) {
            Ok(Some(draft)) => self.send(&draft, day, &left, prefs.group_watch, now),
            Ok(None) => {
                (self.log)(&format!("昨天({day})一轮结算都没有, 今天的 Telegram 小结不发了"));
                self.telegram.digest_done(&left, key, now);
                return 0;
            }
            Err(fail) => {
                (self.log)(&format!("[注意] {day} 的 Telegram 小结算不出来: {fail}"));
                left.into_iter().map(|chat| (chat, SendOutcome::Transient(String::new()))).collect()
            }
        };
        let mut done = Vec::new();
        let mut sent = 0;
        for (chat, outcome) in outcomes {
            match outcome {
                SendOutcome::Ok => {
                    sent += 1;
                    done.push(chat);
                }
                // Telegram 明确不收的(机器人被移出群、会话不存在), 今天不再试
                SendOutcome::Permanent(_) => done.push(chat),
                SendOutcome::Transient(_) => {
                    let tried = progress.tries.get(&chat).map_or(0, |entry| entry.0) + 1;
                    if tried >= MAX_TRIES {
                        (self.log)(&format!("[注意] {day} 的 Telegram 小结试了 {MAX_TRIES} 次都没发出去, 今天不再试"));
                        done.push(chat);
                    } else {
                        progress.tries.insert(chat, (tried, now + 60.0 * f64::from(1u32 << (tried - 1))));
                    }
                }
            }
        }
        self.telegram.digest_done(&done, key, now);
        sent
    }

    /// 设置里点的"现在发一条": 不管几点, 把昨天的发给每个会话; 不算在"今天发过了"里, 明天早上的照发。
    pub fn send_now(&self) -> Out<Value> {
        let now = (self.clock)();
        let chats = self.telegram.private_chats().len();
        if chats == 0 {
            return Err(Fail::bad("还没配置 Telegram 机器人, 没有地方可以发"));
        }
        {
            let mut asked = locked(&self.asked_at);
            if asked.is_some_and(|last| (0.0..NOW_COOLDOWN).contains(&(now - last))) {
                return Err(Fail::bad("刚发过一条, 请过几秒再试"));
            }
            *asked = Some(now);
        }
        let day = shift_date(self.today(now), -1).ok_or_else(|| Fail::bad("算不出昨天是哪一天"))?;
        let Some(draft) = self.compose(day)? else {
            return Err(Fail::bad(format!("昨天({day})一轮结算都没有, 没有可以发的")));
        };
        let everyone: Vec<usize> = (0..chats).collect();
        let outcomes = self.send(&draft, day, &everyone, self.telegram.digest_prefs().group_watch, now);
        let delivered = outcomes.iter().filter(|(_, outcome)| matches!(outcome, SendOutcome::Ok)).count();
        let warning = outcomes.iter().find_map(|(_, outcome)| outcome.error());
        if delivered == 0 {
            return Err(Fail::bad(format!("小结没发出去: {}", warning.unwrap_or_else(|| "发送失败".into()))));
        }
        Ok(json!({"ok": true, "day": day.to_string(), "delivered": delivered, "total": chats, "warning": warning, "status": self.telegram.status()}))
    }

    /// 发给这几个会话(第几个)。群和频道里不写观察地址, 除非 `group_watch`。
    fn send(&self, draft: &Draft, day: Date, chats: &[usize], group_watch: bool, now: f64) -> Vec<(usize, SendOutcome)> {
        let private = self.telegram.private_chats();
        let (full, plain) = (draft.text(true), draft.text(false));
        let hinted = format!("{plain}\n\n{WATCH_HINT}");
        let items: Vec<(usize, &str)> = chats
            .iter()
            .map(|&chat| {
                let text = if draft.watch.is_empty() || group_watch || private.get(chat) == Some(&true) {
                    &full
                } else if self.telegram.digest_known(chat) {
                    &plain
                } else {
                    &hinted
                };
                (chat, text.as_str())
            })
            .collect();
        let button = self.board_link(&if self.sources.len() > 1 { format!("#/all?end={day}") } else { format!("#/board?end={day}") });
        let buttons: Vec<Vec<(String, String)>> = button.map(|url| vec![("打开昨天的看板 ↗".to_string(), url)]).into_iter().collect();
        self.telegram.send_each("每天小结", &items, &buttons, 1, now)
    }

    fn board_link(&self, hash: &str) -> Option<String> {
        self.telegram.board_url().map(|base| format!("{}/{hash}", base.trim_end_matches('/')))
    }

    /// 昨天有没有收了盘、还会更新到的轮次。停更、换了新协议的市场等不来, 不等它。
    fn still_coming(&self, day: Date) -> bool {
        self.sources.iter().any(|source| {
            let behind = source.engine.day_info(day).map(|info| info.ended as i64 - info.settled - info.missing).unwrap_or(0);
            behind > 0 && !self.health.stuck(&source.engine.series)
        })
    }

    /// 写小结。昨天一轮结算都没有时是 None。
    fn compose(&self, day: Date) -> Out<Option<Draft>> {
        let watched = self.watchlist.get();
        let mut people: HashMap<String, WatchDay> = HashMap::new();
        let wanted: HashSet<String> = watched.iter().filter_map(|item| item["address"].as_str()).map(str::to_ascii_lowercase).collect();
        let (mut markets, mut broken) = (Vec::new(), Vec::new());
        for source in &self.sources {
            let found = match source.engine.day_people(day, true) {
                Ok(Some(found)) => found,
                Ok(None) => continue,
                Err(fail) => {
                    (self.log)(&format!("[注意] 小结里 {} {day} 的汇总读不出来: {fail}", source.label));
                    broken.push(source.label.clone());
                    continue;
                }
            };
            let info = &found.info;
            markets.push(MarketDay {
                label: source.label.clone(),
                volume: found.market.market,
                pre: found.market.pre,
                pre_base: found.market.pre_base,
                behind: (info.ended as i64 - info.settled - info.missing).max(0),
                open: info.total as i64 - info.ended as i64,
                settled: info.settled,
            });
            if wanted.is_empty() {
                continue;
            }
            for row in found.rows.iter() {
                let key = row.address.to_ascii_lowercase();
                if wanted.contains(&key) {
                    let sum = people.entry(key).or_default();
                    sum.pnl += row.pnl;
                    sum.rounds += row.rounds;
                    sum.wins += row.wins;
                }
            }
        }
        if markets.iter().all(|market| market.settled == 0) {
            return Ok(None);
        }
        Ok(Some(Draft {
            head: format!("📅 <b>昨天小结</b> · {} {}", self.date_text(day), weekday(day)),
            volume: self.volume_lines(day, &markets),
            watch: self.watch_lines(day, &watched, &people)?,
            ties: self.tie_lines(day)?,
            notes: note_lines(&markets, &broken),
        }))
    }

    fn date_text(&self, day: Date) -> String {
        format!("{:02}-{:02}", day.month(), day.day())
    }

    /// 和前一天比: 这些市场前一天的数据也都齐才比(不然少的那几轮会算成"跌了")。返回前一天的市场成交额合计。
    fn day_before(&self, day: Date, markets: &[MarketDay]) -> Option<i64> {
        if markets.len() != self.sources.len() || markets.iter().any(|market| market.behind > 0) {
            return None;
        }
        let before = shift_date(day, -1)?;
        let mut total = 0i64;
        for (source, market) in self.sources.iter().zip(markets) {
            // 昨天那轮今天才收盘的市场(日涨跌), 昨天的没算进来, 前一天的也不算
            if market.open > 0 {
                continue;
            }
            let info = source.engine.day_info(before).ok()?;
            if (info.ended as i64) > info.settled + info.missing {
                return None;
            }
            let totals = source.engine.day_totals(before, true).ok()??;
            total = total.saturating_add(totals.volume - totals.maker);
        }
        (total > 0).then_some(total)
    }

    fn volume_lines(&self, day: Date, markets: &[MarketDay]) -> Vec<String> {
        let mut busy: Vec<&MarketDay> = markets.iter().filter(|market| market.volume > 0).collect();
        busy.sort_by_key(|market| std::cmp::Reverse(market.volume));
        let total: i64 = busy.iter().map(|market| market.volume).sum();
        let mut lines = vec![format!("<b>市场成交额</b> {} USDT", whole(total))];
        let (pre, base) = busy.iter().fold((0, 0), |sum, market| (sum.0 + market.pre, sum.1 + market.pre_base));
        let mut extra = Vec::new();
        if base > 0 {
            extra.push(format!("其中盘前 {}({})", whole(pre), share(pre, base)));
        }
        if let Some(before) = self.day_before(day, markets) {
            let times = total as f64 / before as f64;
            extra.push(match ((times - 1.0) * 100.0).round() as i64 {
                0 => "和前天差不多".to_string(),
                200.. => format!("是前天的 {times:.1} 倍"),
                up @ 1.. => format!("比前天 +{up}%"),
                down => format!("比前天 −{}%", -down),
            });
        }
        if !extra.is_empty() {
            lines.push(extra.join(" · "));
        }
        // 只有一个市场时, 上面的合计就是它的
        if busy.len() < 2 {
            return lines;
        }
        // 只多出一个时直接列出来, 不写"其余 1 个市场"
        let shown = if busy.len() == MARKETS_SHOWN + 1 { busy.len() } else { MARKETS_SHOWN };
        for market in busy.iter().take(shown) {
            let pre = if market.pre_base > 0 { format!(" · 盘前 {}", share(market.pre, market.pre_base)) } else { String::new() };
            lines.push(format!("• {} <b>{}</b>{pre}", escape_html(&market.label), whole(market.volume)));
        }
        if busy.len() > shown {
            let rest = &busy[shown..];
            lines.push(format!("• 其余 {} 个市场 {}", rest.len(), whole(rest.iter().map(|market| market.volume).sum())));
        }
        lines
    }

    fn watch_lines(&self, day: Date, watched: &[Value], people: &HashMap<String, WatchDay>) -> Out<Vec<String>> {
        if watched.is_empty() {
            return Ok(Vec::new());
        }
        let addresses: Vec<String> = watched.iter().filter_map(|item| item["address"].as_str().map(str::to_string)).collect();
        let mut played: Vec<(&Value, &str, &WatchDay)> = watched
            .iter()
            .filter_map(|item| {
                let address = item["address"].as_str()?;
                Some((item, address, people.get(&address.to_ascii_lowercase())?))
            })
            .collect();
        if played.is_empty() {
            return Ok(vec![format!("<b>观察地址</b> {} 个昨天都没有成交", addresses.len())]);
        }
        played.sort_by(|a, b| b.2.pnl.cmp(&a.2.pnl).then_with(|| a.1.cmp(b.1)));
        let total: i64 = played.iter().map(|(_, _, sum)| sum.pnl).sum();
        let won = played.iter().filter(|(_, _, sum)| sum.pnl > 0).count();
        let lost = played.iter().filter(|(_, _, sum)| sum.pnl < 0).count();
        let mut lines = vec![
            format!("<b>观察地址</b> 合计 <b>{}</b> USDT", signed(total)),
            format!("{} 个里 {} 个有成交, {won} 赚 {lost} 亏", addresses.len(), played.len()),
        ];
        // 名字和页面上一样: 备注名, 观察列表里旧版本留下的标签, 平台昵称(只用缓存里有的), 都没有就写缩短的地址
        let remarks = self.remarks.get();
        let nicknames = match self.sources.first() {
            Some(source) => source.engine.cache.names_of(&addresses)?,
            None => HashMap::new(),
        };
        let line = |(item, address, sum): &(&Value, &str, &WatchDay)| {
            let key = address.to_ascii_lowercase();
            let label = item["label"].as_str().filter(|label| !label.is_empty());
            let name = remarks.get(&key).map(String::as_str).or(label).or(nicknames.get(&key).map(String::as_str)).filter(|name| !name.is_empty());
            let name = match name {
                Some(name) if name.chars().count() > NAME_CHARS => name.chars().take(NAME_CHARS).collect::<String>() + "…",
                Some(name) => name.to_string(),
                None => short(address),
            };
            let page = if self.sources.len() > 1 { "all" } else { "address" };
            let name = match self.board_link(&format!("#/{page}/{address}?end={day}")) {
                Some(url) => html_link(&url, &name),
                None => escape_html(&name),
            };
            let rate = if sum.rounds > 0 { format!(" · 胜率 {}", share(sum.wins, sum.rounds)) } else { String::new() };
            format!("• {name} <b>{}</b> · {} 轮{rate}", signed(sum.pnl), grouped(sum.rounds))
        };
        // 多出一两个的不折起来: 折起来那一行也要占地方
        if played.len() <= WATCH_SHOWN + 1 {
            lines.extend(played.iter().map(line));
        } else {
            let half = WATCH_SHOWN / 2;
            let middle = &played[half..played.len() - half];
            lines.extend(played[..half].iter().map(line));
            lines.push(format!("… 中间 {} 个合计 {}", middle.len(), signed(middle.iter().map(|(_, _, sum)| sum.pnl).sum())));
            lines.extend(played[played.len() - half..].iter().map(line));
        }
        Ok(lines)
    }

    /// 平局几轮: 和平局提醒看同样的市场(默认只看加密货币: 黄金、个股价格不动时也会平)。
    fn tie_lines(&self, day: Date) -> Out<Vec<String>> {
        let snap = collect_ties(&self.sources, TIE_DAYS)?;
        let Some(at) = snap.dates.iter().position(|date| *date == day) else {
            return Ok(Vec::new());
        };
        let crypto = |market: &&MarketTies| market.group == "crypto";
        let only_crypto = self.telegram.tie_scope() == TieScope::Crypto && snap.markets.iter().any(|market| crypto(&market)) && !snap.markets.iter().all(|market| crypto(&market));
        let markets: Vec<&MarketTies> = snap.markets.iter().filter(|market| !only_crypto || crypto(market)).collect();
        let count: i64 = markets.iter().map(|market| market.days[at][1]).sum();
        let settled: i64 = markets.iter().map(|market| market.days[at][0]).sum();
        if count == 0 {
            return Ok(vec![format!("<b>平局</b> 没有{}", if only_crypto { "(只看加密货币市场)" } else { "" })]);
        }
        let mut lines = vec![format!("<b>平局</b> {count} 轮({}结算了 {} 轮)", if only_crypto { "加密货币市场" } else { "" }, grouped(settled))];
        // 每个市场一行: 平局多的在前; 连着平的合成一段
        let mut found: Vec<(&MarketTies, Vec<(i64, usize)>)> = Vec::new();
        let mut closes: BTreeMap<i64, usize> = BTreeMap::new();
        for market in markets {
            let mut runs: Vec<(i64, usize)> = Vec::new();
            for start in market.ties.iter().map(|tie| tie.start).filter(|start| self.zone.date_of(start * 1_000_000) == day) {
                *closes.entry(start + market.interval).or_default() += 1;
                match runs.last_mut() {
                    Some((first, length)) if *first + *length as i64 * market.interval == start => *length += 1,
                    _ => runs.push((start, 1)),
                }
            }
            if !runs.is_empty() {
                found.push((market, runs));
            }
        }
        let rounds = |runs: &[(i64, usize)]| runs.iter().map(|(_, length)| length).sum::<usize>();
        found.sort_by_key(|(_, runs)| std::cmp::Reverse(rounds(runs)));
        let primary = self.sources.first().map(|source| source.engine.series.as_str());
        let shown = if found.len() == TIE_MARKETS_SHOWN + 1 { found.len() } else { TIE_MARKETS_SHOWN };
        for (market, runs) in found.iter().take(shown) {
            let pieces: Vec<String> = runs
                .iter()
                .take(TIES_SHOWN)
                .map(|&(start, length)| {
                    let time = self.zone.format(start * 1_000_000, "%H:%M");
                    let time = match self.telegram.board_url() {
                        Some(base) => html_link(&board_round_url(base, primary, &market.series, start), &time),
                        None => time,
                    };
                    if length > 1 { format!("{time} 起连着 {length} 轮") } else { time }
                })
                .collect();
            let more = if runs.len() > TIES_SHOWN { " 等" } else { "" };
            lines.push(format!("• {} {} 轮: {}{more}", escape_html(&market.label), rounds(runs), pieces.join("、")));
        }
        if found.len() > shown {
            lines.push(format!("• 其余 {} 个市场 {} 轮", found.len() - shown, found[shown..].iter().map(|(_, runs)| rounds(runs)).sum::<usize>()));
        }
        if closes.values().any(|count| *count > 1) || found.iter().any(|(_, runs)| runs.iter().any(|(_, length)| *length > 1)) {
            lines.push("有连着平的、几个市场同时平的, 多半是价格源断过。".into());
        }
        Ok(lines)
    }

    /// 启动时写进运行窗口的一句。
    pub fn intro(&self) -> String {
        let prefs = self.telegram.digest_prefs();
        let at = clock_text(prefs.minute);
        if prefs.enabled {
            format!("Telegram 每天小结: {at}({})发昨天的(可在网页设置里改时间或关掉)", self.zone.label)
        } else {
            "Telegram 每天小结: 关着(可在网页设置里打开)".into()
        }
    }
}

/// 数据不全、没算进来的写明白。
fn note_lines(markets: &[MarketDay], broken: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    let behind: Vec<String> = markets.iter().filter(|market| market.behind > 0).map(|market| format!("{} {} 轮", market.label, grouped(market.behind))).collect();
    if !behind.is_empty() {
        lines.push(format!("⚠️ 还没更新到: {}。上面的数会偏少。", escape_html(&list_some(&behind, 3, "、"))));
    }
    if !broken.is_empty() {
        lines.push(format!("⚠️ 读不出来、没算进来: {}。", escape_html(&list_some(broken, 3, "、"))));
    }
    let open: Vec<&str> = markets.iter().filter(|market| market.open > 0).map(|market| market.label.as_str()).collect();
    if !open.is_empty() {
        lines.push(format!("昨天开盘、今天才收盘的没算进来: {}。", escape_html(&list_some(&open, 3, "、"))));
    }
    lines
}
