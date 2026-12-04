//! 备注名: 单独存在一个文件里, 每次只改几个地址; 头一回用时把观察列表里旧的标签抄过来。

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use super::support::*;
use crate::py::head;
use crate::web::remarks::{Names, Remarks, NAME_LIMIT};
use crate::web::watch::FAIL_NEXT_RENAME;
use crate::web::{Fail, MAX_REMARKS};

fn names(pairs: &[(&str, &str)]) -> Names {
    pairs.iter().map(|(address, name)| (address.to_lowercase(), name.to_string())).collect()
}

fn stored(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// 文件夹里都有哪些文件(按名字排)。
fn listing(folder: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    found.sort();
    found
}

#[test]
fn names_are_tidied_saved_and_removed() {
    let bench = Bench::new("remarks-saved");
    let path = bench.dir.0.join("sub").join("remarks.json");
    let remarks = Remarks::open(Some(&path)).unwrap();
    assert!(remarks.get().is_empty());
    assert!(!path.exists()); // 不改就不写文件
    // 删掉本来就没有的名字: 什么都没变, 也不写文件
    assert!(remarks.change(&json!({ME: "", ME2: null})).unwrap().is_empty());
    assert!(!path.exists());
    let long = "名".repeat(NAME_LIMIT + 5);
    let saved = remarks
        .change(&json!({
            ME: "  做市   商 A \n",
            recased(ME2): long,
            OTHER: "",          // 本来就没有: 不用删
            format!(" {OTHER2} "): "两头带空格的地址",
        }))
        .unwrap();
    let expected = names(&[(ME, "做市 商 A"), (ME2, &"名".repeat(NAME_LIMIT)), (OTHER2, "两头带空格的地址")]);
    assert_eq!(saved, expected);
    assert_eq!(remarks.get(), expected);
    // 文件里是 {"names": {小写地址: 名字}}, 按地址排好; 重启以后还在; 没有留下临时文件
    let keys: Vec<String> = stored(&path)["names"].as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, [ME, ME2, OTHER2]);
    assert_eq!(stored(&path), json!({"names": expected}));
    assert_eq!(Remarks::open(Some(&path)).unwrap().get(), expected);
    assert_eq!(listing(path.parent().unwrap()), ["remarks.json"]);

    // 空的名字、只有空白、null: 不要了; 没提到的地址不动; 改名换成新的
    let saved = remarks.change(&json!({ME: " \t ", recased(OTHER2): null, ME2: "乙"})).unwrap();
    assert_eq!(saved, names(&[(ME2, "乙")]));
    assert_eq!(Remarks::open(Some(&path)).unwrap().get(), saved);
    // 全删光了: 文件还在, 里面是空的(下次启动不会再去抄观察列表的旧标签)
    assert!(remarks.change(&json!({ME2: ""})).unwrap().is_empty());
    assert_eq!(stored(&path), json!({"names": {}}));
    // 什么都没改的请求: 照样交回整份
    assert!(remarks.change(&json!({})).unwrap().is_empty());
}

#[test]
fn bad_changes_are_rejected_and_nothing_changes() {
    let bench = Bench::new("remarks-bad");
    let path = bench.dir.0.join("remarks.json");
    let remarks = Remarks::open(Some(&path)).unwrap();
    remarks.change(&json!({ME: "甲"})).unwrap();
    for bad in [
        Value::Null,
        json!("x"),
        json!([ME, "甲"]),
        json!({"0x123": "短了"}),
        json!({format!("{ME}00"): "长了"}),
        json!({ME.replace("0x", "0X"): "前缀写成了大写"}),
        json!({ME.replace('a', "g"): "不是十六进制"}),
        json!({ME2: 1}),
        json!({ME2: ["乙"]}),
        json!({ME2: {"name": "乙"}}),
        json!({ME2: "乙", OTHER: true}), // 一个不对, 整个请求都不算
    ] {
        assert!(matches!(remarks.change(&bad), Err(Fail::Bad(_))), "{}", head(&bad.to_string(), 80));
    }
    assert_eq!(remarks.get(), names(&[(ME, "甲")]));
    assert_eq!(stored(&path), json!({"names": {ME: "甲"}}));
}

/// 名字满了只是不收新的: 改名、删掉照样可以, 删掉一个就又能起一个。
#[test]
fn the_cap_only_stops_new_names() {
    let remarks = Remarks::open(None).unwrap();
    let crowd: BTreeMap<String, Value> = (0..MAX_REMARKS).map(|index| (format!("0x{index:040x}"), json!(format!("第 {index} 个")))).collect();
    assert_eq!(remarks.change(&json!(crowd)).unwrap().len(), MAX_REMARKS);
    let full = remarks.get();
    let refused = remarks.change(&json!({ME: "再来一个"}));
    assert!(matches!(&refused, Err(Fail::Bad(message)) if message.contains(&MAX_REMARKS.to_string())), "{refused:?}");
    assert_eq!(remarks.get(), full);
    let first = format!("0x{:040x}", 0);
    assert_eq!(remarks.change(&json!({first.clone(): "改个名"})).unwrap()[&first], "改个名");
    // 一个请求里删一个、加一个: 个数没变, 收
    let swapped = remarks.change(&json!({first.clone(): "", ME: "新来的"})).unwrap();
    assert_eq!((swapped.len(), swapped.contains_key(&first), swapped[ME].as_str()), (MAX_REMARKS, false, "新来的"));
    // 一次超出好几个的, 一个都不收
    let mut more = BTreeMap::new();
    more.insert(ME2.to_string(), json!("乙"));
    more.insert(OTHER.to_string(), json!("丙"));
    assert!(matches!(remarks.change(&json!(more)), Err(Fail::Bad(_))));
    assert_eq!(remarks.get().len(), MAX_REMARKS);
    assert!(!remarks.get().contains_key(ME2));

    // 文件里本来就比上限多(手写的): 照样读得出来, 改名、删掉照样可以(删了一个还是比上限多), 只是不收新的
    let bench = Bench::new("remarks-over");
    let path = bench.dir.0.join("remarks.json");
    let crowd: BTreeMap<String, String> = (0..MAX_REMARKS + 2).map(|index| (format!("0x{index:040x}"), format!("第 {index} 个"))).collect();
    std::fs::write(&path, json!({ "names": crowd }).to_string()).unwrap();
    let over = Remarks::open(Some(&path)).unwrap();
    assert_eq!(over.get().len(), MAX_REMARKS + 2);
    assert_eq!(over.change(&json!({first.clone(): "改个名"})).unwrap()[&first], "改个名");
    assert_eq!(over.change(&json!({first.clone(): ""})).unwrap().len(), MAX_REMARKS + 1);
    assert!(matches!(over.change(&json!({ME: "再来一个"})), Err(Fail::Bad(_))));
    assert_eq!(Remarks::open(Some(&path)).unwrap().get().len(), MAX_REMARKS + 1);
}

#[test]
fn unreadable_file_is_reported() {
    let bench = Bench::new("remarks-unreadable");
    let path = bench.dir.0.join("remarks.json");
    for text in [
        "{不是 JSON",
        r#"["0xa1"]"#,
        r#""just a string""#,
        r#"{"names": ["甲"]}"#,
        r#"{"names": {"0x12": "甲"}}"#,
        r#"{"names": {"0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1": 5}}"#,
    ] {
        std::fs::write(&path, text).unwrap();
        let message = Remarks::open(Some(&path)).err().unwrap_or_else(|| panic!("这样的文件不该读得出来: {text}"));
        assert!(message.contains(path.to_str().unwrap()) && message.contains("备注名"), "{message}");
    }
    // 手写的: 地址大小写不论、名字照样整理; 空的名字当作没有; 没有 names 当作空的
    std::fs::write(&path, format!(r#"{{"names": {{"{}": "  手写的 ", "{ME2}": "", "{OTHER}": null}}}}"#, recased(ME))).unwrap();
    assert_eq!(Remarks::open(Some(&path)).unwrap().get(), names(&[(ME, "手写的")]));
    std::fs::write(&path, "{}").unwrap();
    assert!(Remarks::open(Some(&path)).unwrap().get().is_empty());
}

#[test]
fn failed_write_changes_nothing() {
    let bench = Bench::new("remarks-failed");
    let path = bench.dir.0.join("remarks.json");
    let remarks = Remarks::open(Some(&path)).unwrap();
    remarks.change(&json!({ME: "甲"})).unwrap();
    // 用 watch.rs 里只在测试时有的开关, 让写盘的最后一步(改名)失败, 就像磁盘满了
    FAIL_NEXT_RENAME.set(true);
    let failed = remarks.change(&json!({ME: "", ME2: "乙"}));
    assert!(matches!(&failed, Err(Fail::Internal(message)) if message.contains("磁盘满了") && message.contains("备注名")), "{failed:?}");
    assert_eq!(remarks.get(), names(&[(ME, "甲")])); // 内存里的没变
    assert_eq!(Remarks::open(Some(&path)).unwrap().get(), names(&[(ME, "甲")])); // 文件也没变
    let files = listing(&bench.dir.0);
    assert!(files.iter().any(|name| name == "remarks.json") && !files.iter().any(|name| name.ends_with(".tmp")), "{files:?}"); // 临时文件清掉了
}

/// 头一回用有备注名的版本: 观察列表里旧的标签抄成备注名, 只抄这一回; 已经有备注名的不盖掉。
#[test]
fn old_watchlist_labels_are_adopted_once() {
    let bench = Bench::new("remarks-adopt");
    let path = bench.dir.0.join("remarks.json");
    let items = [
        json!({"address": recased(ME), "label": "  旧  标签 ", "note": "", "addedAt": 1}),
        json!({"address": ME2, "label": "", "note": "只有备注", "addedAt": 1}),
        json!({"address": OTHER, "label": "丙", "note": "", "addedAt": 1}),
        json!({"address": OTHER2, "note": "旧文件里没有 label", "addedAt": 1}),
    ];
    let remarks = Remarks::open(Some(&path)).unwrap();
    assert_eq!(remarks.adopt(&items).unwrap(), 2);
    let adopted = names(&[(ME, "旧 标签"), (OTHER, "丙")]);
    assert_eq!(remarks.get(), adopted);
    assert_eq!(Remarks::open(Some(&path)).unwrap().get(), adopted); // 写进文件了

    // 已经有备注名的不盖掉
    let remarks = Remarks::open(Some(&path.with_file_name("again.json"))).unwrap();
    remarks.change(&json!({OTHER: "自己起的"})).unwrap();
    assert_eq!(remarks.adopt(&items).unwrap(), 1);
    assert_eq!(remarks.get(), names(&[(ME, "旧 标签"), (OTHER, "自己起的")]));

    // 文件已经有了(哪怕是空的): 不再抄 —— 删掉的名字不会因为观察列表里还留着旧标签又冒出来
    std::fs::write(&path, r#"{"names": {}}"#).unwrap();
    let remarks = Remarks::open(Some(&path)).unwrap();
    assert_eq!(remarks.adopt(&items).unwrap(), 0);
    assert!(remarks.get().is_empty());

    // 没有可抄的: 不写文件
    let empty = bench.dir.0.join("empty.json");
    assert_eq!(Remarks::open(Some(&empty)).unwrap().adopt(&items[1..2]).unwrap(), 0);
    assert!(!empty.exists());

    // 写不进去: 报错, 但这次照样显示; 文件还是没有, 下次启动再抄
    let blocked = bench.dir.0.join("blocked.json");
    let remarks = Remarks::open(Some(&blocked)).unwrap();
    FAIL_NEXT_RENAME.set(true);
    assert!(matches!(remarks.adopt(&items), Err(Fail::Internal(_))));
    assert_eq!(remarks.get(), adopted);
    assert!(!blocked.exists());
    assert_eq!(Remarks::open(Some(&blocked)).unwrap().adopt(&items).unwrap(), 2);
    assert_eq!(stored(&blocked), json!({"names": adopted}));
}
