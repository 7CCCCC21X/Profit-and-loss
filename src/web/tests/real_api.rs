//! 连真实的 Predict 接口, 检查看板读的那几样东西还是原来的样子(默认不跑, 不占接口额度)。
//!
//! 跑法: `PREDICT_LIVE=1 PREDICT_LIVE_ADDRESS=<一个最近在 BTC 5 分钟交易过的地址> cargo test -- --ignored real_api`
//! (要有 PREDICT_API_KEY; 一共十来个请求)。只打印数量和状态, 不打印地址和昵称。

use serde_json::Value;

use crate::api::MAINNET_URL;
use crate::client::{Api, PredictClient, Query};
use crate::rank::fetch_names;
use crate::web::anomaly::extract_wallet_fill;
use crate::web::telegram::{probe_category, ProbeOutcome};

const SERIES: &str = "btc-updown-5m";

fn live() -> Option<PredictClient> {
    std::env::var("PREDICT_LIVE").ok()?;
    Some(PredictClient::connect(MAINNET_URL, std::env::var("PREDICT_API_KEY").ok()).expect("建不了客户端"))
}

/// 平局快探测读的 `/categories/{轮次}`: 刚收盘的几轮都能读出结果(或者还没结算), 不是没权限、没这一轮、读不懂。
#[test]
#[ignore = "连真实的 Predict 接口"]
fn real_api_probe_reads_just_closed_rounds() {
    let Some(api) = live() else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut settled = 0;
    for back in 2..6 {
        let start = (now / 300 - back) * 300;
        let outcome = probe_category(&api, SERIES, start);
        println!("{back} 轮前收盘: {outcome:?}");
        match outcome {
            ProbeOutcome::Tie(..) | ProbeOutcome::SettledOther => settled += 1,
            ProbeOutcome::Retry => {}
            other => panic!("快探测读不了刚收盘的一轮: {other:?}"),
        }
    }
    assert!(settled >= 2, "收盘 10 分钟以上的几轮应当都结算了");
    // 以前真判了平局的轮次(PREDICT_LIVE_TIE_STARTS, 逗号分开的开盘时间): 要读成平局, 起止价也读得出来
    for start in std::env::var("PREDICT_LIVE_TIE_STARTS").unwrap_or_default().split(',').filter_map(|text| text.trim().parse::<i64>().ok()) {
        let outcome = probe_category(&api, SERIES, start);
        println!("以前判平局的一轮: {outcome:?}");
        assert!(matches!(outcome, ProbeOutcome::Tie(Some(_), Some(_))), "应当读成平局: {outcome:?}");
    }
}

/// 昵称(`/account/{地址}`)和最近 24 小时成交(`/orders/matches`, 异常监控的钱包画像用): 读得到、读得懂。
#[test]
#[ignore = "连真实的 Predict 接口"]
fn real_api_names_and_fills_for_an_active_wallet() {
    let Some(api) = live() else { return };
    let Ok(address) = std::env::var("PREDICT_LIVE_ADDRESS") else { return };
    let address = address.trim().to_ascii_lowercase();
    let names = fetch_names(&api, std::slice::from_ref(&address), 1);
    assert_eq!(names.len(), 1, "昵称接口没回答");
    println!("昵称: {}", if names[0].1.is_empty() { "(没有设置)" } else { "(有)" });

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let query = Query::new().with("signerAddress", &address).with("executedAfter", (now - 7 * 86_400) * 1000).with("first", 50);
    let payload: Value = api.get("/orders/matches", &query).expect("成交接口出错");
    let events = payload["data"].as_array().cloned().unwrap_or_default();
    let parsed: Vec<Value> = events.iter().filter_map(|event| extract_wallet_fill(event, &address)).collect();
    println!("近 7 天成交(第一页): {} 条, 读懂 {} 条, 还有下一页: {}", events.len(), parsed.len(), payload["cursor"].as_str().is_some_and(|c| !c.is_empty()));
    for fill in parsed.iter().take(3) {
        let keys: Vec<&str> = fill.as_object().map(|o| o.keys().map(String::as_str).collect()).unwrap_or_default();
        println!("  一条成交里有: {}", keys.join(", "));
    }
    if !events.is_empty() {
        assert!(!parsed.is_empty(), "有成交但一条都读不懂: 接口的格式变了?");
    }
}
