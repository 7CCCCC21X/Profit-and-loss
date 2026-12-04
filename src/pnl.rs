//! `predict pnl`: 账户在涨跌市场的每日盈亏。
//!
//! 只读 Predict 的公开 REST 接口(需要 API Key, 不需要私钥), 按"每一轮市场"计算账户的
//! 真实现金流盈亏, 再按天汇总。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{json, Map, Value};

use crate::api::{ApiError, DEFAULT_SERIES, MAINNET_URL};
use crate::client::{self, Api, PredictClient, ACTIVITY_TYPES};
use crate::clock::{self, Zone};
use crate::dec::Dec;
use crate::error::{Error, Res};
use crate::ledger::{build_report, fmt_money, fmt_money_opt, fmt_pct, verify_holdings, DayStat, Ledger, Report, RoundPnl};
use crate::py::{self, csv_cell, csv_line, dumps, repr_str, text_of, truthy, Json};

pub const DEFAULT_DAYS: i64 = 7;
/// 每一轮市场会提前约 24 小时创建并开放交易, 所以要多往前拉一段成交。
pub const DEFAULT_LOOKBACK_HOURS: f64 = 26.0;
/// 一轮结束到链上结算之间仍可能有成交, 往后多拉一段。
const DEFAULT_GRACE_HOURS: f64 = 6.0;
const MAX_MARKET_REFRESH: usize = 80;
/// 拉取成交期间还会有新成交进来, 刷新完结算状态后要把这段时间的成交补拉一遍;
/// 往前多重叠几分钟, 防止接口入库有延迟(重复的事件会自动去重)。
const TOPUP_OVERLAP_MS: i64 = 10 * 60 * 1000;

/// 把 `-a 0xA,0xB -a 0xC` 展开成去重后的地址列表, 并校验格式。
pub fn parse_addresses<S: AsRef<str>>(values: &[S]) -> Res<Vec<String>> {
    let mut result: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for value in values {
        for part in value.as_ref().split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';') {
            if part.is_empty() {
                continue;
            }
            let shaped = part.len() == 42 && part.starts_with("0x") && part[2..].bytes().all(|byte| byte.is_ascii_hexdigit());
            if !shaped {
                return Err(Error::usage(format!(
                    "地址格式不正确: {}(应为 0x 开头的 40 位十六进制)",
                    repr_str(part)
                )));
            }
            if seen.insert(part.to_lowercase()) {
                result.push(part.to_string());
            }
        }
    }
    Ok(result)
}

// --------------------------------------------------------------------------- //
// 输出
// --------------------------------------------------------------------------- //
fn daily_row(stat: &DayStat, label: &str, cumulative: Option<&Dec>, with_split: bool, with_rebate: bool) -> Vec<String> {
    let mut row = vec![
        label.to_string(),
        stat.rounds.to_string(),
        format!("{}/{}/{}", stat.wins, stat.losses, stat.flats),
        fmt_pct(stat.win_rate().as_ref()),
        fmt_money(&stat.volume, false),
        fmt_money(&stat.buy_cost, false),
        fmt_money(&stat.sell_net, false),
    ];
    if with_split {
        row.push(fmt_money(&stat.split_cost, false));
        row.push(fmt_money(&stat.merge_proceeds, false));
    }
    if with_rebate {
        row.push(fmt_money(&stat.rebate_usd, false));
    }
    row.push(fmt_money(&stat.payout, false));
    row.push(fmt_money(&stat.fees, false));
    row.push(fmt_money(&stat.pnl, true));
    row.push(cumulative.map(|total| fmt_money(total, true)).unwrap_or_default());
    row
}

pub fn render_daily(report: &Report) -> String {
    let with_split = !report.total.split_cost.is_zero() || !report.total.merge_proceeds.is_zero();
    let with_rebate = !report.total.rebate_usd.is_zero();
    let mut headers = vec!["日期", "轮数", "胜/负/平", "胜率", "成交额", "买入", "卖出(净)"];
    if with_split {
        headers.extend(["拆分", "合并"]);
    }
    if with_rebate {
        headers.push("返佣");
    }
    headers.extend(["结算回款", "手续费", "净盈亏", "累计盈亏"]);

    let mut rows: Vec<Option<Vec<String>>> = Vec::new();
    let mut cumulative = Dec::zero();
    for stat in &report.daily {
        cumulative += &stat.pnl;
        let label = stat.day.map(|day| day.to_string()).unwrap_or_default();
        rows.push(Some(daily_row(stat, &label, Some(&cumulative), with_split, with_rebate)));
    }
    rows.push(None);
    rows.push(Some(daily_row(&report.total, "合计", None, with_split, with_rebate)));
    py::render_table(&headers, &rows, &[0])
}

pub fn render_detail(report: &Report, zone: &Zone) -> String {
    // 支出 = 买入 + 拆分; 收回 = 卖出(扣手续费后) + 合并 + USDT 返佣; 盈亏 = 收回 + 结算回款 - 支出
    let headers = ["开始时间", "结果", "支出", "收回", "结算回款", "手续费", "盈亏", "笔数", "结算时持仓"];
    let rows: Vec<Option<Vec<String>>> = report
        .rounds
        .iter()
        .map(|current| {
            Some(vec![
                current.anchor_time().map_or_else(|| "-".to_string(), |anchor| zone.format(anchor, "%m-%d %H:%M")),
                current.result(),
                fmt_money(&(&current.buy_cost + &current.split_cost), false),
                fmt_money(&(current.sell_net() + &current.merge_proceeds + &current.rebate_usd), false),
                if current.settled() { fmt_money(&current.payout(), false) } else { "-".into() },
                fmt_money(&current.fees(), false),
                fmt_money_opt(current.pnl().as_ref(), true),
                current.fills.to_string(),
                current.holdings_text(),
            ])
        })
        .collect();
    py::render_table(&headers, &rows, &[0, 1, 8])
}

pub fn render_report(report: &Report, zone: &Zone, detail: bool) -> String {
    let total = &report.total;
    let mut lines = vec![format!("== {} ==", report.label)];
    if report.rounds.is_empty() {
        lines.push("统计区间内没有该系列市场的成交。".into());
    } else {
        lines.push(render_daily(report));
        lines.push(String::new());
        lines.push(format!(
            "已结算 {} 轮: 盈利 {} / 亏损 {} / 持平 {}, 胜率 {}",
            total.rounds,
            total.wins,
            total.losses,
            total.flats,
            fmt_pct(total.win_rate().as_ref())
        ));
        lines.push(format!(
            "净盈亏 {} USDT, 手续费 {} USDT, 成交额 {} USDT, 收益率 {}(净盈亏 ÷ 投入)",
            fmt_money(&total.pnl, true),
            fmt_money(&total.fees, false),
            fmt_money(&total.volume, false),
            fmt_pct(total.roi().as_ref())
        ));
        if !total.rebate_usd.is_zero() || !total.rebate_shares_usd.is_zero() {
            lines.push(format!(
                "挂单返佣: USDT {}, 份额折合 {} USDT(份额返佣已体现在结算回款里)",
                fmt_money(&total.rebate_usd, false),
                fmt_money(&total.rebate_shares_usd, false)
            ));
        }
        if total.open_rounds > 0 {
            lines.push(format!(
                "另有 {} 轮尚未结算, 未计入盈亏: 净现金流 {} USDT",
                total.open_rounds,
                fmt_money(&total.open_cash_flow, true)
            ));
        }
        if detail {
            lines.push(String::new());
            lines.push("逐轮明细:".into());
            lines.push(render_detail(report, zone));
        }
    }
    lines.extend(report.notes.iter().cloned());
    lines.extend(report.warnings.iter().map(|warning| format!("[注意] {warning}")));
    lines.join("\n")
}

/// 金额写进 JSON / CSV 时: 修约到 8 位小数的浮点数。
fn num(value: &Dec) -> Value {
    Value::from(value.round_dp(8).to_f64())
}

fn num_opt(value: Option<&Dec>) -> Value {
    value.map_or(Value::Null, num)
}

pub fn day_to_dict(stat: &DayStat) -> Value {
    json!({
        "date": stat.day.map(|day| day.to_string()),
        "rounds": stat.rounds,
        "wins": stat.wins,
        "losses": stat.losses,
        "flats": stat.flats,
        "winRate": num_opt(stat.win_rate().as_ref()),
        "fills": stat.fills,
        "volume": num(&stat.volume),
        "buyCost": num(&stat.buy_cost),
        "sellNet": num(&stat.sell_net),
        "splitCost": num(&stat.split_cost),
        "mergeProceeds": num(&stat.merge_proceeds),
        "rebateUsd": num(&stat.rebate_usd),
        "rebateSharesUsd": num(&stat.rebate_shares_usd),
        "payout": num(&stat.payout),
        "fees": num(&stat.fees),
        "pnl": num(&stat.pnl),
        "roi": num_opt(stat.roi().as_ref()),
        "openRounds": stat.open_rounds,
        "openCashFlow": num(&stat.open_cash_flow),
    })
}

pub fn round_to_dict(current: &RoundPnl, zone: &Zone) -> Value {
    let mut holdings = Map::new();
    for (index, quantity) in current.sorted_shares() {
        holdings.insert(current.holding_key(*index), num(quantity));
    }
    json!({
        "date": current.anchor_time().map(|anchor| zone.date_of(anchor).to_string()),
        "start": current.start().map(|seconds| clock::iso_utc(seconds * 1_000_000)),
        "marketId": current.market_id,
        "categorySlug": current.category_slug(),
        "title": current.title(),
        "status": current.market.status,
        "settled": current.settled(),
        "result": current.result(),
        "startPrice": current.market.start_price,
        "endPrice": current.market.end_price,
        "fills": current.fills,
        "takerFills": current.taker_fills,
        "makerFills": current.maker_fills,
        "volume": num(&current.volume),
        "buyCost": num(&current.buy_cost),
        "sellProceeds": num(&current.sell_proceeds),
        "feeCollateral": num(&current.fee_collateral),
        "feeSharesUsd": num(&current.fee_shares_usd),
        "splitCost": num(&current.split_cost),
        "mergeProceeds": num(&current.merge_proceeds),
        "rebateUsd": num(&current.rebate_usd),
        "rebateSharesUsd": num(&current.rebate_shares_usd),
        "payout": if current.settled() { num(&current.payout()) } else { Value::Null },
        "pnl": num_opt(current.pnl().as_ref()),
        "holdings": holdings,
    })
}

pub fn report_to_dict(report: &Report, zone: &Zone, detail: bool) -> Value {
    let mut data = json!({
        "label": report.label,
        "addresses": report.addresses,
        "total": day_to_dict(&report.total),
        "daily": report.daily.iter().map(day_to_dict).collect::<Vec<_>>(),
        "notes": report.notes,
        "warnings": report.warnings,
    });
    if detail {
        data["rounds"] = report.rounds.iter().map(|current| round_to_dict(current, zone)).collect();
    }
    data
}

const DAY_FIELDS: [&str; 20] = [
    "date", "rounds", "wins", "losses", "flats", "winRate", "fills", "volume", "buyCost", "sellNet", "splitCost",
    "mergeProceeds", "rebateUsd", "rebateSharesUsd", "payout", "fees", "pnl", "roi", "openRounds", "openCashFlow",
];
const ROUND_FIELDS: [&str; 25] = [
    "date", "start", "marketId", "categorySlug", "title", "status", "settled", "result", "startPrice", "endPrice",
    "fills", "takerFills", "makerFills", "volume", "buyCost", "sellProceeds", "feeCollateral", "feeSharesUsd",
    "splitCost", "mergeProceeds", "rebateUsd", "rebateSharesUsd", "payout", "pnl", "holdings",
];

/// 一张 CSV: 第一列是账户, 后面按 `fields` 的顺序取各行的值。开头带 BOM, Excel 打开中文不乱码。
fn csv_text(fields: &[&str], rows: &[(String, Value)]) -> String {
    let mut text = String::from("\u{feff}");
    let mut header = vec!["account"];
    header.extend(fields);
    text.push_str(&csv_line(&header));
    for (account, row) in rows {
        let mut cells = vec![py::inert_text(account)];
        cells.extend(fields.iter().map(|field| csv_cell(&row[*field])));
        text.push_str(&csv_line(&cells));
    }
    text
}

pub fn daily_csv(reports: &[Report]) -> String {
    let rows: Vec<(String, Value)> = reports
        .iter()
        .flat_map(|report| report.daily.iter().map(|stat| (report.label.clone(), day_to_dict(stat))))
        .collect();
    csv_text(&DAY_FIELDS, &rows)
}

pub fn detail_csv(reports: &[Report], zone: &Zone) -> String {
    let rows: Vec<(String, Value)> = reports
        .iter()
        .flat_map(|report| report.rounds.iter().map(|current| (report.label.clone(), round_to_dict(current, zone))))
        .collect();
    csv_text(&ROUND_FIELDS, &rows)
}

fn write_file(path: &Path, text: &str) -> Res<()> {
    std::fs::write(path, text).map_err(|err| Error::usage(format!("写不了文件 {}: {err}", path.display())))
}

// --------------------------------------------------------------------------- //
// 统计区间
// --------------------------------------------------------------------------- //
/// 算出统计的起止日期(含两端)。`everything` 为真时不设下限。
pub fn resolve_range(
    today: Date,
    days: i64,
    start: Option<&str>,
    end: Option<&str>,
    everything: bool,
) -> Res<(Option<Date>, Option<Date>)> {
    let parse = |text: &str| clock::parse_date(text).map_err(Error::Usage);
    fn given(text: Option<&str>) -> Option<&str> {
        text.filter(|text| !text.is_empty())
    }
    if everything {
        return Ok((None, given(end).map(parse).transpose()?));
    }
    if days < 1 {
        return Err(Error::usage("--days 至少为 1"));
    }
    let end_day = match given(end) {
        Some(text) => parse(text)?,
        None => today,
    };
    let start_day = match given(start) {
        Some(text) => parse(text)?,
        None => clock::shift_date(end_day, -(days - 1)).ok_or_else(|| Error::usage("--days 太大了"))?,
    };
    if start_day > end_day {
        return Err(Error::usage(format!("开始日期 {start_day} 晚于结束日期 {end_day}")));
    }
    Ok((Some(start_day), Some(end_day)))
}

/// 把日期区间换成拉取成交用的毫秒时间窗(接口两端都是开区间)。
pub fn fetch_window(
    start: Option<Date>,
    end: Option<Date>,
    zone: &Zone,
    lookback_hours: f64,
    grace_hours: f64,
) -> Res<(Option<i64>, Option<i64>)> {
    let out_of_range = || Error::usage("日期超出了能处理的范围");
    let after_ms = match start {
        Some(start) => {
            let moment = zone.day_start_plus(start, -clock::hours_to_micros(lookback_hours)).ok_or_else(out_of_range)?;
            Some(clock::to_ms(moment) - 1)
        }
        None => None,
    };
    let before_ms = match end {
        Some(end) => {
            let next = clock::shift_date(end, 1).ok_or_else(out_of_range)?;
            let moment = zone.day_start_plus(next, clock::hours_to_micros(grace_hours)).ok_or_else(out_of_range)?;
            Some(clock::to_ms(moment))
        }
        None => None,
    };
    Ok((after_ms, before_ms))
}

// --------------------------------------------------------------------------- //
// 命令
// --------------------------------------------------------------------------- //
#[derive(Clone, Debug)]
pub struct Options {
    /// `-a` 给的地址, 每项可以是逗号分隔的多个
    pub addresses: Vec<String>,
    pub days: i64,
    pub start: Option<String>,
    pub end: Option<String>,
    pub all: bool,
    pub tz: String,
    /// 市场系列, 可用逗号分隔多个
    pub series: String,
    pub detail: bool,
    pub csv: Option<PathBuf>,
    pub detail_csv: Option<PathBuf>,
    pub json: bool,
    pub lookback_hours: f64,
    pub maker_rebate_bps: Option<i64>,
    pub verify: bool,
    /// 有轮次的最新结算状态没查到(接口出错, 或者数量太多没查)时, 照常出报表, 但以失败退出
    pub strict: bool,
    pub quiet: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            addresses: Vec::new(),
            days: DEFAULT_DAYS,
            start: None,
            end: None,
            all: false,
            tz: clock::DEFAULT_TZ.into(),
            series: DEFAULT_SERIES.into(),
            detail: false,
            csv: None,
            detail_csv: None,
            json: false,
            lookback_hours: DEFAULT_LOOKBACK_HOURS,
            maker_rebate_bps: None,
            verify: false,
            strict: false,
            quiet: false,
        }
    }
}

/// 接口从哪来: 现成的(测试), 或者按地址和 Key 现连。
pub enum Source<'a> {
    #[cfg_attr(not(test), allow(dead_code))] // 只有测试里才给现成的
    Ready(&'a dyn Api),
    Connect { base_url: String, api_key: Option<String> },
}

/// 输出往哪写: 结果写 `out`, 进度和提醒交给 `log`。
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub log: &'a mut dyn FnMut(&str),
}

/// `now`: 测试时传入固定的时刻(微秒); 正常运行用真实时钟。
pub fn run(options: &Options, source: Source, now: Option<i64>, io: Io) -> Res<()> {
    let Io { out, log: sink } = io;
    let mut log = |message: &str| {
        if !options.quiet {
            sink(message);
        }
    };

    let zone = clock::resolve_zone(&options.tz).map_err(Error::Usage)?;
    let addresses = parse_addresses(&options.addresses)?;
    if addresses.is_empty() {
        return Err(Error::usage("请用 --address 指定 Predict 账户地址(或设置环境变量 PREDICT_ADDRESS)"));
    }
    let series: Vec<String> =
        options.series.split(',').map(str::trim).filter(|slug| !slug.is_empty()).map(str::to_string).collect();
    if series.is_empty() {
        return Err(Error::usage("--series 不能为空"));
    }
    if !options.lookback_hours.is_finite() || options.lookback_hours.abs() > 1e6 {
        return Err(Error::usage("--lookback-hours 不是一个合理的小时数"));
    }

    let clock_now = || now.unwrap_or_else(clock::now_micros);
    let started = clock_now();
    let (start, end) =
        resolve_range(zone.date_of(started), options.days, options.start.as_deref(), options.end.as_deref(), options.all)?;
    let (after_ms, before_ms) = fetch_window(start, end, &zone, options.lookback_hours, DEFAULT_GRACE_HOURS)?;

    let connected;
    let api: &dyn Api = match source {
        Source::Ready(api) => api,
        Source::Connect { base_url, api_key } => {
            let api_key = api_key.filter(|key| !key.is_empty());
            if api_key.is_none() && base_url == MAINNET_URL {
                return Err(Error::usage(
                    "缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请)",
                ));
            }
            connected = PredictClient::connect(&base_url, api_key).map_err(Error::Usage)?;
            &connected
        }
    };

    let mut rebate_bps: HashMap<String, i64> = HashMap::new();
    for slug in &series {
        if let Some(fixed) = options.maker_rebate_bps {
            rebate_bps.insert(slug.clone(), fixed);
            continue;
        }
        let found = match client::get_maker_rebate_bps(api, slug) {
            Ok(found) => found,
            Err(err) if err.status == 404 => {
                return Err(Error::usage(format!(
                    "找不到市场系列 {}(BTC 5 分钟是 {DEFAULT_SERIES})",
                    repr_str(slug)
                )));
            }
            Err(err) => return Err(err.into()),
        };
        if found.is_none() {
            log(&format!("[注意] 查不到 {slug} 的挂单返佣比例, 按 0 处理; 可用 --maker-rebate-bps 指定"));
        }
        rebate_bps.insert(slug.clone(), found.unwrap_or(0));
    }

    let mut ledgers: Vec<Ledger> =
        addresses.iter().map(|address| Ledger::new(std::slice::from_ref(address), &series, &rebate_bps)).collect();
    let mut combined = (addresses.len() > 1).then(|| Ledger::new(&addresses, &series, &rebate_bps));
    let mut labels: Vec<String> = Vec::new();
    let mut fetch_started: Vec<i64> = Vec::new();
    let short = |address: &str| address.chars().take(10).collect::<String>();

    for (position, address) in addresses.iter().enumerate() {
        let mut label = address.clone();
        match client::get_account(api, address) {
            Ok(account) => {
                if truthy(&account["name"]) {
                    label = format!("{address} ({})", text_of(&account["name"]));
                }
            }
            Err(err) if err.status == 404 => log(&format!(
                "[注意] {address} 在 Predict 上查不到账户。网页端用户请填 Predict 账户地址\
                 (在 https://predict.fun/portfolio 页面可以看到), 不是登录用的钱包地址, \
                 也不是跨链充值用的 Global Deposit Address。"
            )),
            Err(err) if matches!(err.status, 401 | 403) => return Err(err.into()),
            Err(_) => {}
        }
        labels.push(label);

        fetch_started.push(clock::to_ms(clock_now()));
        let (mut events, mut legs) = (0usize, 0usize);
        let prefix = short(address);
        let pages = client::iter_matches(api, address, after_ms, before_ms)
            .on_page(|page, size| log(&format!("  {prefix}… 成交记录第 {page} 页, 本页 {size} 条")));
        for event in pages {
            let event = event?;
            events += 1;
            legs += ledgers[position].add_match(&event, true)?;
            if let Some(extra) = combined.as_mut() {
                extra.add_match(&event, true)?;
            }
        }
        for event in client::iter_activity(api, address, after_ms, before_ms, &ACTIVITY_TYPES) {
            let event = event?;
            ledgers[position].add_activity(address, &event, true)?;
            if let Some(extra) = combined.as_mut() {
                extra.add_activity(address, &event, true)?;
            }
        }
        log(&format!("  {prefix}… 共 {events} 条成交事件, 记入 {} 成交 {legs} 笔", series.join("/")));
    }

    // 成交里附带的市场状态可能是结算前的快照: 对已经开始但还没结算的轮次再查一次最新状态。
    // 还没开始的轮次(每轮提前约一天就能交易)不可能已结算, 不用查。
    let refresh_time = clock_now();
    let mut pending: IndexMap<i64, Option<i64>> = IndexMap::new();
    for ledger in ledgers.iter().chain(combined.iter()) {
        for market_id in ledger.unsettled_market_ids() {
            let round_start = ledger.rounds[&market_id].start();
            if round_start.is_none_or(|seconds| seconds * 1_000_000 <= refresh_time) {
                pending.insert(market_id, round_start);
            }
        }
    }
    let mut newest_first: Vec<i64> = pending.keys().copied().collect();
    newest_first.sort_by_key(|market_id| std::cmp::Reverse((pending[market_id].unwrap_or(0), *market_id)));
    let skipped = newest_first.len().saturating_sub(MAX_MARKET_REFRESH);
    // 没查到最新状态的市场: 它们只能照成交里附带的旧状态算, 也就是按"未结算"处理
    let mut unchecked: Vec<i64> = Vec::new();
    let mut refreshed = 0usize;
    for market_id in newest_first.iter().take(MAX_MARKET_REFRESH) {
        match client::get_market(api, *market_id) {
            Ok(market) => {
                refreshed += 1;
                for ledger in ledgers.iter_mut().chain(combined.iter_mut()) {
                    ledger.update_market(&market);
                }
            }
            Err(err) => {
                unchecked.push(*market_id);
                log(&format!("[注意] 查询市场 {market_id} 的最新状态失败: {err}"));
            }
        }
    }

    // 补拉: 上面拉成交要花一段时间, 这期间进来的新成交(排在列表最前面)会被漏掉, 而它们所在的
    // 轮次可能刚刚被上一步标成"已结算"。这里把每个地址开始拉取之后的成交再拉一遍补齐,
    // 并且不再采信这一遍里的结算状态, 这样凡是算作已结算的轮次, 成交一定是完整的。
    for (position, address) in addresses.iter().enumerate() {
        let mut since = fetch_started[position] - TOPUP_OVERLAP_MS;
        if let Some(after_ms) = after_ms {
            since = since.max(after_ms);
        }
        if before_ms.is_some_and(|before_ms| since >= before_ms - 1) {
            continue; // 统计区间早已结束, 不会再有新成交
        }
        let mut added = 0usize;
        for event in client::iter_matches(api, address, Some(since), before_ms) {
            let event = event?;
            added += ledgers[position].add_match(&event, false)?;
            if let Some(extra) = combined.as_mut() {
                extra.add_match(&event, false)?;
            }
        }
        for event in client::iter_activity(api, address, Some(since), before_ms, &ACTIVITY_TYPES) {
            let event = event?;
            ledgers[position].add_activity(address, &event, false)?;
            if let Some(extra) = combined.as_mut() {
                extra.add_activity(address, &event, false)?;
            }
        }
        if added > 0 {
            log(&format!("  {}… 补拉到拉取期间新增的 {added} 笔成交", short(address)));
        }
    }

    let mut reports: Vec<Report> =
        ledgers.iter().zip(&labels).map(|(ledger, label)| build_report(label, ledger, &zone, start, end)).collect();
    if let Some(combined) = &combined {
        reports.push(build_report(&format!("合计({} 个账户)", addresses.len()), combined, &zone, start, end));
    }
    if skipped > 0 {
        for report in &mut reports {
            report.warnings.push(format!("未结算的轮次过多, 有 {skipped} 轮没有刷新最新状态"));
        }
    }
    // 查询失败原先只在进度里说一句, 报表(尤其是 JSON)里看不出来: 只读结果的程序会把"没查到"当成"还没结算"
    for report in &mut reports {
        let missed = report.rounds.iter().filter(|round| unchecked.contains(&round.market_id)).count();
        if missed > 0 {
            report.warnings.push(refresh_warning(missed));
        }
    }
    if options.verify {
        for (address, report) in addresses.iter().zip(reports.iter_mut()) {
            let (checked, mismatches) = verify_holdings(api, address, &report.rounds, after_ms)?;
            if mismatches.is_empty() {
                report.notes.push(format!("持仓核对: 已结算轮次的 {checked} 个方向, 算出的份额与平台记录全部一致"));
            } else {
                let sample = mismatches.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
                report.warnings.push(format!(
                    "持仓核对: {checked} 个方向里有 {} 个与平台不一致(盈亏可能有偏差), 例如 {sample}",
                    mismatches.len()
                ));
            }
        }
    }

    if let Some(path) = &options.csv {
        write_file(path, &daily_csv(&reports))?;
        log(&format!("每日汇总已写入 {}", path.display()));
    }
    if let Some(path) = &options.detail_csv {
        write_file(path, &detail_csv(&reports, &zone))?;
        log(&format!("逐轮明细已写入 {}", path.display()));
    }

    let day_text = |day: Option<Date>, missing: &str| day.map_or_else(|| missing.to_string(), |day| day.to_string());
    let text = if options.json {
        let payload = json!({
            "generatedAt": clock::iso_utc(started).replace("+00:00", "Z"),
            "timezone": zone.label,
            "series": series,
            "range": {"start": start.map(|day| day.to_string()), "end": end.map(|day| day.to_string())},
            "reports": reports.iter().map(|report| report_to_dict(report, &zone, options.detail)).collect::<Vec<_>>(),
            // 已经开始、成交里看着还没结算的轮次, 最新状态查得怎么样了。complete 为 false 时, 上面的"未结算"里可能混着其实已经结算的
            "settlementRefresh": {
                "pending": newest_first.len(),
                "refreshed": refreshed,
                "failed": unchecked.len(),
                "skipped": skipped,
                "complete": unchecked.is_empty() && skipped == 0,
            },
        });
        dumps(&payload, Json::PRETTY) + "\n"
    } else {
        let mut text = format!(
            "Predict.fun {} 每日盈亏(单位 USDT)\n统计区间: {} ~ {}   时区: {}   按每轮开始时间归属日期\n",
            series.join(" + "),
            day_text(start, "最早"),
            day_text(end, "现在"),
            zone.label
        );
        for report in &reports {
            text.push('\n');
            text.push_str(&render_report(report, &zone, options.detail));
            text.push('\n');
        }
        text
    };
    out.write_all(text.as_bytes()).map_err(|err| Error::usage(format!("结果写不出去: {err}")))?;
    let missing = unchecked.len() + skipped;
    if options.strict && missing > 0 {
        // 报表已经照常给出去了(里面带着提醒); 这里只是让调用它的脚本知道这一次的结果不完整
        return Err(Error::Api(ApiError::network(format!(
            "有 {missing} 轮的最新结算状态没有查到, 上面的结果可能不完整(--strict)"
        ))));
    }
    Ok(())
}

/// 报表里的提醒: 有几轮的最新状态没查到。
pub fn refresh_warning(missed: usize) -> String {
    format!(
        "有 {missed} 轮的最新状态没有查到(接口出错), 暂时按未结算处理: 其中要是有已经结算的, 它们的盈亏还没有算进来。过一会儿重新运行即可"
    )
}

#[cfg(test)]
#[path = "pnl_tests.rs"]
mod tests;
