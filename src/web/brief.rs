//! 一天的汇总先只给一小份: 盈利榜的前几名、全体地址的合计, 加上要看的那个地址自己的一行。
//!
//! 一天的榜单有一万多个地址、压缩后一兆多, 手机网慢时要等好几秒, 而打开排行榜先看到的只是盈利榜的头一页。
//! 页面先用这一小份画出来; 整份电脑上在后台接着要, 手机上用到才要(web/js/data.js 的 `spanBrief`、`wholeOf`)。

use serde::de::{Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};

use crate::rounds::s;

use super::{gunzip, gzip};

/// 从一行里要读的几格(下标是 SUM_FIELDS 里的)
const WANTED: [usize; 8] = [s::PNL, s::MAKER_VOLUME, s::FEES, s::REBATES, s::BUY_A, s::SELL_A, s::BUY_B, s::SELL_B];

/// 榜单的一行: 地址和 WANTED 那几格, 别的格子跳过不读。
struct Line {
    address: String,
    cells: [i64; WANTED.len()],
}

impl<'de> Deserialize<'de> for Line {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Cells;
        impl<'de> Visitor<'de> for Cells {
            type Value = Line;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("排行榜的一行")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut row: A) -> Result<Line, A::Error> {
                let mut line = Line { address: row.next_element()?.unwrap_or_default(), cells: [0; WANTED.len()] };
                for column in 0.. {
                    let more = match WANTED.iter().position(|wanted| *wanted == column) {
                        Some(slot) => row.next_element()?.map(|value| line.cells[slot] = value).is_some(),
                        None => row.next_element::<IgnoredAny>()?.is_some(),
                    };
                    if !more {
                        break;
                    }
                }
                Ok(line)
            }
        }
        deserializer.deserialize_seq(Cells)
    }
}

/// 从整份(`/api/day`、`/api/recent` 压缩好的 JSON)里截出一小份: 别的都照旧, `rows` 只留前 `top` 名, 多一个 `brief`:
/// `{"top", "accounts", "winners", "losers", "gain", "net", "volume", "maker", "fees", "rebates", "asked"}`
/// —— 全体地址的合计(金额都是百万分之一 USDT, 和页面上 calc.summary 从整份加出来的一样)。
/// 给了 `asked`(地址)时, `asked` 是它在整张榜上的 `{"address", "rank", "lossRank", "row"}`, 这一天没有它就只有 `address`。
pub fn trim(packed: &[u8], top: usize, asked: Option<&str>) -> Result<Vec<u8>, String> {
    const ROWS: &str = ",\"rows\":";
    let text = String::from_utf8(gunzip(packed)?).map_err(|_| "汇总不是 UTF-8".to_string())?;
    // 整份是"概况, 最后一个键是 rows"这样写出来的(见 Engine::render_day), 概况里没有别的叫 rows 的
    let at = text.find(ROWS).ok_or("汇总里没有榜单")?;
    let body = text[at + ROWS.len()..].strip_suffix('}').ok_or("汇总没有写完")?;
    let rows: Vec<&RawValue> = serde_json::from_str(body).map_err(|err| format!("榜单读不懂: {err}"))?;

    let asked = asked.map(str::to_lowercase);
    let (mut winners, mut losers) = (0usize, 0usize);
    let [mut gain, mut net, mut volume, mut maker, mut fees, mut rebates] = [0i64; 6];
    let mut pnls = Vec::with_capacity(rows.len());
    let mut found = None;
    for (position, row) in rows.iter().enumerate() {
        let line: Line = serde_json::from_str(row.get()).map_err(|err| format!("榜单的第 {} 行读不懂: {err}", position + 1))?;
        let [pnl, as_maker, fee, rebate, buy_a, sell_a, buy_b, sell_b] = line.cells;
        winners += usize::from(pnl > 0);
        losers += usize::from(pnl < 0);
        gain += pnl.max(0);
        net += pnl;
        volume += buy_a + sell_a + buy_b + sell_b;
        maker += as_maker;
        fees += fee;
        rebates += rebate;
        if asked.as_ref().is_some_and(|address| line.address.eq_ignore_ascii_case(address)) {
            found = Some(position);
        }
        pnls.push(pnl);
    }
    let asked = asked.map(|address| match found {
        None => json!({"address": address}),
        Some(position) => {
            // 盈亏一样多的排在一起(榜单按净盈亏从高到低排): 亏损榜上它们保持原来的先后, 和页面上 Range.standing 数的一样
            let first = pnls.partition_point(|pnl| *pnl > pnls[position]);
            let last = pnls.partition_point(|pnl| *pnl >= pnls[position]) - 1;
            json!({"address": address, "rank": position + 1, "lossRank": pnls.len() - last + (position - first), "row": rows[position]})
        }
    });
    let brief = json!({
        "top": top, "accounts": rows.len(), "winners": winners, "losers": losers, "gain": gain, "net": net,
        "volume": volume, "maker": maker, "fees": fees, "rebates": rebates, "asked": asked.unwrap_or(Value::Null),
    });

    let mut small = String::with_capacity(at + 400 * top.min(rows.len()) + 1024);
    small.push_str(&text[..at]);
    small.push_str(",\"brief\":");
    small.push_str(&brief.to_string());
    small.push_str(ROWS);
    small.push('[');
    for (position, row) in rows.iter().take(top).enumerate() {
        if position > 0 {
            small.push(',');
        }
        small.push_str(row.get());
    }
    small.push_str("]}");
    Ok(gzip(small.as_bytes(), 5))
}
