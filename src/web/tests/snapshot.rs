//! 离线快照: 把页面和几天的数据打成一个可以单独打开的 HTML 文件。

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::web::app::App;
use crate::web::assets::Assets;
use crate::web::flags::{FLAG_NO, FLAG_YES};
use crate::web::watch::Watchlist;
use crate::web::{silent, Fail};

use super::site::*;

/// 快照里压缩过的一块数据: base64 -> gzip -> JSON。
fn unpack(packed: &Value) -> Value {
    let raw = STANDARD.decode(packed.as_str().expect("压缩过的数据应当是一段文字")).expect("不是 base64");
    serde_json::from_slice(&unzip(&raw)).expect("解开以后不是 JSON")
}

/// 快照页面里内嵌的那份数据(还是 JSON 文字)。
fn embedded(page: &str) -> &str {
    let marker = "<script type=\"application/json\" id=\"snapshot-data\">";
    let start = page.find(marker).expect("页面里没有内嵌的数据") + marker.len();
    let length = page[start..].find("</script>").expect("内嵌的数据没有结尾");
    &page[start..start + length]
}

/// 同上, 解析好的。
fn data_of(page: &str) -> Value {
    serde_json::from_str(embedded(page)).expect("内嵌的数据不是 JSON")
}

#[test]
fn snapshot_is_one_self_contained_page() {
    let board = Board::offline("snapshot-page");
    let now = board.bench.clock.get();
    board.app.watchlist.replace(&json!([{"address": STRANGER, "label": "关注但没成交", "note": "备注"}])).unwrap();
    board.bench.cache.save_names(&[(ME, "阿猫"), (STRANGER, "路人")], now).unwrap();
    let reply = board.get("/api/snapshot?end=2026-12-03&days=2");
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("Content-Disposition"), Some("attachment; filename=\"predict-board-2026-12-03.html\""));
    let page = reply.text();
    assert_eq!(references(&page), Vec::<String>::new()); // 脚本和样式都内嵌了
    assert!(!page.contains(" src=\""));
    assert!(page.contains("default-src 'none'"));
    assert!(page.find("Content-Security-Policy").unwrap() < page.find("<script").unwrap());
    assert!(page.contains("PB.inflateRaw"));
    assert!(!page.contains("id=\"login\"") && !page.contains("正在登录")); // 登录页和它的脚本不在里面

    let data = data_of(&page);
    let meta = &data["meta"];
    assert_eq!(meta.get("login"), None); // 快照是一个离线文件, 没有登录这回事(页面上也就没有"退出登录")
    assert_eq!((meta["snapshot"].as_bool(), meta["online"].as_bool(), meta["generatedAt"].as_f64()), (Some(true), Some(false), Some(now)));
    assert_eq!(each(&data["status"]["days"], |info| info["date"].clone()), json!(["2026-12-02", "2026-12-03"]));
    let mut days: Vec<&str> = data["days"].as_object().unwrap().keys().map(String::as_str).collect();
    days.sort_unstable();
    assert_eq!(days, ["2026-12-02", "2026-12-03"]);
    assert_eq!(unpack(&data["days"]["2026-12-03"]), board.bench.day_data(&board.bench.engine()));
    assert_eq!(unpack(&data["days"]["2026-12-02"])["rows"], json!([]));
    let details = unpack(&data["details"]);
    assert_eq!(details["2026-12-02"], json!({}));
    let records = board.bench.engine().address_days(day(), &[ME.to_string(), OTHER.to_string()]).unwrap();
    assert_eq!(details["2026-12-03"], json!(records));
    assert_eq!(data["detailAddresses"], sorted_lower(&[ME, OTHER, STRANGER]));
    assert_eq!(data["names"], json!({ME.to_lowercase(): "阿猫"})); // 只带榜上有的地址的昵称
    assert_eq!(data["watchlist"][0]["label"], "关注但没成交");
    assert_eq!(data["flags"], json!({}));
}

#[test]
fn snapshot_carries_known_api_user_flags_but_never_looks_any_up() {
    let board = Board::offline("snapshot-flags");
    let watchlist = Watchlist::open(None).unwrap();
    let online = App::new(parts(&board.bench, watchlist, Some(Arc::new(FakeApi::new())), &board.graph, silent()));
    assert_eq!(online.meta()["apiCheck"], true);
    online.flags.store(&json!({ME: true, OTHER: false, STRANGER: true}), "import").unwrap();
    let data = data_of(&online.snapshot(&[day()], 20, true).unwrap());
    assert_eq!(data["flags"], json!({ME.to_lowercase(): FLAG_YES, OTHER.to_lowercase(): FLAG_NO})); // 只带榜上有的地址
    assert_eq!(pick(&data["meta"], &["apiCheck", "online"]), json!([false, false])); // 打开快照的人不会因此去连任何网站
    assert!(board.graph.calls().is_empty());
    online.stop();
}

#[test]
fn snapshot_options() {
    let board = Board::offline("snapshot-options");
    let app = &board.app;
    app.watchlist.replace(&json!([{"address": STRANGER, "label": "私人备注"}])).unwrap();
    let page = app.snapshot(&[day()], 0, false).unwrap();
    let data = data_of(&page);
    assert_eq!(pick(&data, &["watchlist", "detailAddresses"]), json!([[], []]));
    assert_eq!(unpack(&data["details"]), json!({"2026-12-03": {}}));
    assert!(!page.contains("私人备注"));

    for index in 2..8 {
        // 六个地址各赚各的, 只要两头各一个的明细。地址和份数是现算出来的, Trade 只收写死的字面量, 所以这一笔自己拼
        let start = MIDNIGHT + index * 300;
        let (buyer, shares) = (format!("0x{index:040x}"), (100 * index).to_string());
        let market = make_market(market_id_of(start), start, Some("Up"));
        settle_events(&board.bench.cache, start, vec![taker_buy_at(market, &buyer, UP, &shares, "0.5", &iso(start + 60))]);
    }
    let board_day = board.bench.day_data(&board.bench.engine());
    let rows = board_day["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    let data = data_of(&app.snapshot(&[day()], 1, false).unwrap());
    assert_eq!(data["detailAddresses"], sorted_lower(&[rows[0][0].as_str().unwrap(), rows[7][0].as_str().unwrap()]));
    let data = data_of(&app.snapshot(&[day()], 5, false).unwrap());
    assert_eq!(data["detailAddresses"].as_array().map(Vec::len), Some(8)); // 不够两头各五个: 全部带上, 不重复
    assert!(matches!(app.snapshot(&[], 20, true), Err(Fail::Bad(_))));
}

#[test]
fn text_from_the_platform_cannot_break_out_of_the_page() {
    let board = Board::offline("snapshot-evil");
    let evil = "</script><script>alert(1)</script><!--";
    board.bench.cache.save_names(&[(ME, evil)], board.bench.clock.get()).unwrap();
    board.app.watchlist.replace(&json!([{"address": ME, "label": "</script><img src=x>", "note": evil}])).unwrap();
    let page = board.app.snapshot(&[day()], 20, true).unwrap();
    let blob = embedded(&page);
    assert!(!blob.contains('<')); // 数据里的尖括号全部转义了
    assert_eq!(data_of(&page)["names"][ME.to_lowercase()], evil);
    assert_eq!(page.matches("alert(1)").count(), 2); // 昵称和备注各一次, 都在数据里、都转义过
    assert!(!page.contains("<script>alert(1)"));
    assert!(!page.contains("<img src=x>"));
}

#[test]
fn missing_asset_is_reported() {
    let mut kit = Kit::new("snapshot-missing");
    let empty = kit.bench.dir.0.join("web");
    std::fs::create_dir_all(&empty).unwrap();
    kit.parts.assets = Assets::Folder(empty);
    let board = kit.open();
    assert!(matches!(board.app.snapshot(&[day()], 20, true), Err(Fail::NotFound(_))));
    assert_eq!(board.get("/").status, 404);
}
