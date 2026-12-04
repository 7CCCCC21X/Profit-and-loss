//! 页面自己的脚本和服务这一头要对得上: 页面里自带的解压代码要能读出这边压缩的数据(快照靠它),
//! 页面解析出来的"是不是 API 用户"服务原样收得下, 订单簿的换算和买入估算也在这里过一遍。
//!
//! 不开浏览器, 用 node 只加载页面的工具函数和数据层; 机器上没有 node 时这几项跳过。

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use base64::Engine as _;
use serde_json::{json, Value};

use super::support::*;
use crate::web::assets::EMBEDDED;
use crate::web::flags::{ApiUsers, ACCOUNT_QUERY, API_USER_QUERY, FLAG_ATTEMPTS, FLAG_PAUSE, FLAG_TIMEOUT, FLAG_WORKERS, GRAPHQL_URL};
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
    // "错误"那一行地址没问题, 只是那次没查出来: 算在 unanswered 里, 不算没看懂
    assert_eq!(found["csv"], json!({"results": {ME: true, ME2: false, OTHER: null, STRANGER: true}, "skipped": 1, "unanswered": 1}));
    assert_eq!(found["english"], json!({"results": {ME: true, ME2: false}, "skipped": 0, "unanswered": 0}));
    assert_eq!(found["lines"], json!({"results": {ME: true, ME2: false, OTHER: false, OTHER2: true}, "skipped": 2, "unanswered": 0}));
    assert_eq!(found["object"], json!({"results": {ME: true, ME2: false, OTHER: null, OTHER2: true}, "skipped": 2, "unanswered": 0}));
    assert_eq!(found["array"], json!({"results": {ME: true, ME2: false, OTHER: false}, "skipped": 1, "unanswered": 0}));
    assert_eq!(found["broken"], json!({"results": {}, "skipped": 1, "unanswered": 0}));
    assert_eq!(found["empty"], json!({"results": {}, "skipped": 0, "unanswered": 0}));
    // 页面解析出来的东西, 看板服务原样收得下
    let bench = Bench::new("page-flags");
    let users = ApiUsers::new(bench.cache.clone(), bench.clock.clock(), false, None, Lines::default().log());
    assert_eq!(users.store(&found["csv"]["results"], "import").map_err(|_| "没收下").unwrap(), 4);
}

/// 页面的每个脚本(连同引导里那段查询代码)至少得是写法没错的 JavaScript: 有的脚本只画界面, 别的测试执行不到它。
#[test]
fn every_page_script_parses() {
    let scripts: Vec<Value> = EMBEDDED.iter().filter(|(name, _)| name.ends_with(".js")).map(|(name, text)| json!([name, text])).collect();
    assert!(scripts.len() >= 15, "{}", scripts.len());
    let script = "const vm = require('vm');\
        const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));\
        const broken = [];\
        for (const [name, text] of input) { try { new vm.Script(text, { filename: name }); } catch (error) { broken.push(name + ': ' + error.message); } }\
        process.stdout.write(JSON.stringify(broken));";
    let Some(found) = run_node(script, &Value::Array(scripts)) else {
        return;
    };
    assert_eq!(found, json!([]));
}

/// 关掉自动查询(或者只读缓存)时, 标记只能靠导入。导入的结果存在看板服务那里, 所以页面照样要去问它 ——
/// 不然刷新一下页面, 导入过的"不是 API 用户"又都成了"未知"。
#[test]
fn stored_flags_are_fetched_even_when_automatic_lookup_is_off() {
    let body = "PB.meta = { apiCheck: false, snapshot: false };\
        const calls = [];\
        PB.source = { lookupFlags: (list) => {\
          calls.push(list.slice());\
          const flags = {};\
          list.forEach((address) => { const key = address.toLowerCase(); if (key in input.known) flags[key] = input.known[key]; });\
          return Promise.resolve({ flags, pending: 0, state: 'off', reason: '' });\
        } };\
        const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));\
        (async () => {\
          PB.data.wantFlags(input.first);\
          await wait(250);\
          const first = { calls: calls.length, asked: calls[0], flags: Array.from(PB.flags.entries()), unknown: PB.data.unknownFlags() };\
          PB.data.wantFlags(input.first);\
          await wait(250);\
          const again = calls.length;\
          PB.data.wantFlags(input.many);\
          await wait(500);\
          const sizes = calls.slice(1).map((list) => list.length);\
          PB.meta.snapshot = true;\
          PB.data.wantFlags(input.late);\
          await wait(250);\
          output({ first, again, sizes, total: calls.length, unknown: PB.data.unknownFlags().length, state: PB.flagInfo.state });\
        })();";
    let many: Vec<String> = (1..=320).map(|number| format!("0x{number:040x}")).collect();
    let payload = json!({"first": [ME, ME2, OTHER, STRANGER], "known": {ME: 1, ME2: 0, OTHER: 2}, "many": many, "late": [OTHER2]});
    let Some(found) = run_node(&page(body), &payload) else {
        return;
    };
    // 问了一次, 存着的三种标记都拿到了; 没有标记的那个还算"待查"
    assert_eq!(found["first"], json!({"calls": 1, "asked": [ME, ME2, OTHER, STRANGER], "flags": [[ME, 1], [ME2, 0], [OTHER, 2]], "unknown": [STRANGER]}));
    // 同样的地址再出现, 不重复去问(服务不会自己去查, 再问也是同样的回答); 一次太多就分批问完
    assert_eq!((&found["again"], &found["sizes"]), (&json!(1), &json!([300, 20])));
    // 快照是离线文件, 没有服务可问
    assert_eq!((&found["total"], &found["unknown"], &found["state"]), (&json!(3), &json!(322), &json!("off")));
}

/// "API 用户怎么查"的引导里, 让用户复制到 predict.fun 页面的控制台去运行的那段查询代码(原文)。
fn check_script() -> &'static str {
    EMBEDDED.iter().find(|(name, _)| *name == "tools/api-check.js").map(|(_, text)| *text).expect("查询代码没有打进程序里")
}

#[test]
fn the_query_script_asks_what_the_board_itself_would_ask() {
    let script = check_script();
    // 问的是同一个接口、同样的两句话, 节奏也和看板服务自己查的时候一样
    assert!(script.contains(&format!("const EP = '{GRAPHQL_URL}';")));
    assert!(script.contains(&format!("const Q_ACC = '{ACCOUNT_QUERY}';")));
    assert!(script.contains(&format!("const Q_API = '{API_USER_QUERY}';")));
    assert!(script.contains(&format!("const WORKERS = {FLAG_WORKERS};")));
    assert!(script.contains(&format!("const PAUSE_MS = {};", (FLAG_PAUSE * 1000.0) as i64)));
    assert!(script.contains(&format!("const ATTEMPTS = {FLAG_ATTEMPTS};")));
    assert!(script.contains(&format!("const TIMEOUT_MS = {};", (FLAG_TIMEOUT * 1000.0) as i64)));
    assert!(script.contains("const MAX_STRIKES = 5;")); // 引导里写着"连续 5 个地址查不成就自己停下"
    // 只有一处发请求, 不带登录信息; 除了 predict.fun 不提别的网站
    assert_eq!(script.matches("fetch(").count(), 1);
    assert!(script.contains("        const res = await fetch(EP, {\n          method: 'POST',\n          credentials: 'omit',"));
    let hosts: BTreeSet<&str> = script
        .match_indices("https://")
        .map(|(at, _)| {
            let rest = &script[at + "https://".len()..];
            &rest[..rest.find(['/', '\'', '"', '`', ' ', '\n']).unwrap_or(rest.len())]
        })
        .collect();
    assert_eq!(hosts.into_iter().collect::<Vec<_>>(), ["graphql.predict.fun", "predict.fun"]);
    // 这段代码要粘贴到别的网站的页面上运行: 登录状态、钱包、本地存储一概不碰, 也不把文字当成 HTML 或代码
    let forbidden = [
        "cookie", "localStorage", "sessionStorage", "indexedDB", "ethereum", "wallet", "innerHTML", "outerHTML", "insertAdjacentHTML",
        "document.write", "eval(", "Function(", "import(", "XMLHttpRequest", "WebSocket", "sendBeacon", "postMessage",
    ];
    for word in forbidden {
        assert!(!script.contains(word), "{word}");
    }
    // 这是给人照着看的代码: 里面不能有看不见的字符(零宽字符、改变文字方向的控制符之类), 也没有制表符
    let hidden = |c: char| c != '\n' && (c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}'));
    assert_eq!(script.chars().filter(|c| hidden(*c)).count(), 0);
    // 留给看板填地址的位置只有一处
    assert_eq!(script.matches("const PRESET = [/*@ADDRESSES@*/];").count(), 1);
    assert_eq!(script.matches("/*@ADDRESSES@*/").count(), 1);
}

#[test]
fn only_well_formed_addresses_go_into_the_query_script() {
    let shouting = ME.to_uppercase().replacen("0X", "0x", 1); // 和 ME 是同一个地址, 只是大小写不同
    let addresses = json!([ME, ME2, shouting, "0x12", "'); alert(1); ('", format!("{OTHER}'"), format!(" {OTHER2}"), null, 7, OTHER, ME2]);
    let script = page(
        "const vm = require('vm');\
         const built = PB.data.flagScript(input.template, input.addresses);\
         new vm.Script(input.template);\
         new vm.Script(built.code);\
         const preset = /const PRESET = \\[(.*)\\];/.exec(built.code)[1];\
         const fails = (template) => { try { PB.data.flagScript(template, input.addresses); return false; } catch (error) { return true; } };\
         output({ count: built.count, preset,\
                  untouched: built.code.replace(preset, '/*@ADDRESSES@*/') === input.template,\
                  empty: PB.data.flagScript(input.template, []).code === input.template.replace('/*@ADDRESSES@*/', ''),\
                  nothing: PB.data.flagScript(input.template).count,\
                  noSlot: fails('const PRESET = [];'), twoSlots: fails(input.template + input.template), notText: fails(null) });",
    );
    let Some(found) = run_node(&script, &json!({"template": check_script(), "addresses": addresses})) else {
        return;
    };
    // 填进去的只有写法合法的地址, 重复的只留第一个; 别的一个字都没动, 填完还是一段能运行的代码
    assert_eq!(found["count"], 3);
    assert_eq!(found["preset"], format!("'{ME}', '{ME2}', '{OTHER}'"));
    assert_eq!(found["untouched"], true);
    assert_eq!((&found["empty"], &found["nothing"]), (&json!(true), &json!(0)));
    assert_eq!([&found["noSlot"], &found["twoSlots"], &found["notText"]], [&json!(true); 3]);
}

#[test]
fn what_the_query_script_exports_can_be_imported() {
    let script = check_script();
    let (from, to) = (script.find("// ---- 纯函数开始").unwrap(), script.find("// ---- 纯函数结束 ----").unwrap());
    let row = |address: &str, name: &str, answer: &str, problem: &str| {
        json!({"地址": address, "用户名": name, "API用户": answer, "主页链接": format!("https://predict.fun/zh-cn/portfolio/{address}"), "错误信息": problem})
    };
    let stopped = "0xf6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6";
    let rows = json!([
        row(ME, "阿猫", "是", ""),
        row(ME2, "=HYPERLINK(\"https://example.invalid\")", "否", ""), // 像公式的用户名
        row(OTHER, "名字里有,逗号 和 \"引号\"\r\n还换了行", "是", ""),
        row(OTHER2, "", "未找到", "接口没有返回这个地址的账户"),
        row(STRANGER, "", "错误", "HTTP 403: 请求失败"),
        row(stopped, "", "已停止", ""),
        row("不是地址", "", "格式错误", "应当是 0x 开头、共 42 位的地址"),
    ]);
    let pasted = format!("{ME}\n{ME2}, {ME}；{OTHER}|x  \n\n{}", ME2.to_uppercase());
    let body = "const parts = new Function(input.pure + '; return { splitAddresses, toCsv, COLS, ADDR_RE, ANSWERS };')();\
                const csv = parts.toCsv(input.rows);\
                output({ lines: csv.split('\\r\\n').length, bom: csv.charCodeAt(0) === 0xFEFF, formula: csv.includes(input.quoted),\
                         parsed: PB.data.parseFlags(csv), split: parts.splitAddresses(input.pasted), blank: parts.splitAddresses(' \\n '),\
                         columns: parts.COLS, answers: parts.ANSWERS, strict: [input.rows[0]['地址'], '0x12', ' ' + input.rows[0]['地址']].map((text) => parts.ADDR_RE.test(text)) });";
    let Some(found) = run_node(&page(body), &json!({"pure": &script[from..to], "rows": rows, "pasted": pasted, "quoted": "\"'=HYPERLINK(\"\"https://example.invalid\"\")\""})) else {
        return;
    };
    // 一行一个地址(用户名里的换行不会把一行拆成两行), 外加表头
    assert_eq!((&found["lines"], &found["bom"], &found["formula"]), (&json!(8), &json!(true), &json!(true)));
    // 查到的三种结果都收下; 出错的、中途停下的算"没查出来"; 写错的地址才算没看懂
    assert_eq!(found["parsed"], json!({"results": {ME: true, ME2: false, OTHER: true, OTHER2: null}, "skipped": 1, "unanswered": 2}));
    assert_eq!(found["split"], json!([ME, ME2, OTHER, "x"]));
    assert_eq!(found["blank"], json!([]));
    assert_eq!(found["columns"], json!(["地址", "用户名", "API用户", "主页链接", "错误信息"]));
    assert_eq!(found["answers"], json!(["是", "否", "未找到"]));
    assert_eq!(found["strict"], json!([true, false, false]));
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

/// 打进程序里的一个页面文件(名字是相对 web/ 的)。
fn embedded(name: &str) -> &'static str {
    EMBEDDED.iter().find(|(known, _)| *known == name).map(|(_, text)| *text).unwrap_or_else(|| panic!("{name} 没有打进程序里"))
}

/// 导出离线快照: 页面向看板服务要文件; 服务说做不了(比如另一份还在生成)的, 原话交给页面去提示。
#[test]
fn snapshot_export_asks_the_board_and_explains_failures() {
    let body = "let status = 200, down = false;\
        const asked = [];\
        global.location = { reload: () => {} };\
        global.document = { getElementById: () => null };\
        global.fetch = (path, options) => {\
          asked.push([path, (options || {}).method || 'GET']);\
          if (down) return Promise.reject(new Error('network'));\
          return Promise.resolve({ status, ok: status >= 200 && status < 300,\
            json: () => status === 502 ? Promise.reject(new Error('not json')) : Promise.resolve({ error: '另一份离线快照还在生成, 请等它做完再导出' }),\
            blob: () => Promise.resolve('文件内容') });\
        };\
        const outcome = (promise) => promise.then((value) => ['ok', value], (error) => ['failed', error.message]);\
        (async () => {\
          require('vm').runInThisContext(input.data);\
          PB.source = null;\
          await PB.data.init().catch(() => {});\
          asked.length = 0;\
          const seen = {};\
          seen.made = await outcome(PB.source.snapshot('2026-12-03', 7, true));\
          seen.bare = await outcome(PB.source.snapshot('2026-12-02', 1, false));\
          status = 400;\
          seen.busy = await outcome(PB.source.snapshot('2026-12-03', 14, true));\
          status = 502;\
          seen.odd = await outcome(PB.source.snapshot('2026-12-03', 14, true));\
          down = true;\
          seen.down = await outcome(PB.source.snapshot('2026-12-03', 14, true));\
          seen.asked = asked;\
          output(seen);\
        })();";
    let Some(found) = run_node(&page(body), &json!({"data": embedded("js/data.js")})) else {
        return;
    };
    assert_eq!(found["made"], json!(["ok", "文件内容"]));
    assert_eq!(found["bare"], json!(["ok", "文件内容"]));
    assert_eq!(found["busy"], json!(["failed", "另一份离线快照还在生成, 请等它做完再导出"]));
    assert_eq!(found["odd"], json!(["failed", "请求失败(502)"]));
    assert_eq!(found["down"], json!(["failed", "连不上看板服务, 它还在运行吗?"]));
    assert_eq!(found["asked"][0], json!(["/api/snapshot?end=2026-12-03&days=7&watchlist=1", "GET"]));
    assert_eq!(found["asked"][1], json!(["/api/snapshot?end=2026-12-02&days=1&watchlist=0", "GET"]));
    assert_eq!(found["asked"].as_array().map(Vec::len), Some(5));
}


const RELOGIN: &str = "登录已经失效, 正在回到登录页…";

/// 看板开着的时候登录失效了(过期了, 或者在别的标签页里退出了): 页面自己刷新一下 —— 刷新出来的就是登录页。
/// 只刷新一次; 刚刷新过又遇到的话不再刷新(万一哪里不对, 不能刷个没完), 改成请人自己刷新。
#[test]
fn expired_login_reloads_the_page_once() {
    let body = "const vm = require('vm');\
        let now = 5000000, reloads = 0, status = 401, blocked = false;\
        const stored = {}, asked = [];\
        Date.now = () => now;\
        Object.defineProperty(global, 'sessionStorage', { configurable: true, writable: true, value: {\
          getItem: (key) => { if (blocked) throw new Error('blocked'); return key in stored ? stored[key] : null; },\
          setItem: (key, value) => { if (blocked) throw new Error('blocked'); stored[key] = String(value); } } });\
        global.location = { reload: () => { reloads += 1; } };\
        global.document = { getElementById: () => null };\
        global.fetch = (path, options) => {\
          options = options || {};\
          asked.push([path, options.method || 'GET', options.body || null, (options.headers || {})['Content-Type'] || null]);\
          return Promise.resolve({ status, ok: status >= 200 && status < 300,\
            json: () => Promise.resolve(status === 200 ? { ok: true } : { error: '服务说的话' }),\
            text: () => Promise.resolve('查询代码') });\
        };\
        /* 相当于浏览器把页面重新打开了一遍: 数据层从头来过 */\
        const reopen = () => { vm.runInThisContext(input.data); return PB.data.init().then(() => 'ok', (error) => error.message); };\
        const failure = (promise) => promise.then(() => 'ok', (error) => error.message);\
        (async () => {\
          const seen = {};\
          seen.first = [await reopen(), reloads, asked.length];\
          seen.again = [await failure(PB.source.status()), await failure(PB.source.checkScript()), await failure(PB.source.saveWatchlist([])), reloads];\
          seen.stored = Object.keys(stored);\
          now += 3000;\
          seen.soon = [await reopen(), reloads];\
          now += 6999;\
          seen.stillSoon = [await reopen(), reloads];\
          now += 1;\
          seen.later = [await reopen(), reloads];\
          now += 60000; status = 500;\
          seen.broken = [await reopen(), reloads];\
          status = 403;\
          seen.forbidden = [await failure(PB.source.status()), await failure(PB.source.checkScript()), reloads];\
          blocked = true; status = 401;\
          seen.blocked = [await reopen(), reloads];\
          blocked = false; status = 200; now += 60000;\
          await reopen();\
          asked.length = 0;\
          seen.logout = [await PB.source.logout(), asked.slice(), await PB.source.checkScript(), reloads];\
          output(seen);\
        })();";
    let Some(found) = run_node(&page(body), &json!({"data": embedded("js/data.js")})) else {
        return;
    };
    // 页面一打开同时发出去 5 个请求, 都被告知"需要登录": 只刷新一次
    assert_eq!(found["first"], json!([RELOGIN, 1, 5]));
    assert_eq!(found["again"], json!([RELOGIN, RELOGIN, RELOGIN, 1]));
    assert_eq!(found["stored"], json!(["predict-board.relogin"]));
    // 刷新出来的页面(10 秒之内)又遇到: 不再刷新
    let ask = "登录已经失效, 请刷新页面重新登录";
    assert_eq!((&found["soon"], &found["stillSoon"]), (&json!([ask, 1]), &json!([ask, 1])));
    assert_eq!(found["later"], json!([RELOGIN, 2]));
    // 别的错误不是"没登录": 照原样报错, 不刷新
    assert_eq!(found["broken"], json!(["服务说的话", 2]));
    assert_eq!(found["forbidden"], json!(["服务说的话", "取不到查询代码(403)", 2]));
    // 浏览器不让记"刚刷新过"(存储被禁用): 照样刷新
    assert_eq!(found["blocked"], json!([RELOGIN, 3]));
    // 退出登录: 向看板服务发一个页面自己的 POST
    assert_eq!(found["logout"], json!([{"ok": true}, [["/api/logout", "POST", "{}", "application/json"]], "查询代码", 3]));
}

/// 登录页的那点脚本: 登录后回到原来要看的那一页; 浏览器禁用了 Cookie 时把原因说明白。
#[test]
fn login_page_script_keeps_the_view_and_explains_blocked_cookies() {
    let script = "const vm = require('vm');\
        const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));\
        global.window = global;\
        const visit = (hash, cookies, said, bare) => {\
          const button = { textContent: '登录', disabled: false };\
          const message = { textContent: said };\
          const handlers = {};\
          const form = { action: '/login', querySelector: (what) => (what === 'button' && !bare ? button : null),\
                         setAttribute: (name, value) => { form[name] = value; },\
                         addEventListener: (name, fn) => { handlers[name] = fn; } };\
          global.document = { getElementById: (id) => (id === 'login' ? form : id === 'message' && !bare ? message : null) };\
          global.location = { hash };\
          global.addEventListener = (name, fn) => { handlers[name] = fn; };\
          Object.defineProperty(global, 'navigator', { configurable: true, writable: true, value: { cookieEnabled: cookies } });\
          vm.runInThisContext(input.script);\
          const shown = message.textContent;\
          handlers.submit();\
          const during = [form.action, button.disabled, button.textContent];\
          handlers.pageshow();\
          return { shown, during, after: [button.disabled, button.textContent] };\
        };\
        const seen = input.visits.map((item) => visit(item[0], item[1], item[2], item[3]));\
        /* 不是登录页(没有那个表单): 什么都不做, 也不出错 */\
        global.document = { getElementById: () => null };\
        let quiet = true;\
        global.addEventListener = () => { quiet = false; };\
        vm.runInThisContext(input.script);\
        process.stdout.write(JSON.stringify({ seen, quiet }));";
    let long = format!("#{}", "x".repeat(1998));
    let too_long = format!("#{}", "x".repeat(1999));
    let visits = json!([
        ["", true, "", false],
        ["#", true, "", false],
        ["#/rounds?day=2026-12-03", true, "", false],
        [long, true, "", false],
        [too_long, true, "", false],
        ["", false, "", false],
        ["", false, "密码不对, 再输一次。", false],
        ["", null, "", false],
        ["#/a", false, "", true],
    ]);
    let Some(found) = run_node(script, &json!({"script": embedded("login.js"), "visits": visits})) else {
        return;
    };
    let seen = found["seen"].as_array().cloned().unwrap_or_default();
    assert_eq!(seen.len(), 9);
    // 交表单的时候: 按钮不能再点; 从别的页面退回来时恢复原样
    for visit in &seen[..8] {
        assert_eq!((&visit["during"][1], &visit["during"][2], &visit["after"]), (&json!(true), &json!("正在登录…"), &json!([false, "登录"])), "{visit}");
    }
    // 地址栏里 # 后面记着要看哪一页: 带在交表单的地址上(太长的就算了)
    let targets: Vec<&Value> = seen.iter().map(|visit| &visit["during"][0]).collect();
    let kept = format!("/login{long}");
    assert_eq!(targets[..5], [&json!("/login"), &json!("/login"), &json!("/login#/rounds?day=2026-12-03"), &json!(kept), &json!("/login")]);
    // 浏览器不让用 Cookie: 说明白登录不了; 服务已经写了一句为什么的, 不盖掉; 不知道让不让用的, 不说
    let hint = "这个浏览器不允许网站使用 Cookie, 登录不了。请先在浏览器设置里允许, 再回来登录。";
    let shown: Vec<&Value> = seen.iter().map(|visit| &visit["shown"]).collect();
    assert_eq!(shown[..8], [&json!(""), &json!(""), &json!(""), &json!(""), &json!(""), &json!(hint), &json!("密码不对, 再输一次。"), &json!("")]);
    // 页面上找不到按钮和那句提示(页面被改过): 照样能交表单
    assert_eq!(seen[8], json!({"shown": "", "during": ["/login#/a", false, "登录"], "after": [false, "登录"]}));
    assert_eq!(found["quiet"], true);
}
