//! 观察列表。

use std::path::Path;

use serde_json::{json, Value};

use super::support::*;
use crate::py::{dumps, head, Json};
use crate::web::watch::{revision, Saved, Watchlist, FAIL_NEXT_RENAME};
use crate::web::{Fail, MAX_WATCH};

/// 文件夹里都有哪些文件(按名字排)。
fn listing(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).unwrap();
    let mut names: Vec<String> = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn items_are_cleaned_and_saved() {
    let bench = Bench::new("watch-saved");
    let path = bench.dir.0.join("sub").join("watchlist.json");
    let watch = Watchlist::open(Some(&path)).unwrap();
    assert!(watch.get().is_empty());
    let saved = watch
        .replace(&json!([
            {"address": ME, "label": "  做市   商 A ", "note": " 尾盘才进 \n", "addedAt": 123, "extra": "丢掉"},
            {"address": recased(ME), "label": "重复的"},
            {"address": ME2, "label": "x".repeat(100), "note": "y".repeat(500), "addedAt": "不是数字"},
        ]))
        .unwrap();
    assert_eq!(
        saved,
        [
            json!({"address": ME, "label": "做市 商 A", "note": "尾盘才进", "addedAt": 123}),
            json!({"address": ME2, "label": "x".repeat(40), "note": "y".repeat(200), "addedAt": 0}),
        ]
    );
    assert_eq!(watch.addresses(), [ME, ME2]);
    assert_eq!(Watchlist::open(Some(&path)).unwrap().get(), saved); // 重启以后还在
    assert_eq!(listing(path.parent().unwrap()), ["watchlist.json"]); // 没有留下临时文件
}

#[test]
fn bad_lists_are_rejected_and_nothing_changes() {
    let bench = Bench::new("watch-bad");
    let watch = Watchlist::open(Some(&bench.dir.0.join("watchlist.json"))).unwrap();
    watch.replace(&json!([{"address": ME}])).unwrap();
    let crowd: Vec<Value> = (0..=MAX_WATCH).map(|index| json!({"address": format!("0x{index:040x}")})).collect();
    for bad in [
        Value::Null,
        json!("x"),
        json!([1]),
        json!([{"address": "0x123"}]),
        json!([{"address": format!("{ME}00")}]),
        json!([{}]),
        Value::Array(crowd),
    ] {
        assert!(matches!(watch.replace(&bad), Err(Fail::Bad(_))), "{}", head(&bad.to_string(), 80));
    }
    assert_eq!(watch.addresses(), [ME]);
}

#[test]
fn unreadable_file_is_reported() {
    let bench = Bench::new("watch-unreadable");
    let path = bench.dir.0.join("watchlist.json");
    for text in ["{不是 JSON", r#""just a string""#, r#"[{"address": "0x12"}]"#, r#"{"items": {"a": 1}}"#] {
        std::fs::write(&path, text).unwrap();
        let message = Watchlist::open(Some(&path)).err().unwrap_or_else(|| panic!("这样的文件不该读得出来: {text}"));
        assert!(message.contains(path.to_str().unwrap()), "{message}");
    }
}

#[test]
fn hand_written_files_are_accepted() {
    let bench = Bench::new("watch-hand");
    let path = bench.dir.0.join("watchlist.json");
    let item = json!({"address": ME, "label": "手写的"});
    for written in [json!([item]), json!({"items": [item]})] {
        std::fs::write(&path, dumps(&written, Json::SPACED_ASCII)).unwrap();
        assert_eq!(Watchlist::open(Some(&path)).unwrap().get(), [json!({"address": ME, "label": "手写的", "note": "", "addedAt": 0})]);
    }
    for text in ["null", "{}", "[]"] {
        std::fs::write(&path, text).unwrap();
        assert!(Watchlist::open(Some(&path)).unwrap().get().is_empty(), "{text}");
    }
}

#[test]
fn failed_write_changes_nothing() {
    let bench = Bench::new("watch-failed");
    let path = bench.dir.0.join("watchlist.json");
    let watch = Watchlist::open(Some(&path)).unwrap();
    watch.replace(&json!([{"address": ME}])).unwrap();
    // 用 watch.rs 里只在测试时有的开关, 让写盘的最后一步(改名)失败, 就像磁盘满了
    FAIL_NEXT_RENAME.set(true);
    let failed = watch.replace(&json!([{"address": ME2}]));
    assert!(matches!(&failed, Err(Fail::Internal(message)) if message.contains("磁盘满了")), "{failed:?}");
    assert_eq!(watch.addresses(), [ME]); // 内存里的没变
    assert_eq!(Watchlist::open(Some(&path)).unwrap().addresses(), [ME]); // 文件也没变
    assert_eq!(listing(&bench.dir.0).iter().filter(|name| *name == "watchlist.json").count(), 1);
    assert!(!listing(&bench.dir.0).iter().any(|name| name.ends_with(".tmp"))); // 临时文件清掉了
}

#[test]
fn a_page_working_on_an_old_version_is_given_the_current_list_instead_of_overwriting_it() {
    let bench = Bench::new("watch-revision");
    let path = bench.dir.0.join("watchlist.json");
    let watch = Watchlist::open(Some(&path)).unwrap();
    let (empty, first) = watch.current();
    assert!(empty.is_empty());
    assert_eq!(first, revision(&[]));
    assert_eq!(first.len(), 16);
    // 两个页面都是在空列表上打开的: 先存的存上了
    let Saved::Done(items, second) = watch.save(&json!([{"address": ME}]), Some(&first)).unwrap() else { panic!("应当存上") };
    assert_eq!(items, [json!({"address": ME, "label": "", "note": "", "addedAt": 0})]);
    assert_ne!(second, first);
    assert_eq!(watch.current(), (items.clone(), second.clone()));
    // 后存的还拿着旧版本: 不存, 交回现在的那份
    let stale = watch.save(&json!([{"address": ME2}]), Some(&first)).unwrap();
    assert_eq!(stale, Saved::Stale(items.clone(), second.clone()));
    assert_eq!(watch.addresses(), [ME]);
    assert_eq!(Watchlist::open(Some(&path)).unwrap().addresses(), [ME]); // 文件也没被盖掉
    // 在现在的这份上重新改了再存: 两边的改动都在
    let Saved::Done(both, third) = watch.save(&json!([{"address": ME}, {"address": ME2}]), Some(&second)).unwrap() else {
        panic!("应当存上")
    };
    assert_eq!(both.len(), 2);
    // 版本号只看内容: 重启以后一样; 改回原来的样子, 版本号也回到原来的
    assert_eq!(Watchlist::open(Some(&path)).unwrap().current().1, third);
    let Saved::Done(_, back) = watch.save(&json!([{"address": ME}]), Some(&third)).unwrap() else { panic!("应当存上") };
    assert_eq!(back, second);
    // 个数没变、只改了标签, 也是新的版本: 拿着改之前的版本来改备注的页面, 一样不让它盖掉
    let Saved::Done(_, labelled) = watch.save(&json!([{"address": ME, "label": "甲"}]), Some(&second)).unwrap() else { panic!("应当存上") };
    assert_ne!(labelled, second);
    assert!(matches!(watch.save(&json!([{"address": ME, "note": "乙"}]), Some(&second)).unwrap(), Saved::Stale(..)));
    assert_eq!((watch.current().0[0]["label"].as_str(), watch.current().0[0]["note"].as_str()), (Some("甲"), Some("")));
    // 不给版本(旧页面、脚本): 只许加、改, 不许把已有的冲掉 —— 没读出列表的页面拿着一份空列表来存, 就是这样
    let now = watch.current();
    assert_eq!(watch.save(&json!([]), None).unwrap(), Saved::Stale(now.0.clone(), now.1.clone()), "空列表冲不掉已有的");
    assert!(matches!(watch.save(&json!([{"address": ME2}]), None).unwrap(), Saved::Stale(..)), "少了 ME 也不行");
    let Saved::Done(kept, _) = watch.save(&json!([{"address": ME.to_uppercase().replacen("0X", "0x", 1), "label": "丙"}, {"address": ME2}]), None).unwrap() else {
        panic!("只加不减的应当存上")
    };
    assert_eq!((kept.len(), kept[0]["label"].as_str()), (2, Some("丙")));
    let Saved::Done(_, plain) = watch.save(&json!([]), Some(&watch.current().1)).unwrap() else { panic!("带着版本清空, 应当存上") };
    assert_eq!(plain, first);
    // 列表本身不对的, 不管版本对不对都是 400
    assert!(matches!(watch.save(&json!([{"address": "0x12"}]), Some(&first)), Err(Fail::Bad(_))));
    assert!(matches!(watch.save(&json!([{"address": "0x12"}]), Some("旧的")), Err(Fail::Bad(_))));
}

#[test]
fn a_failed_save_keeps_the_version() {
    let bench = Bench::new("watch-revision-failed");
    let watch = Watchlist::open(Some(&bench.dir.0.join("watchlist.json"))).unwrap();
    let (_, before) = watch.current();
    FAIL_NEXT_RENAME.set(true);
    assert!(matches!(watch.save(&json!([{"address": ME}]), Some(&before)), Err(Fail::Internal(_))));
    assert_eq!(watch.current(), (Vec::new(), before));
}

#[test]
fn memory_only_list() {
    let watch = Watchlist::open(None).unwrap();
    watch.replace(&json!([{"address": ME}])).unwrap();
    assert_eq!(watch.addresses(), [ME]);
}
