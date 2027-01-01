//! 把真的程序跑起来, 看 `predict book` 几个只读命令打印出来的文字。
//!
//! 读的是仓库里存着的一小份样本数据(`tests/data/predict_book.sqlite3`, 由 `src/bookcli_tests.rs` 里的 `write_sample`
//! 写出来, 那边说明了里面有什么): 三轮, 第一轮有 80 帧的来源时间是旧的, 第二轮的买盘很薄。
//! 每个测试先把它抄到自己的目录里再用, 仓库里的那一份不会被动到。这些命令都不联网。

mod common;

use common::{predict, Folder, Ran};

const SAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/predict_book.sqlite3");
const STALE: &str = "帧订单簿在交易所那边的更新时间比录到它的时间早了很多";

/// 一个放着样本数据的目录; 返回的函数在里面运行 `predict book <args> --tz UTC+8`。
fn desk(name: &str) -> (Folder, impl Fn(&[&str]) -> Ran) {
    let folder = Folder::new(name);
    std::fs::create_dir_all(folder.0.join("cache")).unwrap();
    std::fs::copy(SAMPLE, folder.0.join("cache").join("predict_book.sqlite3")).expect("样本数据不见了");
    let dir = folder.0.clone();
    let book = move |args: &[&str]| {
        let all: Vec<&str> = ["book"].into_iter().chain(args.iter().copied()).chain(["--tz", "UTC+8"]).collect();
        predict(&dir, &[], &all)
    };
    (folder, book)
}

/// 命令成功了, 给出它打印的文字。
fn printed(ran: Ran) -> String {
    assert!(ran.code == Some(0) && ran.err.is_empty(), "{ran:?}");
    ran.out
}

#[test]
fn what_was_recorded_is_listed() {
    let (_folder, book) = desk("book-cli-list");
    let status = printed(book(&["status"]));
    assert!(status.contains("轮次: 3 轮(已结算 2), 2026-12-03 11:30 ~ 2026-12-03 11:40"), "{status}");
    assert!(status.contains("订单簿: 910 帧") && status.contains("录制器: 没在跑(最新一帧是 2026-12-03 11:45:00)"), "{status}");
    assert!(status.contains("结算结果: 有 1 轮收盘很久了还没拿到(最早的是 2026-12-03 11:40 那一轮)"), "{status}");
    assert!(status.lines().any(|line| line.starts_with("磁盘: 一共 ")), "{status}");
    let rounds = printed(book(&["rounds", "--date", "2026-12-03"]));
    let lines: Vec<&str> = rounds.lines().collect();
    assert_eq!(lines[2].split_whitespace().collect::<Vec<_>>(), ["12-03", "11:30", "308", "6.0", "Up", "56000.00", "56010.00"], "{rounds}");
    assert_eq!(lines[3].split_whitespace().collect::<Vec<_>>(), ["12-03", "11:35", "301", "1.0", "Down", "56000.00", "56010.00"], "{rounds}");
    assert_eq!(lines[4].split_whitespace().collect::<Vec<_>>(), ["12-03", "11:40", "301", "1.0", "未结算", "56000.00"], "{rounds}");
    assert!(rounds.contains("共 3 轮, 其中 2 轮从头到尾都录到了"), "{rounds}");
    assert!(printed(book(&["rounds", "--date", "2026-12-02"])).contains("这段时间没有录到轮次"));
}

/// 直接给起止时间(Unix 秒, 含头不含尾): 不看 --date; 两个要一起给, 止要比起晚。
#[test]
fn a_time_window_can_be_given_instead_of_days() {
    let (_folder, book) = desk("book-cli-between");
    let (first, second) = (1796268600, 1796268900); // 12 月 3 日 11:30、11:35
    let listed = |since: i64, until: i64| printed(book(&["rounds", "--date", "2026-12-01", "--since", &since.to_string(), "--until", &until.to_string()]));
    let all = listed(first, second + 600);
    assert!(all.contains("共 3 轮, 其中 2 轮从头到尾都录到了"), "{all}");
    let one = listed(first + 1, second + 1);
    let rows: Vec<&str> = one.lines().filter(|line| line.starts_with("12-03")).collect();
    assert!(rows.len() == 1 && rows[0].contains("11:35"), "{one}");
    assert!(listed(second + 600, second + 900).contains("这段时间没有录到轮次"));
    let wrong = book(&["rounds", "--since", "1796268900", "--until", "1796268900"]);
    assert!(wrong.code == Some(1) && wrong.err.contains("--until 要比 --since 晚"), "{wrong:?}");
    let half = book(&["backtest", "--since", "1796268900"]);
    assert!(half.code == Some(2) && half.err.contains("--until"), "{half:?}");
}

#[test]
fn frames_with_an_old_source_time_are_mentioned() {
    let (_folder, book) = desk("book-cli-stale");
    let round = ["show", "--round", "2026-12-03 11:30", "--step", "60"];
    // 回放: 说明有多少帧没用; 那一段显示成没录到
    let shown = printed(book(&round));
    assert!(shown.contains(&format!("注意: 有 80 {STALE}")) && shown.contains("--max-lag"), "{shown}");
    // 表格里分隔线下面的每一行: 第几秒、Up 的买一
    let rows: Vec<String> = shown
        .lines()
        .skip_while(|line| !line.starts_with("---"))
        .skip(1)
        .map(|row| row.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(rows, ["0 0.70", "60 0.70", "120 没录到", "180 没录到", "240 0.70", "300 0.70"], "{shown}");
    // 界限可以改; 写 0 是不检查, 也就不提了
    let wider = printed(book(&[&round[..], &["--max-lag", "30"]].concat()));
    assert!(wider.contains(&format!("注意: 有 60 {STALE}")), "{wider}");
    let unchecked = printed(book(&[&round[..], &["--max-lag", "0"]].concat()));
    assert!(!unchecked.contains(STALE) && !unchecked.contains("没录到"), "{unchecked}");
    // 没有这种帧的轮次不提
    assert!(!printed(book(&["show", "--round", "2026-12-03 11:35"])).contains(STALE));

    // 定价统计、单个回测、批量回测: 都在最后说一句
    let day = ["--date", "2026-12-03"];
    for command in [&["analyze"][..], &["backtest", "--side", "up"], &["backtest", "--side", "up,down"]] {
        let text = printed(book(&[command, &day[..]].concat()));
        assert!(text.trim_end().lines().last().unwrap().starts_with(&format!("注意: 有 80 {STALE}")), "{command:?}: {text}");
        let unchecked = printed(book(&[command, &day[..], &["--max-lag", "0"]].concat()));
        assert!(!unchecked.contains(STALE), "{command:?}: {unchecked}");
        // 加 --json 时在结果里
        let json: serde_json::Value = serde_json::from_str(&printed(book(&[command, &day[..], &["--json"]].concat()))).unwrap();
        assert_eq!(json["staleFrames"], 80, "{command:?}");
    }
    let json: serde_json::Value = serde_json::from_str(&printed(book(&[&round[..], &["--json"]].concat()))).unwrap();
    assert_eq!(json["staleFrames"], 80);

    // 界限写得不对: 说清楚该怎么写
    for command in [&round[..], &["analyze", "--date", "2026-12-03"], &["backtest", "--date", "2026-12-03"]] {
        let ran = book(&[command, &["--max-lag", "0.2"]].concat());
        assert_eq!((ran.code, ran.out.as_str()), (Some(1), ""), "{ran:?}");
        assert_eq!(ran.err.trim_end(), "错误: --max-lag 要在 0.5 到 3600 秒之间(或者写 0, 表示不检查)");
    }
    let ran = book(&[&round[..], &["--max-lag", "abc"]].concat());
    assert_eq!(ran.code, Some(2), "{ran:?}");
}

#[test]
fn a_sell_that_was_only_partly_filled_is_marked() {
    let (folder, book) = desk("book-cli-sold");
    // 收盘前 60 ~ 30 秒买 Up, 收盘前 20 秒卖掉: 第二轮的买盘只有 50 份
    let rule = ["backtest", "--date", "2026-12-03", "--side", "up", "--from", "60", "--to", "30", "--exit-at", "20"];
    let text = printed(book(&[&rule[..], &["--trades"]].concat()));
    assert!(text.contains("进场 3 次, 赚钱 0 次"), "{text}");
    let trades: Vec<&str> = text.lines().filter(|line| line.starts_with("12-03 ")).collect();
    assert_eq!(trades.len(), 3, "{text}");
    assert!(trades[0].contains("到点平仓 0.700 ") && !trades[0].contains("只卖出"), "{text}");
    assert!(trades[1].contains("到点平仓 0.696(只卖出 50.00 份)"), "{text}");
    assert!(trades[2].contains("到点平仓 0.700 ") && !trades[2].contains("只卖出"), "{text}");
    // 每笔交易的 CSV: 最后一列是实际卖掉的份数
    let ran = printed(book(&[&rule[..], &["--csv", "trades.csv"]].concat()));
    assert!(ran.contains("每笔交易已写入 trades.csv"), "{ran}");
    let csv = std::fs::read_to_string(folder.0.join("trades.csv")).unwrap();
    let rows: Vec<Vec<&str>> = csv.lines().map(|line| line.split(',').collect()).collect();
    assert_eq!(rows.iter().map(|row| row[15]).collect::<Vec<_>>(), ["sold_shares", "137.808642", "50.000000", "137.808642"], "{csv}");
    assert_eq!(rows.iter().map(|row| row[7]).collect::<Vec<_>>(), ["shares", "137.808642", "137.808642", "137.808642"], "{csv}");
    // 拿到结算的规则: 没有结果的那一轮算不了, 也没有卖出
    let held = printed(book(&["backtest", "--date", "2026-12-03", "--side", "up", "--from", "60", "--to", "30", "--trades"]));
    assert!(held.contains("1 轮还没结算算不了") && held.contains("进场 2 次, 赚钱 1 次") && !held.contains("只卖出"), "{held}");
}
