//! 时间: 接口时间串的解析、时区、日期的起止。
//!
//! 时刻一律用"从 1970-01-01 UTC 起的微秒数"表示。

use jiff::civil::{Date, DateTime};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Timestamp};

use crate::py::repr_str;

pub const DEFAULT_TZ: &str = "Asia/Shanghai";

/// 时区, 连同显示给用户看的名字(`Asia/Shanghai`、`UTC+08:00`)。
#[derive(Clone, Debug)]
pub struct Zone {
    pub tz: TimeZone,
    pub label: String,
}

impl Zone {
    pub fn utc() -> Zone {
        Zone { tz: TimeZone::UTC, label: "UTC".into() }
    }

    /// 某个时刻在这个时区里是哪一天。
    pub fn date_of(&self, micros: i64) -> Date {
        moment(micros).to_zoned_datetime(self.tz.clone()).date()
    }

    /// 某个时刻在这个时区里是几点(0 ~ 23)。
    pub fn hour_of(&self, micros: i64) -> i64 {
        i64::from(self.tz.to_datetime(moment(micros)).hour())
    }

    /// 某个时刻按 strftime 格式显示。
    pub fn format(&self, micros: i64, pattern: &str) -> String {
        moment(micros).to_zoned_datetime(self.tz.clone()).strftime(pattern).to_string()
    }

    /// 这个时区里的某个钟面时间对应的时刻。钟面时间不存在(夏令时拨快的那一小时)时往后顺延,
    /// 出现两次(拨慢的那一小时)时取前一次。
    pub fn instant(&self, local: DateTime) -> i64 {
        match self.tz.to_ambiguous_zoned_datetime(local).compatible() {
            Ok(zoned) => zoned.timestamp().as_microsecond(),
            Err(_) => 0,
        }
    }

    /// 某一天零点之后(之前)若干微秒的时刻: 先在钟面上加减, 再换算成时刻。
    pub fn day_start_plus(&self, day: Date, shift_micros: i64) -> Option<i64> {
        let local = day.at(0, 0, 0, 0).checked_add(SignedDuration::from_micros(shift_micros)).ok()?;
        Some(self.instant(local))
    }
}

fn moment(micros: i64) -> Timestamp {
    Timestamp::from_microsecond(micros).unwrap_or(Timestamp::UNIX_EPOCH)
}

/// 支持 IANA 名称(Asia/Shanghai)以及 UTC、UTC+8、+08:00 这类固定偏移。
pub fn resolve_zone(name: &str) -> Result<Zone, String> {
    let text = name.trim();
    let upper = text.to_ascii_uppercase();
    if matches!(upper.as_str(), "UTC" | "GMT" | "Z") {
        return Ok(Zone::utc());
    }
    let rest = upper.strip_prefix("UTC").or_else(|| upper.strip_prefix("GMT")).unwrap_or(&upper).trim_start();
    if let Some(sign) = rest.chars().next().filter(|first| matches!(first, '+' | '-')) {
        let digits = &rest[1..];
        let (hours, minutes) = match digits.split_once(':') {
            Some((hours, minutes)) => (hours, minutes),
            None if digits.len() > 2 => digits.split_at(digits.len() - 2),
            None => (digits, "00"),
        };
        let plain = |part: &str, sizes: std::ops::RangeInclusive<usize>| {
            sizes.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        };
        if plain(hours, 1..=2) && plain(minutes, 2..=2) {
            let minutes = minutes.parse::<i32>().unwrap_or(99);
            if minutes >= 60 {
                // 不能把 UTC+01:90 悄悄进位成 UTC+02:30
                return Err(format!("时区偏移的分钟数应当小于 60: {name}"));
            }
            let total = hours.parse::<i32>().unwrap_or(99) * 60 + minutes;
            if total > 14 * 60 {
                return Err(format!("时区偏移超出范围: {name}"));
            }
            let signed = if sign == '-' { -total } else { total };
            let offset = Offset::from_seconds(signed * 60).map_err(|_| format!("时区偏移超出范围: {name}"))?;
            let label = format!("UTC{}{:02}:{:02}", if signed >= 0 { '+' } else { '-' }, total / 60, total % 60);
            return Ok(Zone { tz: TimeZone::fixed(offset), label });
        }
    }
    match TimeZone::get(text) {
        Ok(tz) => {
            let label = tz.iana_name().unwrap_or(text).to_string();
            Ok(Zone { tz, label })
        }
        Err(_) => Err(format!(
            "无法识别时区 {}: 可以用 Asia/Shanghai 这样的名称, 或 UTC+8 这种写法",
            repr_str(name)
        )),
    }
}

/// 解析接口返回的时间串(如 2026-12-03T02:14:52.000Z), 统一成 UTC 的微秒数。不到一微秒的部分截掉。
pub fn parse_time(text: &str) -> Option<i64> {
    let text = text.trim();
    let number = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse::<i64>().ok())?
    };
    let bytes = text.as_bytes();
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let local = DateTime::new(
        number(0, 4)? as i16,
        number(5, 7)? as i8,
        number(8, 10)? as i8,
        number(11, 13)? as i8,
        number(14, 16)? as i8,
        number(17, 19)? as i8,
        0,
    )
    .ok()?;
    let mut rest = text.get(19..)?;
    let mut fraction = 0i64;
    if let Some(after) = rest.strip_prefix('.') {
        let count = after.bytes().take_while(u8::is_ascii_digit).count();
        if count == 0 {
            return None;
        }
        let kept = &after[..count.min(6)];
        fraction = kept.parse::<i64>().ok()? * 10i64.pow(6 - kept.len() as u32);
        rest = &after[count..];
    }
    let zone = rest.trim_start();
    let offset_seconds = match zone.as_bytes() {
        [] | [b'Z'] => 0,
        [sign @ (b'+' | b'-'), digits @ ..] => {
            let digits: Vec<u8> = match digits {
                [a, b, b':', c, d] | [a, b, c, d] => vec![*a, *b, *c, *d],
                _ => return None,
            };
            if !digits.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let value = |index: usize| i64::from(digits[index] - b'0');
            let (hours, minutes) = (value(0) * 10 + value(1), value(2) * 10 + value(3));
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = hours * 3600 + minutes * 60;
            if *sign == b'+' { seconds } else { -seconds }
        }
        _ => return None,
    };
    let seconds = TimeZone::UTC.to_ambiguous_zoned_datetime(local).compatible().ok()?.timestamp().as_second();
    Some((seconds - offset_seconds) * 1_000_000 + fraction)
}

/// 不带时区的 ISO 写法 -> 把它当作 UTC 时间的微秒数。Python 的 `datetime.fromisoformat` 认得的常见写法这里都认:
/// 只有日期(算零点), 或者日期后面隔一个任意字符再跟 `时`、`时:分`、`时:分:秒`, 秒可以带小数(`.` 或 `,`,
/// 不到一微秒的部分截掉)。
pub fn parse_iso_naive(text: &str) -> Option<i64> {
    let number = |part: &str| -> Option<i64> {
        (part.len() >= 2 && part.bytes().all(|byte| byte.is_ascii_digit())).then(|| part.parse::<i64>().ok())?
    };
    let date = text.get(..10)?;
    let bytes = date.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let day = Date::new(number(&date[..4])? as i16, number(&date[5..7])? as i8, number(&date[8..10])? as i8).ok()?;
    let mut clock = [0i64; 3]; // 时、分、秒
    let mut fraction = 0i64;
    let mut rest = &text[10..];
    if !rest.is_empty() {
        let mut chars = rest.chars();
        chars.next(); // 日期和时间之间的分隔符, 什么字符都行
        rest = chars.as_str();
        for (position, slot) in clock.iter_mut().enumerate() {
            *slot = number(rest.get(..2)?)?;
            rest = &rest[2..];
            if rest.is_empty() {
                break;
            }
            if position < 2 {
                rest = rest.strip_prefix(':')?;
                continue;
            }
            let digits = rest.strip_prefix(['.', ','])?;
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let kept = &digits[..digits.len().min(6)];
            fraction = kept.parse::<i64>().ok()? * 10i64.pow(6 - kept.len() as u32);
        }
    }
    if clock[0] > 23 || clock[1] > 59 || clock[2] > 59 {
        return None;
    }
    let local = day.at(clock[0] as i8, clock[1] as i8, clock[2] as i8, 0);
    let seconds = TimeZone::UTC.to_ambiguous_zoned_datetime(local).compatible().ok()?.timestamp().as_second();
    Some(seconds * 1_000_000 + fraction)
}

/// 轮次的 categorySlug 形如 btc-updown-5m-1796263800, 末尾是该轮开始的 Unix 秒。
pub fn slug_start(slug: &str) -> Option<i64> {
    let (_, digits) = slug.rsplit_once('-')?;
    if !(9..=11).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // 2017 ~ 2100, 排除碰巧像时间戳的数字
    digits.parse::<i64>().ok().filter(|stamp| (1_500_000_000..4_102_444_800).contains(stamp))
}

// --------------------------------------------------------------------------- //
// 一轮的链接(categorySlug)
// --------------------------------------------------------------------------- //
/// 一轮的链接。大多数系列是"系列名-开始的 Unix 秒"(btc-updown-5m-1796263800); 1 小时、日涨跌这几个系列按美东时间的
/// 日期(和钟点)起名(见 [`dated_series`]): btc-updown-1h 的 02:00–03:00 ET 是 bitcoin-up-or-down-december-6-2026-2am-et,
/// btc-updown-1d 到 12-05 12:00 ET 为止的那一天(从 12-04 12:00 ET 开始)是 bitcoin-up-or-down-on-december-5-2026。
pub fn round_slug(series: &str, start: i64) -> String {
    let plain = || format!("{series}-{start}");
    let Some((stem, daily)) = dated_series(series) else {
        return plain();
    };
    // 日涨跌: 链接上是结束那天的日期。一天一轮的格子按某一刻(开始的 Unix 秒对 86400 取余)排, 冬令时、夏令时会差一个小时
    // (美东 11:00 ~ 13:00 开始都有可能), 所以往后数 18 个小时再看是美东的哪一天, 差一个小时也落在同一天
    let at = if daily { start.saturating_add(18 * 3600) } else { start };
    let Some(local) = eastern_clock(at) else {
        return plain();
    };
    let month = MONTHS[(local.month() - 1) as usize];
    if daily {
        return format!("{stem}-up-or-down-on-{month}-{}-{}", local.day(), local.year());
    }
    let hour = local.hour();
    let twelve = if hour % 12 == 0 { 12 } else { hour % 12 };
    format!("{stem}-up-or-down-{month}-{}-{}-{twelve}{}-et", local.day(), local.year(), if hour < 12 { "am" } else { "pm" })
}

/// 按美东日期起名的系列: 系列名 -> (链接里币的名字, 是不是一天一轮)。只认 BTC / ETH / BNB 的 1 小时和日涨跌。
pub fn dated_series(series: &str) -> Option<(&'static str, bool)> {
    let (coin, span) = series.rsplit_once("-updown-")?;
    let stem = match coin {
        "btc" => "bitcoin",
        "eth" => "ethereum",
        "bnb" => "bnb",
        _ => return None,
    };
    match span {
        "1h" => Some((stem, false)),
        "1d" => Some((stem, true)),
        _ => None,
    }
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

/// 美东时间(纽约, 带夏令时)。
fn eastern() -> &'static TimeZone {
    static EASTERN: std::sync::LazyLock<TimeZone> = std::sync::LazyLock::new(|| TimeZone::get("America/New_York").unwrap_or(TimeZone::UTC));
    &EASTERN
}

/// 某一刻(Unix 秒)在美东的钟面时间。
fn eastern_clock(seconds: i64) -> Option<DateTime> {
    let at = Timestamp::from_second(seconds).ok()?;
    Some(eastern().to_datetime(at))
}

/// 一轮的链接里读出它开始的 Unix 秒: "系列名-开始的 Unix 秒"的直接读; 按美东日期起名的(1 小时、日涨跌)换算 ——
/// 1 小时的是那个钟点, 日涨跌的是链接上那一天的前一天 12:00 ET。都不是就是 None。
pub fn round_start_of(slug: &str) -> Option<i64> {
    if let Some(start) = slug_start(slug) {
        return Some(start);
    }
    let (_, rest) = slug.split_once("-up-or-down-")?;
    let daily = rest.strip_prefix("on-");
    let parts: Vec<&str> = daily.unwrap_or(rest).split('-').collect();
    let month = MONTHS.iter().position(|name| Some(name) == parts.first())? as i8 + 1;
    let number = |text: &str, sizes: std::ops::RangeInclusive<usize>| -> Option<i16> {
        if sizes.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit()) { text.parse().ok() } else { None }
    };
    let day = number(parts.get(1)?, 1..=2)?;
    let year = number(parts.get(2)?, 4..=4)?;
    let date = Date::new(year, month, i8::try_from(day).ok()?).ok()?;
    let local = if daily.is_some() {
        if parts.len() != 3 {
            return None;
        }
        date.yesterday().ok()?.at(12, 0, 0, 0)
    } else {
        let (Some(clock), Some(&"et"), 5) = (parts.get(3), parts.get(4), parts.len()) else {
            return None;
        };
        let (digits, half) = clock.split_at(clock.len().checked_sub(2)?);
        let twelve = number(digits, 1..=2).filter(|hour| (1..=12).contains(hour))?;
        let hour = match half {
            "am" => twelve % 12,
            "pm" => twelve % 12 + 12,
            _ => return None,
        };
        date.at(hour as i8, 0, 0, 0)
    };
    let zoned = eastern().to_ambiguous_zoned_datetime(local).compatible().ok()?;
    Some(zoned.timestamp().as_second())
}

/// 时刻 -> 毫秒时间戳。先换成秒(浮点数)再乘 1000 取整, 和原先的算法一致。
pub fn to_ms(micros: i64) -> i64 {
    ((micros as f64 / 1e6) * 1000.0) as i64
}

pub fn now_micros() -> i64 {
    Timestamp::now().as_microsecond()
}

/// 若干小时(可以带小数)-> 微秒, 四舍六入五成双到整微秒。
pub fn hours_to_micros(hours: f64) -> i64 {
    const PER_HOUR: i64 = 3_600_000_000;
    let whole = hours.trunc();
    let fraction = hours - whole;
    let mut total = whole as i64 * PER_HOUR;
    if fraction != 0.0 {
        let scaled = PER_HOUR as f64 * fraction;
        let kept = scaled.trunc();
        let leftover = scaled - kept;
        total += kept as i64;
        if leftover != 0.0 {
            let mut rounded = leftover.round();
            if (rounded - leftover).abs() == 0.5 && total % 2 == 0 {
                rounded = 2.0 * (leftover / 2.0).round();
            }
            total += rounded as i64;
        }
    }
    total
}

/// UTC 时刻写成 `2026-12-02T16:00:00+00:00`; 有不足一秒的部分时带六位小数。
pub fn iso_utc(micros: i64) -> String {
    let zone = Zone::utc();
    let fraction = micros.rem_euclid(1_000_000);
    let base = zone.format(micros - fraction, "%Y-%m-%dT%H:%M:%S");
    if fraction == 0 { format!("{base}+00:00") } else { format!("{base}.{fraction:06}+00:00") }
}

/// `YYYY-MM-DD` -> 日期。
pub fn parse_date(text: &str) -> Result<Date, String> {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    shaped
        .then(|| trimmed.parse::<Date>().ok())
        .flatten()
        .ok_or_else(|| format!("日期格式应为 YYYY-MM-DD: {}", repr_str(text)))
}

/// 日期往前(负数)或往后挪几天。
pub fn shift_date(day: Date, days: i64) -> Option<Date> {
    day.checked_add(jiff::Span::new().try_days(days).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dated_round_slugs_follow_eastern_time() {
        // 2026-12-06 07:00 UTC = 02:00 EST: btc-updown-1h 的那一轮
        let winter = 1_796_540_400;
        assert_eq!(round_slug("btc-updown-1h", winter), "bitcoin-up-or-down-december-6-2026-2am-et");
        assert_eq!(round_slug("eth-updown-1h", winter + 10 * 3600), "ethereum-up-or-down-december-6-2026-12pm-et");
        assert_eq!(round_slug("bnb-updown-1h", winter - 2 * 3600), "bnb-up-or-down-december-6-2026-12am-et");
        assert_eq!(round_start_of("bitcoin-up-or-down-december-6-2026-2am-et"), Some(winter));
        assert_eq!(round_start_of("ethereum-up-or-down-december-6-2026-12pm-et"), Some(winter + 10 * 3600));
        assert_eq!(round_start_of("bnb-up-or-down-december-6-2026-12am-et"), Some(winter - 2 * 3600));
        // 夏令时(2026-07-04 06:00 UTC = 02:00 EDT)
        let summer = 1_783_144_800;
        assert_eq!(round_slug("btc-updown-1h", summer), "bitcoin-up-or-down-july-4-2026-2am-et");
        assert_eq!(round_start_of("bitcoin-up-or-down-july-4-2026-2am-et"), Some(summer));
        // 日涨跌: 12-04 12:00 EST(17:00 UTC)开始, 到 12-05 12:00 EST, 链接写结束那天
        let day = 1_796_403_600;
        assert_eq!(round_slug("btc-updown-1d", day), "bitcoin-up-or-down-on-december-5-2026");
        assert_eq!(round_start_of("bitcoin-up-or-down-on-december-5-2026"), Some(day));
        // 格子差一个小时(夏令时排的 16:00 UTC 到了冬令时是 11:00 EST)也还是同一天
        assert_eq!(round_slug("btc-updown-1d", day - 3600), "bitcoin-up-or-down-on-december-5-2026");
        // 夏令时: 07-03 12:00 EDT(16:00 UTC)开始; 冬令时排的 17:00 UTC 也是这一天
        let july = 1_783_094_400;
        assert_eq!(round_slug("eth-updown-1d", july), "ethereum-up-or-down-on-july-4-2026");
        assert_eq!(round_slug("eth-updown-1d", july + 3600), "ethereum-up-or-down-on-july-4-2026");
        assert_eq!(round_start_of("ethereum-up-or-down-on-july-4-2026"), Some(july));
        // 别的系列照旧是"系列名-开始的 Unix 秒"; 认不出来的链接是 None
        assert_eq!(round_slug("btc-updown-5m", 1_796_263_800), "btc-updown-5m-1796263800");
        assert_eq!(round_slug("xau-updown-15m", 1_796_263_800), "xau-updown-15m-1796263800");
        assert_eq!(round_slug("ant-updown-1h", 1_796_263_800), "ant-updown-1h-1796263800");
        assert_eq!(dated_series("btc-updown-1d"), Some(("bitcoin", true)));
        assert_eq!(dated_series("btc-updown-15m"), None);
        for wrong in [
            "bitcoin-up-or-down-december-6-2026-13pm-et",
            "bitcoin-up-or-down-december-32-2026-2am-et",
            "bitcoin-up-or-down-smarch-6-2026-2am-et",
            "bitcoin-up-or-down-december-6-2026-2am",
            "bitcoin-up-or-down-on-december-5-2026-2am-et",
            "bitcoin-up-or-down-on-december-5",
            "hello",
        ] {
            assert_eq!(round_start_of(wrong), None, "{wrong}");
        }
    }

    const MIDNIGHT: i64 = 1_796_227_200; // 2026-12-02 16:00 UTC = 上海 12 月 3 日零点

    #[test]
    fn api_times_become_utc_microseconds() {
        assert_eq!(parse_time("2026-12-02T16:00:00.000Z"), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time("2026-12-02T16:00:00Z"), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time("2026-12-02 16:00:00"), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time(" 2026-12-03T00:00:00+08:00 "), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time("2026-12-03T00:00:00 +0800"), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time("2026-12-02T11:00:00-05:00"), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time("2026-12-03T15:59:00+23:59"), Some(MIDNIGHT * 1_000_000));
        assert_eq!(parse_time("2026-12-02T16:00:00.5Z"), Some(MIDNIGHT * 1_000_000 + 500_000));
        assert_eq!(parse_time("2026-12-02T16:00:00.123456789Z"), Some(MIDNIGHT * 1_000_000 + 123_456));
        for bad in ["", "2026-12-02", "2026-12-02T16:00Z", "2026-13-02T16:00:00Z", "2026-12-02T16:00:00.Z", "昨天",
                    "2026-12-02T16:00:00+8", "2026-12-02T25:00:00Z", "2026-12-02T16:00:00Zjunk",
                    // 偏移的小时最多 23、分钟最多 59(以前 +99:99 也认)
                    "2026-12-02T16:00:00+99:99", "2026-12-02T16:00:00+08:60", "2026-12-02T16:00:00-2400"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn round_starts_come_from_the_slug() {
        assert_eq!(slug_start("btc-updown-5m-1796263800"), Some(1_796_263_800));
        assert_eq!(round_start_of("btc-updown-5m-1796263800"), Some(1_796_263_800));
        assert_eq!(slug_start("btc-updown-5m"), None);
        assert_eq!(slug_start("1796263800"), None, "前面得有连字符");
        assert_eq!(slug_start("x-123"), None);
        assert_eq!(slug_start("x-999999999"), None, "太早, 不像时间戳");
        assert_eq!(slug_start("x-4102444800"), None);
        assert_eq!(slug_start(""), None);
    }

    #[test]
    fn zones_and_their_labels() {
        for (name, label) in [
            ("UTC", "UTC"),
            ("gmt", "UTC"),
            ("Asia/Shanghai", "Asia/Shanghai"),
            ("UTC+8", "UTC+08:00"),
            ("+08:00", "UTC+08:00"),
            ("utc-3:30", "UTC-03:30"),
            ("GMT +0530", "UTC+05:30"),
            ("-00:00", "UTC+00:00"),
        ] {
            assert_eq!(resolve_zone(name).unwrap_or_else(|err| panic!("{name}: {err}")).label, label, "{name}");
        }
        assert_eq!(resolve_zone("+15").unwrap_err(), "时区偏移超出范围: +15");
        // 分钟数到 60 以上的不认(以前 UTC+01:90 会被进位成 UTC+02:30); +14:00 是最远的, 再多一分钟就超了
        assert_eq!(resolve_zone("UTC+01:90").unwrap_err(), "时区偏移的分钟数应当小于 60: UTC+01:90");
        assert_eq!(resolve_zone("+0160").unwrap_err(), "时区偏移的分钟数应当小于 60: +0160");
        assert_eq!(resolve_zone("UTC+14:00").unwrap().label, "UTC+14:00");
        assert_eq!(resolve_zone("UTC+14:01").unwrap_err(), "时区偏移超出范围: UTC+14:01");
        assert!(resolve_zone("UTC++8").is_err());
        assert!(resolve_zone("Mars/Olympus").unwrap_err().starts_with("无法识别时区 'Mars/Olympus'"));
        let shanghai = resolve_zone("Asia/Shanghai").unwrap();
        assert_eq!(shanghai.date_of(MIDNIGHT * 1_000_000).to_string(), "2026-12-03");
        assert_eq!(shanghai.date_of(MIDNIGHT * 1_000_000 - 1).to_string(), "2026-12-02");
        assert_eq!(shanghai.format(MIDNIGHT * 1_000_000 + 300_000_000, "%m-%d %H:%M"), "12-03 00:05");
    }

    #[test]
    fn day_starts_follow_the_wall_clock() {
        let shanghai = resolve_zone("Asia/Shanghai").unwrap();
        let day = parse_date("2026-12-03").unwrap();
        assert_eq!(shanghai.day_start_plus(day, 0), Some(MIDNIGHT * 1_000_000));
        assert_eq!(shanghai.day_start_plus(day, -hours_to_micros(26.0)), Some((MIDNIGHT - 26 * 3600) * 1_000_000));
        // 纽约 2026-03-08 凌晨 2 点拨到 3 点: 零点往后数 3 小时, 钟面上是 3 点, 实际只过了 2 小时
        let new_york = resolve_zone("America/New_York").unwrap();
        let spring = parse_date("2026-03-08").unwrap();
        let start = new_york.day_start_plus(spring, 0).unwrap();
        assert_eq!(new_york.day_start_plus(spring, hours_to_micros(3.0)), Some(start + 2 * 3_600_000_000));
        // 钟面上不存在的 2:30 顺延成 3:30
        assert_eq!(new_york.day_start_plus(spring, hours_to_micros(2.5)), Some(start + 9_000_000_000));
        // 11 月 1 日凌晨 1 点到 2 点过两遍: 钟面上的 1:30 取前一次, 2:00 之后实际多过了一小时
        let autumn = parse_date("2026-11-01").unwrap();
        let start = new_york.day_start_plus(autumn, 0).unwrap();
        assert_eq!(new_york.day_start_plus(autumn, hours_to_micros(1.5)), Some(start + 5_400_000_000));
        assert_eq!(new_york.day_start_plus(autumn, hours_to_micros(2.0)), Some(start + 3 * 3_600_000_000));
    }

    #[test]
    fn milliseconds_and_durations() {
        assert_eq!(to_ms(MIDNIGHT * 1_000_000), MIDNIGHT * 1000);
        assert_eq!(to_ms(MIDNIGHT * 1_000_000 + 123_000), MIDNIGHT * 1000 + 123);
        for (micros, expected) in [(1796509048216645, 1796509048216), (1796621227974809, 1796621227974), (1796986529574455, 1796986529574), (1797154665761770, 1797154665761), (1796943342411305, 1796943342411), (1796810981940640, 1796810981940)] {
            assert_eq!(to_ms(micros), expected);
        }
        assert_eq!(hours_to_micros(26.0), 26 * 3_600_000_000);
        assert_eq!(hours_to_micros(0.5), 1_800_000_000);
        assert_eq!(hours_to_micros(0.1), 360_000_000);
        assert_eq!(hours_to_micros(-1.5), -5_400_000_000);
        assert_eq!(iso_utc(MIDNIGHT * 1_000_000), "2026-12-02T16:00:00+00:00");
        assert_eq!(iso_utc(MIDNIGHT * 1_000_000 + 1500), "2026-12-02T16:00:00.001500+00:00");
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date(" 2026-12-03 ").unwrap().to_string(), "2026-12-03");
        assert_eq!(parse_date("12/03").unwrap_err(), "日期格式应为 YYYY-MM-DD: '12/03'");
        assert!(parse_date("2026-02-30").is_err());
        assert!(parse_date("20261203").is_err());
        assert_eq!(shift_date(parse_date("2026-12-01").unwrap(), -1).unwrap().to_string(), "2026-11-30");
    }
}
