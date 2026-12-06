//! 离线快照: 把页面和几天的数据打成一个可以单独打开的 HTML 文件。

use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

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
    board.app.remarks.change(&json!({OTHER: "起了名字没观察的", OTHER2: "榜上没有的也带上"})).unwrap();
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
    // 快照页脚写着生成它的看板是哪一版
    assert_eq!(meta["build"], crate::version::build().json());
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
    // 备注名整份带上(在快照里也能看、能改, 改的只存在打开它的浏览器里); 起了名字的地址不因此多带明细
    assert_eq!(data["remarks"], json!({OTHER.to_lowercase(): "起了名字没观察的", OTHER2.to_lowercase(): "榜上没有的也带上"}));
    assert_eq!(data["flags"], json!({}));
}

#[test]
fn snapshot_carries_known_api_user_flags_but_never_looks_any_up() {
    let board = Board::offline("snapshot-flags");
    let watchlist = Watchlist::open(None).unwrap();
    let online = App::new(parts(&board.bench, watchlist, Some(Arc::new(FakeApi::new())), &board.graph, silent()));
    assert_eq!(online.meta()["apiCheck"], true);
    online.flags.store(&json!({ME: true, OTHER: false, STRANGER: true}), "import").unwrap();
    let data = data_of(&online.snapshot(online.primary(), &[day()], 20, true).unwrap());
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
    app.remarks.change(&json!({ME: "私人起的名字"})).unwrap();
    let page = app.snapshot(app.primary(), &[day()], 0, false).unwrap();
    let data = data_of(&page);
    assert_eq!(pick(&data, &["watchlist", "detailAddresses", "remarks"]), json!([[], [], {}]));
    assert_eq!(unpack(&data["details"]), json!({"2026-12-03": {}}));
    assert!(!page.contains("私人备注") && !page.contains("私人起的名字"));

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
    let data = data_of(&app.snapshot(app.primary(), &[day()], 1, false).unwrap());
    assert_eq!(data["detailAddresses"], sorted_lower(&[rows[0][0].as_str().unwrap(), rows[7][0].as_str().unwrap()]));
    let data = data_of(&app.snapshot(app.primary(), &[day()], 5, false).unwrap());
    assert_eq!(data["detailAddresses"].as_array().map(Vec::len), Some(8)); // 不够两头各五个: 全部带上, 不重复
    assert!(matches!(app.snapshot(app.primary(), &[], 20, true), Err(Fail::Bad(_))));
}

#[test]
fn text_from_the_platform_cannot_break_out_of_the_page() {
    let board = Board::offline("snapshot-evil");
    let evil = "</script><script>alert(1)</script><!--";
    board.bench.cache.save_names(&[(ME, evil)], board.bench.clock.get()).unwrap();
    board.app.watchlist.replace(&json!([{"address": ME, "label": "</script><img src=x>", "note": evil}])).unwrap();
    board.app.remarks.change(&json!({OTHER: evil})).unwrap();
    let page = board.app.snapshot(board.app.primary(), &[day()], 20, true).unwrap();
    let blob = embedded(&page);
    assert!(!blob.contains('<')); // 数据里的尖括号全部转义了
    assert_eq!(data_of(&page)["names"][ME.to_lowercase()], evil);
    assert_eq!(data_of(&page)["remarks"][OTHER.to_lowercase()], evil);
    assert_eq!(page.matches("alert(1)").count(), 3); // 昵称、备注、备注名各一次, 都在数据里、都转义过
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
    assert!(matches!(board.app.snapshot(board.app.primary(), &[day()], 20, true), Err(Fail::NotFound(_))));
    assert_eq!(board.get("/").status, 404);
}

/// 生成一份快照要把那几天的榜单逐天展开, 很占内存: 来多少个请求, 同一时刻也只做一份。
#[test]
fn only_one_snapshot_is_built_at_a_time() {
    let board = Board::offline("snapshot-turn");
    board.app.watchlist.replace(&json!([{"address": STRANGER, "label": "私人备注"}])).unwrap();
    let path = "/api/snapshot?end=2026-12-03";
    let busy = "另一份离线快照还在生成";
    let error = |reply: &Reply| reply.json()["error"].as_str().unwrap_or_default().to_string();
    let settled = |door: &Door, waiting: usize| {
        let started = Instant::now();
        while door.site().snapshots.waiting() != waiting {
            assert!(started.elapsed() < Duration::from_secs(20), "排队的一直不是 {waiting} 个");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // 排队的最多两个: 前面那一份没做完, 后来的两个等着, 再来的直接请它过会儿再来
    let door = board.serve(Listen { snapshot_line: Some((Duration::from_secs(60), 2)), ..Listen::default() });
    let port = door.port;
    let held = door.site().snapshots.enter().expect("没有别人在做, 应当进得去");
    let (answers, arrived) = mpsc::channel::<Reply>();
    let waiters: Vec<_> = (0..2)
        .map(|_| {
            let answers = answers.clone();
            std::thread::spawn(move || answers.send(Ask::new(port, "GET", path).send()).unwrap())
        })
        .collect();
    settled(&door, 2);
    let turned_away = door.ask("GET", path).send();
    assert_eq!((turned_away.status, error(&turned_away).starts_with(busy)), (400, true), "{}", turned_away.excerpt());
    assert!(arrived.recv_timeout(Duration::from_millis(300)).is_err()); // 排着队的两个还在等, 没有抢着做
    assert_eq!(door.get("/api/meta").status, 200); // 别的请求不受影响
    drop(held);
    for _ in 0..2 {
        let reply = arrived.recv_timeout(Duration::from_secs(30)).expect("前面的做完了, 排队的却没有接着做");
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("Content-Disposition"), Some("attachment; filename=\"predict-board-2026-12-03.html\""));
        assert!(std::str::from_utf8(&reply.body).unwrap().contains("私人备注"));
    }
    for waiter in waiters {
        waiter.join().unwrap();
    }
    settled(&door, 0);

    // 没做成的(这一天还没到)、被拒绝的, 都把位置让出来了: 接着来的照常能做
    assert_eq!(door.ask("GET", "/api/snapshot?end=2026-12-03&watchlist=2").send().status, 400);
    assert_eq!(door.ask("GET", "/api/snapshot?end=2026-12-03&days=15").send().status, 400);
    let without = door.get("/api/snapshot?end=2026-12-03&watchlist=0");
    assert_eq!(without.status, 200);
    let page = std::str::from_utf8(&without.body).unwrap();
    assert!(!page.contains("私人备注")); // 勾掉"带上观察列表"的: 标签和备注不在文件里
    assert_eq!(data_of(page)["watchlist"], json!([]));
    assert!(std::str::from_utf8(&door.get("/api/snapshot?end=2026-12-03&watchlist=1").body).unwrap().contains("私人备注"));

    // 等得太久的也不再等: 这里只等 0.3 秒
    let hasty = board.serve(Listen { snapshot_line: Some((Duration::from_millis(300), 5)), ..Listen::default() });
    let held = hasty.site().snapshots.enter().unwrap();
    let started = Instant::now();
    let gave_up = hasty.ask("GET", path).send();
    let waited = started.elapsed();
    assert_eq!((gave_up.status, error(&gave_up).starts_with(busy)), (400, true));
    assert!(waited >= Duration::from_millis(280) && waited < Duration::from_secs(10), "{waited:?}");
    assert_eq!(hasty.site().snapshots.waiting(), 0); // 不等了的, 不再算在排队的里面
    drop(held);
    assert_eq!(hasty.get(path).status, 200);

    // 参数不对的请求不占位置、也不排队: 前面有人在做, 它照样马上得到回答
    let held = hasty.site().snapshots.enter().unwrap();
    let started = Instant::now();
    assert_eq!(hasty.ask("GET", "/api/snapshot?end=nope").send().status, 400);
    assert_eq!(hasty.ask("GET", "/api/snapshot?days=99").send().status, 400);
    assert!(started.elapsed() < Duration::from_millis(250), "{:?}", started.elapsed());
    drop(held);
}

#[test]
fn a_turn_lets_one_in_at_a_time() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let turn = crate::web::Turn::new(Duration::from_secs(30), 64);
    let (inside, most, done) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        for _ in 0..24 {
            scope.spawn(|| {
                let _held = turn.enter().expect("排得上, 也等得到");
                let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(3));
                inside.fetch_sub(1, Ordering::SeqCst);
                done.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    assert_eq!((most.load(Ordering::SeqCst), done.load(Ordering::SeqCst), turn.waiting()), (1, 24, 0));

    // 排队的名额满了: 再来的不等。里面的人出了意外(线程中断)也会把位置让出来
    let narrow = crate::web::Turn::new(Duration::from_secs(30), 0);
    let held = narrow.enter().unwrap();
    let started = Instant::now();
    assert!(narrow.enter().is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(held);
    let crashed = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let _held = narrow.enter().unwrap();
                panic!("故意的");
            })
            .join()
    });
    assert!(crashed.is_err());
    assert!(narrow.enter().is_some());
}
