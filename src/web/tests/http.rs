//! 网页服务(离线的看板): 页面和它引用的文件、各个数据接口, 以及谁的请求可以进来(Host、来源、访问密码和登录)。
//! 每个请求都是通过真的连接发到本机随机端口上的服务。

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::py::{dumps, Json};
use crate::web::assets::Assets;
use crate::web::engine::Engine;
use crate::web::flags::{FLAG_NO, FLAG_NONE, FLAG_YES, GRAPHQL_URL};
use crate::web::http::{DEVICE_SECONDS, DEVICE_TRIES, LOGIN_CSP, LOGIN_DELAY, LOGIN_TRIES, LOGIN_WINDOW, MAX_LOGIN_BODY, PAGE_CSP, SESSION_SECONDS};
use crate::web::routes::LOGIN_MESSAGE_SLOT;
use crate::web::watch::revision;
use crate::web::{meeting_fields, record_fields, round_peer_fields, row_fields, versus_fields, Clock, MAX_ADDRESSES, MAX_BODY, MAX_FLAGS, ROUND_FIELDS};

use super::site::*;

/// 应答里的那句说明(没有就是空的)。
fn error_of(answer: &Value) -> &str {
    answer["error"].as_str().unwrap_or_default()
}

/// 看板对观察列表的回答: 列表和它的版本号。
fn listed(items: &Value) -> Value {
    json!({"items": items, "revision": revision(items.as_array().expect("观察列表是个数组"))})
}

#[test]
fn page_and_assets() {
    let board = Board::offline("http-page");
    let reply = board.get("/");
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("Content-Type"), Some("text/html; charset=utf-8"));
    let policy = reply.header("Content-Security-Policy").unwrap();
    assert!(policy.contains("script-src 'self'"));
    // 页面除了看板自己, 只允许连 predict.fun 的查询接口(看板服务被拒绝时, 由浏览器去问是不是 API 用户)
    assert!(policy.contains("connect-src 'self' https://graphql.predict.fun;"));
    assert_eq!(policy.matches("https://").count(), 1);
    assert_eq!(
        [reply.header("X-Content-Type-Options"), reply.header("X-Frame-Options"), reply.header("Cache-Control")],
        [Some("nosniff"), Some("DENY"), Some("no-store")]
    );
    let page = reply.text();
    let assets = references(&page);
    assert!(assets.len() > 5);
    for name in &assets {
        // 页面引用的每个文件都能取到
        let reply = board.get(&format!("/{name}"));
        assert_eq!(reply.status, 200, "{name}");
        assert!(!reply.body.is_empty(), "{name}");
        let expected = if name.ends_with(".css") { "text/css" } else { "text/javascript" };
        assert!(reply.header("Content-Type").is_some_and(|kind| kind.starts_with(expected)), "{name}");
    }
    // 引导里让用户复制的查询代码: 页面不引用它(不在看板里运行), 要的时候当文本取
    assert!(assets.contains(&"js/guide.js".to_string()) && !assets.iter().any(|name| name.starts_with("tools/")));
    let script = board.get("/tools/api-check.js");
    assert_eq!((script.status, script.header("Content-Type")), (200, Some("text/javascript; charset=utf-8")));
    assert!(script.text().contains("const PRESET = [/*@ADDRESSES@*/];"));
    // HEAD 只有应答头: 后面要是跟着应答体, send() 会当成多出来的字节报错
    let head = board.ask("HEAD", "/").send();
    assert_eq!((head.status, head.body.len()), (200, 0));
}

#[test]
fn scripts_and_styles_are_sent_again_only_when_they_changed() {
    let board = Board::offline("http-asset-cache");
    let first = board.get("/js/app.js");
    assert_eq!(first.status, 200);
    // 浏览器可以留一份, 但每次用之前都要来问(这样看板更新以后不会接着用旧的); 只许浏览器自己留
    assert_eq!(first.header_values("Cache-Control"), ["private, no-cache"]);
    let tag = first.header("ETag").expect("脚本应当带指纹").to_string();
    assert!(tag.starts_with("W/\"") && tag.ends_with('"') && tag.len() == 28, "{tag}");

    // 浏览器拿着留下的那份来问: 没变, 只回一句"没变", 不带内容
    let bare = tag.trim_start_matches("W/").to_string();
    for asked in [tag.clone(), bare, format!("\"0123\", {tag}"), "*".to_string()] {
        let again = board.ask("GET", "/js/app.js").header("If-None-Match", &asked).send();
        assert_eq!((again.status, again.body.len()), (304, 0), "{asked}");
        assert_eq!([again.header("Content-Length"), again.header("Content-Type"), again.header("Content-Encoding")], [None, None, None]);
        assert_eq!(
            [again.header("ETag"), again.header("Cache-Control"), again.header("X-Content-Type-Options")],
            [Some(tag.as_str()), Some("private, no-cache"), Some("nosniff")]
        );
    }
    let head = board.ask("HEAD", "/js/app.js").header("If-None-Match", &tag).send();
    assert_eq!((head.status, head.body.len()), (304, 0));
    // 留的是别的(比如看板更新以前的那份), 照常整个给
    let older = board.ask("GET", "/js/app.js").header("If-None-Match", "W/\"0123456789abcdef01234567\"").send();
    assert_eq!((older.status, older.body.len(), older.header("ETag")), (200, first.body.len(), Some(tag.as_str())));
    // 压缩着发的是同一份内容, 指纹也一样; 每个文件有自己的指纹
    let zipped = board.ask("GET", "/js/app.js").header("Accept-Encoding", "gzip").send();
    assert_eq!((zipped.header("Content-Encoding"), zipped.header("ETag")), (Some("gzip"), Some(tag.as_str())));
    let style = board.get("/app.css");
    assert!(style.header("ETag").is_some_and(|other| other != tag), "{:?}", style.header("ETag"));
    // 页面本身(没登录时同一个地址给的是登录页)和数据接口: 照旧不让留, 也从不答"没变"
    for path in ["/", "/index.html", "/api/meta", "/api/status"] {
        let reply = board.ask("GET", path).header("If-None-Match", "*").send();
        assert_eq!((reply.status, reply.header("ETag")), (200, None), "{path}");
        assert_eq!(reply.header_values("Cache-Control"), ["no-store"], "{path}");
    }

    // 设了访问密码、还没登录: 登录页用的文件一样可以答"没变"; 看板的文件得先登录, 指纹对得上也不答"没变"
    let door = board.serve(Listen { exposed: true, password: Some("long enough password"), ..Listen::default() });
    let login_style = door.ask("GET", "/login.css").host("board.example").send();
    let login_tag = login_style.header("ETag").expect("登录页的样式也带指纹").to_string();
    assert_eq!(door.ask("GET", "/login.css").host("board.example").header("If-None-Match", &login_tag).send().status, 304);
    assert_eq!(door.ask("GET", "/js/app.js").host("board.example").header("If-None-Match", &tag).send().status, 401);

    // 页面文件从目录里读的时候(--web-dir): 文件改了, 指纹跟着变, 浏览器留着的旧的不再算数
    let mut kit = Kit::new("http-asset-cache-folder");
    let root = kit.bench.dir.0.join("web");
    std::fs::create_dir_all(root.join("js")).unwrap();
    std::fs::write(root.join("js/app.js"), "// 第一版\n").unwrap();
    kit.parts.assets = Assets::Folder(root.clone());
    let board = kit.open();
    let before = board.get("/js/app.js").header("ETag").expect("指纹").to_string();
    assert_eq!(board.ask("GET", "/js/app.js").header("If-None-Match", &before).send().status, 304);
    std::fs::write(root.join("js/app.js"), "// 第二版\n").unwrap();
    let after = board.ask("GET", "/js/app.js").header("If-None-Match", &before).send();
    assert_eq!((after.status, after.text().as_str()), (200, "// 第二版\n"));
    assert!(after.header("ETag").is_some_and(|tag| tag != before));
}

#[test]
fn files_outside_the_web_folder_are_not_served() {
    let refused = |board: &Board, pages: &str| {
        let paths = [
            "/../secret.py", "/js/../../secret.py", "/%2e%2e/secret.py", "/js/%2e%2e/%2e%2e/README.md",
            "/..%2fsecret.py", "/secret.py", "/js/app.js.bak", "/js/", "/js", "/nothing.js", "/.env",
            "//etc/passwd", "/js/sub/app.js", "/index.html%00.js",
        ];
        for path in paths {
            let reply = board.get(path);
            assert_eq!(reply.status, 404, "{pages}: {path}");
            assert!(!reply.text().contains("import "), "{pages}: {path}");
            assert!(reply.json().get("error").is_some(), "{pages}: {path}");
        }
    };
    refused(&Board::offline("http-outside"), "打进程序里的页面");

    // 页面文件从目录里读的时候(--web-dir): 目录外面的、目录里面不该给的, 都真的放上一份
    let mut kit = Kit::new("http-outside-folder");
    let root = kit.bench.dir.0.clone();
    std::fs::create_dir_all(root.join("web/js/sub")).unwrap();
    for bait in ["secret.py", "README.md", "web/secret.py", "web/.env", "web/js/app.js.bak", "web/js/sub/app.js"] {
        std::fs::write(root.join(bait), "import secret\n").unwrap();
    }
    std::fs::write(root.join("web/js/app.js"), "// 页面脚本\n").unwrap();
    kit.parts.assets = Assets::Folder(root.join("web"));
    let board = kit.open();
    assert_eq!(board.get("/js/app.js").text(), "// 页面脚本\n"); // 目录里该给的照常给
    refused(&board, "目录里的页面");
}

#[test]
fn data_endpoints() {
    let board = Board::offline("http-data");
    let meta = board.get_json("/api/meta");
    assert_eq!(
        pick(&meta, &["series", "interval", "roundOffset", "today", "utcOffset", "online", "snapshot"]),
        json!([SERIES, 300, 0, "2026-12-03", 28800, false, false])
    );
    assert_eq!(pick(&meta, &["fields", "recordFields", "roundFields"]), json!([row_fields(), record_fields(), ROUND_FIELDS]));

    // 这一版的来历: 版本号、提交号(前 7 位, 可能没有)、构建时间; /api/status 里带着同一个 id(页面发现变了就提示刷新)
    let build = crate::version::build();
    assert_eq!(meta["version"], crate::version::NUMBER);
    assert_eq!(meta["build"], json!({"version": crate::version::NUMBER, "commit": build.short(), "time": build.time, "id": build.id()}));
    assert!(meta["build"]["time"].as_i64().unwrap() > 1_700_000_000);

    let status = board.get_json("/api/status");
    assert_eq!(status["build"], meta["build"]["id"]);
    assert_eq!(status["today"], "2026-12-03");
    assert_eq!(each(&status["days"], |info| pick(info, &["date", "settled"])), json!([["2026-12-03", 2]]));
    assert_eq!(status["sync"], json!({"enabled": false, "blocked": null, "held": false, "jobs": []}));
    // 缓存所在的盘还剩多少(给"磁盘快满了"的提示用)
    let disk = &status["disk"];
    assert!(disk["total"].as_u64().unwrap() > 0 && disk["free"].as_u64().unwrap() <= disk["total"].as_u64().unwrap(), "{disk}");
    assert_eq!(disk["room"].as_u64(), Some(disk["free"].as_u64().unwrap() + disk["spare"].as_u64().unwrap()));
    assert!(disk["low"].is_boolean() && disk["full"].is_boolean());

    let day = board.get_json("/api/day?date=2026-12-03");
    assert_eq!((day["settled"].as_i64(), day["rows"].as_array().map(Vec::len)), (Some(2), Some(2)));
    assert_eq!(day["signature"], status["days"][0]["signature"]);

    let found = board.get_json(&format!("/api/address?date=2026-12-03&address={ME},{STRANGER}"));
    assert_eq!(pick(&found, &["date", "fields"]), json!(["2026-12-03", record_fields()]));
    assert_eq!(each(&found["addresses"][ME.to_lowercase()], |row| row[0].clone()), json!([MIDNIGHT, MIDNIGHT + 300]));
    assert_eq!(found["addresses"][STRANGER.to_lowercase()], json!([]));

    let detail = board.get_json(&format!("/api/round?start={MIDNIGHT}"));
    assert_eq!((detail["result"].as_str(), detail["rows"].as_array().map(Vec::len)), (Some("Up"), Some(2)));
    assert_eq!(board.get_json("/api/names"), json!({"names": {}}));
    assert_eq!(board.get_json("/api/live")["enabled"], false);
}

#[test]
fn large_answers_are_compressed_only_when_the_browser_accepts_it() {
    let board = Board::offline("http-gzip");
    let reply = board.ask("GET", "/api/day?date=2026-12-03").header("Accept-Encoding", "gzip, deflate").send();
    assert_eq!((reply.status, reply.header("Content-Encoding")), (200, Some("gzip")));
    let packed: Value = serde_json::from_slice(&unzip(&reply.body)).unwrap();
    let reply = board.get("/api/day?date=2026-12-03");
    assert_eq!(reply.header("Content-Encoding"), None);
    assert_eq!(reply.json(), packed);
    assert_eq!(reply.header("Content-Length"), Some(reply.body.len().to_string().as_str()));
}

#[test]
fn bad_requests_get_a_plain_explanation() {
    let board = Board::offline("http-bad");
    let crowd: Vec<String> = (0..=MAX_ADDRESSES).map(|index| format!("0x{index:040x}")).collect();
    let too_many = format!("/api/address?date=2026-12-03&address={}", crowd.join(","));
    let not_yet = format!("/api/round?start={}", MIDNIGHT + 600);
    let cases: [(&str, u16); 23] = [
        ("/api/day", 400), ("/api/day?date=2026-13-40", 400), ("/api/day?date=12/03/2026", 400), ("/api/day?date=2099-01-01", 400),
        ("/api/day?date=0001-01-01", 400), ("/api/day?date=9999-12-31", 400), ("/api/snapshot?end=0001-01-02&days=3", 400),
        ("/api/round?start=-5", 400), ("/api/round?start=99999999999999999999999", 400), ("/api/round?start=1e9", 400),
        ("/api/address?date=2026-12-03", 400), ("/api/address?date=2026-12-03&address=0x123", 400),
        (&too_many, 400),
        ("/api/round", 400), ("/api/round?start=abc", 400), (&not_yet, 404),
        ("/api/snapshot?days=0", 400), ("/api/snapshot?days=99", 400), ("/api/snapshot?end=nope", 400),
        ("/api/nothing", 404), ("/api/", 404), ("/api/day/extra", 404), ("/api/__class__", 404),
    ];
    for (path, expected) in cases {
        let answer = board.ask("GET", path).expect(expected);
        assert!(!error_of(&answer).is_empty(), "{path}");
        assert!(!error_of(&answer).contains("panicked"), "{path}"); // 是好好拒绝的, 不是代码中断了
    }
    assert_eq!(board.post("/api/day", &json!({})).send().status, 404);
    assert_eq!(board.post("/index.html", &json!({})).send().status, 404);

    // 日期、地址的前后不能多出任何东西: 结尾多一个换行(%0A)也不认
    let padded = [
        ("/api/day?date=2026-12-03%0A", "日期要写成 YYYY-MM-DD"),
        ("/api/day?date=2026-12-03%0D%0A", "日期要写成 YYYY-MM-DD"),
        ("/api/day?date=%0A2026-12-03", "日期要写成 YYYY-MM-DD"),
        ("/api/day?date=2026-12-03%20", "日期要写成 YYYY-MM-DD"),
        ("/api/snapshot?end=2026-12-03%0A", "日期要写成 YYYY-MM-DD"),
        ("/api/versus?date=2026-12-03%0A&address=0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1", "日期要写成 YYYY-MM-DD"),
        ("/api/versus?date=2026-12-03&address=0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1%0A", "地址应当是 0x 开头"),
        ("/api/versus?date=2026-12-03&address=%0A0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1", "地址应当是 0x 开头"),
        ("/api/versus?date=2026-12-03&address=0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1%20", "地址应当是 0x 开头"),
        (
            "/api/versus?date=2026-12-03&address=0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1&peer=0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2%0A",
            "地址应当是 0x 开头",
        ),
    ];
    for (path, expected) in padded {
        let answer = board.ask("GET", path).expect(400);
        assert!(error_of(&answer).starts_with(expected), "{path}: {}", error_of(&answer));
    }
    assert!(crate::web::is_address("0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"));
    for wrong in [
        "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1\n",
        "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1\r\n",
        "\n0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        " 0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a",
        "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a",
        "0Xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        "0xg1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        "",
    ] {
        assert!(!crate::web::is_address(wrong), "{wrong:?}");
    }
    assert!(crate::web::parse_iso_day("2026-12-03").is_ok());
    for wrong in ["2026-12-03\n", "\n2026-12-03", "2026-12-03 ", "2026-2-3", "2026-02-30", "20261203", ""] {
        assert!(crate::web::parse_iso_day(wrong).is_err(), "{wrong:?}");
    }
}

#[test]
fn requests_for_another_host_are_refused() {
    let board = Board::offline("http-host");
    let port = board.port;
    // 最后一个是空的 Host(冒号后面只有空格)
    for host in ["evil.example".to_string(), format!("evil.example:{port}"), "127.0.0.1:1".to_string(), " ".to_string()] {
        assert_eq!(board.ask("GET", "/api/meta").host(&host).send().status, 403, "{host:?}");
        assert_eq!(board.ask("GET", "/").host(&host).send().status, 403, "{host:?}");
    }
    for host in [format!("localhost:{port}"), format!("LOCALHOST:{port}"), format!("[::1]:{port}")] {
        assert_eq!(board.ask("GET", "/api/meta").host(&host).send().status, 200, "{host}");
    }
}

#[test]
fn watchlist_can_be_saved_from_the_page_only() {
    let board = Board::offline("http-watch");
    let port = board.port;
    let origin = format!("http://127.0.0.1:{port}");
    let items = json!([{"address": ME, "label": "做市商", "note": "", "addedAt": 5}]);
    let saved = board.post("/api/watchlist", &json!({"items": items})).header("Origin", &origin).expect(200);
    assert_eq!(saved, listed(&items));
    assert_eq!(board.get_json("/api/watchlist"), listed(&items));
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&board.watch_path).unwrap()).unwrap();
    assert_eq!(stored, json!({"items": items}));

    // 别的网站: 表单发不出 application/json, 脚本发的请求带着它自己的来源
    let next_port = format!("http://127.0.0.1:{}", u32::from(port) + 1);
    let other_name = format!("http://localhost:{port}");
    let longer_name = format!("http://127.0.0.1:{port}.evil.example");
    let json_type = ("Content-Type", "application/json");
    let refused: [(&[(&str, &str)], u16); 9] = [
        (&[("Content-Type", "text/plain")], 400),
        (&[("Content-Type", "application/x-www-form-urlencoded")], 400),
        (&[("Content-Type", "")], 400),
        (&[json_type, ("Origin", "http://evil.example")], 403),
        (&[json_type, ("Origin", "https://evil.example")], 403),
        (&[json_type, ("Origin", next_port.as_str())], 403),
        (&[json_type, ("Origin", other_name.as_str())], 403), // 和这次请求的 Host 不是同一个
        (&[json_type, ("Origin", longer_name.as_str())], 403),
        (&[json_type, ("Origin", "null")], 403),
    ];
    for (headers, expected) in refused {
        let reply = board.ask("POST", "/api/watchlist").json(&json!({"items": []})).headers(headers).send();
        assert_eq!(reply.status, expected, "{headers:?}");
    }
    let broken: [&[u8]; 4] = [b"{broken", b"[]", br#"{"items": [{"address": "nope"}]}"#, br#"{"items": "x"}"#];
    for body in broken {
        let reply = board.ask("POST", "/api/watchlist").body(body).header("Content-Type", "application/json").send();
        assert_eq!(reply.status, 400, "{}", String::from_utf8_lossy(body));
    }
    let reply = board.ask("POST", "/api/watchlist").body(&vec![b'x'; MAX_BODY + 1]).header("Content-Type", "application/json").send();
    assert_eq!(reply.status, 400);
    assert_eq!(board.get_json("/api/watchlist"), listed(&items)); // 这些请求一个都没生效
}

/// 备注名: 页面每次只发改了的那几个地址, 看板交回整份; 起名字不会加入观察列表。
/// 和观察列表一样, 只收这个看板自己的页面(或者不带来源的脚本)发来的。
#[test]
fn remark_names_are_saved_a_few_at_a_time_from_the_page_only() {
    let board = Board::offline("http-remarks");
    let origin = format!("http://127.0.0.1:{}", board.port);
    let path = board.bench.dir.0.join("remarks.json");
    assert_eq!(board.get_json("/api/remarks"), json!({"names": {}}));
    let saved = board.post("/api/remarks", &json!({"set": {recased(ME): "  甲 ", ME2: "乙"}})).header("Origin", &origin).expect(200);
    assert_eq!(saved, json!({"names": {ME: "甲", ME2: "乙"}}));
    // 另一个页面只改它自己的那几个: 前面存的不会被盖掉
    let saved = board.post("/api/remarks", &json!({"set": {ME2: "", OTHER: "丙"}})).expect(200);
    assert_eq!(saved, json!({"names": {ME: "甲", OTHER: "丙"}}));
    assert_eq!(board.get_json("/api/remarks"), saved);
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored, saved);
    assert_eq!(board.get_json("/api/watchlist")["items"], json!([]));

    let json_type = ("Content-Type", "application/json");
    let refused: [(&[(&str, &str)], u16); 3] = [
        (&[("Content-Type", "text/plain")], 400),
        (&[json_type, ("Origin", "http://evil.example")], 403),
        (&[json_type, ("Origin", "null")], 403),
    ];
    for (headers, expected) in refused {
        let reply = board.ask("POST", "/api/remarks").json(&json!({"set": {ME: ""}})).headers(headers).send();
        assert_eq!(reply.status, expected, "{headers:?}");
    }
    let broken: [&[u8]; 6] = [
        b"{broken",
        b"[]",
        br#"{"names": {}}"#,
        br#"{"set": ["0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"]}"#,
        br#"{"set": {"nope": "x"}}"#,
        br#"{"set": {"0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1": 1}}"#,
    ];
    for body in broken {
        let reply = board.ask("POST", "/api/remarks").body(body).header("Content-Type", "application/json").send();
        assert_eq!(reply.status, 400, "{}", String::from_utf8_lossy(body));
        let answer: Value = serde_json::from_slice(&reply.body).unwrap();
        assert!(answer["error"].as_str().is_some_and(|text| !text.is_empty()), "{answer}");
    }
    assert_eq!(board.get_json("/api/remarks"), saved); // 这些请求一个都没生效
}

/// 两个页面同时开着: 带着旧版本号来存的不覆盖, 回答 409 和现在的列表(页面在它上面把自己的改动重做一遍再存)。
/// 没带版本号的(旧页面)照旧直接存; 版本号不是字符串的不收。
#[test]
fn a_page_holding_an_old_version_gets_the_current_list_back() {
    let board = Board::offline("http-watch-version");
    let origin = format!("http://127.0.0.1:{}", board.port);
    let empty = board.get_json("/api/watchlist");
    assert_eq!(empty, listed(&json!([])));
    let first = json!([{"address": ME, "label": "甲", "note": "", "addedAt": 5}]);
    let saved = board.post("/api/watchlist", &json!({"items": first, "base": empty["revision"]})).header("Origin", &origin).expect(200);
    assert_eq!(saved, listed(&first));

    // 另一个页面还拿着空列表的版本号
    let other = json!([{"address": OTHER, "label": "乙", "note": "", "addedAt": 6}]);
    let reply = board.post("/api/watchlist", &json!({"items": other, "base": empty["revision"]})).header("Origin", &origin).send();
    assert_eq!(reply.status, 409);
    let answer = reply.json();
    assert_eq!((&answer["items"], &answer["revision"]), (&first, &saved["revision"]));
    assert_eq!(error_of(&answer), "观察列表刚被别的页面改过");
    assert_eq!(board.get_json("/api/watchlist"), listed(&first));

    // 带上现在的版本号就存得上
    let both = json!([first[0], other[0]]);
    let again = board.post("/api/watchlist", &json!({"items": both, "base": answer["revision"]})).header("Origin", &origin).expect(200);
    assert_eq!(again, listed(&both));
    // 不带版本号的(旧页面、脚本): 少了已有的地址就不存, 交回现在的那份(409); 只加不减的照存
    let none = board.post("/api/watchlist", &json!({"items": first, "base": null})).header("Origin", &origin).send();
    assert_eq!((none.status, none.json()["items"].as_array().map(Vec::len)), (409, Some(2)));
    let added = board.post("/api/watchlist", &json!({"items": both})).header("Origin", &origin).expect(200);
    assert_eq!(added, listed(&both));
    for base in [json!(5), json!(["x"]), json!({"a": 1}), json!(true)] {
        let reply = board.post("/api/watchlist", &json!({"items": both, "base": base})).header("Origin", &origin).send();
        assert_eq!(reply.status, 400, "{base}");
        assert!(error_of(&reply.json()).contains("版本号"), "{base}");
    }
    assert_eq!(board.get_json("/api/watchlist"), listed(&both));
}

/// 托管平台、带 Host 转发的反向代理: 页面是 https 的, 到看板的请求是 http, Host 是对外的域名。
#[test]
fn behind_an_https_proxy_that_passes_the_host_along() {
    let board = Board::offline("http-proxy");
    // 测试里不真的对外监听: 端口照旧只开在 127.0.0.1 上, 只把来路检查换成对外监听(--host 0.0.0.0)时的样子
    let door = board.serve(Listen { exposed: true, ..Listen::default() });
    let items = json!([{"address": ME, "label": "", "note": "", "addedAt": 5}]);
    let accepted = [
        ("board.example", "https://board.example"),
        ("board.example:8443", "https://board.example:8443"),
        ("Board.Example", "https://board.example"),
        ("board.example", "http://board.example"),
    ];
    for (host, origin) in accepted {
        let saved = door.post("/api/watchlist", &json!({"items": items})).header("Origin", origin).host(host).expect(200);
        assert_eq!(saved, listed(&items), "{host} {origin}");
    }
    assert_eq!(door.ask("GET", "/").host("board.example").send().status, 200);
    let refused = [
        ("board.example", "https://evil.example"),
        ("board.example", "https://board.example:8443"),
        ("board.example", "https://board.example.evil.example"),
        ("board.example", "null"),
    ];
    for (host, origin) in refused {
        let reply = door.post("/api/watchlist", &json!({"items": []})).header("Origin", origin).host(host).send();
        assert_eq!(reply.status, 403, "{host} {origin}");
        // 提示里说了该怎么配
        assert!(error_of(&reply.json()).contains("--public-url"), "{host} {origin}");
    }
    assert_eq!(board.get_json("/api/watchlist"), listed(&items));
}

/// 只监听本机、前面放反向代理: 用 --public-url 写明网页实际的地址。
#[test]
fn public_url_names_the_address_the_page_is_opened_at() {
    let board = Board::offline("http-public");
    let reply = board.ask("GET", "/").host("board.example").send(); // 没写的时候, 转发过来的域名不认
    assert_eq!(reply.status, 403);
    assert!(error_of(&reply.json()).contains("--public-url"));
    // 代理把 Host 换成了本机地址: 来源对不上
    let reply = board.post("/api/watchlist", &json!({"items": []})).header("Origin", "https://board.example").send();
    assert_eq!(reply.status, 403);

    let door = board.serve(Listen { public_urls: &["https://Board.Example/", "http://10.0.0.5:8080"], ..Listen::default() });
    let local = format!("127.0.0.1:{}", door.port);
    let local_origin = format!("http://{local}");
    let named: BTreeSet<String> = ["https://board.example", "http://10.0.0.5:8080"].into_iter().map(String::from).collect();
    assert_eq!(door.gate().allowed_origins, named);
    let items = json!([{"address": ME, "label": "", "note": "", "addedAt": 5}]);
    let accepted = [
        ("board.example", "https://board.example"), // 代理把原来的 Host 转发过来(nginx: proxy_set_header Host $host)
        ("board.example:443", "https://board.example"),
        (local.as_str(), "https://board.example"), // 代理没有转发 Host(nginx 的默认行为)
        ("10.0.0.5:8080", "http://10.0.0.5:8080"),
        ("10.0.0.5", "http://10.0.0.5:8080"),    // $host 不带端口
        (local.as_str(), local_origin.as_str()), // 在服务器本机直接打开, 照旧
    ];
    for (host, origin) in accepted {
        assert_eq!(door.ask("GET", "/api/meta").host(host).send().status, 200, "{host}");
        let saved = door.post("/api/watchlist", &json!({"items": items})).header("Origin", origin).host(host).expect(200);
        assert_eq!(saved, listed(&items), "{host} {origin}");
    }
    for host in ["evil.example", "board.example.evil.example", "board.example:8443", "10.0.0.6:8080"] {
        assert_eq!(door.ask("GET", "/api/meta").host(host).send().status, 403, "{host}");
    }
    let refused = [
        (local.as_str(), "https://evil.example"),
        (local.as_str(), "http://board.example"),
        ("board.example", "https://evil.example"),
        (local.as_str(), "https://board.example:8443"),
        (local.as_str(), "http://10.0.0.5"),
        (local.as_str(), "null"),
    ];
    for (host, origin) in refused {
        let reply = door.post("/api/watchlist", &json!({"items": []})).header("Origin", origin).host(host).send();
        assert_eq!(reply.status, 403, "{host} {origin}");
    }
    assert_eq!(board.get_json("/api/watchlist"), listed(&items));
}

/// 没设访问密码(上面所有测试都是这样): 没有登录这回事。
#[test]
fn without_a_password_nobody_logs_in() {
    let board = Board::offline("http-no-password");
    assert!(!board.door.gate().locked());
    assert_eq!(board.get_json("/api/meta")["login"], false); // 页面不会给出"退出登录"
    // 交密码的地方、退出登录的接口都不存在
    assert_eq!(board.door.login("whatever it is").send().status, 404);
    assert_eq!(board.post("/api/logout", &json!({})).send().status, 404);
    assert_eq!(board.get("/login").status, 404);
    // 带着"上次输错了"的地址打开的也是看板, 谁也不会收到 Cookie
    let page = board.get("/?login=wrong");
    assert!(page.status == 200 && page.text().contains("id=\"app\"") && !page.text().contains("id=\"login\""));
    assert_eq!(page.header("Set-Cookie"), None);
    assert_eq!(board.door.gate().session_token(4_000_000_000), None);
    assert!(!board.door.gate().session_valid("v1.4000000000.00", 0));
}

/// 设了访问密码: 没登录时打开看板, 出来的是登录页 —— 只有一个密码框, 没有用户名; 别的什么都取不到。
#[test]
fn login_page_stands_in_front_of_the_board() {
    let board = Board::offline("http-login-page");
    let door = board.serve(Listen { exposed: true, password: Some("long enough password"), ..Listen::default() });
    assert!(door.gate().locked());

    let plain = door.ask("GET", "/").host("board.example").send();
    assert_eq!((plain.status, plain.header("Content-Type")), (200, Some("text/html; charset=utf-8")));
    // 不发 WWW-Authenticate: 发了的话浏览器会弹它自己的登录框(那个框里有"用户名")
    assert_eq!(plain.header("WWW-Authenticate"), None);
    assert_eq!(plain.header("Set-Cookie"), None);
    // 登录页要能把表单交回看板; 这两样应答头各只有一份(两份都发的话, 浏览器按更严的那份办, 表单就交不出去了)
    assert_eq!(plain.header_values("Content-Security-Policy"), [LOGIN_CSP]);
    assert!(LOGIN_CSP.contains("form-action 'self'") && LOGIN_CSP.contains("default-src 'none'") && !LOGIN_CSP.contains("connect-src"));
    assert_eq!(plain.header_values("Referrer-Policy"), ["same-origin"]);
    assert_eq!([plain.header("X-Frame-Options"), plain.header("Cache-Control")], [Some("DENY"), Some("no-store")]);
    let page = plain.text();
    assert!(page.contains(r#"<form id="login" method="post" action="/login">"#), "{page}");
    assert_eq!(page.matches("<input").count(), 1, "只应当有一个输入框");
    assert!(page.contains(r#"name="password" type="password" autocomplete="current-password""#), "{page}");
    for absent in ["id=\"app\"", "username", "用户名", "type=\"text\"", LOGIN_MESSAGE_SLOT] {
        assert!(!page.contains(absent), "登录页里不该有 {absent}");
    }
    assert!(page.contains(r#"<p id="message" class="error" role="alert"></p>"#)); // 还没输错过: 那句提示是空的
    // 登录页只引用它自己的两个文件, 没登录也取得到
    assert_eq!(references(&page), ["/login.js", "/login.css"]);
    for (path, kind) in [("/login.js", "text/javascript; charset=utf-8"), ("/login.css", "text/css; charset=utf-8")] {
        let reply = door.ask("GET", path).host("board.example").send();
        assert_eq!((reply.status, reply.header("Content-Type")), (200, Some(kind)), "{path}");
        assert!(!reply.body.is_empty());
    }
    // 同一个登录页: /index.html、HEAD、带着别的参数
    for path in ["/index.html", "/?login=", "/?login=other", "/?login=%3Cscript%3Ealert(1)%3C/script%3E", "/?x=1"] {
        assert_eq!(door.ask("GET", path).host("board.example").send().body, plain.body, "{path}"); // 网址里的东西不会被写进页面
    }
    let head = door.ask("HEAD", "/").host("board.example").send();
    assert_eq!((head.status, head.body.len(), head.header_values("Content-Security-Policy")), (200, 0, vec![LOGIN_CSP]));
    // 上一次为什么没登录成
    let wrong = door.ask("GET", "/?login=wrong").host("board.example").send().text();
    assert!(wrong.contains(r#"role="alert">密码不对, 再输一次。</p>"#), "{wrong}");
    let busy = door.ask("GET", "/?login=busy").host("board.example").send().text();
    assert!(busy.contains(r#"role="alert">密码输错的次数太多了, 请过一分钟再试。</p>"#), "{busy}");
    // 直接打开交表单的那个地址: 送回首页
    let stray = door.ask("GET", "/login").host("board.example").send();
    assert_eq!((stray.status, stray.header("Location")), (303, Some("/")));

    // 没登录时别的什么都不给: 页面文件、数据、引导里的查询代码、登录页的原文
    let old_way = format!("Basic {}", STANDARD.encode("me:long enough password")); // 以前是浏览器弹框(HTTP Basic), 现在不认了
    let stale: [&[(&str, &str)]; 6] = [
        &[],
        &[("Authorization", old_way.as_str())],
        &[("Cookie", "predict_session=")],
        &[("Cookie", "predict_session=long enough password")],
        &[("Cookie", "predict_session=v1.4000000000.0000000000000000000000000000000000000000000000000000000000000000")],
        &[("Cookie", "other=1; theme=dark")],
    ];
    let guarded = [
        "/api/meta", "/api/status", "/js/util.js", "/app.css", "/tools/api-check.js", "/api/watchlist", "/login.html", "/nope", "/api/snapshot",
        "/api/totals?end=2026-12-03&days=3", "/api/addresses?days=3",
    ];
    for path in guarded {
        for headers in stale {
            let reply = door.ask("GET", path).host("board.example").headers(headers).send();
            assert_eq!(reply.status, 401, "{path} {headers:?}");
            assert_eq!(reply.json(), json!({"error": "需要登录"}), "{path}");
            assert_eq!((reply.header("WWW-Authenticate"), reply.header("Set-Cookie")), (None, None), "{path}");
        }
    }
    // 探活的地址不用登录, 只答一句 ok
    for headers in stale {
        let alive = door.ask("GET", "/healthz").host("board.example").headers(headers).send();
        assert_eq!((alive.status, alive.text()), (200, "ok\n".to_string()), "{headers:?}");
        assert_eq!(alive.header("Set-Cookie"), None);
    }
    assert_eq!(door.post("/healthz", &json!({})).host("board.example").send().status, 401);
    for headers in &stale[1..] {
        // 带着不作数的东西打开首页: 还是登录页
        assert_eq!(door.ask("GET", "/").host("board.example").headers(headers).send().body, plain.body, "{headers:?}");
    }
    let items = json!([{"address": ME, "label": "", "note": "", "addedAt": 5}]);
    let unsigned = door.post("/api/watchlist", &json!({"items": items})).header("Origin", "https://board.example").host("board.example").send();
    assert_eq!(unsigned.status, 401);
    assert_eq!(board.get_json("/api/watchlist"), listed(&json!([]))); // 没登录的保存没有生效
    assert_eq!(door.post("/api/logout", &json!({})).host("board.example").send().status, 401);
}

/// 输对密码, 浏览器拿到一个 Cookie; 之后带着它, 页面、数据、保存都照常。
/// 放在反向代理后面、代理又没有转告"浏览器走的是不是 HTTPS"时: --public-url 写明了是 https 的地址, Cookie 照样标上 Secure。
#[test]
fn a_board_declared_https_marks_its_cookie_secure() {
    let board = Board::offline("http-secure");
    let secret = "correct horse";
    let urls = ["https://board.example", "https://other.example:8443", "http://plain.example"];
    let door = board.serve(Listen { exposed: true, public_urls: &urls, password: Some(secret), ..Listen::default() });
    let marked = |host: &str, headers: &[(&str, &str)]| {
        let reply = door.login(secret).host(host).headers(headers).send();
        let set = reply.header("Set-Cookie").unwrap_or_else(|| panic!("{host}: 密码对了却没有发 Cookie")).to_string();
        assert!(set.starts_with("predict_session=v2."), "{set}");
        match set.rsplit_once("; HttpOnly; SameSite=Lax") {
            Some((_, "")) => false,
            Some((_, "; Secure")) => true,
            _ => panic!("{host}: Cookie 的样子不对: {set}"),
        }
    };
    // 代理什么都没说, 浏览器也没带来源: 看这次请求的 Host 是不是写明的 https 地址(默认端口写不写出来都算, 不分大小写)
    for host in ["board.example", "BOARD.Example", "board.example:443", "other.example:8443"] {
        assert!(marked(host, &[]), "{host}");
    }
    // 不是写明的 https 地址: 写的是 http 的、端口不一样的、直接连本机的、没写过的
    let local = format!("127.0.0.1:{}", door.port);
    for host in ["plain.example", "other.example", "other.example:443", "board.example:80", "board.example:8443", local.as_str(), "elsewhere.example"] {
        assert!(!marked(host, &[]), "{host}");
    }
    // 有人明说了走的是 http: 不去猜(标错了的话, 用 http 打开看板的浏览器存不下 Cookie, 就登录不上了)
    let plain: [&[(&str, &str)]; 4] = [
        &[("X-Forwarded-Proto", "http")],
        &[("Origin", "http://board.example")],
        &[("X-Forwarded-Proto", "http, https")],
        &[("X-Forwarded-Proto", "ws")],
    ];
    for headers in plain {
        assert!(!marked("board.example", headers), "{headers:?}");
    }
    // 明说了是 https 的, 当然还是标
    assert!(marked("board.example", &[("X-Forwarded-Proto", "https")]));
    assert!(marked("plain.example", &[("Origin", "https://board.example")]));
}

#[test]
fn right_password_opens_the_board() {
    let board = Board::offline("http-login");
    // 密码里可以有空格、冒号、加号、百分号、等号、& 和中文; 平台的变量框里多带的空白不算
    let secret = "对的密码 horse:battery+50%&a=b";
    let typed = format!("  {secret}\n");
    let door = board.serve(Listen { exposed: true, password: Some(&typed), ..Listen::default() });
    // 服务里只留摘要, 不留原文: 留下的正是去掉两头空白后那个密码的 SHA-256
    let digest = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
    assert_eq!(door.gate().password_digest.as_ref().map(|kept| &kept[..]), Some(digest.as_ref()));
    let now = board.bench.clock.get() as i64;

    // 输错的各种样子: 都是送回登录页并说"输错了", 不发 Cookie
    let wrong = [
        "wrong password".to_string(),
        String::new(),
        secret[..secret.len() - 1].to_string(),
        format!("{secret}x"),
        secret.to_uppercase(),
        secret.replace(' ', ""),
        secret.replace('+', " "),
    ];
    for guess in &wrong {
        let reply = door.login(guess).host("board.example").send();
        assert_eq!((reply.status, reply.header("Location"), reply.header("Set-Cookie")), (303, Some("/?login=wrong"), None), "{guess:?}");
        assert!(reply.body.is_empty());
    }
    let named = |form: &str| door.ask("POST", "/login").host("board.example").header("Content-Type", "application/x-www-form-urlencoded").body(form.as_bytes()).send();
    // 表单里没有 password 这一项、写成了别的名字、是空的: 都算输错
    for form in ["", "username=me", "pass=long", "password", "password=", "Password=x"] {
        assert_eq!(named(form).header("Location"), Some("/?login=wrong"), "{form}");
    }

    // 输对了: 送回首页, 带着 Cookie
    let granted = door.login(secret).host("board.example").send();
    assert_eq!((granted.status, granted.header("Location")), (303, Some("/")));
    assert_eq!(granted.header("WWW-Authenticate"), None);
    let set = granted.header("Set-Cookie").expect("输对了应当发 Cookie").to_string();
    // 30 天; 页面里的脚本读不到(HttpOnly); 别的网站发起的请求不带它(SameSite); 这里是 http, 不标 Secure
    let token = set.strip_prefix("predict_session=").and_then(|rest| rest.strip_suffix("; Path=/; Max-Age=2592000; HttpOnly; SameSite=Lax"));
    let token = token.unwrap_or_else(|| panic!("Cookie 的样子不对: {set}")).to_string();
    assert_eq!(SESSION_SECONDS, 30 * 86_400);
    // Cookie 里是"到什么时候为止"、一个随机的编号和签名, 没有密码, 也没有密码的摘要
    let parts: Vec<&str> = token.split('.').collect();
    let [version, stamp, serial, tag] = parts[..] else { panic!("凭证的样子不对: {token}") };
    assert_eq!((version, stamp), ("v2", (now + SESSION_SECONDS).to_string().as_str()));
    let lower_hex = |text: &str, length: usize| text.len() == length && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    assert!(lower_hex(serial, 32) && lower_hex(tag, 64), "{token}");
    let digest_hex: String = digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(!set.contains(secret) && !set.contains("horse") && !set.contains(&digest_hex));
    // 头一回在这个浏览器上登录成功, 另外还发一个"认得这个浏览器"的 Cookie(见 a_browser_that_logged_in_before_is_counted_on_its_own):
    // 只在交密码时带回来(Path=/login), 留 400 天; 里面是随机的编号和签名, 同样没有密码
    let both = granted.header_values("Set-Cookie");
    assert_eq!((both.len(), both[0]), (2, set.as_str()));
    let device = both[1].strip_suffix("; Path=/login; Max-Age=34560000; HttpOnly; SameSite=Lax").unwrap_or_else(|| panic!("第二个 Cookie 的样子不对: {}", both[1]));
    assert_eq!(DEVICE_SECONDS, 400 * 86_400);
    let (id, signature) = device.strip_prefix("predict_device=v1.").and_then(|rest| rest.split_once('.')).expect("第二个 Cookie 的样子不对");
    let is_hex = |text: &str, length: usize| text.len() == length && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    assert!(is_hex(id, 32) && is_hex(signature, 64), "{device}");
    assert!(!device.contains(secret) && !device.contains(&digest_hex) && !device.contains(tag));
    // 两头多带的空白不算(和读环境变量时一样); 同名的字段给了几个时认第一个; 别的字段不管
    assert!(door.login(&format!(" {secret}\t")).host("board.example").send().cookie().is_some());
    let encoded = String::from_utf8(door.login(secret).bytes()).unwrap();
    let form = encoded.rsplit("\r\n\r\n").next().unwrap();
    assert!(form.starts_with("password=%E5%AF%B9") && form.contains("+horse%3Abattery%2B50%25%26a%3Db"), "{form}");
    assert!(named(&format!("remember=1&{form}&password=other")).cookie().is_some());
    assert!(named(&format!("password=other&{form}")).cookie().is_none());

    // 浏览器是经 HTTPS 打开的(反向代理这么说, 或者浏览器带来的来源是 https 的): Cookie 标上 Secure
    let secure: [&[(&str, &str)]; 4] = [
        &[("X-Forwarded-Proto", "https")],
        &[("X-Forwarded-Proto", "HTTPS , http")],
        &[("Origin", "https://board.example")],
        &[("Origin", "https://board.example"), ("X-Forwarded-Proto", "http")],
    ];
    for headers in secure {
        let set = door.login(secret).host("board.example").headers(headers).send().header("Set-Cookie").map(str::to_string);
        assert!(set.as_deref().is_some_and(|set| set.ends_with("; HttpOnly; SameSite=Lax; Secure")), "{headers:?}: {set:?}");
    }
    let insecure: [&[(&str, &str)]; 3] = [&[("X-Forwarded-Proto", "http")], &[("Origin", "http://board.example")], &[("X-Forwarded-Proto", "http, https")]];
    for headers in insecure {
        let set = door.login(secret).host("board.example").headers(headers).send().header("Set-Cookie").map(str::to_string);
        assert!(set.as_deref().is_some_and(|set| set.ends_with("; HttpOnly; SameSite=Lax")), "{headers:?}: {set:?}");
    }

    // 带着 Cookie: 首页是看板(平常那套应答头), 数据、页面文件都取得到
    let cookie = granted.cookie().unwrap();
    assert_eq!(cookie, format!("predict_session={token}"));
    let page = door.ask("GET", "/").host("board.example").header("Cookie", &cookie).send();
    assert_eq!(page.status, 200);
    assert!(page.text().contains("id=\"app\"") && !page.text().contains("id=\"login\""));
    assert_eq!(page.header_values("Content-Security-Policy"), [PAGE_CSP]);
    assert!(PAGE_CSP.contains("form-action 'none'"));
    assert_eq!(page.header_values("Referrer-Policy"), ["no-referrer"]);
    let meta = door.ask("GET", "/api/meta").host("board.example").header("Cookie", &cookie).expect(200);
    assert_eq!(meta["login"], true); // 页面据此给出"退出登录"
    for path in ["/js/util.js", "/app.css", "/tools/api-check.js", "/?login=wrong", "/index.html"] {
        let reply = door.ask("GET", path).host("board.example").header("Cookie", &cookie).send();
        assert_eq!((reply.status, reply.header("Set-Cookie")), (200, None), "{path}");
        assert!(!reply.text().contains("id=\"login\""), "{path}");
    }
    // Cookie 和别的 Cookie 混在一起、分成几个请求头、同名的有好几个(只要有一个作数): 都认
    let mixed = [
        vec![("Cookie", format!("theme=dark; {cookie}; other=1"))],
        vec![("Cookie", format!("theme=dark;{cookie}"))],
        vec![("Cookie", "theme=dark".to_string()), ("Cookie", cookie.clone())],
        vec![("Cookie", format!("predict_session=stale; {cookie}"))],
    ];
    for headers in &mixed {
        let pairs: Vec<(&str, &str)> = headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
        assert_eq!(door.ask("GET", "/api/meta").host("board.example").headers(&pairs).send().status, 200, "{headers:?}");
    }
    // 名字得一模一样
    for other in [cookie.replace("predict_session", "Predict_Session"), cookie.replace("predict_session", "xpredict_session"), format!("session={token}")] {
        assert_eq!(door.ask("GET", "/api/meta").host("board.example").header("Cookie", &other).send().status, 401, "{other}");
    }

    // 保存: 登录了才行, 而且照样挡跨站请求
    let items = json!([{"address": ME, "label": "", "note": "", "addedAt": 5}]);
    let signed = [("Cookie", cookie.as_str()), ("Origin", "https://board.example")];
    let saved = door.post("/api/watchlist", &json!({"items": items})).host("board.example").headers(&signed).expect(200);
    assert_eq!(saved, listed(&items));
    let cross = [("Cookie", cookie.as_str()), ("Origin", "https://evil.example")];
    assert_eq!(door.post("/api/watchlist", &json!({"items": []})).host("board.example").headers(&cross).send().status, 403);
    assert_eq!(board.get_json("/api/watchlist"), listed(&items));
    // 已经登录的人直接打开交表单的那个地址: 送回首页
    let stray = door.ask("GET", "/login").host("board.example").header("Cookie", &cookie).send();
    assert_eq!((stray.status, stray.header("Location")), (303, Some("/")));

    // 退出登录。只有看板自己的页面能让人退出: 别的网站发起的不算, 登录还在
    let pushed = door.post("/api/logout", &json!({})).host("board.example").headers(&cross).send();
    assert_eq!((pushed.status, pushed.header("Set-Cookie")), (403, None));
    let seen = |cookie: &str| door.ask("GET", "/api/meta").host("board.example").header("Cookie", cookie).send().status;
    assert_eq!(seen(&cookie), 200);
    let leave = door.post("/api/logout", &json!({})).host("board.example").headers(&signed).send();
    assert_eq!((leave.status, leave.json()), (200, json!({"ok": true})));
    // 让这个浏览器把 Cookie 删掉(认得这个浏览器的那个 Cookie 不动)
    assert_eq!(leave.header_values("Set-Cookie"), ["predict_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax; Secure"]);
    // 而且这个凭证从此作废: 别处(另一个标签页、被人抄走的)留着的同一个凭证也不能再用了
    assert_eq!(seen(&cookie), 401);
    assert!(!door.gate().session_valid(&token, now));
    let page = door.ask("GET", "/").host("board.example").header("Cookie", &cookie).send();
    assert!(page.status == 200 && page.text().contains("id=\"login\""));
    assert_eq!(door.post("/api/logout", &json!({})).host("board.example").headers(&signed).send().status, 401);
    // 马上重新登录(钟还停在同一秒): 拿到的是另一个凭证, 能用 —— 不会正好又是刚作废的那一个
    let renewed = door.login(secret).host("board.example").send().cookie().expect("重新登录应当成功");
    assert_ne!(renewed, cookie);
    assert_eq!((seen(&renewed), seen(&cookie)), (200, 401));
    // 同一秒里另一个浏览器也登录了: 各拿各的凭证, 到期时间一样、编号不一样
    let elsewhere = door.login(secret).host("board.example").send().cookie().expect("另一个浏览器登录应当成功");
    let stamp_of = |cookie: &str| cookie.split('.').nth(1).map(str::to_string);
    assert!(elsewhere != renewed && stamp_of(&elsewhere) == stamp_of(&renewed), "{elsewhere} / {renewed}");
    // 不是经 HTTPS 打开的: 删 Cookie 的那句话不带 Secure
    let leave = door.post("/api/logout", &json!({})).host("board.example").header("Cookie", &renewed).send();
    assert_eq!(leave.header_values("Set-Cookie"), ["predict_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"]);
    assert_eq!(seen(&renewed), 401);
    // 这一个退出了, 同一秒登录的那一个不受牵连
    assert_eq!(seen(&elsewhere), 200);
    let third = door.login(secret).host("board.example").send().cookie().expect("重新登录应当成功");
    assert!(third != cookie && third != renewed && third != elsewhere && seen(&third) == 200);

    // 看板重启(同一个密码再起一个服务)以后, 退出过的凭证照样不认, 没退出的照样作数
    let again = board.serve(Listen { exposed: true, password: Some(secret), ..Listen::default() });
    let seen_again = |cookie: &str| again.ask("GET", "/api/meta").host("board.example").header("Cookie", cookie).send().status;
    assert_eq!((seen_again(&cookie), seen_again(&renewed), seen_again(&elsewhere), seen_again(&third)), (401, 401, 200, 200));
    // 存下来的是凭证的摘要(和它本来的到期时间), 不是凭证本身: 拿到这个文件的人不能用它登录
    let kept = board.bench.cache.dump("SELECT token, expires FROM signed_out ORDER BY token");
    let mut expected: Vec<String> = [&cookie, &renewed]
        .iter()
        .map(|revoked| {
            let value = revoked.strip_prefix("predict_session=").unwrap();
            ring::digest::digest(&ring::digest::SHA256, value.as_bytes()).as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
        })
        .collect();
    expected.sort();
    assert_eq!(kept.iter().map(|row| row[0].as_str().unwrap().to_string()).collect::<Vec<_>>(), expected);
    for row in &kept {
        let (digest, expires) = (row[0].as_str().unwrap(), row[1].as_i64().unwrap());
        assert!(!cookie.contains(digest) && !renewed.contains(digest) && expires == now + SESSION_SECONDS);
    }
    // 到期以后就不用再记着了
    board.bench.clock.advance((SESSION_SECONDS + 5) as f64);
    let later = board.serve(Listen { exposed: true, password: Some(secret), ..Listen::default() });
    assert!(later.gate().locked() && board.bench.cache.dump("SELECT token FROM signed_out").is_empty());
    assert_eq!(later.ask("GET", "/api/meta").host("board.example").header("Cookie", &third).send().status, 401); // 过期了
}

/// 退出登录时作废记录写不进磁盘: 这个浏览器照样退出(Cookie 删掉、这次运行期间不认), 但不说成功 —— 告诉页面看板重启以后
/// 那个凭证可能又能用。启动时读不出作废记录: 这次启动以前发的登录一概不认(大家重新登录一次), 之后登录的照常。
#[test]
fn a_sign_out_that_cannot_be_saved_is_not_reported_as_done() {
    let board = Board::offline("http-logout-unsaved");
    let secret = "long enough password";
    let door = board.serve(Listen { exposed: true, password: Some(secret), ..Listen::default() });
    let cookie = door.login(secret).send().cookie().expect("登录应当成功");
    let other = door.login(secret).send().cookie().expect("另一个浏览器登录应当成功");
    let seen = |door: &Door, cookie: &str| door.ask("GET", "/api/meta").header("Cookie", cookie).send().status;
    board.bench.cache.break_signed_out();
    let leave = door.post("/api/logout", &json!({})).header("Cookie", &cookie).send();
    assert_eq!(leave.status, 500);
    let body = leave.json();
    assert_eq!(body["signedOut"], json!(true));
    assert!(body["error"].as_str().unwrap().contains("看板重启以后"), "{body}");
    assert_eq!(leave.header_values("Set-Cookie"), ["predict_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"], "这个浏览器照样退出");
    assert_eq!((seen(&door, &cookie), seen(&door, &other)), (401, 200), "这次运行期间照样不认它");
    assert!(board.lines.all().iter().any(|line| line.starts_with("[注意] 退出登录的记录没能存下来")));

    // 重启时读不出作废记录(表坏了): 以前发的登录一概不认, 退出过的那个更不认; 重新登录的照常
    board.bench.clock.advance(5.0);
    let again = board.serve(Listen { exposed: true, password: Some(secret), ..Listen::default() });
    assert_eq!((seen(&again, &cookie), seen(&again, &other)), (401, 401));
    assert!(board.lines.all().iter().any(|line| line.starts_with("[注意] 读不出以前退出登录的记录, 为了安全, 这次启动以前的登录都作废了")));
    let fresh = again.login(secret).send().cookie().expect("重新登录应当成功");
    assert_eq!(seen(&again, &fresh), 200);
}

/// 输错密码的次数分两处记: 登录成功过的浏览器各算各的, 其余的合在一起算。
/// 这样有人在外面不停地试密码、把合在一起的名额用光时, 平常用的那个浏览器照样能登录。
#[test]
fn a_browser_that_logged_in_before_is_counted_on_its_own() {
    let board = Board::offline("http-login-device");
    let secret = "long enough password";
    // 数输错次数用能拨的钟: 名额恢复之前的那一段不会因为机器忙被拖过界, 恢复也不用真等
    const WINDOW: Duration = Duration::from_secs(60);
    let hand = HandClock::new();
    let listen = || Listen {
        password: Some(secret),
        login_limit: Some((3, WINDOW.as_secs_f64())),
        device_limit: Some(2),
        login_clock: Some(hand.clock()),
        ..Listen::default()
    };
    let door = board.serve(listen());
    assert_eq!((DEVICE_TRIES, board.serve(Listen { password: Some(secret), ..Listen::default() }).gate().device_tries), (10, 10));
    // (被送到哪儿, 发了哪些 Cookie)
    let outcome = |guess: &str, cookies: &str| {
        let ask = door.login(guess);
        let reply = if cookies.is_empty() { ask.send() } else { ask.header("Cookie", cookies).send() };
        let issued: Vec<String> = reply.header_values("Set-Cookie").iter().map(|set| set.split(';').next().unwrap_or_default().to_string()).collect();
        (reply.header("Location").unwrap_or_default().to_string(), issued)
    };
    let names = |issued: &[String]| issued.iter().map(|cookie| cookie.split('=').next().unwrap_or_default().to_string()).collect::<Vec<_>>();

    // 两个浏览器各自头一回登录成功: 各拿到一个"认得它"的 Cookie, 编号不一样
    let (target, first) = outcome(secret, "");
    assert_eq!((target.as_str(), names(&first)), ("/", vec!["predict_session".to_string(), "predict_device".to_string()]));
    let (_, second) = outcome(secret, "");
    let (mine, yours) = (first[1].clone(), second[1].clone());
    assert_ne!(mine, yours);
    // 带着它再登录: 不再发新的
    let (target, issued) = outcome(secret, &mine);
    assert_eq!((target.as_str(), names(&issued)), ("/", vec!["predict_session".to_string()]));
    // 它不是登录凭证: 光凭它什么都看不了
    let token = mine.strip_prefix("predict_device=").unwrap();
    for cookie in [mine.clone(), format!("predict_session={token}"), format!("{mine}; predict_session={token}")] {
        assert_eq!(door.ask("GET", "/api/meta").header("Cookie", &cookie).send().status, 401, "{cookie}");
    }

    // 外面有人把"合在一起算"的名额用光了
    for _ in 0..3 {
        assert_eq!(outcome("not the password", "").0, "/?login=wrong");
    }
    assert_eq!(outcome(secret, "").0, "/?login=busy");
    // 认得的浏览器照样能登录
    assert_eq!(outcome(secret, &mine).0, "/");
    assert_eq!(outcome(secret, &format!("theme=dark; {yours}")).0, "/");
    // 假的、改过的、别的看板(密码不一样)发的"认得": 不作数, 和不认得的一样被挡着
    let other = board.serve(Listen { password: Some("another long password"), ..Listen::default() });
    let foreign = other.login("another long password").send().header_values("Set-Cookie")[1].split(';').next().unwrap().to_string();
    let (id, signature) = token.strip_prefix("v1.").and_then(|rest| rest.split_once('.')).unwrap();
    let flipped = format!("{}{}", if id.starts_with('0') { '1' } else { '0' }, &id[1..]);
    let fakes = [
        foreign,
        format!("predict_device=v1.{flipped}.{signature}"),
        format!("predict_device=v1.{id}.{}", "0".repeat(64)),
        format!("predict_device=v1.{id}.{}", signature.to_uppercase()),
        format!("predict_device=v2.{id}.{signature}"),
        format!("predict_device=v1.{id}"),
        format!("predict_device=v1.{id}.{signature}.x"),
        format!("predict_device={id}"),
        "predict_device=".to_string(),
        mine.replace("predict_device", "Predict_Device"),
    ];
    for fake in &fakes {
        assert_eq!(outcome(secret, fake), ("/?login=busy".to_string(), Vec::new()), "{fake}");
    }
    // 运行窗口里只为外面那一拨记了一行
    let noted = |lines: Vec<String>| lines.into_iter().filter(|line| line.contains("输错")).count();
    assert_eq!(noted(board.lines.all()), 1);

    // 认得的浏览器自己输错也有上限(这里是 2 次), 各算各的; 自己输错太多不用记日志
    assert_eq!(outcome("not the password", &mine).0, "/?login=wrong");
    assert_eq!(outcome(secret, &mine).0, "/"); // 输对的不算在里面
    assert_eq!(outcome("not the password", &mine).0, "/?login=wrong");
    assert_eq!(outcome("not the password", &mine).0, "/?login=busy");
    assert_eq!(outcome(secret, &mine), ("/?login=busy".to_string(), Vec::new()));
    assert_eq!(outcome(secret, &yours).0, "/");
    assert_eq!(noted(board.lines.all()), 1);

    // 差一点到一阵子: 还挡着; 过了这一阵, 两边都自己恢复
    hand.advance(WINDOW - Duration::from_secs(1));
    assert_eq!(outcome(secret, "").0, "/?login=busy");
    hand.advance(Duration::from_secs(1));
    assert_eq!(outcome(secret, "").0, "/", "过了这一阵, 不认得的浏览器应当又能登录了");
    assert_eq!(outcome(secret, &mine).0, "/", "过了这一阵, 认得的浏览器应当又能登录了");

    // 看板重启(同一个密码): 照样认得; 换了密码: 不认得了
    let again = board.serve(listen());
    for _ in 0..3 {
        assert_eq!(again.login("not the password").send().header("Location"), Some("/?login=wrong"));
    }
    assert_eq!(again.login(secret).send().header("Location"), Some("/?login=busy"));
    assert_eq!(again.login(secret).header("Cookie", &mine).send().header("Location"), Some("/"));
    let changed = board.serve(Listen { password: Some("a brand new password"), login_limit: Some((1, 60.0)), ..Listen::default() });
    assert_eq!(changed.login("nope").send().header("Location"), Some("/?login=wrong"));
    assert_eq!(changed.login("a brand new password").header("Cookie", &mine).send().header("Location"), Some("/?login=busy"));

    // 没有外人在试的时候, 认得的浏览器自己输错太多: 照样挡着, 但运行窗口里一行都不记(那一行说的是"有人在试密码")
    let quiet = board.serve(listen());
    let before = noted(board.lines.all());
    let ask = |guess: &str| quiet.login(guess).header("Cookie", &mine).send().header("Location").map(str::to_string);
    assert_eq!(ask("not the password").as_deref(), Some("/?login=wrong"));
    assert_eq!(ask("not the password").as_deref(), Some("/?login=wrong"));
    assert_eq!(ask("not the password").as_deref(), Some("/?login=busy"));
    assert_eq!(ask(secret).as_deref(), Some("/?login=busy"));
    assert_eq!(noted(board.lines.all()), before, "认得的浏览器自己输错太多, 不用记日志");
    // 外人把合在一起算的名额用光: 这才记一行
    for _ in 0..3 {
        assert_eq!(quiet.login("not the password").send().header("Location"), Some("/?login=wrong"));
    }
    assert_eq!(quiet.login(secret).send().header("Location"), Some("/?login=busy"));
    assert_eq!(noted(board.lines.all()), before + 1);
}

/// 登录凭证: 签过名, 改一个字就不认; 到期就不认; 换了密码全部作废; 看板重启不受影响。
#[test]
fn sessions_are_signed_and_expire() {
    let board = Board::offline("http-session");
    let secret = "long enough password";
    let door = board.serve(Listen { password: Some(secret), ..Listen::default() });
    let gate = door.gate();
    let now = board.bench.clock.get() as i64;
    let expires = now + SESSION_SECONDS;
    let token = gate.session_token(expires).unwrap();
    assert!(gate.session_valid(&token, now));
    // 到期的那一秒起就不认了
    assert!(gate.session_valid(&token, expires - 1));
    assert!(!gate.session_valid(&token, expires));
    assert!(!gate.session_valid(&token, expires + 86_400));
    // 每签发一次都是另一个(编号是随机的), 各自都作数
    let twin = gate.session_token(expires).unwrap();
    assert!(twin != token && gate.session_valid(&twin, now));
    // 改到期时间或编号(签名对不上)、改签名、换写法: 都不认
    let parts: Vec<&str> = token.split('.').collect();
    let [_, stamp, serial, tag] = parts[..] else { panic!("凭证的样子不对: {token}") };
    let flip = |text: &str| format!("{}{}", &text[..text.len() - 1], if text.ends_with('0') { '1' } else { '0' });
    let twin_serial = twin.split('.').nth(2).unwrap();
    // 以前的版本签发的那一种(没有编号): 现在还认, 但同样改不得
    let old = gate.old_session_token(expires).unwrap();
    let old_tag = old.rsplit('.').next().unwrap();
    assert!(old == format!("v1.{stamp}.{old_tag}") && old_tag != tag && gate.session_valid(&old, now) && !gate.session_valid(&old, expires));
    let forged = [
        format!("v2.{}.{serial}.{tag}", expires + 1),
        format!("v2.{}.{serial}.{tag}", expires + 86_400 * 365),
        format!("v2.{stamp}.{}.{tag}", flip(serial)),
        format!("v2.{stamp}.{twin_serial}.{tag}"),
        format!("v2.{stamp}.{}.{tag}", serial.to_uppercase()),
        format!("v2.{stamp}.{}.{tag}", &serial[..30]),
        format!("v2.{stamp}.{serial}00.{tag}"),
        format!("v2.{stamp}..{tag}"),
        format!("v2.{stamp}.{tag}"),
        format!("v2.{stamp}.{serial}.{}", flip(tag)),
        format!("v2.{stamp}.{serial}.{}", tag.to_uppercase()),
        format!("v2.{stamp}.{serial}.{}", &tag[..62]),
        format!("v2.{stamp}.{serial}.{tag}00"),
        format!("v2.{stamp}.{serial}."),
        format!("v2.{stamp}.{serial}"),
        format!("v2.{stamp}"),
        format!("v3.{stamp}.{serial}.{tag}"),
        format!("V2.{stamp}.{serial}.{tag}"),
        format!("v1.{stamp}.{serial}.{tag}"),
        format!("v2.0{stamp}.{serial}.{tag}"),
        format!("v2.+{stamp}.{serial}.{tag}"),
        format!("v2. {stamp}.{serial}.{tag}"),
        format!("v2.{stamp}.{serial}.{tag}.extra"),
        format!(" {token}"),
        format!("\"{token}\""),
        format!("v2..{serial}.{tag}"),
        format!("v2.99999999999999999999.{serial}.{tag}"),
        format!("v2.{stamp}.{serial}.{}", "g".repeat(64)),
        // 旧写法: 拿新凭证的签名来冒充、改到期时间、改签名、多带一段
        format!("v1.{stamp}.{tag}"),
        format!("v1.{}.{old_tag}", expires + 1),
        format!("v1.{stamp}.{}", flip(old_tag)),
        format!("v1.{stamp}.{old_tag}.extra"),
        format!("v2.{stamp}.{serial}.{old_tag}"),
        format!("v2.{stamp}.{old_tag}"),
        String::new(),
        "v1".to_string(),
        "v2".to_string(),
        secret.to_string(),
    ];
    for fake in &forged {
        assert!(!gate.session_valid(fake, now), "{fake}");
        let reply = door.ask("GET", "/api/meta").header("Cookie", &format!("predict_session={fake}")).send();
        assert_eq!(reply.status, 401, "{fake}");
    }
    // 没到期的凭证, 签名的人不是这个看板(密码不一样): 不认
    let other = board.serve(Listen { password: Some("another long password"), ..Listen::default() });
    let foreign = other.gate().session_token(expires).unwrap();
    assert!(!gate.session_valid(&foreign, now) && !other.gate().session_valid(&token, now));
    let foreign_old = other.gate().old_session_token(expires).unwrap();
    assert!(foreign_old != old && !gate.session_valid(&foreign_old, now) && !other.gate().session_valid(&old, now));
    // 同一个密码再起一个服务(相当于看板重启、重新部署, 监听方式和对外地址也可以不一样): 原来的登录照样作数
    let again = board.serve(Listen { exposed: true, public_urls: &["https://board.example"], password: Some(&format!(" {secret}\n")), ..Listen::default() });
    assert!(again.gate().session_valid(&token, now) && again.gate().session_valid(&old, now));
    assert_eq!(again.gate().old_session_token(expires).unwrap(), old); // 钥匙只由密码决定
    for known in [&token, &old] {
        assert_eq!(again.ask("GET", "/api/meta").host("board.example").header("Cookie", &format!("predict_session={known}")).send().status, 200);
    }
    // 更新之前登录的浏览器(带着旧写法的凭证)照常用, 也照常能退出: 退出以后那个凭证同样作废
    let old_cookie = format!("predict_session={old}");
    let leave = [("Cookie", old_cookie.as_str()), ("Origin", "https://board.example")];
    assert_eq!(again.post("/api/logout", &json!({})).host("board.example").headers(&leave).send().status, 200);
    assert!(!again.gate().session_valid(&old, now) && again.gate().session_valid(&token, now));

    // 同名的 Cookie 塞了一大串来的: 只看前 8 个
    let stuffed = |spare: usize| format!("{}predict_session={token}", "predict_session=x; ".repeat(spare));
    let seen = |cookie: &str| door.ask("GET", "/api/meta").header("Cookie", cookie).send().status;
    assert_eq!((seen(&stuffed(7)), seen(&stuffed(8))), (200, 401));

    // 经过服务: 登录拿到的 Cookie, 30 天之内作数, 之后不作数(不用重启, 到点就不认)
    let cookie = door.login(secret).send().cookie().expect("登录应当成功");
    assert!(cookie.starts_with(&format!("predict_session=v2.{stamp}.")) && cookie != format!("predict_session={token}"), "{cookie}");
    let ask = || door.ask("GET", "/api/meta").header("Cookie", &cookie).send().status;
    assert_eq!(ask(), 200);
    board.bench.clock.advance((SESSION_SECONDS - 2) as f64);
    assert_eq!(ask(), 200);
    board.bench.clock.advance(2.0);
    assert_eq!(ask(), 401);
    let expired = door.ask("GET", "/").header("Cookie", &cookie).send();
    assert!(expired.status == 200 && expired.text().contains("id=\"login\"")); // 过期以后打开首页, 出来的是登录页
    // 这时候重新登录, 拿到的是从现在起算的新凭证
    let renewed = door.login(secret).send().cookie().expect("登录应当成功");
    assert_ne!(renewed, cookie);
    assert_eq!(door.ask("GET", "/api/meta").header("Cookie", &renewed).send().status, 200);
}

/// 登录的表单: 只收登录页交的那一种(大小有限); 凭的是密码, 不看是从哪儿交来的; 输错了要等一下。
#[test]
fn login_form_rules() {
    let board = Board::offline("http-login-form");
    let secret = "long enough password";
    let door = board.serve(Listen { exposed: true, password: Some(secret), ..Listen::default() });
    let form = format!("password={}", secret.replace(' ', "+"));
    let post = |headers: &[(&str, &str)], body: &[u8]| door.ask("POST", "/login").host("board.example").headers(headers).body(body).send();
    let typed = ("Content-Type", "application/x-www-form-urlencoded");

    // 登录不看来源(别的 POST 都看): 凭的是密码。浏览器不肯说来源的(null)、没带来源的,
    // 还有前面的反向代理把 Host 改写了、来源和 Host 对不上的, 都照样能登录 —— 不然人会被挡在登录页外面
    for origin in ["https://board.example", "http://board.example", "null", "", "https://the-name-people-type.example", "https://board.example:8443"] {
        let headers: Vec<(&str, &str)> = if origin.is_empty() { vec![typed] } else { vec![typed, ("Origin", origin)] };
        let reply = post(&headers, form.as_bytes());
        assert_eq!((reply.status, reply.header("Location")), (303, Some("/")), "{origin}");
        let cookie = reply.cookie().unwrap_or_else(|| panic!("{origin}: 密码对, 应当发 Cookie"));
        assert_eq!(door.ask("GET", "/api/meta").host("board.example").header("Cookie", &cookie).send().status, 200, "{origin}");
        // 密码不对的, 从哪儿交来的都一样: 送回登录页, 不发 Cookie
        let wrong = post(&headers, b"password=nope");
        assert_eq!((wrong.status, wrong.header("Location"), wrong.header("Set-Cookie")), (303, Some("/?login=wrong"), None), "{origin}");
    }
    // 登录以后的保存照样看来源(见 right_password_opens_the_board)

    // 浏览器自己明说"这是别的网站发起的"(这个请求头页面里的脚本改不了, 反向代理改写 Host 也不影响它): 不收,
    // 哪怕密码是对的; 也不算输错(见 too_many_wrong_passwords_pause_the_login)
    for site in ["cross-site", "Cross-Site"] {
        for body in [form.as_bytes(), &b"password=nope"[..]] {
            let reply = post(&[typed, ("Sec-Fetch-Site", site)], body);
            assert_eq!((reply.status, reply.header("Set-Cookie"), reply.header("Location")), (403, None, None), "{site}");
            assert_eq!(error_of(&reply.json()), "登录要在看板自己的登录页上交", "{site}");
        }
    }
    // 自己的登录页交的(same-origin)、同一个站点下别的端口交的、地址栏里直接来的、老浏览器(不带这个请求头): 照常
    for site in ["same-origin", "same-site", "none", ""] {
        let headers: Vec<(&str, &str)> = if site.is_empty() { vec![typed] } else { vec![typed, ("Sec-Fetch-Site", site)] };
        assert!(post(&headers, form.as_bytes()).cookie().is_some(), "{site}");
    }

    // 请求体: 必须是表单; 太大的、分块传的、没写长度的不读
    for kind in ["application/json", "text/plain", "multipart/form-data; boundary=x", ""] {
        let headers: Vec<(&str, &str)> = if kind.is_empty() { Vec::new() } else { vec![("Content-Type", kind)] };
        let reply = post(&headers, form.as_bytes());
        assert_eq!((reply.status, reply.header("Set-Cookie")), (400, None), "{kind}");
        assert_eq!(error_of(&reply.json()), "登录要用登录页上的表单", "{kind}");
    }
    assert!(post(&[("Content-Type", "Application/X-WWW-Form-Urlencoded; charset=UTF-8")], form.as_bytes()).cookie().is_some());
    let padded = format!("{form}&filler={}", "x".repeat(MAX_LOGIN_BODY));
    let huge = post(&[typed], padded.as_bytes());
    assert_eq!((huge.status, error_of(&huge.json()).to_string(), huge.header("Set-Cookie")), (400, "请求体太大".to_string(), None));
    let fits = format!("{form}&filler={}", "x".repeat(MAX_LOGIN_BODY - form.len() - 8));
    assert_eq!(fits.len(), MAX_LOGIN_BODY);
    assert!(post(&[typed], fits.as_bytes()).cookie().is_some());
    let chunked = door.ask("POST", "/login").host("board.example").headers(&[typed, ("Transfer-Encoding", "chunked")]).send();
    assert_eq!((chunked.status, chunked.header("Connection")), (400, Some("close")));
    assert_eq!(door.ask("POST", "/login").host("board.example").headers(&[typed]).send().status, 400);
    // 交密码的地方只有这一个
    for path in ["/login/", "/Login", "/login.html", "/api/login", "/"] {
        let reply = door.ask("POST", path).host("board.example").headers(&[typed]).body(form.as_bytes()).send();
        assert_eq!((reply.status, reply.header("Set-Cookie")), (401, None), "{path}");
    }

    // 密码不对时会等一下再回答; 打开登录页、输对密码都不等。这里量的是真的时间, 所以用两个服务:
    // 一个要等很久 —— 不该等的请求远远用不了那么久; 一个只等一小会儿 —— 该等的请求不会比它更快
    let patient = board.serve(Listen { password: Some(secret), login_delay: Some(5.0), ..Listen::default() });
    let began = Instant::now();
    assert_eq!(patient.ask("GET", "/").send().status, 200);
    assert_eq!(patient.ask("GET", "/api/meta").send().status, 401);
    assert_eq!(patient.ask("GET", "/api/meta").header("Cookie", "predict_session=v1.1.00").send().status, 401);
    let cookie = patient.login(secret).send().cookie().expect("登录应当成功");
    assert_eq!(patient.ask("GET", "/api/meta").header("Cookie", &cookie).send().status, 200);
    assert!(began.elapsed() < Duration::from_secs(5), "打开登录页、没登录的请求、输对密码都不该等");
    let brisk = board.serve(Listen { password: Some(secret), login_delay: Some(0.2), ..Listen::default() });
    for guess in ["wrong password", ""] {
        let began = Instant::now();
        assert_eq!(brisk.login(guess).send().header("Location"), Some("/?login=wrong"));
        assert!(began.elapsed() >= Duration::from_secs_f64(0.2), "{guess:?}");
    }
    // 没有另外设的话, 等的就是 LOGIN_DELAY, 一分钟里最多输错 LOGIN_TRIES 次
    let usual = board.serve(Listen { password: Some(secret), login_delay: None, ..Listen::default() });
    assert_eq!((usual.gate().login_delay, usual.gate().login_tries, usual.gate().login_window), (LOGIN_DELAY, LOGIN_TRIES, LOGIN_WINDOW));
    assert_eq!((LOGIN_DELAY, LOGIN_TRIES, LOGIN_WINDOW), (0.5, 30, 60.0));
}

/// 一阵子里密码输错得太多: 先不接受登录(连对的密码也不核对), 过一会儿自己恢复; 已经登录的不受影响。
#[test]
fn too_many_wrong_passwords_pause_the_login() {
    let board = Board::offline("http-login-limit");
    let secret = "long enough password";
    // 这一阵有多长: 数输错次数用能拨的钟, 机器再忙这一段也不会被拖过界, 恢复也不用真等
    const WINDOW: Duration = Duration::from_secs(2);
    let hand = HandClock::new();
    let door = board.serve(Listen { password: Some(secret), login_limit: Some((3, WINDOW.as_secs_f64())), login_clock: Some(hand.clock()), ..Listen::default() });
    let outcome = |guess: &str| {
        let reply = door.login(guess).send();
        (reply.header("Location").unwrap_or_default().to_string(), reply.cookie())
    };
    // 输对的不算在里面: 连着登录多少次都行
    let mut cookie = None;
    for _ in 0..5 {
        let (target, issued) = outcome(secret);
        assert_eq!(target, "/");
        cookie = issued;
    }
    let cookie = cookie.expect("登录应当成功");
    // 别的网站借来访者的浏览器交的(浏览器会标明 cross-site)不收, 也不占输错的名额: 交多少次都一样
    for _ in 0..10 {
        let reply = door.login("not the password").header("Sec-Fetch-Site", "cross-site").send();
        assert_eq!(reply.status, 403);
    }
    for _ in 0..3 {
        assert_eq!(outcome("not the password"), ("/?login=wrong".to_string(), None));
    }
    assert!(board.lines.all().iter().all(|line| !line.contains("输错")), "还没到上限, 不该记日志");
    // 第四次起: 不管对不对, 都不核对了
    assert_eq!(outcome("not the password"), ("/?login=busy".to_string(), None));
    assert_eq!(outcome(secret), ("/?login=busy".to_string(), None));
    assert_eq!(outcome(""), ("/?login=busy".to_string(), None));
    // 运行窗口里记一行, 只记一行; 里面没有密码
    let noted: Vec<String> = board.lines.all().into_iter().filter(|line| line.contains("输错")).collect();
    assert_eq!(noted.len(), 1, "{noted:?}");
    assert!(noted[0].starts_with("[注意] 访问密码在 2 秒里被输错了 3 次") && !noted[0].contains(secret), "{}", noted[0]);
    // 已经登录的照常用; 登录页照常打开, 上面说明了原因
    assert_eq!(door.ask("GET", "/api/meta").header("Cookie", &cookie).send().status, 200);
    assert!(door.ask("GET", "/?login=busy").send().text().contains("次数太多"));
    // 差一点到这一阵: 还挡着; 过了这一阵, 自己恢复
    hand.advance(WINDOW - Duration::from_millis(100));
    assert_eq!(outcome(secret).0, "/?login=busy");
    hand.advance(Duration::from_millis(100));
    assert!(outcome(secret).1.is_some(), "过了这一阵应当又能登录了");
    assert_eq!(outcome("not the password").0, "/?login=wrong");
}

#[test]
fn refused_post_with_a_password_closes_the_connection_cleanly() {
    let board = Board::offline("http-refused");
    let door = board.serve(Listen { password: Some("long enough password"), ..Listen::default() });
    let mut wire = Wire::open(door.port);
    wire.send(&door.post("/api/watchlist", &json!({"items": []})).bytes());
    let reply = wire.reply().expect("服务应当回答");
    assert_eq!((reply.status, reply.header("Connection")), (401, Some("close"))); // 请求体没读: 不留在连接上
    assert_eq!(reply.json(), json!({"error": "需要登录"}));
    assert_eq!(wire.rest(), b""); // 说完就断开了
}

#[test]
fn refused_post_does_not_leave_its_body_on_the_connection() {
    let board = Board::offline("http-leftover");
    let mut wire = Wire::open(board.port);
    wire.send(&board.post("/api/watchlist", &json!({"items": [{"address": ME}]})).bytes());
    let reply = wire.reply().expect("服务应当回答");
    assert_eq!((reply.status, reply.header("Connection")), (200, None));
    wire.send(&board.ask("GET", "/api/watchlist").bytes()); // 同一条连接接着用
    let reply = wire.reply().expect("同一条连接上的第二个请求也应当有回答");
    assert_eq!(reply.json()["items"][0]["address"], ME);

    // 被拒绝的请求没有读请求体: 服务端必须断开, 不能把剩下的字节当成下一个请求
    let hidden = b"GET /api/meta HTTP/1.1\r\nHost: x\r\n\r\n";
    wire.send(&board.ask("POST", "/api/watchlist").body(hidden).header("Content-Type", "text/plain").bytes());
    let reply = wire.reply().expect("服务应当回答");
    assert_eq!((reply.status, reply.header("Connection")), (400, Some("close")));
    assert_eq!(wire.rest(), b""); // 藏在请求体里的那个请求没有得到回答
    let unreadable: [&[(&str, &str)]; 4] =
        [&[("Transfer-Encoding", "chunked")], &[("Content-Length", "-5")], &[("Content-Length", "abc")], &[]];
    for headers in unreadable {
        let reply = board.ask("POST", "/api/watchlist").header("Content-Type", "application/json").headers(headers).send();
        assert_eq!(reply.status, 400, "{headers:?}");
    }
    assert_eq!(board.ask("GET", "/api/meta").body(b"stray").send().header("Connection"), Some("close"));
    assert_eq!(board.get_json("/api/watchlist")["items"][0]["address"], ME);
}

#[test]
fn offline_board_cannot_sync_or_look_up_names() {
    let board = Board::offline("http-offline");
    let answer = board.post("/api/sync", &json!({"date": "2026-12-03"})).expect(400);
    assert!(error_of(&answer).contains("API Key"));
    board.bench.cache.save_names(&[(ME, "阿猫")], board.bench.clock.get()).unwrap();
    assert_eq!(board.post_json("/api/names", &json!({"addresses": [ME, ME2]})), json!({"names": {ME.to_lowercase(): "阿猫"}}));
    board.post("/api/names", &json!({"addresses": ["不是地址"]})).expect(400);
}

#[test]
fn order_book_and_counterparties_without_a_connection() {
    let board = Board::offline("http-unconnected");
    let meta = board.get_json("/api/meta");
    assert_eq!(pick(&meta, &["apiCheck", "graphql"]), json!([false, GRAPHQL_URL]));
    let book = board.get_json("/api/book");
    assert_eq!(pick(&book, &["enabled", "book", "error"]), json!([false, null, null]));
    assert_eq!(board.get_json("/api/book?round=next")["enabled"], false);
    // 实时监控里的对手方: 没联网就没有实时数据
    for round in ["", "&round=now", "&round=prev"] {
        assert_eq!(pick(&board.get_json(&format!("/api/livepeers?address={ME}{round}")), &["enabled", "round"]), json!([false, null]));
    }

    let versus = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}"));
    assert_eq!(pick(&versus, &["online", "rounds", "done", "pending", "failed", "rows"]), json!([false, 2, 0, 0, 2, []]));
    assert_eq!(versus["fields"], json!(versus_fields()));
    let meetings = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}&peer={OTHER}&brief=1"));
    assert_eq!(pick(&meetings, &["peer", "fields", "rows"]), json!([OTHER, meeting_fields(), []]));
    // 近 24 小时(from、to): 只算这一天里、这一段时间开始的轮次
    let part = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}&brief=1&from={}&to={}", MIDNIGHT + 300, MIDNIGHT + 600));
    assert_eq!(pick(&part, &["rounds", "done", "failed"]), json!([1, 0, 1]));
    // 只看某一轮: 给 start 就行, 不用给日期; 另外带着这一轮按价位的账
    let round = board.get_json(&format!("/api/versus?address={ME}&start={MIDNIGHT}"));
    assert_eq!(pick(&round, &["date", "start", "rounds", "failed", "fields", "rows"]), json!(["2026-12-03", MIDNIGHT, 1, 1, round_peer_fields(), []]));
    assert_eq!(pick(&round, &["levelFields", "levels", "levelsDone"]), json!([crate::web::level_fields(), [], 0]));
    // 按价位的账(地址页): levels=only 不带对手明细; peek=1 只看缓存
    let levels = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}&levels=only&peek=1&brief=1"));
    assert_eq!(pick(&levels, &["rounds", "levelsDone", "pending", "levels", "rows"]), json!([2, 0, 0, [], null]));
    // 近 24 小时的: 也只数这一段时间里开始的
    let levels = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}&levels=only&peek=1&brief=1&from={}&to={}", MIDNIGHT + 300, MIDNIGHT + 600));
    assert_eq!(pick(&levels, &["rounds", "levelsDone", "pending", "levels", "rows"]), json!([1, 0, 0, [], null]));
    assert_eq!(board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}"))["levels"], Value::Null, "不要价位的照旧不带");
    for (path, message) in [
        (format!("/api/versus?address={ME}&start={MIDNIGHT}&peer={OTHER}"), "只看某一轮时不能再给 peer"),
        (format!("/api/versus?date=2026-12-03&address={ME}&peer={OTHER}&levels=only"), "只要按价位的账时不能再给 peer"),
        (format!("/api/versus?address={ME}&start=abc"), "start 应当是这一轮开始的 Unix 秒"),
        (format!("/api/versus?address={ME}&start=-300"), "start 应当是这一轮开始的 Unix 秒"),
        (format!("/api/versus?address={ME}&start={}", MIDNIGHT + 3 * 86400), "这一天还没到"),
        (format!("/api/versus?address=0x123&start={MIDNIGHT}"), "地址应当是 0x 开头"),
        (format!("/api/versus?date=2026-12-03&address={ME}&from={MIDNIGHT}"), "from 和 to 需要同时提供"),
        (format!("/api/versus?date=2026-12-03&address={ME}&from=abc&to={MIDNIGHT}"), "from 参数无效"),
        (format!("/api/versus?date=2026-12-03&address={ME}&from={MIDNIGHT}&to={MIDNIGHT}"), "to 参数无效"),
        (format!("/api/cohorts?end=2026-12-03&days=1&address={ME}&to={MIDNIGHT}"), "from 和 to 需要同时提供"),
        ("/api/livepeers?address=0x123".to_string(), "地址应当是 0x 开头"),
        (format!("/api/livepeers?address={ME}&round=next"), "round 应当是 now(这一轮)或 prev(上一轮)"),
    ] {
        let answer = board.ask("GET", &path).expect(400);
        assert!(error_of(&answer).starts_with(message), "{path}: {}", error_of(&answer));
    }
    let wrong = [
        "/api/versus".to_string(),
        "/api/versus?date=2026-12-03".to_string(),
        "/api/versus?date=2026-12-03&address=0x123".to_string(),
        format!("/api/versus?date=2026-12-03&address={ME}&peer=someone"),
        format!("/api/versus?date=2026-12-03&address={ME},{ME2}"),
        format!("/api/versus?date=2099-01-01&address={ME}"),
        format!("/api/versus?date=tomorrow&address={ME}"),
        format!("/api/versus?address={ME}"),
    ];
    for path in &wrong {
        assert!(!error_of(&board.ask("GET", path).expect(400)).is_empty(), "{path}");
    }
}

#[test]
fn api_user_flags_can_be_imported_and_read_back() {
    let board = Board::offline("http-flags");
    let origin = format!("http://127.0.0.1:{}", board.port);
    let before = board.get_json("/api/flags");
    assert_eq!(pick(&before, &["state", "known", "api", "human", "imported"]), json!(["off", 0, [], [], null]));
    let imported = json!({"results": {ME: true, ME2: false, STRANGER: null}, "source": "import"});
    assert_eq!(board.post("/api/flags", &imported).header("Origin", &origin).expect(200), json!({"saved": 3}));
    let summary = board.get_json("/api/flags");
    assert_eq!(pick(&summary, &["state", "known", "api", "human"]), json!(["off", 3, [ME.to_lowercase()], [ME2.to_lowercase()]])); // 查不到账户的不列
    assert_eq!(summary["imported"], json!({"at": board.bench.clock.get() as i64, "count": 3})); // 什么时候导入的、有几个
    let answer = board.post_json("/api/flags", &json!({"addresses": [ME, ME2, STRANGER, OTHER]}));
    assert_eq!(answer["flags"], json!({ME.to_lowercase(): FLAG_YES, ME2.to_lowercase(): FLAG_NO, STRANGER.to_lowercase(): FLAG_NONE}));
    assert_eq!(pick(&answer, &["pending", "state"]), json!([0, "off"])); // 没联网: 不知道的就是不知道, 不去查
    let both = board.post_json("/api/flags", &json!({"results": {OTHER: true}, "source": "browser", "addresses": [OTHER]}));
    assert_eq!(pick(&both, &["saved", "flags"]), json!([1, {OTHER.to_lowercase(): FLAG_YES}]));
    assert_eq!(board.post_json("/api/flags", &json!({})), json!({}));

    let crowd: Vec<String> = (0..=MAX_FLAGS).map(|index| format!("0x{index:040x}")).collect();
    let refused = [
        json!({"results": {ME: false}, "source": "auto"}),
        json!({"results": {ME: false}}),
        json!({"results": [ME], "source": "import"}),
        json!({"results": {"nope": true}, "source": "import"}),
        json!({"results": {ME: "yes"}, "source": "import"}),
        json!({"results": {ME: false, "0x12": true}, "source": "browser"}),
        json!({"results": {format!("{STRANGER}\n"): true}, "source": "import"}),
        json!({"results": {format!(" {STRANGER}"): true}, "source": "browser"}),
        json!({"addresses": ["nope"]}),
        json!({"addresses": ME}),
        json!({"addresses": crowd}),
        json!([]),
        json!("text"),
    ];
    for body in &refused {
        let shown = Some(body.to_string()).filter(|text| text.len() < 200).unwrap_or_else(|| "太多地址".to_string());
        assert!(!error_of(&board.post("/api/flags", body).expect(400)).is_empty(), "{shown}");
    }
    // 根本不带请求体的
    assert!(!error_of(&board.ask("POST", "/api/flags").header("Content-Type", "application/json").expect(400)).is_empty());
    assert_eq!(board.post_json("/api/flags", &json!({"addresses": crowd[..MAX_FLAGS]}))["flags"], json!({}));
    // 别的网站不能替用户往看板里写标记
    let outsiders: [(&[(&str, &str)], u16); 2] =
        [(&[("Content-Type", "text/plain")], 400), (&[("Content-Type", "application/json"), ("Origin", "http://evil.example")], 403)];
    for (headers, expected) in outsiders {
        let reply = board.ask("POST", "/api/flags").json(&json!({"results": {ME: false}, "source": "import"})).headers(headers).send();
        assert_eq!(reply.status, expected, "{headers:?}");
    }
    assert_eq!(board.get_json("/api/flags")["api"], sorted_lower(&[ME, OTHER])); // 被拒绝的请求一个都没生效
    assert!(board.graph.calls().is_empty()); // 没联网的看板不会去网站查
}

#[test]
fn internal_errors_are_logged_not_leaked() {
    // 代码里意料之外的毛病: 这里让看板的钟在被问到的时候中断(/api/meta 要问它今天是哪一天)
    let mut kit = Kit::new("http-internal");
    let broken = Arc::new(AtomicBool::new(false));
    let (clock, switch) = (kit.bench.clock.clock(), broken.clone());
    let faulty: Clock = Arc::new(move || {
        if switch.load(Ordering::SeqCst) {
            panic!("钟坏了: 第 7 号零件");
        }
        clock()
    });
    kit.parts.engine = Arc::new(Engine::new(kit.bench.cache.clone(), SERIES, shanghai(), 300, 0, faulty));
    let board = kit.open();
    broken.store(true, Ordering::SeqCst);
    let answer = board.ask("GET", "/api/meta").expect(500);
    assert!(!dumps(&answer, Json::SPACED).contains("零件")); // 细节不给页面看
    assert!(board.lines.all().iter().any(|line| line.contains("钟坏了: 第 7 号零件"))); // 写在运行窗口里
}
