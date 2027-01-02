//! 网页看板: 在本机起一个网页服务, 用浏览器复盘每天的盈亏排行、看某个地址是怎么交易的、
//! 盯住关注的地址(包括正在进行的这一轮)。数据来自排行榜的本地缓存, 还没缓存的轮次在后台自动拉取。
//!
//! API Key 只留在这个服务进程里, 不会发给浏览器。

use std::io::{Read as _, Write as _};
use std::sync::Arc;

use jiff::civil::Date;
use serde_json::Value;

use crate::api::ApiError;
use crate::error::Error;
use crate::py;
use crate::rounds::{FIELDS, PAIR_FIELDS, SUM_FIELDS};

pub mod account;
pub mod analytics;
pub mod anomaly;
pub mod app;
pub mod assets;
pub mod brief;
pub mod copycheck;
pub mod digest;
pub mod engine;
pub mod flags;
pub mod health;
pub mod http;
pub mod lab;
pub mod live;
pub mod memo;
pub mod orderbook;
pub mod overall;
pub mod remarks;
pub mod research;
pub mod routes;
pub mod run;
pub mod selfcheck;
pub mod snapshot;
pub mod suspicious;
pub mod sync;
pub mod telegram;
pub mod ties;
pub mod topn;
pub mod versus;
pub mod watch;

/// 版本号(Cargo.toml 里的); 提交号和构建时间见 crate::version
pub const APP_VERSION: &str = crate::version::NUMBER;
pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8787;
/// 按天汇总的格式变了就加 1, 存下来的旧汇总会自动重算(2: 排行榜每一行加了 STYLE_FIELDS; 3: 加了 taker_rounds; 4: last 精确到最后一次成交秒时间戳;
/// 5: 加了 EDGE_FIELDS)
pub const DAY_VERSION: i64 = 5;
/// 一轮收盘后过这么多秒就去问结果(比命令行积极得多)。
///
/// 实测平台收盘后五六秒就结算了, 最后几笔成交收盘后八秒内都能在接口里查到(之后 [`VERIFY_AFTER`] 秒还会再核对一次)。
/// 收盘不到 [`RECENT_FOR`] 秒的轮次先只问最新的几笔成交([`crate::rounds::peek_round`]), 结算了才拉全;
/// 还没结算的过 [`RETRY_FRESH`] 秒再问。
pub const WEB_MARGIN: i64 = 8;
/// 收盘不到这么多秒的轮次先问一下再拉全(见上); 更早的直接拉全
pub const RECENT_FOR: i64 = 600;
/// 收盘不到这么多秒、平台还没结算的轮次, 过几秒就再问(问一次只要几 KB)
pub const FRESH_FOR: i64 = 120;
pub const RETRY_FRESH: f64 = 3.0;
/// 没拿到结果的轮次过多久再试
pub const RETRY_SOON: f64 = 30.0;
/// 结束很久还拿不到结果的轮次过多久再试
pub const RETRY_LATER: f64 = 300.0;
/// 收盘后不到这么多秒就拉下来的轮次, 到这时候再核对一次: 最新那笔成交变了(收盘后又冒出来成交)就重拉这一轮
pub const VERIFY_AFTER: i64 = 90;
/// 实时监控每隔几秒拉一次正在进行的这一轮
pub const LIVE_POLL: f64 = 4.0;
/// 有成交还没被接口写全时, 隔多久再问一次(秒)
pub const LIVE_RETRY: f64 = 1.0;
/// 一笔成交的挂单明细一直不全, 最多等多久就照现有的记(秒)
pub const LIVE_PATIENCE: f64 = 10.0;
/// 页面多久没来问实时数据就停止轮询
pub const LIVE_LINGER: f64 = 30.0;
/// 一轮还剩这么多秒时, 开始预先拉下一轮盘前的成交(换轮时页面不用等)
pub const LIVE_AHEAD: i64 = 20;
/// 一轮收盘后, 从第几秒到第几秒之间接着补拉它最后那几秒的成交。
///
/// 成交不是一发生就出现在接口里的: 实测晚 1.6 ~ 5.8 秒(按成交的先后出现, 没见过后发生的先出现)。
/// 只在收盘后第 8 秒补一次的话余量只有两秒, 所以到第 24 秒为止每一拍都再问一遍(每次只问最新那一笔往前两秒以后的, 很小)。
pub const LIVE_CATCH_FROM: i64 = 8;
pub const LIVE_CATCH_UNTIL: i64 = 24;
/// 看板刚启动时已经换了轮、但还不到这么多秒的, 把上一轮也从头拉一遍: 一直开着的页面还等着它收盘前最后那几笔
/// (重启那会儿没拉到)。每个市场每次启动最多一回, BTC 5 分钟的一轮大约 17 页
pub const LIVE_REWIND: f64 = 60.0;
/// 一次请求最多查多少个地址
pub const MAX_ADDRESSES: usize = 60;
/// 观察列表最多多少个地址
pub const MAX_WATCH: usize = 300;
/// 最多给多少个地址起备注名
pub const MAX_REMARKS: usize = 5000;
/// 请求体上限(留足 300 条带长中文/表情备注的观察列表与 500 条批量备注)
pub const MAX_BODY: usize = 512 * 1024;
/// 实时成交里, 单笔金额达到多少 USDT 算大单
pub const BIG_FILL: i64 = 500;
/// 实时成交最多给页面多少笔: 观察的地址、聪明钱、别人的大单各算各的
pub const LIVE_WATCH: usize = 80;
pub const LIVE_SMART: usize = 80;
pub const LIVE_BIG: usize = 40;
/// 上一轮的成交在它收盘以后再给页面多久(秒)。补拉到第 24 秒为止, 页面在后台时可能一分钟才来问一次, 所以留到一分半
pub const LIVE_TAIL: f64 = 90.0;
/// "聪明钱"取最近盈利最多的多少个地址
pub const SMART_COUNT: usize = 30;
/// 订单簿每隔几秒拉一次
pub const BOOK_POLL: f64 = 1.0;
/// 页面多久没来问订单簿就停止轮询
pub const BOOK_LINGER: f64 = 10.0;
/// 订单簿每一边最多留多少档
pub const BOOK_LEVELS: usize = 200;
/// 页面第一次来问盘口时, 最多等这么久让第一份盘口拉回来
pub const BOOK_FIRST_WAIT: f64 = 1.5;
/// 查对手方时, 一次请求最多同时拉多少轮
pub const VERSUS_BATCH: usize = 24;
/// 查对手方的一次请求最多等几秒(没拉完的下次请求接着拿)
pub const VERSUS_WAIT: f64 = 2.5;
/// 某一轮没拉下来, 过多少秒再试
pub const VERSUS_RETRY: f64 = 20.0;
/// 每隔多少秒把用完的内存还给系统一次(见 release_memory)
pub const TIDY_EVERY: f64 = 20.0;
/// 一次请求最多问多少个地址是不是 API 用户
pub const MAX_FLAGS: usize = 400;
/// 一次最多导入多少条 API 用户查询结果
pub const MAX_FLAG_ITEMS: usize = 5000;
/// 每天全体地址的合计(平台每天净收的手续费)一次最多要多少天
pub const MAX_TOTAL_DAYS: usize = 60;
/// 汇总页(全部市场合起来)一次最多看几天: 页面上最多选 30 天; 二十几个市场各几十天的汇总都要展开, 再多就太慢了
pub const MAX_OVERALL_DAYS: usize = 30;
/// 导出"这几天出现过的全部地址"一次最多看多少天(和 /api/status 列出的日子一样多)
pub const MAX_ADDRESS_DAYS: usize = 120;
/// 每天的合计: 没算过的日子要现算, 一次请求最多算几秒(剩下的页面过一会儿再来要)
pub const TOTALS_WAIT: f64 = 2.5;

/// 找一个地址的第一笔成交(见 account.rs)时, 先假定这一刻(2024-01-01 UTC, Unix 毫秒)以前在 Predict 上没有成交;
/// 先问一次核实, 不对就从 1970 年找起
pub const ACCOUNT_FLOOR_MS: i64 = 1_704_067_200_000;
/// 二分到第一笔成交落在这么长(毫秒)的一段里就停, 再把这一段里的成交要来定准
pub const ACCOUNT_STEP_MS: i64 = 3_600_000;
/// 那一段一页装不下时, 接着二分到多细再要(毫秒): 一小时、一分钟、一秒、一毫秒
pub const ACCOUNT_STEPS: [i64; 4] = [ACCOUNT_STEP_MS, 60_000, 1_000, 1];
/// 那一段一次最多要多少笔: 不到这么多就是要全了, 最旧的那一笔就是第一笔
pub const ACCOUNT_LAST_PAGE: usize = 50;
/// 查过、一笔成交都没有的地址, 过多久(秒)可以再查
pub const ACCOUNT_NONE_TTL: i64 = 86400;
/// 没查成的地址过多久(秒)可以再查
pub const ACCOUNT_RETRY: f64 = 60.0;
/// 同时最多查几个地址的第一笔成交
pub const ACCOUNT_LOOKUPS: usize = 2;
/// 账号页默认查这个地址在 Predict 上最近多少天里哪些天有成交
pub const ACCOUNT_ACTIVE_DAYS: usize = 30;
/// 账号页最多查最近多少天(页面上点"查近 90 天")
pub const ACCOUNT_ACTIVE_MAX_DAYS: usize = 90;
/// 今天还没查到成交时, 缓存多久(秒)后再去问 Predict
pub const ACCOUNT_TODAY_TTL: i64 = 60;
/// 统计一个地址在本地缓存里有哪些天活跃, 一次请求最多现算几秒
pub const ACTIVITY_LOCAL_WAIT: f64 = 1.5;

/// 一轮的概况, 顺序即按天汇总里 rounds 每一行的顺序
pub const ROUND_FIELDS: [&str; 18] = [
    "start", "win", "startPrice", "endPrice", "volume", "fees", "accounts", "events",
    "buyA", "buyB", "sharesA", "sharesB", "best", "bestPnl", "worst", "worstPnl", "path", "flow",
];

/// 一天里每个钟点的合计(/api/totals 每一天的 hours: 一个钟点一行, 0 点到 23 点), 顺序即每一行的顺序:
/// 已结算的轮数、市场成交额(每笔成交只算吃单一侧)、手续费、地址数(每一轮的加起来, 一个地址来了几轮就算几次)、
/// 成交笔数、Up 赢的轮数、Down 赢的轮数、市场成交额里开盘前成交的(后来加的, 放在最后)。
/// 钟点按看板的时区; 夏令时拨慢的那一小时, 前后两次算在同一个钟点里。
pub const HOUR_FIELDS: [&str; 8] = ["rounds", "volume", "fees", "accounts", "events", "up", "down", "pre"];

/// 判断交易类型(页面的 PB.calc.style)要用的几项, 一个地址在一天里: 两边(Up、Down)都有成交的轮数、中途卖出过的轮数、
/// 两边都买了的轮数、其中两边均价加起来不到 [`PAIR_LOW`] 的轮数(在锁利润)、有成交的钟点数(按看板的时区, 0 ~ 24)、
/// 有主动吃单的轮数(这一轮的成交额比挂单成交额多出 [`TAKER_SLACK`] 以上)。
/// 都只算已结算的轮次, 多天的可以直接相加(不同日子的钟点不会重复)。新加的放在最后, 页面按名字取。
pub const STYLE_FIELDS: [&str; 6] = ["both_rounds", "sold_rounds", "pair_rounds", "pair_low", "active_hours", "taker_rounds"];

/// [`STYLE_FIELDS`] 里各项的位置。
pub mod st {
    pub const BOTH_ROUNDS: usize = 0;
    pub const SOLD_ROUNDS: usize = 1;
    pub const PAIR_ROUNDS: usize = 2;
    pub const PAIR_LOW: usize = 3;
    pub const ACTIVE_HOURS: usize = 4;
    pub const TAKER_ROUNDS: usize = 5;
}

/// 算超额胜率(页面的 PB.calc.edgeOf)要用的三项, 每一轮加一次:
/// 卖得比买得多的份数([`crate::rounds::oversold_shares`], 百万分之一份; 绝大多数地址是 0); 这一轮没扣手续费的盈亏的平方;
/// 价格公平时, 最后剩的净仓位输赢的方差: 份数² × p × (1 − p)(p 见 [`crate::rounds::lean_price`])。后两项算误差用, 单位是百分之一 USDT²。
///
/// 超额胜率 = 合计毛利 ÷ 合计买进的份数(两边买的 + 卖得比买得多的): 平均每买 1 份, 比成交价多拿回多少。
/// 一直拿到结算的, 就是按份数算的"押中几成 − 均买价"。
/// 只把钱和份数加起来除, 不按轮平均: 价格公平时, 随便怎么加仓、止损、反手, 合计的期望都是 0; 按轮平均的话, 每一轮的均价、
/// 最后的方向都是事后才定下来的, 越跌越买的、止损的没有优势也会算出正数, 越涨越买的、止盈的算出负数。
pub const EDGE_FIELDS: [&str; 3] = ["oversold", "edge_sq", "edge_var"];

/// [`EDGE_FIELDS`] 里各项的位置。
pub mod eg {
    pub const OVERSOLD: usize = 0;
    pub const SQUARE: usize = 1;
    pub const VAR: usize = 2;
}

/// 一轮里成交额比挂单成交额多出不超过这么多(百万分之一 USDT)的, 算没有主动吃单: 这一轮的几项各自四舍五入到
/// 百万分之一, 差出来的最多几个; 一笔真的吃单少说也有几千个百万分之一。按轮算, 不会因为轮数多就把小的吃单放过去。
pub const TAKER_SLACK: i64 = 3;

/// 两边都买的一轮, 两边均价加起来不到 分子 / 分母(0.97)算"偏低": 不管开出哪边都稳赚一点, 是在锁利润(套利)。
/// 页面上写的门槛(PB.calc.STYLE.pair)要和它一样(有测试盯着)。
pub const PAIR_LOW: (i64, i64) = (97, 100);

/// 排行榜的一行: 地址 + 合计 + 最后一次成交的时间(Unix 秒) + 判断交易类型用的几项 + 算超额胜率用的三项
pub fn row_fields() -> Vec<&'static str> {
    let mut fields = vec!["address"];
    fields.extend(SUM_FIELDS);
    fields.push("last");
    fields.extend(STYLE_FIELDS);
    fields.extend(EDGE_FIELDS);
    fields
}

/// 一个地址在一轮里的记录: 开始时间 + 各项数据
pub fn record_fields() -> Vec<&'static str> {
    let mut fields = vec!["start"];
    fields.extend(FIELDS);
    fields
}

/// PAIR_FIELDS 里前这么多项可以逐项相加
pub const PAIR_SUMS: usize = crate::rounds::p::EDGE + 1;

/// 一个对手在一天里的合计: 地址、遇到的轮数、可相加的几项、最近一笔成交的时间(Unix 秒);
/// 后来加的放在最后: first(最早一笔成交的时间, 资金流向图的时间轴用), won / lost(它对这个对手赢了几轮、输了几轮)
pub fn versus_fields() -> Vec<&'static str> {
    let mut fields = vec!["address", "rounds"];
    fields.extend(&PAIR_FIELDS[..PAIR_SUMS]);
    fields.extend(["last", "first", "won", "lost"]);
    fields
}

/// 和某一个对手在一轮里的往来
pub fn meeting_fields() -> Vec<&'static str> {
    let mut fields = vec!["start"];
    fields.extend(PAIR_FIELDS);
    fields
}

/// 一个地址在某一轮里的各个对手(只看一轮的对手方): 对手的地址, 后面是和它在这一轮里的往来
pub fn round_peer_fields() -> Vec<&'static str> {
    let mut fields = vec!["address"];
    fields.extend(PAIR_FIELDS);
    fields
}

/// 按价位的"预期对实际"(只算买入的; 见 versus.rs 的 level_ev)每一行的各列: 价位(千分之一)、方向(不分方向的和合计是 −1)、
/// 有成交的轮数、份数、花了多少、结算时值多少(这三项百万分之一)、Σ 每一轮(Up 份数 − Down 份数)²(整份的平方, 带小数)、
/// 两边都成交的轮数、配成对那部分的盈亏、只成交一边(含两边不等时多出的)而且分出输赢的轮数、其中那一边赢的轮数、那部分的盈亏(百万分之一);
/// 后来加的: 预期的盈亏(百万分之一)、实际盈亏的方差(USDT 的平方, 带小数)、其中按五五开算的轮数(几乎都在开盘前买的, 其余的按成交价算)
pub const LEVEL_EV_FIELDS: [&str; 15] =
    ["price", "side", "rounds", "shares", "usd", "worth", "sq", "both", "hedged", "one", "won", "excess", "ev", "var", "pre"];

/// 按价位的账(几轮合起来): 价位、方向、买卖、有这个价位的轮数, 后面是 LEVEL_FIELDS 里可以相加的几项
pub fn level_fields() -> Vec<&'static str> {
    let mut fields = crate::rounds::LEVEL_FIELDS[..crate::rounds::l::FILLS].to_vec();
    fields.push("rounds");
    fields.extend(&crate::rounds::LEVEL_FIELDS[crate::rounds::l::FILLS..]);
    fields
}

/// 网址里 `?` 后面的参数: 名字 -> 值(同一个名字给了几次的话, 取最后一次)。
pub type Params = std::collections::HashMap<String, String>;

/// 接口客户端, 几个后台线程共用。
pub type SharedApi = Arc<dyn crate::client::Api + Send + Sync>;

/// 现在几点(Unix 秒, 带小数)。测试里换成假的钟。
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
/// 往运行窗口里写一行。
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| crate::clock::now_micros() as f64 / 1e6)
}

/// 什么也不往外写的记录器。
#[cfg(test)]
pub fn silent() -> Log {
    Arc::new(|_| {})
}

/// 一个请求办不成的几种情形, 对应不同的状态码。
#[derive(Clone, Debug, PartialEq)]
pub enum Fail {
    /// 请求参数不对(400)
    Bad(String),
    /// 设了访问密码, 这个请求还没登录(401)
    Unauthorized(String),
    /// 这个请求不允许(403)
    Forbidden(String),
    /// 要的东西不存在(404)
    NotFound(String),
    /// Predict 的接口报错(502)
    Api(ApiError),
    /// 服务自己出了问题(500): 细节只记在运行窗口里, 不发给浏览器
    Internal(String),
    /// 对方中途断开了, 或者请求体迟迟不发完: 不回答, 直接关连接
    Gone,
}

pub type Out<T> = Result<T, Fail>;

impl Fail {
    pub fn bad(message: impl Into<String>) -> Fail {
        Fail::Bad(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Fail {
        Fail::NotFound(message.into())
    }

    pub fn internal(message: impl std::fmt::Display) -> Fail {
        Fail::Internal(message.to_string())
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Bad(message)
            | Fail::Unauthorized(message)
            | Fail::Forbidden(message)
            | Fail::NotFound(message)
            | Fail::Internal(message) => f.write_str(message),
            Fail::Api(err) => write!(f, "{err}"),
            Fail::Gone => f.write_str("连接断开了"),
        }
    }
}

impl From<Error> for Fail {
    fn from(err: Error) -> Fail {
        match err {
            Error::Api(err) => Fail::Api(err),
            other => Fail::Internal(other.to_string()),
        }
    }
}

impl From<ApiError> for Fail {
    fn from(err: ApiError) -> Fail {
        Fail::Api(err)
    }
}

pub fn gzip(raw: &[u8], level: u32) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::with_capacity(raw.len() / 3 + 32), flate2::Compression::new(level));
    let _ = encoder.write_all(raw);
    encoder.finish().unwrap_or_default()
}

pub fn gunzip(packed: &[u8]) -> Result<Vec<u8>, String> {
    let mut raw = Vec::with_capacity(packed.len() * 4);
    flate2::read::MultiGzDecoder::new(packed).read_to_end(&mut raw).map_err(|err| format!("解压失败: {err}"))?;
    Ok(raw)
}

/// `0x` 开头、后面 40 位十六进制字符, 前后不能多出任何东西(结尾多一个换行也不行:
/// 放行的话, 带着换行的"地址"会被原样拿去查接口、存进缓存, 和不带换行的成了两个)。
pub fn is_address(text: &str) -> bool {
    let body = text.as_bytes();
    body.len() == 42 && body.starts_with(b"0x") && body[2..].iter().all(u8::is_ascii_hexdigit)
}

/// 滚动近几个小时(`hours`): 没给的是 None。
pub fn parse_hours(query: &Params) -> Out<Option<i64>> {
    match query.get("hours").map(String::as_str).unwrap_or_default() {
        "" => Ok(None),
        text => crate::py::parse_int(text).filter(|hours| (1..=48).contains(hours)).map(Some).ok_or_else(|| Fail::bad("hours 应当是 1 ~ 48 小时")),
    }
}

/// 页面传来的日期(`YYYY-MM-DD`), 同样前后不能多出任何东西。
pub fn parse_iso_day(text: &str) -> Out<Date> {
    let body = text.as_bytes();
    let shaped = body.len() == 10
        && body.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return Err(Fail::bad("日期要写成 YYYY-MM-DD"));
    }
    let day: Date = text.parse().ok().filter(|day: &Date| day.year() >= 1).ok_or_else(|| Fail::bad(format!("日期不对: {text}")))?;
    if !(2000..=2200).contains(&day.year()) {
        return Err(Fail::bad(format!("日期超出范围: {text}")));
    }
    Ok(day)
}

/// 请求里的日期可能不是字符串(JSON 里写成了别的): 先按 Python 的 `str(值 or "")` 变成文字。
pub fn parse_iso_day_value(value: &Value) -> Out<Date> {
    parse_iso_day(&py::text_or_empty(value))
}

/// 校验一组地址, 去重(不区分大小写)后返回。
pub fn clean_addresses(values: &Value, limit: usize) -> Out<Vec<String>> {
    let Some(values) = values.as_array() else {
        return Err(Fail::bad("地址应当放在一个列表里"));
    };
    let mut seen: indexmap::IndexMap<String, String> = indexmap::IndexMap::new();
    for value in values {
        let whole = py::text_or_empty(value);
        let text = py::strip(&whole);
        if text.is_empty() {
            continue;
        }
        if !is_address(text) {
            return Err(Fail::bad(format!("不是合法的地址: {}", py::head(text, 60))));
        }
        seen.entry(text.to_lowercase()).or_insert_with(|| text.to_string());
        if seen.len() > limit {
            return Err(Fail::bad(format!("一次最多 {limit} 个地址")));
        }
    }
    Ok(seen.into_values().collect())
}

/// Python 的 `datetime.fromtimestamp(秒)`: 小数部分四舍六入五成双到整微秒。
pub fn micros_of(seconds: f64) -> i64 {
    let whole = seconds.trunc();
    let mut micros = py::round_int((seconds - whole) * 1e6);
    let mut whole = whole as i64;
    if micros >= 1_000_000 {
        whole += 1;
        micros -= 1_000_000;
    } else if micros < 0 {
        whole -= 1;
        micros += 1_000_000;
    }
    whole * 1_000_000 + micros
}

/// 启动一个后台线程。看板的各个线程都用 28 位有效数字算账: 原先的 Python 版里只有主线程设成了 60 位,
/// 其余线程用的是 decimal 默认的 28 位, 这里照做, 算出来的数才会逐位相同(见 dec::THREAD_PREC)。
pub fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name(name.to_string()).spawn(move || {
        crate::dec::set_precision(crate::dec::THREAD_PREC);
        work();
    })
}

/// 可以被叫醒、也可以被要求停下的"等一会儿"。
#[derive(Default)]
pub struct Signal {
    state: std::sync::Mutex<(bool, bool)>, // (被叫醒了, 该停了)
    changed: std::sync::Condvar,
}

impl Signal {
    pub fn new() -> Signal {
        Signal::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (bool, bool)> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 叫醒正在等的线程(没有线程在等的话, 下一次等会立刻返回)。
    pub fn wake(&self) {
        self.lock().0 = true;
        self.changed.notify_all();
    }

    /// 要求停下: 从此所有的等待都立刻返回。
    pub fn stop(&self) {
        let mut state = self.lock();
        *state = (true, true);
        self.changed.notify_all();
    }

    pub fn stopped(&self) -> bool {
        self.lock().1
    }

    /// 有没有被叫醒过(还没 [`clear`](Signal::clear))。
    pub fn woken(&self) -> bool {
        self.lock().0
    }

    /// 把"被叫醒了"的记号清掉。
    pub fn clear(&self) {
        let mut state = self.lock();
        if !state.1 {
            state.0 = false;
        }
    }

    /// 最多等 seconds 秒; 被叫醒或被要求停下时提前返回。返回是不是该停了。
    pub fn wait(&self, seconds: f64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds.clamp(0.0, 86_400.0));
        let mut state = self.lock();
        while !state.0 && !state.1 {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        state.1
    }

    /// 最多等 seconds 秒, 只有被要求停下才提前返回(不理会"叫醒")。返回是不是该停了。
    pub fn pause(&self, seconds: f64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds.clamp(0.0, 86_400.0));
        let mut state = self.lock();
        while !state.1 {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        state.1
    }
}

/// 把用完的内存还给系统。
///
/// 拉一轮成交、打开一天的榜单、导出快照这类操作会临时用掉几十 MB。用完以后这些内存是空闲的, 可是 Linux 上常用的那个
/// 分配器(glibc)多半把它们留在自己手里, 进程看上去就一直占着那么多。隔一阵子叫它整理一次,
/// 看板常驻的内存才会降回实际在用的大小。别的系统上没有这个接口, 这里什么都不做。
pub fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: malloc_trim 是 glibc 自己的函数, 只整理分配器记着的空闲块, 不碰任何还在用的内存;
        // 它自己加锁, 可以在任何线程、任何时候调用。
        unsafe {
            malloc_trim(0);
        }
    }
}

/// 跑一段代码; 它意外中断了(panic, 代码里意料之外的毛病)就把原因当成错误交回来。
/// 后台线程和网页请求都靠它兜底: 不能因为一处意外, 线程就没了、页面上的数就一直停在那里。
pub fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|panic| {
        let detail = panic.downcast_ref::<&str>().map(|text| text.to_string()).or_else(|| panic.downcast_ref::<String>().cloned());
        detail.unwrap_or_else(|| "代码意外中断了".into())
    })
}

/// 一次只让一个进去的门: 后来的排队等, 排队的已经不少、或者等得太久, 就不等了。
/// 给很占内存的活儿用(生成离线快照): 来多少个请求, 同一时刻也只有一个在做。
pub struct Turn {
    state: std::sync::Mutex<(bool, usize)>, // (里面有没有人, 排队的有几个)
    freed: std::sync::Condvar,
    /// 排队最多等多久
    pub wait: std::time::Duration,
    /// 最多几个排队
    pub line: usize,
}

/// 占着那一个位置, 丢掉的时候让出来。
pub struct TurnHeld<'a>(&'a Turn);

impl Turn {
    pub fn new(wait: std::time::Duration, line: usize) -> Turn {
        Turn { state: std::sync::Mutex::new((false, 0)), freed: std::sync::Condvar::new(), wait, line }
    }

    /// 进去; 里面有人就排队等。排不上、等不到返回 `None`。
    pub fn enter(&self) -> Option<TurnHeld<'_>> {
        let deadline = std::time::Instant::now() + self.wait;
        let mut state = locked(&self.state);
        if state.0 {
            if state.1 >= self.line {
                return None;
            }
            state.1 += 1;
            while state.0 {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    state.1 -= 1;
                    return None;
                }
                state = self.freed.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
            }
            state.1 -= 1;
        }
        state.0 = true;
        Some(TurnHeld(self))
    }

    /// 现在排队的有几个。
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        locked(&self.state).1
    }
}

impl Drop for TurnHeld<'_> {
    fn drop(&mut self) {
        locked(&self.0.state).0 = false;
        self.0.freed.notify_all();
    }
}

/// 有上限的并发门(给重分析接口用: 同时最多 `limit` 个在跑, 超过的排队等 `wait`, 队列满了就请对方稍后再试)。
pub struct Pool {
    state: std::sync::Mutex<(usize, usize)>, // (正在跑的数量, 排队数量)
    freed: std::sync::Condvar,
    pub limit: usize,
    pub wait: std::time::Duration,
    pub line: usize,
}

pub struct PoolHeld<'a>(&'a Pool);

impl Pool {
    pub fn new(limit: usize, wait: std::time::Duration, line: usize) -> Pool {
        Pool { state: std::sync::Mutex::new((0, 0)), freed: std::sync::Condvar::new(), limit: limit.max(1), wait, line }
    }

    pub fn enter(&self) -> Option<PoolHeld<'_>> {
        let deadline = std::time::Instant::now() + self.wait;
        let mut state = locked(&self.state);
        if state.0 >= self.limit {
            if state.1 >= self.line {
                return None;
            }
            state.1 += 1;
            while state.0 >= self.limit {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    state.1 -= 1;
                    return None;
                }
                state = self.freed.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
            }
            state.1 -= 1;
        }
        state.0 += 1;
        Some(PoolHeld(self))
    }
}

impl Drop for PoolHeld<'_> {
    fn drop(&mut self) {
        let mut state = locked(&self.0.state);
        state.0 = state.0.saturating_sub(1);
        drop(state);
        self.0.freed.notify_one();
    }
}

/// 锁被别的线程弄"中毒"了(那个线程出了意外)也照常用: 看板不能因为一次意外就整个停摆。
/// 把一批彼此独立的活分给几个线程做(最多 `threads` 个), 结果按原来的顺序交回。
/// 读库、解压一天几百轮这种慢活用它: 机器有几个核就快几倍。
pub fn par_map<T: Send, R: Send>(items: Vec<T>, threads: usize, work: impl Fn(T) -> R + Sync) -> Vec<R> {
    let count = items.len();
    let threads = threads.min(count).max(1);
    if threads <= 1 {
        return items.into_iter().map(work).collect();
    }
    let queue = std::sync::Mutex::new(items.into_iter().enumerate());
    let results = std::sync::Mutex::new((0..count).map(|_| None).collect::<Vec<Option<R>>>());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let next = locked(&queue).next();
                let Some((index, item)) = next else { break };
                let out = work(item);
                locked(&results)[index] = Some(out);
            });
        }
    });
    results.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner()).into_iter().flatten().collect()
}

/// 慢活最多同时用几个线程(看机器有几个核, 最多 4 个, 留着别的请求用)。
pub fn heavy_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |count| count.get()).clamp(1, 4)
}

pub fn locked<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests;
