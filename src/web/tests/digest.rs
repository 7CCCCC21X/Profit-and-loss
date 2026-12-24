//! 每天早上的 Telegram 小结: 到点发、每个会话只发一次(重启、改时间都不重发)、数据没齐先等、发不出去再试,
//! 群里不写观察地址, 各段的数和写法, 设置怎么存、接口怎么答。全部用假 Telegram, 不访问网络。

use std::sync::Arc;

use serde_json::{json, Value};

use super::site::*;
use super::telegram::{multi_market_board, settle_in, FakeTelegram, SECRET_TOKEN};
use crate::client::HttpReply;
use crate::rounds::{RoundResult, State};
use crate::web::digest::{Digest, LATEST, LOOK_EVERY, MAX_TRIES, WAIT_FOR_DATA};
use crate::web::engine::Engine;
use crate::web::health::Health;
use crate::web::remarks::Remarks;
use crate::web::telegram::{DigestPatch, TelegramConfig, TelegramNotifier, TieScope};
use crate::web::ties::TieSource;
use crate::web::watch::Watchlist;

const ETH: &str = "eth-updown-5m";
const XAU: &str = "xau-updown-15m";
const DAY: i64 = 86400;
/// 12 月 4 日早上 8 点: 小结写的是 12 月 3 日
const EIGHT: i64 = MIDNIGHT + DAY + 8 * 3600;
/// 编的地址
const LUCKY: &str = "0x1111111111111111111111111111111111111111";
const ABSENT: &str = "0x3333333333333333333333333333333333333333";

/// 一个看板的早上: 同一个目录可以"重启"几次(各开一个新的通知器和小结)。
struct Morning {
    bench: Bench,
    lines: Lines,
    phone: FakeTelegram,
    /// 管哪几个市场: (系列, 名字, 一轮多长)
    markets: Vec<(&'static str, &'static str, i64)>,
}

impl Morning {
    fn new(name: &str) -> Morning {
        Morning { bench: Bench::new(name), lines: Lines::default(), phone: FakeTelegram::ok(), markets: vec![(SERIES, "BTC 5 分钟", 300)] }
    }

    fn with(mut self, series: &'static str, label: &'static str, interval: i64) -> Morning {
        self.markets.push((series, label, interval));
        self
    }

    /// 这一天(从 `midnight` 起)每个市场还没有结果的轮次都记成"没开出来": 数据就算齐了。
    fn finish(&self, midnight: i64) {
        for (series, _, interval) in &self.markets {
            let known = self.bench.cache.settled_since(series, midnight, 1000).unwrap();
            for start in (midnight..midnight + DAY).step_by(*interval as usize).filter(|start| !known.contains(start)) {
                self.bench.cache.save_round(&RoundResult::new(series, start, State::Missing), (midnight + DAY + 60) as f64).unwrap();
            }
        }
    }

    fn at(&self, moment: i64) {
        self.bench.clock.set(moment as f64);
    }

    fn watch(&self) -> Arc<Watchlist> {
        Arc::new(Watchlist::open(Some(&self.bench.dir.0.join("watchlist.json"))).unwrap())
    }

    fn remarks(&self) -> Arc<Remarks> {
        Arc::new(Remarks::open(Some(&self.bench.dir.0.join("remarks.json"))).unwrap())
    }

    /// 看板启动一次。
    fn start(&self, chats: &str) -> (Arc<TelegramNotifier>, Digest) {
        let config = TelegramConfig::from_inputs(Some(SECRET_TOKEN), Some(chats), None, Some("https://tg.test"), Some("https://board.example.com"))
            .unwrap()
            .unwrap()
            .with_settings_path(self.bench.dir.0.join("telegram.json"));
        let poster = Arc::new(self.phone.clone());
        let telegram = Arc::new(TelegramNotifier::new(Some(config), Some(poster), None, shanghai(), SERIES.into(), self.markets.len(), self.lines.log()));
        let sources: Vec<TieSource> = self
            .markets
            .iter()
            .map(|(series, label, interval)| TieSource {
                engine: Arc::new(Engine::new(self.bench.cache.clone(), series, shanghai(), *interval, 0, self.bench.clock.clock())),
                label: label.to_string(),
            })
            .collect();
        // 平局监控的第一遍: 建好基线, 之后推过什么才写得进文件(真的看板启动时也会跑)
        telegram.check_now(&sources).unwrap();
        let health = Arc::new(Health::new(telegram.clone(), shanghai(), self.bench.clock.clock(), self.lines.log()));
        let digest = Digest::new(telegram.clone(), health, sources, self.watch(), self.remarks(), shanghai(), self.bench.clock.clock(), self.lines.log());
        (telegram, digest)
    }

    /// 发给某个会话的正文, 从早到晚。
    fn said(&self, chat: &str) -> Vec<String> {
        self.phone.calls().iter().filter(|call| call.body["chat_id"] == json!(chat)).map(|call| call.body["text"].as_str().unwrap().to_string()).collect()
    }
}

/// 12 月 3 日: BTC 平常的两轮(ME 先赚后亏), 12 月 2 日一轮。都齐。
fn usual(name: &str) -> Morning {
    let morning = Morning::new(name);
    settle(&morning.bench.cache, MIDNIGHT - DAY, &Trade { shares: "50", ..Trade::default() });
    settle(&morning.bench.cache, MIDNIGHT, &Trade::default());
    settle(&morning.bench.cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), second: -600, ..Trade::default() });
    morning.finish(MIDNIGHT - DAY);
    morning.finish(MIDNIGHT);
    morning
}

fn watch(morning: &Morning, items: &[(&str, &str)]) {
    let items: Vec<Value> = items.iter().map(|(address, label)| json!({"address": address, "label": label, "note": ""})).collect();
    morning.watch().save(&Value::from(items), None).unwrap();
}

fn refuse(status: u16) -> Result<HttpReply, String> {
    let body = format!(r#"{{"ok":false,"error_code":{status},"description":"no"}}"#);
    Ok(HttpReply { status, headers: Vec::new(), body: body.into_bytes() })
}

#[test]
fn comes_once_at_the_set_time_and_not_again_after_a_restart() {
    let morning = usual("digest-once");
    let (telegram, digest) = morning.start("12345");
    assert_eq!(telegram.status()["digest"], json!({"enabled": true, "time": "08:00", "groupWatch": false, "groups": 0, "lastDay": null}));
    morning.at(EIGHT - 1);
    assert_eq!(digest.look(), 0, "还没到点");
    morning.at(EIGHT);
    assert_eq!(digest.look(), 1);
    assert_eq!(digest.look(), 0, "一天只发一条");
    assert_eq!(telegram.status()["digest"]["lastDay"], "2026-12-03");
    assert_eq!(telegram.status()["sent"], 1);
    // 重启、改时间都不再发当天的
    let (telegram, digest) = morning.start("12345");
    morning.at(EIGHT + 600);
    assert_eq!(digest.look(), 0, "重启以后不重发");
    telegram.update_digest(DigestPatch { minute: Some(9 * 60), ..Default::default() }).unwrap();
    morning.at(EIGHT + 3600);
    assert_eq!(digest.look(), 0, "改了时间也不重发");
    // 第二天照新的时间发
    morning.finish(MIDNIGHT + DAY);
    settle(&morning.bench.cache, MIDNIGHT + DAY + 300, &Trade::default());
    morning.at(EIGHT + DAY + 3599);
    assert_eq!(digest.look(), 0);
    morning.at(EIGHT + DAY + 3600);
    assert_eq!(digest.look(), 1);
    let said = morning.said("12345");
    assert_eq!(said.len(), 2);
    assert!(said[0].starts_with("📅 <b>昨天小结</b> · 12-03 周四\n"), "{}", said[0]);
    assert!(said[1].starts_with("📅 <b>昨天小结</b> · 12-04 周五\n"), "{}", said[1]);
    // 记录文件里只有会话的指纹
    let saved = std::fs::read_to_string(morning.bench.dir.0.join("telegram_sent.json")).unwrap();
    assert!(saved.contains("digest:c") && saved.contains("20261204"), "{saved}");
    assert!(!saved.contains("12345\"") && !saved.contains(SECRET_TOKEN), "{saved}");
}

#[test]
fn a_late_start_catches_up_but_not_for_long() {
    let morning = usual("digest-late");
    let (_, digest) = morning.start("12345");
    morning.at(EIGHT + LATEST as i64 + 1);
    assert_eq!(digest.look(), 0, "过了 6 小时就不补发了");
    morning.at(EIGHT + LATEST as i64);
    assert_eq!(digest.look(), 1, "6 小时以内开起来会补发");
}

/// 夜里停过、上午才开起来: 昨天缺的那几轮正在补, 从开起来那一刻起等, 不是一开起来就拿缺着的发。
#[test]
fn a_late_start_still_waits_for_what_it_missed() {
    let morning = usual("digest-late-wait");
    let gone = [285, 286, 287].map(|index| MIDNIGHT + index * 300);
    morning.bench.cache.delete_rounds(SERIES, &gone).unwrap();
    let (telegram, digest) = morning.start("12345");
    let opened = EIGHT + LATEST as i64 - 60;
    morning.at(opened);
    assert_eq!(digest.look(), 0, "先等它补上");
    // 等着的时候时间往后改: 不接着等, 到新的时间再说
    telegram.update_digest(DigestPatch { minute: Some(20 * 60), ..Default::default() }).unwrap();
    morning.at(opened + 20);
    assert_eq!(digest.look(), 0);
    telegram.update_digest(DigestPatch { minute: Some(8 * 60), ..Default::default() }).unwrap();
    morning.at(opened + 40);
    assert_eq!(digest.look(), 0, "改回来: 从现在起等");
    // 过了"6 小时以内"的界线照样等到底
    morning.at(opened + 300);
    assert_eq!(digest.look(), 0);
    morning.finish(MIDNIGHT);
    morning.at(opened + 320);
    assert_eq!(digest.look(), 1, "补齐了就发");
    let said = morning.said("12345").remove(0);
    assert!(!said.contains("还没更新到"), "{said}");
}

#[test]
fn waits_for_yesterdays_last_rounds_then_says_what_is_missing() {
    let morning = Morning::new("digest-wait");
    settle(&morning.bench.cache, MIDNIGHT, &Trade::default());
    morning.finish(MIDNIGHT);
    // 三轮收了盘, 结果还没拉到
    morning.bench.cache.delete_rounds(SERIES, &[285, 286, 287].map(|index| MIDNIGHT + index * 300)).unwrap();
    let (_, digest) = morning.start("12345");
    morning.at(EIGHT);
    assert_eq!(digest.look(), 0, "先等数据");
    morning.at(EIGHT + WAIT_FOR_DATA as i64 - 1);
    assert_eq!(digest.look(), 0);
    morning.at(EIGHT + WAIT_FOR_DATA as i64);
    assert_eq!(digest.look(), 1, "等了半小时还没齐, 照发");
    let said = morning.said("12345").remove(0);
    assert!(said.ends_with("⚠️ 还没更新到: BTC 5 分钟 3 轮。上面的数会偏少。"), "{said}");
    assert!(!said.contains("前天"), "数据没齐不和前一天比: {said}");
}

#[test]
fn a_day_without_any_round_sends_nothing() {
    let morning = Morning::new("digest-empty");
    morning.finish(MIDNIGHT);
    let (telegram, digest) = morning.start("12345");
    morning.at(EIGHT);
    assert_eq!(digest.look(), 0);
    assert!(morning.phone.calls().is_empty());
    assert!(morning.lines.joined().contains("昨天(2026-12-03)一轮结算都没有"), "{}", morning.lines.joined());
    assert!(telegram.digest_left(20_261_203).is_empty(), "今天不用再看");
    let err = digest.send_now().unwrap_err();
    assert_eq!(err.to_string(), "昨天(2026-12-03)一轮结算都没有, 没有可以发的");
}

#[test]
fn only_the_chat_that_failed_is_tried_again() {
    let morning = usual("digest-retry");
    let (telegram, digest) = morning.start("12345,67890");
    morning.at(EIGHT);
    morning.phone.push_reply(refuse(500));
    assert_eq!(digest.look(), 1, "一个会话没收到, 另一个收到了");
    assert_eq!(morning.phone.calls().len(), 2, "每次只发一遍, 不连着重试");
    morning.at(EIGHT + 59);
    assert_eq!(digest.look(), 0);
    morning.at(EIGHT + 60);
    morning.phone.push_reply(refuse(502));
    assert_eq!(digest.look(), 0);
    // 之后隔 2、4、8 分钟: 一共试 5 次
    let mut moment = EIGHT + 60;
    for (index, wait) in [120, 240, 480].into_iter().enumerate() {
        morning.at(moment + wait - 1);
        assert_eq!(digest.look(), 0);
        assert_eq!(morning.phone.calls().len(), 3 + index, "还没到再试的时候");
        moment += wait;
        morning.at(moment);
        morning.phone.push_reply(refuse(500));
        assert_eq!(digest.look(), 0);
    }
    assert_eq!(morning.said("12345").len() + morning.said("67890").len(), 1 + MAX_TRIES as usize);
    assert!(morning.lines.joined().contains("试了 5 次都没发出去, 今天不再试"), "{}", morning.lines.joined());
    morning.at(moment + 7200);
    assert_eq!(digest.look(), 0);
    assert_eq!(morning.phone.calls().len(), 6);
    assert!(telegram.status()["lastError"].as_str().unwrap().contains("500"));
}

#[test]
fn a_chat_that_refuses_is_left_alone_until_tomorrow() {
    let morning = usual("digest-refused");
    let (_, digest) = morning.start("12345");
    morning.at(EIGHT);
    morning.phone.push_reply(refuse(403));
    assert_eq!(digest.look(), 0);
    morning.at(EIGHT + 3600);
    assert_eq!(digest.look(), 0);
    assert_eq!(morning.phone.calls().len(), 1);
}

#[test]
fn watched_addresses_are_not_written_into_groups() {
    let morning = usual("digest-groups");
    watch(&morning, &[(ME, "")]);
    morning.remarks().change(&json!({ME: "我自己"})).unwrap();
    let (telegram, digest) = morning.start("12345,-10099,@my_channel");
    assert_eq!(telegram.status()["digest"]["groups"], 2);
    morning.at(EIGHT);
    assert_eq!(digest.look(), 3);
    assert!(morning.said("12345")[0].contains("<b>观察地址</b>") && morning.said("12345")[0].contains("我自己"), "{}", morning.said("12345")[0]);
    for chat in ["-10099", "@my_channel"] {
        let said = morning.said(chat).remove(0);
        assert!(!said.contains("我自己") && !said.contains("<b>观察地址</b>") && !said.to_lowercase().contains(&ME.to_lowercase()), "{said}");
        assert!(said.ends_with("观察地址的赚亏没写: 群里别人也看得到。想写的话, 在看板右上角\"设置\"里勾上。"), "{said}");
        assert!(said.contains("<b>市场成交额</b>"), "{said}");
    }
    // 那一句只说一次; 勾上以后群里也写
    settle(&morning.bench.cache, MIDNIGHT + DAY + 300, &Trade::default());
    morning.finish(MIDNIGHT + DAY);
    morning.at(EIGHT + DAY);
    assert_eq!(digest.look(), 3);
    assert!(!morning.said("-10099")[1].contains("观察地址"), "{}", morning.said("-10099")[1]);
    telegram.update_digest(DigestPatch { group_watch: Some(true), ..Default::default() }).unwrap();
    morning.at(EIGHT + DAY + 60);
    digest.send_now().unwrap();
    assert!(morning.said("-10099")[2].contains("我自己"), "{}", morning.said("-10099")[2]);
}

#[test]
fn writes_volume_people_and_ties() {
    let morning = Morning::new("digest-text").with(ETH, "ETH 5 分钟", 300).with(XAU, "黄金 15 分钟", 900);
    let cache = &morning.bench.cache;
    // 前天: 一轮 2000 份 @0.5 = 1,000
    settle(cache, MIDNIGHT - DAY, &Trade { shares: "2000", ..Trade::default() });
    // 昨天: BTC 两轮(其中一轮是开盘前成交的), LUCKY 大赚一轮, 三轮连着平; ETH 平一轮, 和 BTC 的第一轮平局同时收盘; 黄金平一轮
    settle(cache, MIDNIGHT, &Trade::default());
    settle(cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), second: -600, ..Trade::default() });
    settle(cache, MIDNIGHT + 600, &Trade { buyer: LUCKY, shares: "8000", price: "0.25", ..Trade::default() });
    for index in [120, 121, 122, 130] {
        settle_in(cache, SERIES, 300, MIDNIGHT + index * 300, "tie", 100.0, 100.0);
    }
    settle_in(cache, ETH, 300, MIDNIGHT + 120 * 300, "tie", 100.0, 100.0);
    settle_in(cache, XAU, 900, MIDNIGHT + 48 * 900, "tie", 100.0, 100.0);
    morning.finish(MIDNIGHT - DAY);
    morning.finish(MIDNIGHT);
    watch(&morning, &[(ME, "旧标签"), (LUCKY, ""), (ABSENT, ""), (OTHER, "对手 <b>")]);
    morning.remarks().change(&json!({ME: "我自己"})).unwrap();
    cache.save_names(&[(LUCKY, "nick&name"), (ME, "平台昵称")], EIGHT as f64).unwrap();
    let (_, digest) = morning.start("12345");
    morning.at(EIGHT);
    assert_eq!(digest.look(), 1);
    let said = morning.said("12345").remove(0);
    let all = "https://board.example.com/#/all";
    let round = "https://board.example.com/#/round";
    let expected = [
        "📅 <b>昨天小结</b> · 12-03 周四",
        "",
        "<b>市场成交额</b> 2,400 USDT",
        "其中盘前 50(2%) · 比前天 +140%",
        "• BTC 5 分钟 <b>2,300</b> · 盘前 2%",
        "• ETH 5 分钟 <b>50</b> · 盘前 0%",
        "• 黄金 15 分钟 <b>50</b> · 盘前 0%",
        "",
        "<b>观察地址</b> 合计 <b>−126.0</b> USDT",
        "4 个里 3 个有成交, 1 赚 2 亏",
        // 名字: 平台昵称(没有别的时), 备注名(盖过标签和昵称), 旧标签; 里面的 & < 都转写
        &format!("• <a href=\"{all}/{LUCKY}?end=2026-12-03\">nick&amp;name</a> <b>+5,840</b> · 1 轮 · 胜率 100%"),
        &format!("• <a href=\"{all}/{ME}?end=2026-12-03\">我自己</a> <b>−8.0</b> · 8 轮 · 胜率 12%"),
        &format!("• <a href=\"{all}/{OTHER}?end=2026-12-03\">对手 &lt;b&gt;</a> <b>−5,958</b> · 9 轮 · 胜率 78%"),
        "",
        // 只数加密货币的(和平局提醒的默认范围一样), 黄金那轮不算
        "<b>平局</b> 5 轮(加密货币市场结算了 8 轮)",
        &format!(
            "• BTC 5 分钟 4 轮: <a href=\"{round}/{}\">10:00</a> 起连着 3 轮、<a href=\"{round}/{}\">10:50</a>",
            MIDNIGHT + 36000,
            MIDNIGHT + 39000
        ),
        &format!("• ETH 5 分钟 1 轮: <a href=\"https://board.example.com/?market=eth-updown-5m#/round/{}\">10:00</a>", MIDNIGHT + 36000),
        "有连着平的、几个市场同时平的, 多半是价格源断过。",
    ];
    assert_eq!(said, expected.join("\n"));
    let call = &morning.phone.calls()[0];
    assert_eq!(call.body["parse_mode"], "HTML");
    assert_eq!(call.body["reply_markup"]["inline_keyboard"][0][0], json!({"text": "打开昨天的看板 ↗", "url": "https://board.example.com/#/all?end=2026-12-03"}));
}

/// 很多地址、很多市场时只列要紧的, 一条消息不超过 Telegram 的 4096 字。
#[test]
fn long_lists_are_folded() {
    const MARKETS: [(&str, &str); 9] = [
        ("eth-updown-5m", "ETH 5 分钟"),
        ("bnb-updown-5m", "BNB 5 分钟"),
        ("sol-updown-5m", "SOL 5 分钟"),
        ("doge-updown-5m", "DOGE 5 分钟"),
        ("xrp-updown-5m", "XRP 5 分钟"),
        ("ada-updown-5m", "ADA 5 分钟"),
        ("ltc-updown-5m", "LTC 5 分钟"),
        ("trx-updown-5m", "TRX 5 分钟"),
        ("sui-updown-5m", "SUI 5 分钟"),
    ];
    let mut morning = Morning::new("digest-long");
    for (series, label) in MARKETS {
        morning = morning.with(series, label, 300);
    }
    // 14 个地址, 第 n 个在第 n 轮买 100n 份 @0.5: 双数轮赢、单数轮输
    let people: Vec<&'static str> = (1..=14).map(|n| &*Box::leak(format!("0x{:040x}", n * 0x1111).into_boxed_str())).collect();
    for (index, buyer) in people.iter().enumerate() {
        let shares: &'static str = Box::leak(((index + 1) * 100).to_string().into_boxed_str());
        let winner = Some(if index % 2 == 1 { "Up" } else { "Down" });
        settle(&morning.bench.cache, MIDNIGHT + index as i64 * 300, &Trade { buyer, shares, winner, ..Trade::default() });
    }
    // 每个市场隔一轮平一次, 平 8 次
    let series: Vec<&'static str> = morning.markets.iter().map(|market| market.0).collect();
    for series in series {
        for index in (100..116).step_by(2) {
            settle_in(&morning.bench.cache, series, 300, MIDNIGHT + index * 300, "tie", 1.0, 1.0);
        }
    }
    morning.finish(MIDNIGHT);
    watch(&morning, &people.iter().map(|address| (*address, "名字特别特别特别特别特别特别特别特别长的一个地址")).collect::<Vec<_>>());
    let (telegram, digest) = morning.start("12345");
    // 平局按平局提醒选的范围列: 这里选"全部市场"(默认只看加密货币市场, 认得的是 BTC / ETH / BNB)
    telegram.update(None, Some(TieScope::All)).unwrap();
    morning.at(EIGHT);
    assert_eq!(digest.look(), 1);
    let said = morning.said("12345").remove(0);
    let lines: Vec<&str> = said.lines().collect();
    let has = |piece: &str| assert!(lines.iter().any(|line| line.contains(piece)), "没有 {piece}:\n{said}");
    has("• 其余 4 个市场 1,600");
    has("14 个里 14 个有成交, 7 赚 7 亏");
    has("… 中间 4 个合计");
    has(">名字特别特别特别特别特别特别特别特别长的…</a>");
    has("• 其余 2 个市场 16 轮");
    assert_eq!(lines.iter().filter(|line| line.contains(" · 胜率 ")).count(), 10, "{said}");
    assert_eq!(lines.iter().filter(|line| line.contains("8 轮: ") && line.ends_with(" 等")).count(), 8, "{said}");
    // 赚得最多的在最上面, 亏得最多的在最下面; 列出来的加上折起来的正好是合计
    let shown: Vec<f64> = lines.iter().filter(|line| line.contains(" · 胜率 ")).map(|line| number(line.split("<b>").nth(1).unwrap())).collect();
    assert!(shown.windows(2).all(|pair| pair[0] >= pair[1]), "{shown:?}");
    let folded = number(lines.iter().find(|line| line.starts_with("… 中间")).unwrap().rsplit(' ').next().unwrap());
    let total = number(lines.iter().find(|line| line.starts_with("<b>观察地址</b>")).unwrap().split("<b>").nth(2).unwrap());
    assert!((shown.iter().sum::<f64>() + folded - total).abs() < 6.0, "{shown:?} + {folded} != {total}");
    // Telegram 按去掉标签以后的字数算, 最多 4096
    let mut plain = String::new();
    let mut inside = false;
    for letter in said.chars() {
        match letter {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => plain.push(letter),
            _ => {}
        }
    }
    assert!(plain.chars().count() < 1500, "{}", plain.chars().count());
}

/// "+5,840</b> · …" -> 5840.0
fn number(text: &str) -> f64 {
    let digits: String = text.split('<').next().unwrap().chars().filter(|letter| *letter != ',').map(|letter| if letter == '−' { '-' } else { letter }).collect();
    digits.parse().unwrap_or_else(|_| panic!("不是数: {text}"))
}

#[test]
fn defaults_follow_the_tie_switch_until_set() {
    let morning = usual("digest-prefs");
    let path = morning.bench.dir.0.join("telegram.json");
    // 1.17 以前存的设置里没有 digest: 平局提醒开着的, 小结也开; 暂停了推送的, 小结也不自己开始发
    std::fs::write(&path, r#"{"enabled": true, "scope": "all"}"#).unwrap();
    assert_eq!(morning.start("12345").0.status()["digest"]["enabled"], true);
    std::fs::write(&path, r#"{"enabled": false, "scope": "all"}"#).unwrap();
    let (telegram, digest) = morning.start("12345");
    assert_eq!(telegram.status()["digest"]["enabled"], false);
    morning.at(EIGHT);
    assert_eq!(digest.look(), 0);
    // 单独打开: 平局提醒还停着, 小结照发, 重启也不重发
    telegram.update_digest(DigestPatch { enabled: Some(true), ..Default::default() }).unwrap();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved, json!({"enabled": false, "scope": "all", "digest": {"enabled": true, "time": "08:00", "groupWatch": false}}));
    assert_eq!(digest.look(), 1);
    let (telegram, digest) = morning.start("12345");
    assert_eq!(telegram.status()["enabled"], false);
    assert_eq!(telegram.status()["digest"]["enabled"], true);
    assert_eq!(digest.look(), 0, "平局提醒暂停着, 发过的记录照样存得下来");
    // 改平局提醒的开关、范围不动小结的设置
    telegram.update(Some(true), Some(TieScope::Crypto)).unwrap();
    telegram.update_digest(DigestPatch { enabled: Some(false), minute: Some(7 * 60 + 30), ..Default::default() }).unwrap();
    telegram.update(None, Some(TieScope::All)).unwrap();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved, json!({"enabled": true, "scope": "all", "digest": {"enabled": false, "time": "07:30", "groupWatch": false}}));
    assert!(digest.intro().contains("关着"));
    // 写坏了的: 当作读不出来(运行窗口里写明), 用默认的
    std::fs::write(&path, r#"{"enabled": true, "scope": "all", "digest": {"time": "8点"}}"#).unwrap();
    let (telegram, digest) = morning.start("12345");
    assert_eq!(telegram.status()["digest"]["time"], "08:00");
    assert!(morning.lines.joined().contains("Telegram 设置文件"), "{}", morning.lines.joined());
    assert_eq!(digest.intro(), "Telegram 每天小结: 08:00(Asia/Shanghai)发昨天的(可在网页设置里改时间或关掉)");
}

#[test]
fn the_page_can_change_it_and_send_one_right_away() {
    let phone = FakeTelegram::ok();
    let board = multi_market_board("digest-api", "12345,-10099", "crypto", phone.clone());
    let status = board.get_json("/api/telegram");
    assert_eq!(status["digest"], json!({"enabled": true, "time": "08:00", "groupWatch": false, "groups": 1, "lastDay": null}));
    assert_eq!(board.get_json("/api/meta")["telegram"]["digest"], status["digest"]);
    let set = |patch: Value| board.post_json("/api/telegram", &json!({"digest": patch}))["digest"].clone();
    assert_eq!(set(json!({"time": "21:05"}))["time"], "21:05");
    assert_eq!(set(json!({"enabled": false})), json!({"enabled": false, "time": "21:05", "groupWatch": false, "groups": 1, "lastDay": null}));
    assert_eq!(set(json!({"groupWatch": true, "enabled": true}))["groupWatch"], true);
    for (patch, wrong) in [
        (json!({"time": "24:00"}), "digest.time 应当是 08:00 这样的时间(00:00 ~ 23:59)"),
        (json!({"time": "8:00"}), "digest.time 应当是 08:00 这样的时间(00:00 ~ 23:59)"),
        (json!({"time": 8}), "digest.time 应当是 08:00 这样的时间(00:00 ~ 23:59)"),
        (json!({"enabled": "yes"}), "digest.enabled 应当是 true 或 false"),
        (json!([1]), "digest 应当是一个对象"),
    ] {
        assert_eq!(board.post("/api/telegram", &json!({"digest": patch})).expect(400)["error"], wrong);
    }
    // 现在发一条: 昨天没有数据的时候说清楚; 有数据就发, 不影响明天早上那条
    let told = board.post("/api/telegram", &json!({"action": "digest"})).expect(400);
    assert_eq!(told["error"], "昨天(2026-12-02)一轮结算都没有, 没有可以发的");
    board.bench.clock.set((MIDNIGHT + DAY + 3600) as f64);
    let sent = board.post_json("/api/telegram", &json!({"action": "digest"}));
    assert_eq!((sent["day"].clone(), sent["delivered"].clone(), sent["total"].clone()), (json!("2026-12-03"), json!(2), json!(2)));
    assert_eq!(sent["status"]["digest"]["lastDay"], Value::Null, "手动发的不算当天那条");
    assert_eq!(board.post("/api/telegram", &json!({"action": "digest"})).expect(400)["error"], "刚发过一条, 请过几秒再试");
    let shown = sent.to_string();
    assert!(!shown.contains("-10099") && !shown.contains(SECRET_TOKEN), "{shown}");
    assert_eq!(phone.calls().len(), 2);
    // 发不出去时说原因
    board.bench.clock.set((MIDNIGHT + DAY + 3700) as f64);
    phone.push_reply(refuse(403));
    phone.push_reply(refuse(403));
    let failed = board.post("/api/telegram", &json!({"action": "digest"})).expect(400);
    assert_eq!(failed["error"], "小结没发出去: Telegram 拒绝(403): no");
}

#[test]
fn the_look_is_frequent_enough() {
    const { assert!(LOOK_EVERY <= 30.0) };
}
