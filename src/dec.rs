//! 十进制数。金额和份额都用它算, 不用浮点数。
//!
//! 行为和 Python 的 `decimal.Decimal` 在四舍六入五成双的环境下逐位一致:
//! 每一步加减乘除的结果都修约到固定的有效数字位数(见 [`precision`]), 指数的取法、负零、
//! `str()` 和 `format()` 的写法也一样。
//! 这样从 Python 版本迁过来以后, 同样的成交算出来的每一个数都不会变。

use std::cell::Cell;
use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};
use std::sync::LazyLock;

use num_bigint::BigUint;
use num_integer::Integer;
use num_traits::{One, ToPrimitive, Zero};

/// 有效数字的位数(没有另外设置的线程都用它)。
pub const PREC: u64 = 60;

/// 后台线程用的位数。
///
/// 原先的 Python 版只在主线程把精度调到 60 位; 线程池、网页服务这些另开的线程用的是 decimal 模块
/// 默认的 28 位。排行榜的每一轮都是在线程池里算出来再存进缓存的, 所以要让重算出来的数与
/// 以前存下来的逐位一致, 这些线程就得照样用 28 位 —— 线程一开始调一次 [`set_precision`]。
pub const THREAD_PREC: u64 = 28;

thread_local! {
    static PRECISION: Cell<u64> = const { Cell::new(PREC) };
}

/// 当前线程每一步运算保留多少位有效数字。
pub fn precision() -> u64 {
    PRECISION.with(Cell::get)
}

/// 设定当前线程的有效数字位数(只影响这个线程此后的运算)。
pub fn set_precision(digits: u64) {
    PRECISION.with(|cell| cell.set(digits.max(1)));
}

/// 在 `digits` 位精度下执行 `f`, 结束后恢复原来的精度(测试用)。
#[cfg(test)]
pub fn with_precision<T>(digits: u64, f: impl FnOnce() -> T) -> T {
    struct Restore(u64);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_precision(self.0);
        }
    }
    let _restore = Restore(precision());
    set_precision(digits);
    f()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    /// 四舍六入五成双(运算时默认的修约方式)
    HalfEven,
    /// 四舍五入
    HalfUp,
}

/// 值 = (-1)^neg × coef × 10^exp。
#[derive(Clone, Debug)]
pub struct Dec {
    neg: bool,
    coef: BigUint,
    exp: i64,
}

static POW10: LazyLock<Vec<BigUint>> = LazyLock::new(|| {
    let mut table = Vec::with_capacity(321);
    let mut value = BigUint::one();
    for _ in 0..=320 {
        table.push(value.clone());
        value *= 10u32;
    }
    table
});

fn pow10(power: u64) -> BigUint {
    match POW10.get(power as usize) {
        Some(value) => value.clone(),
        None => num_traits::pow(BigUint::from(10u32), power as usize),
    }
}

fn with_pow10<T>(power: u64, f: impl FnOnce(&BigUint) -> T) -> T {
    match POW10.get(power as usize) {
        Some(value) => f(value),
        None => f(&pow10(power)),
    }
}

/// 十进制下有几位数字(0 算 1 位)。
fn digits_of(value: &BigUint) -> u64 {
    if value.is_zero() {
        return 1;
    }
    // 2^(bits-1) <= value < 2^bits; 1233/4096 略小于 log10(2), 所以 10^low <= value, 实际位数是 low+1 或 low+2
    let low = ((value.bits() - 1) * 1233) >> 12;
    if with_pow10(low + 1, |bound| value >= bound) {
        low + 2
    } else {
        low + 1
    }
}

/// 去掉末尾 `drop` 位数字, 返回 (留下的部分, 要不要进一)。
fn round_off(coef: &BigUint, drop: u64, rounding: Rounding) -> (BigUint, bool) {
    if drop == 0 {
        return (coef.clone(), false);
    }
    let (kept, rest) = with_pow10(drop, |unit| coef.div_rem(unit));
    if rest.is_zero() {
        return (kept, false);
    }
    let order = with_pow10(drop - 1, |unit| rest.cmp(&(unit * 5u32)));
    let up = match (rounding, order) {
        (_, Ordering::Greater) => true,
        (_, Ordering::Less) => false,
        (Rounding::HalfUp, Ordering::Equal) => true,
        (Rounding::HalfEven, Ordering::Equal) => kept.is_odd(),
    };
    (kept, up)
}

impl Dec {
    pub fn zero() -> Dec {
        Dec { neg: false, coef: BigUint::zero(), exp: 0 }
    }

    pub fn one() -> Dec {
        Dec { neg: false, coef: BigUint::one(), exp: 0 }
    }

    /// 10 的 `power` 次方(可以是负的), 写成系数 1、指数 power。
    pub fn pow10(power: i64) -> Dec {
        Dec { neg: false, coef: BigUint::one(), exp: power }
    }

    /// 和 Python 的 `Decimal(text)` 一样解析一个有限的十进制数; 写法不对(包括 NaN、Infinity)返回 None。
    /// 不修约: 多少位都原样留着, 参与运算时才修约。
    pub fn parse(text: &str) -> Option<Dec> {
        let text = text.trim();
        let (neg, rest) = match text.as_bytes().first()? {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        let (mantissa, exponent) = match rest.find(['e', 'E']) {
            Some(position) => (&rest[..position], Some(&rest[position + 1..])),
            None => (rest, None),
        };
        let (int_part, frac_part) = match mantissa.find('.') {
            Some(position) => (&mantissa[..position], &mantissa[position + 1..]),
            None => (mantissa, ""),
        };
        if int_part.is_empty() && frac_part.is_empty() {
            return None;
        }
        let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
        if !all_digits(int_part) || !all_digits(frac_part) {
            return None;
        }
        let mut exp: i64 = 0;
        if let Some(exponent) = exponent {
            let digits = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
            if digits.is_empty() || !all_digits(digits) || digits.len() > 9 {
                return None;
            }
            exp = exponent.parse().ok()?;
        }
        exp -= frac_part.len() as i64;
        let mut digits = String::with_capacity(int_part.len() + frac_part.len());
        digits.push_str(int_part);
        digits.push_str(frac_part);
        let coef = BigUint::parse_bytes(digits.as_bytes(), 10)?;
        Some(Dec { neg, coef, exp })
    }

    /// 18 位小数的 wei 字符串 -> `Dec`（与 `Dec::parse(text)? / 1e18` 逐位一致，纯整数路径避免大整数除法）。
    pub fn parse_wei(text: &str) -> Option<Dec> {
        let trimmed = text.trim();
        let (neg, rest) = match trimmed.as_bytes().first()? {
            b'-' => (true, &trimmed[1..]),
            b'+' => (false, &trimmed[1..]),
            _ => (false, trimmed),
        };
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            let stripped = rest.trim_start_matches('0');
            if stripped.is_empty() {
                return Some(Dec { neg, coef: BigUint::zero(), exp: 0 });
            }
            let prec = precision() as usize;
            if stripped.len() <= prec && stripped.len() <= 38 {
                let tz = stripped.bytes().rev().take_while(|&b| b == b'0').count().min(18);
                let core = &stripped[..stripped.len() - tz];
                let coef = if core.len() <= 19 {
                    BigUint::from(core.parse::<u64>().ok()?)
                } else {
                    BigUint::from(core.parse::<u128>().ok()?)
                };
                return Some(Dec { neg, coef, exp: tz as i64 - 18 });
            }
        }
        let parsed = Dec::parse(trimmed)?;
        let wei = Dec { neg: false, coef: BigUint::from(1_000_000_000_000_000_000u64), exp: 0 };
        parsed.checked_div(&wei)
    }

    pub fn is_zero(&self) -> bool {
        self.coef.is_zero()
    }

    /// 小于 0(负零不算)。
    pub fn is_negative(&self) -> bool {
        self.neg && !self.coef.is_zero()
    }

    /// 大于 0。
    pub fn is_positive(&self) -> bool {
        !self.neg && !self.coef.is_zero()
    }

    pub fn exponent(&self) -> i64 {
        self.exp
    }

    /// 修约到当前线程的有效数字位数(每次运算的最后一步)。
    fn fix(mut self) -> Dec {
        if self.coef.is_zero() {
            return self;
        }
        let prec = precision();
        let digits = digits_of(&self.coef);
        if digits > prec {
            let drop = digits - prec;
            let (mut kept, up) = round_off(&self.coef, drop, Rounding::HalfEven);
            self.exp += drop as i64;
            if up {
                kept += 1u32;
                if with_pow10(prec, |bound| &kept == bound) {
                    kept = pow10(prec - 1); // 进位后多出一位: 去掉末尾的 0
                    self.exp += 1;
                }
            }
            self.coef = kept;
        }
        self
    }

    /// 把指数改成 `exp`: 位数不够补 0, 多出来的按 `rounding` 修约。
    fn rescale(&self, exp: i64, rounding: Rounding) -> Dec {
        if self.coef.is_zero() {
            return Dec { neg: self.neg, coef: BigUint::zero(), exp };
        }
        if self.exp >= exp {
            let coef = with_pow10((self.exp - exp) as u64, |unit| &self.coef * unit);
            return Dec { neg: self.neg, coef, exp };
        }
        let drop = (exp - self.exp) as u64;
        if drop > digits_of(&self.coef) {
            return Dec { neg: self.neg, coef: BigUint::zero(), exp }; // 比最小单位的一半还小得多
        }
        let (mut kept, up) = round_off(&self.coef, drop, rounding);
        if up {
            kept += 1u32;
        }
        Dec { neg: self.neg, coef: kept, exp }
    }

    /// Python 的 `value.quantize(Decimal(1).scaleb(exp), rounding)`: 修约到 10^exp 这一位。
    pub fn quantize(&self, exp: i64, rounding: Rounding) -> Dec {
        self.rescale(exp, rounding).fix()
    }

    /// Python 的 `round(value, places)`: 修约到小数点后 places 位(五成双)。
    pub fn round_dp(&self, places: i64) -> Dec {
        self.quantize(-places, Rounding::HalfEven)
    }

    /// Python 的 `value.to_integral_value(rounding)`。
    pub fn to_integral(&self, rounding: Rounding) -> Dec {
        if self.exp >= 0 {
            self.clone()
        } else {
            self.rescale(0, rounding)
        }
    }

    /// Python 的 `int(value)`: 去掉小数部分; 放不进 i64 时返回 None。
    pub fn to_i64(&self) -> Option<i64> {
        let magnitude = if self.exp >= 0 {
            with_pow10(self.exp as u64, |unit| &self.coef * unit)
        } else {
            let drop = (-self.exp) as u64;
            if drop > digits_of(&self.coef) {
                BigUint::zero()
            } else {
                with_pow10(drop, |unit| &self.coef / unit)
            }
        };
        let value = magnitude.to_i128()?;
        i64::try_from(if self.neg { -value } else { value }).ok()
    }

    /// Python 的 `float(value)`: 最接近的双精度数。
    pub fn to_f64(&self) -> f64 {
        let text = format!("{}{}e{}", if self.neg { "-" } else { "" }, self.coef, self.exp);
        text.parse().unwrap_or(f64::NAN)
    }

    pub fn abs(&self) -> Dec {
        Dec { neg: false, coef: self.coef.clone(), exp: self.exp }.fix()
    }

    /// 两个数里小的那个(一样大时取前一个, 和 Python 的 `min(a, b)` 一样)。
    pub fn min(self, other: Dec) -> Dec {
        if other < self {
            other
        } else {
            self
        }
    }

    /// Python 的 `sum(values, Decimal(0))`: 从 0 开始按顺序一个个加。
    pub fn sum<'a>(values: impl IntoIterator<Item = &'a Dec>) -> Dec {
        let mut total = Dec::zero();
        for value in values {
            total = &total + value;
        }
        total
    }

    /// Python 的 `format(value, f".{places}f")`: 定点写法, 修约(五成双)到小数点后 places 位。
    /// `plus`: 正数前面加 "+"(格式里的 `+`); `grouping`: 整数部分每三位加逗号(格式里的 `,`)。
    pub fn format_fixed(&self, places: u32, plus: bool, grouping: bool) -> String {
        let mut value = self.rescale(-(places as i64), Rounding::HalfEven);
        if value.coef.is_zero() && value.exp > 0 {
            value.exp = 0;
        }
        let digits = value.coef.to_string();
        let left = digits.len() as i64 + value.exp;
        let (int_part, frac_part) = if left < 0 {
            ("0".to_string(), format!("{}{}", "0".repeat((-left) as usize), digits))
        } else if left as usize > digits.len() {
            (format!("{}{}", digits, "0".repeat(left as usize - digits.len())), String::new())
        } else {
            let (int_part, frac_part) = digits.split_at(left as usize);
            (if int_part.is_empty() { "0".to_string() } else { int_part.to_string() }, frac_part.to_string())
        };
        let mut out = String::with_capacity(int_part.len() * 4 / 3 + frac_part.len() + 3);
        if value.neg {
            out.push('-');
        } else if plus {
            out.push('+');
        }
        if grouping {
            let lead = int_part.len() % 3;
            for (position, ch) in int_part.chars().enumerate() {
                if position > 0 && position % 3 == lead {
                    out.push(',');
                }
                out.push(ch);
            }
        } else {
            out.push_str(&int_part);
        }
        if !frac_part.is_empty() {
            out.push('.');
            out.push_str(&frac_part);
        }
        out
    }

    fn add_impl(&self, other: &Dec) -> Dec {
        let prec = precision() as i64;
        let exp = self.exp.min(other.exp);
        match (self.coef.is_zero(), other.coef.is_zero()) {
            (true, true) => return Dec { neg: self.neg && other.neg, coef: BigUint::zero(), exp },
            (true, false) => {
                let exp = exp.max(other.exp - prec - 1);
                return other.rescale(exp, Rounding::HalfEven).fix();
            }
            (false, true) => {
                let exp = exp.max(self.exp - prec - 1);
                return self.rescale(exp, Rounding::HalfEven).fix();
            }
            (false, false) => {}
        }
        // 对齐指数。两个数相差太远时, 小的那个对结果的影响只剩"往哪边修约", 换成一个够小的数就行, 免得补出一长串 0
        let (high, low) = if self.exp < other.exp { (other, self) } else { (self, other) };
        let high_len = digits_of(&high.coef) as i64;
        let low_len = digits_of(&low.coef) as i64;
        let floor = high.exp + (-1).min(high_len - prec - 2);
        let (low_coef, low_exp) = if low_len + low.exp - 1 < floor {
            (BigUint::one(), floor)
        } else {
            (low.coef.clone(), low.exp)
        };
        let high_coef = with_pow10((high.exp - low_exp) as u64, |unit| &high.coef * unit);
        let (neg, coef) = if high.neg == low.neg {
            (high.neg, high_coef + low_coef)
        } else {
            match high_coef.cmp(&low_coef) {
                Ordering::Equal => return Dec { neg: false, coef: BigUint::zero(), exp },
                Ordering::Greater => (high.neg, high_coef - low_coef),
                Ordering::Less => (low.neg, low_coef - high_coef),
            }
        };
        Dec { neg, coef, exp: low_exp }.fix()
    }

    fn negated(&self) -> Dec {
        Dec { neg: !self.neg, coef: self.coef.clone(), exp: self.exp }
    }

    fn mul_impl(&self, other: &Dec) -> Dec {
        Dec { neg: self.neg != other.neg, coef: &self.coef * &other.coef, exp: self.exp + other.exp }.fix()
    }

    /// 除法; 除数是 0 时返回 None。
    pub fn checked_div(&self, other: &Dec) -> Option<Dec> {
        if other.coef.is_zero() {
            return None;
        }
        let neg = self.neg != other.neg;
        if self.coef.is_zero() {
            return Some(Dec { neg, coef: BigUint::zero(), exp: self.exp - other.exp });
        }
        let shift = digits_of(&other.coef) as i64 - digits_of(&self.coef) as i64 + precision() as i64 + 1;
        let mut exp = self.exp - other.exp - shift;
        let (mut coef, rest) = if shift >= 0 {
            with_pow10(shift as u64, |unit| (&self.coef * unit).div_rem(&other.coef))
        } else {
            with_pow10((-shift) as u64, |unit| self.coef.div_rem(&(&other.coef * unit)))
        };
        if !rest.is_zero() {
            // 除不尽: 末位是 0 或 5 时加 1, 后面修约才不会把它当成"正好一半"
            if (&coef % 5u32).is_zero() {
                coef += 1u32;
            }
        } else {
            // 除得尽: 指数尽量靠近 被除数的指数 - 除数的指数
            let ideal = self.exp - other.exp;
            while exp < ideal {
                let (quotient, digit) = coef.div_rem(&BigUint::from(10u32));
                if !digit.is_zero() {
                    break;
                }
                coef = quotient;
                exp += 1;
            }
        }
        Some(Dec { neg, coef, exp }.fix())
    }

    fn compare(&self, other: &Dec) -> Ordering {
        match (self.coef.is_zero(), other.coef.is_zero()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return if other.neg { Ordering::Greater } else { Ordering::Less },
            (false, true) => return if self.neg { Ordering::Less } else { Ordering::Greater },
            (false, false) => {}
        }
        if self.neg != other.neg {
            return if self.neg { Ordering::Less } else { Ordering::Greater };
        }
        let left = digits_of(&self.coef) as i64 + self.exp;
        let right = digits_of(&other.coef) as i64 + other.exp;
        let magnitude = left.cmp(&right).then_with(|| {
            if self.exp >= other.exp {
                with_pow10((self.exp - other.exp) as u64, |unit| (&self.coef * unit).cmp(&other.coef))
            } else {
                with_pow10((other.exp - self.exp) as u64, |unit| self.coef.cmp(&(&other.coef * unit)))
            }
        });
        if self.neg {
            magnitude.reverse()
        } else {
            magnitude
        }
    }
}

impl From<i64> for Dec {
    fn from(value: i64) -> Dec {
        Dec { neg: value < 0, coef: BigUint::from(value.unsigned_abs()), exp: 0 }
    }
}

impl From<u64> for Dec {
    fn from(value: u64) -> Dec {
        Dec { neg: false, coef: BigUint::from(value), exp: 0 }
    }
}

impl From<i32> for Dec {
    fn from(value: i32) -> Dec {
        Dec::from(value as i64)
    }
}

impl From<u32> for Dec {
    fn from(value: u32) -> Dec {
        Dec::from(value as u64)
    }
}

impl From<usize> for Dec {
    fn from(value: usize) -> Dec {
        Dec::from(value as u64)
    }
}

impl PartialEq for Dec {
    fn eq(&self, other: &Dec) -> bool {
        self.compare(other) == Ordering::Equal
    }
}

impl Eq for Dec {}

impl PartialOrd for Dec {
    fn partial_cmp(&self, other: &Dec) -> Option<Ordering> {
        Some(self.compare(other))
    }
}

impl Ord for Dec {
    fn cmp(&self, other: &Dec) -> Ordering {
        self.compare(other)
    }
}

impl Default for Dec {
    fn default() -> Dec {
        Dec::zero()
    }
}

macro_rules! binary_op {
    ($trait:ident, $method:ident, |$left:ident, $right:ident| $body:expr) => {
        impl $trait<&Dec> for &Dec {
            type Output = Dec;
            fn $method(self, other: &Dec) -> Dec {
                let ($left, $right) = (self, other);
                $body
            }
        }
        impl $trait<Dec> for Dec {
            type Output = Dec;
            fn $method(self, other: Dec) -> Dec {
                $trait::$method(&self, &other)
            }
        }
        impl $trait<&Dec> for Dec {
            type Output = Dec;
            fn $method(self, other: &Dec) -> Dec {
                $trait::$method(&self, other)
            }
        }
        impl $trait<Dec> for &Dec {
            type Output = Dec;
            fn $method(self, other: Dec) -> Dec {
                $trait::$method(self, &other)
            }
        }
    };
}

binary_op!(Add, add, |left, right| left.add_impl(right));
binary_op!(Sub, sub, |left, right| left.add_impl(&right.negated()));
binary_op!(Mul, mul, |left, right| left.mul_impl(right));
binary_op!(Div, div, |left, right| left.checked_div(right).expect("除数不能是 0"));

impl AddAssign<&Dec> for Dec {
    fn add_assign(&mut self, other: &Dec) {
        *self = self.add_impl(other);
    }
}

impl AddAssign<Dec> for Dec {
    fn add_assign(&mut self, other: Dec) {
        *self = self.add_impl(&other);
    }
}

impl SubAssign<&Dec> for Dec {
    fn sub_assign(&mut self, other: &Dec) {
        *self = self.add_impl(&other.negated());
    }
}

impl SubAssign<Dec> for Dec {
    fn sub_assign(&mut self, other: Dec) {
        *self = self.add_impl(&other.negated());
    }
}

impl Neg for &Dec {
    type Output = Dec;
    fn neg(self) -> Dec {
        // 0 取负还是正的 0
        Dec { neg: !self.neg && !self.coef.is_zero(), coef: self.coef.clone(), exp: self.exp }.fix()
    }
}

impl Neg for Dec {
    type Output = Dec;
    fn neg(self) -> Dec {
        -&self
    }
}

/// 和 Python 的 `str(value)` 写法一样。
impl fmt::Display for Dec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.coef.to_string();
        let left = self.exp + digits.len() as i64;
        let dot = if self.exp <= 0 && left > -6 { left } else { 1 };
        if self.neg {
            f.write_str("-")?;
        }
        if dot <= 0 {
            write!(f, "0.{}{}", "0".repeat((-dot) as usize), digits)?;
        } else if dot as usize >= digits.len() {
            write!(f, "{}{}", digits, "0".repeat(dot as usize - digits.len()))?;
        } else {
            write!(f, "{}.{}", &digits[..dot as usize], &digits[dot as usize..])?;
        }
        if left != dot {
            write!(f, "E{:+}", left - dot)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "dec_tests.rs"]
mod tests;
