//! 观察列表: 存在一个 JSON 文件里。

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use indexmap::IndexMap;
use serde_json::{json, Value};

use crate::py::{self, dumps, Json};

use super::{is_address, locked, Fail, Out, MAX_WATCH};

pub struct Watchlist {
    path: Option<PathBuf>,
    items: Mutex<Vec<Value>>,
}

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// 测试里用: 设成 true 以后, 这个线程下一次写盘会在最后一步(改名)失败, 就像磁盘满了。
    pub static FAIL_NEXT_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Watchlist {
    /// 读出文件里现有的观察列表; 文件不存在就从空的开始。`path` 为 `None` 时只放在内存里。
    pub fn open(path: Option<&Path>) -> Result<Watchlist, String> {
        let mut items = Vec::new();
        if let Some(path) = path.filter(|path| path.exists()) {
            let broken = |reason: String| format!("观察列表文件 {} 读不了: {reason}", path.display());
            let text = std::fs::read_to_string(path).map_err(|err| broken(err.to_string()))?;
            let data: Value = serde_json::from_str(&text).map_err(|err| broken(err.to_string()))?;
            // 看板自己写的是 {"items": [...]}; 手写的文件直接给一个数组也认
            let listed = match &data {
                Value::Object(map) => map.get("items").filter(|items| py::truthy(items)).cloned().unwrap_or_else(|| json!([])),
                other if py::truthy(other) => other.clone(),
                _ => json!([]),
            };
            items = Watchlist::clean(&listed).map_err(|err| broken(err.to_string()))?;
        }
        Ok(Watchlist { path: path.map(Path::to_path_buf), items: Mutex::new(items) })
    }

    /// 校验并整理观察列表: 地址合法、去重、限制备注长度。
    pub fn clean(items: &Value) -> Out<Vec<Value>> {
        let Some(items) = items.as_array() else {
            return Err(Fail::bad("观察列表应当是一个数组"));
        };
        if items.len() > MAX_WATCH {
            return Err(Fail::bad(format!("观察列表最多 {MAX_WATCH} 个地址")));
        }
        let mut cleaned: IndexMap<String, Value> = IndexMap::new();
        for item in items {
            let Some(item) = item.as_object() else {
                return Err(Fail::bad("观察列表里每一项应当是一个对象"));
            };
            let field = |name: &str| py::text_or_empty(item.get(name).unwrap_or(&Value::Null));
            let whole = field("address");
            let address = py::strip(&whole);
            if !is_address(address) {
                return Err(Fail::bad(format!("不是合法的地址: {}", py::head(address, 60))));
            }
            let added = item.get("addedAt").filter(|value| py::truthy(value)).and_then(py::int_of).unwrap_or(0);
            cleaned.entry(address.to_lowercase()).or_insert_with(|| {
                json!({
                    "address": address,
                    "label": py::head(&py::squeeze(&field("label")), 40),
                    "note": py::head(py::strip(&field("note")), 200),
                    "addedAt": added.max(0),
                })
            });
        }
        Ok(cleaned.into_values().collect())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn get(&self) -> Vec<Value> {
        locked(&self.items).clone()
    }

    pub fn addresses(&self) -> Vec<String> {
        locked(&self.items).iter().filter_map(|item| item["address"].as_str().map(str::to_string)).collect()
    }

    /// 现在的列表和它的版本号。
    pub fn current(&self) -> (Vec<Value>, String) {
        let items = locked(&self.items);
        (items.clone(), revision(&items))
    }

    /// 换成新的一份(先校验; 写盘成功了才算数)。
    ///
    /// `base`: 页面是在哪个版本上改的。和现在的对不上(另一个页面在这之间存过)就不换, 把现在的那份交回去, 让页面在它
    /// 上面重新改 —— 不然两个页面各改各的, 后存的会把先存的改动整个盖掉。不给 `base`(旧版本的页面、自己写的脚本)的,
    /// 只许在现在的列表上加、改, 不许把已有的地址冲掉(冲掉的话一样不换, 把现在的那份交回去): 没读出列表的页面拿着一份
    /// 空列表来存, 就是这样。
    pub fn save(&self, items: &Value, base: Option<&str>) -> Out<Saved> {
        let cleaned = Watchlist::clean(items)?;
        let current = locked(&self.items);
        let now = revision(&current);
        let stale = match base {
            Some(base) => base != now,
            None => drops_any(&current, &cleaned),
        };
        if stale {
            return Ok(Saved::Stale(current.clone(), now));
        }
        self.write(cleaned, current)
    }

    /// 存下来(调用的人拿着列表的锁)。
    fn write(&self, cleaned: Vec<Value>, mut current: std::sync::MutexGuard<'_, Vec<Value>>) -> Out<Saved> {
        if let Some(path) = &self.path {
            let document = json!({ "items": &cleaned });
            write_json(path, &document, "watchlist").map_err(|err| Fail::internal(format!("观察列表写不进 {}: {err}", path.display())))?;
        }
        *current = cleaned.clone();
        let revision = revision(&cleaned);
        Ok(Saved::Done(cleaned, revision))
    }

    /// 不管版本, 直接换成新的一份(测试里准备数据用)。
    #[cfg(test)]
    pub fn replace(&self, items: &Value) -> Out<Vec<Value>> {
        let cleaned = Watchlist::clean(items)?;
        let current = locked(&self.items);
        match self.write(cleaned, current)? {
            Saved::Done(items, _) | Saved::Stale(items, _) => Ok(items),
        }
    }
}

/// 新的一份里少了现在列表里的地址(大小写不同算同一个)。
fn drops_any(current: &[Value], cleaned: &[Value]) -> bool {
    let address = |item: &Value| item.get("address").and_then(Value::as_str).map(str::to_lowercase);
    let kept: std::collections::HashSet<String> = cleaned.iter().filter_map(address).collect();
    current.iter().filter_map(address).any(|key| !kept.contains(&key))
}

/// [`Watchlist::save`] 的结果。
#[derive(Debug, PartialEq)]
pub enum Saved {
    /// 存上了: 存下来的列表(整理过的)和它的版本号
    Done(Vec<Value>, String),
    /// 没存: 页面是在旧的版本上改的。附上现在的列表和版本号
    Stale(Vec<Value>, String),
}

/// 列表的版本号: 按内容算的 —— 同样的一份, 版本号就一样(看板重启以后也一样); 改了任何一处就不一样。
pub fn revision(items: &[Value]) -> String {
    let text = dumps(&Value::Array(items.to_vec()), Json::COMPACT);
    let digest = ring::digest::digest(&ring::digest::SHA256, text.as_bytes());
    digest.as_ref()[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 把一份 JSON 写进文件: 先写临时文件(`.{stem}-进程号-序号.tmp`, 只有自己能读)再改名, 中途断电也不会留下半个文件。
/// 观察列表和备注名都用它。
pub(super) fn write_json(path: &Path, document: &Value, stem: &str) -> std::io::Result<()> {
    let absolute = std::path::absolute(path)?;
    let folder = absolute.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&folder)?;
    let text = dumps(document, Json::PRETTY) + "\n";
    let mut last = None;
    for _ in 0..100 {
        let serial = TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let temporary = folder.join(format!(".{stem}-{}-{serial}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = match options.open(&temporary) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(err);
                continue;
            }
            Err(err) => return Err(err),
        };
        let written = file.write_all(text.as_bytes()).and_then(|()| file.flush());
        drop(file);
        let moved = written.and_then(|()| {
            #[cfg(test)]
            if FAIL_NEXT_RENAME.replace(false) {
                return Err(std::io::Error::other("磁盘满了"));
            }
            std::fs::rename(&temporary, &absolute)
        });
        if moved.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        return moved;
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("起不出临时文件名")))
}
