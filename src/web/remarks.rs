//! 备注名: 自己给地址起的名字, 单独存在一个 JSON 文件里(默认和观察列表放在同一个目录, 叫 remarks.json)。
//!
//! 和观察列表分开存: 起了名字不用加入观察列表, 能给很多地址起名字; 观察列表照旧用星标管。
//! 文件的样子是 `{"names": {"0x小写地址": "名字", ...}}`。页面每次只发"这几个地址改成什么"(空的名字 = 不要了),
//! 看板改完、写进文件以后把整份交回去: 两个页面各改各的地址互不覆盖; 改同一个地址的, 后存的算数。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::py;

use super::watch::write_json;
use super::{is_address, locked, Fail, Out, MAX_REMARKS};

/// 名字最多多少个字(和观察列表以前的标签一样)
pub const NAME_LIMIT: usize = 40;

/// 小写地址 -> 名字
pub type Names = BTreeMap<String, String>;

pub struct Remarks {
    path: Option<PathBuf>,
    names: Mutex<Names>,
    /// 打开的时候文件还不存在(头一回用有备注名的版本): 观察列表里旧的标签可以抄进来, 见 [`Remarks::adopt`]
    fresh: bool,
}

impl Remarks {
    /// 读出文件里现有的备注名; 文件不存在就从空的开始。`path` 为 `None` 时只放在内存里。
    pub fn open(path: Option<&Path>) -> Result<Remarks, String> {
        let mut names = Names::new();
        let existing = path.filter(|path| path.exists());
        if let Some(path) = existing {
            let broken = |reason: String| format!("备注名文件 {} 读不了: {reason}", path.display());
            let text = std::fs::read_to_string(path).map_err(|err| broken(err.to_string()))?;
            let data: Value = serde_json::from_str(&text).map_err(|err| broken(err.to_string()))?;
            let listed = match &data {
                Value::Object(map) => map.get("names").cloned().unwrap_or_else(|| json!({})),
                _ => return Err(broken("应当是 {\"names\": {地址: 名字}} 的样子".into())),
            };
            for (address, name) in entries(&listed).map_err(|err| broken(err.to_string()))? {
                if !name.is_empty() {
                    names.insert(address, name);
                }
            }
        }
        Ok(Remarks { path: path.map(Path::to_path_buf), names: Mutex::new(names), fresh: existing.is_none() })
    }

    /// 现在的整份。
    pub fn get(&self) -> Names {
        locked(&self.names).clone()
    }

    /// 改几个地址的名字(`{地址: 名字}`, 空的名字或 null 表示不要了)。写进文件以后才算数; 交回改完的整份。
    ///
    /// 名字超过 [`MAX_REMARKS`] 个时不再收新的(改名、删掉照样可以)。
    pub fn change(&self, changes: &Value) -> Out<Names> {
        let entries = entries(changes)?;
        let mut current = locked(&self.names);
        let mut next = current.clone();
        for (address, name) in entries {
            if name.is_empty() {
                next.remove(&address);
            } else {
                next.insert(address, name);
            }
        }
        if next.len() > MAX_REMARKS && next.len() > current.len() {
            return Err(Fail::bad(format!("备注名最多 {MAX_REMARKS} 个, 先清掉一些用不着的")));
        }
        if next != *current {
            self.write(&next)?;
            *current = next;
        }
        Ok(current.clone())
    }

    /// 头一回用有备注名的版本(备注名文件还不存在)时, 把观察列表里旧的标签抄成备注名并写进文件, 返回抄了几个。
    /// 以后从观察列表里移除一个地址, 它的名字照样留着。
    ///
    /// 写不进文件(返回错误)时名字照样记在内存里, 这次照样显示; 文件还是没有, 下次启动再抄一遍。
    pub fn adopt(&self, items: &[Value]) -> Out<usize> {
        if !self.fresh {
            return Ok(0);
        }
        let mut current = locked(&self.names);
        let mut adopted = 0;
        for item in items {
            let (Some(address), Some(label)) = (item["address"].as_str(), item["label"].as_str()) else {
                continue;
            };
            let (address, name) = (address.to_lowercase(), tidy(label));
            if name.is_empty() || !is_address(&address) || current.contains_key(&address) {
                continue;
            }
            current.insert(address, name);
            adopted += 1;
        }
        if adopted > 0 {
            self.write(&current)?;
        }
        Ok(adopted)
    }

    fn write(&self, names: &Names) -> Out<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_json(path, &json!({ "names": names }), "remarks").map_err(|err| Fail::internal(format!("备注名写不进 {}: {err}", path.display())))
    }
}

/// 整理一个名字: 两头的空白去掉、中间连着的空白并成一个空格, 最多 [`NAME_LIMIT`] 个字。
pub fn tidy(name: &str) -> String {
    py::head(&py::squeeze(name), NAME_LIMIT).to_string()
}

/// `{地址: 名字}`: 地址要合法(统一成小写), 名字要是文字(null 当作空的); 名字整理过。
fn entries(listed: &Value) -> Out<Vec<(String, String)>> {
    let Some(map) = listed.as_object() else {
        return Err(Fail::bad("备注名应当是 {地址: 名字} 的样子"));
    };
    let mut found = Vec::with_capacity(map.len());
    for (key, value) in map {
        let address = py::strip(key);
        if !is_address(address) {
            return Err(Fail::bad(format!("不是合法的地址: {}", py::head(address, 60))));
        }
        let name = match value {
            Value::String(text) => tidy(text),
            Value::Null => String::new(),
            _ => return Err(Fail::bad("备注名应当是文字")),
        };
        found.push((address.to_lowercase(), name));
    }
    Ok(found)
}
