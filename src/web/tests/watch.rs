//! 观察列表。

use std::path::Path;

use serde_json::{json, Value};

use super::support::*;
use crate::py::{dumps, head, Json};
use crate::web::watch::{Watchlist, FAIL_NEXT_RENAME};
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
fn memory_only_list() {
    let watch = Watchlist::open(None).unwrap();
    watch.replace(&json!([{"address": ME}])).unwrap();
    assert_eq!(watch.addresses(), [ME]);
}
