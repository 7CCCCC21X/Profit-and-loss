//! 网页服务读请求的那一层: 不守规矩的请求、太大的请求头、慢吞吞占着连接不放的。
//! 这里发的都是原样的字节(浏览器不会这么发, 存心捣乱的程序会)。

use std::time::{Duration, Instant};

use serde_json::json;

use crate::web::http::{Patience, BODY_TIMEOUT, HEAD_TIMEOUT, IDLE_TIMEOUT, MAX_HEAD, MAX_HEADERS, MAX_LINE};
use crate::web::MAX_BODY;

use super::site::*;

/// 新开一条连接, 把这些字节原样发出去, 读回服务的回答: (状态码, 应答体的文字)。
///
/// 回答之后服务不能再说别的 —— 一个不合规矩的请求后面跟着的字节, 不能被当成下一个请求来回答。
fn raw(port: u16, bytes: &[u8]) -> Option<(u16, String)> {
    let mut wire = Wire::open(port);
    wire.send(bytes);
    let reply = wire.reply();
    let extra = wire.rest();
    assert!(extra.is_empty(), "回答之后又多出来 {} 个字节: {}", extra.len(), String::from_utf8_lossy(&extra[..extra.len().min(300)]));
    reply.map(|reply| (reply.status, String::from_utf8_lossy(&reply.body).into_owned()))
}

/// 同上, 只要状态码。
fn status(port: u16, bytes: &[u8]) -> Option<u16> {
    raw(port, bytes).map(|(status, _)| status)
}

/// 把字节发出去, 然后不再发了(像是发到一半就断了线): 服务这时什么都不该说。返回它说的话。
fn cut_off(port: u16, bytes: &[u8]) -> Vec<u8> {
    let mut wire = Wire::open(port);
    wire.send(bytes);
    wire.rest()
}

/// 写法上有一点含糊的请求一律不接。前面那层反向代理和这里对同一段字节的理解要是不一样,
/// 就能把一个请求藏在另一个请求里带进来(请求夹带)。
#[test]
fn ambiguous_requests_are_refused() {
    let board = Board::offline("wire-strict");
    let port = board.port;
    let host = format!("Host: 127.0.0.1:{port}");
    let good = format!("GET /api/meta HTTP/1.1\r\n{host}\r\n\r\n");
    assert_eq!(status(port, good.as_bytes()), Some(200));

    // 每一种后面都紧跟着一个好好的请求: 服务只能回答一次(拒绝), 然后断开, 后面那个不能得到回答
    let refused = |what: &str, bytes: &[u8], expected: u16, word: &str| {
        let mut sent = bytes.to_vec();
        sent.extend_from_slice(good.as_bytes());
        let (status, said) = raw(port, &sent).unwrap_or_else(|| panic!("{what}: 服务应当回答"));
        assert_eq!(status, expected, "{what}: {said}");
        assert!(said.contains(word), "{what}: 说的是 {said:?}, 里面应当有 {word:?}");
    };

    // 请求头: 请求行和 Host 都是好的, 后面多了这几行
    let headers: [(&[u8], &str); 31] = [
        (b"X-A: 1\r\n folded", "折行"),
        (b"X-A: 1\r\n\tfolded", "折行"),
        (b"garbage", "请求头不合规矩"),
        (b"X-A : 1", "请求头不合规矩"), // 名字和冒号之间有空格
        (b": 1", "请求头不合规矩"),
        (b"X(A): 1", "请求头不合规矩"),
        (b"X A: 1", "请求头不合规矩"),
        (b"X-A: a\x00b", "请求头不合规矩"),
        (b"X-A: a\rb", "请求头不合规矩"),
        (b"X-A: a\x7fb", "请求头不合规矩"),
        (b"X-A: a\x1bb", "请求头不合规矩"),
        (b"Host: other.example", "host"), // 两个 Host
        (b"HOST: 127.0.0.1", "host"),
        (b"Content-Length: 0\r\nContent-Length: 0", "content-length"),
        (b"Content-Length: 0\r\ncontent-length: 5", "content-length"),
        (b"Content-Type: application/json\r\nContent-Type: text/plain", "content-type"),
        (b"Origin: http://a.example\r\nOrigin: http://b.example", "origin"),
        (b"Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked", "transfer-encoding"),
        (b"Content-Length: +5", "Content-Length"),
        (b"Content-Length: 5_0", "Content-Length"),
        (b"Content-Length: 0x10", "Content-Length"),
        (b"Content-Length: 5, 5", "Content-Length"),
        (b"Content-Length: 1e3", "Content-Length"),
        (b"Content-Length: -0", "Content-Length"),
        (b"Content-Length: 5 5", "Content-Length"),
        (b"Content-Length:", "Content-Length"),
        (b"Content-Length: 1000000000000000", "Content-Length"),
        (b"Content-Length: \xb5", "Content-Length"),
        (b"Content-Length: 5\r\nTransfer-Encoding: chunked", "两种说法"),
        (b"Transfer-Encoding: chunked\r\nContent-Length: 5", "两种说法"),
        (b"Transfer-Encoding: identity\r\nContent-Length: 0", "两种说法"),
    ];
    for (extra, word) in headers {
        let mut bytes = format!("GET /api/meta HTTP/1.1\r\n{host}\r\n").into_bytes();
        bytes.extend_from_slice(extra);
        bytes.extend_from_slice(b"\r\n\r\n");
        refused(&String::from_utf8_lossy(extra), &bytes, 400, word);
    }

    // 请求行
    let lines: [(&[u8], u16, &str); 27] = [
        (b"GET  /api/meta HTTP/1.1", 400, "请求行"),
        (b"GET\t/api/meta\tHTTP/1.1", 400, "请求行"),
        (b" GET /api/meta HTTP/1.1", 400, "请求行"),
        (b"GET /api/meta HTTP/1.1 ", 400, "请求行"),
        (b"GET /api/meta HTTP/1.1 extra", 400, "请求行"),
        (b"GET /api/meta", 400, "请求行"),
        (b"GET", 400, "请求行"),
        (b"GET /api/me\x01ta HTTP/1.1", 400, "请求行"),
        (b"GET /api/me\x7fta HTTP/1.1", 400, "请求行"),
        (b"GET /api/me\rta HTTP/1.1", 400, "请求行"),
        (b"GET /api/\xe5\x90\x8d HTTP/1.1", 400, "请求行"), // 没有写成 %XX 的汉字
        (b"GET /api/caf\xe9 HTTP/1.1", 400, "请求行"),
        (b"G(T /api/meta HTTP/1.1", 400, "请求行"),
        (b"GET /api/meta http/1.1", 400, "版本"),
        (b"GET /api/meta HTTP/1.10", 400, "版本"),
        (b"GET /api/meta HTTP/11", 400, "版本"),
        (b"GET /api/meta HTTP/1", 400, "版本"),
        (b"GET /api/meta HTTP/1.1x", 400, "版本"),
        (b"GET /api/meta HTTP/01.1", 400, "版本"),
        (b"GET /api/meta HTTP/1.+1", 400, "版本"),
        (b"GET /api/meta HTTP/2.0", 505, "HTTP/1.x"),
        (b"GET /api/meta HTTP/0.9", 505, "HTTP/1.x"),
        (b"GET /api/meta HTTP/3.0", 505, "HTTP/1.x"),
        (b"DELETE /api/meta HTTP/1.1", 501, "DELETE"),
        (b"OPTIONS /api/meta HTTP/1.1", 501, "OPTIONS"),
        (b"PUT /api/meta HTTP/1.1", 501, "PUT"),
        (b"get /api/meta HTTP/1.1", 501, "get"),
    ];
    for (line, expected, word) in lines {
        let mut bytes = line.to_vec();
        bytes.extend_from_slice(format!("\r\n{host}\r\n\r\n").as_bytes());
        refused(&String::from_utf8_lossy(line), &bytes, expected, word);
    }

    // 换行只认 \r\n; 请求行前面最多多出一个空行; HTTP/1.1 必须写明 Host, 里面只能是主机和端口
    let whole: [(String, &str); 10] = [
        (format!("GET /api/meta HTTP/1.1\n{host}\n\n"), "请求行"),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\n\r\n"), "请求头"),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\n\n"), "请求头"),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nX-A: 1\n\r\n"), "请求头"),
        (format!("\r\n\r\nGET /api/meta HTTP/1.1\r\n{host}\r\n\r\n"), "请求行"),
        ("GET /api/meta HTTP/1.1\r\n\r\n".to_string(), "Host"),
        ("GET /api/meta HTTP/1.1\r\nX-A: 1\r\n\r\n".to_string(), "Host"),
        (format!("GET /api/meta HTTP/1.1\r\nHost: 127.0.0.1:{port}/x\r\n\r\n"), "Host"),
        (format!("GET /api/meta HTTP/1.1\r\nHost: user@127.0.0.1:{port}\r\n\r\n"), "Host"),
        (format!("GET /api/meta HTTP/1.1\r\nHost: 127.0.0.1 :{port}\r\n\r\n"), "Host"),
    ];
    for (bytes, word) in &whole {
        refused(bytes, bytes.as_bytes(), 400, word);
    }
    assert!(board.lines.all().is_empty(), "拒绝不合规矩的请求不算服务出错: {:?}", board.lines.all());

    // 发到一半就断了的请求头: 不当它是完整的, 什么都不回答(以前会照着已经收到的那部分去办)
    let partial = [
        format!("GET /api/meta HTTP/1.1\r\n{host}\r\n"),
        format!("GET /api/meta HTTP/1.1\r\n{host}\r\nX-A: 1\r\n"),
        format!("GET /api/meta HTTP/1.1\r\n{host}"),
        "GET /api/meta HTTP/1.1\r\n".to_string(),
        "GET /api/meta HTTP/1.1".to_string(),
        "GET /api/me".to_string(),
        "\r\n".to_string(),
        String::new(),
    ];
    for bytes in &partial {
        assert_eq!(cut_off(port, bytes.as_bytes()), b"", "{bytes:?}");
    }
}

/// 规矩之内的各种写法照常收。
#[test]
fn well_formed_requests_in_unusual_shapes_are_served() {
    let board = Board::offline("wire-lenient");
    let port = board.port;
    let host = format!("Host: 127.0.0.1:{port}");
    let accepted: [&[u8]; 9] = [
        b"X-Empty:",
        b"X-A:\t1\t",
        b"X-A:1",
        b"x-lower: 1\r\nX-UPPER: 2\r\nX-Twice: a\r\nX-Twice: b",
        b"X-Name: caf\xe9 \xe5\x90\x8d", // 值里可以有 ASCII 以外的字节
        b"X-Odd!#$%&'*+-.^_`|~: 1",
        b"Cookie: a=1\r\nCookie: b=2",
        b"Content-Length: 0",
        b"Content-Length: 000",
    ];
    for extra in accepted {
        let mut bytes = format!("GET /api/meta HTTP/1.1\r\n{host}\r\n").into_bytes();
        bytes.extend_from_slice(extra);
        bytes.extend_from_slice(b"\r\n\r\n");
        assert_eq!(status(port, &bytes), Some(200), "{}", String::from_utf8_lossy(extra));
    }
    // 请求行前面多出来的一个空行不算错
    assert_eq!(status(port, format!("\r\nGET /api/meta HTTP/1.1\r\n{host}\r\n\r\n").as_bytes()), Some(200));
    // Host 可以是空的(那就过不了"只认本机地址"那一关: 403, 不是 400)
    assert_eq!(status(port, b"GET /api/meta HTTP/1.1\r\nHost:\r\n\r\n"), Some(403));

    // 长连接: HTTP/1.1 默认留着, 说了 close 就关; HTTP/1.0 默认关, 说了 keep-alive 就留着
    let stays_open = |first: &str| {
        let mut wire = Wire::open(port);
        wire.send(first.as_bytes());
        assert_eq!(wire.reply().map(|reply| reply.status), Some(200), "{first:?}");
        // 留着的话, 同一条连接上的第二个请求也有回答; 关了的话, 不用这边先断, 服务自己就断开了
        let open = !wire.heard_within(Duration::from_millis(300));
        if open {
            wire.send(format!("GET /api/names HTTP/1.1\r\n{host}\r\n\r\n").as_bytes());
            assert_eq!(wire.reply().map(|reply| reply.status), Some(200), "{first:?}: 第二个请求");
        }
        assert_eq!(wire.rest(), b"", "{first:?}");
        open
    };
    let cases = [
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\n\r\n"), true),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nConnection: close\r\n\r\n"), false),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nConnection: Close\r\n\r\n"), false),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nConnection: TE, close\r\n\r\n"), false),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nConnection: keep-alive\r\nConnection: close\r\n\r\n"), false),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nConnection: Keep-Alive, Upgrade\r\n\r\n"), true),
        (format!("GET /api/meta HTTP/1.1\r\n{host}\r\nConnection: closed\r\n\r\n"), true), // 不是 close 这个词
        (format!("GET /api/meta HTTP/1.0\r\n{host}\r\n\r\n"), false),
        (format!("GET /api/meta HTTP/1.0\r\n{host}\r\nConnection: keep-alive\r\n\r\n"), true),
        (format!("GET /api/meta HTTP/1.0\r\n{host}\r\nConnection: Keep-Alive, x\r\n\r\n"), true),
        (format!("GET /api/meta HTTP/1.2\r\n{host}\r\n\r\n"), true),
    ];
    for (first, open) in &cases {
        assert_eq!(stays_open(first), *open, "{first:?}");
    }
    // HTTP/1.0 的请求可以不带 Host(对外监听时不查 Host)
    let door = board.serve(Listen { exposed: true, ..Listen::default() });
    assert_eq!(status(door.port, b"GET /api/meta HTTP/1.0\r\n\r\n"), Some(200));
    assert_eq!(status(door.port, b"GET /api/meta HTTP/1.1\r\n\r\n"), Some(400));
}

/// 请求头有大小的上限: 一行接一行没完没了地发, 服务不会越攒越多。
#[test]
fn request_heads_have_a_size_budget() {
    let board = Board::offline("wire-size");
    let port = board.port;
    let host = format!("Host: 127.0.0.1:{port}\r\n");
    assert_eq!((MAX_LINE, MAX_HEAD, MAX_HEADERS), (16 * 1024, 64 * 1024, 100));

    // 请求行: 连同结尾的 \r\n 正好 MAX_LINE 个字节的可以, 再多一个就不行
    let line = |length: usize| {
        let fixed = "GET /api/meta?x= HTTP/1.1\r\n".len();
        format!("GET /api/meta?x={} HTTP/1.1\r\n", "a".repeat(length - fixed))
    };
    assert_eq!(line(MAX_LINE).len(), MAX_LINE);
    assert_eq!(status(port, format!("{}{host}\r\n", line(MAX_LINE)).as_bytes()), Some(200));
    let (code, said) = raw(port, format!("{}{host}\r\n", line(MAX_LINE + 1)).as_bytes()).unwrap();
    assert_eq!((code, said.as_str()), (414, "请求行太长\n"));

    // 请求行和请求头加在一起: 正好 MAX_HEAD 个字节的可以, 再多一个就不行 —— 不管是一个大的请求头, 还是分成好几个
    let head = |length: usize, pieces: usize| {
        let fixed = format!("GET /api/meta HTTP/1.1\r\n{host}\r\n").len() + pieces * "X-Pad: \r\n".len();
        let each = (length - fixed) / pieces;
        let mut text = format!("GET /api/meta HTTP/1.1\r\n{host}");
        for index in 0..pieces {
            let extra = if index == 0 { (length - fixed) % pieces } else { 0 };
            text.push_str(&format!("X-Pad: {}\r\n", "a".repeat(each + extra)));
        }
        text + "\r\n"
    };
    for pieces in [1, 7, 50] {
        assert_eq!(head(MAX_HEAD, pieces).len(), MAX_HEAD);
        assert_eq!(status(port, head(MAX_HEAD, pieces).as_bytes()), Some(200), "{pieces}");
        let (code, said) = raw(port, head(MAX_HEAD + 1, pieces).as_bytes()).unwrap();
        assert_eq!((code, said.as_str()), (431, "请求头太大\n"), "{pieces}");
    }

    // 请求头的个数
    let many = |count: usize| format!("GET /api/meta HTTP/1.1\r\n{host}{}\r\n", "X-N: 1\r\n".repeat(count - 1));
    assert_eq!(status(port, many(MAX_HEADERS).as_bytes()), Some(200));
    let (code, said) = raw(port, many(MAX_HEADERS + 1).as_bytes()).unwrap();
    assert_eq!((code, said.as_str()), (431, "请求头太多\n"));

    // 折行一行接一行地发(以前会一直接在上一个请求头后面, 不计数也不限大小)、没有冒号的行一行接一行地发(以前悄悄跳过):
    // 现在第一行就拒绝了
    let folded = format!("GET /api/meta HTTP/1.1\r\n{host}X-A: 1\r\n{}\r\n", " more\r\n".repeat(100_000));
    let (code, said) = raw(port, folded.as_bytes()).unwrap();
    assert_eq!((code, said.as_str()), (400, "不接受折行的请求头\n"));
    let junk = format!("GET /api/meta HTTP/1.1\r\n{host}{}\r\n", "junk\r\n".repeat(100_000));
    assert_eq!(status(port, junk.as_bytes()), Some(400));
    // 一直不换行的
    let endless = format!("GET /api/meta HTTP/1.1\r\n{host}X-A: {}", "a".repeat(900 * 1024));
    assert_eq!(status(port, endless.as_bytes()), Some(431));
    assert_eq!(status(port, format!("GET /{}", "a".repeat(900 * 1024)).as_bytes()), Some(414));
    // 照常的请求不受影响
    assert_eq!(board.get("/api/meta").status, 200);
}

/// 各个环节都有期限: 一点一点慢慢发、或者连上了什么都不发, 占不住连接。
#[test]
fn slow_clients_cannot_hold_a_connection() {
    assert_eq!(Patience::default(), Patience { idle: IDLE_TIMEOUT, head: HEAD_TIMEOUT, body: BODY_TIMEOUT });
    assert_eq!((IDLE_TIMEOUT, HEAD_TIMEOUT, BODY_TIMEOUT), (Duration::from_secs(60), Duration::from_secs(15), Duration::from_secs(60)));

    let board = Board::offline("wire-slow");
    // 测试里把期限调短(不然要等上一分钟); 每隔 STEP 发一个字节 —— 每一次都没有超过"多久没动静", 可是合起来超过了期限
    let patience = Patience { idle: Duration::from_millis(1500), head: Duration::from_millis(500), body: Duration::from_millis(700) };
    const STEP: Duration = Duration::from_millis(100);
    // 期限过后最多再等这么久, 服务必须已经有动静了(机器忙的时候留点余地)
    const SLACK: Duration = Duration::from_secs(4);
    let door = board.serve(Listen { patience: Some(patience), ..Listen::default() });
    let host = format!("Host: 127.0.0.1:{}", door.port);
    let good = format!("GET /api/meta HTTP/1.1\r\n{host}\r\n\r\n");
    // 另开一个"多久没动静"放得很宽的: 慢慢发的请求头、请求体得是被它们各自的期限拦下的, 不是碰巧被这一条拦下的
    let roomy = board.serve(Listen { patience: Some(Patience { idle: Duration::from_secs(60), ..patience }), ..Listen::default() });
    let roomy_host = format!("Host: 127.0.0.1:{}", roomy.port);

    // 一个字节一个字节地发 `bytes`, 发到服务有动静为止; 返回从 `began` 起过了多久(发完了服务还没动静就是 None)
    let trickle = |wire: &mut Wire, bytes: &[u8], began: Instant| {
        for byte in bytes {
            wire.send(&[*byte]);
            if wire.heard_within(STEP) {
                return Some(began.elapsed());
            }
        }
        None
    };
    let filler = vec![b'a'; (SLACK.as_millis() / STEP.as_millis()) as usize];

    for (port, host) in [(door.port, &host), (roomy.port, &roomy_host)] {
        // 请求头慢慢发: 到了期限, 服务说一声(408)就断开
        let mut wire = Wire::open(port);
        let began = Instant::now();
        wire.send(format!("GET /api/meta HTTP/1.1\r\n{host}\r\nX-Slow: ").as_bytes());
        let took = trickle(&mut wire, &filler, began).expect("请求头迟迟发不完, 服务应当到点就不等了");
        assert!(took >= patience.head, "不该提前断开: 才过了 {took:?}");
        let reply = wire.reply().expect("服务应当说明为什么断开");
        assert_eq!((reply.status, reply.text().as_str(), reply.header("Connection")), (408, "请求头迟迟没有发完\n", Some("close")));
        assert_eq!(wire.rest(), b"");

        // 请求行就开始慢慢发的也一样
        let mut wire = Wire::open(port);
        let began = Instant::now();
        let took = trickle(&mut wire, &filler, began).expect("请求行迟迟发不完, 服务应当到点就不等了");
        assert!(took >= patience.head, "不该提前断开: 才过了 {took:?}");
        assert_eq!(wire.reply().map(|reply| reply.status), Some(408));

        // 请求体慢慢发: 到了期限, 直接断开(不回答)
        let mut wire = Wire::open(port);
        wire.send(format!("POST /api/watchlist HTTP/1.1\r\n{host}\r\nContent-Type: application/json\r\nContent-Length: 5000\r\n\r\n{{\"items\": [").as_bytes());
        let began = Instant::now();
        let took = trickle(&mut wire, &filler, began).expect("请求体迟迟发不完, 服务应当到点就不等了");
        assert!(took >= patience.body, "不该提前断开: 才过了 {took:?}");
        assert_eq!(wire.reply().map(|reply| reply.status), None);
    }

    // 连上了什么都不发: 等够了就悄悄断开
    let mut wire = Wire::open(door.port);
    let began = Instant::now();
    assert!(!wire.heard_within(patience.idle - Duration::from_millis(700)), "还没到期限, 不该断开");
    assert!(wire.heard_within(SLACK), "什么都不发的连接, 服务应当到点就断开");
    assert!(began.elapsed() >= patience.idle);
    assert_eq!(wire.reply().map(|reply| reply.status), None);

    // 长连接: 每个请求之间可以歇一会儿(只要不超过"多久没动静"), 歇的时间不算在下一个请求的期限里
    let mut wire = Wire::open(door.port);
    for round in 0..3 {
        wire.send(good.as_bytes());
        assert_eq!(wire.reply().map(|reply| reply.status), Some(200), "第 {round} 个请求");
        assert!(!wire.heard_within(patience.head + Duration::from_millis(200)), "歇着的长连接不该被当成发得慢");
    }
    // 请求头分几次发、中间稍微停一下, 只要在期限之内: 照常回答
    let (first, second) = good.split_at(good.len() / 2);
    wire.send(first.as_bytes());
    std::thread::sleep(patience.head / 4);
    wire.send(second.as_bytes());
    assert_eq!(wire.reply().map(|reply| reply.status), Some(200));
    assert_eq!(wire.rest(), b"");
    // 请求体也一样
    let items = json!({"items": []}).to_string();
    let mut wire = Wire::open(door.port);
    wire.send(format!("POST /api/watchlist HTTP/1.1\r\n{host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", items.len()).as_bytes());
    std::thread::sleep(patience.body / 4);
    wire.send(items.as_bytes());
    assert_eq!(wire.reply().map(|reply| reply.status), Some(200));
    assert!(board.lines.all().is_empty(), "到点断开不算服务出错: {:?}", board.lines.all());
}

/// 服务回答完就要断开、而对方还在发的时候(请求体没读、请求头没发完): 回答要能送到, 藏在后面的字节不能被当成下一个请求。
#[test]
fn a_reply_reaches_a_client_that_is_still_sending() {
    let board = Board::offline("wire-linger");
    let port = board.port;
    let host = format!("Host: 127.0.0.1:{port}");
    let hidden = format!("GET /api/meta HTTP/1.1\r\n{host}\r\n\r\n");
    // 请求体比允许的大得多, 里面还藏着一个请求
    let mut body = hidden.clone().into_bytes();
    body.resize(3 * MAX_BODY, b'x');
    let mut bytes = format!("POST /api/watchlist HTTP/1.1\r\n{host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(hidden.as_bytes());
    let (code, said) = raw(port, &bytes).expect("服务应当回答");
    assert_eq!(code, 400);
    assert!(said.contains("请求体太大"), "{said}");
    // 没登录的 POST(请求体没读)
    let door = board.serve(Listen { password: Some("long enough password"), ..Listen::default() });
    let mut bytes = format!("POST /api/watchlist HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", door.port, body.len()).into_bytes();
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(hidden.as_bytes());
    let (code, said) = raw(door.port, &bytes).expect("服务应当回答");
    assert_eq!((code, said.as_str()), (401, r#"{"error":"需要登录"}"#));

    // 对方还在发的那些字节(不太多的话), 服务是读掉了才关的: 连接好好地关上, 而不是被"复位" ——
    // 被复位的话, 有的系统上对方连刚才的回答都读不到(本机回环上碰巧读得到, 所以上面那几项查不出这一点)
    let tail = vec![b'x'; 300 * 1024];
    // 请求头被拒绝(这里是折行), 后面还跟着一大截
    let mut bytes = format!("GET /api/meta HTTP/1.1\r\n{host}\r\nX-A: 1\r\n more\r\n\r\n").into_bytes();
    bytes.extend_from_slice(&tail);
    let mut wire = Wire::open(port);
    wire.send(&bytes);
    assert_eq!(wire.reply().map(|reply| reply.status), Some(400));
    // 说完就表明"这边不再发了", 不用等对方先关(对方要是在等连接关上, 不该白等)
    assert!(wire.heard_within(Duration::from_secs(1)), "服务回答完应当马上表明不再发了");
    assert_eq!(wire.finish(), (Vec::new(), true), "请求头被拒绝之后, 连接应当是好好关上的");
    // 回答的时候请求体还没读(没登录的 POST)
    let mut bytes = format!("POST /api/watchlist HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", door.port, tail.len()).into_bytes();
    bytes.extend_from_slice(&tail);
    let mut wire = Wire::open(door.port);
    wire.send(&bytes);
    assert_eq!(wire.reply().map(|reply| reply.status), Some(401));
    assert_eq!(wire.finish(), (Vec::new(), true), "请求体没读就回答之后, 连接应当是好好关上的");
}
