//! 编译时记下这一版的来历: 提交号和构建时间(网页上、`predict -V` 和启动日志里显示, 见 src/version.rs)。
//!
//! 提交号先看环境变量(自己指定的 PREDICT_COMMIT, 或者部署平台给的: Railway 的 RAILWAY_GIT_COMMIT_SHA 等),
//! 再问 git(本机开发时); 都拿不到就空着, 看板运行时再看一眼环境变量。只认 7 ~ 40 位十六进制, 别的一概不要。
//! 只用标准库, 不加依赖。

use std::env;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// 编译时按顺序看这几个环境变量
const COMMIT_VARS: [&str; 4] = ["PREDICT_COMMIT", "RAILWAY_GIT_COMMIT_SHA", "SOURCE_COMMIT", "GITHUB_SHA"];

fn main() {
    for name in COMMIT_VARS {
        println!("cargo:rerun-if-env-changed={name}");
    }
    // 本机开发时换了提交就重新记一次。只盯着确实存在的路径: 不存在的路径会让 cargo 每次都重跑、整个程序每次都重编
    for path in [".git/HEAD", ".git/refs/heads", ".git/packed-refs"] {
        if Path::new(path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = COMMIT_VARS.iter().find_map(|name| env::var(name).ok().and_then(|value| clean(&value))).or_else(git_head).unwrap_or_default();
    let built = SystemTime::now().duration_since(UNIX_EPOCH).map(|span| span.as_secs()).unwrap_or(0);
    println!("cargo:rustc-env=PREDICT_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=PREDICT_BUILD_TIME={built}");
}

/// 这个目录是 git 仓库时, 现在的提交号
fn git_head() -> Option<String> {
    if !Path::new(".git").exists() {
        return None;
    }
    let output = Command::new("git").args(["rev-parse", "HEAD"]).output().ok()?;
    output.status.success().then(|| clean(&String::from_utf8_lossy(&output.stdout))).flatten()
}

/// 7 ~ 40 位十六进制才算提交号(统一成小写); 别的(空的、带别的字符的)不要
fn clean(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    ((7..=40).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(text)
}
