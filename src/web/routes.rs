//! 路由: 一个请求交给谁处理, 以及各个 `/api/*` 接口。

use jiff::civil::Date;
use serde_json::{json, Map, Value};

use crate::clock::shift_date;
use crate::py::{self, dumps, Json};

use super::assets::{content_type, HTML_TYPE, JSON_TYPE};
use super::http::{split_target, Body, Exchange, Reply, Site, LOGIN_CHALLENGE};
use super::lab::{book_request, BOOK_TIMEOUT};
use super::{clean_addresses, guarded, is_address, parse_iso_day, parse_iso_day_value, record_fields, Fail, Out, Params, MAX_ADDRESSES, MAX_FLAGS};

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
        Err(Fail::Unauthorized(message)) => {
            let body = dumps(&json!({"error": message}), Json::SPACED).into_bytes();
            Reply { extra: vec![("WWW-Authenticate", LOGIN_CHALLENGE.to_string())], ..Reply::new(401, body, JSON_TYPE) }
        }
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
    site.gate.check_login(request)?;
    let (path, query) = split_target(&request.target);
    let posting = request.method == "POST";
    if let Some(name) = path.strip_prefix("/api/") {
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Err(Fail::not_found("没有这个接口"));
        }
        return if posting { api_post(site, exchange, name) } else { api_get(site, name, &query) };
    }
    if posting {
        return Err(Fail::not_found("没有这个接口"));
    }
    serve_static(site, &path)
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

fn serve_static(site: &Site, path: &str) -> Out<Reply> {
    let path = if path == "/" { "/index.html" } else { path };
    if !is_static_path(path) || path.contains("..") {
        return Err(Fail::not_found("没有这个页面"));
    }
    let name = path.trim_start_matches('/');
    let text = site.app.assets.read(name)?;
    let kind = content_type(name).ok_or_else(|| Fail::not_found("没有这个页面"))?;
    Ok(Reply::new(200, text.into_owned().into_bytes(), kind))
}

fn given<'a>(query: &'a Params, key: &str) -> &'a str {
    query.get(key).map(String::as_str).unwrap_or_default()
}

/// 页面可以要的最晚的一天: 明天(时区不同, 页面那边可能已经是明天了)。
fn too_late(site: &Site, day: Date) -> bool {
    shift_date(site.app.engine.today(), 1).is_none_or(|limit| day > limit)
}

const WRONG_START: &str = "start 应当是这一轮开始的 Unix 秒";
const WRONG_ADDRESS: &str = "地址应当是 0x 开头、后面 40 位十六进制字符";

fn api_get(site: &Site, name: &str, query: &Params) -> Out<Reply> {
    let app = &site.app;
    let engine = &app.engine;
    let data = match name {
        "meta" => app.meta(),
        "status" => return Ok(json_reply(&*app.status()?)),
        "day" => {
            let day = parse_iso_day(given(query, "date"))?;
            if too_late(site, day) {
                return Err(Fail::bad("这一天还没到"));
            }
            let (_, payload) = engine.day_payload(day)?;
            return Ok(Reply { status: 200, body: Body::Shared(payload), content_type: JSON_TYPE, gzipped: true, extra: Vec::new() });
        }
        "address" => {
            let day = parse_iso_day(given(query, "date"))?;
            let listed = Value::Array(given(query, "address").split(',').map(Value::from).collect());
            let addresses = clean_addresses(&listed, MAX_ADDRESSES)?;
            if addresses.is_empty() {
                return Err(Fail::bad("缺少地址"));
            }
            json!({"date": day.to_string(), "fields": record_fields(), "addresses": engine.address_days(day, &addresses)?})
        }
        "round" => {
            let start = py::parse_int(given(query, "start")).filter(|start| (0..1i64 << 40).contains(start)).ok_or_else(|| Fail::bad(WRONG_START))?;
            engine.round_detail(start)?
        }
        "names" => json!({"names": engine.cache.all_names()?}),
        "watchlist" => json!({"items": app.watchlist.get()}),
        "live" => app.live_view()?,
        "book" => app.book_view(if given(query, "round") == "next" { 1 } else { 0 }),
        "versus" => {
            let day = parse_iso_day(given(query, "date"))?;
            let address = given(query, "address");
            let peer = query.get("peer").map(String::as_str);
            if !is_address(address) || peer.is_some_and(|peer| !is_address(peer)) {
                return Err(Fail::bad(WRONG_ADDRESS));
            }
            if too_late(site, day) {
                return Err(Fail::bad("这一天还没到"));
            }
            app.versus.day(day, address, peer, given(query, "brief") == "1")?
        }
        "flags" => app.flags.summary()?,
        "recorder" => app.lab.status(),
        "snapshot" => {
            let end = match given(query, "end") {
                "" => engine.today(),
                text => parse_iso_day(text)?,
            };
            let count = match given(query, "days") {
                "" => 1,
                text => py::parse_int(text).ok_or_else(|| Fail::bad("days 应当是天数"))?,
            };
            if !(1..=14).contains(&count) {
                return Err(Fail::bad("快照最多包含 14 天"));
            }
            let days: Vec<Date> = (0..count).filter_map(|back| shift_date(end, -back)).collect();
            let page = app.snapshot(&days, 20, true)?;
            let disposition = format!("attachment; filename=\"predict-board-{end}.html\"");
            return Ok(Reply { extra: vec![("Content-Disposition", disposition)], ..Reply::new(200, page.into_bytes(), HTML_TYPE) });
        }
        // 订单簿录制与策略分析: 页面的请求先变成检查过的选项, 再交给 `predict book` 的命令
        name => match book_request(name, query, engine.today())? {
            Some(request) => app.lab.call(request.command, &request.options, BOOK_TIMEOUT, request.heavy)?,
            None => return Err(Fail::not_found("没有这个接口")),
        },
    };
    Ok(json_reply(&data))
}

fn api_post(site: &Site, exchange: &mut Exchange, name: &str) -> Out<Reply> {
    let app = &site.app;
    if !matches!(name, "names" | "watchlist" | "sync" | "flags") {
        return Err(Fail::not_found("没有这个接口"));
    }
    let body = exchange.read_json(&site.gate)?;
    let field = |key: &str| body.as_object().and_then(|fields| fields.get(key)).unwrap_or(&Value::Null);
    let data = match name {
        "names" => {
            let addresses = if body.is_object() { clean_addresses(field("addresses"), MAX_ADDRESSES)? } else { Vec::new() };
            json!({"names": app.names(&addresses)?})
        }
        "watchlist" => json!({"items": app.watchlist.replace(field("items"))?}),
        "sync" => json!({"job": app.sync(parse_iso_day_value(field("date"))?)?}),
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
    Ok(json_reply(&data))
}
