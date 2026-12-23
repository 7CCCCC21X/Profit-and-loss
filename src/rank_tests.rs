use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::cache::DB_FILE;
use crate::fixtures::*;
use crate::rounds::exposure;
use crate::store::tests::TempDir;

fn rate() -> Dec {
    d("0.25")
}

fn day(text: &str) -> Date {
    clock::parse_date(text).unwrap()
}

fn round_of(start: i64, state: State, win: Option<i64>, stats: &[(&str, Vec<i64>)]) -> RoundResult {
    let mut result = RoundResult::new(SERIES, start, state);
    result.stats = stats.iter().map(|(address, values)| (address.to_string(), values.clone())).collect();
    if let Some(win) = win {
        result.meta.insert("win".into(), json!(win));
    }
    result
}

fn total_of(totals: &Totals, address: &str, name: &str) -> i64 {
    totals[address][SUM_FIELDS.iter().position(|field| *field == name).unwrap()]
}

// --------------------------------------------------------------------------- //
// 汇总与排名
// --------------------------------------------------------------------------- //
#[test]
fn aggregate_and_rank() {
    let results = [
        round_of(1, State::Settled, None, &[
            (ME, rec(usd("10"), &[("maker_volume", usd("40")), ("fees", usd("2")), ("rebates", usd("1")), ("fills", 3), ("buy_a", usd("70")), ("sell_b", usd("30"))])),
            (OTHER, rec(usd("-12"), &[("maker_volume", usd("60")), ("fills", 3), ("buy_b", usd("100"))])),
        ]),
        round_of(2, State::Settled, None, &[
            (&recased(ME), rec(usd("-4"), &[("fees", usd("1")), ("fills", 1), ("buy_b", usd("10")), ("sell_a", usd("40"))])),
            (ME2, rec(usd("6"), &[("fills", 1), ("buy_a", usd("20"))])),
            (OTHER2, rec(0, &[("fills", 1), ("sell_a", usd("5"))])),
        ]),
        round_of(3, State::Open, None, &[(ME, rec(usd("999"), &[("fills", 1)]))]), // 未结算的不计
    ];
    let traders = aggregate(&results);
    assert_eq!(traders.len(), 4);
    let me = traders.iter().find(|trader| trader.address.to_lowercase() == ME).unwrap();
    assert_eq!((me.pnl, me.volume, me.maker_volume, me.fees, me.rebates, me.fills), (usd("6"), usd("150"), usd("40"), usd("3"), usd("1"), 4));
    assert_eq!((me.buy, me.sell), (usd("80"), usd("70")));
    assert_eq!((me.rounds, me.wins, me.losses), (2, 1, 1));
    assert_eq!(me.win_rate(), Some(d("0.5")));
    assert_eq!(me.margin(), Some(d("6") / d("150")));
    assert_eq!(me.maker_share(), Some(d("40") / d("150")));
    assert_eq!(me.address, ME); // 用第一次见到的写法
    let ranking = rank_traders(traders);
    // 盈亏相同(ME 与 ME2 都是 +6)时成交额大的在前
    assert_eq!(ranking.iter().map(|trader| trader.address.as_str()).collect::<Vec<_>>(), [ME, ME2, OTHER2, OTHER]);
    let empty = Trader { address: "0x".into(), ..Trader::default() };
    assert_eq!((empty.win_rate(), empty.margin(), empty.maker_share()), (None, None, None));
    // 盈亏、成交额都一样时按地址排(不分大小写), 这样每次的顺序都一样
    let tied = |address: &str| Trader { address: address.to_string(), pnl: 5, volume: 7, ..Trader::default() };
    let ordered = rank_traders(vec![tied("0xBB"), tied("0xaa"), tied("0xCc")]);
    assert_eq!(ordered.iter().map(|trader| trader.address.as_str()).collect::<Vec<_>>(), ["0xaa", "0xBB", "0xCc"]);
}

#[test]
fn sum_rounds_keeps_what_the_dashboard_needs() {
    let results = [
        // 第 1 轮 Up 胜: ME 净买 Up(押对), OTHER 净买 Down(押错), ME2 两边一样多(没有方向)
        round_of(1, State::Settled, Some(0), &[
            (ME, rec(usd("30"), &[("fills", 2), ("buy_a", usd("50")), ("buy_shares_a", usd("100")), ("buy_pre", usd("10")), ("buy_p1", usd("40"))])),
            (OTHER, rec(usd("-20"), &[("buy_b", usd("20")), ("buy_shares_b", usd("50")), ("buy_p5", usd("20"))])),
            (ME2, rec(usd("1"), &[("buy_a", usd("5")), ("buy_shares_a", usd("10")), ("buy_b", usd("5")), ("buy_shares_b", usd("10"))])),
        ]),
        // 第 2 轮 Down 胜: ME 买了 Up 又全卖了再买 Down(净方向 Down, 押对); OTHER 卖出 Up(相当于看跌, 押对)
        round_of(2, State::Settled, Some(1), &[
            (ME, rec(usd("-5"), &[("buy_a", usd("10")), ("buy_shares_a", usd("20")), ("sell_a", usd("8")), ("sell_shares_a", usd("20")), ("buy_b", usd("3")), ("buy_shares_b", usd("6"))])),
            (OTHER, rec(usd("7"), &[("sell_a", usd("7")), ("sell_shares_a", usd("10"))])),
        ]),
        // 第 3 轮平局: 不计入方向胜率
        round_of(3, State::Settled, Some(2), &[(ME, rec(0, &[("buy_a", usd("1")), ("buy_shares_a", usd("2"))]))]),
    ];
    let (mut totals, mut spelling) = sum_rounds(&results);
    let me = |name: &str, totals: &Totals| total_of(totals, ME, name);
    assert_eq!(["pnl", "rounds", "wins", "losses", "gain"].map(|name| me(name, &totals)), [usd("25"), 3, 1, 1, usd("30")]);
    assert_eq!((me("dir_rounds", &totals), me("dir_wins", &totals)), (2, 2));
    assert_eq!(["buy_a", "buy_shares_a", "sell_a", "buy_b"].map(|name| me(name, &totals)), [usd("61"), usd("122"), usd("8"), usd("3")]);
    assert_eq!(["buy_pre", "buy_p1", "fills"].map(|name| me(name, &totals)), [usd("10"), usd("40"), 2]);
    let other = |name: &str| total_of(&totals, OTHER, name);
    assert_eq!(["dir_rounds", "dir_wins", "gain", "pnl"].map(other), [2, 1, usd("7"), usd("-13")]);
    assert_eq!((total_of(&totals, ME2, "dir_rounds"), total_of(&totals, ME2, "rounds")), (0, 1));
    assert_eq!(spelling[ME], ME);
    assert_eq!((total_buy(&totals[ME]), total_sell(&totals[ME])), (usd("64"), usd("8")));
    assert_eq!(totals.keys().collect::<Vec<_>>(), [ME, OTHER, ME2], "按第一次出现的先后");
    // 接着往已有的合计里加(看板增量更新用)
    let more = round_of(4, State::Settled, Some(0), &[(&recased(ME), rec(usd("5"), &[("buy_a", usd("5")), ("buy_shares_a", usd("9"))]))]);
    sum_round(&more, &mut totals, &mut spelling);
    assert_eq!(totals[ME][s::PNL], usd("30"));
    assert_eq!(totals[ME][s::DIR_WINS], 3);
    assert_eq!(spelling[ME], ME, "写法以第一次见到的为准");
    assert_eq!(exposure(&rec(0, &[("buy_shares_a", 5), ("sell_shares_a", 7), ("buy_shares_b", 1)])), -3);
}

#[test]
fn day_slots_cover_the_local_day() {
    let slots = day_slots(day("2026-12-03"), &shanghai(), 300, 0).unwrap();
    assert_eq!(slots.len(), 288);
    assert_eq!((slots[0], slots[287]), (MIDNIGHT, MIDNIGHT + 86400 - 300));
    assert_eq!(day_slots(day("2026-12-02"), &Zone::utc(), 3600, 0).unwrap()[0] % 3600, 0);
    // 轮次不在整点对齐的系列
    let shifted = day_slots(day("2026-12-03"), &shanghai(), 900, 120).unwrap();
    assert_eq!(shifted.len(), 96);
    assert!(shifted.iter().all(|start| start % 900 == 120));
    assert!(shifted[0] >= MIDNIGHT && shifted[0] < MIDNIGHT + 900);
    // 夏令时开始的那天少一小时, 结束的那天多一小时
    let new_york = clock::resolve_zone("America/New_York").unwrap();
    assert_eq!(day_slots(day("2026-03-08"), &new_york, 300, 0).unwrap().len(), 23 * 12);
    assert_eq!(day_slots(day("2026-11-01"), &new_york, 300, 0).unwrap().len(), 25 * 12);
    // 1970 年以前的日子也照样对齐
    let old = day_slots(day("1969-12-31"), &Zone::utc(), 300, 120).unwrap();
    assert_eq!((old.len(), old[0]), (288, -86400 + 120));
}

#[test]
fn days_can_be_named() {
    let today = day("2026-12-03");
    for (text, expected) in [
        ("today", "2026-12-03"),
        ("今天", "2026-12-03"),
        ("Yesterday", "2026-12-02"),
        ("昨天", "2026-12-02"),
        ("前天", "2026-12-01"),
        ("-7", "2026-11-26"),
        ("-0", "2026-12-03"),
        (" 2026-11-30 ", "2026-11-30"),
    ] {
        assert_eq!(parse_day(text, today), Ok(day(expected)), "{text}");
    }
    assert_eq!(parse_day("tomorrow", today), Err(Error::usage("日期格式应为 YYYY-MM-DD: 'tomorrow'")));
    assert_eq!(parse_day(" -x ", today), Err(Error::usage("日期格式应为 YYYY-MM-DD: '-x'")));
    assert!(parse_day("-99999999999", today).is_err());
    assert_eq!(describe_days(&[today]), "2026-12-03");
    assert_eq!(describe_days(&[day("2026-12-01"), day("2026-12-02"), today]), "2026-12-01 ~ 2026-12-03(3 天合计)");
}

#[test]
fn series_info_comes_from_the_api() {
    assert_eq!(load_series_info(&FakeApi::new(), SERIES), Ok((300, 0, 2500)));
    let mut odd = FakeApi::new();
    (odd.interval, odd.rebate_bps) = (7 * 60, 0);
    assert_eq!(load_series_info(&odd, SERIES), Ok((420, MIDNIGHT % 420, 0)));
    assert_eq!(
        load_series_info(&FakeApi::new(), "missing"),
        Err(Error::usage("找不到市场系列 'missing'(BTC 5 分钟是 btc-updown-5m)"))
    );
    let mut loose = FakeApi::new();
    loose.interval = 0;
    assert_eq!(load_series_info(&loose, SERIES), Err(Error::usage("系列 btc-updown-5m 没有固定的轮次间隔, 无法按天排名")));
}

#[test]
fn series_settings_are_cached_for_a_day() {
    let cache = Cache::memory().unwrap();
    let loads = Mutex::new(0);
    let settings = |now: f64, online: bool, refresh: bool| {
        let mut connect = || Ok(());
        let mut load = || {
            *loads.lock().unwrap() += 1;
            Ok((300, 0, 2500 + *loads.lock().unwrap()))
        };
        let api: Option<&mut dyn FnMut() -> Res<()>> = if online { Some(&mut connect) } else { None };
        series_settings(&cache, SERIES, now, api, &mut load, refresh)
    };
    assert_eq!(settings(1000.0, false, false), Err(Error::usage("缓存里没有系列 btc-updown-5m 的信息, 请先联网运行一次")));
    assert_eq!(settings(1000.0, true, false), Ok((300, 0, 2501)));
    assert_eq!(settings(1000.0 + SERIES_INFO_TTL as f64, true, false), Ok((300, 0, 2501)), "一天之内不再问");
    assert_eq!(settings(1e9, false, false), Ok((300, 0, 2501)), "离线时多旧的都用");
    assert_eq!(settings(1001.0 + SERIES_INFO_TTL as f64, true, false), Ok((300, 0, 2502)), "过了一天重新读");
    assert_eq!(settings(1002.0 + SERIES_INFO_TTL as f64, true, true), Ok((300, 0, 2503)), "要求刷新时重新读");
    assert_eq!(*loads.lock().unwrap(), 3);
    // 连不上接口(比如没有 Key)时把原因报出来, 不去读
    let mut refuse = || Err(Error::usage("没有 Key"));
    let mut load = || panic!("不该读");
    let failed = series_settings(&cache, "another", 0.0, Some(&mut refuse), &mut load, false);
    assert_eq!(failed, Err(Error::usage("没有 Key")));
}

#[test]
fn names_are_looked_up_in_order() {
    let mut api = FakeApi::new().name(ME, "alice").name(OTHER, "");
    api.names.insert(ME2.to_string(), "bob".to_string());
    let stranger = format!("0x{}", "99".repeat(20));
    let asked = [OTHER.to_string(), stranger.clone(), ME.to_string(), ME2.to_string()];
    for workers in [1, 3, 50] {
        let found = fetch_names(&api, &asked, workers);
        // 查不到账户的记成空的(同样缓存, 免得反复查)
        let expected = [(OTHER, ""), (stranger.as_str(), ""), (ME, "alice"), (ME2, "bob")];
        assert_eq!(found, expected.map(|(address, name)| (address.to_string(), name.to_string())), "{workers} 路");
    }
    assert!(fetch_names(&api, &[], 4).is_empty());
    assert_eq!(api.count("/account/"), 12);
}

// --------------------------------------------------------------------------- //
// 整条命令
// --------------------------------------------------------------------------- //
/// 北京时间 12-03 00:20
const NOW: i64 = MIDNIGHT + 20 * 60;

struct Done {
    result: Res<()>,
    out: String,
    err: String,
}

fn run_at(argv: &[&str], api: Option<&FakeApi>, cache: Option<&Cache>, now: i64) -> Done {
    let argv: Vec<String> = argv.iter().chain(&["--tz", "UTC+8"]).map(|part| part.to_string()).collect();
    let options = crate::cli::parse_rank(&argv).unwrap_or_else(|err| panic!("参数 {argv:?} 没解析出来: {err}"));
    let source = match api {
        Some(api) => Source::Ready(api),
        None => Source::Connect { base_url: api::MAINNET_URL.to_string(), api_key: None },
    };
    let mut out = Vec::new();
    let mut err = String::new();
    let mut log = |message: &str| {
        err.push_str(message);
        err.push('\n');
    };
    let result = run(&options, source, Some(now * 1_000_000), cache, None, Io { out: &mut out, log: &mut log });
    Done { result, out: String::from_utf8(out).unwrap(), err }
}

fn run_cli(argv: &[&str], api: &FakeApi, cache: &Cache) -> Done {
    let done = run_at(argv, Some(api), Some(cache), NOW);
    assert_eq!(done.result, Ok(()), "{argv:?}");
    done
}

/// 00:20 时: 00:00 和 00:05 两轮已结算, 00:10 那轮结束了但还没结算, 00:15 那轮还没结束。
fn today_api() -> FakeApi {
    let second = || make_market(2, MIDNIGHT + 300, Some("Down"));
    FakeApi::new()
        .round(MIDNIGHT, simple_round(MIDNIGHT, Some("Up"), 1)) // ME +48
        .round(
            MIDNIGHT + 300, // ME -50, ME2 +4.8
            vec![taker_buy(second(), ME, UP, "100", "0.5"), taker_buy_from(second(), ME2, DOWN, "10", "0.5", OTHER2, AT)],
        )
        .round(MIDNIGHT + 600, simple_round(MIDNIGHT + 600, None, 3))
        .round(MIDNIGHT + 900, simple_round(MIDNIGHT + 900, Some("Up"), 4)) // 不该被请求
        .name(ME, "alice")
        .name(OTHER, "bob")
}

fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}

fn columns(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

fn ranking_of(out: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(out).unwrap()["ranking"].as_array().unwrap().clone()
}

#[test]
fn today_ranking_and_cache_reuse() {
    let cache = Cache::memory().unwrap();
    let api = today_api();
    let stranger = format!("0x{}", "ee".repeat(20));
    let done = run_cli(&["--losers", "-a", &format!("{ME},{stranger}")], &api, &cache);
    let (out, err) = (done.out, done.err);
    assert_eq!(sorted(api.asked_rounds()), [slug_of(MIDNIGHT), slug_of(MIDNIGHT + 300), slug_of(MIDNIGHT + 600)]);
    let lines: Vec<&str> = out.split('\n').collect();
    assert_eq!(lines[0], "Predict.fun btc-updown-5m 盈利地址排行榜(单位 USDT)");
    assert_eq!(lines[1], "日期: 2026-12-03   时区: UTC+08:00   按每轮开始时间归属日期");
    assert_eq!(lines[2], "已结算 2 / 288 轮(统计到 12-03 00:05 开始的那一轮)");
    assert_eq!(lines[3], "参与地址 4 个: 盈利 2 / 亏损 2   市场成交额 105.00   手续费合计 2.10");
    assert_eq!(lines[4], "");
    assert!(out.contains("[注意] 有 286 轮还没结束或尚未结算, 未计入"));
    assert_eq!(err, "需要拉取 3 轮(已缓存 0 轮), 8 路并行…\n  已完成 3/3 轮, 用时 0 秒, 预计还需 0 秒\n");
    let begin = lines.iter().position(|line| *line == "盈利榜 Top 4").unwrap();
    let top = &lines[begin + 3..begin + 7];
    // ME2: 花 5 买到 9.8 份 Down, Down 胜 -> +4.8
    // OTHER: 第一轮 -49.5; 第二轮收 50, 欠的 100 份 Up 和返佣的 0.5 份 Up 都归零 -> +50
    // ME: +48 - 50;  OTHER2: 收 5, 欠 10 份 Down(-10), 返佣 0.05 份 Down -> -4.95
    assert_eq!(top.iter().map(|line| columns(line)[1]).collect::<Vec<_>>(), [ME2, OTHER, ME, OTHER2]);
    assert_eq!(top.iter().map(|line| columns(line)[2]).collect::<Vec<_>>(), ["-", "bob", "alice", "-"]);
    assert_eq!(top.iter().map(|line| columns(line)[3]).collect::<Vec<_>>(), ["+4.80", "+0.50", "-2.00", "-4.95"]);
    assert_eq!(columns(lines[begin + 1]), HEADERS);
    // 成交额 / 买入额 / 卖出额: ME2 只买了 5; OTHER 两轮各挂单卖出 50; ME 两轮各买 50; OTHER2 挂单卖出 5
    assert_eq!(
        top.iter().map(|line| columns(line)[6..9].to_vec()).collect::<Vec<_>>(),
        [["5.00", "5.00", "0.00"], ["100.00", "0.00", "100.00"], ["100.00", "100.00", "0.00"], ["5.00", "0.00", "5.00"]]
    );
    // 整行: 排名、轮数、胜率、利润率、挂单占比、手续费、返佣(返佣按发的时候值多少算: 两轮各 0.5 份 × 0.5)
    assert_eq!(columns(top[1]), ["2", OTHER, "bob", "+0.50", "2", "50.0%", "100.00", "0.00", "100.00", "0.5%", "100.0%", "0.00", "0.50"]);
    assert_eq!(columns(top[2]), ["3", ME, "alice", "-2.00", "2", "50.0%", "100.00", "100.00", "0.00", "-2.0%", "0.0%", "2.00", "0.00"]);
    let losers = lines.iter().position(|line| *line == "亏损榜 Top 2").unwrap();
    assert_eq!(lines[losers - 1], "");
    assert_eq!([columns(lines[losers + 3])[..2].to_vec(), columns(lines[losers + 4])[..2].to_vec()], [["4", OTHER2], ["3", ME]]);
    let picked = lines.iter().position(|line| *line == "指定地址").unwrap();
    assert_eq!(columns(lines[picked + 3])[..3], ["3", ME, "alice"]);
    assert_eq!(lines[picked + 4], format!("{stranger}: 所选日期在已结算的轮次里没有成交"));
    assert_eq!(lines[picked + 5], "[注意] 有 286 轮还没结束或尚未结算, 未计入");
    assert_eq!(lines[picked + 6..], [""], "最后以换行结束");

    // 第二次运行: 已结算的两轮直接读缓存, 只重新拉还没结算的那一轮; 昵称也不再查
    let api2 = today_api();
    let again = run_cli(&["--losers", "-a", ME], &api2, &cache);
    assert_eq!(api2.asked_rounds(), [slug_of(MIDNIGHT + 600)]);
    assert_eq!((api2.count("/series/"), api2.count("/account/")), (0, 0));
    assert!(again.err.contains("需要拉取 1 轮(已缓存 2 轮)"));
    assert!(again.out.contains("+4.80") && again.out.contains("alice"));
    assert_eq!(again.out.replace(&format!("{stranger}: 所选日期在已结算的轮次里没有成交\n"), ""), out.replace(&format!("{stranger}: 所选日期在已结算的轮次里没有成交\n"), ""));
}

#[test]
fn later_run_picks_up_newly_settled_rounds() {
    let cache = Cache::memory().unwrap();
    run_cli(&[], &today_api(), &cache);
    let api = today_api();
    api.set_round(MIDNIGHT + 600, simple_round(MIDNIGHT + 600, Some("Up"), 3)); // 现在结算了
    let later = run_at(&[], Some(&api), Some(&cache), MIDNIGHT + 26 * 60);
    assert!(later.out.contains("已结算 4 / 288 轮"));
    assert_eq!(sorted(api.asked_rounds()), [slug_of(MIDNIGHT + 600), slug_of(MIDNIGHT + 900)]);
}

#[test]
fn yesterday_missing_rounds_are_remembered() {
    let cache = Cache::memory().unwrap();
    let api = FakeApi::new().round(MIDNIGHT - 86400, simple_round(MIDNIGHT - 86400, Some("Up"), 1));
    let out = run_cli(&["--date", "yesterday", "--workers", "4"], &api, &cache).out;
    assert_eq!(api.count("/orders/matches"), 288);
    assert!(out.contains("日期: 2026-12-02"));
    assert!(out.contains("已结算 1 / 1 轮")); // 其余 287 个时间点没有轮次, 不算在总数里
    assert!(!out.contains("[注意]"));
    let api2 = FakeApi::new();
    let out2 = run_cli(&["--date", "昨天"], &api2, &cache).out;
    // 结束超过 1 小时还查不到的轮次已记入缓存; 只有最近 1 小时内的 8 个时间点会再查一次
    assert_eq!(api2.count("/orders/matches"), 8);
    assert!(out2.contains("已结算 1 / 1 轮"));
}

#[test]
fn multi_day_board() {
    let cache = Cache::memory().unwrap();
    let api = FakeApi::new()
        .round(MIDNIGHT - 86400, simple_round(MIDNIGHT - 86400, Some("Up"), 1))
        .round(MIDNIGHT, simple_round(MIDNIGHT, Some("Up"), 1));
    let done = run_cli(&["--days", "2", "--json", "--quiet"], &api, &cache);
    assert_eq!(done.err, "");
    let data: Value = serde_json::from_str(&done.out).unwrap();
    assert_eq!(data["days"], json!(["2026-12-02", "2026-12-03"]));
    assert_eq!(data["settledRounds"], 2);
    assert_eq!(data["ranking"][0]["address"], ME);
    assert_eq!(data["ranking"][0]["pnl"], 96.0);
    assert_eq!(data["ranking"][0]["rounds"], 2);
    let text = run_cli(&["--days", "2", "--date=-0", "--quiet"], &api, &cache).out;
    assert!(text.contains("日期: 2026-12-02 ~ 2026-12-03(2 天合计)   时区: UTC+08:00"));
}

#[test]
fn json_and_csv() {
    let cache = Cache::memory().unwrap();
    let folder = TempDir::new("rank-csv");
    let path = folder.0.join("rank.csv");
    let done = run_cli(&["--json", "--top", "2", "--csv", path.to_str().unwrap(), "--quiet"], &today_api(), &cache);
    let data: Value = serde_json::from_str(&done.out).unwrap();
    assert_eq!((&data["accounts"], &data["settledRounds"], &data["totalRounds"]), (&json!(4), &json!(2), &json!(288)));
    assert_eq!(ranking_of(&done.out).len(), 2);
    assert_eq!((&data["ranking"][0]["address"], &data["ranking"][0]["pnl"]), (&json!(ME2), &json!(4.8)));
    assert_eq!(data["ranking"][0]["name"], Value::Null); // 查不到昵称
    assert_eq!(data["marketVolume"], 105.0);
    assert_eq!((&data["ranking"][0]["buyVolume"], &data["ranking"][0]["sellVolume"]), (&json!(5.0), &json!(0.0)));
    assert_eq!(
        data.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["series", "days", "timezone", "totalRounds", "settledRounds", "waitingRounds", "failedRounds", "uncachedRounds", "accounts", "marketVolume", "totalFees", "ranking"]
    );
    assert!(done.out.starts_with("{\n  \"series\": \"btc-updown-5m\",\n  \"days\": [\n    \"2026-12-03\"\n  ],\n  \"timezone\": \"UTC+08:00\",\n"));
    assert_eq!(
        data["ranking"][1],
        json!({"rank": 2, "address": OTHER, "name": "bob", "pnl": 0.5, "rounds": 2, "wins": 1, "losses": 1, "winRate": 0.5,
               "volume": 100.0, "buyVolume": 0.0, "sellVolume": 100.0, "makerVolume": 100.0, "margin": 0.005, "fees": 0.0,
               "rebates": 0.5, "fills": 2})
    );
    let table = std::fs::read(&path).unwrap();
    assert_eq!(table[..3], [0xEF, 0xBB, 0xBF], "带 BOM, Excel 打开中文不乱码");
    let text = String::from_utf8(table[3..].to_vec()).unwrap();
    let rows: Vec<Vec<&str>> = text.split("\r\n").map(|line| line.split(',').collect()).collect();
    assert_eq!(rows[0], ["rank", "address", "name", "pnl", "rounds", "wins", "losses", "winRate", "volume", "buyVolume", "sellVolume", "makerVolume", "margin", "fees", "rebates", "fills"]);
    assert_eq!(rows[1..5].iter().map(|row| row[1]).collect::<Vec<_>>(), [ME2, OTHER, ME, OTHER2]); // CSV 里是全部地址
    assert_eq!(rows[1..5].iter().map(|row| row[2]).collect::<Vec<_>>(), ["", "bob", "", ""]); // 昵称只查榜上显示的那几个
    assert_eq!((rows[3][3], rows[3][4]), ("-2.0", "2"));
    assert_eq!(rows[2][8..11], ["100.0", "0.0", "100.0"]);
    assert_eq!(rows[5..], [[""]], "最后一行也以换行结束");
    let all = run_cli(&["--json", "--all", "--top", "1", "--quiet"], &today_api(), &cache).out;
    assert_eq!(ranking_of(&all).len(), 4);
    // 导出完整排名时, 榜上没显示出来的地址也填上本地缓存里已经有的昵称(不为它们去接口查);
    // 昵称写成公式样子的, CSV 里前面加 ', 表格软件不会去算它; 亏的钱照样是负数
    cache.save_names(&[(ME, "=HYPERLINK(\"http://x\")"), (OTHER2, "carol")], NOW as f64).unwrap();
    let api = today_api();
    let named = run_cli(&["--json", "--all", "--top", "1", "--csv", path.to_str().unwrap(), "--quiet"], &api, &cache).out;
    let names: Vec<Value> = ranking_of(&named).iter().map(|row| row["name"].clone()).collect();
    assert_eq!(names, [Value::Null, json!("bob"), json!("=HYPERLINK(\"http://x\")"), json!("carol")]);
    assert_eq!(api.count("/account/"), 0, "只显示第一名, 它的昵称已经缓存过了: 一个都不用去接口查");
    let text = String::from_utf8(std::fs::read(&path).unwrap()[3..].to_vec()).unwrap();
    let rows: Vec<Vec<&str>> = text.split("\r\n").map(|line| line.split(',').collect()).collect();
    assert_eq!(rows[1..5].iter().map(|row| row[2]).collect::<Vec<_>>(), ["", "bob", "\"'=HYPERLINK(\"\"http://x\"\")\"", "carol"]);
    assert_eq!(rows[3][3], "-2.0");
    // 只要 --json --all、只要 --csv, 也都填上
    let json_only = run_cli(&["--json", "--all", "--top", "1", "--quiet"], &today_api(), &cache).out;
    assert_eq!(ranking_of(&json_only).iter().map(|row| row["name"].clone()).collect::<Vec<_>>(), names);
    std::fs::remove_file(&path).unwrap();
    run_cli(&["--top", "1", "--csv", path.to_str().unwrap(), "--quiet"], &today_api(), &cache);
    let text = String::from_utf8(std::fs::read(&path).unwrap()[3..].to_vec()).unwrap();
    let rows: Vec<Vec<&str>> = text.split("\r\n").map(|line| line.split(',').collect()).collect();
    assert_eq!(rows[1..5].iter().map(|row| row[2]).collect::<Vec<_>>(), ["", "bob", "\"'=HYPERLINK(\"\"http://x\"\")\"", "carol"]);
    // 只看前几名(不导出全部)时不用去填; 说了不要昵称就一个都不填
    let top = run_cli(&["--json", "--top", "2", "--quiet"], &today_api(), &cache).out;
    assert_eq!(ranking_of(&top).iter().map(|row| row["name"].clone()).collect::<Vec<_>>(), [Value::Null, json!("bob")]);
    let bare = run_cli(&["--json", "--all", "--no-names", "--quiet"], &today_api(), &cache).out;
    assert!(ranking_of(&bare).iter().all(|row| row["name"].is_null()));
    // 写不了文件: 报错而不是装作没事
    let nowhere = folder.0.join("no-such-folder").join("rank.csv");
    let failed = run_at(&["--csv", nowhere.to_str().unwrap(), "--quiet"], Some(&today_api()), Some(&cache), NOW);
    assert!(matches!(&failed.result, Err(Error::Usage(message)) if message.starts_with("写不了文件 ")), "{:?}", failed.result);
    // 不加 --quiet 时会说一声写到哪了
    let said = run_cli(&["--csv", path.to_str().unwrap()], &today_api(), &cache).err;
    assert!(said.ends_with(&format!("完整排名已写入 {}\n", path.display())), "{said}");
}

#[test]
fn offline_mode() {
    let cache = Cache::memory().unwrap();
    let nothing = run_at(&["--offline"], None, Some(&cache), NOW); // 缓存里连系列信息都没有
    assert_eq!(nothing.result, Err(Error::usage("缓存里没有系列 btc-updown-5m 的信息, 请先联网运行一次")));
    run_cli(&["--quiet"], &today_api(), &cache);
    let api = FakeApi::new();
    let out = run_cli(&["--offline"], &api, &cache).out;
    assert!(api.calls().is_empty());
    assert!(out.contains("已结算 2 / 288 轮"));
    assert!(out.contains("[注意] 有 1 轮不在缓存里(离线模式), 未计入"));
    // 离线时 --refresh 不会把缓存删掉
    let kept = run_cli(&["--offline", "--refresh"], &api, &cache).out;
    assert_eq!(kept, out);
}

#[test]
fn cached_day_needs_no_api_key() {
    let cache = Cache::memory().unwrap();
    let yesterday = MIDNIGHT - 86400;
    for start in day_slots(day("2026-12-02"), &shanghai(), 300, 0).unwrap() {
        let mut result = RoundResult::new(SERIES, start, if start == yesterday { State::Settled } else { State::Missing });
        (result.market_id, result.result, result.events) = (Some(1), "Up".to_string(), 1);
        if start == yesterday {
            result.stats.insert(ME.to_string(), rec(usd("48"), &[("fees", usd("1")), ("fills", 1), ("buy_a", usd("50"))]));
        }
        cache.save_round(&result, 1.0).unwrap();
    }
    cache.save_series_info(SERIES, 300, 0, 2500, NOW as f64).unwrap();
    let done = run_at(&["--date", "yesterday"], None, Some(&cache), NOW);
    assert_eq!(done.result, Ok(()));
    assert!(done.out.contains("+48.00") && done.out.contains("已结算 1 / 1 轮"));
    assert_eq!(done.err, "");
    // 今天还有没缓存的轮次, 就必须有 Key 了
    let failed = run_at(&[], None, Some(&cache), NOW).result.unwrap_err();
    assert_eq!(
        failed.line(),
        "错误: 缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请); 只看已缓存的日期可以加 --offline"
    );
    assert_eq!(failed.exit_code(), 2);
    // 测试网不需要 Key
    assert!(build_client(api::TESTNET_URL, None, 8).is_ok());
    assert!(build_client(api::MAINNET_URL, Some(String::new()), 8).is_err());
    assert!(build_client(api::MAINNET_URL, Some("test-key".into()), 8).is_ok());
}

#[test]
fn sync_rounds_reports_progress_and_can_be_stopped() {
    let cache = Cache::memory().unwrap();
    let api = today_api().failing(slug_of(MIDNIGHT + 900), 500);
    let starts = [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600, MIDNIGHT + 900, MIDNIGHT + 1200];
    let rebate = rate();
    let job = |cache, api, now_ts, workers| Sync { cache, api, series: SERIES, interval: 300, rebate_rate: &rebate, now_ts, workers };
    let mut seen = Vec::new();
    let mut said = Vec::new();
    let mut progress = |done: usize, total: usize| seen.push((done, total));
    let mut log = |message: &str| said.push(message.to_string());
    let report = sync_rounds(&job(&cache, &api, (MIDNIGHT + 1700) as f64, 2), &starts, Some(&mut log), Some(&mut progress), None).unwrap();
    // 两轮已结算, 一轮没结算, 一轮拉取失败, 最后一轮查不到(结束还不到 1 小时, 先不记为不存在)
    assert_eq!(report, SyncReport { fetched: 2, open: 1, failed: 1, absent: 1, foreign: 0 });
    assert_eq!(seen, (1..=5).map(|done| (done, 5)).collect::<Vec<_>>());
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said.contains(&format!("[注意] {}-{} 拉取失败: boom", SERIES, MIDNIGHT + 900)), "{said:?}");
    assert_eq!(said[1], "  已完成 5/5 轮, 用时 0 秒, 预计还需 0 秒");
    assert_eq!(cache.cached_starts(SERIES, &starts).unwrap(), HashSet::from([MIDNIGHT, MIDNIGHT + 300]));
    assert_eq!(cache.load_rounds(SERIES, &[MIDNIGHT]).unwrap()[&MIDNIGHT].meta["win"], 0);
    assert_eq!(sync_rounds(&job(&cache, &api, 0.0, 8), &[], None, None, None), Ok(SyncReport::default()));
    // 结束超过 1 小时还查不到 -> 记为不存在
    let quiet = today_api();
    sync_rounds(&job(&cache, &quiet, (MIDNIGHT + 1500 + 3600) as f64, 8), &[MIDNIGHT + 1200], None, None, None).unwrap();
    assert_eq!(cache.load_rounds(SERIES, &[MIDNIGHT + 1200]).unwrap()[&(MIDNIGHT + 1200)].state, State::Missing);
    // 要求停下: 报"已中断", 而且不再往下拉
    let stop = AtomicBool::new(true);
    let fresh = Cache::memory().unwrap();
    let busy = today_api();
    let stopped = sync_rounds(&job(&fresh, &busy, (MIDNIGHT + 1700) as f64, 1), &starts, None, None, Some(&stop));
    assert_eq!(stopped, Err(Error::Cancelled(SERIES.to_string())));
    // 很多轮、很多路: 一轮不多一轮不少
    let many: Vec<i64> = (0..200).map(|index| MIDNIGHT + 3000 + index * 300).collect();
    let crowd = many.iter().fold(FakeApi::new(), |api, start| api.round(*start, simple_round(*start, Some("Up"), *start)));
    let wide = Cache::memory().unwrap();
    let mut said = Vec::new();
    let mut log = |message: &str| said.push(message.to_string());
    let report = sync_rounds(&job(&wide, &crowd, (MIDNIGHT + 86400) as f64, 16), &many, Some(&mut log), None, None).unwrap();
    assert_eq!(report, SyncReport { fetched: 200, ..SyncReport::default() });
    assert_eq!(sorted(crowd.asked_rounds()), sorted(many.iter().map(|start| slug_of(*start)).collect()));
    assert_eq!(wide.cached_starts(SERIES, &many).unwrap().len(), 200);
    assert_eq!(said.len(), 20, "每 10 轮说一次进度");
}

#[test]
fn worker_threads_compute_with_28_digits_like_the_original() {
    // 手续费 1/3 份、成交价 1/3: 60 位和 28 位精度下乘出来的数在很后面的位上不一样,
    // 但缓存里只存到百万分之一, 所以两种精度下这一轮的结果应该一样 —— 这里要验的是线程里确实换了精度
    let seen = Mutex::new(Vec::new());
    struct Spy<'a>(&'a FakeApi, &'a Mutex<Vec<u64>>);
    impl Api for Spy<'_> {
        fn get(&self, path: &str, query: &Query) -> Result<Value, ApiError> {
            self.1.lock().unwrap().push(dec::precision());
            self.0.get(path, query)
        }
    }
    let api = today_api();
    let cache = Cache::memory().unwrap();
    let rebate = rate();
    let job = Sync { cache: &cache, api: &Spy(&api, &seen), series: SERIES, interval: 300, rebate_rate: &rebate, now_ts: NOW as f64, workers: 3 };
    sync_rounds(&job, &[MIDNIGHT, MIDNIGHT + 300], None, None, None).unwrap();
    assert_eq!(*seen.lock().unwrap(), [dec::THREAD_PREC, dec::THREAD_PREC]);
    assert_eq!(dec::precision(), dec::PREC, "调用的这个线程不受影响");
}

#[test]
fn refresh_refetches_everything() {
    let cache = Cache::memory().unwrap();
    run_cli(&["--quiet"], &today_api(), &cache);
    let api = today_api();
    api.set_round(MIDNIGHT, vec![taker_buy(make_market(1, MIDNIGHT, Some("Up")), ME, UP, "200", "0.5")]);
    let out = run_cli(&["--refresh", "--json", "--all", "--quiet"], &api, &cache).out;
    assert_eq!(api.count("/orders/matches"), 3);
    assert_eq!(api.count("/series/"), 2);
    let me = ranking_of(&out).into_iter().find(|row| row["address"] == ME).unwrap();
    assert_eq!(me["pnl"], 46.0); // 196 - 100 - 50
}

#[test]
fn failed_round_is_reported_and_retried_next_time() {
    let cache = Cache::memory().unwrap();
    let api = today_api().failing(slug_of(MIDNIGHT + 300), 500);
    let done = run_cli(&[], &api, &cache);
    assert!(done.out.contains("已结算 1 / 288 轮"));
    assert!(done.out.contains("[注意] 有 1 轮拉取失败, 未计入, 重新运行会再试"));
    assert!(done.err.contains(&format!("[注意] {}-{} 拉取失败: boom", SERIES, MIDNIGHT + 300)));
    assert!(run_cli(&[], &today_api(), &cache).out.contains("已结算 2 / 288 轮"));
}

#[test]
fn auth_error_aborts() {
    let cache = Cache::memory().unwrap();
    for status in [401, 403] {
        let api = today_api().failing(slug_of(MIDNIGHT), status);
        let failed = run_at(&[], Some(&api), Some(&cache), NOW).result.unwrap_err();
        assert!(matches!(&failed, Error::Api(err) if err.status == status), "{failed:?}");
        assert_eq!((failed.line().as_str(), failed.exit_code()), ("接口错误: boom", 1));
    }
}

#[test]
fn no_names_option_and_rebate_override() {
    let cache = Cache::memory().unwrap();
    let api = today_api();
    let out = run_cli(&["--no-names", "--maker-rebate-bps", "0", "--json", "--all", "--quiet"], &api, &cache).out;
    assert_eq!(api.count("/account/"), 0);
    let other = ranking_of(&out).into_iter().find(|row| row["address"] == OTHER).unwrap();
    assert_eq!(other["pnl"], 0.0); // 没有返佣: -50 + 50
    assert_eq!(other["rebates"], 0.0);
    assert_eq!(other["name"], Value::Null);
    // 负的返佣比例当作 0
    let fresh = Cache::memory().unwrap();
    let negative = run_cli(&["--no-names", "--maker-rebate-bps", "-5", "--json", "--all", "--quiet"], &today_api(), &fresh).out;
    assert_eq!(negative, out);
}

#[test]
fn empty_day_and_argument_errors() {
    let cache = Cache::memory().unwrap();
    let out = run_cli(&["--date", "2026-12-04"], &FakeApi::new(), &cache).out; // 明天: 一轮都没开始
    assert_eq!(
        out,
        "Predict.fun btc-updown-5m 盈利地址排行榜(单位 USDT)\n日期: 2026-12-04   时区: UTC+08:00   按每轮开始时间归属日期\n\
         已结算 0 / 288 轮\n所选日期还没有已结算的轮次。\n[注意] 有 288 轮还没结束或尚未结算, 未计入\n"
    );
    for (argv, message) in [
        (vec!["--days", "0"], "--days 至少为 1"),
        (vec!["--top", "0"], "--top 至少为 1"),
        (vec!["--top", "-3"], "--top 至少为 1"),
        (vec!["--workers", "0"], "--workers 至少为 1"),
        (vec!["--series", "a,b"], "--series 只能指定一个系列"),
        (vec!["--series", "  "], "--series 只能指定一个系列"),
        (vec!["--date", "someday"], "日期格式应为 YYYY-MM-DD: 'someday'"),
        (vec!["-a", "0x12"], "地址格式不正确: '0x12'(应为 0x 开头的 40 位十六进制)"),
        (vec!["--series", "missing", "--refresh"], "找不到市场系列 'missing'(BTC 5 分钟是 btc-updown-5m)"),
        (vec!["--tz", "Mars/Olympus"], "无法识别时区 'Mars/Olympus': 可以用 Asia/Shanghai 这样的名称, 或 UTC+8 这种写法"),
    ] {
        let mut argv = argv;
        if argv[0] == "--tz" {
            // run_at 会在后面再加一个 --tz, 这里要让前面这个生效
            let options = crate::cli::parse_rank(&argv.iter().map(|part| part.to_string()).collect::<Vec<_>>()).unwrap();
            let mut out = Vec::new();
            let failed = run(&options, Source::Ready(&FakeApi::new()), Some(NOW * 1_000_000), Some(&cache), None, Io { out: &mut out, log: &mut |_| {} });
            assert_eq!(failed, Err(Error::usage(message)));
            continue;
        }
        argv.push("--quiet");
        let failed = run_at(&argv, Some(&FakeApi::new()), Some(&cache), NOW);
        assert_eq!(failed.result, Err(Error::usage(message)), "{argv:?}");
        assert_eq!(failed.out, "", "{argv:?}");
    }
}

#[test]
fn the_cache_file_is_created_even_when_the_key_is_missing() {
    let folder = TempDir::new("rank-main");
    let options = Options { cache_dir: folder.0.join("c"), ..Options::default() };
    let source = Source::Connect { base_url: api::MAINNET_URL.to_string(), api_key: None };
    let mut out = Vec::new();
    let failed = run(&options, source, Some(NOW * 1_000_000), None, None, Io { out: &mut out, log: &mut |_| {} }).unwrap_err();
    assert!(failed.line().starts_with("错误: 缺少 API Key: 请设置环境变量 PREDICT_API_KEY"));
    assert!(folder.0.join("c").join(DB_FILE).exists());
    assert!(out.is_empty());
}

#[test]
fn stopping_before_anything_is_fetched() {
    let cache = Cache::memory().unwrap();
    let api = today_api();
    let stop = AtomicBool::new(true);
    let options = crate::cli::parse_rank(&["--tz".to_string(), "UTC+8".to_string()]).unwrap();
    let mut out = Vec::new();
    let mut said = Vec::new();
    let mut log = |message: &str| said.push(message.to_string());
    let stopped = run(&options, Source::Ready(&api), Some(NOW * 1_000_000), Some(&cache), Some(&stop), Io { out: &mut out, log: &mut log });
    let failed = stopped.unwrap_err();
    assert_eq!((failed.line().as_str(), failed.exit_code()), ("已中断(已算完的轮次都存进缓存了, 重新运行会接着拉)", 130));
    assert!(out.is_empty(), "中断了就不出排行榜");
}

#[test]
fn command_line_options() {
    let parse = |argv: &[&str]| crate::cli::parse_rank(&argv.iter().map(|part| part.to_string()).collect::<Vec<_>>());
    let plain = parse(&["--tz", "UTC", "--cache-dir", "somewhere"]).unwrap();
    assert_eq!((plain.date.as_str(), plain.days, plain.top, plain.workers), ("today", 1, DEFAULT_TOP, DEFAULT_WORKERS));
    assert_eq!((plain.losers, plain.refresh, plain.offline, plain.no_names, plain.json, plain.all, plain.quiet), (false, false, false, false, false, false, false));
    assert_eq!((plain.series.as_str(), plain.tz.as_str(), plain.csv.clone(), plain.maker_rebate_bps), (api::DEFAULT_SERIES, "UTC", None, None));
    assert_eq!(plain.cache_dir, PathBuf::from("somewhere"));
    assert!(plain.addresses.is_empty());
    // -N 表示 N 天前: 负号开头的值也认
    assert_eq!(parse(&["--date", "-3"]).unwrap().date, "-3");
    assert_eq!(parse(&["--date=-3"]).unwrap().date, "-3");
    assert_eq!(parse(&["--date", "昨天"]).unwrap().date, "昨天");
    let full = parse(&[
        "--date", "2026-12-01", "--days", "3", "--top", "5", "--losers", "-a", ME, "--address", &format!("{ME2},{OTHER}"), "--refresh",
        "--offline", "--no-names", "--workers", "2", "--csv", "out.csv", "--json", "--all", "--maker-rebate-bps", "-1", "--quiet",
        "--series", "eth-updown-15m", "--cache-dir", "",
    ])
    .unwrap();
    assert_eq!((full.date.as_str(), full.days, full.top, full.workers, full.maker_rebate_bps), ("2026-12-01", 3, 5, 2, Some(-1)));
    assert!(full.losers && full.refresh && full.offline && full.no_names && full.json && full.all && full.quiet);
    assert_eq!(full.addresses, [ME.to_string(), format!("{ME2},{OTHER}")]);
    assert_eq!((full.csv, full.series.as_str()), (Some(PathBuf::from("out.csv")), "eth-updown-15m"));
    assert_eq!(full.cache_dir, PathBuf::from("cache"), "空的数据目录等于没给");
    // 选项可以只写前几个字母, 只要不和别的混
    assert!(parse(&["--los", "--off", "--no-n"]).unwrap().losers);
    assert!(parse(&["--da", "today"]).is_err(), "--date 还是 --days?");
    assert!(parse(&["--days", "two"]).is_err());
    assert!(parse(&["--nonsense"]).is_err());
}

/// 平台把轮次换到新协议上以后, 老接口给的成交是空的: 说一声有几轮读不了, 不当成没人交易, 也不存。
#[test]
fn rounds_on_the_new_protocol_are_said_and_not_stored() {
    let cache = Cache::memory().unwrap();
    let moved = || {
        let mut api = today_api();
        api.rounds.lock().unwrap().remove(&slug_of(MIDNIGHT + 300));
        api.categories.insert(
            slug_of(MIDNIGHT + 300),
            json!({"protocol": "PREDICT", "markets": [make_market(2, MIDNIGHT + 300, Some("Down"))]}),
        );
        api
    };
    let out = run_cli(&[], &moved(), &cache).out;
    assert!(out.contains("已结算 1 / 288 轮"), "{out}");
    assert!(out.contains("[注意] 有 1 轮在 Predict 的新协议上成交, 这一版还读不了它们的成交, 未计入"), "{out}");
    let api = moved();
    let data: Value = serde_json::from_str(&run_cli(&["--json", "--quiet"], &api, &cache).out).unwrap();
    assert_eq!((&data["foreignRounds"], &data["settledRounds"]), (&json!(1), &json!(1)));
    assert!(api.asked_rounds().contains(&slug_of(MIDNIGHT + 300)), "没存进缓存: 换一个读得了的版本, 下次就能补上");
    // 又能读了(或者换了新版本): 照常算进去, 提示也没了
    let back = run_cli(&["--json", "--quiet"], &today_api(), &cache).out;
    let data: Value = serde_json::from_str(&back).unwrap();
    assert_eq!((&data["foreignRounds"], &data["settledRounds"]), (&Value::Null, &json!(2)));
}
