//! 网页服务(离线的看板): 页面和它引用的文件、各个数据接口, 以及谁的请求可以进来(Host、来源、访问密码)。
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
use crate::web::http::LOGIN_DELAY;
use crate::web::{meeting_fields, record_fields, row_fields, versus_fields, Clock, MAX_ADDRESSES, MAX_BODY, MAX_FLAGS, ROUND_FIELDS};

use super::site::*;

/// 应答里的那句说明(没有就是空的)。
fn error_of(answer: &Value) -> &str {
    answer["error"].as_str().unwrap_or_default()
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
        pick(&meta, &["series", "interval", "today", "utcOffset", "online", "snapshot"]),
        json!([SERIES, 300, "2026-12-03", 28800, false, false])
    );
    assert_eq!(pick(&meta, &["fields", "recordFields", "roundFields"]), json!([row_fields(), record_fields(), ROUND_FIELDS]));

    let status = board.get_json("/api/status");
    assert_eq!(status["today"], "2026-12-03");
    assert_eq!(each(&status["days"], |info| pick(info, &["date", "settled"])), json!([["2026-12-03", 2]]));
    assert_eq!(status["sync"], json!({"enabled": false, "blocked": null, "jobs": []}));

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
    assert_eq!(saved, json!({"items": items}));
    assert_eq!(board.get_json("/api/watchlist"), json!({"items": items}));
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
    assert_eq!(board.get_json("/api/watchlist"), json!({"items": items})); // 这些请求一个都没生效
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
        assert_eq!(saved, json!({"items": items}), "{host} {origin}");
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
    assert_eq!(board.get_json("/api/watchlist"), json!({"items": items}));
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
        assert_eq!(saved, json!({"items": items}), "{host} {origin}");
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
    assert_eq!(board.get_json("/api/watchlist"), json!({"items": items}));
}

/// 设了访问密码: 页面、接口、保存都要带着它; 没设的时候(上面所有测试)什么都不问。
#[test]
fn access_password() {
    let basic = |password: &str, user: &str| format!("Basic {}", STANDARD.encode(format!("{user}:{password}")));
    let board = Board::offline("http-password");
    assert_eq!(board.door.gate().password_digest, None);
    // 密码里可以有空格、冒号、中文; 平台的变量框里多带的空白不算
    let secret = "对的密码 horse:battery";
    let typed = format!("  {secret}\n");
    // 对外监听时的来路检查, 见 behind_an_https_proxy_that_passes_the_host_along
    let door = board.serve(Listen { exposed: true, password: Some(&typed), ..Listen::default() });
    // 服务里只留摘要, 不留原文: 留下的正是去掉两头空白后那个密码的 SHA-256
    let digest = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
    assert_eq!(door.gate().password_digest.as_ref().map(|kept| &kept[..]), Some(digest.as_ref()));

    let refused = [
        None,
        Some(basic("wrong password", "me")),
        Some(basic("", "me")),
        Some(basic(&secret[..secret.len() - 1], "me")),
        Some(basic(&format!("{secret}x"), "me")),
        Some(basic(&secret.to_uppercase(), "me")),
        Some(basic("me", secret)), // 密码写到了用户名里
        Some(format!("Bearer {}", STANDARD.encode(format!("me:{secret}")))),
        Some("Basic".to_string()),
        Some("Basic !!!not-base64!!!".to_string()),
        Some("Basic caf\u{e9}".to_string()),
        Some(format!("Basic {}", STANDARD.encode(secret))), // 没有"用户名:"
    ];
    for path in ["/", "/api/meta", "/js/util.js", "/api/watchlist", "/nope"] {
        for authorization in &refused {
            let ask = door.ask("GET", path).host("board.example");
            let reply = match authorization {
                Some(value) => ask.header("Authorization", value).send(),
                None => ask.send(),
            };
            assert_eq!(reply.status, 401, "{path} {authorization:?}");
            assert_eq!(reply.header("WWW-Authenticate"), Some(r#"Basic realm="Predict Board", charset="UTF-8""#));
            assert_eq!(reply.json(), json!({"error": "需要访问密码"})); // 没登录时什么数据都不给
        }
    }
    let items = json!([{"address": ME, "label": "", "note": "", "addedAt": 5}]);
    let reply =
        door.post("/api/watchlist", &json!({"items": items})).header("Origin", "https://board.example").host("board.example").send();
    assert_eq!(reply.status, 401);
    assert_eq!(board.get_json("/api/watchlist"), json!({"items": []})); // 没带密码的保存没有生效

    let right = basic(secret, "me");
    for authorization in [right.clone(), basic(secret, ""), basic(secret, "随便"), format!("basic   {}", &right[6..])] {
        let reply = door.ask("GET", "/").host("board.example").header("Authorization", &authorization).send();
        assert_eq!(reply.status, 200, "{authorization}");
        assert_eq!(reply.header("WWW-Authenticate"), None);
        assert!(reply.text().to_lowercase().contains("<!doctype html>"));
        assert_eq!(door.ask("GET", "/api/meta").host("board.example").header("Authorization", &authorization).send().status, 200);
    }
    let login = [("Authorization", right.as_str()), ("Origin", "https://board.example")];
    let saved = door.post("/api/watchlist", &json!({"items": items})).host("board.example").headers(&login).expect(200);
    assert_eq!(saved, json!({"items": items}));
    // 有密码也挡跨站请求
    let cross = [("Authorization", right.as_str()), ("Origin", "https://evil.example")];
    assert_eq!(door.post("/api/watchlist", &json!({"items": []})).host("board.example").headers(&cross).send().status, 403);

    // 密码不对时会等一下再回答; 没带密码的第一次请求(浏览器还没弹框)和密码对的请求都不等。
    // 这里量的是真的时间, 所以用两个服务:
    // 一个要等很久 —— 不该等的请求远远用不了那么久; 一个只等一小会儿 —— 该等的请求不会比它更快
    let patient = board.serve(Listen { password: Some(secret), login_delay: Some(5.0), ..Listen::default() });
    let began = Instant::now();
    assert_eq!(patient.ask("GET", "/api/meta").send().status, 401);
    assert_eq!(patient.ask("GET", "/api/meta").header("Authorization", &right).send().status, 200);
    assert!(began.elapsed() < Duration::from_secs(5), "没带密码的和密码对的请求不该等");
    let brisk = board.serve(Listen { password: Some(secret), login_delay: Some(0.2), ..Listen::default() });
    for authorization in [basic("wrong password", "me"), "Basic !!!".to_string()] {
        let began = Instant::now();
        assert_eq!(brisk.ask("GET", "/api/meta").header("Authorization", &authorization).send().status, 401);
        assert!(began.elapsed() >= Duration::from_secs_f64(0.2), "{authorization}");
    }
    // 没有另外设的话, 等的就是 LOGIN_DELAY
    assert_eq!(board.serve(Listen { password: Some(secret), login_delay: None, ..Listen::default() }).gate().login_delay, LOGIN_DELAY);
}

#[test]
fn refused_post_with_a_password_closes_the_connection_cleanly() {
    let board = Board::offline("http-refused");
    let door = board.serve(Listen { password: Some("long enough password"), ..Listen::default() });
    let mut wire = Wire::open(door.port);
    wire.send(&door.post("/api/watchlist", &json!({"items": []})).bytes());
    let reply = wire.reply().expect("服务应当回答");
    assert_eq!((reply.status, reply.header("Connection")), (401, Some("close"))); // 请求体没读: 不留在连接上
    assert_eq!(reply.json(), json!({"error": "需要访问密码"}));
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

    let versus = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}"));
    assert_eq!(pick(&versus, &["online", "rounds", "done", "pending", "failed", "rows"]), json!([false, 2, 0, 0, 2, []]));
    assert_eq!(versus["fields"], json!(versus_fields()));
    let meetings = board.get_json(&format!("/api/versus?date=2026-12-03&address={ME}&peer={OTHER}&brief=1"));
    assert_eq!(pick(&meetings, &["peer", "fields", "rows"]), json!([OTHER, meeting_fields(), []]));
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
    assert_eq!(pick(&before, &["state", "known", "api"]), json!(["off", 0, []]));
    let imported = json!({"results": {ME: true, ME2: false, STRANGER: null}, "source": "import"});
    assert_eq!(board.post("/api/flags", &imported).header("Origin", &origin).expect(200), json!({"saved": 3}));
    let summary = board.get_json("/api/flags");
    assert_eq!(pick(&summary, &["state", "known", "api"]), json!(["off", 3, [ME.to_lowercase()]]));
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
