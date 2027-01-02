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
pub(super) fn script_file(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("js").join(name);
    assert!(path.is_file(), "找不到页面脚本 {}", path.display());
    Value::from(path.to_string_lossy().into_owned()).to_string()
}

/// 用 node 执行一段脚本: `payload` 从标准输入给它, 它往标准输出写一个 JSON。没有 node 时返回 None。
pub(super) fn run_node(script: &str, payload: &Value) -> Option<Value> {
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
pub(super) fn page(body: &str) -> String {
    let mut script = String::from("global.window = global;");
    for name in ["util.js", "find.js", "data.js"] {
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
            json!([address, amount, dice.next().is_multiple_of(2), null])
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

/// 看板自己导出的全部地址 CSV 原样导得回来: 开头 # 起头的说明行跳过, 表头"API用户标记", 值是 是 / 否 / 查不到账户 / 未查
/// (未查的那次没查出结果, 不算没看懂); 地址大小写不同的是同一个。导出时带不带备注名(多一列)都一样认。
#[test]
fn the_boards_own_address_csv_imports_back() {
    let notes = "# 统计范围,2026-12-01 ~ 2026-12-03(3 天)\r\n# 时区,Asia/Shanghai(每一天按这个时区划分)\r\n# 实际计入,2 / 3 天\r\n# 没读出来的日子(不在这份数里),2026-12-02(读不出来)\r\n\r\n";
    let body = format!(
        r#"
        const rows = (header, extra) => [header].concat([
          ['{ME}', '阿猫'].concat(extra).concat(['是', 3, 12, '1.000000', '2026-12-03']),
          ['{ME2}', ''].concat(extra).concat(['否', 1, 2, '-3.000000', '2026-12-01']),
          ['{OTHER}', ''].concat(extra).concat(['查不到账户', 1, 1, '0.000000', '2026-12-02']),
          ['{OTHER2}', ''].concat(extra).concat(['未查', 2, 5, '2.000000', '2026-12-03'])
        ]).map((row) => row.map(PB.csvCell).join(',')).join('\r\n');
        const plain = '\uFEFF' + input.notes + rows(['地址', '平台昵称', 'API用户标记', '出现天数', '参与轮数', '净盈亏', '最近一天'], []);
        const mine = '\uFEFF' + input.notes + rows(['地址', '平台昵称', '备注名', 'API用户标记', '出现天数', '参与轮数', '净盈亏', '最近一天'], ['我起的, 带逗号']);
        output([PB.data.parseFlags(plain), PB.data.parseFlags(mine), PB.data.parseFlags(plain.replace(/0x([0-9a-f]{{40}})/g, (all, hex) => '0x' + hex.toUpperCase()))]);
    "#
    );
    let Some(found) = run_node(&page(&body), &json!({"notes": notes})) else {
        return;
    };
    let expected = json!({"results": {ME: true, ME2: false, OTHER: null}, "skipped": 0, "unanswered": 1});
    assert_eq!(found[0], expected, "不带备注名的");
    assert_eq!(found[1], expected, "带备注名的");
    // 地址写成大写的: 照样认(存的时候看板按小写存)
    assert_eq!(found[2]["results"].as_object().map(|map| map.len()), Some(3));
}

/// 导入分批存: 第二批没存上就停下, 已经存好的那批先用上; 再导一次只存剩下的(和值改了的), 不把存好的再发一遍。
#[test]
fn an_import_picks_up_where_it_stopped() {
    let body = r#"
        const sent = [];
        let failAt = 2;
        PB.source = {
          saveFlags: (part) => {
            sent.push(Object.keys(part).length);
            if (sent.length === failAt) return Promise.reject(new Error('看板忙不过来(503)'));
            return Promise.resolve({ saved: Object.keys(part).length });
          },
          flags: () => Promise.resolve({ state: 'off', known: 0, api: [], all: {} })
        };
        const results = {};
        for (let i = 0; i < 1002; i++) results['0x' + i.toString(16).padStart(40, '0')] = i % 2 === 0;
        (async () => {
          const saved = new Map(), progress = [];
          const first = await PB.data.importFlags(results, (done, total) => progress.push([done, total]), saved).then(() => 'ok', (error) => error.message);
          const afterFirst = [saved.size, PB.flags.size, sent.slice()];
          failAt = 0;
          const second = await PB.data.importFlags(results, (done, total) => progress.push([done, total]), saved);
          /* 值改了的: 再导一次只存它 */
          results['0x' + '0'.repeat(40)] = false;
          const third = await PB.data.importFlags(results, null, saved);
          output({ first, afterFirst, second, sent, progress, third });
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["first"], json!("看板忙不过来(503)"));
    // 第一批 1000 个存好了、页面上已经用上; 第二批(2 个)没存上
    assert_eq!(found["afterFirst"], json!([1000, 1000, [1000, 2]]));
    // 再导一次只发剩下的 2 个; 值改了的那 1 个再发一次
    assert_eq!(found["sent"], json!([1000, 2, 2, 1]));
    assert_eq!(found["second"], json!(1002));
    assert_eq!(found["third"], json!(1002));
    assert_eq!(found["progress"], json!([[1000, 1002], [1002, 1002]]));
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
    // 问的是同一个接口、同样的两句话; "稳妥"这一档的节奏和看板服务自己查的时候一样, 另外两档快一点但有上限
    // (最多同时 4 个、每个请求前至少歇 0.12 秒), 默认是"正常"; 被限流时自动放慢, 之后慢慢恢复
    assert!(script.contains(&format!("const EP = '{GRAPHQL_URL}';")));
    assert!(script.contains(&format!("const Q_ACC = '{ACCOUNT_QUERY}';")));
    assert!(script.contains(&format!("const Q_API = '{API_USER_QUERY}';")));
    let speeds = format!(
        "  const SPEEDS = {{\n    safe: {{ label: '稳妥', workers: {FLAG_WORKERS}, pause: {} }},\n    normal: {{ label: '正常', workers: 3, pause: 200 }},\n    fast: {{ label: '快', workers: 4, pause: 120 }}\n  }};",
        (FLAG_PAUSE * 1000.0) as i64
    );
    assert!(script.contains(&speeds), "速度档变了: {speeds}");
    assert!(script.contains("selected: key === 'normal' }"));
    // 自定义速度也有范围: 同时最多 8 个、每个请求前至少歇 50 毫秒(被限流时照样自动放慢)
    assert!(script.contains("  const CUSTOM = { workers: [1, 8], pause: [50, 5000] };"));
    assert!(script.contains("    if (speedNow.workers > 1) speedNow.workers--;\n    speedNow.pause = Math.min(Math.max(1000, target.pause), Math.round(speedNow.pause * 1.5));"));
    // 被限流以后不会一直慢下去: 同一阵限流(3 秒以内)只降一档; 之后每顺利问完 30 个往回快一步(先把多歇的减回来、再多开一个),
    // 直到回到选的速度; 降下来时歇着的 worker 恢复以后接着领地址; 被限流的请求多试几次, 免得一阵限流就算成一串"没查成"
    for line in [
        "  const RECOVER = 30;",
        "  const LIMITED_ATTEMPTS = 6;",
        "    if (!speedNow || Date.now() - lastSlow < 3000) return;",
        "    if (calm < RECOVER || Date.now() < coolUntil) return;",
        "    if (speedNow.pause > target.pause) speedNow.pause = Math.max(target.pause, Math.round(speedNow.pause / 1.5));\n    else if (speedNow.workers < target.workers) speedNow.workers++;",
        "        if (id >= speedNow.workers) {",
        "        if (!retryable || attempt + 1 >= (limited ? LIMITED_ATTEMPTS : ATTEMPTS)) throw error;",
        "      await Promise.all(Array.from({ length: Math.min(target.workers, todo.length) }, (_, id) => worker(id)));",
    ] {
        assert!(script.contains(line), "查询代码里没有这一句: {line}");
    }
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
    // 从文件读入: 看板导出的 TXT / CSV, 或者别的列着地址的文件。只挑地址: 连着别的字母数字的(交易哈希、写错的)不算
    let hash = format!("0x{}", "ab".repeat(32));
    let file = format!("\u{feff}地址,API用户标记\r\n\"{ME}\",未查\r\n{}\t{ME}\r\n{hash}\r\n{OTHER}x,是\r\nx{OTHER2}\r\n({STRANGER})", recased(ME2));
    let body = "const parts = new Function(input.pure + '; return { splitAddresses, pickAddresses, roughly, secondsEach, customSpeed, toCsv, COLS, ADDR_RE, ANSWERS };')();\
                const csv = parts.toCsv(input.rows);\
                output({ lines: csv.split('\\r\\n').length, bom: csv.charCodeAt(0) === 0xFEFF, formula: csv.includes(input.quoted),\
                         parsed: PB.data.parseFlags(csv), split: parts.splitAddresses(input.pasted), blank: parts.splitAddresses(' \\n '),\
                         picked: parts.pickAddresses(input.file), none: [parts.pickAddresses(''), parts.pickAddresses(null)],\
                         times: [30, 60, 61, 3540, 3600, 3660, 7200].map(parts.roughly),\
                         each: [[2, 300, true], [3, 200, false], [4, 120, false], [1, 1000, false]].map(([workers, pause, names]) => Math.round(parts.secondsEach({ workers, pause }, names) * 1000)),\
                         custom: [['6', '80'], ['20', '10'], ['0', '99999'], [' 2.6 ', '149.6'], ['', 'abc'], [null, undefined], ['5', '']].map(([w, p]) => { const it = parts.customSpeed(w, p); return [it.label, it.workers, it.pause]; }),\
                         columns: parts.COLS, answers: parts.ANSWERS, strict: [input.rows[0]['地址'], '0x12', ' ' + input.rows[0]['地址']].map((text) => parts.ADDR_RE.test(text)) });";
    let input = json!({"pure": &script[from..to], "rows": rows, "pasted": pasted, "file": file, "quoted": "\"'=HYPERLINK(\"\"https://example.invalid\"\")\""});
    let Some(found) = run_node(&page(body), &input) else {
        return;
    };
    // 一行一个地址(用户名里的换行不会把一行拆成两行), 外加表头
    assert_eq!((&found["lines"], &found["bom"], &found["formula"]), (&json!(8), &json!(true), &json!(true)));
    // 查到的三种结果都收下; 出错的、中途停下的算"没查出来"; 写错的地址才算没看懂
    assert_eq!(found["parsed"], json!({"results": {ME: true, ME2: false, OTHER: true, OTHER2: null}, "skipped": 1, "unanswered": 2}));
    assert_eq!(found["split"], json!([ME, ME2, OTHER, "x"]));
    assert_eq!(found["blank"], json!([]));
    assert_eq!(found["picked"], json!([ME, recased(ME2), STRANGER])); // 重复的(大小写不同也算)只留第一个
    assert_eq!(found["none"], json!([[], []]));
    assert_eq!(found["times"], json!(["一分钟左右", "一分钟左右", "大约 2 分钟", "大约 59 分钟", "大约 1 小时", "大约 1 小时 1 分钟", "大约 2 小时"]));
    // 每个地址大约几毫秒: 原来的节奏(2 路、歇 0.3 秒、问两次)是 600; 默认一档只问一次是 167; 快的是 105; 被限流放慢到底是 1300
    assert_eq!(found["each"], json!([600, 167, 105, 1300]));
    // 自定义的速度: 取整、超出范围的按边上的算, 空的和不是数的用"正常"那一档(同时 3 个、歇 200 毫秒)
    assert_eq!(
        found["custom"],
        json!([["自定义", 6, 80], ["自定义", 8, 50], ["自定义", 1, 5000], ["自定义", 3, 150], ["自定义", 3, 200], ["自定义", 3, 200], ["自定义", 5, 200]])
    );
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

/// 盘口新不新要看两个时间: 看板多久没拿到新的, 以及拿到的这一份在交易所那边多久没变过。
#[test]
fn a_book_the_exchange_stopped_updating_is_not_called_live() {
    let script = page(
        "let floor = null; const seen = [];\
         for (const [raw, now] of input.steps) { const age = PB.calc.bookAge(raw, now, floor); floor = age.floor; seen.push(age); }\
         output(seen);",
    );
    // 看板的钟比交易所快 40 秒(固定的偏差): 正常时两个时间差 40.2 秒左右
    let steps = json!([
        [{"fetchedAt": 1000.2, "updatedAt": 960.0}, 1000.5],   // 刚拿到, 0.2 秒前变过
        [{"fetchedAt": 1001.3, "updatedAt": 961.0}, 1001.4],   // 这一次路上慢了 0.1 秒
        [{"fetchedAt": 1002.2, "updatedAt": 962.1}, 1002.9],   // 这一次快了 0.1 秒: 最小的差变成 40.1
        [{"fetchedAt": 1014.2, "updatedAt": 962.1}, 1014.3],   // 每秒都拿到了, 但交易所那边停在 962.1: 12 秒没变过
        [{"fetchedAt": 1014.2, "updatedAt": 962.1}, 1022.2],   // 之后看板自己也拿不到了: 8 秒没更新
        [{"fetchedAt": 1030.0, "updatedAt": null}, 1030.5],    // 接口没给更新时间: 不知道
        [{"fetchedAt": 1031.3, "updatedAt": 991.2}, 1031.3],   // 恢复正常
    ]);
    let Some(found) = run_node(&script, &json!({"steps": steps})) else {
        return;
    };
    let expected = json!([
        {"fetched": 0.3, "idle": 0.0, "floor": 40.2},
        {"fetched": 0.1, "idle": 0.1, "floor": 40.2},
        {"fetched": 0.7, "idle": 0.0, "floor": 40.1},
        {"fetched": 0.1, "idle": 12.0, "floor": 40.1},
        {"fetched": 8.0, "idle": 12.0, "floor": 40.1},
        {"fetched": 0.5, "idle": null, "floor": 40.1},
        {"fetched": 0.0, "idle": 0.0, "floor": 40.1},
    ]);
    let rows = found.as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 7);
    for (position, (found, expected)) in rows.iter().zip(expected.as_array().unwrap()).enumerate() {
        assert!(alike(found, expected), "第 {position} 步: {found} 应当是 {expected}");
    }
}

/// 订单簿上面那行小字: 哪种情况写什么、哪种情况标红; 按可能过时的盘口做的估算要注明。
#[test]
fn the_book_card_says_when_a_book_may_be_out_of_date() {
    let script = page(
        "const look = PB.calc.bookWatch(), fresh = PB.calc.bookWatch(), seen = [];\
         for (const [data, now, failed, next] of input.steps) seen.push(look('08:35–08:40', data, now, failed, next));\
         const late = input.steps[3];\
         const hits = input.sweeps.map(([asks, spend, ask, doubtful]) => PB.calc.sweepText(PB.calc.sweep(asks, spend), ask, 2, doubtful));\
         output({seen, fresh: fresh('08:35–08:40', late[0], late[1], false, false), hits});",
    );
    // 看板的钟比交易所快 40 秒左右; 数字都取二进制里写得尽的, 好卡在界限上
    let book = |fetched: f64, updated: Option<f64>| json!({"book": {"fetchedAt": fetched, "updatedAt": updated, "bids": [], "asks": []}});
    let failing = json!({"book": {"fetchedAt": 1014.25, "updatedAt": 962.0, "bids": [], "asks": []}, "error": "接口超时"});
    let steps = json!([
        [book(1000.5, Some(960.0)), 1000.75, false, false],   // 0 刚拿到
        [book(1002.25, Some(962.0)), 1002.5, false, false],   // 1 最小的时间差变成 40.25
        [book(1012.25, Some(962.0)), 1012.5, false, false],   // 2 交易所那边正好 10 秒没变: 还算实时
        [book(1014.25, Some(962.0)), 1014.5, false, false],   // 3 12 秒没变, 看的是这一轮: 标红
        [book(1014.25, Some(962.0)), 1014.5, false, true],    // 4 同样的盘口, 看的是下一轮: 只说明、不标红
        [book(1014.25, Some(962.0)), 1020.25, false, false],  // 5 看板自己正好 6 秒没拿到新的: 还不算断
        [failing, 1022.25, false, false],                     // 6 8 秒没拿到新的
        [failing, 1022.25, true, false],                      // 7 看板服务连不上
        [null, 1023.0, false, false],                         // 8 还没拿到盘口
        [null, 1023.0, true, false],                          // 9 没拿到, 服务也连不上
        [book(1030.0, None), 1030.5, false, false],           // 10 接口没给更新时间: 不知道, 照常
        [book(1031.25, Some(991.0)), 1031.25, false, false],  // 11 恢复正常
    ]);
    let sweeps = json!([
        [[[0.52, 50], [0.55, 100]], 81, 0.52, false],
        [[[0.52, 50], [0.55, 100]], 81, 0.52, true],
        [[[0.5, 10]], 10, 0.5, false],
        [[], 500, null, false],
        [[], 500, null, true],
    ]);
    let Some(found) = run_node(&script, &json!({"steps": steps, "sweeps": sweeps})) else {
        return;
    };
    let live = "08:35–08:40 · 每秒更新";
    let expected = [
        (live.to_string(), false),
        (live.to_string(), false),
        (live.to_string(), false),
        ("08:35–08:40 · 每秒在取, 但这份盘口在交易所那边已经 12 秒没有变过, 可能是接口给了旧数据".to_string(), true),
        ("08:35–08:40 · 每秒在取, 但这份盘口在交易所那边已经 12 秒没有变过(开盘前常见)".to_string(), false),
        ("08:35–08:40 · 每秒在取, 但这份盘口在交易所那边已经 12 秒没有变过, 可能是接口给了旧数据".to_string(), true),
        ("08:35–08:40 · 已经 8 秒没有更新(接口超时)".to_string(), true),
        ("连不上看板服务, 正在重试…".to_string(), true),
        ("08:35–08:40".to_string(), false),
        ("连不上看板服务, 正在重试…".to_string(), true),
        (live.to_string(), false),
        (live.to_string(), false),
    ];
    let seen = found["seen"].as_array().cloned().unwrap_or_default();
    assert_eq!(seen.len(), expected.len());
    for (position, (seen, (text, doubtful))) in seen.iter().zip(&expected).enumerate() {
        assert_eq!((seen["text"].as_str(), seen["doubtful"].as_bool()), (Some(text.as_str()), Some(*doubtful)), "第 {position} 步");
    }
    // 两边的钟差是一路看下来才知道的: 刚打开页面就碰上旧盘口, 头一眼分不出来(之后它一直不变, 十秒后照样认得出)
    assert_eq!(found["fresh"], json!({"text": live, "doubtful": false}));

    let hits: Vec<&str> = found["hits"].as_array().unwrap().iter().map(|hit| hit.as_str().unwrap()).collect();
    assert_eq!(
        hits,
        vec![
            "均价 0.5400 · 得 150 份 · 吃到 0.55(2 档) · 比卖一贵 3.85%",
            "均价 0.5400 · 得 150 份 · 吃到 0.55(2 档) · 比卖一贵 3.85% · 这是按可能已经过时的盘口算的",
            "均价 0.5000 · 得 10 份 · 吃到 0.50(1 档) · 卖盘不够, 只能成交 5 USDT",
            "现在没有卖盘, 买不到",
            "现在没有卖盘, 买不到 · 这是按可能已经过时的盘口算的",
        ]
    );

    // 实时页用的就是这两个函数: 小字照它给的写, 标不标红、估算后面注不注明都看它给的 doubtful
    let page = embedded("js/live.js");
    for used in [
        "var bookLook = PB.calc.bookWatch();",
        "var look = bookLook(when, data, PB.now(), bookFailed, book.next), doubtful = look.doubtful;",
        "parts.bookStamp.textContent = look.text;",
        "parts.bookStamp.className = 'sub' + (doubtful ? ' loss' : '');",
        "parts.bookHit.textContent = PB.calc.sweepText(hit, ask, digits, doubtful);",
    ] {
        assert!(page.contains(used), "实时页里没有这一句: {used}");
    }
    // "标红"是在灰色的小字(.sub)上再加一个 .loss: 样式表里要有让红色盖过灰色的那一条
    // (.card-head .sub 比单独的 .loss 更具体, 少了这一条就一直是灰的; 实际的颜色只有在浏览器里才看得出来)
    let sheet = embedded("app.css");
    assert!(sheet.contains(".card-head .sub.loss") && sheet.contains(".note.loss, "), "样式表里没有让红色盖过灰色的规则");
}

/// "跟单参考"里每 1 USDT 的回报, 要和回测用的是同一个式子: 手续费从买到的份额里扣, 折成份数时要除以价格。
/// (少除这一下的话, 低价位的手续费会被低估好几倍 —— 0.05 买入时差 20 倍。)
#[test]
fn the_copy_return_charges_the_same_fee_as_the_backtest() {
    let prices = [0.05, 0.10, 0.25, 0.50, 0.75, 0.90];
    let script = page(
        "const back = (item, fade, rate) => { const one = PB.calc.copyRound(item, fade, rate); return one && one.profit / one.spent; };\
         const legs = (list, win) => {\
           const item = {win: win, buyA: 0, buySharesA: 0, sellA: 0, sellSharesA: 0, buyB: 0, buySharesB: 0, sellB: 0, sellSharesB: 0};\
           for (const [way, side, shares, price] of list) {\
             item[way + 'AB'[side]] += shares * price;\
             item[way + 'Shares' + 'AB'[side]] += shares;\
           }\
           return item;\
         };\
         const buy = (side, price, win) => legs([['buy', side, 80, price]], win);\
         const out = [];\
         for (const price of input.prices) for (const side of [0, 1]) for (const win of [0, 1, 2]) for (const fade of [false, true]) {\
           out.push({price, side, win, fade, found: back(buy(side, price, win), fade, input.rate)});\
         }\
         output({rows: out, blank: [\
           back(legs([], 1), false, input.rate),\
           back(buy(0, 0.5, null), false, input.rate),\
           back(buy(0, 0.0005, 0), false, input.rate),\
           back(buy(0, 0.0005, 0), true, input.rate)\
         ], free: back(buy(0, 0.25, 0), false, 0),\
         moves: input.moves.map(([list, win, fade, rate]) => back(legs(list, win), fade, rate))});",
    );
    // 中途卖了、反手了、两边都买的, 都照做: [成交, 谁赢, 反着做吗, 费率]
    let moves = json!([
        [[["buy", 0, 100, 0.5], ["sell", 0, 100, 0.3]], 0, false, 0],                      // 止损平掉了: 后来赢了也和它无关
        [[["buy", 0, 100, 0.5], ["sell", 0, 100, 0.3]], 0, true, 0],                       // 反着做: 0.5 买 Down, 0.7 卖掉
        [[["buy", 0, 100, 0.5], ["sell", 0, 40, 0.7]], 1, false, 0],                       // 卖了四成, 剩下的输光
        [[["buy", 0, 100, 0.4], ["buy", 1, 100, 0.5]], 1, false, 0],                       // 两边配成对: 稳拿 1
        [[["sell", 1, 100, 0.45]], 0, false, 0],                                           // 只卖 Down(拆分来的)= 按 0.55 买 Up
        [[["buy", 0, 100, 0.5], ["sell", 0, 100, 0.3]], 1, false, 0.02],                   // 两头都扣手续费
    ]);
    let Some(found) = run_node(&script, &json!({"prices": prices, "rate": 0.02, "moves": moves})) else {
        return;
    };
    let rows = found["rows"].as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), prices.len() * 2 * 3 * 2);
    for row in &rows {
        let (price, side, win) = (row["price"].as_f64().unwrap(), row["side"].as_u64().unwrap(), row["win"].as_u64().unwrap());
        let fade = row["fade"].as_bool().unwrap();
        // 反着做: 买另一个方向, 价格按 1 - p 估
        let (paid, held) = if fade { (1.0 - price, 1 - side) } else { (price, side) };
        let payout = match win {
            2 => 0.5,
            winner if winner == held => 1.0,
            _ => 0.0,
        };
        let expected = crate::analyze::settle_return(paid, 200, payout);
        let got = row["found"].as_f64().unwrap_or(f64::NAN);
        assert!((got - expected).abs() < 1e-12, "价格 {price} 方向 {side} 结果 {win} 反做 {fade}: 页面算出 {got}, 回测的算法是 {expected}");
    }
    // 手算一个: 0.10 买入、押中, 1 USDT 买到 10 份, 手续费 0.02 × 0.10 × 10 = 0.02 USDT, 折成 0.2 份, 净得 9.8 份
    let hand = rows.iter().find(|row| row["price"] == json!(0.1) && row["side"] == json!(0) && row["win"] == json!(0) && row["fade"] == json!(false)).unwrap();
    assert!((hand["found"].as_f64().unwrap() - 8.8).abs() < 1e-12, "{hand}");
    // 价格在 0.5 以上时手续费按 1 - p 算: 0.75 买入、押中, 净得 (1 / 0.75) × (1 - 0.02 × 0.25 / 0.75) 份
    let high = rows.iter().find(|row| row["price"] == json!(0.75) && row["side"] == json!(1) && row["win"] == json!(1) && row["fade"] == json!(false)).unwrap();
    assert!((high["found"].as_f64().unwrap() - ((1.0 / 0.75) * (1.0 - 0.02 * 0.25 / 0.75) - 1.0)).abs() < 1e-12, "{high}");
    // 没有成交、还没结算、价格贴着 0 或 1 的, 不估
    assert_eq!(found["blank"], json!([null, null, null, null]));
    let expected = [
        30.0 / 50.0 - 1.0,
        70.0 / 50.0 - 1.0,
        28.0 / 50.0 - 1.0,
        100.0 / 90.0 - 1.0,
        100.0 / 55.0 - 1.0,
        // 买入的手续费从份额里扣(押错了就不值钱), 卖出的扣 0.02 × 0.3 × 100 = 0.6 USDT
        (30.0 - 0.6) / 50.0 - 1.0,
    ];
    for (at, wanted) in expected.iter().enumerate() {
        let got = found["moves"][at].as_f64().unwrap_or(f64::NAN);
        assert!((got - wanted).abs() < 1e-12, "第 {} 个: 页面算出 {got}, 应该是 {wanted}", at + 1);
    }
    assert!((found["free"].as_f64().unwrap() - 3.0).abs() < 1e-12, "不收手续费时 0.25 买入押中是 3 倍: {}", found["free"]);
}

/// 磁盘快满了: 看板顶上的提示条、策略页的录制卡片各说什么; 大小怎么写。
#[test]
fn a_nearly_full_disk_is_mentioned_on_the_board_and_the_recorder_card() {
    let script = page(
        "output({\
           notes: input.disks.map(([disk, held, book]) => PB.calc.diskNote(disk, held, book)),\
           bytes: [null, NaN, 0, 1023, 1048575, 1048576, 5 * 1073741824, 1610612736, 1073741824, 1073741823].map(PB.fmt.bytes)\
         });",
    );
    const MB: u64 = 1024 * 1024;
    let disk = |free: u64, spare: u64, low: bool, full: bool| {
        json!({"total": 5120 * MB, "free": free * MB, "spare": spare * MB, "room": (free + spare) * MB, "low": low, "full": full})
    };
    let disks = json!([
        [disk(3000, 0, false, false), false, false],  // 0 空间充裕
        [null, false, false],                         // 1 读不出来(或者离线快照)
        [disk(300, 0, true, false), false, false],    // 2 紧张
        [disk(300, 0, true, false), false, true],     // 3 同上, 录制卡片
        [disk(30, 10, true, true), false, false],     // 4 见底
        [disk(30, 10, true, true), false, true],      // 5 同上, 录制卡片
        [disk(80, 0, true, false), true, false],      // 6 后台同步还停着(空间刚回升一点, 还不到恢复的线)
        [disk(80, 0, true, false), null, false],      // 7 离线: 没有后台同步
        [disk(80, 0, false, false), true, false],     // 8 后台同步停着(按它自己那一刻看到的空间), 这一刻读到的不算紧张: 照样说
    ]);
    let Some(found) = run_node(&script, &json!({"disks": disks})) else {
        return;
    };
    let tip = "可以设 PREDICT_CACHE_KEEP_DAYS(排行缓存)或 PREDICT_BOOK_KEEP_DAYS(订单簿)只保留最近几天, 或者换一块大一点的盘。";
    let book_tip = "可以设 PREDICT_BOOK_KEEP_DAYS 只保留最近几天的订单簿, 或者换一块大一点的盘。";
    let note = |text: String, full: bool| json!({"title": "磁盘快满了", "text": text, "full": full});
    let board_full = |room: &str| {
        format!("能写的空间只剩 {room}: 新的轮次先不拉了(在录订单簿的话, 订单簿也先不存), 已经缓存的照常能看; 腾出空间以后自动接着来。{tip}")
    };
    assert_eq!(
        found["notes"],
        json!([
            null,
            null,
            note(format!("还能写 300.0 MB(整块盘 5.00 GB)。{tip}"), false),
            note(format!("订单簿还能写 300.0 MB(整块盘 5.00 GB)。{book_tip}"), false),
            note(board_full("40.0 MB"), true),
            note(format!("能写的空间只剩 40.0 MB, 录制器现在不存新的订单簿(每一轮的结算结果照常记), 腾出空间以后自动接着存。{book_tip}"), true),
            note(board_full("80.0 MB"), true),
            note(format!("还能写 80.0 MB(整块盘 5.00 GB)。{tip}"), false),
            note(board_full("80.0 MB"), true),
        ])
    );
    assert_eq!(found["bytes"], json!(["–", "–", "0 KB", "1 KB", "1,024 KB", "1.0 MB", "5.00 GB", "1.50 GB", "1.00 GB", "1,024.0 MB"]));

    // 页面上用的就是它: 看板顶上(离线快照不说), 策略页的录制卡片
    let app = embedded("js/app.js");
    for used in [
        "var disk = meta.snapshot ? null : PB.calc.diskNote(PB.status.disk, sync.held, false);",
        "if (disk) nodes.banner.appendChild(h('div', { class: 'banner' }, h('strong', { class: disk.full ? 'loss' : null }, disk.title), disk.text));",
    ] {
        assert!(app.contains(used), "app.js 里没有这一句: {used}");
    }
    let strategy = embedded("js/strategy.js");
    for used in [
        "var bytes = fmt.bytes;",
        "var disk = PB.calc.diskNote(store.disk, false, true);",
        "if (disk) card.appendChild(h('p', { class: 'note card-body' + (disk.full ? ' loss' : '') }, h('strong', null, disk.title + ': '), disk.text));",
        "if (store.unresolved > 0) {",
    ] {
        assert!(strategy.contains(used), "strategy.js 里没有这一句: {used}");
    }
}

/// 打进程序里的一个页面文件(名字是相对 web/ 的)。
pub(super) fn embedded(name: &str) -> &'static str {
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
    // 页面一打开先发 2 个请求(meta、状态; 别的等页面画出来以后在后台读), 都被告知"需要登录": 只刷新一次
    assert_eq!(found["first"], json!([RELOGIN, 1, 2]));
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
