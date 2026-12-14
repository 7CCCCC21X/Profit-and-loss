//! 录下来的数据放在一个 SQLite 文件里: 每轮一行, 订单簿每帧一行。

use std::path::Path;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

use crate::api::{RoundInfo, RoundResult};
use crate::book::{apply_frame, Book, FrameError};
use crate::space::Space;

pub const DB_FILE: &str = "predict_book.sqlite3";
const SCHEMA_VERSION: i64 = 1;
/// 预写日志(-wal 文件)忙完之后最多留这么大。
const WAL_KEEP_BYTES: i64 = 32 * 1024 * 1024;

/// 存储层出的错(打不开文件、磁盘满了、数据损坏)。
#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> StoreError {
        StoreError(format!("读写录制数据出错: {err}"))
    }
}

impl From<FrameError> for StoreError {
    fn from(err: FrameError) -> StoreError {
        StoreError(format!("录制数据损坏: {err}"))
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// 库里的一轮。
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRound {
    pub series: String,
    pub start: i64,
    pub end: i64,
    pub market_id: i64,
    pub title: String,
    pub precision: u8,
    pub fee_bps: u32,
    /// 费率是接口给的(true), 还是接口没给、按这个系列最近一次知道的费率(没有就按 200)估的(false)
    pub fee_known: bool,
    pub status: String,
    pub start_price: Option<f64>,
    pub end_price: Option<f64>,
    pub result: Option<RoundResult>,
    /// 下面四项在这一轮录完之后才有
    pub frames: Option<i64>,
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    /// 开盘到收盘之间最长的一段没有录到订单簿的时间(毫秒)
    pub gap_ms: Option<i64>,
}

impl StoredRound {
    pub fn scale(&self) -> u16 {
        crate::book::scale_of(self.precision)
    }
}

/// 一帧: 收到的时刻、订单簿自己的更新时间、编码后的内容。
#[derive(Clone, Debug, PartialEq)]
pub struct FrameRow {
    pub recv_ms: i64,
    pub upd_ms: i64,
    pub data: Vec<u8>,
}

/// 解开之后的一帧。
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub recv_ms: i64,
    pub upd_ms: i64,
    pub book: Book,
}

/// 整个库的概况。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub rounds: i64,
    pub resolved: i64,
    pub frames: i64,
    pub first_start: Option<i64>,
    pub last_start: Option<i64>,
    pub last_frame_ms: Option<i64>,
    pub file_bytes: u64,
    /// 录到了订单簿、收盘已经有一阵子(见 [`BACKLOG_AFTER_S`])、还不知道结算结果的轮次有几轮
    pub unresolved: i64,
    /// 其中最早的一轮的开始时间
    pub oldest_unresolved: Option<i64>,
}

/// 收盘超过这么久还没有结算结果的轮次, 才算"结果没拿到"(刚收盘的那几秒到几分钟, 结果本来就还没出来)。
pub const BACKLOG_AFTER_S: i64 = 600;

/// 一次清理的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    /// 这一批清了几轮
    pub rounds: usize,
    /// 删了多少帧
    pub frames: usize,
    /// 这一批没装下, 还有要清的
    pub more: bool,
}

pub struct Store {
    db: Connection,
    path: std::path::PathBuf,
    /// 空间不够了: 新的帧先不存(见 [`Store::hold_frames`])
    held: std::cell::Cell<bool>,
}

const ROUND_COLUMNS: &str = "series, start, end, market_id, title, precision, fee_bps, status, \
                             start_price, end_price, result, frames, first_ms, last_ms, gap_ms, fee_known";

/// 接口没给费率、这个系列以前也一次都不知道时, 按这个估(平台现在的吃单费率)
pub const FALLBACK_FEE_BPS: u32 = 200;

fn round_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredRound> {
    Ok(StoredRound {
        series: row.get(0)?,
        start: row.get(1)?,
        end: row.get(2)?,
        market_id: row.get(3)?,
        title: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
        precision: row.get::<_, i64>(5)?.clamp(0, 4) as u8,
        fee_bps: row.get::<_, i64>(6)?.clamp(0, 10_000) as u32,
        status: row.get::<_, Option<String>>(7)?.unwrap_or_default(),
        start_price: row.get(8)?,
        end_price: row.get(9)?,
        result: row.get::<_, Option<String>>(10)?.as_deref().and_then(RoundResult::from_code),
        frames: row.get(11)?,
        first_ms: row.get(12)?,
        last_ms: row.get(13)?,
        gap_ms: row.get(14)?,
        // 以前的版本没有这一列(NULL): 那时存的都当作接口给的
        fee_known: row.get::<_, Option<i64>>(15)?.is_none_or(|known| known != 0),
    })
}

/// 开盘到收盘之间, 最长有多久没有新的一帧(毫秒)。`times` 要从早到晚。
/// 开盘和收盘本身算作边界: 中途才开始录、或者提前停了, 缺的那一段都算进去。
pub fn longest_gap_ms(times: &[i64], start_ms: i64, end_ms: i64) -> i64 {
    let mut longest = 0;
    let mut previous = start_ms;
    for &time in times {
        if time <= start_ms {
            continue;
        }
        if time >= end_ms {
            break;
        }
        longest = longest.max(time - previous);
        previous = time;
    }
    longest.max(end_ms - previous)
}

/// 录制锁用的文件(和数据文件放在一起)。
pub const LOCK_FILE: &str = "predict_book.lock";

/// 同一份数据同时只让一个录制程序写。
///
/// 每个录制程序存的是"和自己上一帧相比变了什么"; 两个程序的帧混在一起, 回放出来的订单簿就是错的。
/// 锁加在数据文件旁边的一个空文件上, 进程退出(包括被杀掉)时操作系统会自动放开, 不会留下死锁。
#[derive(Debug)]
pub struct RecorderLock {
    _file: std::fs::File,
}

#[derive(Debug, PartialEq)]
pub enum LockError {
    /// 已经有别的录制程序在录这份数据
    Busy,
    /// 锁本身用不了(比如文件系统不支持)
    Unavailable(String),
}

impl RecorderLock {
    /// 现在有没有录制程序拿着这份数据的锁: `Some(true)` 有, `Some(false)` 没有, `None` 看不出来(锁文件打不开、文件系统不支持锁)。
    /// 只是试一下: 拿到了马上放开, 不建锁文件(从来没录过就没有它)。
    pub fn held(db_path: &Path) -> Option<bool> {
        let path = db_path.with_file_name(LOCK_FILE);
        if !path.exists() {
            return Some(false);
        }
        let file = std::fs::OpenOptions::new().read(true).open(&path).ok()?;
        match file.try_lock() {
            Ok(()) => Some(false),
            Err(std::fs::TryLockError::WouldBlock) => Some(true),
            Err(std::fs::TryLockError::Error(_)) => None,
        }
    }

    pub fn acquire(db_path: &Path) -> std::result::Result<RecorderLock, LockError> {
        let path = db_path.with_file_name(LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|err| LockError::Unavailable(format!("建不了锁文件 {}: {err}", path.display())))?;
        match file.try_lock() {
            Ok(()) => Ok(RecorderLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(LockError::Busy),
            Err(std::fs::TryLockError::Error(err)) => Err(LockError::Unavailable(format!("没法给 {} 加锁: {err}", path.display()))),
        }
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|err| StoreError(format!("建不了目录 {}: {err}", parent.display())))?;
        }
        let db = Connection::open(path).map_err(|err| StoreError(format!("打不开 {}: {err}", path.display())))?;
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // 写得多的时候(比如一口气清理很多旧数据)预写日志会临时变大; 忙完之后把它收回到这个大小以内, 不让它一直占着地方
        db.pragma_update(None, "journal_size_limit", WAL_KEEP_BYTES)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS rounds (
                 series TEXT NOT NULL,
                 start INTEGER NOT NULL,
                 end INTEGER NOT NULL,
                 market_id INTEGER NOT NULL,
                 title TEXT,
                 precision INTEGER NOT NULL,
                 fee_bps INTEGER NOT NULL,
                 status TEXT,
                 start_price REAL,
                 end_price REAL,
                 result TEXT,
                 frames INTEGER,
                 first_ms INTEGER,
                 last_ms INTEGER,
                 gap_ms INTEGER,
                 PRIMARY KEY (series, start)
             );
             CREATE TABLE IF NOT EXISTS frames (
                 market_id INTEGER NOT NULL,
                 recv_ms INTEGER NOT NULL,
                 upd_ms INTEGER NOT NULL,
                 data BLOB NOT NULL,
                 PRIMARY KEY (market_id, recv_ms)
             ) WITHOUT ROWID;",
        )?;
        let store = Store { db, path: path.to_path_buf(), held: std::cell::Cell::new(false) };
        match store.meta("schema")?.and_then(|text| text.parse::<i64>().ok()) {
            None => store.set_meta("schema", &SCHEMA_VERSION.to_string())?,
            Some(found) if found > SCHEMA_VERSION => {
                return Err(StoreError(format!(
                    "{} 是更新版本的程序写的(格式 {found}), 这个版本读不了, 请升级这个程序",
                    path.display()
                )));
            }
            Some(_) => {}
        }
        store.add_fee_known()?;
        Ok(store)
    }

    /// 只读方式打开已存在的录制库(不建表、不切 WAL、不写文件), 适合 Web 查询并发读取。
    pub fn open_readonly(path: &Path) -> Result<Store> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags)
            .map_err(|err| StoreError(format!("打不开 {}: {err}", path.display())))?;
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        let _ = db.pragma_update(None, "query_only", "ON");
        let store = Store { db, path: path.to_path_buf(), held: std::cell::Cell::new(false) };
        if let Some(found) = store.meta("schema")?.and_then(|text| text.parse::<i64>().ok()) {
            if found > SCHEMA_VERSION {
                return Err(StoreError(format!(
                    "{} 是更新版本的程序写的(格式 {found}), 这个版本读不了, 请升级这个程序",
                    path.display()
                )));
            }
        }
        let has_fee = store
            .db
            .prepare("SELECT 1 FROM pragma_table_info('rounds') WHERE name = 'fee_known'")?
            .exists([])?;
        if !has_fee {
            drop(store);
            return Store::open(path);
        }
        Ok(store)
    }

    /// 费率是不是接口给的: 后来加的一列。可以是空的, 旧版本照样读写这张表(它们都写明了列名), 所以不用改格式版本号。
    /// 录制和看板可能同时打开同一个文件: 另一个刚加上了, 这边加的时候报"已经有这一列", 再看一眼有了就行。
    fn add_fee_known(&self) -> Result<()> {
        let has = |db: &Connection| -> rusqlite::Result<bool> {
            db.prepare("SELECT 1 FROM pragma_table_info('rounds') WHERE name = 'fee_known'")?.exists([])
        };
        if has(&self.db)? {
            return Ok(());
        }
        match self.db.execute_batch("ALTER TABLE rounds ADD COLUMN fee_known INTEGER") {
            Ok(()) => Ok(()),
            Err(_) if has(&self.db)? => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 记下(或更新)一轮的信息。已经有的结算结果、价格不会被空值盖掉; 接口这次没给费率的, 也不盖掉以前知道的费率
    /// (新的一轮先按这个系列最近一次知道的费率记着, 标上"估的", 以后接口给了再换)。
    pub fn save_round(&self, series: &str, info: &RoundInfo) -> Result<()> {
        let (fee, known) = match info.fee_bps {
            Some(fee) => (fee.min(10_000), true),
            None => (self.last_known_fee(series)?.unwrap_or(FALLBACK_FEE_BPS), false),
        };
        self.db.execute(
            "INSERT INTO rounds (series, start, end, market_id, title, precision, fee_bps, status, start_price, end_price, result, fee_known)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (series, start) DO UPDATE SET
                 end = excluded.end,
                 market_id = excluded.market_id,
                 title = excluded.title,
                 precision = excluded.precision,
                 fee_bps = CASE WHEN excluded.fee_known = 1 THEN excluded.fee_bps ELSE fee_bps END,
                 fee_known = CASE WHEN excluded.fee_known = 1 THEN 1 ELSE fee_known END,
                 status = excluded.status,
                 start_price = COALESCE(excluded.start_price, start_price),
                 end_price = COALESCE(excluded.end_price, end_price),
                 result = COALESCE(excluded.result, result)",
            params![
                series,
                info.start,
                info.end,
                info.market_id,
                info.title,
                info.precision as i64,
                fee as i64,
                info.status,
                info.start_price,
                info.end_price,
                info.result.map(RoundResult::code),
                i64::from(known),
            ],
        )?;
        Ok(())
    }

    /// 这个系列最近一轮接口给过的费率。
    fn last_known_fee(&self, series: &str) -> Result<Option<u32>> {
        let fee: Option<i64> = self
            .db
            .query_row(
                "SELECT fee_bps FROM rounds WHERE series = ?1 AND (fee_known IS NULL OR fee_known != 0) ORDER BY start DESC LIMIT 1",
                [series],
                |row| row.get(0),
            )
            .optional()?;
        Ok(fee.map(|fee| fee.clamp(0, 10_000) as u32))
    }

    /// 存一帧。同一个市场的 recv_ms 必须递增。返回 false 表示没有存: 空间不够, 正停着(见 [`Store::hold_frames`])。
    pub fn add_frame(&self, market_id: i64, recv_ms: i64, upd_ms: i64, data: &[u8]) -> Result<bool> {
        if self.held.get() {
            return Ok(false);
        }
        self.db.execute(
            "INSERT OR REPLACE INTO frames (market_id, recv_ms, upd_ms, data) VALUES (?1, ?2, ?3, ?4)",
            params![market_id, recv_ms, upd_ms, data],
        )?;
        Ok(true)
    }

    /// 空间不够的时候让新的帧先不存(`hold` 为 true), 有空间了再放开。
    /// 只管帧 —— 它们占了库的绝大部分; 轮次的信息、结算结果、清理旧数据都照常。
    pub fn hold_frames(&self, hold: bool) {
        self.held.set(hold);
    }

    pub fn holding(&self) -> bool {
        self.held.get()
    }

    /// 库文件里空着、可以直接再用的字节数: 删掉旧数据腾出来的页留在文件里(文件不会变小), 之后的写入先用它们。
    pub fn spare_bytes(&self) -> Result<u64> {
        let pages: i64 = self.db.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let size: i64 = self.db.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(pages.max(0) as u64 * size.max(0) as u64)
    }

    /// 这个库眼下的空间: 盘上剩的, 加上文件里空着的。盘的情况读不出来时是 `None`。
    pub fn space(&self) -> Option<Space> {
        let folder = self.path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
        Space::of(folder, self.spare_bytes().unwrap_or(0))
    }

    pub fn round(&self, series: &str, start: i64) -> Result<Option<StoredRound>> {
        Ok(self
            .db
            .query_row(
                &format!("SELECT {ROUND_COLUMNS} FROM rounds WHERE series = ?1 AND start = ?2"),
                params![series, start],
                round_from_row,
            )
            .optional()?)
    }

    /// 开始时间落在 [from, to) 里的轮次, 从早到晚。
    pub fn rounds(&self, series: &str, from: i64, to: i64) -> Result<Vec<StoredRound>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT {ROUND_COLUMNS} FROM rounds WHERE series = ?1 AND start >= ?2 AND start < ?3 ORDER BY start"
        ))?;
        let rows = statement.query_map(params![series, from, to], round_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 已经收盘、还不知道结果的轮次(开始时间不早于 `since`), 从早到晚。
    pub fn unresolved(&self, series: &str, since: i64, now: i64) -> Result<Vec<StoredRound>> {
        let mut statement = self.db.prepare(&format!(
            "SELECT {ROUND_COLUMNS} FROM rounds
             WHERE series = ?1 AND start >= ?2 AND end <= ?3 AND result IS NULL ORDER BY start"
        ))?;
        let rows = statement.query_map(params![series, since, now], round_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 早就收盘、还不知道结果的轮次里, 开始时间在 [since, before) 的那些的开始时间, 从早到晚。
    /// 订单簿已经清掉的不算(没有可分析的数据了, 结果补不补都一样)。
    pub fn backlog(&self, series: &str, since: i64, before: i64) -> Result<Vec<i64>> {
        let mut statement = self.db.prepare_cached(
            "SELECT start FROM rounds
             WHERE series = ?1 AND start >= ?2 AND start < ?3 AND result IS NULL AND (frames IS NULL OR frames > 0)
             ORDER BY start",
        )?;
        let rows = statement.query_map(params![series, since, before], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 某个市场的所有帧(未解码), 从早到晚。
    pub fn frame_rows(&self, market_id: i64) -> Result<Vec<FrameRow>> {
        let mut statement =
            self.db.prepare("SELECT recv_ms, upd_ms, data FROM frames WHERE market_id = ?1 ORDER BY recv_ms")?;
        let rows = statement.query_map([market_id], |row| {
            Ok(FrameRow { recv_ms: row.get(0)?, upd_ms: row.get(1)?, data: row.get(2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 某个市场在 `max_recv_ms`(含)之前的帧(未解码), 按主键 `(market_id, recv_ms)` 顺序截断读取。
    pub fn frame_rows_until(&self, market_id: i64, max_recv_ms: i64) -> Result<Vec<FrameRow>> {
        let mut statement = self
            .db
            .prepare("SELECT recv_ms, upd_ms, data FROM frames WHERE market_id = ?1 AND recv_ms <= ?2 ORDER BY recv_ms")?;
        let rows = statement.query_map(params![market_id, max_recv_ms], |row| {
            Ok(FrameRow { recv_ms: row.get(0)?, upd_ms: row.get(1)?, data: row.get(2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 某个市场全轮最小 `(recv_ms - upd_ms)` 滞后基线(用于与 `Replay::with_max_lag` 同口径识别冻结盘口)。
    pub fn min_lag(&self, market_id: i64) -> Result<Option<i64>> {
        let lag: Option<i64> = self.db.query_row(
            "SELECT MIN(recv_ms - upd_ms) FROM frames WHERE market_id = ?1 AND upd_ms > 0",
            [market_id],
            |row| row.get(0),
        )?;
        Ok(lag)
    }

    /// 某个市场的所有帧, 解成一份份完整的订单簿。开头接不上关键帧的增量帧会被跳过。
    pub fn snapshots(&self, market_id: i64) -> Result<Vec<Snapshot>> {
        let rows = self.frame_rows(market_id)?;
        let mut state = Book::default();
        let mut anchored = false;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if !anchored && !crate::book::is_key_frame(&row.data) {
                continue;
            }
            anchored = true;
            apply_frame(&mut state, &row.data)?;
            out.push(Snapshot { recv_ms: row.recv_ms, upd_ms: row.upd_ms, book: state.clone() });
        }
        Ok(out)
    }

    /// 要(接着)录这一轮了: 把它上面记的统计清掉, 表示"还在录"。
    ///
    /// 一轮录到一半时录制器重启过的话, 前一次退出时已经给它记过一次统计; 不清掉, 接着录进来的帧在
    /// [`Store::totals`] 里就不算数(它只去数"还没统计过"的轮次的帧), 页面上会以为没在录。录完时会重新统计。
    pub fn reopen_round(&self, series: &str, start: i64) -> Result<()> {
        self.db.execute(
            "UPDATE rounds SET frames = NULL, first_ms = NULL, last_ms = NULL, gap_ms = NULL
             WHERE series = ?1 AND start = ?2 AND frames IS NOT NULL",
            params![series, start],
        )?;
        Ok(())
    }

    /// 数一数这一轮录到的帧: (帧数, 第一帧的时间, 最后一帧的时间, 开盘到收盘之间最长的缺口)。
    fn frame_stats(&self, round: &StoredRound) -> Result<(i64, Option<i64>, Option<i64>, i64)> {
        let mut statement = self.db.prepare_cached("SELECT recv_ms FROM frames WHERE market_id = ?1 ORDER BY recv_ms")?;
        let times = statement.query_map([round.market_id], |row| row.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        let gap = longest_gap_ms(&times, round.start * 1000, round.end * 1000);
        Ok((times.len() as i64, times.first().copied(), times.last().copied(), gap))
    }

    /// 一轮录完之后, 把帧数、起止时间、最长缺口记到这一轮上。
    pub fn finish_round(&self, series: &str, start: i64) -> Result<()> {
        let Some(round) = self.round(series, start)? else {
            return Ok(());
        };
        let (frames, first, last, gap) = self.frame_stats(&round)?;
        self.db.execute(
            "UPDATE rounds SET frames = ?1, first_ms = ?2, last_ms = ?3, gap_ms = ?4 WHERE series = ?5 AND start = ?6",
            params![frames, first, last, gap, series, start],
        )?;
        Ok(())
    }

    /// 早就收盘(早于 `before`)、但还没有统计过帧数的轮次, 现算一份统计填上 —— 只填在返回的这份数据里, 不写库。
    ///
    /// 录制器中途被杀掉会留下这样的轮次, 它下次启动时会补记([`Store::finish_stale_rounds`])。在那之前只是来看数据的
    /// (列出轮次、看板的页面)不应该去改库: 用这个现算。
    pub fn with_stats(&self, mut rounds: Vec<StoredRound>, before: i64) -> Result<Vec<StoredRound>> {
        for round in rounds.iter_mut().filter(|round| round.frames.is_none() && round.end < before) {
            let (frames, first, last, gap) = self.frame_stats(round)?;
            (round.frames, round.first_ms, round.last_ms, round.gap_ms) = (Some(frames), first, last, Some(gap));
        }
        Ok(rounds)
    }

    /// 给早就收盘、但还没有统计过帧数的轮次补上统计(录制器中途被杀掉时会留下这样的轮次)。
    pub fn finish_stale_rounds(&self, series: &str, before: i64) -> Result<usize> {
        let mut statement = self.db.prepare(
            "SELECT start FROM rounds WHERE series = ?1 AND end < ?2 AND frames IS NULL ORDER BY start",
        )?;
        let starts = statement.query_map(params![series, before], |row| row.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        for start in &starts {
            self.finish_round(series, *start)?;
        }
        Ok(starts.len())
    }

    /// 整个库的概况。`now`: 现在的时间(Unix 秒), 用来数"收盘有一阵子了还没有结果"的轮次。
    ///
    /// 录完的轮次, 帧数和最后一帧的时间已经记在这一轮上了([`Store::finish_round`]), 直接加起来; 只有还没统计过的
    /// (正在录的、马上要录的那几轮)才去数帧。以前是把这个系列所有的帧数一遍 —— 录上一个月就是三百万行、七八百 MB,
    /// 而"策略"页面开着的时候每隔几秒就要问一次。
    pub fn totals(&self, series: &str, now: i64) -> Result<Totals> {
        type Sums = (i64, i64, Option<i64>, Option<i64>, i64, Option<i64>, i64, Option<i64>);
        let (rounds, resolved, first_start, last_start, counted, last_counted, unresolved, oldest_unresolved): Sums =
            self.db.query_row(
                "SELECT COUNT(*), COUNT(result), MIN(start), MAX(start), COALESCE(SUM(frames), 0), MAX(last_ms),
                        COUNT(CASE WHEN result IS NULL AND end <= ?2 AND (frames IS NULL OR frames > 0) THEN 1 END),
                        MIN(CASE WHEN result IS NULL AND end <= ?2 AND (frames IS NULL OR frames > 0) THEN start END)
                 FROM rounds WHERE series = ?1",
                params![series, now - BACKLOG_AFTER_S],
                |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?))
                },
            )?;
        let (open_frames, last_open): (i64, Option<i64>) = self.db.query_row(
            "SELECT COUNT(*), MAX(recv_ms) FROM frames
             WHERE market_id IN (SELECT market_id FROM rounds WHERE series = ?1 AND frames IS NULL)",
            [series],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let frames = counted + open_frames;
        let last_frame_ms = last_counted.max(last_open);
        let mut file_bytes = 0;
        for suffix in ["", "-wal"] {
            let mut name = self.path.as_os_str().to_owned();
            name.push(suffix);
            file_bytes += std::fs::metadata(&name).map(|meta| meta.len()).unwrap_or(0);
        }
        Ok(Totals { rounds, resolved, frames, first_start, last_start, last_frame_ms, file_bytes, unresolved, oldest_unresolved })
    }

    /// 删掉开始时间早于 `before` 的轮次的订单簿帧(轮次本身和结算结果留着), 从最早的开始, 一次最多清 `most` 轮。
    ///
    /// - 一批是一个事务: 帧和这一轮上记的统计要么都改了, 要么都没改, 不会停在"帧删了、统计还写着有"的半路上。
    /// - 清哪些轮次看的是统计(还记着有帧、或者还没统计过的), 不是"这次删到了没有": 所以哪怕以前留下过半路上的轮次
    ///   (旧版本是先删帧、再另外改统计), 下一次也会把它们的统计改对。
    /// - 分批是为了每次只占用数据库一小会儿: 攒了很多旧数据再打开清理时(比如录了几个月才第一次设保留天数),
    ///   一口气全删会让预写日志涨到和被删的数据一样大, 这期间别的线程也存不了新的帧。
    pub fn prune_frames(&self, series: &str, before: i64, most: usize) -> Result<Pruned> {
        let batch = self.db.unchecked_transaction()?;
        let mut due: Vec<(i64, i64)> = {
            let mut statement = batch.prepare_cached(
                "SELECT start, market_id FROM rounds
                 WHERE series = ?1 AND start < ?2 AND (frames IS NULL OR frames > 0) ORDER BY start LIMIT ?3",
            )?;
            let rows = statement.query_map(params![series, before, most as i64 + 1], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let more = due.len() > most;
        due.truncate(most);
        let mut frames = 0;
        {
            let mut delete = batch.prepare_cached("DELETE FROM frames WHERE market_id = ?1")?;
            let mut mark = batch.prepare_cached(
                "UPDATE rounds SET frames = 0, first_ms = NULL, last_ms = NULL, gap_ms = NULL WHERE series = ?1 AND start = ?2",
            )?;
            for (start, market_id) in &due {
                frames += delete.execute([market_id])?;
                mark.execute(params![series, start])?;
            }
        }
        batch.commit()?;
        Ok(Pruned { rounds: due.len(), frames, more })
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0)).optional()?)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)", params![key, value])?;
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::book::{encode_frame, Level};

    /// 每个测试一个独立的临时目录, 用完自己删。
    pub struct TempDir(pub std::path::PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> TempDir {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("predict-book-test-{}-{name}-{unique}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        pub fn db(&self) -> std::path::PathBuf {
            self.0.join("sub").join(DB_FILE)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_one_recorder_may_hold_the_lock() {
        let dir = TempDir::new("lock");
        let store = Store::open(&dir.db()).unwrap();
        let first = RecorderLock::acquire(store.path()).unwrap();
        assert_eq!(RecorderLock::acquire(store.path()).unwrap_err(), LockError::Busy);
        drop(first);
        // 前一个放开了(进程退出也一样), 后来的就能拿到
        let again = RecorderLock::acquire(store.path()).unwrap();
        assert!(dir.db().with_file_name(LOCK_FILE).exists());
        drop(again);
        // 锁文件建不出来: 说得出原因, 由调用的地方决定要不要继续
        let nowhere = dir.0.join("nowhere").join(DB_FILE);
        assert!(matches!(RecorderLock::acquire(&nowhere), Err(LockError::Unavailable(reason)) if reason.contains("建不了锁文件")));
    }

    pub fn info(start: i64, market_id: i64) -> RoundInfo {
        RoundInfo {
            slug: format!("btc-updown-5m-{start}"),
            start,
            end: start + 300,
            market_id,
            title: "测试轮".into(),
            precision: 2,
            fee_bps: Some(200),
            status: "REGISTERED".into(),
            trading_status: "OPEN".into(),
            start_price: None,
            end_price: None,
            result: None,
        }
    }

    pub fn book(bids: &[(u16, u64)], asks: &[(u16, u64)]) -> Book {
        Book {
            bids: bids.iter().map(|&(tick, qty)| Level { tick, qty }).collect(),
            asks: asks.iter().map(|&(tick, qty)| Level { tick, qty }).collect(),
        }
    }

    #[test]
    fn rounds_are_saved_and_updated_without_losing_results() {
        let dir = TempDir::new("rounds");
        let store = Store::open(&dir.db()).unwrap();
        let mut first = info(1_796_286_900, 11);
        store.save_round("btc-updown-5m", &first).unwrap();
        let saved = store.round("btc-updown-5m", first.start).unwrap().unwrap();
        assert_eq!((saved.market_id, saved.precision, saved.fee_bps, saved.result), (11, 2, 200, None));
        assert_eq!(saved.scale(), 100);
        assert_eq!(saved.frames, None);

        first.status = "RESOLVED".into();
        first.start_price = Some(56029.205);
        first.end_price = Some(56016.445);
        first.result = Some(RoundResult::Down);
        store.save_round("btc-updown-5m", &first).unwrap();
        // 之后又拿到一份没有结果的旧信息: 结果不能丢
        store.save_round("btc-updown-5m", &info(1_796_286_900, 11)).unwrap();
        let saved = store.round("btc-updown-5m", first.start).unwrap().unwrap();
        assert_eq!(saved.result, Some(RoundResult::Down));
        assert_eq!((saved.start_price, saved.end_price), (Some(56029.205), Some(56016.445)));

        store.save_round("btc-updown-5m", &info(1_796_287_200, 12)).unwrap();
        store.save_round("eth-updown-5m", &info(1_796_287_200, 13)).unwrap();
        let listed = store.rounds("btc-updown-5m", 0, i64::MAX).unwrap();
        assert_eq!(listed.iter().map(|round| round.market_id).collect::<Vec<_>>(), vec![11, 12]);
        assert_eq!(store.rounds("btc-updown-5m", 1_796_287_200, 1_796_287_500).unwrap().len(), 1);
        assert_eq!(store.round("btc-updown-5m", 5).unwrap(), None);

        let pending = store.unresolved("btc-updown-5m", 0, 1_796_287_500).unwrap();
        assert_eq!(pending.iter().map(|round| round.market_id).collect::<Vec<_>>(), vec![12]);
        assert!(store.unresolved("btc-updown-5m", 0, 1_796_287_499).unwrap().is_empty(), "还没收盘的不算");
    }

    #[test]
    fn a_missing_fee_does_not_wipe_out_the_known_one() {
        let dir = TempDir::new("fees");
        let store = Store::open(&dir.db()).unwrap();
        let series = "btc-updown-5m";
        let fee = |series: &str, start: i64| {
            let round = store.round(series, start).unwrap().unwrap();
            (round.fee_bps, round.fee_known)
        };
        let unknown = |start: i64, market_id: i64| RoundInfo { fee_bps: None, ..info(start, market_id) };
        // 这个系列一次都不知道: 按 2% 估, 标着估的
        store.save_round(series, &unknown(1_796_286_000, 10)).unwrap();
        assert_eq!(fee(series, 1_796_286_000), (FALLBACK_FEE_BPS, false));
        // 接口给了就换成给的; 后来哪次又没给, 不盖掉
        store.save_round(series, &RoundInfo { fee_bps: Some(150), ..info(1_796_286_000, 10) }).unwrap();
        assert_eq!(fee(series, 1_796_286_000), (150, true));
        store.save_round(series, &unknown(1_796_286_000, 10)).unwrap();
        assert_eq!(fee(series, 1_796_286_000), (150, true));
        // 新的一轮没给: 按这个系列最近一次知道的估
        store.save_round(series, &unknown(1_796_286_300, 11)).unwrap();
        assert_eq!(fee(series, 1_796_286_300), (150, false));
        // 估的不算"知道的": 就算它更新、数也不一样, 下一轮还是按 150 估
        store.db.execute("UPDATE rounds SET fee_bps = 999 WHERE start = 1796286300", []).unwrap();
        store.save_round(series, &unknown(1_796_286_600, 12)).unwrap();
        assert_eq!(fee(series, 1_796_286_600), (150, false));
        // 明确给了 0 就是 0, 以后估的也按 0
        store.save_round(series, &RoundInfo { fee_bps: Some(0), ..info(1_796_286_900, 13) }).unwrap();
        assert_eq!(fee(series, 1_796_286_900), (0, true));
        store.save_round(series, &unknown(1_796_287_200, 14)).unwrap();
        assert_eq!(fee(series, 1_796_287_200), (0, false));
        // 别的系列各算各的
        store.save_round("eth-updown-5m", &unknown(1_796_287_200, 15)).unwrap();
        assert_eq!(fee("eth-updown-5m", 1_796_287_200), (FALLBACK_FEE_BPS, false));
        // 旧版本写的行这一列是空的: 当作接口给的
        store.db.execute("UPDATE rounds SET fee_known = NULL WHERE start = 1796286900", []).unwrap();
        assert_eq!(fee(series, 1_796_286_900), (0, true));
    }

    #[test]
    fn a_file_from_before_the_fee_column_opens_and_keeps_its_rounds() {
        let dir = TempDir::new("old-rounds");
        std::fs::create_dir_all(dir.db().parent().unwrap()).unwrap();
        {
            // 以前版本建的表: 没有 fee_known 这一列
            let db = Connection::open(dir.db()).unwrap();
            db.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE rounds (series TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, market_id INTEGER NOT NULL,
                     title TEXT, precision INTEGER NOT NULL, fee_bps INTEGER NOT NULL, status TEXT, start_price REAL, end_price REAL,
                     result TEXT, frames INTEGER, first_ms INTEGER, last_ms INTEGER, gap_ms INTEGER, PRIMARY KEY (series, start));
                 INSERT INTO rounds (series, start, end, market_id, precision, fee_bps) VALUES ('btc-updown-5m', 1796286900, 1796287200, 11, 2, 180);",
            )
            .unwrap();
            db.execute("INSERT INTO meta (key, value) VALUES ('schema', ?1)", [SCHEMA_VERSION.to_string()]).unwrap();
        }
        let store = Store::open(&dir.db()).unwrap();
        let old = store.round("btc-updown-5m", 1_796_286_900).unwrap().unwrap();
        assert_eq!((old.fee_bps, old.fee_known), (180, true));
        assert_eq!(store.meta("schema").unwrap(), Some(SCHEMA_VERSION.to_string()), "格式版本号不变, 旧版本还能打开");
        store.save_round("btc-updown-5m", &RoundInfo { fee_bps: None, ..info(1_796_287_200, 12) }).unwrap();
        assert_eq!(store.round("btc-updown-5m", 1_796_287_200).unwrap().map(|round| (round.fee_bps, round.fee_known)), Some((180, false)));
        drop(store);
        // 再打开(列已经有了)、别的连接已经加上了这一列, 都照常
        let again = Store::open(&dir.db()).unwrap();
        assert!(again.round("btc-updown-5m", 1_796_286_900).unwrap().is_some());
        again.add_fee_known().unwrap();
    }

    #[test]
    fn frames_come_back_as_books() {
        let dir = TempDir::new("frames");
        let store = Store::open(&dir.db()).unwrap();
        let round = info(1_796_286_900, 11);
        store.save_round("btc-updown-5m", &round).unwrap();
        let books = [
            book(&[(60, 500), (61, 300)], &[(63, 200)]),
            book(&[(60, 500)], &[(62, 100), (63, 200)]),
            book(&[(59, 5)], &[(61, 7)]),
        ];
        let base = round.start * 1000;
        // 开头有一帧接不上的增量帧(比如录制器重启前留下的半截)
        store.add_frame(11, base - 500, base - 600, &encode_frame(Some(&books[0]), &books[1])).unwrap();
        store.add_frame(11, base + 100, base + 50, &encode_frame(None, &books[0])).unwrap();
        store.add_frame(11, base + 1100, base + 1000, &encode_frame(Some(&books[0]), &books[1])).unwrap();
        store.add_frame(11, base + 2100, base + 2090, &encode_frame(Some(&books[1]), &books[2])).unwrap();
        store.add_frame(12, base + 100, base + 50, &encode_frame(None, &books[2])).unwrap();

        let snapshots = store.snapshots(11).unwrap();
        assert_eq!(snapshots.len(), 3);
        assert_eq!(snapshots.iter().map(|snap| snap.recv_ms - base).collect::<Vec<_>>(), vec![100, 1100, 2100]);
        assert_eq!(snapshots[1].upd_ms, base + 1000);
        for (snapshot, expected) in snapshots.iter().zip(&books) {
            assert_eq!(&snapshot.book, expected);
        }
        assert!(store.snapshots(99).unwrap().is_empty());
        assert_eq!(store.totals("btc-updown-5m", round.end).unwrap().last_frame_ms, Some(base + 2100));

        store.finish_round("btc-updown-5m", round.start).unwrap();
        let saved = store.round("btc-updown-5m", round.start).unwrap().unwrap();
        assert_eq!(saved.frames, Some(4));
        assert_eq!((saved.first_ms, saved.last_ms), (Some(base - 500), Some(base + 2100)));
        assert_eq!(saved.gap_ms, Some(300_000 - 2100));

        let totals = store.totals("btc-updown-5m", round.end).unwrap();
        assert_eq!((totals.rounds, totals.resolved, totals.frames), (1, 0, 4));
        assert_eq!(totals.last_frame_ms, Some(base + 2100));
        assert!(totals.file_bytes > 0);
    }

    const SERIES: &str = "btc-updown-5m";
    const T0: i64 = 1_796_286_900;

    /// 存一轮(第 `index` 个 5 分钟), 录 `frames` 帧(开盘后每秒一帧)。
    fn recorded(store: &Store, series: &str, index: i64, market_id: i64, frames: i64) -> RoundInfo {
        let round = info(T0 + index * 300, market_id);
        store.save_round(series, &round).unwrap();
        let key = encode_frame(None, &book(&[(60, 500)], &[(63, 200)]));
        for second in 0..frames {
            store.add_frame(market_id, round.start * 1000 + second * 1000 + 40, round.start * 1000 + second * 1000, &key).unwrap();
        }
        round
    }

    fn frames_of(store: &Store, market_id: i64) -> usize {
        store.frame_rows(market_id).unwrap().len()
    }

    #[test]
    fn totals_add_up_finished_rounds_and_count_only_the_open_ones() {
        let dir = TempDir::new("totals");
        let store = Store::open(&dir.db()).unwrap();
        let now = T0 + 10 * 300;
        // 三轮录完了(统计记在轮次上), 第 9 轮正在录, 第 10 轮马上要录(还没有帧); 另一个系列的不算
        for (index, market_id, frames) in [(0, 11, 5), (1, 12, 7), (2, 13, 3)] {
            let round = recorded(&store, SERIES, index, market_id, frames);
            store.finish_round(SERIES, round.start).unwrap();
        }
        let open = recorded(&store, SERIES, 9, 19, 4);
        recorded(&store, SERIES, 10, 20, 0);
        let other = recorded(&store, "eth-updown-5m", 9, 99, 6);
        store.finish_round("eth-updown-5m", other.start).unwrap();
        let totals = store.totals(SERIES, now).unwrap();
        assert_eq!((totals.rounds, totals.frames), (5, 5 + 7 + 3 + 4));
        assert_eq!(totals.last_frame_ms, Some(open.start * 1000 + 3040));
        assert_eq!((totals.first_start, totals.last_start), (Some(T0), Some(T0 + 3000)));
        // 和把所有的帧数一遍是一个结果
        let (count, newest): (i64, i64) = store
            .db
            .query_row("SELECT COUNT(*), MAX(recv_ms) FROM frames WHERE market_id < 90", [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!((totals.frames, totals.last_frame_ms), (count, Some(newest)));

        // 录完的轮次用的是记在轮次上的数, 不再去数它的帧(库大了以后数不起):
        // 把记着的数改掉, 概况跟着变 —— 说明没有去数那一轮的帧
        store.db.execute("UPDATE rounds SET frames = 500, last_ms = 9000000000000 WHERE market_id = 12", []).unwrap();
        let totals = store.totals(SERIES, now).unwrap();
        assert_eq!((totals.frames, totals.last_frame_ms), (5 + 500 + 3 + 4, Some(9_000_000_000_000)));

        // 什么也没有的时候
        let empty = store.totals("sol-updown-5m", now).unwrap();
        assert_eq!((empty.rounds, empty.frames, empty.last_frame_ms, empty.unresolved, empty.oldest_unresolved), (0, 0, None, 0, None));
    }

    #[test]
    fn a_round_recorded_again_after_a_restart_counts_as_open() {
        let dir = TempDir::new("reopen-round");
        let store = Store::open(&dir.db()).unwrap();
        // 录到一半停了: 退出时记了一次统计(3 帧)
        let round = recorded(&store, SERIES, 0, 11, 3);
        store.finish_round(SERIES, round.start).unwrap();
        // 重新启动, 接着录这一轮: 先把记着的统计清掉
        store.reopen_round(SERIES, round.start).unwrap();
        let saved = store.round(SERIES, round.start).unwrap().unwrap();
        assert_eq!((saved.frames, saved.first_ms, saved.last_ms, saved.gap_ms), (None, None, None, None));
        let key = encode_frame(None, &book(&[(61, 500)], &[(63, 200)]));
        store.add_frame(11, round.start * 1000 + 60_040, round.start * 1000 + 60_000, &key).unwrap();
        // 新录进来的帧算数(不清的话, 概况里看不到它, 页面会以为没在录)
        let totals = store.totals(SERIES, round.end).unwrap();
        assert_eq!((totals.frames, totals.last_frame_ms), (4, Some(round.start * 1000 + 60_040)));
        // 录完重新统计: 两次录的都在
        store.finish_round(SERIES, round.start).unwrap();
        assert_eq!(store.round(SERIES, round.start).unwrap().unwrap().frames, Some(4));
        // 别的轮次不受影响; 没有的轮次什么也不做
        let next = recorded(&store, SERIES, 1, 12, 2);
        store.finish_round(SERIES, next.start).unwrap();
        store.reopen_round(SERIES, round.start).unwrap();
        store.reopen_round(SERIES, 5).unwrap();
        assert_eq!(store.round(SERIES, next.start).unwrap().unwrap().frames, Some(2));
    }

    #[test]
    fn rounds_without_a_result_are_counted_once_they_are_overdue() {
        let dir = TempDir::new("overdue");
        let store = Store::open(&dir.db()).unwrap();
        let resolve = |index: i64, market_id: i64| {
            let mut round = info(T0 + index * 300, market_id);
            round.result = Some(RoundResult::Up);
            store.save_round(SERIES, &round).unwrap();
        };
        // 第 0 轮有结果; 第 1、2 轮录了、没有结果; 第 3 轮没有结果、帧已经清掉了; 第 4 轮没有结果、还没统计过(录制器被杀掉了)
        for (index, market_id) in [(0, 11), (1, 12), (2, 13), (3, 14)] {
            let round = recorded(&store, SERIES, index, market_id, 2);
            store.finish_round(SERIES, round.start).unwrap();
        }
        recorded(&store, SERIES, 4, 15, 2);
        resolve(0, 11);
        store.db.execute("DELETE FROM frames WHERE market_id = 14", []).unwrap();
        store.db.execute("UPDATE rounds SET frames = 0 WHERE market_id = 14", []).unwrap();
        recorded(&store, "eth-updown-5m", 1, 99, 2);
        let end = |index: i64| T0 + index * 300 + 300;

        // 收盘还不到 10 分钟的不算(结果本来就要过一会儿才有)
        let totals = store.totals(SERIES, end(1) + BACKLOG_AFTER_S - 1).unwrap();
        assert_eq!((totals.unresolved, totals.oldest_unresolved), (0, None));
        let totals = store.totals(SERIES, end(1) + BACKLOG_AFTER_S).unwrap();
        assert_eq!((totals.unresolved, totals.oldest_unresolved), (1, Some(T0 + 300)));
        // 都过了 10 分钟: 第 1、2、4 轮(帧已经清掉的第 3 轮不算; 有结果的不算; 别的系列的不算)
        let totals = store.totals(SERIES, end(4) + BACKLOG_AFTER_S).unwrap();
        assert_eq!((totals.rounds, totals.resolved, totals.unresolved, totals.oldest_unresolved), (5, 1, 3, Some(T0 + 300)));
        resolve(1, 12);
        let totals = store.totals(SERIES, end(4) + BACKLOG_AFTER_S).unwrap();
        assert_eq!((totals.unresolved, totals.oldest_unresolved), (2, Some(T0 + 600)));

        // 要慢慢补结果的那些: 开始时间在给定的范围里, 同样不算帧已经清掉的
        assert_eq!(store.backlog(SERIES, 0, i64::MAX).unwrap(), [T0 + 600, T0 + 1200]);
        assert_eq!(store.backlog(SERIES, T0 + 600, T0 + 1200).unwrap(), [T0 + 600]);
        assert_eq!(store.backlog(SERIES, T0 + 601, T0 + 1201).unwrap(), [T0 + 1200]);
        assert!(store.backlog(SERIES, T0 + 1201, i64::MAX).unwrap().is_empty());
        assert_eq!(store.backlog("eth-updown-5m", 0, i64::MAX).unwrap(), [T0 + 300]);

        // 第 2 轮也有了结果: 没结果的还剩第 3 轮(帧已经清掉了)和第 4 轮; 说"最早的"时说第 4 轮, 不说清掉了的第 3 轮
        resolve(2, 13);
        let totals = store.totals(SERIES, end(4) + BACKLOG_AFTER_S).unwrap();
        assert_eq!((totals.unresolved, totals.oldest_unresolved), (1, Some(T0 + 1200)));
    }

    #[test]
    fn stats_can_be_worked_out_without_writing() {
        let dir = TempDir::new("with-stats");
        let store = Store::open(&dir.db()).unwrap();
        // 第 0 轮统计过; 第 1 轮录制器被杀掉了(有帧, 没统计); 第 2 轮也没统计、一帧都没有; 第 3 轮还在录
        let done = recorded(&store, SERIES, 0, 11, 5);
        store.finish_round(SERIES, done.start).unwrap();
        let killed = recorded(&store, SERIES, 1, 12, 3);
        recorded(&store, SERIES, 2, 13, 0);
        let live = recorded(&store, SERIES, 3, 14, 2);
        let listed = store.rounds(SERIES, 0, i64::MAX).unwrap();
        let before = listed.clone();
        let filled = store.with_stats(listed, live.start + 30).unwrap();
        assert_eq!(filled[0], before[0]);
        assert_eq!((filled[1].frames, filled[1].first_ms, filled[1].last_ms), (Some(3), Some(killed.start * 1000 + 40), Some(killed.start * 1000 + 2040)));
        assert_eq!(filled[1].gap_ms, Some(300_000 - 2040));
        assert_eq!((filled[2].frames, filled[2].first_ms, filled[2].gap_ms), (Some(0), None, Some(300_000)));
        assert_eq!(filled[3], before[3], "还没收盘的不算, 它还在录");
        // 库里什么也没改
        assert_eq!(store.rounds(SERIES, 0, i64::MAX).unwrap(), before);
        // 和录制器下次启动时补记的是同样的数
        assert_eq!(store.finish_stale_rounds(SERIES, live.start + 30).unwrap(), 2);
        assert_eq!(store.rounds(SERIES, 0, i64::MAX).unwrap(), filled);
    }

    #[test]
    fn damaged_frames_are_reported() {
        let dir = TempDir::new("damaged");
        let store = Store::open(&dir.db()).unwrap();
        store.add_frame(11, 1000, 1000, &[1, 1, 60, 5, 0]).unwrap();
        store.add_frame(11, 2000, 2000, &[0, 9]).unwrap();
        let err = store.snapshots(11).unwrap_err();
        assert!(err.to_string().contains("录制数据损坏"), "{err}");
    }

    #[test]
    fn longest_gap_looks_only_at_the_live_window() {
        let (start, end) = (1_000_000, 1_300_000);
        assert_eq!(longest_gap_ms(&[], start, end), 300_000);
        // 开盘前的帧不算缺口; 开盘后 1 秒一帧
        let steady: Vec<i64> = (-5..=305).map(|second| start + second * 1000).collect();
        assert_eq!(longest_gap_ms(&steady, start, end), 1000);
        // 中途才开始录
        assert_eq!(longest_gap_ms(&[start + 120_000, start + 200_000, end + 500], start, end), 120_000);
        // 中间断了 40 秒
        assert_eq!(longest_gap_ms(&[start + 1000, start + 41_000, end - 1000], start, end), 258_000);
        let mut holey: Vec<i64> = (0..=300).map(|second| start + second * 1000).collect();
        holey.retain(|time| !(start + 100_000 < *time && *time < start + 140_000));
        assert_eq!(longest_gap_ms(&holey, start, end), 40_000);
        // 收盘前就停了
        assert_eq!(longest_gap_ms(&[start, start + 1000, start + 2000], start, end), 298_000);
        // 只有收盘后的帧
        assert_eq!(longest_gap_ms(&[end + 10], start, end), 300_000);
    }

    #[test]
    fn stale_rounds_get_their_stats_and_old_frames_can_be_pruned() {
        let dir = TempDir::new("prune");
        let store = Store::open(&dir.db()).unwrap();
        let key = encode_frame(None, &book(&[(60, 500)], &[(63, 200)]));
        for (index, market_id) in [(0, 11), (1, 12), (2, 13)] {
            let round = info(1_796_286_900 + index * 300, market_id);
            store.save_round("btc-updown-5m", &round).unwrap();
            store.add_frame(market_id, round.start * 1000 + 5, round.start * 1000, &key).unwrap();
        }
        assert_eq!(store.finish_stale_rounds("btc-updown-5m", 1_796_286_900 + 601).unwrap(), 2);
        assert_eq!(store.finish_stale_rounds("btc-updown-5m", 1_796_286_900 + 601).unwrap(), 0);
        assert_eq!(store.round("btc-updown-5m", 1_796_286_900).unwrap().unwrap().frames, Some(1));
        assert_eq!(store.round("btc-updown-5m", 1_796_286_900 + 600).unwrap().unwrap().frames, None);

        assert_eq!(store.prune_frames("btc-updown-5m", 1_796_286_900 + 300, 10).unwrap(), Pruned { rounds: 1, frames: 1, more: false });
        assert!(store.snapshots(11).unwrap().is_empty());
        assert_eq!(store.snapshots(12).unwrap().len(), 1);
        let pruned = store.round("btc-updown-5m", 1_796_286_900).unwrap().unwrap();
        assert_eq!((pruned.frames, pruned.gap_ms), (Some(0), None));
        assert_eq!(store.prune_frames("btc-updown-5m", 1_796_286_900 + 300, 10).unwrap(), Pruned::default());
    }

    #[test]
    fn pruning_goes_in_batches_from_the_oldest() {
        let dir = TempDir::new("prune-batches");
        let store = Store::open(&dir.db()).unwrap();
        // 7 轮, 各录 3 帧; 前 5 轮过期了。另一个系列里同样早的一轮不该被动到
        for index in 0..7 {
            let round = recorded(&store, SERIES, index, 11 + index, 3);
            store.finish_round(SERIES, round.start).unwrap();
        }
        recorded(&store, "eth-updown-5m", 0, 99, 3);
        let before = T0 + 5 * 300;
        let left = |store: &Store| (0..7).map(|index| frames_of(store, 11 + index)).collect::<Vec<_>>();

        assert_eq!(store.prune_frames(SERIES, before, 2).unwrap(), Pruned { rounds: 2, frames: 6, more: true });
        assert_eq!(left(&store), [0, 0, 3, 3, 3, 3, 3]);
        assert_eq!(store.prune_frames(SERIES, before, 2).unwrap(), Pruned { rounds: 2, frames: 6, more: true });
        assert_eq!(store.prune_frames(SERIES, before, 2).unwrap(), Pruned { rounds: 1, frames: 3, more: false });
        assert_eq!(left(&store), [0, 0, 0, 0, 0, 3, 3]);
        assert_eq!(store.prune_frames(SERIES, before, 2).unwrap(), Pruned::default());
        // 正好装满一批、后面没有了: 不说"还有"
        let exact = recorded(&store, SERIES, -1, 9, 2);
        store.finish_round(SERIES, exact.start).unwrap();
        assert_eq!(store.prune_frames(SERIES, before, 1).unwrap(), Pruned { rounds: 1, frames: 2, more: false });

        // 清掉的轮次: 轮次本身和结果都在, 统计归零; 没过期的原样; 别的系列的原样
        let rounds = store.rounds(SERIES, 0, i64::MAX).unwrap();
        assert_eq!(rounds.len(), 8);
        assert!(rounds[..6].iter().all(|round| (round.frames, round.first_ms, round.last_ms, round.gap_ms) == (Some(0), None, None, None)));
        assert!(rounds[6..].iter().all(|round| round.frames == Some(3) && round.gap_ms.is_some()));
        assert_eq!(frames_of(&store, 99), 3);
        assert_eq!(store.totals(SERIES, T0).unwrap().frames, 6);
    }

    #[test]
    fn frames_can_be_held_back_while_everything_else_goes_on() {
        let dir = TempDir::new("hold");
        let store = Store::open(&dir.db()).unwrap();
        let mut round = recorded(&store, SERIES, 0, 11, 2);
        let key = encode_frame(None, &book(&[(60, 500)], &[(63, 200)]));
        assert!(!store.holding());
        assert!(store.add_frame(11, round.start * 1000 + 5000, round.start * 1000 + 4990, &key).unwrap());

        // 空间不够了: 新的帧不收(不算出错, 只是说一声"没存"), 已经存下的原样
        store.hold_frames(true);
        assert!(store.holding());
        assert!(!store.add_frame(11, round.start * 1000 + 6000, round.start * 1000 + 5990, &key).unwrap());
        assert_eq!(frames_of(&store, 11), 3);
        // 轮次的信息、结算结果、统计、清理旧数据都照常
        round.result = Some(RoundResult::Up);
        store.save_round(SERIES, &round).unwrap();
        store.save_round(SERIES, &info(T0 + 300, 12)).unwrap();
        store.finish_round(SERIES, round.start).unwrap();
        let saved = store.round(SERIES, round.start).unwrap().unwrap();
        assert_eq!((saved.result, saved.frames), (Some(RoundResult::Up), Some(3)));
        assert_eq!(store.prune_frames(SERIES, T0 + 300, 10).unwrap(), Pruned { rounds: 1, frames: 3, more: false });

        // 有空间了: 接着存
        store.hold_frames(false);
        assert!(!store.holding());
        assert!(store.add_frame(12, (T0 + 300) * 1000 + 40, (T0 + 300) * 1000, &key).unwrap());
        assert_eq!(frames_of(&store, 12), 1);
        // 这个开关只在这一次打开里有效: 重新打开就是放开的
        store.hold_frames(true);
        assert!(!Store::open(&dir.db()).unwrap().holding());
    }

    #[test]
    fn room_freed_inside_the_file_is_counted() {
        let dir = TempDir::new("spare");
        let store = Store::open(&dir.db()).unwrap();
        assert_eq!(store.spare_bytes().unwrap(), 0);
        // 录 40 轮, 每轮 100 帧、每帧 2 KB(一共 8 MB 左右), 再把前 30 轮清掉
        let big = vec![7u8; 2048];
        for index in 0..40 {
            let round = info(T0 + index * 300, 100 + index);
            store.save_round(SERIES, &round).unwrap();
            for second in 0..100 {
                store.add_frame(100 + index, round.start * 1000 + second * 1000, 0, &big).unwrap();
            }
            store.finish_round(SERIES, round.start).unwrap();
        }
        let before = store.spare_bytes().unwrap();
        assert!(before < 100 * 1024, "还没删过东西, 文件里几乎没有空着的: {before}");
        let size = |store: &Store| std::fs::metadata(store.path()).unwrap().len();
        // 先把预写日志里的内容落到库文件里, 文件的大小才是真的
        store.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        let full = size(&store);
        assert!(full > 8 * 1024 * 1024, "{full}");
        while store.prune_frames(SERIES, T0 + 30 * 300, 12).unwrap().more {}
        store.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        // 文件没有变小, 但腾出来的那 30 轮(约 6 MB)算作还能写的地方
        assert_eq!(size(&store), full);
        let spare = store.spare_bytes().unwrap();
        assert!(spare > 5 * 1024 * 1024 && spare < full, "{spare} / {full}");
        // 连同盘上剩的一起: 盘的大小读得出来, 库里空着的照数算进去
        let space = store.space().expect("临时目录所在的盘读得出来");
        assert_eq!(space.spare, spare);
        assert!(space.total > 0 && space.free <= space.total && space.room() >= space.free + spare.min(1));
        // 新存的帧先用腾出来的地方: 再录 20 轮(约 4 MB), 文件不变大, 空着的变少
        for index in 40..60 {
            let round = info(T0 + index * 300, 100 + index);
            store.save_round(SERIES, &round).unwrap();
            for second in 0..100 {
                store.add_frame(100 + index, round.start * 1000 + second * 1000, 0, &big).unwrap();
            }
        }
        store.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        assert_eq!(size(&store), full);
        let left = store.spare_bytes().unwrap();
        assert!(left < spare - 3 * 1024 * 1024, "{left} / {spare}");
    }

    #[test]
    fn a_failed_prune_changes_nothing_and_half_done_rounds_are_healed() {
        let dir = TempDir::new("prune-atomic");
        let store = Store::open(&dir.db()).unwrap();
        for index in 0..3 {
            let round = recorded(&store, SERIES, index, 11 + index, 4);
            store.finish_round(SERIES, round.start).unwrap();
        }
        let before = T0 + 3 * 300;
        let saved = store.rounds(SERIES, 0, i64::MAX).unwrap();

        // 删帧之后、改统计的时候出了错(这里让改统计的那一句必定失败): 这一批整个不算数, 帧一帧都没少
        store.db.execute_batch("CREATE TRIGGER broken BEFORE UPDATE ON rounds BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END").unwrap();
        let err = store.prune_frames(SERIES, before, 10).unwrap_err();
        assert!(err.to_string().contains("disk I/O error"), "{err}");
        assert_eq!((0..3).map(|index| frames_of(&store, 11 + index)).collect::<Vec<_>>(), [4, 4, 4]);
        assert_eq!(store.rounds(SERIES, 0, i64::MAX).unwrap(), saved);
        // 重新打开也一样(没有留下半截的事务)
        drop(store);
        let store = Store::open(&dir.db()).unwrap();
        assert_eq!((0..3).map(|index| frames_of(&store, 11 + index)).collect::<Vec<_>>(), [4, 4, 4]);
        assert_eq!(store.rounds(SERIES, 0, i64::MAX).unwrap(), saved);
        store.db.execute_batch("DROP TRIGGER broken").unwrap();

        // 旧版本是先删帧、再另外改统计的: 中间断掉的话, 会留下"帧没了、统计还写着有"的轮次, 而且下一次删不到东西就不改统计。
        // 造一个这样的轮次: 现在的清理看的是统计, 会把它改对
        store.db.execute("DELETE FROM frames WHERE market_id = 11", []).unwrap();
        assert_eq!(store.round(SERIES, T0).unwrap().unwrap().frames, Some(4));
        assert_eq!(store.prune_frames(SERIES, T0 + 300, 10).unwrap(), Pruned { rounds: 1, frames: 0, more: false });
        let healed = store.round(SERIES, T0).unwrap().unwrap();
        assert_eq!((healed.frames, healed.first_ms, healed.last_ms, healed.gap_ms), (Some(0), None, None, None));
        // 还没统计过的过期轮次(录制器被杀掉留下的)也照样清
        store.db.execute("UPDATE rounds SET frames = NULL WHERE market_id = 12", []).unwrap();
        assert_eq!(store.prune_frames(SERIES, before, 10).unwrap(), Pruned { rounds: 2, frames: 8, more: false });
        assert_eq!(store.totals(SERIES, T0).unwrap().frames, 0);
    }

    #[test]
    fn reopening_keeps_the_data_and_newer_formats_are_refused() {
        let dir = TempDir::new("reopen");
        {
            let store = Store::open(&dir.db()).unwrap();
            store.save_round("btc-updown-5m", &info(1_796_286_900, 11)).unwrap();
            store.set_meta("note", "hello").unwrap();
        }
        let store = Store::open(&dir.db()).unwrap();
        assert!(store.round("btc-updown-5m", 1_796_286_900).unwrap().is_some());
        assert_eq!(store.meta("note").unwrap().as_deref(), Some("hello"));
        assert_eq!(store.meta("missing").unwrap(), None);
        store.set_meta("schema", "99").unwrap();
        drop(store);
        let err = Store::open(&dir.db()).err().unwrap();
        assert!(err.to_string().contains("请升级"), "{err}");
    }
}
