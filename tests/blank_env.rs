//! 把真的程序跑起来, 看留空的环境变量是不是当作没设。
//!
//! 照着 .env.example 抄一份没改、或者在部署平台上建了变量却没填值, 都会得到 `PREDICT_TZ=`、
//! `PREDICT_BOOK_KEEP_DAYS=` 这样的空变量。命令行解析是直接读进程的环境变量的, 所以只能用真的进程来试;
//! 每个进程的环境都是测试自己给的(别的一概不带), 工作目录是测试自己的空目录, 互不影响。
//!
//! 这里用到的命令都不联网: 要么只看本地的数据目录, 要么在连接之前就该结束了。

mod common;

use common::{predict, Folder};

const NO_DATA: &str = "还没有录制数据";
const NO_KEY: &str = "没有 API Key";

#[test]
fn blank_settings_count_as_unset() {
    let folder = Folder::new("blank-env-blank");
    let dir = folder.0.as_path();
    // 什么变量都没有: 这条命令只看本地的数据目录
    let plain = predict(dir, &[], &["book", "status"]);
    assert!(plain.code == Some(0) && plain.out.contains(NO_DATA), "{plain:?}");
    // 每一项设置留空(或者只有空白), 都和没设一样
    let names = [
        "PREDICT_TZ",
        "PREDICT_BOOK_KEEP_DAYS",
        "PREDICT_CACHE_DIR",
        "PREDICT_API_KEY",
        "PREDICT_ADDRESS",
        "PREDICT_RECORD",
        "PREDICT_PUBLIC_URL",
        "PREDICT_WEB_PASSWORD",
        "PREDICT_WEB_NO_PASSWORD",
        "PREDICT_TG_BOT_TOKEN",
        "PREDICT_TG_CHAT_ID",
        "PREDICT_TG_TIE_SCOPE",
        "PREDICT_TG_API_BASE",
    ];
    for name in names {
        for blank in ["", " ", "\t "] {
            let ran = predict(dir, &[(name, blank)], &["book", "status"]);
            assert!(ran.code == Some(0) && ran.out == plain.out && ran.err.is_empty(), "{name}={blank:?}: {ran:?}");
        }
    }
    let all: Vec<(&str, &str)> = names.iter().map(|name| (*name, "")).collect();
    let ran = predict(dir, &all, &["book", "status"]);
    assert!(ran.code == Some(0) && ran.out == plain.out, "{ran:?}");
    // 有值的照常生效: 写错了的时区照样报错
    let wrong = predict(dir, &[("PREDICT_TZ", "Mars/Olympus")], &["book", "status"]);
    assert!(wrong.code != Some(0) && wrong.err.contains("Mars/Olympus"), "{wrong:?}");
    // 数据目录确实没有被建出来、也没有往别处写东西
    assert!(std::fs::read_dir(dir).unwrap().next().is_none(), "只读的命令不应当留下文件");
}

#[test]
fn the_recorder_starts_with_a_blank_keep_days() {
    let folder = Folder::new("blank-env-record");
    let dir = folder.0.as_path();
    // 没有 API Key, 录制在连接之前就会停下并说明 —— 能走到这一步, 说明参数都解析过去了
    let record = ["book", "record", "--stop-with-stdin"];
    let plain = predict(dir, &[], &record);
    assert!(plain.code == Some(1) && plain.err.contains(NO_KEY), "{plain:?}");
    for value in ["", "  ", "30", " 30 ", "0"] {
        let ran = predict(dir, &[("PREDICT_BOOK_KEEP_DAYS", value)], &record);
        assert!(ran.code == Some(1) && ran.err.contains(NO_KEY), "PREDICT_BOOK_KEEP_DAYS={value:?}: {ran:?}");
    }
    // 写了但不是天数: 说清楚是哪一项、该怎么写
    for value in ["abc", "-1", "1.5", "30天"] {
        let ran = predict(dir, &[("PREDICT_BOOK_KEEP_DAYS", value)], &record);
        assert_eq!(ran.code, Some(2), "PREDICT_BOOK_KEEP_DAYS={value:?}: {ran:?}");
        assert!(ran.err.contains("保留天数") && ran.err.contains("PREDICT_BOOK_KEEP_DAYS") && !ran.err.contains(NO_KEY), "{ran:?}");
    }
    let flag = predict(dir, &[], &["book", "record", "--stop-with-stdin", "--keep-days", "x"]);
    assert!(flag.code == Some(2) && flag.err.contains("保留天数"), "{flag:?}");
}

#[test]
fn the_board_refuses_to_start_when_the_recorder_settings_are_wrong() {
    let folder = Folder::new("blank-env-board");
    let dir = folder.0.as_path();
    // 接口地址指向本机一个没人监听的端口: 就算检查漏了, 也不会连到外面去
    let board = ["web", "--port", "0", "--no-api-check", "--base-url", "http://127.0.0.1:9"];
    let ran = predict(dir, &[("PREDICT_RECORD", "1"), ("PREDICT_BOOK_KEEP_DAYS", "abc")], &board);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(ran.err.contains("后台录订单簿的设置不对") && ran.err.contains("PREDICT_BOOK_KEEP_DAYS") && ran.err.contains("保留天数"), "{ran:?}");
    assert!(!ran.err.contains("看板已启动"), "{ran:?}");
    // 没要求录的时候, 这一项写错了不碍事(它只是录制的设置): 这里用离线模式, 缓存是空的, 看板会说没有数据可看
    let idle = predict(dir, &[("PREDICT_BOOK_KEEP_DAYS", "abc")], &["web", "--port", "0", "--offline"]);
    assert!(!idle.err.contains("保留天数") && !idle.err.contains("看板已启动"), "{idle:?}");
}

#[test]
fn a_dotenv_file_fills_in_what_the_environment_left_blank() {
    let folder = Folder::new("blank-env-dotenv");
    let dir = folder.0.as_path();
    // 照着 .env.example 抄一份没改: 几项都留空
    std::fs::write(dir.join(".env"), "PREDICT_API_KEY=\nPREDICT_ADDRESS=\nPREDICT_TZ=\nPREDICT_BOOK_KEEP_DAYS=\n").unwrap();
    let ran = predict(dir, &[], &["book", "status"]);
    assert!(ran.code == Some(0) && ran.out.contains(NO_DATA), "{ran:?}");
    let ran = predict(dir, &[], &["book", "record", "--stop-with-stdin"]);
    assert!(ran.code == Some(1) && ran.err.contains(NO_KEY), "{ran:?}");

    // .env 里写了值: 环境里没有、或者留空的时候用它; 环境里有值的时候听环境的
    std::fs::write(dir.join(".env"), "PREDICT_TZ=Mars/Olympus\n").unwrap();
    for env in [&[][..], &[("PREDICT_TZ", "")], &[("PREDICT_TZ", " ")]] {
        let ran = predict(dir, env, &["book", "status"]);
        assert!(ran.code != Some(0) && ran.err.contains("Mars/Olympus"), "{env:?}: {ran:?}");
    }
    let ran = predict(dir, &[("PREDICT_TZ", "UTC")], &["book", "status"]);
    assert!(ran.code == Some(0) && ran.out.contains(NO_DATA), "{ran:?}");
}
