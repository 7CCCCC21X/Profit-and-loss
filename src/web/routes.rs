//! 路由: 一个请求交给谁处理, 以及各个 `/api/*` 接口。

use std::sync::Arc;

use jiff::civil::Date;
use serde_json::{json, Map, Value};

use crate::clock::shift_date;
use crate::py::{self, dumps, Json};

use super::app::{OverallPart, OverallSpan};
use super::assets::{self, content_type, HTML_TYPE, JSON_TYPE};
use super::http::{expired_cookie, split_target, unquote, Body, Exchange, Login, Reply, Request, Site, LOGIN_CSP, MAX_LOGIN_BODY};
use super::lab::{book_request, BOOK_TIMEOUT};
use super::overall::{Sort, Top};
use super::ties::{TieSpan, MAX_TIE_DAYS, TIE_DAYS};
use super::watch::Saved;
use super::{
    clean_addresses, guarded, is_address, parse_hours, parse_iso_day, parse_iso_day_value, record_fields, Fail, Out, Params, ACCOUNT_ACTIVE_DAYS,
    ACCOUNT_ACTIVE_MAX_DAYS, ACTIVITY_LOCAL_WAIT, MAX_ADDRESSES, MAX_ADDRESS_DAYS, MAX_FLAGS, MAX_OVERALL_DAYS, MAX_TOTAL_DAYS, TOTALS_WAIT,
};

fn json_reply(data: &Value) -> Reply {
    Reply::new(200, dumps(data, Json::COMPACT).into_bytes(), JSON_TYPE)
}

fn failure(status: u16, message: &str) -> Reply {
    Reply::new(status, dumps(&json!({"error": message}), Json::COMPACT).into_bytes(), JSON_TYPE)
}

/// 处理一个请求。返回 `None` 表示不用回答(对方已经断开了), 直接关连接。
pub fn respond(site: &Site, exchange: &mut Exchange) -> Option<Reply> {
    let log = &site.app.log;
    let outcome = guarded(|| route(site, exchange)).unwrap_or_else(|detail| Err(Fail::Internal(detail)));
    Some(match outcome {
        Ok(reply) => reply,
        Err(Fail::Bad(message)) => failure(400, &message),
        Err(Fail::Forbidden(message)) => failure(403, &message),
        // 没登录: 不带 WWW-Authenticate —— 带了的话浏览器会弹它自己的登录框(还要填用户名); 登录用的是看板自己的登录页
        Err(Fail::Unauthorized(message)) => failure(401, &message),
        Err(Fail::NotFound(message)) => failure(404, &message),
        Err(Fail::Api(err)) => failure(502, &format!("接口错误: {err}")),
        Err(Fail::Gone) => return None,
        Err(Fail::Internal(detail)) => {
            // 出错细节只记在服务端, 不发给浏览器
            log(&format!("[注意] 处理请求时出错: {detail}"));
            failure(500, "服务内部出错, 详情见运行窗口")
        }
    })
}

fn route(site: &Site, exchange: &mut Exchange) -> Out<Reply> {
    let request = exchange.request;
    site.gate.check_host(request)?;
    let (path, query) = split_target(&request.target);
    let posting = request.method == "POST";
    if !posting && path == "/healthz" {
        // 给部署平台、容器探活用: 不用登录, 只答一句 ok, 不带任何信息(进程在、能接请求就算活着)
        return Ok(Reply::new(200, b"ok\n".to_vec(), "text/plain; charset=utf-8"));
    }
    if site.gate.locked() {
        // 设了访问密码: 登录页和它用的两个文件谁都能取, 交密码的地方谁都能交; 别的一律要先登录
        match (posting, path.as_str()) {
            (true, "/login") => return login(site, exchange),
            // 这个地址只用来交表单; 有人直接打开它, 就送回首页(没登录的话, 首页出来的就是登录页)
            (false, "/login") => return Ok(redirect("/")),
            _ => {}
        }
        if !site.gate.logged_in(request, site.app.engine.now() as i64) {
            return match (posting, path.as_str()) {
                (false, "/" | "/index.html") => login_page(site, given(&query, "login")),
                (false, "/login.css" | "/login.js") => serve_static(site, request, &path),
                _ => Err(Fail::Unauthorized("需要登录".into())),
            };
        }
    }
    if let Some(name) = path.strip_prefix("/api/") {
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Err(Fail::not_found("没有这个接口"));
        }
        return if posting { api_post(site, exchange, name, &query) } else { api_get(site, name, &query) };
    }
    if posting {
        return Err(Fail::not_found("没有这个接口"));
    }
    serve_static(site, request, &path)
}

/// 登录页里放"上一次为什么没登录成"的地方。
pub const LOGIN_MESSAGE_SLOT: &str = "<!--message-->";

/// 让浏览器改去看板里的另一个地址。交完表单之后用: 这样刷新页面不会把表单再交一遍。
fn redirect(target: impl Into<String>) -> Reply {
    Reply { extra: vec![("Location", target.into())], ..Reply::new(303, Vec::new(), "text/plain; charset=utf-8") }
}

/// 登录页: 只有一个密码框。`why`: 上一次没登录成的原因(交完表单被送回 `/?login=wrong` 这样的地址)。
fn login_page(site: &Site, why: &str) -> Out<Reply> {
    let message = match why {
        "wrong" => "密码不对, 再输一次。",
        "busy" => "密码输错的次数太多了, 请过一分钟再试。",
        _ => "",
    };
    let page = site.app.assets.read("login.html")?.replace(LOGIN_MESSAGE_SLOT, message);
    // 这一页要能把表单交回看板(平常的页面不许交表单); 交的时候让浏览器照实说来源 —— 来源是 https 的, 登录的 Cookie 就标上"只走 HTTPS"
    let extra = vec![("Content-Security-Policy", LOGIN_CSP.to_string()), ("Referrer-Policy", "same-origin".to_string())];
    Ok(Reply { extra, ..Reply::new(200, page.into_bytes(), HTML_TYPE) })
}

/// 登录: 登录页把密码放在表单里交上来(`password=…`)。密码对了就发一个 Cookie。
/// 不管成没成, 都让浏览器回首页 —— 没成的话首页出来的还是登录页, 上面带着一句为什么。
///
/// 登录不看请求的来源(Origin), 和别的 POST 不一样: 登录凭的是密码 —— 别的网站就算替人交了这个表单, 也得先知道密码,
/// 而知道密码的人本来就能登录。看了反而坏事: 前面的反向代理改写了 Host 时, 人会被挡在登录页外面, 连看板都打不开。
///
/// 不过浏览器自己明说"这是别的网站发起的"(Sec-Fetch-Site: cross-site, 页面里的脚本改不了它, 反向代理改写 Host
/// 也不影响它)的不收, 也不算输错: 不然别的网站可以借来访者的浏览器不停地交错的密码, 把输错的名额用光。
fn login(site: &Site, exchange: &mut Exchange) -> Out<Reply> {
    let request = exchange.request;
    if request.header("sec-fetch-site").eq_ignore_ascii_case("cross-site") {
        return Err(Fail::Forbidden("登录要在看板自己的登录页上交".into()));
    }
    let content_type = request.header("content-type").split(';').next().map(py::strip).unwrap_or_default().to_lowercase();
    if content_type != "application/x-www-form-urlencoded" {
        return Err(Fail::bad("登录要用登录页上的表单"));
    }
    let raw = exchange.read_sized(MAX_LOGIN_BODY)?;
    let form = String::from_utf8_lossy(&raw);
    let password = form
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == "password")
        .map(|(_, value)| unquote(&value.replace('+', " ")))
        .unwrap_or_default();
    let (_, query) = split_target(&request.target);
    let market_raw = given(&query, "market");
    let kept_market = (!market_raw.is_empty() && site.app.markets.iter().any(|m| m.series() == market_raw)).then_some(market_raw);
    let dest = |why: Option<&str>| match (why, kept_market) {
        (None, None) => "/".to_string(),
        (None, Some(m)) => format!("/?market={m}"),
        (Some(w), None) => format!("/?login={w}"),
        (Some(w), Some(m)) => format!("/?login={w}&market={m}"),
    };
    // 这个浏览器以前登录成功过的话, 它输错的次数单独算(见 Gate::try_password)
    let device = site.gate.known_device(request);
    Ok(match site.gate.try_password(&password, device.as_deref()) {
        Login::Granted => {
            let mut reply = redirect(dest(None));
            let secure = site.gate.over_https(request);
            if let Some(cookie) = site.gate.session_cookie(site.app.engine.now() as i64, secure) {
                reply.extra.push(("Set-Cookie", cookie));
            }
            // 头一回在这个浏览器上登录成功: 发一个"认得它"的 Cookie
            if let Some(cookie) = device.is_none().then(|| site.gate.device_cookie(secure)).flatten() {
                reply.extra.push(("Set-Cookie", cookie));
            }
            reply
        }
        Login::Wrong => redirect(dest(Some("wrong"))),
        Login::Busy { first } => {
            if first {
                (site.app.log)(&format!(
                    "[注意] 访问密码在 {:.0} 秒里被输错了 {} 次, 先不接受登录, 过一会儿自动恢复(已经登录的不受影响)",
                    site.gate.login_window, site.gate.login_tries
                ));
            }
            redirect(dest(Some("busy")))
        }
    })
}

/// `/js/app.js`、`/index.html` 这样的路径: 最多一层目录, 只有字母、数字、下划线、连字符和点, 扩展名是页面用得到的那几种。
fn is_static_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let word = |text: &str, dots: bool| {
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') || (dots && byte == b'.'))
    };
    let file = match rest.split_once('/') {
        Some((folder, _)) if !word(folder, false) => return false,
        Some((_, file)) => file,
        None => rest,
    };
    match file.rsplit_once('.') {
        Some((stem, extension)) => word(stem, true) && matches!(extension, "html" | "css" | "js" | "svg"),
        None => false,
    }
}

fn serve_static(site: &Site, request: &Request, path: &str) -> Out<Reply> {
    let path = if path == "/" { "/index.html" } else { path };
    if !is_static_path(path) || path.contains("..") {
        return Err(Fail::not_found("没有这个页面"));
    }
    let name = path.trim_start_matches('/');
    let kind = content_type(name).ok_or_else(|| Fail::not_found("没有这个页面"))?;
    if !name.ends_with(".html") {
        if let Some(cached) = site.app.assets.embedded_cached(name) {
            let fresh = assets::still_fresh(request.header("if-none-match"), &cached.etag);
            let extra = vec![("Cache-Control", "private, no-cache".to_string()), ("ETag", cached.etag.clone())];
            if fresh {
                return Ok(Reply { extra, ..Reply::new(304, Vec::new(), kind) });
            }
            let accepts = request.header("accept-encoding").to_ascii_lowercase().contains("gzip");
            let (body, gzipped) = match (accepts, &cached.zipped) {
                (true, Some(zipped)) => (Body::Shared(zipped.clone()), true),
                _ => (Body::Shared(cached.raw.clone()), false),
            };
            return Ok(Reply { body, gzipped, extra, ..Reply::new(200, Vec::new(), kind) });
        }
    }
    let text = site.app.assets.read(name)?;
    if name.ends_with(".html") {
        // 页面本身每次都整个重新给: 同一个地址, 没登录时给的是登录页, 登录了给的是看板
        return Ok(Reply::new(200, text.into_owned().into_bytes(), kind));
    }
    // 脚本和样式: 浏览器可以留一份, 但每次用之前都得来问一声变了没有(no-cache), 所以看板更新以后不会用到旧的;
    // 没变就只回一句"没变"(304), 不再把内容发一遍。private: 只许浏览器自己留, 中间的代理不许留
    let tag = assets::fingerprint(&text);
    let fresh = assets::still_fresh(request.header("if-none-match"), &tag);
    let extra = vec![("Cache-Control", "private, no-cache".to_string()), ("ETag", tag)];
    let (status, body) = if fresh { (304, Vec::new()) } else { (200, text.into_owned().into_bytes()) };
    Ok(Reply { extra, ..Reply::new(status, body, kind) })
}

fn given<'a>(query: &'a Params, key: &str) -> &'a str {
    query.get(key).map(String::as_str).unwrap_or_default()
}

/// 压缩好的一份 JSON 原样发出去。
fn packed(payload: Arc<Vec<u8>>) -> Reply {
    Reply { status: 200, body: Body::Shared(payload), content_type: JSON_TYPE, gzipped: true, extra: Vec::new() }
}

/// 页面是不是只要一小份(top=前几名), 要的话还想看哪个地址自己的一行(address, 可以不给)。没写 top 的给整份。
fn brief_ask(query: &Params) -> Out<Option<(usize, Option<&str>)>> {
    let text = given(query, "top");
    if text.is_empty() {
        return Ok(None);
    }
    let top = py::parse_int(text).filter(|top| (1..=1000).contains(top)).ok_or_else(|| Fail::bad("top 应当是 1 ~ 1000"))?;
    let address = given(query, "address");
    if !address.is_empty() && !is_address(address) {
        return Err(Fail::bad(WRONG_ADDRESS));
    }
    Ok(Some((top as usize, Some(address).filter(|address| !address.is_empty()))))
}

/// 汇总页是不是只要一部分: 给了 top(前几名)或者 since(手上那一份的版本)时, 前几名照什么排、算哪些市场; 都没给的给整份。
fn overall_ask(query: &Params) -> Out<Option<Top>> {
    if given(query, "top").is_empty() && given(query, "since").is_empty() {
        return Ok(None);
    }
    let brief = brief_ask(query)?;
    let whole = |key: &str| match given(query, key) {
        "" => Ok(None),
        text => py::parse_int(text).filter(|number| *number >= 0).map(Some).ok_or_else(|| Fail::bad(format!("{key} 应当是不小于 0 的整数"))),
    };
    let usual = Top::default();
    Ok(Some(Top {
        rows: brief.map_or(usual.rows, |(top, _)| top),
        sort: match given(query, "sort") {
            "" => usual.sort,
            text => Sort::parse(text).ok_or_else(|| Fail::bad("sort 应当是 pnl、volume 或者 roi"))?,
        },
        ascending: match given(query, "dir") {
            "" | "desc" => false,
            "asc" => true,
            _ => return Err(Fail::bad("dir 应当是 desc 或者 asc")),
        },
        least: whole("least")?.unwrap_or(0),
        interval: whole("interval")?,
        group: Some(given(query, "group").to_string()).filter(|group| !group.is_empty()),
        asked: brief.and_then(|(_, address)| address.map(str::to_string)),
    }))
}

/// 页面可以要的最晚的一天: 明天(时区不同, 页面那边可能已经是明天了)。
fn too_late(site: &Site, day: Date) -> bool {
    shift_date(site.app.engine.today(), 1).is_none_or(|limit| day > limit)
}

/// 允许查询的 Unix 秒上限(2100-01-01): 防止超大时间戳在 jiff::Timestamp::MAX 处静默回落到 1970 或触发 9999-12-31 越界 500。
const MAX_UNIX_TS: i64 = 4_102_444_800;

fn parse_window(site: &Site, engine: &super::engine::Engine, query: &Params) -> Out<Option<(i64, i64)>> {
    match (given(query, "from"), given(query, "to")) {
        ("", "") => Ok(None),
        (x, y) if !x.is_empty() && !y.is_empty() => {
            let from_ts = py::parse_int(x).filter(|v| (1..=MAX_UNIX_TS).contains(v)).ok_or_else(|| Fail::bad("from 参数无效"))?;
            let to_ts = py::parse_int(y)
                .filter(|v| *v > from_ts && *v <= MAX_UNIX_TS && *v - from_ts <= 31 * 86400)
                .ok_or_else(|| Fail::bad("to 参数无效"))?;
            let last_day = engine.day_of(to_ts.saturating_sub(1).max(from_ts));
            if too_late(site, last_day) {
                return Err(Fail::bad("这一天还没到"));
            }
            Ok(Some((from_ts, to_ts)))
        }
        _ => Err(Fail::bad("from 和 to 需要同时提供")),
    }
}

const WRONG_START: &str = "start 应当是这一轮开始的 Unix 秒";
const WRONG_ADDRESS: &str = "地址应当是 0x 开头、后面 40 位十六进制字符";

fn api_get(site: &Site, name: &str, query: &Params) -> Out<Reply> {
    let app = &site.app;
    // 页面要看的市场(series=系列名, 不给就是第一个市场)。和市场无关的接口(观察列表、备注名、昵称、API 用户标记……)不看它
    let market = || app.market(given(query, "series"));
    let data = match name {
        "meta" => {
            // 看板没管页面要的那个市场(旧链接、看板改了管哪几个市场)不算错: 给第一个市场的, 告诉页面要的那个没有
            let mut meta = match market() {
                Ok(market) => app.meta_for(market),
                Err(_) => {
                    let mut meta = app.meta();
                    meta["seriesMissing"] = json!(true);
                    meta
                }
            };
            meta["login"] = json!(site.gate.locked()); // 设了访问密码: 页面上给一个"退出登录"
            meta
        }
        "status" => return Ok(json_reply(&*market()?.status()?)),
        // 平局提醒: 看板管的各个市场到今天为止 days 天(不给是今天和昨天)判了平局的轮次, 和每天结算了几轮、平了几轮
        "ties" => {
            if let Some(hours) = parse_hours(query)? {
                return Ok(json_reply(&*app.recent_ties(TieSpan::Hours(hours))?));
            }
            let count = match given(query, "days") {
                "" => TIE_DAYS as i64,
                text => py::parse_int(text)
                    .filter(|count| (1..=MAX_TIE_DAYS as i64).contains(count))
                    .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_TIE_DAYS} 天")))?,
            };
            return Ok(json_reply(&*app.recent_ties(TieSpan::Days(count as usize))?));
        }
        // Telegram 平局提醒状态(不暴露 Bot Token 或完整 chat_id)
        "telegram" => app.telegram.status(),
        "day" => {
            let day = parse_iso_day(given(query, "date"))?;
            if too_late(site, day) {
                return Err(Fail::bad("这一天还没到"));
            }
            let engine = &market()?.engine;
            // since: 页面手上那一份的签名 —— 说得准变了哪些就只给变了的, 说不准照旧给整份
            let since = given(query, "since");
            if let Some(changed) = if since.is_empty() { None } else { engine.day_delta(day, since)? } {
                return Ok(packed(Arc::new(changed)));
            }
            let (_, payload) = match brief_ask(query)? {
                Some((top, asked)) => engine.day_brief(day, top, asked)?,
                None => engine.day_payload(day)?,
            };
            return Ok(packed(payload));
        }
        // 滚动近 N 小时(默认 24H)排行榜与轮次汇总, 与 /api/day 同结构
        "recent" => {
            let hours = parse_hours(query)?.unwrap_or(24);
            let engine = &market()?.engine;
            let (_, payload) = match brief_ask(query)? {
                Some((top, asked)) => engine.recent_brief(hours, top, asked)?,
                None => engine.recent_payload(hours)?,
            };
            return Ok(packed(payload));
        }
        // 同步下单关联地址识别(纯本地 SQLite)
        "cohorts" => {
            let address = given(query, "address");
            if !is_address(address) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            let market = market()?;
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = match given(query, "days") {
                "" => 1,
                text => py::parse_int(text)
                    .filter(|c| (1..=MAX_OVERALL_DAYS as i64).contains(c))
                    .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_OVERALL_DAYS} 天")))?,
            };
            let window = parse_window(site, &market.engine, query)?;
            let Some(_slot) = site.analytics.enter() else {
                return Err(Fail::bad("分析请求较多, 请稍后再试"));
            };
            super::analytics::cohorts(&market.engine, address, end, count as usize, window)?
        }
        // 指定双钱包(A vs B)集群与成交时间比对(纯本地 SQLite)
        "pair" => {
            let a = given(query, "a");
            let b = given(query, "b");
            if !is_address(a) || !is_address(b) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            let market = market()?;
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = match given(query, "days") {
                "" => 7,
                text => py::parse_int(text)
                    .filter(|c| (1..=MAX_OVERALL_DAYS as i64).contains(c))
                    .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_OVERALL_DAYS} 天")))?,
            };
            let window = parse_window(site, &market.engine, query)?;
            let Some(_slot) = site.analytics.enter() else {
                return Err(Fail::bad("分析请求较多, 请稍后再试"));
            };
            super::analytics::pair_compare(&market.engine, a, b, end, count as usize, window)?
        }
        // 单轮疑似同集群钱包自动识别(本轮首尾时间贴近 + 近期参与场次重合度交叉验证, 纯本地 SQLite)
        "roundclusters" => {
            let start = py::parse_int(given(query, "start"))
                .filter(|s| (0..=MAX_UNIX_TS).contains(s))
                .ok_or_else(|| Fail::bad(WRONG_START))?;
            let days = match given(query, "days") {
                "" => 3,
                text => py::parse_int(text)
                    .filter(|c| (1..=14).contains(c))
                    .ok_or_else(|| Fail::bad("days 应当是 1 ~ 14 天"))?,
            };
            let scope = match given(query, "scope") {
                "" | "win" => "win",
                "all" => "all",
                _ => return Err(Fail::bad("scope 应当是 win 或 all")),
            };
            let max_gap = match given(query, "gap") {
                "" => 15,
                text => py::parse_int(text)
                    .filter(|g| (1..=60).contains(g))
                    .ok_or_else(|| Fail::bad("gap 应当是 1 ~ 60 秒"))?,
            };
            let market = market()?;
            if too_late(site, market.engine.day_of(start)) {
                return Err(Fail::bad("这一天还没到"));
            }
            let Some(_slot) = site.analytics.enter() else {
                return Err(Fail::bad("分析请求较多, 请稍后再试"));
            };
            super::analytics::round_clusters(&market.engine, start, days as usize, scope, max_gap)?
        }
        // 同周期跨市场同向联动统计(到 end 为止 days 天; 给 hours 的是滚动近几个小时)
        "correlate" => {
            let market = market()?;
            if let Some(hours) = parse_hours(query)? {
                return Ok(json_reply(&super::analytics::correlate_recent(app, market, hours)?));
            }
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = match given(query, "days") {
                "" => 7,
                text => py::parse_int(text)
                    .filter(|c| (1..=MAX_OVERALL_DAYS as i64).contains(c))
                    .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_OVERALL_DAYS} 天")))?,
            };
            super::analytics::correlate(app, market, end, count as usize)?
        }
        // 跟单实测: 按录下来的盘口, 隔 0 / 2 / 5 / 10 秒照着它进出。fetch=1: 缺的逐笔成交去拉(不然只看拉过的)
        "copycheck" => {
            let address = given(query, "address");
            if !is_address(address) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            let market = market()?;
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = match given(query, "days") {
                "" => 7,
                text => py::parse_int(text)
                    .filter(|c| (1..=MAX_OVERALL_DAYS as i64).contains(c))
                    .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_OVERALL_DAYS} 天")))?,
            };
            let budget = match given(query, "budget") {
                "" => 100.0,
                text => text
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && (1.0..=100_000.0).contains(v))
                    .ok_or_else(|| Fail::bad("budget 应当在 1 ~ 100000 之间"))?,
            };
            let window = parse_window(site, &market.engine, query)?;
            let fetch = given(query, "fetch") == "1";
            super::copycheck::copy_check(market, &super::copycheck::CopyAsk { address, end, days: count as usize, window, budget, fetch })?
        }
        "address" => {
            let day = parse_iso_day(given(query, "date"))?;
            let listed = Value::Array(given(query, "address").split(',').map(Value::from).collect());
            let addresses = clean_addresses(&listed, MAX_ADDRESSES)?;
            if addresses.is_empty() {
                return Err(Fail::bad("缺少地址"));
            }
            json!({"date": day.to_string(), "fields": record_fields(), "addresses": market()?.engine.address_days(day, &addresses)?})
        }
        "round" => {
            let start = py::parse_int(given(query, "start")).filter(|start| (0..1i64 << 40).contains(start)).ok_or_else(|| Fail::bad(WRONG_START))?;
            market()?.engine.round_detail(start)?
        }
        // 每天全体地址的合计(平台每天净收的手续费): 到 end 为止 days 天
        "totals" => {
            let end = parse_iso_day(given(query, "end"))?;
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = py::parse_int(given(query, "days"))
                .filter(|count| (1..=MAX_TOTAL_DAYS as i64).contains(count))
                .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_TOTAL_DAYS} 天")))?;
            market()?.totals(end, count as usize, TOTALS_WAIT)?
        }
        // 汇总页: 全部市场合起来, 到 end 为止 days 天每个地址的盈亏、玩过哪几个市场; 给了 address 只要这一个地址,
        // 给了几个(逗号隔开, 观察列表用)只要这几个。给 hours 的是滚动近几个小时(近 24H), 不用给 end 和 days。
        // 给 top 的只要前几名和全体的合计, 给 since 的只要那一版以后变了的(见 App::overall_part)
        "overall" => {
            let span = if let Some(hours) = parse_hours(query)? {
                OverallSpan::Recent(hours)
            } else {
                let end = parse_iso_day(given(query, "end"))?;
                if too_late(site, end) {
                    return Err(Fail::bad("这一天还没到"));
                }
                let count = py::parse_int(given(query, "days"))
                    .filter(|count| (1..=MAX_OVERALL_DAYS as i64).contains(count))
                    .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_OVERALL_DAYS} 天")))?;
                OverallSpan::days(end, count as usize)
            };
            if let Some(want) = overall_ask(query)? {
                let since = Some(given(query, "since")).filter(|since| !since.is_empty());
                return Ok(match app.overall_part(&span, &want, since, TOTALS_WAIT)? {
                    OverallPart::Whole(payload) => packed(payload),
                    OverallPart::Piece(data) => json_reply(&data),
                });
            }
            let asked = given(query, "address");
            if asked.is_empty() {
                return Ok(packed(app.overall_gzip(&span, TOTALS_WAIT)?));
            }
            let listed = Value::Array(asked.split(',').map(Value::from).collect());
            match clean_addresses(&listed, MAX_ADDRESSES)?.as_slice() {
                [] => return Err(Fail::bad(WRONG_ADDRESS)),
                [only] => app.overall(&span, Some(only), TOTALS_WAIT)?,
                several => app.overall_some(&span, several, TOTALS_WAIT)?,
            }
        }
        // 策略页: 到 end 为止 days 天里每一天各轮的概况(结果、BTC 起止价、成交额、价格走势), 不带地址; 给 hours 的是滚动近几个小时的
        "rounds" => {
            if let Some(hours) = parse_hours(query)? {
                return Ok(Reply::new(200, market()?.round_recent(hours)?, JSON_TYPE));
            }
            let end = parse_iso_day(given(query, "end"))?;
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = py::parse_int(given(query, "days"))
                .filter(|count| (1..=MAX_TOTAL_DAYS as i64).contains(count))
                .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_TOTAL_DAYS} 天")))?;
            return Ok(Reply::new(200, market()?.round_days(end, count as usize, TOTALS_WAIT)?, JSON_TYPE));
        }
        // 到 end(默认今天)为止 days 天里出现过的地址, 同一个地址只算一次, 带着各自的 API 用户标记: 导出全部地址、拿去 predict.fun 查用
        "addresses" => {
            let market = market()?;
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let count = py::parse_int(given(query, "days"))
                .filter(|count| (1..=MAX_ADDRESS_DAYS as i64).contains(count))
                .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {MAX_ADDRESS_DAYS} 天")))?;
            return Ok(Reply::new(200, app.address_list(market, end, count as usize)?, JSON_TYPE));
        }
        // 榜单 Top N 批量提取与按日导出(支持单市场/按标的/全市场、自定义起止日期、每天前 N 名或区间总榜前 N 名)
        "dailytop" => {
            let scope = match given(query, "scope") {
                "" => given(query, "series").to_string(),
                text => text.to_string(),
            };
            let today = app.engine.today();
            let end = match given(query, "end") {
                "" => today,
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let start = match given(query, "start") {
                "" => {
                    let count = match given(query, "days") {
                        "" => 10,
                        text => py::parse_int(text)
                            .filter(|c| (1..=super::topn::MAX_TOPN_DAYS as i64).contains(c))
                            .ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {} 天", super::topn::MAX_TOPN_DAYS)))?,
                    };
                    shift_date(end, -(count - 1)).ok_or_else(|| Fail::bad("日期超出了能表示的范围"))?
                }
                text => parse_iso_day(text)?,
            };
            if too_late(site, start) {
                return Err(Fail::bad("开始日期还没到"));
            }
            let top = match given(query, "top") {
                "" => 10,
                text => py::parse_int(text)
                    .filter(|n| (1..=super::topn::MAX_TOPN as i64).contains(n))
                    .ok_or_else(|| Fail::bad(format!("top 应当是 1 ~ {}", super::topn::MAX_TOPN)))? as usize,
            };
            let mode = super::topn::TopMode::parse(given(query, "mode"))?;
            let metric = super::topn::TopMetric::parse(given(query, "metric"))?;
            let only_profit = match given(query, "onlyProfit") {
                "" => matches!(metric, super::topn::TopMetric::Pnl | super::topn::TopMetric::Loss),
                "1" | "true" => true,
                "0" | "false" => false,
                _ => return Err(Fail::bad("onlyProfit 应当是 0 或 1")),
            };
            let min_rounds = match given(query, "minRounds") {
                "" => 0,
                text => py::parse_int(text)
                    .filter(|n| (0..=100_000).contains(n))
                    .ok_or_else(|| Fail::bad("minRounds 应当是 0 ~ 100000 的整数"))?,
            };
            let max_rounds = match given(query, "maxRounds") {
                "" => 0,
                text => py::parse_int(text)
                    .filter(|n| (0..=100_000).contains(n))
                    .ok_or_else(|| Fail::bad("maxRounds 应当是 0 ~ 100000 的整数"))?,
            };
            if min_rounds > 0 && max_rounds > 0 && min_rounds > max_rounds {
                return Err(Fail::bad("minRounds 不能大于 maxRounds"));
            }
            let min_volume = match given(query, "minVolume") {
                "" => 0,
                text => text
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && (0.0..=1_000_000_000.0).contains(v))
                    .map(|v| (v * 1_000_000.0).round() as i64)
                    .ok_or_else(|| Fail::bad("minVolume 应当是非负数字(USDT)"))?,
            };
            let api = super::topn::ApiFilter::parse(given(query, "api"))?;
            let role = super::topn::RoleFilter::parse(given(query, "role"))?;
            let Some(_slot) = site.analytics.enter() else {
                return Err(Fail::bad("提取请求较多, 请稍后再试"));
            };
            let req = super::topn::TopRequest { scope, start, end, top, mode, metric, only_profit, min_rounds, max_rounds, min_volume, api, role };
            super::topn::daily_top(app, &req)?
        }
        // 一个地址在 Predict 上的第一笔成交(接口不给注册日期, 拿它当"注册了多久"的近似): 缓存里没有的当场去查
        "account" => {
            let address = given(query, "address");
            if !is_address(address) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            app.accounts.lookup(address)?
        }
        // 一个地址的真实活跃天数: Predict 全平台最近 days 天(默认 30, 最多 90) + 当前市场本地缓存全部天数, 不受页面顶部日期范围限制
        "activity" => {
            let address = given(query, "address");
            if !is_address(address) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            let count = match given(query, "days") {
                "" => ACCOUNT_ACTIVE_DAYS as i64,
                text => py::parse_int(text).ok_or_else(|| Fail::bad(format!("days 应当是 1 ~ {ACCOUNT_ACTIVE_MAX_DAYS} 天")))?,
            };
            if !(1..=ACCOUNT_ACTIVE_MAX_DAYS as i64).contains(&count) {
                return Err(Fail::bad(format!("days 应当是 1 ~ {ACCOUNT_ACTIVE_MAX_DAYS} 天")));
            }
            let local = market()?.engine.address_history(address, ACTIVITY_LOCAL_WAIT)?;
            let platform = app.accounts.activity(address, count as usize)?;
            json!({
                "address": address.to_lowercase(),
                "tz": app.engine.zone.label,
                "today": app.engine.today().to_string(),
                "days": count,
                "platform": platform,
                "local": local,
            })
        }
        "names" => json!({"names": app.engine.cache.all_names()?}),
        "watchlist" => {
            let (items, revision) = app.watchlist.current();
            json!({"items": items, "revision": revision})
        }
        "remarks" => json!({"names": app.remarks.get()}),
        "live" => market()?.live_view(&app.watchlist.addresses())?,
        // 实时监控里一个地址这一轮(round=prev: 上一轮)的对手方
        "livepeers" => {
            let address = given(query, "address");
            if !is_address(address) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            let prev = match given(query, "round") {
                "" | "now" => false,
                "prev" => true,
                _ => return Err(Fail::bad("round 应当是 now(这一轮)或 prev(上一轮)")),
            };
            market()?.live_peers(address, prev)?
        }
        "book" => market()?.book_view(if given(query, "round") == "next" { 1 } else { 0 }),
        "versus" => {
            let market = market()?;
            let address = given(query, "address");
            let peer = query.get("peer").map(String::as_str);
            if !is_address(address) || peer.is_some_and(|peer| !is_address(peer)) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            // 只看某一轮(地址页逐轮明细里点的): 给 start 就行, 日期从它算
            if let Some(text) = query.get("start") {
                let start = py::parse_int(text).filter(|start| (0..=MAX_UNIX_TS).contains(start)).ok_or_else(|| Fail::bad(WRONG_START))?;
                if peer.is_some() {
                    return Err(Fail::bad("只看某一轮时不能再给 peer"));
                }
                if too_late(site, market.engine.day_of(start)) {
                    return Err(Fail::bad("这一天还没到"));
                }
                return Ok(json_reply(&market.versus.round(start, address)?));
            }
            let day = parse_iso_day(given(query, "date"))?;
            if too_late(site, day) {
                return Err(Fail::bad("这一天还没到"));
            }
            // levels=1: 另外带上按价位的账; levels=only: 只要按价位的账; peek=1: 只看缓存里有的, 不去拉;
            // from、to: 只算这一天里、这一段时间开始的轮次(近 24 小时跨着两天, 一天一天地问)
            let want = super::versus::Want {
                window: parse_window(site, &market.engine, query)?,
                levels: matches!(given(query, "levels"), "1" | "only"),
                levels_only: given(query, "levels") == "only",
                peek: given(query, "peek") == "1",
            };
            if want.levels_only && peer.is_some() {
                return Err(Fail::bad("只要按价位的账时不能再给 peer"));
            }
            market.versus.day(day, address, peer, given(query, "brief") == "1", want)?
        }
        "flags" => app.flags.summary()?,
        "anomalies" => {
            let filter = super::anomaly::ListFilter {
                window: match given(query, "window") { "" => "24h".into(), s => s.to_ascii_lowercase() },
                asset: given(query, "asset").to_ascii_uppercase(),
                interval: match given(query, "interval") {
                    "" => None,
                    text => Some(
                        py::parse_int(text)
                            .filter(|iv| *iv > 0 && *iv <= 86400)
                            .ok_or_else(|| Fail::bad("interval 应当是正整数秒(如 300/900/3600)"))?,
                    ),
                },
                role: match given(query, "role") { "" => "all".into(), s => s.to_ascii_lowercase() },
                age: match given(query, "age") { "" => "all".into(), s => s.to_ascii_lowercase() },
                min_pnl_u: match given(query, "minPnl") {
                    "" => None,
                    text => Some(
                        text.parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && (-1_000_000.0..=10_000_000.0).contains(v))
                            .ok_or_else(|| Fail::bad("minPnl 应当是合法数字"))?,
                    ),
                },
                status: match given(query, "status") { "" => "all".into(), s => s.to_ascii_lowercase() },
                sort: match given(query, "sort") { "" => "pnl".into(), s => s.to_string() },
                dir: match given(query, "dir") { "" => "desc".into(), s => s.to_ascii_lowercase() },
                only_alerted: matches!(given(query, "only"), "1" | "true"),
                limit: match given(query, "limit") {
                    "" => 120,
                    text => py::parse_int(text).filter(|n| (1..=500).contains(n)).unwrap_or(120) as usize,
                },
            };
            app.anomaly.list(&filter, app.engine.now() as i64)?
        }
        "anomalybadges" => app.anomaly.badges(app.engine.now() as i64)?,
        "anomalyprofile" => {
            let address = given(query, "address");
            if !is_address(address) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            app.anomaly.profile(address, &app.markets, app.engine.now() as i64)?
        }
        "anomalysettings" => app.anomaly.status_summary(),
        "researchconfig" => app.research.config_json(),
        // 联网自检: Predict 接口、Telegram 机器人、Etherscan Key 连不连得上(15 秒内再问给上次的)
        "selfcheck" => super::selfcheck::run(app),
        "suspicious" => {
            let market = market()?;
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let days = match given(query, "days") {
                "" => 7,
                text => py::parse_int(text).filter(|n| (1..=30).contains(n)).ok_or_else(|| Fail::bad("days 应当在 1 到 30 之间"))? as usize,
            };
            let status_filter = given(query, "status");
            let signal_filter = given(query, "signal");
            let fetch_funding = matches!(given(query, "fetchFunding"), "1" | "true");
            if fetch_funding {
                // 要去链上查资金的: 每次都真算, 查到的新资金记录让记着的结果作废
                let Some(_slot) = site.analytics.enter() else {
                    return Err(Fail::bad("分析请求较多, 请稍后再试"));
                };
                let found = super::suspicious::suspicious(app, market, end, days, status_filter, signal_filter, true);
                app.note_edit();
                found?
            } else {
                let key = format!("suspicious|{}|{end}|{days}|{status_filter}|{signal_filter}", market.series());
                memoized(site, key, || super::suspicious::suspicious(app, market, end, days, status_filter, signal_filter, false))?
            }
        }
        "predators" => {
            let market = market()?;
            let address_raw = given(query, "address");
            let address_opt = (!address_raw.is_empty()).then_some(address_raw);
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let days = match given(query, "days") {
                "" => 14,
                text => py::parse_int(text).filter(|n| (1..=30).contains(n)).ok_or_else(|| Fail::bad("days 应当在 1 到 30 之间"))? as usize,
            };
            let trigger_fetch = matches!(given(query, "fetch"), "1" | "true");
            let limit = match given(query, "limit") {
                "" => 80,
                text => py::parse_int(text).filter(|n| (1..=200).contains(n)).unwrap_or(80) as usize,
            };
            if trigger_fetch {
                let Some(_slot) = site.analytics.enter() else {
                    return Err(Fail::bad("分析请求较多, 请稍后再试"));
                };
                let found = super::research::predators(app, market, address_opt, end, days, true, limit);
                app.note_edit();
                found?
            } else {
                let key = format!("predators|{}|{}|{end}|{days}|{limit}", market.series(), address_raw.to_ascii_lowercase());
                memoized(site, key, || super::research::predators(app, market, address_opt, end, days, false, limit))?
            }
        }
        "smartmoney" => {
            let kind = super::research::SmartMoneyKind::parse(given(query, "type"))?;
            let scope = match given(query, "scope") {
                "" => "all".to_string(),
                s => s.to_string(),
            };
            let end = match given(query, "end") {
                "" => app.engine.today(),
                text => parse_iso_day(text)?,
            };
            if too_late(site, end) {
                return Err(Fail::bad("这一天还没到"));
            }
            let days = match given(query, "days") {
                "" => 14,
                text => py::parse_int(text).filter(|n| (1..=30).contains(n)).ok_or_else(|| Fail::bad("days 应当在 1 到 30 之间"))? as usize,
            };
            let parse_f = |k: &str, default: f64, lo: f64, hi: f64| -> Out<f64> {
                match given(query, k) {
                    "" => Ok(default),
                    t => t
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= lo && *v <= hi)
                        .ok_or_else(|| Fail::bad(format!("{k} 应当在 {lo} ~ {hi} 之间"))),
                }
            };
            let parse_i = |k: &str, default: i64, lo: i64, hi: i64| -> Out<i64> {
                match given(query, k) {
                    "" => Ok(default),
                    t => py::parse_int(t)
                        .filter(|v| (*v >= lo) && (*v <= hi))
                        .ok_or_else(|| Fail::bad(format!("{k} 应当在 {lo} ~ {hi} 之间"))),
                }
            };
            let default_min_rounds = if kind == super::research::SmartMoneyKind::NewBurst { 5 } else { 20 };
            let default_min_pnl = if kind == super::research::SmartMoneyKind::NewBurst { 500.0 } else { 0.0 };
            let req = super::research::SmartMoneyRequest {
                scope,
                end,
                days,
                kind,
                min_days: parse_i("minDays", 7, 1, 30)? as usize,
                min_win_day_pct: parse_f("minWinDayPct", 70.0, 0.0, 100.0)?,
                require_ex_top3: !matches!(given(query, "requireExTop3"), "0" | "false"),
                min_taker_pct: parse_f("minTakerPct", 80.0, 0.0, 100.0)?,
                min_dir_rounds: parse_i("minDirRounds", 50, 1, 10_000)?,
                max_price_cents: parse_f("maxPrice", 40.0, 1.0, 99.0)?,
                min_rounds: parse_i("minRounds", default_min_rounds, 1, 10_000)?,
                max_age_hours: parse_f("maxAgeHours", 72.0, 1.0, 8_760.0)?,
                min_pnl_usd: parse_f("minPnl", default_min_pnl, -1_000_000.0, 100_000_000.0)?,
                min_roi_pct: parse_f("minRoiPct", 25.0, 0.0, 10_000.0)?,
                clear_edge: matches!(given(query, "clearEdge"), "1" | "true"),
                limit: parse_i("limit", 100, 1, 200)? as usize,
            };
            let key = format!("smartmoney|{req:?}");
            memoized(site, key, || super::research::smart_money(app, &req))?
        }
        "postalert" => {
            let days = match given(query, "days") {
                "" => 14,
                text => py::parse_int(text).filter(|n| (1..=60).contains(n)).ok_or_else(|| Fail::bad("days 应当在 1 到 60 之间"))? as usize,
            };
            let level = match given(query, "level") {
                "" => None,
                text => Some(py::parse_int(text).filter(|n| (1..=3).contains(n)).ok_or_else(|| Fail::bad("level 应当是 1、2 或 3"))?),
            };
            let rule = match given(query, "rule") {
                "" => None,
                text => Some(text),
            };
            let limit = match given(query, "limit") {
                "" => 150,
                text => py::parse_int(text).filter(|n| (1..=300).contains(n)).unwrap_or(150) as usize,
            };
            let key = format!("postalert|{days}|{level:?}|{}|{limit}", rule.unwrap_or(""));
            memoized(site, key, || super::research::post_alert_tracking(app, days, level, rule, limit))?
        }
        "recorder" => market()?.lab.status(),
        "snapshot" => {
            let market = market()?;
            let end = match given(query, "end") {
                "" => market.engine.today(),
                text => parse_iso_day(text)?,
            };
            let count = match given(query, "days") {
                "" => 1,
                text => py::parse_int(text).ok_or_else(|| Fail::bad("days 应当是天数"))?,
            };
            if !(1..=14).contains(&count) {
                return Err(Fail::bad("快照最多包含 14 天"));
            }
            // 默认带着观察列表、备注名和备注; 要把文件发给别人的, 页面上可以勾掉(watchlist=0)
            let with_watchlist = match given(query, "watchlist") {
                "" | "1" => true,
                "0" => false,
                _ => return Err(Fail::bad("watchlist 只能是 0 或 1")),
            };
            let days: Vec<Date> = (0..count).filter_map(|back| shift_date(end, -back)).collect();
            // 生成一份要把这几天的榜单逐天展开, 很占内存: 同时只做一份, 后来的排队等; 排不上的请它过会儿再来
            let Some(_turn) = site.snapshots.enter() else {
                return Err(Fail::bad("另一份离线快照还在生成, 请等它做完再导出"));
            };
            let page = app.snapshot(market, &days, 20, with_watchlist)?;
            // 只管一个市场时文件名和以前一样; 管着几个时都写上是哪个市场(BTC-5m、ETH-5m……), 同一天的几份不重名
            let file = if app.markets.len() == 1 {
                format!("predict-board-{end}.html")
            } else {
                format!("predict-board-{}-{end}.html", super::app::market_tag(market.series(), market.engine.interval))
            };
            let disposition = format!("attachment; filename=\"{file}\"");
            return Ok(Reply { extra: vec![("Content-Disposition", disposition)], ..Reply::new(200, page.into_bytes(), HTML_TYPE) });
        }
        // 订单簿录制与策略分析: 页面的请求先变成检查过的选项, 再交给 `predict book` 的命令
        name => match book_request(name, query, app.engine.today(), |hours| Ok(market()?.engine.recent_window(hours)))? {
            Some(request) => market()?.lab.call(request.command, &request.options, BOOK_TIMEOUT, request.heavy)?,
            None => return Err(Fail::not_found("没有这个接口")),
        },
    };
    Ok(json_reply(&data))
}

/// 钱包研究的重计算接口: 记着的结果能用就直接给(不占"分析中"的名额); 不能用就占一个名额算一次记下来(见 memo.rs)。
fn memoized(site: &Site, key: String, compute: impl FnOnce() -> Out<Value>) -> Out<Value> {
    let app = &site.app;
    let now = app.engine.now();
    let version = app.memo_version();
    if let Some(hit) = app.memo.peek(&key, version, now) {
        return Ok(hit);
    }
    let Some(_slot) = site.analytics.enter() else {
        return Err(Fail::bad("分析请求较多, 请稍后再试"));
    };
    app.memo.get_or_compute(&key, version, now, compute)
}

fn api_post(site: &Site, exchange: &mut Exchange, name: &str, query: &Params) -> Out<Reply> {
    let app = &site.app;
    if !matches!(
        name,
        "names" | "watchlist" | "remarks" | "sync" | "flags" | "telegram" | "anomalysettings" | "anomalywatch" | "researchconfig" | "researchreview" | "clusters"
    )
        && !(name == "logout" && site.gate.locked())
    {
        return Err(Fail::not_found("没有这个接口"));
    }
    let body = exchange.read_json(&site.gate)?;
    if name == "logout" {
        // 退出登录: 这个登录凭证从此作废(别处留着的同一个凭证也不能再用), 并让这个浏览器把 Cookie 删掉
        let revoked = site.gate.revoke(exchange.request, app.engine.now() as i64);
        let cookie = expired_cookie(site.gate.over_https(exchange.request));
        if let Err(err) = app.engine.cache.save_signed_out(&revoked) {
            // 存不下来: 这一次运行期间照样不认它, 这个浏览器也照样退出; 但看板重启以后就不记得了 —— 要让页面知道,
            // 不能说成功(细节只记在运行窗口里)
            (app.log)(&format!("[注意] 退出登录的记录没能存下来(看板重启以后, 这个登录凭证在到期之前还能用): {err}"));
            let body = json!({
                "error": "这个浏览器已经退出, 但作废记录没能写进看板的磁盘: 看板重启以后, 别处留着的同一个登录凭证在到期之前可能还能用。请检查看板的磁盘, 或者改一次访问密码。",
                "signedOut": true,
            });
            return Ok(Reply { extra: vec![("Set-Cookie", cookie)], ..Reply::new(500, dumps(&body, Json::COMPACT).into_bytes(), JSON_TYPE) });
        }
        return Ok(Reply { extra: vec![("Set-Cookie", cookie)], ..json_reply(&json!({"ok": true})) });
    }
    let field = |key: &str| body.as_object().and_then(|fields| fields.get(key)).unwrap_or(&Value::Null);
    let data = match name {
        "names" => {
            let addresses = if body.is_object() { clean_addresses(field("addresses"), MAX_ADDRESSES)? } else { Vec::new() };
            json!({"names": app.names(&addresses)?})
        }
        "watchlist" => {
            let base = match field("base") {
                Value::Null => None,
                Value::String(base) => Some(base.as_str()),
                _ => return Err(Fail::bad("base 应当是观察列表的版本号(字符串)")),
            };
            match app.watchlist.save(field("items"), base)? {
                Saved::Done(items, revision) => json!({"items": items, "revision": revision}),
                // 页面是在旧的版本上改的: 不存, 把现在的那份交回去(409), 页面在它上面重新改了再存
                Saved::Stale(items, revision) => {
                    let body = json!({"error": "观察列表刚被别的页面改过", "items": items, "revision": revision});
                    return Ok(Reply { ..Reply::new(409, dumps(&body, Json::COMPACT).into_bytes(), JSON_TYPE) });
                }
            }
        }
        // 改几个地址的备注名: {"set": {地址: 名字}}, 空的名字表示不要了; 交回改完的整份
        "remarks" => {
            let Some(changes) = body.as_object().and_then(|fields| fields.get("set")) else {
                return Err(Fail::bad("请求体应当是 {\"set\": {地址: 名字}} 的样子"));
            };
            json!({"names": app.remarks.change(changes)?})
        }
        // 拉哪个市场的: 地址里的 series(不给就是第一个市场)
        "sync" => json!({"job": app.market(given(query, "series"))?.sync(parse_iso_day_value(field("date"))?)?}),
        // Telegram: {"action": "test"} 发测试消息, {"action": "digest"} 现在就发一条昨天的小结;
        // {"enabled": bool, "scope": "crypto"|"all"} 平局提醒的开关、监控范围;
        // {"digest": {"enabled": bool, "time": "08:00", "groupWatch": bool}} 每天早上那条小结的设置(只写要改的)
        "telegram" => {
            let Some(fields) = body.as_object() else {
                return Err(Fail::bad("请求体应当是一个对象"));
            };
            if field("action").as_str() == Some("test") {
                app.telegram.send_test(app.engine.now())?
            } else if field("action").as_str() == Some("digest") {
                app.digest.send_now()?
            } else if !field("digest").is_null() {
                app.telegram.update_digest(super::telegram::DigestPatch::parse(field("digest")).map_err(Fail::bad)?)?
            } else {
                let enabled = match fields.get("enabled") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(on)) => Some(*on),
                    _ => return Err(Fail::bad("enabled 应当是 true 或 false")),
                };
                let scope = match fields.get("scope") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) => Some(super::telegram::TieScope::parse(text).map_err(Fail::bad)?),
                    _ => return Err(Fail::bad("scope 应当是 crypto 或 all")),
                };
                if enabled.is_none() && scope.is_none() {
                    return Err(Fail::bad("请指定 action(test 或 digest)、enabled、scope 或 digest"));
                }
                app.telegram.update(enabled, scope)?
            }
        }
        // 异常盈利报警配置修改并持久化(anomaly.json)
        "anomalysettings" => app.anomaly.update_settings(&body)?,
        // 钱包研究配置修改并持久化(research.json, 如"我的地址")
        "researchconfig" => app.research.update_config(&body)?,
        // 疑似操控线索复核状态更新并持久化(research.json: 待复核 / 观察中 / 已排除 + 原因 + 快照)
        "researchreview" => app.research.update_review(&body, app.engine.now() as i64)?,
        // 阶段 4: 批量钱包集群发现(最多 50 钱包 N×N + 链上资金共源/归集/同步充提关联)
        "clusters" => {
            if let Some(end_str) = field("end").as_str().filter(|s| !s.trim().is_empty()) {
                let parsed_end = parse_iso_day(end_str)?;
                if too_late(site, parsed_end) {
                    return Err(Fail::bad("这一天还没到"));
                }
            }
            if field("fetchFunding").as_bool().unwrap_or(false) {
                let Some(_slot) = site.analytics.enter() else {
                    return Err(Fail::bad("分析请求较多, 请稍后再试"));
                };
                let found = super::research::clusters(app, &body);
                app.note_edit();
                found?
            } else {
                let key = format!("clusters|{}", dumps(&body, Json::COMPACT));
                memoized(site, key, || super::research::clusters(app, &body))?
            }
        }
        // 异常重点追踪状态修改(pin / ignore / auto / remove) 或 发送异常测试推送(action: "test")
        "anomalywatch" => {
            let action = field("action").as_str().unwrap_or("");
            if action == "test" {
                app.anomaly.send_test_alert(app.engine.now() as i64)?
            } else {
                let address = field("address").as_str().unwrap_or("");
                if !is_address(address) {
                    return Err(Fail::bad(WRONG_ADDRESS));
                }
                let note = field("note").as_str();
                app.anomaly.update_watch(address, action, note, app.engine.now() as i64)?
            }
        }
        // addresses: 问这些地址是不是 API 用户; results + source: 存下页面自己查到的或用户导入的结果
        _ => {
            let Some(fields) = body.as_object() else {
                return Err(Fail::bad("请求体应当是一个对象"));
            };
            let mut reply = Map::new();
            if let Some(results) = fields.get("results") {
                let source = match field("source").as_str() {
                    Some(source @ ("browser" | "import")) => source,
                    _ => return Err(Fail::bad("source 应当是 browser 或 import")),
                };
                reply.insert("saved".into(), json!(app.flags.store(results, source)?));
            }
            if let Some(addresses) = fields.get("addresses") {
                let found = app.flags.lookup(&clean_addresses(addresses, MAX_FLAGS)?)?;
                if let Value::Object(found) = found {
                    reply.extend(found);
                }
            }
            Value::Object(reply)
        }
    };
    if matches!(name, "watchlist" | "remarks" | "anomalysettings" | "anomalywatch" | "researchconfig" | "researchreview") {
        app.note_edit();
    }
    Ok(json_reply(&data))
}
