//! 全站异常盈利钱包检测、10 滚动窗口统计、15 维自动策略分析、持续追踪、HTTP 接口与历史回测测试。
//! 全部使用虚构钱包地址与本地模拟数据, 不访问外网, 不针对任何真实地址硬编码。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::anomaly_backtest::{replay_entries, replay_from_cache};
use crate::cache::Cache;
use crate::cli::Common;
use crate::client::HttpReply;
use crate::rounds::{fetch_round_with_signals, RoundSignal};
use crate::web::anomaly::{
    RoundMarket, WalletRoundParts,
    compute_metrics, evaluate_wallet, evaluate_wallet_with_history, intern_str, AnomalySettings, WalletRound, WINDOWS,
};
use crate::web::app::MarketParts;
use crate::web::assets::Assets;
use crate::web::engine::Engine;
use crate::web::flags::Poster;
use crate::web::lab::Lab;
use crate::web::telegram::TelegramConfig;

use super::site::*;

const ETH_5M: &str = "eth-updown-5m";
const NVDA_15M: &str = "nvda-updown-15m";
const SECRET_TOKEN: &str = "987654321:AAFakeAnomalyBotTokenForUnitTests";
const W_ALPHA: &str = "0x111111111111111111111111111111111111aaaa";
const W_GAMMA: &str = "0x333333333333333333333333333333333333cccc";
const MICRO: i64 = 1_000_000;

#[derive(Clone, Default)]
struct FakeTg {
    calls: Arc<Mutex<Vec<Value>>>,
    replies: Arc<Mutex<VecDeque<Result<HttpReply, String>>>>,
}

impl FakeTg {
    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
}

impl Poster for FakeTg {
    fn post(&self, _url: &str, body: &[u8], _headers: &[(&str, &str)], _timeout: f64) -> Result<HttpReply, String> {
        let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        self.calls.lock().unwrap().push(parsed);
        if let Some(next) = self.replies.lock().unwrap().pop_front() {
            return next;
        }
        Ok(HttpReply { status: 200, headers: Vec::new(), body: br#"{"ok":true,"result":{"message_id":7}}"#.to_vec() })
    }
}

/// 构造一轮合成 WalletRound(纯内存规则与回测测试用)。
#[allow(clippy::too_many_arguments)]
fn mk_round(
    series: &str,
    asset: &str,
    label: &str,
    interval: i64,
    start: i64,
    pnl_u: f64,
    invested_u: f64,
    avg_price: f64,
    maker_ratio: f64,
    t_first: i64,
    signal: Option<RoundSignal>,
) -> WalletRound {
    let pnl = (pnl_u * MICRO as f64).round() as i64;
    let invested = (invested_u * MICRO as f64).round() as i64;
    let shares = ((invested_u / avg_price.max(0.01)) * MICRO as f64).round() as i64;
    let maker_volume = (invested as f64 * maker_ratio).round() as i64;
    WalletRound::new(Arc::new(RoundMarket { series: intern_str(series), asset: intern_str(asset), label: intern_str(label), interval }), WalletRoundParts {
        start,
        win: Some(if pnl >= 0 { 0 } else { 1 }),
        pnl,
        maker_volume,
        fills: 2,
        taker_fills: if maker_ratio < 0.5 { 2 } else { 0 },
        buy_a: invested,
        buy_shares_a: shares,
        sell_a: 0,
        sell_shares_a: 0,
        buy_b: 0,
        buy_shares_b: 0,
        sell_b: 0,
        sell_shares_b: 0,
        t_first,
        t_last: t_first + 5,
        buy_pre: if t_first < 0 { invested } else { 0 },
        signal,
    })
}

/// 把一轮带自定义盈亏与买价的真实成交写入 SQLite(连同 anomaly_signals), 走完整生产链路。
#[allow(clippy::too_many_arguments)]
fn seed_settled_round(
    cache: &Cache,
    series: &str,
    interval: i64,
    start: i64,
    buyer_addr: &'static str,
    price: &'static str,
    shares: &'static str,
    winner: &'static str,
    at_offset: i64,
) {
    let trade = Trade {
        buyer: buyer_addr,
        price,
        shares,
        winner: Some(winner),
        second: at_offset,
        ..Trade::default()
    };
    let api = FakeApi::new().round(start, round_events(start, &trade));
    let (mut result, signals) = fetch_round_with_signals(&api, SERIES, start, &rate(), None, interval).unwrap();
    result.series = series.into();
    cache.save_round(&result, (start + interval + 10) as f64).unwrap();
    cache.save_round_signals(series, start, &signals).unwrap();
}

fn anomaly_board(name: &str, poster: Option<FakeTg>) -> Board {
    let mut kit = Kit::new(name);
    let common_for = |series: &str| Common {
        series: Some(series.into()),
        cache_dir: Some(kit.bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), ETH_5M, shanghai(), 300, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common_for(ETH_5M), false, kit.lines.log())),
        rebate_rate: rate(),
    });
    kit.parts.more.push(MarketParts {
        engine: Arc::new(Engine::new(kit.bench.cache.clone(), NVDA_15M, shanghai(), 900, 0, kit.bench.clock.clock())),
        lab: Arc::new(Lab::new(common_for(NVDA_15M), false, kit.lines.log())),
        rebate_rate: rate(),
    });
    if let Some(p) = poster {
        kit.parts.telegram = TelegramConfig::from_inputs(
            Some(SECRET_TOKEN),
            Some("-100555666"),
            Some("all"),
            Some("https://tg.test"),
            Some("https://board.test"),
        )
        .unwrap();
        kit.parts.tg_poster = Some(Arc::new(p));
    }
    kit.open()
}

#[test]
fn tier_rules_independent_open_times_and_ex_top_open_guard() {
    let cfg = AnomalySettings::default();
    let now = 1_765_960_000;

    // 1) 同一开盘时间跨 6 个标的(=6 场, 但仅 1 个独立开盘时间): 不应触发一级(要求独立开盘≥4)
    let same_open: Vec<WalletRound> = ["btc-updown-5m", "eth-updown-5m", "bnb-updown-5m", "nvda-updown-15m", "xau-updown-15m", "spy-updown-15m"]
        .iter()
        .map(|s| mk_round(s, "A", s, 300, now - 600, 150.0, 400.0, 0.45, 0.0, 20, None))
        .collect();
    let refs: Vec<&WalletRound> = same_open.iter().collect();
    let m = compute_metrics(&refs, &cfg);
    assert_eq!(m.rounds, 6);
    assert_eq!(m.open_times, 1);
    let ev = evaluate_wallet(&refs, None, now, &cfg);
    assert_eq!(ev.level, 0, "独立开盘不足 4 个不应触发一级: {:?}", ev.rules);

    // 2) 6 场 6 独立开盘, 总净利 +600U ROI 30%, 但 1 场暴赚 +800U、其余 5 场共亏 -200U -> 剔除最高开盘组后净利 -200U <= 0
    let mut jackpot = vec![mk_round(SERIES, "BTC", "BTC 5m", 300, now - 3000, 800.0, 1000.0, 0.45, 0.0, 20, None)];
    for i in 1..6 {
        jackpot.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 3000 + i * 300, -40.0, 200.0, 0.48, 0.0, 20, None));
    }
    let jrefs: Vec<&WalletRound> = jackpot.iter().collect();
    let jm = compute_metrics(&jrefs, &cfg);
    assert_eq!(jm.ex_top_open_pnl, -200 * MICRO);
    let jev = evaluate_wallet(&jrefs, None, now, &cfg);
    assert_eq!(jev.level, 0, "剔除最高开盘组后 <= 0 不应触发一级");
    let mut relaxed = cfg.clone();
    relaxed.require_ex_top_open = false;
    assert_eq!(evaluate_wallet(&jrefs, None, now, &relaxed).level, 1);

    // 3) 正常分散的一级 / 二级 / 三级达标验证
    let mut t1 = Vec::new();
    for i in 0..6 {
        t1.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 3000 + i * 300, 100.0, 400.0, 0.48, 0.0, 25, None));
    }
    let t1_refs: Vec<&WalletRound> = t1.iter().collect();
    let ev1 = evaluate_wallet(&t1_refs, None, now, &cfg);
    assert_eq!(ev1.level, 1);
    assert!(ev1.rules.iter().any(|r| r.code == "tier1"));

    let mut t2 = Vec::new();
    for i in 0..12 {
        t2.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 18000 + i * 1200, 140.0, 800.0, 0.48, 0.0, 25, None));
    }
    let t2_refs: Vec<&WalletRound> = t2.iter().collect();
    let ev2 = evaluate_wallet(&t2_refs, None, now, &cfg);
    assert_eq!(ev2.level, 2);
    assert!(ev2.rules.iter().any(|r| r.code == "tier2"));

    let mut t3 = Vec::new();
    for i in 0..20 {
        t3.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 72000 + i * 3000, 170.0, 1000.0, 0.48, 0.0, 25, None));
    }
    let t3_refs: Vec<&WalletRound> = t3.iter().collect();
    let ev3 = evaluate_wallet(&t3_refs, None, now, &cfg);
    assert_eq!(ev3.level, 3);
    assert!(ev3.rules.iter().any(|r| r.code == "tier3"));
}

#[test]
fn all_six_special_strategies_and_old_account_baseline_work() {
    let cfg = AnomalySettings::default();
    let now = 1_765_980_000;

    // 1. 新钱包暴利(<=72h, >=5场, >=500U, ROI>=25%)
    let nw_rounds: Vec<WalletRound> = (0..5)
        .map(|i| mk_round(SERIES, "BTC", "BTC 5m", 300, now - 5 * 3600 + i * 1800, 120.0, 400.0, 0.48, 0.0, 80, None))
        .collect();
    let nw_refs: Vec<&WalletRound> = nw_rounds.iter().collect();
    let ev_new = evaluate_wallet(&nw_refs, Some((now - 24 * 3600) * 1000), now, &cfg);
    assert!(ev_new.rules.iter().any(|r| r.code == "new_wallet_surge"), "{:?}", ev_new.rules);
    let ev_old = evaluate_wallet(&nw_refs, Some((now - 100 * 3600) * 1000), now, &cfg);
    assert!(!ev_old.rules.iter().any(|r| r.code == "new_wallet_surge"));

    // 2. 低价反转异常盈利(<50c, 开盘60s内主动买入, >=5场, 胜率>=75%, >=800U)
    let lr_sig = RoundSignal {
        early60_rev_a_usd: 400 * MICRO,
        early60_rev_a_shares: 1000 * MICRO, // 40c
        taker_fills: 2,
        ..Default::default()
    };
    let mut lr_rounds: Vec<WalletRound> = (0..4)
        .map(|i| mk_round(SERIES, "BTC", "BTC 5m", 300, now - 10 * 3600 + i * 3600, 260.0, 400.0, 0.40, 0.0, 25, Some(lr_sig.clone())))
        .collect();
    lr_rounds.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 2 * 3600, -100.0, 400.0, 0.40, 0.0, 25, Some(lr_sig)));
    let lr_refs: Vec<&WalletRound> = lr_rounds.iter().collect();
    let ev_lr = evaluate_wallet(&lr_refs, None, now, &cfg);
    assert!(ev_lr.rules.iter().any(|r| r.code == "low_price_reversal"), "{:?}", ev_lr.rules);
    assert_eq!(ev_lr.strategy, "开盘低价反转");

    // 3. 超低价高赔率盈利(<=30c, 24h >=5场, 胜率>=60%, >=500U)
    let ul_sig = RoundSignal { low30_a_usd: 250 * MICRO, low30_a_shares: 1000 * MICRO, taker_fills: 2, ..Default::default() };
    let mut ul_rounds: Vec<WalletRound> = (0..4)
        .map(|i| mk_round(ETH_5M, "ETH", "ETH 5m", 300, now - 8 * 3600 + i * 3600, 220.0, 250.0, 0.25, 0.0, 100, Some(ul_sig.clone())))
        .collect();
    ul_rounds.push(mk_round(ETH_5M, "ETH", "ETH 5m", 300, now - 3600, -150.0, 250.0, 0.25, 0.0, 100, Some(ul_sig)));
    let ul_refs: Vec<&WalletRound> = ul_rounds.iter().collect();
    let ev_ul = evaluate_wallet(&ul_refs, None, now, &cfg);
    assert!(ev_ul.rules.iter().any(|r| r.code == "ultra_low_price"), "{:?}", ev_ul.rules);

    // 4. 同标的同周期连续高胜率(>=6场, >=500U, 均价<=70c)
    let st_rounds: Vec<WalletRound> = (0..6)
        .map(|i| mk_round(NVDA_15M, "NVDA", "NVDA 15m", 900, now - 10 * 3600 + i * 3600, 100.0, 300.0, 0.58, 0.0, 120, None))
        .collect();
    let st_refs: Vec<&WalletRound> = st_rounds.iter().collect();
    let ev_st = evaluate_wallet(&st_refs, None, now, &cfg);
    assert!(ev_st.rules.iter().any(|r| r.code == "high_win_streak"), "{:?}", ev_st.rules);
    // 均价 > 70c(0.85) 时不触发连续高胜率
    let hi_px: Vec<WalletRound> = (0..6)
        .map(|i| mk_round(NVDA_15M, "NVDA", "NVDA 15m", 900, now - 10 * 3600 + i * 3600, 100.0, 850.0, 0.85, 0.0, 120, None))
        .collect();
    let hi_refs: Vec<&WalletRound> = hi_px.iter().collect();
    assert!(!evaluate_wallet(&hi_refs, None, now, &cfg).rules.iter().any(|r| r.code == "high_win_streak"));

    // 5. 短时间暴利(30m >=1000U, >=5场, >=3独立开盘)
    let sb_rounds: Vec<WalletRound> = vec![
        mk_round(SERIES, "BTC", "BTC 5m", 300, now - 1500, 220.0, 500.0, 0.50, 0.0, 30, None),
        mk_round(ETH_5M, "ETH", "ETH 5m", 300, now - 1500, 220.0, 500.0, 0.50, 0.0, 30, None),
        mk_round(SERIES, "BTC", "BTC 5m", 300, now - 1200, 220.0, 500.0, 0.50, 0.0, 30, None),
        mk_round(ETH_5M, "ETH", "ETH 5m", 300, now - 1200, 220.0, 500.0, 0.50, 0.0, 30, None),
        mk_round(SERIES, "BTC", "BTC 5m", 300, now - 900, 220.0, 500.0, 0.50, 0.0, 30, None),
    ];
    let sb_refs: Vec<&WalletRound> = sb_rounds.iter().collect();
    let ev_sb = evaluate_wallet(&sb_refs, None, now, &cfg);
    assert!(ev_sb.rules.iter().any(|r| r.code == "short_burst"), "{:?}", ev_sb.rules);

    // 6a. 老账户突然异常(带足够 7 天基线: 前 7 天 14 场每场小额亏损, 今日突然暴增)
    let mut old_base = Vec::new();
    for i in 0..14 {
        old_base.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 6 * 86400 + i * 25000, -10.0, 40.0, 0.50, 0.0, 90, None));
    }
    for i in 0..8 {
        old_base.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 6 * 3600 + i * 1800, 120.0, 400.0, 0.45, 0.0, 90, None));
    }
    let old_refs: Vec<&WalletRound> = old_base.iter().collect();
    let ev_shift = evaluate_wallet(&old_refs, Some((now - 30 * 86400) * 1000), now, &cfg);
    assert!(ev_shift.rules.iter().any(|r| r.code == "old_account_shift"), "{:?}", ev_shift.rules);
    assert!(!ev_shift.shift_insufficient_history);
    assert!(!ev_shift.shift_metrics.is_empty());

    // 6b. 休眠老账户样本不足(前 7 天仅 2 场, 今日突赚) -> 单独标记 shift_insufficient_history
    let mut dormant = vec![
        mk_round(SERIES, "BTC", "BTC 5m", 300, now - 4 * 86400, -20.0, 50.0, 0.50, 0.0, 90, None),
        mk_round(SERIES, "BTC", "BTC 5m", 300, now - 3 * 86400, -15.0, 50.0, 0.50, 0.0, 90, None),
    ];
    for i in 0..6 {
        dormant.push(mk_round(SERIES, "BTC", "BTC 5m", 300, now - 4 * 3600 + i * 1800, 120.0, 400.0, 0.46, 0.0, 90, None));
    }
    let d_refs: Vec<&WalletRound> = dormant.iter().collect();
    let ev_dormant = evaluate_wallet(&d_refs, Some((now - 45 * 86400) * 1000), now, &cfg);
    assert!(ev_dormant.shift_insufficient_history, "样本不足时应单独标记");
    assert!(ev_dormant.rules.iter().any(|r| r.code == "old_account_shift"));

    // 6c. 手上只有一天的历史(看板刚部署、只补拉了昨天): 天天一样稳定赚钱的老账户不算"突然异常"。
    //     以前基线总是除以 7 天, 平时水平被算小 7 倍, 盈利速度、交易频率都成了 7 倍
    let mut steady = Vec::new();
    for day in [1, 0] {
        for i in 0..40 {
            let start = now - day * 86400 - 23 * 3600 + i * 1800;
            steady.push(mk_round(SERIES, "BTC", "BTC 5m", 300, start, 30.0, 200.0, 0.45, 0.0, 90, None));
        }
    }
    let s_refs: Vec<&WalletRound> = steady.iter().collect();
    let old_ft = Some((now - 60 * 86400) * 1000);
    let one_day = Some(now - 2 * 86400);
    let ev_steady = evaluate_wallet_with_history(&s_refs, old_ft, now, &cfg, one_day);
    assert!(!ev_steady.rules.iter().any(|r| r.code == "old_account_shift"), "{:?}", ev_steady.rules);
    // 不知道手上有几天数据的(回测、旧的调用)照旧按 7 天算: 这样的钱包会被当成突然异常
    let ev_assumed = evaluate_wallet(&s_refs, old_ft, now, &cfg);
    assert!(ev_assumed.rules.iter().any(|r| r.code == "old_account_shift"), "{:?}", ev_assumed.rules);
    // 一点历史都没有(刚部署当天): "休眠老号突增"也不报 —— 没数据不等于休眠
    let today_only: Vec<&WalletRound> = steady.iter().filter(|r| r.close_at() > now - 86400).collect();
    let ev_fresh = evaluate_wallet_with_history(&today_only, old_ft, now, &cfg, Some(now - 20 * 3600));
    assert!(!ev_fresh.rules.iter().any(|r| r.code == "old_account_shift"), "{:?}", ev_fresh.rules);
}

#[test]
fn continuous_tracking_cooldown_upgrade_delta_ignore_and_tg_format() {
    let tg = FakeTg::default();
    let board = anomaly_board("anom-track", Some(tg.clone()));
    let now = MIDNIGHT + 12 * 3600;
    let _ = board.bench.cache.save_names(&[(W_ALPHA, "AlphaTrader")], now as f64);

    // 先建基线(无数据)
    assert_eq!(board.app.anomaly.sync_and_scan(now, true).unwrap(), 0);
    assert!(tg.calls().is_empty());

    // 注入 6 场分散在 6 个独立开盘的盈利轮(每场投入 200U @0.40 赢 +294U, 6场约 +1764U -> 同时触发 1h 一级预警)
    for i in 0..6 {
        seed_settled_round(&board.bench.cache, SERIES, 300, now - 2400 + i * 300, W_ALPHA, "0.40", "500", "Up", 25);
    }
    // 注入 6 场分散在 6 个独立开盘的盈利轮(每场投入 200U @0.40 赢 +294U, 6场约 +1764U -> 同时触发 1h 一级预警)
    // 异常盈利报警已改为仅看板存档追踪、不发 Telegram 私信(平局提醒不受影响)
    assert_eq!(board.app.anomaly.sync_and_scan(now, false).unwrap(), 1);
    assert!(tg.calls().is_empty(), "异常盈利报警不得私信推送 Telegram: {:?}", tg.calls());

    // 首次触发已自动加入重点追踪名单, 并写入报警快照(tg_sent=false)
    let watch = board.bench.cache.load_anomaly_watch().unwrap();
    assert_eq!(watch.get(W_ALPHA).map(|w| w.status.as_str()), Some("auto"));
    let alerts1 = board.bench.cache.list_anomaly_alerts(Some(W_ALPHA), 10).unwrap();
    assert_eq!(alerts1.len(), 1);
    assert!(!alerts1[0].tg_sent);

    // 10 分钟后新增小额盈利(+100U < +500U, 同等级在 60m 冷却期内) -> 不重复记录
    let t2 = now + 600;
    seed_settled_round(&board.bench.cache, SERIES, 300, t2 - 300, W_ALPHA, "0.40", "160", "Up", 25);
    assert_eq!(board.app.anomaly.sync_and_scan(t2, false).unwrap(), 0);
    assert_eq!(board.bench.cache.list_anomaly_alerts(Some(W_ALPHA), 10).unwrap().len(), 1);
    assert!(tg.calls().is_empty());

    // 再过 5 分钟新增大额盈利(+580U >= +500U delta) -> 立即追加存档记录, 仍不发 TG 私信
    let t3 = t2 + 300;
    seed_settled_round(&board.bench.cache, ETH_5M, 300, t3 - 300, W_ALPHA, "0.40", "1000", "Up", 25);
    assert_eq!(board.app.anomaly.sync_and_scan(t3, false).unwrap(), 1);
    assert_eq!(board.bench.cache.list_anomaly_alerts(Some(W_ALPHA), 10).unwrap().len(), 2);
    assert!(tg.calls().is_empty());

    // 升级为二级预警(6h >=12 场 >=6 独立开盘 >=1500U) -> 立即记录升级报警, 仍不发 TG 私信
    let t4 = t3 + 1200;
    for i in 0..4 {
        seed_settled_round(&board.bench.cache, NVDA_15M, 900, t4 - 3600 + i * 900, W_ALPHA, "0.40", "300", "Up", 25);
    }
    assert_eq!(board.app.anomaly.sync_and_scan(t4, false).unwrap(), 1);
    let alerts3 = board.bench.cache.list_anomaly_alerts(Some(W_ALPHA), 10).unwrap();
    assert_eq!(alerts3.len(), 3);
    assert_eq!(alerts3[0].level, 2);
    assert!(tg.calls().is_empty());

    // 手动设为忽略后, 即使再暴赚也不再记录
    board.app.anomaly.update_watch(W_ALPHA, "ignore", Some("内部测试号"), t4).unwrap();
    let t5 = t4 + 4000;
    seed_settled_round(&board.bench.cache, SERIES, 300, t5 - 300, W_ALPHA, "0.40", "2000", "Up", 25);
    assert_eq!(board.app.anomaly.sync_and_scan(t5, false).unwrap(), 0);
    assert_eq!(board.bench.cache.list_anomaly_alerts(Some(W_ALPHA), 10).unwrap().len(), 3);
    assert!(tg.calls().is_empty());
}

#[test]
fn http_api_filters_sorts_profile_settings_persistence_and_auth() {
    let tg = FakeTg::default();
    let board = anomaly_board("anom-http", Some(tg.clone()));
    let now = MIDNIGHT + 12 * 3600;

    // 注入两个钱包: W_ALPHA(多市场高盈利) 和 W_GAMMA(小盈利)
    for i in 0..6 {
        seed_settled_round(&board.bench.cache, SERIES, 300, now - 2400 + i * 300, W_ALPHA, "0.42", "500", "Up", 20);
    }
    seed_settled_round(&board.bench.cache, NVDA_15M, 900, now - 900, W_ALPHA, "0.45", "400", "Up", 20);
    seed_settled_round(&board.bench.cache, ETH_5M, 300, now - 600, W_GAMMA, "0.48", "100", "Up", 40);

    // 1. /api/anomalies 支持全部筛选与 7 种排序字段
    for sort in ["pnl", "roi", "winRate", "maxStreak", "age", "volume", "lastTrade", "score"] {
        let rep = board.get(&format!("/api/anomalies?window=24h&sort={sort}&dir=desc"));
        assert_eq!(rep.status, 200, "sort={sort}: {}", rep.excerpt());
        let body = rep.json();
        assert_eq!(body["window"], "24h");
        assert_eq!(body["windows"].as_array().unwrap().len(), WINDOWS.len());
        assert!(!body["rows"].as_array().unwrap().is_empty());
    }
    // 按标的筛选 NVDA
    let nvda = board.get("/api/anomalies?window=24h&asset=NVDA&interval=900&role=taker").json();
    assert_eq!(nvda["rows"].as_array().unwrap().len(), 1);
    assert_eq!(nvda["rows"][0]["address"].as_str().unwrap().to_ascii_lowercase(), W_ALPHA);

    // 2. /api/anomalybadges 返回轻量徽章映射
    let badges = board.get("/api/anomalybadges").json();
    assert!(badges[W_ALPHA]["level"].as_i64().unwrap() >= 1, "{badges}");

    // 3. /api/anomalyprofile 返回 10 个滚动窗口 + 15 维因果分析 + 数据完整性
    let prof = board.get(&format!("/api/anomalyprofile?address={W_ALPHA}"));
    assert_eq!(prof.status, 200, "{}", prof.excerpt());
    let pj = prof.json();
    for (code, _, _) in WINDOWS {
        assert!(pj["windows"].get(code).is_some(), "缺少滚动窗口 {code}");
    }
    let an = &pj["analysis"];
    for key in [
        "entryPhase",
        "offsetDistribution",
        "execution",
        "sizing",
        "multiAssetSync",
        "holdingStyle",
        "scalingAndMartingale",
        "timeConcentration",
        "priceConcentration",
        "concentrationRisk",
        "earlyReversal",
        "preEntryMarket",
        "untradedComparison",
        "associatedWallets",
    ] {
        assert!(an.get(key).is_some(), "15 维策略分析缺少字段 {key}");
    }
    assert_eq!(an["preEntryMarket"]["causalOnly"], true);

    // 4. POST /api/anomalysettings 修改阈值并持久化到 anomaly.json; tgEnabled 始终强制为 false
    let saved = board
        .post(
            "/api/anomalysettings",
            &json!({
                "tgEnabled": true,
                "cooldownMins": 45,
                "deltaPnlU": 750.0,
                "tier1": { "minPnlU": 650.0, "minRounds": 7 }
            }),
        )
        .send();
    assert_eq!(saved.status, 200, "{}", saved.excerpt());
    let sj = saved.json();
    assert_eq!(sj["settings"]["tgEnabled"], false, "异常盈利不得开启 Telegram 私信推送");
    assert_eq!(sj["settings"]["cooldownMins"], 45);
    assert_eq!(sj["settings"]["deltaPnlU"], 750.0);
    assert_eq!(sj["settings"]["tier1"]["minPnlU"], 650.0);
    let persisted_path = board.bench.dir.0.join("anomaly.json");
    assert!(persisted_path.exists(), "anomaly.json 应当被持久化");
    let reloaded = AnomalySettings::load(&persisted_path).unwrap();
    assert!(!reloaded.tg_enabled);
    assert_eq!(reloaded.cooldown_mins, 45);
    // 超出范围的不能悄悄跳过、当成存好了: 说出是哪几项, 一项都不存
    let refused = board
        .post("/api/anomalysettings", &json!({ "cooldownMins": 30, "lowReversal": { "enabled": false, "maxPrice": 95, "minRounds": 6 }, "streak": { "minStreak": 5.5 } }))
        .send();
    assert_eq!(refused.status, 400, "{}", refused.excerpt());
    let why = refused.json()["error"].as_str().unwrap_or_default().to_string();
    assert!(why.contains("lowReversal.maxPrice") && why.contains("streak.minStreak") && !why.contains("minRounds"), "{why}");
    let kept = AnomalySettings::load(&persisted_path).unwrap();
    assert!(kept.cooldown_mins == 45 && kept.low_reversal.enabled && kept.low_reversal.min_rounds == 5, "没存的话原来的一个都不能动");
    // 范围里的照常存; 手工改过的配置文件里有一个超出范围的, 看板照样起得来(那一项用默认的)
    let fine = board.post("/api/anomalysettings", &json!({ "lowReversal": { "maxPrice": 0.45, "minRounds": 6 } })).send();
    assert_eq!(fine.status, 200, "{}", fine.excerpt());
    assert_eq!(fine.json()["settings"]["lowReversal"]["maxPrice"], 0.45);
    let mut by_hand = fine.json()["settings"].clone();
    by_hand["ultraLow"]["maxPrice"] = json!(30);
    std::fs::write(&persisted_path, by_hand.to_string()).unwrap();
    let loaded = AnomalySettings::load(&persisted_path).unwrap();
    assert!(loaded.ultra_low.max_price == 0.30 && loaded.low_reversal.max_price == 0.45);
    assert_eq!(reloaded.tier1.min_pnl_u, 650.0);
    assert_eq!(reloaded.tier1.min_rounds, 7);

    // 5. POST /api/anomalywatch (pin + test alert 已停发 TG 私信返回 400)
    let pinned = board.post("/api/anomalywatch", &json!({ "address": W_GAMMA, "action": "pin", "note": "重点观察" })).send();
    assert_eq!(pinned.status, 200);
    assert_eq!(pinned.json()["status"], "pinned");
    let test_rep = board.post("/api/anomalywatch", &json!({ "action": "test" })).send();
    assert_eq!(test_rep.status, 400, "异常盈利停发 TG 后测试推送应拒绝: {}", test_rep.excerpt());
    assert!(tg.calls().is_empty(), "不得调用 Telegram 发送异常盈利消息");

    // 6. 密码保护与同源 CSRF 防护
    let locked = board.serve(Listen { password: Some("secret-pass-2026"), ..Listen::default() });
    assert_eq!(locked.ask("GET", "/api/anomalies").send().status, 401);
    assert_eq!(locked.ask("GET", "/api/anomalybadges").send().status, 401);
    assert_eq!(locked.ask("GET", "/api/anomalysettings").send().status, 401);
    let login = locked
        .ask("POST", "/login")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(b"password=secret-pass-2026")
        .send();
    assert_eq!(login.status, 303);
    let cookie = login
        .headers
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("Set-Cookie") && v.contains("predict_session="))
        .map(|(_, v)| v.split(';').next().unwrap().to_string())
        .expect("应返回登录 Cookie");
    let evil = locked
        .ask("POST", "/api/anomalysettings")
        .header("Cookie", &cookie)
        .header("Origin", "https://evil.example")
        .header("Content-Type", "application/json")
        .json(&json!({"enabled": false}))
        .send();
    assert_eq!(evil.status, 403);
}

#[test]
fn chronological_dec17_18_replay_and_7d_backtest_no_hardcoding() {
    // 使用完全虚构地址与时间轴回放: 模拟北京时间 2026-12-17 09:30 ~ 2026-12-18 01:30 的跨市场波段爆发
    // 以及过去 7 天全站背景钱包, 验证严格按时间推进、绝不提前看未来数据, 且能准确产出逐日统计和报警后 +1h/+6h/+24h 盈亏。
    let zone = shanghai();
    let cfg = AnomalySettings::default();
    let target = "0xaaaa000000000000000000000000000000001111";
    let noise_fp = "0xbbbb000000000000000000000000000000002222";
    // 北京时间 2026-12-17 00:00:00 = UTC 2026-12-16 16:00:00 = 1_797_436_800
    let bj_dec17_00 = 1_797_436_800i64;
    let bj = |day_offset: i64, hour: i64, min: i64| bj_dec17_00 + day_offset * 86400 + hour * 3600 + min * 60;

    let mut entries: Vec<(i64, String, WalletRound)> = Vec::new();
    let mut push = |addr: &str, wr: WalletRound| {
        entries.push((wr.close_at(), addr.to_string(), wr));
    };

    // (A) 目标钱包在 12-17 09:50 ~ 10:20 期间 6 场分散盈利(+105U/场, 投入 400U -> 10:20 触发一级预警)
    for i in 0..6 {
        let start = bj(0, 9, 50 + i * 5);
        push(target, mk_round(SERIES, "BTC", "BTC 5m", 300, start, 105.0, 400.0, 0.44, 0.0, 20, None));
    }
    // (B) 12-17 20:25 ~ 12-18 00:10 期间 12 场分散在 BTC/NVDA 盈利(+140U/场 -> 00:10 触发二级预警)
    for i in 0..12 {
        let start = bj(0, 20, 25) + i * 1200;
        let (s, a, l, iv) = if i % 2 == 0 { (NVDA_15M, "NVDA", "NVDA 15m", 900) } else { (SERIES, "BTC", "BTC 5m", 300) };
        let st = if iv == 900 { start - 600 } else { start };
        push(target, mk_round(s, a, l, iv, st, 140.0, 800.0, 0.45, 0.0, 22, None));
    }
    // (C) 12-18 00:20 ~ 00:50 再加 6 场盈利(+120U/场 -> 24h 累计 24 场 / 20+ 开盘 / +3030U -> 00:50 触发三级预警)
    for i in 0..6 {
        let start = bj(1, 0, 20 + i * 5);
        push(target, mk_round(ETH_5M, "ETH", "ETH 5m", 300, start, 120.0, 600.0, 0.44, 0.0, 18, None));
    }
    // (D) 报警后 +30m 仍有正向续盈(+300U)
    push(target, mk_round(SERIES, "BTC", "BTC 5m", 300, bj(1, 1, 15), 300.0, 900.0, 0.46, 0.0, 20, None));

    // (E) 全站 7 天背景中的一个误报样本(12-15 触发一级预警后随后 24h 回吐 -900U)
    for i in 0..6 {
        let start = bj(-2, 14, i * 5);
        push(noise_fp, mk_round(SERIES, "BTC", "BTC 5m", 300, start, 100.0, 400.0, 0.45, 0.0, 25, None));
    }
    push(noise_fp, mk_round(SERIES, "BTC", "BTC 5m", 300, bj(-2, 16, 0), -900.0, 1200.0, 0.55, 0.0, 25, None));

    let report = replay_entries(
        entries,
        &HashMap::new(),
        &zone,
        bj(-6, 0, 0),
        bj(1, 2, 0),
        31,
        Some(target),
        &cfg,
    );

    assert!(report.total_alerts >= 4, "应至少触发目标三级梯度 + 背景误报: {:?}", report.target_alerts);
    let l1 = report.target_alerts.iter().find(|a| a.level == 1).expect("应在 12-17 10:20 附近触发一级");
    let l2 = report.target_alerts.iter().find(|a| a.level == 2).expect("应在 12-18 00:10 附近触发二级");
    let l3 = report.target_alerts.iter().find(|a| a.level == 3).expect("应在 12-18 00:50 附近触发三级");
    assert_eq!(l1.local_time, "2026-12-17 10:20:00");
    assert_eq!(l2.local_time, "2026-12-18 00:10:00");
    assert_eq!(l3.local_time, "2026-12-18 00:50:00");
    assert!(l3.post_1h_pnl.unwrap() > 0, "三级报警后 1 小时应统计到后续 +300U 新增盈利");

    // 误报钱包应被统计进 2026-12-15 逐日误报计数
    let d15 = report.daily.iter().find(|d| d.day == "2026-12-15").expect("应有 12-15 逐日行");
    assert_eq!(d15.tier1, 1);
    assert_eq!(d15.false_positives, 1);
    assert!(report.render_text().contains("目标钱包"));
    assert!(report.to_json()["daily"].as_array().unwrap().len() >= 2);

    // 顺带验证从真实 SQLite cache 调用 replay_from_cache 的完整通路
    let dir = TempDir::new("anom-backtest-db");
    let cache = Cache::open(&dir.0.join("cache.sqlite3")).unwrap();
    for i in 0..6 {
        seed_settled_round(&cache, SERIES, 300, bj(0, 9, 50 + i * 5), W_ALPHA, "0.40", "500", "Up", 20);
    }
    let db_rep = replay_from_cache(&cache, &[(SERIES.to_string(), 300)], &zone, bj(0, 0, 0), bj(0, 23, 59), Some(W_ALPHA), &cfg).unwrap();
    assert!(!db_rep.target_alerts.is_empty(), "SQLite 端到端回放应触发预警");
}

#[test]
fn anomaly_frontend_assets_are_embedded_and_safe() {
    let assets = Assets::Embedded;
    let text = assets.read("js/anomalies.js").expect("js/anomalies.js 应当嵌入在静态资源中");
    assert!(text.contains("PB.views.anomalies"));
    assert!(text.contains("PB.openAnomalySettingsModal"));
    assert!(!text.contains("innerHTML"));
    assert!(!text.contains("outerHTML"));
    assert!(!text.contains("insertAdjacentHTML"));

    let index = assets.read("index.html").unwrap();
    assert!(index.contains("<script src=\"js/anomalies.js\"></script>"));
    let app = assets.read("js/app.js").unwrap();
    assert!(app.contains("{ view: 'research', label: '钱包研究' }"));
    assert!(index.contains("<script src=\"js/research.js\"></script>"));
}

#[test]
fn cache_invalidation_recheck_and_concurrent_sync_coalescing() {
    let board = anomaly_board("anom-perf-cache", None);
    let now = MIDNIGHT + 12 * 3600;

    // 1. 注入 6 轮让 W_ALPHA 触发一级预警, 并由 4 个线程并发触发 sync + badges
    for i in 0..6 {
        seed_settled_round(&board.bench.cache, SERIES, 300, now - 2400 + i * 300, W_ALPHA, "0.40", "500", "Up", 20);
    }
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let eng = Arc::clone(&board.app.anomaly);
            std::thread::spawn(move || eng.badges(now).unwrap())
        })
        .collect();
    for h in handles {
        let b = h.join().unwrap();
        assert!(b[W_ALPHA]["level"].as_i64().unwrap() >= 1, "并发冷启动应看到一级预警: {b}");
    }

    // 2. 无写入时再次 sync_index 走零 SQLite 快速路径返回 0
    assert_eq!(board.app.anomaly.sync_index(now).unwrap(), 0);

    // 3. update_watch(pin) 与 remove 应立即失效 badges 缓存
    board.app.anomaly.update_watch(W_GAMMA, "pin", None, now).unwrap();
    let b_pin = board.app.anomaly.badges(now).unwrap();
    assert_eq!(b_pin[W_GAMMA]["status"], "pinned");
    board.app.anomaly.update_watch(W_GAMMA, "remove", None, now).unwrap();
    let b_rm = board.app.anomaly.badges(now).unwrap();
    assert!(b_rm.get(W_GAMMA).is_none(), "移除后徽章缓存应立即失效: {b_rm}");

    // 4. update_settings 提高一级门槛后 badges 缓存应立即反映变化
    board
        .app
        .anomaly
        .update_settings(&json!({ "tier1": { "minPnlU": 99_999.0 }, "streak": { "enabled": false }, "lowReversal": { "enabled": false } }))
        .unwrap();
    let b_high = board.app.anomaly.badges(now).unwrap();
    assert!(b_high.get(W_ALPHA).is_none(), "提高阈值后缓存应立即失效: {b_high}");
    board
        .app
        .anomaly
        .update_settings(&json!({ "tier1": { "minPnlU": 500.0 } }))
        .unwrap();
    assert!(board.app.anomaly.badges(now).unwrap().get(W_ALPHA).is_some());

    // 5. 模拟某轮重拉核对(参与者从 W_ALPHA 替换为 W_GAMMA, fetched_at 变新): 反向索引应精准清理旧记录且不重复计数
    let target_start = now - 2400;
    let rep_trade = Trade {
        buyer: W_GAMMA,
        price: "0.40",
        shares: "500",
        winner: Some("Up"),
        second: 20,
        ..Trade::default()
    };
    let api = FakeApi::new().round(target_start, round_events(target_start, &rep_trade));
    let (res, sigs) = fetch_round_with_signals(&api, SERIES, target_start, &rate(), None, 300).unwrap();
    board.bench.cache.save_round(&res, (now + 50) as f64).unwrap();
    board.bench.cache.save_round_signals(SERIES, target_start, &sigs).unwrap();

    assert_eq!(board.app.anomaly.sync_index(now).unwrap(), 1);
    let prof_alpha = board.app.anomaly.profile(W_ALPHA, &board.app.markets, now).unwrap();
    assert_eq!(prof_alpha["windows"]["1h"]["rounds"], 5, "重拉后 W_ALPHA 应准确从 6 轮减为 5 轮");
    let prof_gamma = board.app.anomaly.profile(W_GAMMA, &board.app.markets, now).unwrap();
    assert_eq!(prof_gamma["windows"]["1h"]["rounds"], 1, "重拉后 W_GAMMA 应准确新增 1 轮");
}

#[test]
fn cohort_sync_ui_and_etherscan_v2_funding_regression() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    // 1. Bug 1 回归: anomalies.js 必须使用真实 close15s / sameSide / overlap, 不得再写 c.same || c.overlap
    let src = Assets::Embedded.read("js/anomalies.js").unwrap();
    assert!(!src.contains("c.same || c.overlap"), "anomalies.js 不应回退把重合轮数当同步次数");
    assert!(src.contains("c.close15s") && src.contains("c.sameSide"), "anomalies.js 应展示真实同步与同向轮数");

    // 2. Bug 3 回归: 模拟本地 Etherscan V2 服务, 验证:
    //    - 请求包含 chainid=56 与翻页 page=1 / page=2
    //    - 协议合约(命中成交 txHash + 高频双向交互)被自动过滤, 埋在第 2 页(第 205 条)的真实外部转账能被精准捞出
    //    - Binance 热钱包被正确标记 isExchangeHot=true, 私人转账标记 isExchangeHot=false
    //    - 错误响应("Invalid API Key")显式返回 status="error" 与错误原因, 不再静默返回空数组
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen_urls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = Arc::clone(&seen_urls);

    let wallet = "0x4773a2b7fe85fc05e9c7d8459d8d59651eac1f36";
    let protocol_contract = "0x9999000000000000000000000000000000009999";
    let binance_hot = "0x8894e0a0c962cb723c1976a4421c95949be2d4e3";
    let private_peer = "0x2fcd0336cd40f029ad3d438da82de3b21d4b2592";
    let fill_hash = format!("0x{:064x}", 12345u64);

    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
            seen_clone.lock().unwrap().push(path.clone());

            let body = if path.contains("apikey=BADKEY") {
                json!({"status": "0", "message": "NOTOK", "result": "Invalid API Key"}).to_string()
            } else if path.contains("page=1") {
                // 第 1 页: 200 条全部是 Predict 协议结算合约往来(含 1 条命中 fill_hash)
                let rows: Vec<Value> = (0..200usize)
                    .map(|i| {
                        let is_in = i % 2 == 0;
                        json!({
                            "hash": if i == 0 { fill_hash.clone() } else { format!("0x{:064x}", 50000 + i) },
                            "from": if is_in { protocol_contract } else { wallet },
                            "to": if is_in { wallet } else { protocol_contract },
                            "value": "50000000000000000000",
                            "tokenDecimal": "18",
                            "timeStamp": format!("{}", 1_766_000_000 - i as i64 * 10),
                        })
                    })
                    .collect();
                json!({"status": "1", "message": "OK", "result": rows}).to_string()
            } else {
                // 第 2 页: 真正埋在 200 条之后的外部充值(Binance 热钱包)与私人转账(private_peer)
                let rows = vec![
                    json!({
                        "hash": format!("0x{:064x}", 90001u64),
                        "from": binance_hot,
                        "to": wallet,
                        "value": "9799990000000000000000",
                        "tokenDecimal": "18",
                        "timeStamp": "1765900000",
                    }),
                    json!({
                        "hash": format!("0x{:064x}", 90002u64),
                        "from": wallet,
                        "to": private_peer,
                        "value": "600000000000000000000",
                        "tokenDecimal": "18",
                        "timeStamp": "1765800000",
                    }),
                ];
                json!({"status": "1", "message": "OK", "result": rows}).to_string()
            };
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let agent = ureq::Agent::new_with_defaults();
    let base = format!("http://127.0.0.1:{port}/v2/api");
    let fill_set = std::collections::HashSet::from([format!("0x{:064x}", 12345u64)]);
    let base_contracts = std::collections::HashSet::new();

    let ok_rec = crate::web::anomaly::fetch_etherscan_v2_funding(&agent, &base, "GOODKEY", wallet, &fill_set, &base_contracts, 1_766_010_000);
    assert_eq!(ok_rec.status, "ok", "{ok_rec:?}");
    assert_eq!(ok_rec.scanned, 202);
    assert_eq!(ok_rec.filtered, 200, "200 条协议合约转账应全部被过滤");
    let flows = ok_rec.flows.as_array().unwrap();
    assert_eq!(flows.len(), 2, "埋在第 2 页的 2 条真实外部转账必须捞出: {flows:?}");
    assert_eq!(flows[0]["counterparty"], json!(binance_hot));
    assert_eq!(flows[0]["isExchangeHot"], json!(true));
    assert_eq!(flows[0]["exchangeName"], json!("Binance"));
    assert!((flows[0]["amountUsdt"].as_f64().unwrap() - 9799.99).abs() < 0.01);
    assert_eq!(flows[1]["counterparty"], json!(private_peer));
    assert_eq!(flows[1]["isExchangeHot"], json!(false));
    assert!((flows[1]["amountUsdt"].as_f64().unwrap() - 600.0).abs() < 0.01);

    let err_rec = crate::web::anomaly::fetch_etherscan_v2_funding(&agent, &base, "BADKEY", wallet, &fill_set, &base_contracts, 1_766_010_000);
    assert_eq!(err_rec.status, "error", "API 失败不得静默伪装成空记录: {err_rec:?}");
    assert!(err_rec.error.contains("Invalid API Key"), "{err_rec:?}");

    server.join().unwrap();
    let urls = seen_urls.lock().unwrap();
    assert!(urls.iter().all(|u| u.contains("chainid=56")), "必须使用 Etherscan V2 chainid=56: {urls:?}");
    assert!(urls.iter().any(|u| u.contains("page=2")), "应翻页拉取第 2 页: {urls:?}");

    // 3. 验证 SQLite wallet_funding 读写与批量读取
    let dir = TempDir::new("wallet-funding-cache");
    let cache = Cache::open(&dir.0.join("cache.sqlite3")).unwrap();
    cache.save_wallet_funding(&ok_rec).unwrap();
    let loaded = cache.load_wallet_funding(wallet).unwrap().expect("应命中 SQLite 缓存");
    assert_eq!(loaded.scanned, 202);
    assert_eq!(loaded.flows.as_array().unwrap().len(), 2);
    let batch = cache.load_wallet_funding_batch(&[wallet]).unwrap();
    assert_eq!(batch.len(), 1);
}

#[test]
fn etherscan_v2_partial_pagination_and_end_to_end_clusters_schema() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let wallet_a = "0x4773a2b7fe85fc05e9c7d8459d8d59651eac1f36";
    let wallet_b = "0x2fcd0336cd40f029ad3d438da82de3b21d4b2592";
    let private_funder = "0xf00df00df00df00df00df00df00df00df00df00d";
    let protocol_contract = "0x9999000000000000000000000000000000009999";

    // Page 1 returns 200 rows (199 protocol + 1 real external inflow from private_funder),
    // Page 2 returns rate-limit NOTOK -> must produce status="partial" (NOT "ok"!) while retaining Page 1 flows.
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("").to_string();
            let body = if path.contains("page=1") {
                let mut rows: Vec<Value> = (0..199usize)
                    .map(|i| {
                        let is_in = i % 2 == 0;
                        json!({
                            "hash": format!("0x{:064x}", 70000 + i),
                            "from": if is_in { protocol_contract } else { wallet_a },
                            "to": if is_in { wallet_a } else { protocol_contract },
                            "value": "50000000000000000000",
                            "tokenDecimal": "18",
                            "timeStamp": format!("{}", MIDNIGHT - 3600 - i as i64 * 10),
                        })
                    })
                    .collect();
                rows.push(json!({
                    "hash": format!("0x{:064x}", 88001u64),
                    "from": private_funder,
                    "to": wallet_a,
                    "value": "5000000000000000000000",
                    "tokenDecimal": "18",
                    "timeStamp": format!("{}", MIDNIGHT - 1200),
                }));
                json!({"status": "1", "message": "OK", "result": rows}).to_string()
            } else {
                json!({"status": "0", "message": "NOTOK", "result": "Max rate limit reached"}).to_string()
            };
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let agent = ureq::Agent::new_with_defaults();
    let base = format!("http://127.0.0.1:{port}/v2/api");
    let rec_a = crate::web::anomaly::fetch_etherscan_v2_funding(
        &agent,
        &base,
        "GOODKEY",
        wallet_a,
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        MIDNIGHT + 3600,
    );
    server.join().unwrap();
    assert_eq!(rec_a.status, "partial", "中途翻页限流应返回 partial 而非 ok: {rec_a:?}");
    assert!(rec_a.error.contains("Max rate limit reached"), "{rec_a:?}");
    assert_eq!(rec_a.flows.as_array().unwrap().len(), 1, "已拿到的第 1 页外部转账应保留: {rec_a:?}");

    // 端到端验证: 将 fetch_etherscan_v2_funding 产出的真实 schema 写入 SQLite, 再调 POST /api/clusters 必须识别共用私人入金源!
    let board = anomaly_board("anom-e2e-clusters-schema", None);
    board.bench.cache.save_wallet_funding(&rec_a).unwrap();
    let rec_b = crate::cache::WalletFundingRecord {
        address: wallet_b.to_string(),
        fetched_at: MIDNIGHT + 3600,
        status: "ok".into(),
        error: String::new(),
        scanned: 1,
        filtered: 0,
        flows: json!([{
            "direction": "in",
            "counterparty": private_funder,
            "amountUsdt": 4800.0,
            "timestamp": MIDNIGHT - 1150,
            "txHash": format!("0x{:064x}", 88002u64),
            "isExchangeHot": false,
            "exchangeName": Value::Null,
        }]),
    };
    board.bench.cache.save_wallet_funding(&rec_b).unwrap();

    let rep = board
        .ask("POST", "/api/clusters")
        .header("Content-Type", "application/json")
        .body(
            serde_json::to_string(&json!({
                "series": SERIES,
                "end": day().to_string(),
                "days": 1,
                "addresses": [wallet_a, wallet_b],
                "fetchFunding": false
            }))
            .unwrap()
            .as_bytes(),
        )
        .expect(200);
    assert_eq!(rep["clusterCount"], json!(1), "真实 anomaly.rs funding schema 必须被 clusters 正确解析聚类: {rep}");
    assert_eq!(rep["fundingCoverage"]["ok"], json!(2), "ok 与 partial 均应计入有效资金覆盖: {rep}");
    let tags: Vec<&str> = rep["clusters"][0]["evidenceTags"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(tags.contains(&"共用私人入金源"), "端到端真实 schema 应检出共用私人入金源: {rep}");
}




/// Etherscan 出错时, 出错信息里带的请求地址(含 apikey=…)和 Key 本身都抹掉, 再存、再给页面看。
#[test]
fn etherscan_errors_never_carry_the_api_key() {
    use crate::web::anomaly::redact_api_key;
    let key = "ABCDEF123456";
    let raw = format!("bad uri: https://api.etherscan.io/v2/api?chainid=56&address=0xabc&apikey={key}&page=1");
    let clean = redact_api_key(&raw, key);
    assert!(!clean.contains(key), "{clean}");
    assert!(clean.contains("apikey=***&page=1"), "{clean}");
    // Key 出现在别处、或者地址里 apikey 在最后的, 一样抹掉
    assert_eq!(redact_api_key(&format!("token {key} rejected"), key), "token *** rejected");
    assert_eq!(redact_api_key("x?APIKEY=zzz", ""), "x?APIKEY=***");
    assert_eq!(redact_api_key("没有 Key 的出错信息", key), "没有 Key 的出错信息");
}

/// 索引里压紧存放的一条记录: 读出来的每个数和存进去的一模一样(4 字节放不下的金额整条另存),
/// 投入 / 成交额 / 收盘时间和以前存进去之前的算法一样; 一条不超过 120 字节(以前 256 字节)。
#[test]
fn compact_wallet_round_keeps_every_value_exactly() {
    assert!(std::mem::size_of::<WalletRound>() <= 120, "{}", std::mem::size_of::<WalletRound>());
    let market = Arc::new(RoundMarket { series: intern_str("btc-updown-5m"), asset: intern_str("BTC"), label: intern_str("BTC 5 分钟"), interval: 300 });
    let signal = RoundSignal {
        taker_fills: 3,
        early60_rev_a_usd: 1_500_000,
        early60_rev_a_shares: 4_000_000,
        early60_rev_b_usd: 0,
        early60_rev_b_shares: 0,
        low30_a_usd: 900_000,
        low30_a_shares: 3_100_000,
        low30_b_usd: 7,
        low30_b_shares: 8,
    };
    let parts = |big: i64| WalletRoundParts {
        start: 1_797_000_000,
        win: Some(1),
        pnl: -2_345_678,
        maker_volume: 1_000_000,
        fills: 5,
        taker_fills: 3,
        buy_a: 12_000_000,
        buy_shares_a: 20_000_000,
        sell_a: 4_000_000,
        sell_shares_a: 26_000_000,
        buy_b: big,
        buy_shares_b: 9_000_000,
        sell_b: 0,
        sell_shares_b: 0,
        t_first: -42,
        t_last: 180,
        buy_pre: 2_000_000,
        signal: Some(signal.clone()),
    };
    for big in [3_000_000i64, 9_876_543_210, -5_000_000_000] {
        let given = parts(big);
        let round = WalletRound::new(Arc::clone(&market), given.clone());
        let got = vec![
            round.start, round.pnl(), round.maker_volume(), round.fills(), round.taker_fills(),
            round.buy_a(), round.buy_shares_a(), round.sell_a(), round.sell_shares_a(),
            round.buy_b(), round.buy_shares_b(), round.sell_b(), round.sell_shares_b(),
            round.t_first(), round.t_last(), round.buy_pre(),
        ];
        let want = vec![
            given.start, given.pnl, given.maker_volume, given.fills, given.taker_fills,
            given.buy_a, given.buy_shares_a, given.sell_a, given.sell_shares_a,
            given.buy_b, given.buy_shares_b, given.sell_b, given.sell_shares_b,
            given.t_first, given.t_last, given.buy_pre,
        ];
        assert_eq!(got, want, "big = {big}");
        assert_eq!(round.win(), given.win);
        assert_eq!(round.signal(), Some(signal.clone()));
        // 以前存进去之前的算法: 成交额 = 买入 + 卖出; 投入 = 买入 + 拆分本金(卖出份额多出买入份额的, 两边取大的)
        let buy = given.buy_a + given.buy_b;
        assert_eq!(round.volume(), buy + given.sell_a + given.sell_b);
        let minted = (given.sell_shares_a - given.buy_shares_a).max(given.sell_shares_b - given.buy_shares_b).max(0);
        assert_eq!(round.invested(), buy + minted);
        assert_eq!(round.close_at(), given.start + 300);
    }
    // 没有结果、没有细粒度信号的旧轮次
    let plain = WalletRound::new(Arc::clone(&market), WalletRoundParts { start: 1_797_000_300, win: None, pnl: 5, ..WalletRoundParts::default() });
    assert_eq!((plain.win(), plain.signal(), plain.pnl(), plain.invested(), plain.volume()), (None, None, 5, 0, 0));
    for code in [0, 1, 2] {
        let round = WalletRound::new(Arc::clone(&market), WalletRoundParts { win: Some(code), ..WalletRoundParts::default() });
        assert_eq!(round.win(), Some(code));
    }
}

/// 阈值框填错的当场说怎么改(以前超出范围的也提示"已保存并生效", 再打开还是旧值); 没动过的不挑, 价格填成 95 的说清楚 95¢ 怎么填。
#[test]
fn thresholds_out_of_range_are_called_out_on_the_page() {
    let script = super::page::page(
        r#"
        const price = { was: 0.5, min: 0.05, max: 0.95 }, count = { was: 5, min: 1, max: 500, whole: true }, roi = { was: 25, min: 0, max: 1000 };
        output({
          fine: ['0.95', '0.05', ' 0.4 '].map((text) => PB.calc.numberWrong(text, price)).concat(PB.calc.numberWrong('500', count), PB.calc.numberWrong('0', roi)),
          cents: PB.calc.numberWrong('95', price), tiny: PB.calc.numberWrong('0.01', price), far: PB.calc.numberWrong('200', price),
          many: PB.calc.numberWrong('501', count), none: PB.calc.numberWrong('0', count), part: PB.calc.numberWrong('5.5', count),
          blank: PB.calc.numberWrong('', roi), word: PB.calc.numberWrong('abc', roi),
          untouched: PB.calc.numberWrong('3000', { was: 3000, min: 1, max: 1000 }), touched: PB.calc.numberWrong('2999', { was: 3000, min: 1, max: 1000 }),
        });
    "#,
    );
    let Some(result) = super::page::run_node(&script, &json!({})) else { return };
    assert_eq!(result["fine"], json!(["", "", "", "", ""]));
    assert_eq!(result["cents"], "要在 0.05 ~ 0.95 之间(95¢ 填 0.95)");
    assert_eq!((&result["tiny"], &result["far"]), (&json!("要在 0.05 ~ 0.95 之间"), &json!("要在 0.05 ~ 0.95 之间")));
    assert_eq!((&result["many"], &result["none"], &result["part"]), (&json!("要在 1 ~ 500 之间"), &json!("要在 1 ~ 500 之间"), &json!("要填整数")));
    assert_eq!((&result["blank"], &result["word"]), (&json!("要填数字"), &json!("要填数字")));
    assert_eq!((&result["untouched"], &result["touched"]), (&json!(""), &json!("要在 1 ~ 1000 之间")));
}
