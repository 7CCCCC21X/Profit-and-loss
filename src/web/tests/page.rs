//! 页面自己的脚本和服务这一头要对得上: 页面里自带的解压代码要能读出这边压缩的数据(快照靠它),
//! 页面解析出来的"是不是 API 用户"服务原样收得下, 订单簿的换算和买入估算也在这里过一遍。
//!
//! 不开浏览器, 用 node 只加载页面的工具函数和数据层; 机器上没有 node 时这几项跳过。

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use base64::Engine as _;
use serde_json::{json, Value};

use super::support::*;
use crate::web::flags::ApiUsers;
use crate::web::snapshot::pack;

/// 页面的一个脚本文件, 写成 JS 里的字符串。
fn script_file(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("js").join(name);
    assert!(path.is_file(), "找不到页面脚本 {}", path.display());
    Value::from(path.to_string_lossy().into_owned()).to_string()
}

/// 用 node 执行一段脚本: `payload` 从标准输入给它, 它往标准输出写一个 JSON。没有 node 时返回 None。
fn run_node(script: &str, payload: &Value) -> Option<Value> {
    let spawned = Command::new("node").args(["-e", script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(problem) if problem.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("这台机器上没有 node, 跳过页面脚本的测试");
            return None;
        }
        Err(problem) => panic!("启动 node 失败: {problem}"),
    };
    let mut stdin = child.stdin.take().unwrap();
    let input = payload.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes())); // 边写边读, 数据大了也不会互相等
    let output = child.wait_with_output().unwrap();
    let _ = writer.join();
    let complaint = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}", complaint.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect::<String>());
    Some(serde_json::from_slice(&output.stdout).unwrap_or_else(|problem| panic!("node 的输出不是 JSON: {problem}")))
}

/// 只加载页面的工具函数和数据层, 再执行 `body`(用 input 取输入, 用 output(...) 交结果)。
fn page(body: &str) -> String {
    let mut script = String::from("global.window = global;");
    for name in ["util.js", "data.js"] {
        script.push_str(&format!("require({});", script_file(name)));
    }
    script.push_str("const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));");
    script.push_str("const output = (value) => process.stdout.write(JSON.stringify(value));");
    script.push_str(body);
    script
}

/// 固定种子的伪随机数(测试数据每次都一样)。
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }
}

#[test]
fn snapshot_data_can_be_unpacked_in_the_page() {
    let mut dice = Dice(7);
    let rows: Vec<Value> = (0..6000)
        .map(|_| {
            let address = format!("{:016x}{:016x}{:08x}", dice.next(), dice.next(), dice.next() as u32);
            let amount = (dice.next() % 2_000_000_000_001) as i64 - 1_000_000_000_000;
            json!([address, amount, dice.next() % 2 == 0, null])
        })
        .collect();
    let noise: Vec<u8> = (0..90000).map(|_| dice.next() as u8).collect();
    let incompressible = base64::engine::general_purpose::STANDARD.encode(noise);
    let samples = vec![
        json!({"empty": []}),
        json!("只有一个字符串"),
        json!({"text": "盈亏看板 ".repeat(300), "numbers": (0..2000).collect::<Vec<i64>>()}),
        Value::Array(rows),
        json!({"blob": incompressible}),
    ];
    let mut packed: Vec<String> = samples.iter().map(pack).collect();
    // 不压缩的块
    let mut plain = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    plain.write_all(samples[1].to_string().as_bytes()).unwrap();
    packed.push(base64::engine::general_purpose::STANDARD.encode(plain.finish().unwrap()));

    let script = format!(
        "global.window = global;require({});const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));\
         process.stdout.write(JSON.stringify(input.map((text) => window.PB.unpack(text))));",
        script_file("inflate.js")
    );
    let Some(found) = run_node(&script, &json!(packed)) else {
        return;
    };
    let mut expected = samples.clone();
    expected.push(samples[1].clone());
    let found = found.as_array().cloned().unwrap_or_default();
    assert_eq!(found.len(), expected.len());
    for (position, (found, expected)) in found.iter().zip(&expected).enumerate() {
        assert!(found == expected, "第 {position} 份数据解出来不一样");
    }
}

#[test]
fn api_user_results_can_be_imported_in_several_shapes() {
    let profile = "https://predict.fun/profile/";
    let csv = [
        "\"地址\",\"用户名\",\"API用户\",\"主页链接\",\"错误信息\"".to_string(),
        format!("\"{ME}\",\"阿猫\",\"是\",\"{profile}{ME}\",\"\""),
        format!("\"{ME2}\",\"\",\"否\",\"{profile}{ME2}\",\"\""),
        format!("\"{OTHER}\",\"\",\"未找到\",\"\",\"\""),
        format!("\"{OTHER2}\",\"\",\"错误\",\"\",\"HTTP 500\""),
        format!("\"{STRANGER}\",\"名字里有,逗号 和 \"\"引号\"\"\",\"是\",\"\",\"\""),
        "\"不是地址\",\"\",\"是\",\"\",\"\"".to_string(),
    ];
    let lines = [format!("{ME} 是"), format!("{ME2},否"), format!("{OTHER}\tno"), format!("'{OTHER2} yes"), String::new(), "随手写的一行".into(), STRANGER.into()];
    let texts = json!({
        // predict.fun 页面上那个批量查询脚本导出的 CSV: 带 BOM, 每一格都加了引号
        "csv": format!("\u{feff}{}\r\n", csv.join("\r\n")),
        "english": format!("address,isApiUser\n{ME},true\n{ME2},false\n"),
        "lines": lines.join("\n"),
        "object": json!({ME: true, ME2: false, OTHER: null, OTHER2: "是", "0x12": true, STRANGER: "也许"}).to_string(),
        "array": json!([{"address": ME, "isApiUser": true}, {"地址": ME2, "API用户": "否"}, {"address": OTHER, "api": false},
                        null, {"address": "x", "isApiUser": true}]).to_string(),
        "broken": format!("{{{ME} 是"),
        "empty": "  \n ",
    });
    let script = page("const found = {}; for (const name of Object.keys(input)) found[name] = PB.data.parseFlags(input[name]); output(found);");
    let Some(found) = run_node(&script, &texts) else {
        return;
    };
    assert_eq!(found["csv"], json!({"results": {ME: true, ME2: false, OTHER: null, STRANGER: true}, "skipped": 2}));
    assert_eq!(found["english"], json!({"results": {ME: true, ME2: false}, "skipped": 0}));
    assert_eq!(found["lines"], json!({"results": {ME: true, ME2: false, OTHER: false, OTHER2: true}, "skipped": 2}));
    assert_eq!(found["object"], json!({"results": {ME: true, ME2: false, OTHER: null, OTHER2: true}, "skipped": 2}));
    assert_eq!(found["array"], json!({"results": {ME: true, ME2: false, OTHER: false}, "skipped": 1}));
    assert_eq!(found["broken"], json!({"results": {}, "skipped": 1}));
    assert_eq!(found["empty"], json!({"results": {}, "skipped": 0}));
    // 页面解析出来的东西, 看板服务原样收得下
    let bench = Bench::new("page-flags");
    let users = ApiUsers::new(bench.cache.clone(), bench.clock.clock(), false, None, Lines::default().log());
    assert_eq!(users.store(&found["csv"]["results"], "import").map_err(|_| "没收下").unwrap(), 4);
}

/// 两个结果是不是一回事: 数字允许差在第 6 位小数以后。
fn alike(found: &Value, expected: &Value) -> bool {
    match (found, expected) {
        (Value::Number(a), Value::Number(b)) => (a.as_f64().unwrap_or(f64::NAN) - b.as_f64().unwrap_or(f64::NAN)).abs() < 5e-7,
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(key, value)| b.get(key).is_some_and(|other| alike(value, other))),
        _ => found == expected,
    }
}

#[test]
fn order_book_views_and_the_buy_estimate() {
    let book = json!({"bids": [[0.5, 20], [0.48, 100]], "asks": [[0.52, 30], [0.55, 7]]});
    let script = page(
        "output({\
         up: PB.calc.bookSides(input.book, 0), down: PB.calc.bookSides(input.book, 1), blank: PB.calc.bookSides({}, 1),\
         sweeps: input.sweeps.map((item) => PB.calc.sweep(item[0], item[1]))\
         });",
    );
    let ladder = json!([[0.52, 50], [0.55, 100], [0.6, 1000]]);
    let sweeps = json!([[ladder, 81], [ladder, 10], [[[0.5, 10]], 20], [[], 10], [ladder, 0], [[[0, 5], [0.5, 0], [0.4, 10]], 2]]);
    let Some(found) = run_node(&script, &json!({"book": book, "sweeps": sweeps})) else {
        return;
    };
    assert_eq!(found["up"], book);
    // 想卖 Up 的挂单就是想买 Down 的: 两边对调, 价格取补数, 最优的一档还是在前
    let prices = |side: &str| -> Vec<(f64, f64)> {
        let levels = found["down"][side].as_array().cloned().unwrap_or_default();
        levels.iter().map(|level| ((level[0].as_f64().unwrap() * 1e6).round() / 1e6, level[1].as_f64().unwrap())).collect()
    };
    assert_eq!(prices("bids"), [(0.48, 30.0), (0.45, 7.0)]);
    assert_eq!(prices("asks"), [(0.5, 20.0), (0.52, 100.0)]);
    assert_eq!(found["blank"], json!({"bids": [], "asks": []}));

    let expected = [
        json!({"shares": 150, "spent": 81, "average": 0.54, "levels": 2, "worst": 0.55, "short": false}), // 26 + 55
        json!({"shares": 10.0 / 0.52, "spent": 10, "average": 0.52, "levels": 1, "worst": 0.52, "short": false}),
        json!({"shares": 10, "spent": 5, "average": 0.5, "levels": 1, "worst": 0.5, "short": true}), // 卖盘不够
        json!({"shares": 0, "spent": 0, "average": null, "levels": 0, "worst": null, "short": true}),
        json!({"shares": 0, "spent": 0, "average": null, "levels": 0, "worst": null, "short": false}),
        json!({"shares": 5, "spent": 2, "average": 0.4, "levels": 1, "worst": 0.4, "short": false}), // 看不懂的档位跳过
    ];
    let results = found["sweeps"].as_array().cloned().unwrap_or_default();
    assert_eq!(results.len(), expected.len());
    for (position, (found, expected)) in results.iter().zip(&expected).enumerate() {
        assert!(alike(found, expected), "第 {position} 个估算: {found} 应当是 {expected}");
    }
}
