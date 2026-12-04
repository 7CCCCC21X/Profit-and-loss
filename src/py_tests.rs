use serde_json::json;

use super::*;

fn from_bits(hex: &str) -> f64 {
    f64::from_bits(u64::from_str_radix(hex, 16).expect("位模式应当是十六进制"))
}

fn to_bits(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

/// 逐条核对一份对照数据(标准答案来自 Python)。
fn check_vectors(text: &str) -> usize {
    let mut checked = 0;
    for (number, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        let expected = *fields.last().unwrap();
        let actual = match fields[0] {
            "repr" => float_repr(from_bits(fields[1])),
            "round" => to_bits(round_places(from_bits(fields[1]), fields[2].parse().unwrap())),
            "rint" => round_int(from_bits(fields[1])).to_string(),
            "floordiv" => to_bits(floor_div(from_bits(fields[1]), from_bits(fields[2]))),
            other => panic!("第 {} 行: 不认识的运算 {other}", number + 1),
        };
        assert_eq!(actual, expected, "第 {} 行: {line}", number + 1);
        checked += 1;
    }
    checked
}

#[test]
fn floats_are_written_and_rounded_like_python() {
    assert_eq!(check_vectors(include_str!("testdata/float_vectors.tsv")), 1200);
}

/// 想多核对一些时: 用 Python 另外算一份大的对照数据(同样的格式), 把路径放进 FLOAT_VECTORS 再跑这个测试。
#[test]
fn extra_vectors_from_a_file_if_given() {
    if let Some(path) = std::env::var_os("FLOAT_VECTORS") {
        let text = std::fs::read_to_string(&path).expect("读不了 FLOAT_VECTORS 指向的文件");
        assert!(check_vectors(&text) > 0);
    }
}

#[test]
fn float_repr_switches_to_exponents_where_python_does() {
    let cases = [
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (1.0, "1.0"),
        (0.1, "0.1"),
        (1234.5, "1234.5"),
        (0.0001, "0.0001"),
        (0.00001, "1e-05"),
        (1.5e-7, "1.5e-07"),
        (1e15, "1000000000000000.0"),
        (1e16, "1e+16"),
        (1.2345678901234568e17, "1.2345678901234568e+17"),
        (1e100, "1e+100"),
        (-2.5e-300, "-2.5e-300"),
        (1796227200.123, "1796227200.123"),
        (f64::INFINITY, "inf"),
        (f64::NEG_INFINITY, "-inf"),
    ];
    for (value, expected) in cases {
        assert_eq!(float_repr(value), expected);
    }
    assert_eq!(float_repr(f64::NAN), "nan");
}

#[test]
fn float_repr_picks_the_even_digit_when_two_candidates_are_equally_close() {
    // 精确值是 249740395723565.625: 写成 ….62 和 ….63 都能读回来, Python 取偶数的那个
    assert_eq!(float_repr(f64::from_bits(0x42ec_6466_f257_65b4)), "249740395723565.62");
    assert_eq!(float_repr(-f64::from_bits(0x42ec_6466_f257_65b4)), "-249740395723565.62");
    assert_eq!(float_repr(9007199254740993.0), "9007199254740992.0");
    assert_eq!(float_repr(5e-324), "5e-324");
}

#[test]
fn rounding_takes_the_even_neighbour_on_exact_halves() {
    assert_eq!(round_places(0.125, 2), 0.12);
    assert_eq!(round_places(0.375, 2), 0.38);
    assert_eq!(round_places(2.675, 2), 2.67); // 2.675 存不精确, 实际略小于它
    assert_eq!(round_places(0.5, 0), 0.0);
    assert_eq!(round_places(1.5, 0), 2.0);
    assert_eq!(round_places(-0.00001, 4).to_bits(), (-0.0f64).to_bits());
    assert_eq!(round_int(0.5), 0);
    assert_eq!(round_int(1.5), 2);
    assert_eq!(round_int(2.5), 2);
    assert_eq!(round_int(-0.5), 0);
    assert_eq!(round_int(-1.5), -2);
    assert_eq!(round_int(299.7), 300);
}

#[test]
fn floor_division_never_overshoots() {
    assert_eq!(floor_div(0.3, 0.1), 2.0); // 0.3 / 0.1 = 2.9999999999999996
    assert_eq!(floor_div(1.0, 0.1), 9.0); // 浮点除法给的是 10.0
    assert_eq!(floor_div(-7.0, 2.0), -4.0);
    assert_eq!(floor_div(7.0, -2.0), -4.0);
    assert_eq!(floor_div(299.9, 300.0), 0.0);
    assert_eq!(floor_div(1500.0, 300.0), 5.0);
    assert_eq!(floor_div(-0.5, 300.0), -1.0);
}

#[test]
fn json_matches_python_dumps() {
    let data = json!({
        "name": "盈亏 \"A\"\n",
        "n": 3,
        "x": 1.0,
        "tiny": 0.00001,
        "big": 1e16,
        "neg": -0.5,
        "none": null,
        "yes": true,
        "list": [1, [2, 3.5], [], {}],
        "ctl": "\u{1}\u{8}\u{c}\t\u{7f}😀",
    });
    assert_eq!(
        dumps(&data, Json::COMPACT),
        "{\"name\":\"盈亏 \\\"A\\\"\\n\",\"n\":3,\"x\":1.0,\"tiny\":1e-05,\"big\":1e+16,\"neg\":-0.5,\"none\":null,\
         \"yes\":true,\"list\":[1,[2,3.5],[],{}],\"ctl\":\"\\u0001\\b\\f\\t\u{7f}😀\"}"
    );
    assert_eq!(
        dumps(&json!({"a": "é盈😀", "b": [1, 2]}), Json::SPACED_ASCII),
        "{\"a\": \"\\u00e9\\u76c8\\ud83d\\ude00\", \"b\": [1, 2]}"
    );
    assert_eq!(dumps(&json!({"error": "需要访问密码"}), Json::SPACED), "{\"error\": \"需要访问密码\"}");
    assert_eq!(dumps(&json!({"a": {"0x1": [1, 2]}}), Json::COMPACT_ASCII), "{\"a\":{\"0x1\":[1,2]}}");
    assert_eq!(
        dumps(&json!({"a": 1, "b": [1, {"c": null}], "d": [], "e": {}}), Json::PRETTY),
        "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    {\n      \"c\": null\n    }\n  ],\n  \"d\": [],\n  \"e\": {}\n}"
    );
    assert_eq!(dumps(&json!([]), Json::PRETTY), "[]");
}

#[test]
fn object_keys_stay_in_insertion_order() {
    let mut map = serde_json::Map::new();
    for key in ["z", "a", "m"] {
        map.insert(key.to_string(), json!(1));
    }
    assert_eq!(dumps(&Value::Object(map), Json::COMPACT), "{\"z\":1,\"a\":1,\"m\":1}");
    let parsed: Value = serde_json::from_str("{\"b\":1,\"a\":2}").unwrap();
    assert_eq!(dumps(&parsed, Json::COMPACT), "{\"b\":1,\"a\":2}");
}

#[test]
fn text_of_follows_python_str() {
    assert_eq!(text_of(&json!("abc")), "abc");
    assert_eq!(text_of(&json!(200)), "200");
    assert_eq!(text_of(&json!(1.5e18)), "1.5e+18");
    assert_eq!(text_of(&json!(true)), "True");
    assert_eq!(text_of(&Value::Null), "None");
    assert_eq!(text_or_empty(&Value::Null), "");
    assert_eq!(text_or_empty(&json!(0)), "");
    assert_eq!(text_or_empty(&json!("x")), "x");
    assert!(truthy(&json!([0])));
    assert!(!truthy(&json!({})));
    assert!(!truthy(&json!(0.0)));
}

#[test]
fn csv_quotes_only_when_needed() {
    assert_eq!(csv_line(&["a", "b c", "1.5"]), "a,b c,1.5\r\n");
    assert_eq!(csv_line(&["a,b", "say \"hi\"", "two\nlines", ""]), "\"a,b\",\"say \"\"hi\"\"\",\"two\nlines\",\r\n");
    assert_eq!(csv_line(&[""]), "\"\"\r\n");
    assert_eq!(csv_cell(&Value::Null), "");
    assert_eq!(csv_cell(&json!(true)), "True");
    assert_eq!(csv_cell(&json!(0.5)), "0.5");
    assert_eq!(csv_cell(&json!(12)), "12");
    assert_eq!(csv_cell(&json!({"Up": 1.5, "Down": 0.0})), "{\"Up\": 1.5, \"Down\": 0.0}");
    // 文字格子以 = + - @ 或者制表符、回车开头: 前面加 ', 表格软件不会当成公式算; 本来就是个数的不动(和网页导出的规矩一样)
    let cases = [
        ("=HYPERLINK(\"http://x\",\"点我\")", "'=HYPERLINK(\"http://x\",\"点我\")"),
        ("@SUM(A1)", "'@SUM(A1)"),
        ("-2+3+cmd|' /C calc'!A0", "'-2+3+cmd|' /C calc'!A0"),
        ("+A1", "'+A1"),
        ("\t=1", "'\t=1"),
        ("\r=1", "'\r=1"),
        ("-", "'-"),
        ("-inf", "'-inf"),
        ("+NaN", "'+NaN"),
        ("-0x1f", "'-0x1f"),
        ("-1+2", "'-1+2"), // 只由数字和正负号组成, 但不是一个数: 表格软件会算成 1
        ("-Infinity", "'-Infinity"),
        ("-12.5", "-12.5"),
        ("+1", "+1"),
        ("-1e-3", "-1e-3"),
        ("alice", "alice"),
        ("a=b", "a=b"),
        ("", ""),
    ];
    for (given, written) in cases {
        assert_eq!(csv_cell(&json!(given)), written, "{given:?}");
    }
    assert_eq!(csv_cell(&json!(-12.5)), "-12.5");
    // 加了 ' 以后照样按 CSV 的规矩加引号
    assert_eq!(csv_line(&[csv_cell(&json!("=1,2"))]), "\"'=1,2\"\r\n");
}

#[test]
fn chinese_and_fullwidth_characters_take_two_columns() {
    assert_eq!(display_width("abc"), 3);
    assert_eq!(display_width("净盈亏"), 6);
    assert_eq!(display_width("胜/负/平"), 8);
    assert_eq!(display_width("ＡＢ"), 4);
    assert_eq!(display_width("…"), 1);
    assert_eq!(display_width("é"), 1);
    assert_eq!(display_width("😀"), 2);
    assert_eq!(display_width("한글"), 4);
    assert!(!is_wide('─'));
}

#[test]
fn floats_are_read_like_python_float() {
    assert_eq!(parse_float(" 56909.465 "), Some(56909.465));
    assert_eq!(parse_float("1e3"), Some(1000.0));
    assert_eq!(parse_float(".5"), Some(0.5));
    assert_eq!(parse_float("-1."), Some(-1.0));
    assert_eq!(parse_float("1_000.5"), Some(1000.5));
    assert_eq!(parse_float("inf"), Some(f64::INFINITY));
    assert!(parse_float("NaN").is_some_and(f64::is_nan));
    for junk in ["", "  ", "abc", "1,5", "0x10", "1 2", "_1", "1_", "1__0", "1_.5", "1e"] {
        assert_eq!(parse_float(junk), None, "{junk:?}");
    }
    assert_eq!(float_of(&json!(3)), Some(3.0));
    assert_eq!(float_of(&json!("2.5")), Some(2.5));
    assert_eq!(float_of(&json!(true)), Some(1.0));
    assert_eq!(float_of(&json!(null)), None);
    assert_eq!(float_of(&json!([1])), None);
}

#[test]
fn values_compare_like_python() {
    assert!(equal(&json!(1), &json!(1.0)));
    assert!(equal(&json!(true), &json!(1)));
    assert!(equal(&json!(7), &json!(7)));
    assert!(!equal(&json!(7), &json!(8)));
    assert!(!equal(&json!("7"), &json!(7)));
    assert!(!equal(&json!(null), &json!(0)));
    assert!(equal(&json!(null), &json!(null)));
    assert!(equal(&json!("a"), &json!("a")));
    assert!(equal(&json!([1, "x"]), &json!([1.0, "x"])));
    assert!(equal(&json!({"a": 1, "b": 2}), &json!({"b": 2, "a": 1})));
    assert!(!equal(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
    assert!(equal(&json!(9007199254740993u64), &json!(9007199254740993u64)));
    assert!(!equal(&json!(9007199254740993u64), &json!(9007199254740992u64)));
}

#[test]
fn integers_get_thousands_separators() {
    assert_eq!(group_int(0), "0");
    assert_eq!(group_int(999), "999");
    assert_eq!(group_int(1000), "1,000");
    assert_eq!(group_int(1234567), "1,234,567");
    assert_eq!(group_int(-1234), "-1,234");
    assert_eq!(group_int(100000), "100,000");
}
