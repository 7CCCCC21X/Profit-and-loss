//! 停更、等平台结算、换新协议的横幅怎么写(calc.healthNotes): 哪几个市场停在几点、为什么、什么时候再试。
//! 全是造的数据(12 月 3 日上午, 北京时间)。

use serde_json::{json, Value};

use super::page::{page, run_node};

const SETUP: &str = r#"
    const base = 1796227200;           // 12 月 3 日 00:00(北京时间)
    const now = base + 10 * 3600 + 1800;   // 10:30
    PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 28800 };
    const market = (series, label, latest, trouble, change) => ({ series, label, latest, trouble: trouble || null, switch: change || null });
    const api = (since, reason) => ({ cause: 'api', since, reason: reason || '接口出错: HTTP 502', retryAt: null });
    const notes = (markets, series) => PB.calc.healthNotes({ markets }, series || 'btc-updown-5m', 28800, now);
"#;

fn run(body: &str) -> Option<Value> {
    run_node(&page(&format!("{SETUP}{body}")), &json!({}))
}

#[test]
fn stopped_markets_are_grouped_by_reason_with_the_current_one_first() {
    let Some(found) = run(
        r#"
        const key = { cause: 'key', since: now - 900, reason: 'HTTP 403: 被拒绝', retryAt: now + 300 };
        output({
          fine: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 300)]),
          none: PB.calc.healthNotes(null, 'btc-updown-5m', 28800, now),
          one: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 1800, key)]),
          // 报错文字不一样的接口错误算一个原因; 正在看的排最前; 超过 4 个写"等 N 个市场"; 昨天就停了的写日期
          many: notes([
            market('eth-updown-5m', 'ETH 5 分钟', now - 1800, api(now - 900)), market('bnb-updown-5m', 'BNB 5 分钟', base - 600, api(now - 900, '接口出错: 超时')),
            market('a', 'A', now - 1800, api(now - 900)), market('b', 'B', null, api(now - 900)),
            market('btc-updown-5m', 'BTC 5 分钟', now - 2100, api(now - 900)),
          ]),
          two: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 1800, key), market('a', 'A', now - 1800, { cause: 'data', since: now - 900, reason: '10:00 开盘的一轮成交读不懂', retryAt: null })]),
          // 磁盘快满了另有横幅, 这里不重复写; 表格里还是算停更
          disk: [notes([market('btc-updown-5m', 'BTC 5 分钟', now, { cause: 'disk', since: now, reason: '磁盘快满了', retryAt: null })]).stopped,
            PB.calc.stopped({ trouble: { cause: 'disk' } }), PB.calc.stopped({ trouble: { cause: 'unsettled' } }), PB.calc.stopped({ trouble: null })],
        });
    "#,
    ) else {
        return;
    };
    let nothing = json!({"stopped": null, "waiting": null, "moved": null});
    assert_eq!((&found["fine"], &found["none"]), (&nothing, &nothing));
    let tail = "好了这条自己消失。这段时间榜单和各种提醒都停在上面的时间, 先别照着它下单。";
    assert_eq!(found["one"]["stopped"], json!({"title": "数据停更了", "text": format!("BTC 5 分钟停在 10:00: HTTP 403: 被拒绝。看板会自动再试(下一次 10:35), {tail}")}));
    assert_eq!(
        found["many"]["stopped"]["text"],
        format!("BTC 5 分钟停在 09:55、ETH 5 分钟停在 10:00、BNB 5 分钟停在 12-02 23:50、A停在 10:00 等 5 个市场: 接口出错: HTTP 502。看板会自动再试, {tail}")
    );
    assert_eq!(found["two"]["stopped"]["text"], format!("BTC 5 分钟停在 10:00: HTTP 403: 被拒绝; A停在 10:00: 10:00 开盘的一轮成交读不懂。看板会自动再试(下一次 10:35), {tail}"));
    assert_eq!(found["disk"], json!([null, true, false, false]));
}

/// 看板重启以后接口一次都没连上过: 看到的全是以前存下来的, 标题写明白。正在看的市场下一轮还没出来的, 数据还不算旧, 只说没连上。
#[test]
fn a_restart_without_the_api_says_the_data_is_old() {
    let Some(found) = run(
        r#"
        const cold = { cause: 'unreached', since: now - 20, reason: '看板启动以后还没连上 Predict 接口(HTTP 502)', retryAt: null };
        const btc = (latest, trouble) => ({ ...market('btc-updown-5m', 'BTC 5 分钟', latest, trouble || cold), interval: 300 });
        const gold = { ...market('xau-updown-5m', 'XAU 5 分钟', base - 3600, cold), interval: 300 };
        output({
          old: notes([gold, btc(now - 7200)]).stopped,
          // 别的市场停得再久, 标题也照正在看的这个说
          fresh: [359, 360].map((age) => notes([gold, btc(now - age)]).stopped.title),
          empty: notes([btc(null)]).stopped,
          // 有的是别的毛病(缓存写不进去): 照"停更"写
          mixed: notes([btc(now - 7200, { cause: 'store', since: now - 20, reason: '缓存写不进去', retryAt: now + 30 }), gold]).stopped.title,
          table: PB.calc.stopped(btc(now - 7200)),
        });
    "#,
    ) else {
        return;
    };
    let tail = "看板启动以后还没连上 Predict 接口(HTTP 502)。看板会自动再试, 好了这条自己消失。这段时间榜单和各种提醒都停在上面的时间, 先别照着它下单。";
    assert_eq!(found["old"], json!({"title": "现在是旧数据", "text": format!("BTC 5 分钟停在 08:30、XAU 5 分钟停在 12-02 23:00: {tail}")}));
    assert_eq!(found["fresh"], json!(["还没连上 Predict 接口", "现在是旧数据"]));
    assert_eq!(found["empty"], json!({"title": "现在是旧数据", "text": format!("BTC 5 分钟还没有数据: {tail}")}));
    assert_eq!((&found["mixed"], &found["table"]), (&json!("数据停更了"), &json!(true)));
}

#[test]
fn waiting_and_protocol_notes() {
    let Some(found) = run(
        r#"
        const waiting = { cause: 'unsettled', since: now - 720, reason: '平台还没给出 10:10 开盘那一轮的结果', retryAt: null };
        const change = (at) => ({ at, protocol: 'PREDICT' });
        output({
          // 等平台结算: 只说正在看的市场
          mine: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 1200, waiting)]).waiting,
          other: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 300), market('a', 'A', now - 1200, waiting)]).waiting,
          coming: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 300), market('eth-updown-5m', 'ETH 5 分钟', now - 300, null, change(base + 86400 + 3600))]).moved,
          here: notes([market('btc-updown-5m', 'BTC 5 分钟', now - 1200, { cause: 'protocol', since: now - 900, reason: 'x', retryAt: null }, change(now - 1200)), market('a', 'A', now - 300, null, change(now + 3600))]),
        });
    "#,
    ) else {
        return;
    };
    assert_eq!(found["mine"], json!({"title": "在等平台结算", "text": "平台还没给出 10:10 开盘那一轮的结果, 收盘已经 12 分钟了。结算出来会自动补上。"}));
    assert_eq!(found["other"], Value::Null);
    let tail = "。这一版看板读不到新协议上的成交: 从那一轮起没有新的榜单、对手方和实时成交, 不是没人交易; 以前的数据不受影响。";
    assert_eq!(
        found["coming"],
        json!({"title": "有市场要换到 Predict 新协议上", "text": format!("ETH 5 分钟(12-04 01:00 开盘的一轮起要换){tail}"), "key": "eth-updown-5m@1796317200", "here": false})
    );
    let here = &found["here"]["moved"];
    assert_eq!((&here["title"], &here["here"]), (&json!("有市场换到 Predict 新协议上了"), &json!(true)));
    assert_eq!(here["text"], format!("BTC 5 分钟(10:10 开盘的一轮起已经换)、A(11:30 开盘的一轮起要换){tail}"));
    assert_eq!(found["here"]["stopped"], Value::Null, "换协议另写一条, 不算停更");
}
