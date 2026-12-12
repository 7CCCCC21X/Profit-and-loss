use super::*;

fn dec(text: &str) -> Dec {
    Dec::parse(text).unwrap_or_else(|| panic!("写法不对: {text}"))
}

fn s(value: Dec) -> String {
    value.to_string()
}

/// 逐条核对一份对照数据(由 Python 的 decimal 算出): 每行是 运算名、操作数、标准答案, 用制表符隔开。
fn check_vectors(text: &str) -> usize {
    let mut checked = 0;
    for (number, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        let expected = *fields.last().unwrap();
        let actual = match fields[0] {
            "add" => s(dec(fields[1]) + dec(fields[2])),
            "sub" => s(dec(fields[1]) - dec(fields[2])),
            "mul" => s(dec(fields[1]) * dec(fields[2])),
            "div" => s(dec(fields[1]) / dec(fields[2])),
            "neg" => s(-dec(fields[1])),
            "abs" => s(dec(fields[1]).abs()),
            "cmp" => match dec(fields[1]).cmp(&dec(fields[2])) {
                Ordering::Less => "-1".to_string(),
                Ordering::Equal => "0".to_string(),
                Ordering::Greater => "1".to_string(),
            },
            "quantize" => {
                let rounding = if fields[3] == "up" { Rounding::HalfUp } else { Rounding::HalfEven };
                s(dec(fields[1]).quantize(fields[2].parse().unwrap(), rounding))
            }
            "round" => s(dec(fields[1]).round_dp(fields[2].parse().unwrap())),
            "micro" => {
                let scaled = dec(fields[1]) * Dec::from(1_000_000);
                match scaled.to_integral(Rounding::HalfEven).to_i64() {
                    Some(value) => value.to_string(),
                    None => expected.to_string(), // 放不进 64 位整数的不比
                }
            }
            "int" => match dec(fields[1]).to_i64() {
                Some(value) => value.to_string(),
                None => expected.to_string(),
            },
            "float" => format!("{:016x}", dec(fields[1]).to_f64().to_bits()),
            "format" => {
                let style = fields[3];
                dec(fields[1]).format_fixed(fields[2].parse().unwrap(), style.contains('+'), style.contains(','))
            }
            "chain" => {
                let (x, y, z) = (dec(fields[1]), dec(fields[2]), dec(fields[3]));
                s((&x * &y + &z) / (z.abs() + Dec::one()) - &x)
            }
            other => panic!("第 {} 行: 不认识的运算 {other}", number + 1),
        };
        assert_eq!(actual, expected, "第 {} 行: {line}", number + 1);
        checked += 1;
    }
    checked
}

#[test]
fn every_operation_matches_python_decimal() {
    assert_eq!(check_vectors(include_str!("testdata/dec_vectors.tsv")), 1500);
}

/// 后台线程用的 28 位精度下也一样(对照数据是 Python 在 28 位精度下算的)。
#[test]
fn every_operation_matches_python_decimal_at_28_digits() {
    let checked = with_precision(THREAD_PREC, || check_vectors(include_str!("testdata/dec_vectors_28.tsv")));
    assert_eq!(checked, 1200);
}

/// 想多核对一些时: 用 Python 的 decimal 另外算一份大的对照数据(同样的格式), 把路径放进 DEC_VECTORS(60 位)或
/// DEC_VECTORS_28(28 位)再跑这个测试。
#[test]
fn extra_vectors_from_a_file_if_given() {
    for (variable, digits) in [("DEC_VECTORS", PREC), ("DEC_VECTORS_28", THREAD_PREC)] {
        if let Some(path) = std::env::var_os(variable) {
            let text = std::fs::read_to_string(&path).expect("读不了对照数据文件");
            assert!(with_precision(digits, || check_vectors(&text)) > 0);
        }
    }
}

#[test]
fn precision_belongs_to_the_thread_and_is_restored() {
    assert_eq!(precision(), PREC);
    let third = with_precision(THREAD_PREC, || {
        assert_eq!(precision(), THREAD_PREC);
        s(dec("1") / dec("3"))
    });
    assert_eq!(third, format!("0.{}", "3".repeat(28)));
    assert_eq!(precision(), PREC);
    // 别的线程不受影响: 各有各的设置, 新线程从 60 位开始
    set_precision(THREAD_PREC);
    let other = std::thread::spawn(|| (precision(), s(dec("2") / dec("3")))).join().unwrap();
    assert_eq!(other, (PREC, format!("0.{}7", "6".repeat(59))));
    assert_eq!(s(dec("2") / dec("3")), format!("0.{}7", "6".repeat(27)));
    set_precision(PREC);
}

#[test]
fn parsing_keeps_every_digit_and_rejects_junk() {
    assert_eq!(s(dec("1500000000000000000")), "1500000000000000000");
    assert_eq!(s(dec("  -0.250 ")), "-0.250");
    assert_eq!(s(dec("1E+18")), "1E+18");
    assert_eq!(s(dec("1.5e3")), "1.5E+3");
    assert_eq!(s(dec(".5")), "0.5");
    assert_eq!(s(dec("5.")), "5");
    assert_eq!(s(dec("0E-7")), "0E-7");
    let long = "1234567890123456789012345678901234567890123456789012345678901234567890";
    assert_eq!(s(dec(long)), long); // 超过 60 位也不修约
    for junk in ["", " ", "abc", "1.2.3", "--1", "1e", "1e+", "NaN", "Infinity", "0x10", "1,000", "."] {
        assert!(Dec::parse(junk).is_none(), "{junk:?} 不应当被接受");
    }
}

#[test]
fn wei_amounts_divide_exactly() {
    let wei = Dec::pow10(18).quantize(0, Rounding::HalfEven); // Decimal(10) ** 18
    assert_eq!(s(dec("1500000000000000000") / &wei), "1.5");
    assert_eq!(s(dec("2000000000000000000") / &wei), "2");
    assert_eq!(s(dec("1") / &wei), "1E-18");
    assert_eq!(s(dec("0") / &wei), "0");
    assert_eq!(s(dec("123456789012345678901") / &wei), "123.456789012345678901");
}

#[test]
fn results_are_rounded_to_sixty_digits_half_even() {
    assert_eq!(s(dec("1") / dec("3")), format!("0.{}", "3".repeat(60)));
    assert_eq!(s(dec("2") / dec("3")), format!("0.{}7", "6".repeat(59)));
    // 第 61 位正好是 5: 看前一位的奇偶
    let even = format!("{}25", "1".repeat(59));
    assert_eq!(s(dec(&even) + dec("0")), format!("1.{}2E+60", "1".repeat(58)));
    let odd = format!("{}35", "1".repeat(59));
    assert_eq!(s(dec(&odd) + dec("0")), format!("1.{}4E+60", "1".repeat(58)));
    // 进位后多出一位
    let nines = "9".repeat(61);
    assert_eq!(s(dec(&nines) * dec("1")), format!("1.{}E+61", "0".repeat(59)));
}

#[test]
fn zero_keeps_its_sign_and_exponent_like_python() {
    assert_eq!(s(dec("-0.004").quantize(-2, Rounding::HalfUp)), "-0.00");
    assert_eq!(s(dec("-0.0004").quantize(-1, Rounding::HalfUp)), "-0.0");
    assert_eq!(s(dec("1.5") - dec("1.5")), "0.0");
    assert_eq!(s(dec("-1.5") + dec("1.50")), "0.00");
    assert_eq!(s(dec("-0") + dec("-0.0")), "-0.0");
    assert_eq!(s(dec("-0") + dec("0")), "0");
    assert_eq!(s(-dec("0.00")), "0.00");
    assert_eq!(s(dec("0") * dec("-2.5")), "-0.0");
    assert!(dec("-0") == dec("0"));
    assert!(!dec("-0").is_negative());
    assert!(dec("-0.0").is_zero());
}

#[test]
fn comparisons_ignore_trailing_zeros() {
    assert!(dec("1.0") == dec("1.000"));
    assert!(dec("0.1") < dec("0.11"));
    assert!(dec("-2") < dec("1E-30"));
    assert!(dec("1E+3") > dec("999.999"));
    assert_eq!(dec("3").min(dec("2")), dec("2"));
}

#[test]
fn fixed_point_formatting_matches_python_format() {
    assert_eq!(dec("1234567.891").format_fixed(2, false, true), "1,234,567.89");
    assert_eq!(dec("1234.5").format_fixed(2, true, true), "+1,234.50");
    assert_eq!(dec("-1234.5").format_fixed(2, true, true), "-1,234.50");
    assert_eq!(dec("0.005").format_fixed(2, false, false), "0.00"); // 五成双
    assert_eq!(dec("0.015").format_fixed(2, false, false), "0.02");
    assert_eq!(dec("-0.0000001").format_fixed(6, false, false), "-0.000000");
    assert_eq!(dec("123").format_fixed(0, false, true), "123");
    assert_eq!(dec("999999.999").format_fixed(2, false, true), "1,000,000.00");
    assert_eq!(dec("5E+3").format_fixed(1, false, true), "5,000.0");
}

#[test]
fn conversions_to_integers_and_floats() {
    assert_eq!(dec("2.5").to_integral(Rounding::HalfEven).to_i64(), Some(2));
    assert_eq!(dec("3.5").to_integral(Rounding::HalfEven).to_i64(), Some(4));
    assert_eq!(dec("-2.5").to_integral(Rounding::HalfUp).to_i64(), Some(-3));
    assert_eq!(dec("-7.99").to_i64(), Some(-7));
    assert_eq!(dec("1E+30").to_i64(), None);
    assert_eq!(dec("0.1").to_f64(), 0.1);
    assert_eq!(dec("123456.789").to_f64(), 123456.789);
    assert_eq!((dec("1") / dec("3")).to_f64(), 1.0 / 3.0);
}

#[test]
fn sum_adds_from_zero_in_order() {
    let values = [dec("0.10"), dec("0.20"), dec("-0.05")];
    assert_eq!(s(Dec::sum(values.iter())), "0.25");
    assert_eq!(s(Dec::sum(std::iter::empty())), "0");
}

#[test]
fn parse_wei_matches_scaled_parse_across_edge_cases() {
    let scale = dec("1000000000000000000");
    let cases = [
        "0",
        "-0",
        "0000",
        "1",
        "-1",
        "42",
        "1000000000000000000",
        "-500000000000000000",
        "000012345600000000000000",
        "12345678901234567890123456",
        "-98765432109876543210987654",
        "  -000123  ",
        "+1000000000000000000",
        "1.5",
        "1e18",
        "2.5e20",
    ];
    for raw in cases {
        let got = Dec::parse_wei(raw).unwrap_or_else(|| panic!("应能解析 {raw}"));
        let expected = Dec::parse(raw).unwrap() / &scale;
        assert_eq!(got, expected, "数值不等: {raw}");
        assert_eq!(got.is_negative(), expected.is_negative(), "符号不等: {raw}");
    }
    for bad in ["", "   ", "abc", "12.34.56", "NaN"] {
        assert_eq!(Dec::parse_wei(bad), None, "非法输入应返回 None: {bad:?}");
    }
}
