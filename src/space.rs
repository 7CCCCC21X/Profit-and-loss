//! 磁盘空间: 数据目录所在的盘还剩多少, 算不算紧张。
//!
//! 排行榜的缓存每天长十几 MB, 订单簿录制每天二十来 MB, 盘早晚会满。满了以后的局面很难看: 什么都写不进去
//! (观察列表存不上、退出登录记不下来), 连清理旧数据都做不了 —— 删除也得先往日志里写。所以分两道线:
//!   - 剩得不多了([`low_mark`]): 只提醒(页面上、运行窗口里), 什么都不停;
//!   - 快见底了([`FLOOR`]): 两个大块头(订单簿的帧、排行榜的轮次)先不写了, 把剩下的一点空间留给那些小而要紧的写入;
//!     空间回到 [`RESUME`] 以上自动恢复。
//!
//! "还能写多少"不只看盘: SQLite 删掉数据以后文件不会变小, 腾出来的页留在文件里, 之后的写入先用它们。
//! 所以判断某个库还能不能写, 要把库文件里空着的那部分也算上(见 [`Space::room`]) —— 不然设了保留天数以后,
//! 盘看着一直是满的, 提醒就永远消不掉, 其实库里早就有地方了。

use std::path::Path;

const MB: u64 = 1024 * 1024;

/// 能用的空间低于这个数: 大块的写入先停。
pub const FLOOR: u64 = 50 * MB;
/// 停了以后, 回到这个数以上才恢复(免得在界限上来回跳)。
pub const RESUME: u64 = 100 * MB;

/// 能写的空间低于这个数就提醒: 整个盘的一成, 但不少于 200 MB、不多于 2 GB。
pub fn low_mark(total: u64) -> u64 {
    (total / 10).clamp(200 * MB, 2048 * MB)
}

/// `path` 所在的盘: (一共多少字节, 还能用多少字节)。读不出来(目录不存在、系统不支持)时是 `None`。
pub fn disk(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let text = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: statvfs 只读 `text` 这个以 0 结尾的路径, 把结果写进 `stat` 指着的那一块(大小正好是一个 statvfs);
        // 返回 0 才表示写好了, 写好了才去读它。
        let stat = unsafe {
            if libc::statvfs(text.as_ptr(), stat.as_mut_ptr()) != 0 {
                return None;
            }
            stat.assume_init()
        };
        let block = stat.f_frsize as u64;
        Some(((stat.f_blocks as u64).saturating_mul(block), (stat.f_bavail as u64).saturating_mul(block)))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// 某一个库眼下的空间。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    /// 盘一共多大
    pub total: u64,
    /// 盘上还能用的
    pub free: u64,
    /// 库文件里空着、可以直接再用的(删掉旧数据腾出来的)
    pub spare: u64,
}

impl Space {
    /// `folder`: 库文件所在的目录; `spare`: 库文件里空着的字节数。盘的情况读不出来时是 `None`(那就当作不缺空间)。
    pub fn of(folder: &Path, spare: u64) -> Option<Space> {
        disk(folder).map(|(total, free)| Space { total, free, spare })
    }

    /// 这个库还能写进去多少。
    pub fn room(&self) -> u64 {
        self.free.saturating_add(self.spare)
    }

    /// 这个库能写的地方不多了(该提醒了)。
    pub fn low(&self) -> bool {
        self.room() < low_mark(self.total)
    }

    /// 快见底了(到了大块的写入该停的地步)。
    pub fn full(&self) -> bool {
        self.room() < FLOOR
    }

    /// 给页面和 `--json` 看的。
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "total": self.total,
            "free": self.free,
            "spare": self.spare,
            "room": self.room(),
            "low": self.low(),
            "full": self.full(),
        })
    }
}

/// 要不要先停下大块的写入。`held`: 现在是不是停着; `space` 读不出来就维持原样。
pub fn hold(held: bool, space: Option<Space>) -> bool {
    match space {
        None => held,
        Some(space) if held => space.room() < RESUME,
        Some(space) => space.room() < FLOOR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disk_under_a_folder_can_be_measured() {
        let (total, free) = disk(&std::env::temp_dir()).expect("临时目录所在的盘读得出来");
        assert!(total > 0 && free <= total, "{total} {free}");
        assert_eq!(disk(Path::new("/没有/这个/目录")), None);
        assert_eq!(disk(Path::new("有\0零")), None);
    }

    #[test]
    fn warnings_come_well_before_the_floor() {
        // 小盘: 200 MB 起提醒; 中等的盘: 一成; 大盘: 2 GB 封顶
        assert_eq!((low_mark(500 * MB), low_mark(5000 * MB), low_mark(100_000 * MB)), (200 * MB, 500 * MB, 2048 * MB));
        let space = |free: u64, spare: u64| Space { total: 5000 * MB, free: free * MB, spare: spare * MB };
        assert!(space(499, 0).low() && !space(500, 0).low());
        assert!(!space(600, 0).low());
        // 库文件里空着的也算能写的: 盘满了、但库里有删掉旧数据腾出来的地方, 不用提醒
        assert_eq!(space(10, 70).room(), 80 * MB);
        assert!(space(10, 489).low() && !space(10, 490).low());
        // 加起来不会溢出
        assert_eq!(Space { total: u64::MAX, free: u64::MAX, spare: 5 }.room(), u64::MAX);
        // 给页面看的: 紧张、见底各是一个标记
        assert_eq!(
            space(10, 70).json(),
            serde_json::json!({"total": 5000 * MB, "free": 10 * MB, "spare": 70 * MB, "room": 80 * MB, "low": true, "full": false})
        );
        assert_eq!((space(49, 0).json()["full"].clone(), space(50, 0).json()["full"].clone()), (true.into(), false.into()));
        assert_eq!(space(4000, 0).json()["low"], false);
    }

    #[test]
    fn big_writes_stop_at_the_floor_and_come_back_with_some_margin() {
        let space = |room: u64| Some(Space { total: 5000 * MB, free: room, spare: 0 });
        assert!(!hold(false, space(FLOOR)));
        assert!(hold(false, space(FLOOR - 1)));
        // 停了以后, 刚过底线还不恢复
        assert!(hold(true, space(FLOOR + MB)));
        assert!(hold(true, space(RESUME - 1)));
        assert!(!hold(true, space(RESUME)));
        // 盘快满了, 但库文件里有删掉旧数据腾出来的地方: 照常写
        assert!(!hold(false, Some(Space { total: 5000 * MB, free: MB, spare: 60 * MB })));
        // 读不出来: 维持原样
        assert!(!hold(false, None) && hold(true, None));
    }
}
