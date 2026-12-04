//! 零碎的公用部分: 时区与时间显示、.env、表格。

use std::fmt::Write as _;

use jiff::tz::{Offset, TimeZone};
use jiff::Timestamp;

pub const DEFAULT_TZ: &str = "Asia/Shanghai";

/// 支持 IANA 名称(Asia/Shanghai)以及 UTC、UTC+8、+08:00 这类固定偏移。
pub fn parse_tz(name: &str) -> Result<TimeZone, String> {
    let text = name.trim();
    if text.is_empty() {
        return Err("时区不能为空".into());
    }
    let upper = text.to_ascii_uppercase();
    if matches!(upper.as_str(), "UTC" | "GMT" | "Z") {
        return Ok(TimeZone::UTC);
    }
    let rest = upper.strip_prefix("UTC").or_else(|| upper.strip_prefix("GMT")).unwrap_or(&upper).trim_start();
    if let Some(sign) = rest.chars().next().filter(|first| matches!(first, '+' | '-')) {
        let digits = &rest[1..];
        let (hours, minutes) = match digits.split_once(':') {
            Some((hours, minutes)) => (hours, minutes),
            None if digits.len() > 2 => digits.split_at(digits.len() - 2),
            None => (digits, "0"),
        };
        let parsed = (hours.parse::<i32>(), minutes.parse::<i32>());
        if let (Ok(hours), Ok(minutes)) = parsed {
            let numeric = hours.to_string().len() <= 2 && (0..60).contains(&minutes);
            let seconds = hours * 3600 + minutes * 60;
            if numeric && (0..=14 * 3600).contains(&seconds) {
                let offset = Offset::from_seconds(if sign == '-' { -seconds } else { seconds })
                    .map_err(|_| format!("时区偏移超出范围: {name}"))?;
                return Ok(TimeZone::fixed(offset));
            }
            return Err(format!("时区偏移超出范围: {name}"));
        }
    }
    TimeZone::get(text).map_err(|_| format!("无法识别时区 {name:?}: 可以用 Asia/Shanghai 这样的名称, 或 UTC+8 这种写法"))
}

/// Unix 秒 -> 给定时区里的 `YYYY-MM-DD`。
pub fn day_of(seconds: i64, tz: &TimeZone) -> String {
    format_time(seconds * 1000, tz, "%Y-%m-%d")
}

/// 毫秒时间戳按 strftime 格式显示。
pub fn format_time(ms: i64, tz: &TimeZone, pattern: &str) -> String {
    match Timestamp::from_millisecond(ms) {
        Ok(moment) => moment.to_zoned_datetime(tz.clone()).strftime(pattern).to_string(),
        Err(_) => "?".into(),
    }
}

/// 某一天(`YYYY-MM-DD`)在给定时区里从几点到几点(Unix 秒, 左闭右开)。
pub fn day_range(day: &str, tz: &TimeZone) -> Result<(i64, i64), String> {
    let date: jiff::civil::Date = day.trim().parse().map_err(|_| format!("日期格式应为 YYYY-MM-DD: {day:?}"))?;
    let bad = |_| format!("日期超出范围: {day:?}");
    let start = date.to_zoned_datetime(tz.clone()).map_err(bad)?;
    let end = date.tomorrow().map_err(bad)?.to_zoned_datetime(tz.clone()).map_err(bad)?;
    Ok((start.timestamp().as_second(), end.timestamp().as_second()))
}

/// `today`、`yesterday` 或 `YYYY-MM-DD` -> 日期串。
pub fn resolve_day(text: &str, now: i64, tz: &TimeZone) -> Result<String, String> {
    match text.trim().to_ascii_lowercase().as_str() {
        "today" | "今天" => Ok(day_of(now, tz)),
        "yesterday" | "昨天" => shift_day(&day_of(now, tz), -1),
        other => {
            other.parse::<jiff::civil::Date>().map_err(|_| format!("日期格式应为 YYYY-MM-DD: {text:?}"))?;
            Ok(other.to_string())
        }
    }
}

/// 日期往前(负数)或往后挪几天。
pub fn shift_day(day: &str, days: i64) -> Result<String, String> {
    let date: jiff::civil::Date = day.parse().map_err(|_| format!("日期格式应为 YYYY-MM-DD: {day:?}"))?;
    date.checked_add(jiff::Span::new().try_days(days).map_err(|_| "天数超出范围".to_string())?)
        .map(|shifted| shifted.to_string())
        .map_err(|_| format!("日期超出范围: {day:?}"))
}

pub fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

/// 让内存分配器少开几个"池子"; 要在程序一开头、别的线程起来之前调用。
///
/// Linux 上常用的分配器(glibc)会给同时在申请内存的线程各开一个池子(最多 8 × 核数个), 各个池子里用完的内存
/// 各自留着、互不通用。同时拉 8 轮成交时, 这些池子合起来比真正在用的内存多出几十 MB, 而且拉得越久越多。
/// 限制成两个以后这部分就没有了(实测数字见 README 的"机器大小"), 拉数据和回测的速度没有变化。
///
/// 环境变量 MALLOC_ARENA_MAX 设了的话听它的。别的系统上没有这个参数, 这里什么都不做。
pub fn limit_memory_pools() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::ffi::c_int;

        extern "C" {
            fn mallopt(param: c_int, value: c_int) -> c_int;
        }
        /// glibc 的 malloc.h 里的 M_ARENA_MAX
        const M_ARENA_MAX: c_int = -8;
        if std::env::var_os("MALLOC_ARENA_MAX").is_some() {
            return;
        }
        // SAFETY: mallopt 是 glibc 自己的函数, 这里只是改分配器的一个参数, 不涉及任何内存的读写。
        unsafe {
            mallopt(M_ARENA_MAX, 2);
        }
    }
}

/// 我们自己的设置: 名字是这个开头的环境变量。
pub const SETTING_PREFIX: &str = "PREDICT_";

/// 一项设置是不是留空的(什么也没写, 或者只有空白): 留空的当作没设。
fn blank_setting(key: &str, value: &str) -> bool {
    key.starts_with(SETTING_PREFIX) && value.trim().is_empty()
}

/// .env 的内容(KEY=VALUE, 一行一个; `#` 开头的是注释, 前面可以有 export, 值可以用引号括起来) -> 按出现顺序的 (名字, 值)。
pub fn parse_dotenv(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let key = key.strip_prefix("export ").map(str::trim).unwrap_or(key);
        let value = value.trim().trim_matches(|quote| quote == '\'' || quote == '"');
        if !key.is_empty() {
            found.push((key.to_string(), value.to_string()));
        }
    }
    found
}

/// 程序启动时环境变量要做的改动: 拿掉哪些, 再设上哪些。
///
/// - 我们自己的设置(PREDICT_ 开头)留空的, 当作没设, 从环境里拿掉。照着 .env.example 抄一份没改、或者在部署平台上
///   建了变量却没填值, 都会得到 `PREDICT_TZ=`、`PREDICT_BOOK_KEEP_DAYS=` 这样的空变量; 留着它们的话, 命令行解析
///   会把空字符串当成一个值("" 不是时区, 也不是天数), 命令直接报错, 看板里的后台录制则是一遍遍地启动不了。
/// - .env 里写了、环境里没有(或者留空)的, 设上; 环境里已经有值的不覆盖。.env 里留空的设置同样不算数。
///
/// `vars`: 现在的环境变量。`dotenv`: .env 文件的内容(没有这个文件就是 None)。
pub fn env_changes(vars: &[(String, String)], dotenv: Option<&str>) -> (Vec<String>, Vec<(String, String)>) {
    let mut removed = Vec::new();
    let mut present = std::collections::BTreeSet::new();
    for (key, value) in vars {
        if blank_setting(key, value) {
            removed.push(key.clone());
        } else {
            present.insert(key.as_str());
        }
    }
    let mut added: Vec<(String, String)> = Vec::new();
    for (key, value) in parse_dotenv(dotenv.unwrap_or_default()) {
        // 同一个名字写了几次的, 用第一个有效的
        if blank_setting(&key, &value) || present.contains(key.as_str()) || added.iter().any(|(seen, _)| *seen == key) {
            continue;
        }
        added.push((key, value));
    }
    removed.sort();
    (removed, added)
}

/// 程序启动时整理环境变量(见 `env_changes`): 拿掉留空的设置, 读入 `dotenv` 这个 .env 文件。
/// 只在程序刚启动、还没有别的线程时调用。
pub fn prepare_env(dotenv: &std::path::Path) {
    // 值不是合法文字的, 换成替代字符照样算"已经有值"(不会被当成留空, 也不会被 .env 覆盖); 名字不合法的不会和 .env 里的重名
    let vars: Vec<(String, String)> =
        std::env::vars_os().filter_map(|(key, value)| Some((key.into_string().ok()?, value.to_string_lossy().into_owned()))).collect();
    let text = std::fs::read_to_string(dotenv).ok();
    let (removed, added) = env_changes(&vars, text.as_deref());
    for key in &removed {
        // SAFETY: 这时候进程里只有主线程, 没有别人在读写环境变量
        unsafe { std::env::remove_var(key) };
    }
    for (key, value) in &added {
        // 名字里有 "=" 或者 NUL 的设不上(std 会直接崩溃), 跳过
        if key.contains(['=', '\0']) || value.contains('\0') {
            continue;
        }
        // SAFETY: 同上
        unsafe { std::env::set_var(key, value) };
    }
}

/// 显示宽度: 中日韩文字和全角符号占两格。
pub fn display_width(text: &str) -> usize {
    crate::py::display_width(text)
}

/// 把若干行排成对齐的表格。`right` 里列出要右对齐的列。
pub fn render_table(header: &[&str], rows: &[Vec<String>], right: &[usize]) -> String {
    let columns = header.len();
    let mut widths: Vec<usize> = header.iter().map(|cell| display_width(cell)).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate().take(columns) {
            widths[index] = widths[index].max(display_width(cell));
        }
    }
    let mut out = String::new();
    let mut line = |cells: Vec<&str>| {
        let mut text = String::new();
        for (index, cell) in cells.iter().enumerate() {
            let pad = " ".repeat(widths[index].saturating_sub(display_width(cell)));
            if index > 0 {
                text.push_str("  ");
            }
            if right.contains(&index) {
                let _ = write!(text, "{pad}{cell}");
            } else {
                let _ = write!(text, "{cell}{pad}");
            }
        }
        out.push_str(text.trim_end());
        out.push('\n');
    };
    line(header.to_vec());
    line(widths.iter().map(|_| "").collect::<Vec<_>>());
    for row in rows {
        let mut cells: Vec<&str> = row.iter().map(String::as_str).take(columns).collect();
        cells.resize(columns, "");
        line(cells);
    }
    // 表头下面那一行换成横线
    let rule: String = widths.iter().map(|width| "-".repeat(*width)).collect::<Vec<_>>().join("  ");
    let mut lines: Vec<&str> = out.lines().collect();
    if lines.len() > 1 {
        lines[1] = &rule;
    }
    lines.join("\n") + "\n"
}

/// 字节数 -> `12.3 MB` 这样的写法。
pub fn human_bytes(bytes: u64) -> String {
    let value = bytes as f64;
    if value >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GB", value / 1024.0 / 1024.0 / 1024.0)
    } else if value >= 1024.0 * 1024.0 {
        format!("{:.1} MB", value / 1024.0 / 1024.0)
    } else if value >= 1024.0 {
        format!("{:.0} KB", value / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_zones() {
        let shanghai = parse_tz("Asia/Shanghai").unwrap();
        assert_eq!(day_of(1_796_286_900, &shanghai), "2026-12-03");
        assert_eq!(format_time(1_796_286_900_000, &shanghai, "%Y-%m-%d %H:%M:%S"), "2026-12-03 16:35:00");
        for name in ["UTC+8", "utc+08:00", "+08:00", "+0800", "GMT+8", "+8"] {
            let tz = parse_tz(name).unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!(format_time(1_796_286_900_000, &tz, "%H:%M"), "16:35", "{name}");
        }
        assert_eq!(format_time(1_796_286_900_000, &parse_tz("UTC").unwrap(), "%H:%M"), "08:35");
        assert_eq!(format_time(1_796_286_900_000, &parse_tz("-03:30").unwrap(), "%H:%M"), "05:05");
        assert_eq!(format_time(1_796_286_900_000, &parse_tz("America/New_York").unwrap(), "%H:%M"), "03:35");
        for bad in ["", "Mars/Olympus", "+25", "UTC+8:99", "+abc"] {
            assert!(parse_tz(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn days() {
        let shanghai = parse_tz("Asia/Shanghai").unwrap();
        let (from, to) = day_range("2026-12-03", &shanghai).unwrap();
        assert_eq!(to - from, 86400);
        assert_eq!(day_of(from, &shanghai), "2026-12-03");
        assert_eq!(day_of(from - 1, &shanghai), "2026-12-02");
        assert_eq!(day_of(to, &shanghai), "2026-12-04");
        // 夏令时切换的那天不是 24 小时
        let new_york = parse_tz("America/New_York").unwrap();
        let (from, to) = day_range("2026-03-08", &new_york).unwrap();
        assert_eq!(to - from, 23 * 3600);
        assert!(day_range("2026-13-01", &shanghai).is_err());
        assert_eq!(resolve_day("today", 1_796_286_900, &shanghai).unwrap(), "2026-12-03");
        assert_eq!(resolve_day("yesterday", 1_796_286_900, &shanghai).unwrap(), "2026-12-02");
        assert_eq!(resolve_day(" 2026-11-30 ", 0, &shanghai).unwrap(), "2026-11-30");
        assert!(resolve_day("12/03", 0, &shanghai).is_err());
        assert_eq!(shift_day("2026-12-01", -1).unwrap(), "2026-11-30");
        assert_eq!(shift_day("2026-12-31", 1).unwrap(), "2027-01-01");
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
    }

    #[test]
    fn dotenv_lines() {
        let text = "# 注释\n\nPREDICT_API_KEY = abc \nexport PREDICT_TZ='Asia/Tokyo'\nNAME=\"a b\"\n没有等号的一行\n=没有名字\nEMPTY=\nURL=http://x/?a=b\r\n";
        assert_eq!(
            parse_dotenv(text),
            pairs(&[("PREDICT_API_KEY", "abc"), ("PREDICT_TZ", "Asia/Tokyo"), ("NAME", "a b"), ("EMPTY", ""), ("URL", "http://x/?a=b")])
        );
        assert!(parse_dotenv("").is_empty());
    }

    #[test]
    fn blank_settings_count_as_unset() {
        // 环境里留空的设置拿掉; 别人的变量(不是 PREDICT_ 开头)留空也不动; 有值的不动
        let vars = pairs(&[
            ("PREDICT_TZ", ""),
            ("PREDICT_BOOK_KEEP_DAYS", "  \t"),
            ("PREDICT_API_KEY", "key"),
            ("PREDICT_CACHE_DIR", " /data "),
            ("NO_PROXY", ""),
            ("HOME", "/root"),
        ]);
        let (removed, added) = env_changes(&vars, None);
        assert_eq!(removed, ["PREDICT_BOOK_KEEP_DAYS", "PREDICT_TZ"]);
        assert!(added.is_empty());

        // .env: 环境里没有的设上, 已经有值的不覆盖; 环境里留空的那一项用 .env 里的值
        let dotenv = "PREDICT_TZ=Asia/Tokyo\nPREDICT_API_KEY=other\nPREDICT_ADDRESS=0xabc\nHOME=/elsewhere\nEXTRA=\n";
        let (removed, added) = env_changes(&vars, Some(dotenv));
        assert_eq!(removed, ["PREDICT_BOOK_KEEP_DAYS", "PREDICT_TZ"]);
        assert_eq!(added, pairs(&[("PREDICT_TZ", "Asia/Tokyo"), ("PREDICT_ADDRESS", "0xabc"), ("EXTRA", "")]));

        // .env 里留空的设置不算数(照 .env.example 抄的就是这样); 同一个名字写了几次, 用第一个有效的
        let dotenv = "PREDICT_API_KEY=\nPREDICT_ADDRESS=\nPREDICT_TZ=' '\nPREDICT_BOOK_KEEP_DAYS=\nPREDICT_BOOK_KEEP_DAYS=30\nPREDICT_BOOK_KEEP_DAYS=7\n";
        let (removed, added) = env_changes(&[], Some(dotenv));
        assert!(removed.is_empty());
        assert_eq!(added, pairs(&[("PREDICT_BOOK_KEEP_DAYS", "30")]));
        // 环境里已经有值: .env 里的同名项(不管留没留空)都不动它
        let (removed, added) = env_changes(&pairs(&[("PREDICT_BOOK_KEEP_DAYS", "3")]), Some(dotenv));
        assert!(removed.is_empty() && added.is_empty(), "{removed:?} {added:?}");
        // 名字只是长得像的不算我们的设置
        let (removed, _) = env_changes(&pairs(&[("MY_PREDICT_TZ", ""), ("predict_tz", ""), ("PREDICT", "")]), None);
        assert!(removed.is_empty(), "{removed:?}");
    }

    #[test]
    fn tables_align_wide_characters() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("结果 Up"), 7);
        let table = render_table(
            &["时间", "帧数", "结果"],
            &[vec!["16:35".into(), "301".into(), "Up".into()], vec!["16:40".into(), "7".into(), "平局".into()]],
            &[1],
        );
        assert_eq!(table, "时间   帧数  结果\n-----  ----  ----\n16:35   301  Up\n16:40     7  平局\n");
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(35 * 1024 * 1024), "35.0 MB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }
}
