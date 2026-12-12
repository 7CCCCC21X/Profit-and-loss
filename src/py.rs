//! 输出格式上和原先的 Python 版本保持一致要用到的几样东西: 浮点数的写法和修约、JSON、CSV、字符的显示宽度。
//!
//! 命令行的 JSON / CSV 输出、缓存库里存的 JSON、给网页的数据, 都是别的程序(包括用户自己的脚本)在读,
//! 所以迁到 Rust 以后一个字符都不改。

use std::fmt::Write as _;

use serde_json::Value;

/// Python 的 `repr(x)`: 能原样读回来的最短写法; 指数小于 -4 或不小于 16 时用科学计数法。
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let scientific = format!("{x:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let digits = even_on_tie(x.abs(), digits, exponent);
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if !(-4..16).contains(&exponent) {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let _ = write!(out, "e{}{:02}", if exponent < 0 { '-' } else { '+' }, exponent.abs());
    } else if exponent < 0 {
        out.push_str("0.");
        out.push_str(&"0".repeat((-exponent - 1) as usize));
        out.push_str(&digits);
    } else {
        let point = exponent as usize + 1;
        if digits.len() <= point {
            out.push_str(&digits);
            out.push_str(&"0".repeat(point - digits.len()));
            out.push_str(".0");
        } else {
            out.push_str(&digits[..point]);
            out.push('.');
            out.push_str(&digits[point..]);
        }
    }
    out
}

/// 最短写法有两个一样近的候选时(x 的精确值正好在两者中间), Python 取末位是偶数的那个, Rust 的标准库取大的那个。
/// 这里按 Python 的来。只有 16、17 位有效数字的写法才会遇到。
fn even_on_tie(x: f64, digits: String, exponent: i32) -> String {
    use num_bigint::BigUint;
    use num_traits::pow;

    if digits.len() < 16 {
        return digits;
    }
    let Ok(shown) = digits.parse::<u128>() else {
        return digits;
    };
    if shown % 2 == 0 {
        return digits; // 已经是偶数: 就算正好在中间, 取的也是它
    }
    // x = mantissa × 2^binary; 写出来的数 = shown × 10^decimal
    let bits = x.to_bits();
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, binary) = if raw_exponent == 0 { (fraction, -1074) } else { (fraction | (1u64 << 52), raw_exponent - 1075) };
    let decimal = exponent - (digits.len() as i32 - 1);
    let two = BigUint::from(2u32);
    let ten = BigUint::from(10u32);
    // 两边同乘 2^max(-binary, 0) × 10^max(-decimal, 0), 都变成整数再比
    let doubled = BigUint::from(mantissa) * pow(two.clone(), binary.max(0) as usize + 1) * pow(ten.clone(), (-decimal).max(0) as usize);
    let unit = pow(two, (-binary).max(0) as usize) * pow(ten, decimal.max(0) as usize);
    let shown_twice = BigUint::from(shown) * 2u32;
    let other = if doubled == (&shown_twice - 1u32) * &unit {
        shown - 1
    } else if doubled == (&shown_twice + 1u32) * &unit {
        shown + 1
    } else {
        return digits;
    };
    let candidate = other.to_string();
    if candidate.len() != digits.len() {
        return digits;
    }
    // 另一个候选也得能原样读回来才算数
    match format!("{candidate}e{decimal}").parse::<f64>() {
        Ok(back) if back == x => candidate,
        _ => digits,
    }
}

/// Python 的 `round(x, places)`(places >= 0): 按 x 的精确值修约到小数点后 places 位, 正好一半时取偶数。
pub fn round_places(x: f64, places: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.places$}").parse().unwrap_or(x)
}

/// Python 的 `round(x)`: 修约到整数, 正好一半时取偶数。
pub fn round_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// Python 的 `a // b`(浮点数): 向下取整的商。和 `(a / b).floor()` 的差别在于商本该略小于一个整数、
/// 浮点除法却进到了那个整数的时候, 这里仍然给出小的那个。
pub fn floor_div(a: f64, b: f64) -> f64 {
    let mut rest = a % b;
    let mut div = (a - rest) / b;
    if rest != 0.0 && ((b < 0.0) != (rest < 0.0)) {
        rest += b;
        div -= 1.0;
    }
    let _ = rest;
    if div != 0.0 {
        let floor = div.floor();
        if div - floor > 0.5 {
            floor + 1.0
        } else {
            floor
        }
    } else {
        (0.0f64).copysign(a / b)
    }
}

/// Python 的 `str.isspace()` 认的空白: Unicode 的空白字符, 外加 \x1c ~ \x1f 这四个分隔符。
pub fn is_space(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

/// Python 的 `text.strip()`。
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Python 的 `" ".join(text.split())`: 两头的空白去掉, 中间连着的空白并成一个空格。
pub fn squeeze(text: &str) -> String {
    text.split(is_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Python 的 `text[:count]`: 按字符数截取。
pub fn head(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((position, _)) => &text[..position],
        None => text,
    }
}

/// Python(3.12 起)的 `sum(一串浮点数)`: 带补偿的求和(Neumaier), 比一个个直接相加准。
pub fn float_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut carry) = (0.0f64, 0.0f64);
    for x in values {
        let t = total + x;
        if total.abs() >= x.abs() {
            carry += (total - t) + x;
        } else {
            carry += (x - t) + total;
        }
        total = t;
    }
    if carry != 0.0 && carry.is_finite() {
        total += carry;
    }
    total
}

/// Python 的 `str(value)`: 把接口里的一个值当文字用(字符串原样, 数字按 Python 的写法)。
pub fn text_of(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(number) => number_text(number),
        Value::String(text) => text.clone(),
        Value::Array(items) => format!("[{}]", items.iter().map(repr).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => {
            let items: Vec<String> = map.iter().map(|(key, value)| format!("{}: {}", repr_str(key), repr(value))).collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

fn number_text(number: &serde_json::Number) -> String {
    if number.is_f64() {
        float_repr(number.as_f64().unwrap_or(f64::NAN))
    } else {
        number.to_string()
    }
}

/// Python 里 `value or ""` 再 `str()`: 空的(null、false、0、空串、空数组、空对象)一律当成空串。
pub fn text_or_empty(value: &Value) -> String {
    if truthy(value) {
        text_of(value)
    } else {
        String::new()
    }
}

/// Python 的真值判断。
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|x| x != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// JSON 的写法, 对应 Python 的 `json.dumps` 的几种参数组合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Json {
    /// 每层缩进几个空格; None 表示写成一行
    pub indent: Option<usize>,
    /// 写成一行时, 逗号和冒号后面要不要空格(Python 默认要; `separators=(",", ":")` 不要)
    pub spaced: bool,
    /// 非 ASCII 字符写成 \uXXXX(Python 默认这样; `ensure_ascii=False` 则原样输出)
    pub ascii: bool,
}

impl Json {
    /// `json.dumps(x, separators=(",", ":"), ensure_ascii=False)`
    pub const COMPACT: Json = Json { indent: None, spaced: false, ascii: false };
    /// `json.dumps(x, separators=(",", ":"))`
    pub const COMPACT_ASCII: Json = Json { indent: None, spaced: false, ascii: true };
    /// `json.dumps(x, ensure_ascii=False)`
    pub const SPACED: Json = Json { indent: None, spaced: true, ascii: false };
    /// `json.dumps(x)`
    pub const SPACED_ASCII: Json = Json { indent: None, spaced: true, ascii: true };
    /// `json.dumps(x, ensure_ascii=False, indent=2)`
    pub const PRETTY: Json = Json { indent: Some(2), spaced: true, ascii: false };
}

/// 和 Python 的 `json.dumps` 逐字符一致的输出(浮点数用 Python 的写法, 键的顺序就是放进去的顺序)。
pub fn dumps(value: &Value, style: Json) -> String {
    let mut out = String::new();
    dumps_into(&mut out, value, style);
    out
}

/// 同 [`dumps`], 只是接着往 `out` 后面写。
pub fn dumps_into(out: &mut String, value: &Value, style: Json) {
    write_json(out, value, style, 0);
}

fn write_json(out: &mut String, value: &Value, style: Json, depth: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => {
            use std::fmt::Write as _;
            if let Some(int) = number.as_i64() {
                let _ = write!(out, "{int}");
            } else if let Some(uint) = number.as_u64() {
                let _ = write!(out, "{uint}");
            } else {
                out.push_str(&number_text(number));
            }
        }
        Value::String(text) => write_json_string(out, text, style.ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (position, item) in items.iter().enumerate() {
                separate(out, style, depth + 1, position == 0);
                write_json(out, item, style, depth + 1);
            }
            close(out, style, depth);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (position, (key, item)) in map.iter().enumerate() {
                separate(out, style, depth + 1, position == 0);
                write_json_string(out, key, style.ascii);
                out.push_str(if style.spaced { ": " } else { ":" });
                write_json(out, item, style, depth + 1);
            }
            close(out, style, depth);
            out.push('}');
        }
    }
}

fn separate(out: &mut String, style: Json, depth: usize, first: bool) {
    match style.indent {
        Some(width) => {
            if !first {
                out.push(',');
            }
            out.push('\n');
            out.push_str(&" ".repeat(width * depth));
        }
        None if first => {}
        None => out.push_str(if style.spaced { ", " } else { "," }),
    }
}

fn close(out: &mut String, style: Json, depth: usize) {
    if let Some(width) = style.indent {
        out.push('\n');
        out.push_str(&" ".repeat(width * depth));
    }
}

fn write_json_string(out: &mut String, text: &str, ascii: bool) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch if ascii && !ch.is_ascii() => {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// Python 的 csv 模块写出来的一格: null 是空的, 数字和布尔值按 `str()` 的写法, 对象先写成 JSON。
pub fn csv_cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Array(_) | Value::Object(_) => dumps(value, Json::SPACED),
        Value::String(text) => inert_text(text),
        other => text_of(other),
    }
}

/// 表格软件(Excel、WPS、LibreOffice)会把 `=` `+` `-` `@` 开头(或者制表符、回车开头)的格子当成公式算。
/// 文字格子(昵称、市场标题这些别人能改的)这样开头的, 前面加一个 `'`, 让它只当文字; 本来就是个数(比如 `-12.5`)的不动。
/// 和网页上导出 CSV 的规矩一样(util.js 的 PB.csvCell, 有测试核对两边写出来一字不差)。
pub fn inert_text(text: &str) -> String {
    let risky = text.starts_with(['=', '+', '-', '@', '\t', '\r']);
    // 只认普通的十进制写法: inf、nan 这类 Rust 也能读成数的, 当文字
    let number = text.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-')) && text.parse::<f64>().is_ok();
    if risky && !number {
        format!("'{text}")
    } else {
        text.to_string()
    }
}

/// Python 的 `csv.writer`(默认的 excel 方言)写出来的一行, 带结尾的 `\r\n`:
/// 只有含逗号、引号、换行的格子才加引号, 里面的引号写两遍。
pub fn csv_line<S: AsRef<str>>(cells: &[S]) -> String {
    let mut out = String::new();
    for (position, cell) in cells.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        let cell = cell.as_ref();
        if cell.contains([',', '"', '\r', '\n']) || (cells.len() == 1 && cell.is_empty()) {
            out.push('"');
            out.push_str(&cell.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(cell);
        }
    }
    out.push_str("\r\n");
    out
}

/// 东亚宽字符(Unicode 的 East Asian Width 为 W 或 F)的码位范围, 取自 Unicode 15.1。
const WIDE: &[(u32, u32)] = &[
    (0x1100, 0x115f), (0x231a, 0x231b), (0x2329, 0x232a), (0x23e9, 0x23ec), (0x23f0, 0x23f0), (0x23f3, 0x23f3),
    (0x25fd, 0x25fe), (0x2614, 0x2615), (0x2648, 0x2653), (0x267f, 0x267f), (0x2693, 0x2693), (0x26a1, 0x26a1),
    (0x26aa, 0x26ab), (0x26bd, 0x26be), (0x26c4, 0x26c5), (0x26ce, 0x26ce), (0x26d4, 0x26d4), (0x26ea, 0x26ea),
    (0x26f2, 0x26f3), (0x26f5, 0x26f5), (0x26fa, 0x26fa), (0x26fd, 0x26fd), (0x2705, 0x2705), (0x270a, 0x270b),
    (0x2728, 0x2728), (0x274c, 0x274c), (0x274e, 0x274e), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797),
    (0x27b0, 0x27b0), (0x27bf, 0x27bf), (0x2b1b, 0x2b1c), (0x2b50, 0x2b50), (0x2b55, 0x2b55), (0x2e80, 0x2e99),
    (0x2e9b, 0x2ef3), (0x2f00, 0x2fd5), (0x2ff0, 0x303e), (0x3041, 0x3096), (0x3099, 0x30ff), (0x3105, 0x312f),
    (0x3131, 0x318e), (0x3190, 0x31e3), (0x31ef, 0x321e), (0x3220, 0x3247), (0x3250, 0x4dbf), (0x4e00, 0xa48c),
    (0xa490, 0xa4c6), (0xa960, 0xa97c), (0xac00, 0xd7a3), (0xf900, 0xfaff), (0xfe10, 0xfe19), (0xfe30, 0xfe52),
    (0xfe54, 0xfe66), (0xfe68, 0xfe6b), (0xff01, 0xff60), (0xffe0, 0xffe6), (0x16fe0, 0x16fe4), (0x16ff0, 0x16ff1),
    (0x17000, 0x187f7), (0x18800, 0x18cd5), (0x18d00, 0x18d08), (0x1aff0, 0x1aff3), (0x1aff5, 0x1affb), (0x1affd, 0x1affe),
    (0x1b000, 0x1b122), (0x1b132, 0x1b132), (0x1b150, 0x1b152), (0x1b155, 0x1b155), (0x1b164, 0x1b167), (0x1b170, 0x1b2fb),
    (0x1f004, 0x1f004), (0x1f0cf, 0x1f0cf), (0x1f18e, 0x1f18e), (0x1f191, 0x1f19a), (0x1f200, 0x1f202), (0x1f210, 0x1f23b),
    (0x1f240, 0x1f248), (0x1f250, 0x1f251), (0x1f260, 0x1f265), (0x1f300, 0x1f320), (0x1f32d, 0x1f335), (0x1f337, 0x1f37c),
    (0x1f37e, 0x1f393), (0x1f3a0, 0x1f3ca), (0x1f3cf, 0x1f3d3), (0x1f3e0, 0x1f3f0), (0x1f3f4, 0x1f3f4), (0x1f3f8, 0x1f43e),
    (0x1f440, 0x1f440), (0x1f442, 0x1f4fc), (0x1f4ff, 0x1f53d), (0x1f54b, 0x1f54e), (0x1f550, 0x1f567), (0x1f57a, 0x1f57a),
    (0x1f595, 0x1f596), (0x1f5a4, 0x1f5a4), (0x1f5fb, 0x1f64f), (0x1f680, 0x1f6c5), (0x1f6cc, 0x1f6cc), (0x1f6d0, 0x1f6d2),
    (0x1f6d5, 0x1f6d7), (0x1f6dc, 0x1f6df), (0x1f6eb, 0x1f6ec), (0x1f6f4, 0x1f6fc), (0x1f7e0, 0x1f7eb), (0x1f7f0, 0x1f7f0),
    (0x1f90c, 0x1f93a), (0x1f93c, 0x1f945), (0x1f947, 0x1f9ff), (0x1fa70, 0x1fa7c), (0x1fa80, 0x1fa88), (0x1fa90, 0x1fabd),
    (0x1fabf, 0x1fac5), (0x1face, 0x1fadb), (0x1fae0, 0x1fae8), (0x1faf0, 0x1faf8), (0x20000, 0x2fffd), (0x30000, 0x3fffd),
];

/// 终端里占两格的字符: 中日韩文字、全角符号、大部分表情符号。
pub fn is_wide(ch: char) -> bool {
    let code = ch as u32;
    WIDE.binary_search_by(|&(first, last)| {
        if last < code {
            std::cmp::Ordering::Less
        } else if first > code {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    })
    .is_ok()
}

/// 终端显示宽度: 宽字符占两格, 其余占一格。
pub fn display_width(text: &str) -> usize {
    text.chars().map(|ch| if is_wide(ch) { 2 } else { 1 }).sum()
}

/// Python 的 `repr(字符串)`: 报错的话里引用用户给的值时用。
pub fn repr_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            ch if (ch as u32) < 0x20 || (0x7f..0xa0).contains(&(ch as u32)) => {
                let _ = write!(out, "\\x{:02x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push(quote);
    out
}

/// Python 的 `repr(值)`: 字符串带引号, 其余和 `str()` 一样。
pub fn repr(value: &Value) -> String {
    match value {
        Value::String(text) => repr_str(text),
        other => text_of(other),
    }
}

/// Python 的 `int(值)`: 整数原样, 小数截掉小数部分, 字符串按十进制整数读; 其余读不出来。
pub fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => match number.as_i64() {
            Some(whole) => Some(whole),
            None => number.as_f64().filter(|x| x.is_finite() && x.abs() < 9.2e18).map(|x| x.trunc() as i64),
        },
        Value::String(text) => text.trim().parse::<i64>().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// Python 的 `int(文字)`: 两头的空白不算, 可以带正负号, 数字之间可以夹下划线。
/// 大到 64 位放不下的数截到两头(Python 里是任意大的整数, 反正都会被后面的范围检查拦下)。
pub fn parse_int(text: &str) -> Option<i64> {
    let text = strip(text);
    let (negative, digits) = match text.as_bytes().first()? {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    let bytes = digits.as_bytes();
    if !bytes.first()?.is_ascii_digit() || !bytes.last()?.is_ascii_digit() {
        return None;
    }
    let mut value: i64 = 0;
    let mut after_underscore = false;
    for &byte in bytes {
        match byte {
            b'_' if !after_underscore => after_underscore = true,
            b'0'..=b'9' => {
                after_underscore = false;
                value = value.saturating_mul(10).saturating_add(i64::from(byte - b'0'));
            }
            _ => return None,
        }
    }
    Some(if negative { -value } else { value })
}

/// Python 的 `float(文字)`: 两头的空白不算, 认 `1e5`、`.5`、`inf`、`nan` 这些写法, 数字之间可以夹下划线。
pub fn parse_float(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() || text.contains(|ch: char| ch.is_whitespace()) {
        return None;
    }
    if !text.contains('_') {
        return text.parse().ok();
    }
    let bytes = text.as_bytes();
    let between_digits = |position: usize| {
        position > 0
            && position + 1 < bytes.len()
            && bytes[position - 1].is_ascii_digit()
            && bytes[position + 1].is_ascii_digit()
    };
    if !(0..bytes.len()).all(|position| bytes[position] != b'_' || between_digits(position)) {
        return None;
    }
    text.replace('_', "").parse().ok()
}

/// Python 的 `float(值)`: 数字原样, 布尔值是 1 / 0, 字符串按数字读; 其余(包括 null)读不出来。
pub fn float_of(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::String(text) => parse_float(text),
        _ => None,
    }
}

/// Python 的 `a == b`(接口返回的两个值): 数字按大小比(1 和 1.0 相等, true 和 1 相等), 其余要类型和内容都一样。
pub fn equal(a: &Value, b: &Value) -> bool {
    fn number(value: &Value) -> Option<(Option<i128>, f64)> {
        match value {
            Value::Bool(flag) => Some((Some(i128::from(*flag)), f64::from(u8::from(*flag)))),
            Value::Number(number) => {
                let whole = number.as_i64().map(i128::from).or_else(|| number.as_u64().map(i128::from));
                Some((whole, number.as_f64().unwrap_or(f64::NAN)))
            }
            _ => None,
        }
    }
    match (number(a), number(b)) {
        (Some((Some(left), _)), Some((Some(right), _))) => return left == right,
        (Some((_, left)), Some((_, right))) => return left == right,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(left, right)| equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| right.get(key).is_some_and(|other| equal(value, other)))
        }
        _ => false,
    }
}

/// Python 的 `f"{n:,}"`: 整数每三位加一个逗号。
pub fn group_int(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let lead = digits.len() % 3;
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('-');
    }
    for (position, ch) in digits.chars().enumerate() {
        if position > 0 && position % 3 == lead {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 对齐输出一张表, 最后一行不带换行。`rows` 里的 `None` 是一条分隔线; `left` 里列出左对齐的列, 其余右对齐。
pub fn render_table(headers: &[&str], rows: &[Option<Vec<String>>], left: &[usize]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|cell| display_width(cell)).collect();
    for row in rows.iter().flatten() {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(display_width(cell));
        }
    }
    let line = |cells: &mut dyn Iterator<Item = &str>| -> String {
        let mut text = String::new();
        for (index, cell) in cells.enumerate() {
            if index > 0 {
                text.push_str("  ");
            }
            let gap = " ".repeat(widths[index] - display_width(cell));
            if left.contains(&index) {
                text.push_str(cell);
                text.push_str(&gap);
            } else {
                text.push_str(&gap);
                text.push_str(cell);
            }
        }
        text.trim_end().to_string()
    };
    let rule = widths.iter().map(|width| "-".repeat(*width)).collect::<Vec<_>>().join("  ");
    let mut out = vec![line(&mut headers.iter().copied()), rule.clone()];
    for row in rows {
        out.push(match row {
            Some(cells) => line(&mut cells.iter().map(String::as_str)),
            None => rule.clone(),
        });
    }
    out.join("\n")
}


#[cfg(test)]
#[path = "py_tests.rs"]
mod tests;
