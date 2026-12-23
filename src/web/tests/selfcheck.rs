//! 联网自检(设置里的"联网自检"): Predict 接口、Telegram 机器人、Etherscan Key 各一行说明;
//! Etherscan 常见的英文出错换成中文说明, Key 不出现在任何说明里。

use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::api::ApiError;
use crate::client::{Api, HttpReply, Query};
use crate::fixtures::{make_market, FakeApi};
use crate::web::anomaly::{etherscan_check, etherscan_hint};
use crate::web::flags::Poster;
use crate::web::telegram::TelegramConfig;
use crate::web::SharedApi;

use super::site::*;

struct OkPoster;

impl Poster for OkPoster {
    fn post(&self, _url: &str, _body: &[u8], _headers: &[(&str, &str)], _timeout: f64) -> Result<HttpReply, String> {
        Ok(HttpReply { status: 200, headers: Vec::new(), body: br#"{"ok":true,"result":{"message_id":1}}"#.to_vec() })
    }
}

/// 什么都答 401 的接口(Key 不对)
struct DeniedApi;

impl Api for DeniedApi {
    fn get(&self, _path: &str, _query: &Query) -> Result<Value, ApiError> {
        Err(ApiError { status: 401, message: "HTTP 401: API Key 无效或缺失".into(), reset: None })
    }
}

fn states(reply: &Value) -> Vec<(String, String)> {
    reply["items"].as_array().unwrap().iter().map(|item| (item["result"]["state"].as_str().unwrap().to_string(), item["result"]["text"].as_str().unwrap().to_string())).collect()
}

#[test]
fn selfcheck_reports_predict_telegram_and_etherscan_in_plain_words() {
    // 时钟在 12:00: 刚收盘的那一轮是 11:50 开盘的(收盘过了 1 分钟以上)
    let now = MIDNIGHT + 12 * 3600;
    let start = now - 600;
    let mut kit = Kit::online("selfcheck", FakeApi::new().category(start, vec![make_market(77, start, Some("Up"))]));
    kit.parts.telegram = TelegramConfig::from_inputs(Some("123456:SelfCheckSecretToken"), Some("-100123, -100456"), None, Some("https://tg.test"), None).unwrap();
    kit.parts.tg_poster = Some(Arc::new(OkPoster));
    let board = kit.open();

    let reply = board.get_json("/api/selfcheck");
    let got = states(&reply);
    assert_eq!(got.len(), 4, "{reply}");
    assert_eq!(got[0].0, "ok", "{reply}");
    assert!(got[0].1.contains("接口正常") && got[0].1.contains("读出了结果"), "{reply}");
    assert_eq!(got[1].0, "ok", "{reply}");
    assert!(got[1].1.contains("后台同步都在正常走") && got[1].1.contains("最新"), "{reply}");
    assert_eq!(got[2].0, "ok", "{reply}");
    assert!(got[2].1.contains("2 个会话") && got[2].1.contains("还没发过测试消息"), "{reply}");
    assert_eq!(got[3].0, "off", "{reply}");
    assert!(got[3].1.contains("没配置"), "{reply}");
    assert!(!reply.to_string().contains("SelfCheckSecretToken"), "Bot Token 不能出现在回答里");
    let asked = |calls: Vec<(String, Vec<(String, String)>)>| calls.iter().filter(|(path, _)| path.starts_with("/categories/")).count();
    assert_eq!(asked(board.api().calls()), 1);

    // 15 秒内再点: 给上次的, 不再问接口
    let again = board.get_json("/api/selfcheck");
    assert_eq!(again, reply);
    assert_eq!(asked(board.api().calls()), 1);
    board.bench.clock.advance(20.0);
    board.get_json("/api/selfcheck");
    assert_eq!(asked(board.api().calls()), 2);

    // Key 不对: 说清楚是 Key 被拒绝
    let mut kit = Kit::new("selfcheck-denied");
    kit.parts.api = Some(Arc::new(DeniedApi) as SharedApi);
    let denied = kit.open();
    let got = states(&denied.get_json("/api/selfcheck"));
    assert_eq!(got[0].0, "bad");
    assert!(got[0].1.contains("API Key 被拒绝"), "{got:?}");
    assert_eq!(got[2].0, "off");

    // 离线看板: 都写明没连
    let offline = Board::offline("selfcheck-offline");
    let got = states(&offline.get_json("/api/selfcheck"));
    assert_eq!((got[0].0.as_str(), got[1].0.as_str(), got[3].0.as_str()), ("off", "off", "off"));
    assert!(got[0].1.contains("离线"), "{got:?}");
}

/// 本地假 Etherscan: 按顺序回答给的几条(状态码, 内容), 记下收到的请求行。
fn fake_etherscan(replies: Vec<(u16, String)>) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (status, body) in replies {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string();
            let _ = tx.send(head);
            let reason = if status == 200 { "OK" } else { "Error" };
            let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (format!("http://127.0.0.1:{port}/v2/api"), rx)
}

#[test]
fn etherscan_check_explains_common_answers_without_leaking_the_key() {
    let key = "SECRETKEY123";
    let free_tier = "Free API access is not supported for this chain. Please upgrade your api plan for full chain coverage. https://etherscan.io/apis";
    let replies = vec![
        (200, json!({"status": "1", "message": "OK", "result": [{"hash": "0x1"}]}).to_string()),
        (200, json!({"status": "0", "message": "No transactions found", "result": []}).to_string()),
        (200, json!({"status": "0", "message": "NOTOK", "result": free_tier}).to_string()),
        (200, json!({"status": "0", "message": "NOTOK", "result": "Invalid API Key (#err2)|SECRETKEY123"}).to_string()),
        (200, json!({"status": "0", "message": "NOTOK", "result": "Max calls per sec rate limit reached (3/sec)"}).to_string()),
        (502, "<html>bad gateway</html>".to_string()),
        (200, "not json".to_string()),
    ];
    let (base, requests) = fake_etherscan(replies);
    let agent = ureq::Agent::config_builder().http_status_as_error(false).build().new_agent();
    let mut results = Vec::new();
    for _ in 0..7 {
        let (ok, text, detail) = etherscan_check(&agent, &base, key);
        results.push((ok, format!("{text} | {}", detail.unwrap_or_default())));
    }
    let first = requests.recv().unwrap();
    assert!(first.contains("chainid=56") && first.contains("action=tokentx") && first.contains("offset=1"), "{first}");
    assert!(results[0].0 && results[1].0, "有转账、没有转账都算 Key 能用: {results:?}");
    assert!(!results[2].0 && results[2].1.contains("免费版") && results[2].1.contains("BNB 链"), "{results:?}");
    assert!(!results[3].0 && results[3].1.contains("Key 无效"), "{results:?}");
    assert!(!results[4].0 && results[4].1.contains("限流"), "{results:?}");
    assert!(!results[5].0 && results[5].1.contains("502"), "{results:?}");
    assert!(!results[6].0 && results[6].1.contains("读不懂"), "{results:?}");
    assert!(results.iter().all(|(_, text)| !text.contains(key)), "说明里不能有 Key: {results:?}");
    // 连不上的: 说明里也不能有 Key(出错信息里常带着完整的请求地址)
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://127.0.0.1:{}/v2/api", closed.local_addr().unwrap().port());
    drop(closed);
    let (ok, text, detail) = etherscan_check(&agent, &dead, key);
    assert!(!ok && text.contains("连不上"), "{text}");
    assert!(!detail.unwrap_or_default().contains(key));

    assert!(etherscan_hint("Missing/Invalid API Key").is_some());
    assert_eq!(etherscan_hint("Query Timeout occured. Please select a smaller result dataset"), None);
}
