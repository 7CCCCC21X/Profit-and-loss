//! 快照: 把页面和数据打成一个可以离线打开的 HTML 文件。

use std::cmp::Reverse;
use std::collections::HashSet;

use base64::Engine as _;
use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::{json, Map, Value};

use crate::py::{dumps, Json};
use crate::rounds::s;

use super::app::{idle_sync, App, Market};
use super::{gzip, Fail, Out};

pub const SNAPSHOT_CSP: &str =
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'";

const LINK_OPEN: &str = "<link rel=\"stylesheet\" href=\"";
const LINK_CLOSE: &str = "\">";
const SCRIPT_OPEN: &str = "<script src=\"";
const SCRIPT_CLOSE: &str = "\"></script>";
/// 快照的数据放在页面里的这一对标签中间
const DATA_OPEN: &str = "<script type=\"application/json\" id=\"snapshot-data\">";
const DATA_CLOSE: &str = "</script>\n";

/// JSON -> gzip -> base64, 页面里用自带的解压代码读。
pub fn pack(data: &Value) -> String {
    pack_text(&dumps(data, Json::COMPACT))
}

/// 已经写成一行的 JSON -> gzip -> base64。
fn pack_text(json: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(gzip(json.as_bytes(), 9))
}

/// 从 `from` 起, 下一处 `open + 名字 + close`(名字里没有引号, 至少一个字符): (开始位置, 名字, 结束位置)。
fn next_reference<'a>(text: &'a str, from: usize, open: &str, close: &str) -> Option<(usize, &'a str, usize)> {
    let mut search = from;
    while let Some(found) = text[search..].find(open) {
        let begin = search + found;
        let name_at = begin + open.len();
        let rest = &text[name_at..];
        if let Some(length) = rest.find('"').filter(|length| *length > 0 && rest[*length..].starts_with(close)) {
            return Some((begin, &rest[..length], name_at + length + close.len()));
        }
        search = begin + 1; // 这一处不是, 接着往后找
    }
    None
}

/// 把 `text` 里每一处 `open + 名字 + close` 换成 `replace(名字)` 的结果。
fn substitute(text: &str, open: &str, close: &str, mut replace: impl FnMut(&str) -> Out<String>) -> Out<String> {
    let mut out = String::with_capacity(text.len());
    let mut position = 0;
    while let Some((begin, name, end)) = next_reference(text, position, open, close) {
        out.push_str(&text[position..begin]);
        out.push_str(&replace(name)?);
        position = end;
    }
    out.push_str(&text[position..]);
    Ok(out)
}

/// 排好序的一列, 两头各取 `count` 个的下标(中间重叠的不重复取)。
fn ends(length: usize, count: usize) -> impl Iterator<Item = usize> {
    let head = 0..count.min(length);
    let tail = length.saturating_sub(count).max(count)..length;
    head.chain(tail)
}

fn rows_of(payload: &Value) -> &[Value] {
    payload["rows"].as_array().map(Vec::as_slice).unwrap_or_default()
}

/// 快照只带一个市场(`market`)的数据。`detail_top`: 每天盈亏最多的前后各多少个地址带逐轮明细;
/// `with_watchlist`: 带不带观察列表、备注名和备注。
pub fn build_snapshot(app: &App, market: &Market, days: &[Date], detail_top: usize, with_watchlist: bool) -> Out<String> {
    let engine = &market.engine;
    let mut days: Vec<Date> = days.to_vec();
    days.sort();
    days.dedup();
    if days.is_empty() {
        return Err(Fail::bad("至少要选一天"));
    }
    let watch_items = if with_watchlist { app.watchlist.get() } else { Vec::new() };
    let remarks = if with_watchlist { app.remarks.get() } else { Default::default() };

    // 带逐轮明细的地址: 观察列表 + 每一天盈亏最多的几个 + 这几天合计盈亏最多的几个
    let mut chosen: IndexMap<String, String> = IndexMap::new();
    for item in &watch_items {
        if let Some(address) = item["address"].as_str() {
            chosen.insert(address.to_lowercase(), address.to_string());
        }
    }
    let pnl_at = 1 + s::PNL;
    let mut merged: IndexMap<String, (String, i64)> = IndexMap::new();
    let mut present: HashSet<String> = HashSet::new();
    let mut packed_days = Map::new();
    for day in &days {
        // 一天的榜单展开以后有几十 MB: 这一天要用的(挑地址、压缩)当场做完就放掉,
        // 不把每一天的都留到最后 —— 不然导出的天数一多, 内存就跟着天数往上涨
        let payload = engine.day_data(*day)?;
        let rows = rows_of(&payload);
        for index in ends(rows.len(), detail_top) {
            if let Some(address) = rows[index][0].as_str() {
                chosen.entry(address.to_lowercase()).or_insert_with(|| address.to_string());
            }
        }
        for row in rows {
            let Some(address) = row[0].as_str() else {
                continue;
            };
            let key = address.to_lowercase();
            merged.entry(key.clone()).or_insert_with(|| (address.to_string(), 0)).1 += row[pnl_at].as_i64().unwrap_or(0);
            present.insert(key);
        }
        packed_days.insert(day.to_string(), Value::from(pack(&payload)));
    }
    let mut ranked: Vec<&(String, i64)> = merged.values().collect();
    ranked.sort_by_key(|item| Reverse(item.1)); // 盈亏一样的保持原来的先后
    for index in ends(ranked.len(), detail_top) {
        let address = &ranked[index].0;
        chosen.entry(address.to_lowercase()).or_insert_with(|| address.clone());
    }

    let addresses: Vec<String> = chosen.values().cloned().collect();
    // 明细是 {"日期": {地址: 各轮的数字}}。同样一天一天来: 每天的先写成一行 JSON(比展开着小得多), 最后拼起来
    let mut details = String::from("{");
    for day in &days {
        let mut found: IndexMap<String, Vec<Vec<i64>>> = IndexMap::new();
        for chunk in addresses.chunks(40) {
            found.extend(engine.address_days(*day, chunk)?);
        }
        let kept: Map<String, Value> = found.into_iter().filter(|(_, rows)| !rows.is_empty()).map(|(key, rows)| (key, json!(rows))).collect();
        if details.len() > 1 {
            details.push(',');
        }
        details.push_str(&dumps(&Value::from(day.to_string()), Json::COMPACT));
        details.push(':');
        details.push_str(&dumps(&Value::Object(kept), Json::COMPACT));
    }
    details.push('}');

    let names: Map<String, Value> =
        engine.cache.all_names()?.into_iter().filter(|(key, _)| present.contains(key)).map(|(key, name)| (key, Value::from(name))).collect();
    let flags: Map<String, Value> = engine
        .cache
        .get_flags::<&str>(None)?
        .into_iter()
        .filter(|(key, _)| present.contains(key))
        .map(|(key, entry)| (key, Value::from(entry.0)))
        .collect();
    let mut meta = app.meta_for(market);
    meta["markets"] = json!([market.json()]); // 快照里只有这一个市场, 页面上不给换
    meta["snapshot"] = json!(true);
    meta["online"] = json!(false);
    meta["apiCheck"] = json!(false);
    meta["generatedAt"] = json!(engine.now());
    let mut infos = Vec::with_capacity(days.len());
    for day in &days {
        infos.push(engine.day_info(*day)?.json());
    }
    let mut detail_addresses: Vec<&String> = chosen.keys().collect();
    detail_addresses.sort();
    let details = pack_text(&details);
    let data = json!({
        "meta": meta,
        "status": {"now": engine.now(), "today": engine.today().to_string(), "days": infos, "sync": idle_sync()},
        "days": packed_days,
        "details": details,
        "detailAddresses": detail_addresses,
        "names": names,
        "flags": flags,
        "watchlist": watch_items,
        "remarks": remarks,
    });
    // 这一份数据有好几 MB(天数多了几十 MB): 下面每一步用完上一步的就放掉, 不同时留着好几份
    let blob = dumps(&data, Json::COMPACT);
    drop(data);
    // 数据放在 <script> 里: 里面不能出现 "<"(否则 "</script>" 会把它截断)
    let blob = if blob.contains('<') { blob.replace('<', "\\u003c") } else { blob };

    let page = app.assets.read("index.html")?;
    let page = substitute(&page, LINK_OPEN, LINK_CLOSE, |name| {
        Ok(format!("<style>\n{}\n</style>", app.assets.read(name)?.replace("</style", "<\\/style")))
    })?;
    let Some((first_script, _, _)) = next_reference(&page, 0, SCRIPT_OPEN, SCRIPT_CLOSE) else {
        return Err(Fail::not_found("index.html 里没有找到脚本"));
    };
    let (head, tail) = page.split_at(first_script);
    let tail = substitute(tail, SCRIPT_OPEN, SCRIPT_CLOSE, |name| {
        Ok(format!("<script>\n{}\n</script>", app.assets.read(name)?.replace("</script", "<\\/script")))
    })?;
    let mut page = String::with_capacity(head.len() + DATA_OPEN.len() + blob.len() + DATA_CLOSE.len() + tail.len());
    page.push_str(head);
    page.push_str(DATA_OPEN);
    page.push_str(&blob);
    drop(blob);
    page.push_str(DATA_CLOSE);
    page.push_str(&tail);
    let policy = format!("<head>\n<meta http-equiv=\"Content-Security-Policy\" content=\"{SNAPSHOT_CSP}\">");
    Ok(page.replacen("<head>", &policy, 1))
}
