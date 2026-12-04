//! 页面文件(HTML / CSS / JS)。编译时打进了程序里, 所以只拷贝这一个可执行文件就能用;
//! 改页面的时候可以用 `--web-dir` 指向源码里的 web/ 目录, 不用每次重新编译。

use std::borrow::Cow;
use std::path::PathBuf;

use super::{Fail, Out};

/// 打进程序里的页面文件: (相对于 web/ 的路径, 内容)。
pub const EMBEDDED: &[(&str, &str)] = &[
    ("index.html", include_str!("../../web/index.html")),
    ("app.css", include_str!("../../web/app.css")),
    ("js/address.js", include_str!("../../web/js/address.js")),
    ("js/app.js", include_str!("../../web/js/app.js")),
    ("js/board.js", include_str!("../../web/js/board.js")),
    ("js/charts.js", include_str!("../../web/js/charts.js")),
    ("js/data.js", include_str!("../../web/js/data.js")),
    ("js/guide.js", include_str!("../../web/js/guide.js")),
    ("js/inflate.js", include_str!("../../web/js/inflate.js")),
    ("js/live.js", include_str!("../../web/js/live.js")),
    ("js/rounds.js", include_str!("../../web/js/rounds.js")),
    ("js/strategy.js", include_str!("../../web/js/strategy.js")),
    ("js/ui.js", include_str!("../../web/js/ui.js")),
    ("js/util.js", include_str!("../../web/js/util.js")),
    ("js/versus.js", include_str!("../../web/js/versus.js")),
    ("js/watch.js", include_str!("../../web/js/watch.js")),
    // 登录页(设了访问密码才用得上): 不在 index.html 里引用, 没登录时由服务直接给
    ("login.html", include_str!("../../web/login.html")),
    ("login.css", include_str!("../../web/login.css")),
    ("login.js", include_str!("../../web/login.js")),
    // 不是看板自己运行的脚本: "API 用户怎么查"的引导里, 让用户复制到 predict.fun 页面的控制台去运行的查询代码
    ("tools/api-check.js", include_str!("../../web/tools/api-check.js")),
];

/// 按扩展名决定 Content-Type; 不认识的扩展名返回 None。
pub fn content_type(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.')?.1 {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "json" => JSON_TYPE,
        _ => return None,
    })
}

pub const JSON_TYPE: &str = "application/json; charset=utf-8";
pub const HTML_TYPE: &str = "text/html; charset=utf-8";

/// 页面文件从哪来。
#[derive(Clone, Debug, Default)]
pub enum Assets {
    /// 用打进程序里的那一份
    #[default]
    Embedded,
    /// 从这个目录里读(开发时用)
    Folder(PathBuf),
}

impl Assets {
    pub fn read(&self, name: &str) -> Out<Cow<'static, str>> {
        let missing = || Fail::not_found(format!("页面文件缺失: {name}"));
        match self {
            Assets::Embedded => EMBEDDED
                .iter()
                .find(|(path, _)| *path == name)
                .map(|(_, text)| Cow::Borrowed(*text))
                .ok_or_else(missing),
            Assets::Folder(folder) => {
                // 解析掉符号链接和 .. 之后还得在这个目录里面
                let root = folder.canonicalize().map_err(|_| missing())?;
                let path = root.join(name).canonicalize().map_err(|_| missing())?;
                if !path.starts_with(&root) || !path.is_file() {
                    return Err(missing());
                }
                let text = std::fs::read_to_string(&path).map_err(|err| Fail::internal(format!("读不了页面文件 {name}: {err}")))?;
                Ok(Cow::Owned(text))
            }
        }
    }
}
