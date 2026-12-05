//! 这一版的来历: 版本号(Cargo.toml 里的 version)、提交号、构建时间。
//!
//! 网页的顶栏和页脚、"设置"里、`predict -V` 和看板启动时的日志都写着; 页面也拿它判断看板是不是已经换了新版本
//! (开着的页面发现换了, 就提示刷新)。提交号和构建时间是编译时记下的(见 build.rs); 编译时没拿到提交号的
//! (比如 Docker 里构建, 没有 .git, 平台也没把提交号传进来), 运行时再看一眼环境变量。

use crate::clock::Zone;
use serde_json::{json, Value};
use std::sync::OnceLock;

/// 版本号: 发布新功能时改 Cargo.toml 里的 version(Cargo.lock 跟着改)
pub const NUMBER: &str = env!("CARGO_PKG_VERSION");
/// 编译时记下的提交号和构建时间(Unix 秒); 没有 build.rs 的时候是空的
const COMPILED_COMMIT: Option<&str> = option_env!("PREDICT_BUILD_COMMIT");
const COMPILED_TIME: Option<&str> = option_env!("PREDICT_BUILD_TIME");
/// 运行时再看的环境变量(编译时没拿到提交号才看): 自己指定的, 和 Railway 给的
const RUNTIME_VARS: [&str; 2] = ["PREDICT_COMMIT", "RAILWAY_GIT_COMMIT_SHA"];

#[derive(Debug, Clone, PartialEq)]
pub struct Build {
    /// 完整的提交号(小写十六进制); 不知道就是空的
    pub commit: String,
    /// 构建时间(Unix 秒); 不知道是 0
    pub time: i64,
}

/// 这个程序的来历(第一次用到时定下来, 之后不变)
pub fn build() -> &'static Build {
    static BUILD: OnceLock<Build> = OnceLock::new();
    BUILD.get_or_init(|| Build::new(COMPILED_COMMIT.unwrap_or(""), COMPILED_TIME.unwrap_or(""), |name| std::env::var(name).ok()))
}

impl Build {
    /// 编译时的提交号能用就用它, 不能用再按顺序看运行时的环境变量
    pub fn new(compiled: &str, time: &str, env: impl Fn(&str) -> Option<String>) -> Build {
        let commit = clean(compiled).or_else(|| RUNTIME_VARS.iter().find_map(|name| env(name).and_then(|value| clean(&value)))).unwrap_or_default();
        Build { commit, time: time.trim().parse().ok().filter(|time| *time > 0).unwrap_or(0) }
    }

    /// 提交号的前 7 位(不知道就是空的)
    pub fn short(&self) -> &str {
        &self.commit[..self.commit.len().min(7)]
    }

    /// 页面拿它比较"还是不是同一版": 有提交号就是提交号(同一个提交重新部署不算换版本), 没有就用构建时间
    pub fn id(&self) -> String {
        if self.commit.is_empty() {
            format!("t{}", self.time)
        } else {
            self.short().to_string()
        }
    }

    /// 给页面的: 版本号、提交号(前 7 位)、构建时间、比较用的 id
    pub fn json(&self) -> Value {
        json!({"version": NUMBER, "commit": self.short(), "time": self.time, "id": self.id()})
    }

    /// 给人看的一行: `1.2.0 (提交 71014ff, 构建于 2026-12-05 10:30 UTC)`
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if !self.commit.is_empty() {
            parts.push(format!("提交 {}", self.short()));
        }
        if self.time > 0 {
            parts.push(format!("构建于 {} UTC", Zone::utc().format(self.time * 1_000_000, "%Y-%m-%d %H:%M")));
        }
        if parts.is_empty() {
            NUMBER.to_string()
        } else {
            format!("{NUMBER} ({})", parts.join(", "))
        }
    }
}

/// 7 ~ 40 位十六进制才算提交号(统一成小写); 别的(空的、带别的字符的)不要
fn clean(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    ((7..=40).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "71014ff0a1b2c3d4e5f60718293a4b5c6d7e8f90";

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn compiled_commit_wins_and_is_cleaned_up() {
        let build = Build::new(&format!("  {}\n", FULL.to_uppercase()), "1764930600", |_| Some("abcdef0123".into()));
        assert_eq!(build.commit, FULL);
        assert_eq!((build.short(), build.id(), build.time), ("71014ff", "71014ff".to_string(), 1764930600));
        assert_eq!(build.line(), format!("{NUMBER} (提交 71014ff, 构建于 2025-12-05 10:30 UTC)"));
        assert_eq!(build.json(), json!({"version": NUMBER, "commit": "71014ff", "time": 1764930600, "id": "71014ff"}));
    }

    #[test]
    fn runtime_variables_fill_in_a_missing_commit_in_order() {
        let env = |name: &str| match name {
            "PREDICT_COMMIT" => Some("not-a-commit".into()),     // 不像提交号的不要, 接着看下一个
            "RAILWAY_GIT_COMMIT_SHA" => Some("ABCDEF0123456".into()),
            _ => None,
        };
        let build = Build::new("", "1764930600", env);
        assert_eq!((build.commit.as_str(), build.id()), ("abcdef0123456", "abcdef0".to_string()));
        // 编译时记下的不像提交号(太短、带别的字符)也算没有
        for compiled in ["abc12", "71014ffz", "0x71014ff"] {
            assert_eq!(Build::new(compiled, "1", env).commit, "abcdef0123456", "{compiled}");
        }
    }

    #[test]
    fn without_a_commit_the_build_time_tells_versions_apart() {
        let build = Build::new("", "1764930600", none);
        assert_eq!((build.commit.as_str(), build.short(), build.id()), ("", "", "t1764930600".to_string()));
        assert_eq!(build.line(), format!("{NUMBER} (构建于 2025-12-05 10:30 UTC)"));
        assert_eq!(build.json()["commit"], "");
        // 什么都不知道: 只有版本号
        let bare = Build::new("", "", none);
        assert_eq!((bare.time, bare.id(), bare.line()), (0, "t0".to_string(), NUMBER.to_string()));
        assert_eq!(Build::new("", "-5", none).time, 0);
        assert_eq!(Build::new("", "soon", none).time, 0);
    }

    #[test]
    fn the_image_build_records_the_version_too() {
        let docker = include_str!("../Dockerfile");
        let copy = docker.find("COPY Cargo.toml Cargo.lock build.rs ./").expect("Dockerfile 要把 build.rs 一起复制进去");
        let (railway, own) = (docker.find("ARG RAILWAY_GIT_COMMIT_SHA\n").unwrap(), docker.find("ARG PREDICT_COMMIT\n").unwrap());
        let build = docker.find("RUN cargo build --release --locked").unwrap();
        assert!(copy < build && railway < build && own < build, "复制 build.rs、接住提交号都要在编译之前");
        // 构建参数里只有提交号这种不要紧的东西; 密钥不经过构建参数(会留在镜像的构建记录里)
        assert_eq!(docker.matches("\nARG ").count(), 2);
        assert!(!docker.contains("VOLUME"));
        // build.rs 只认这几个变量, 只用标准库
        let script = include_str!("../build.rs");
        assert!(script.contains(r#"const COMMIT_VARS: [&str; 4] = ["PREDICT_COMMIT", "RAILWAY_GIT_COMMIT_SHA", "SOURCE_COMMIT", "GITHUB_SHA"];"#));
        assert!(script.lines().filter(|line| line.starts_with("use ")).all(|line| line.starts_with("use std::")));
        assert!(!include_str!("../.dockerignore").lines().any(|line| line.trim() == "build.rs"));
    }

    #[test]
    fn this_binary_knows_when_it_was_built() {
        // build.rs 每次编译都写着构建时间; 提交号在本机仓库里编译时有, 打包环境里可能没有
        let build = build();
        assert!(build.time > 1_700_000_000, "{}", build.time);
        assert!(build.commit.is_empty() || clean(&build.commit).as_deref() == Some(build.commit.as_str()));
        assert!(build.line().starts_with(NUMBER));
    }
}
