//! 录下来的数据放在一个 SQLite 文件里: 每轮一行, 订单簿每帧一行。

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::api::{RoundInfo, RoundResult};
use crate::book::{apply_frame, Book, FrameError};

pub const DB_FILE: &str = "predict_book.sqlite3";
const SCHEMA_VERSION: i64 = 1;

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
}

pub struct Store {
    db: Connection,
    path: std::path::PathBuf,
}

const ROUND_COLUMNS: &str = "series, start, end, market_id, title, precision, fee_bps, status, \
                             start_price, end_price, result, frames, first_ms, last_ms, gap_ms";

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
        let store = Store { db, path: path.to_path_buf() };
        match store.meta("schema")?.and_then(|text| text.parse::<i64>().ok()) {
            None => store.set_meta("schema", &SCHEMA_VERSION.to_string())?,
            Some(found) if found > SCHEMA_VERSION => {
                return Err(StoreError(format!(
                    "{} 是更新版本的程序写的(格式 {found}), 这个版本读不了, 请升级 predict-book",
                    path.display()
                )));
            }
            Some(_) => {}
        }
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 记下(或更新)一轮的信息。已经有的结算结果、价格不会被空值盖掉。
    pub fn save_round(&self, series: &str, info: &RoundInfo) -> Result<()> {
        self.db.execute(
            "INSERT INTO rounds (series, start, end, market_id, title, precision, fee_bps, status, start_price, end_price, result)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (series, start) DO UPDATE SET
                 end = excluded.end,
                 market_id = excluded.market_id,
                 title = excluded.title,
                 precision = excluded.precision,
                 fee_bps = excluded.fee_bps,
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
                info.fee_bps as i64,
                info.status,
                info.start_price,
                info.end_price,
                info.result.map(RoundResult::code),
            ],
        )?;
        Ok(())
    }

    /// 存一帧。同一个市场的 recv_ms 必须递增。
    pub fn add_frame(&self, market_id: i64, recv_ms: i64, upd_ms: i64, data: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO frames (market_id, recv_ms, upd_ms, data) VALUES (?1, ?2, ?3, ?4)",
            params![market_id, recv_ms, upd_ms, data],
        )?;
        Ok(())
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

    /// 某个市场的所有帧(未解码), 从早到晚。
    pub fn frame_rows(&self, market_id: i64) -> Result<Vec<FrameRow>> {
        let mut statement =
            self.db.prepare("SELECT recv_ms, upd_ms, data FROM frames WHERE market_id = ?1 ORDER BY recv_ms")?;
        let rows = statement.query_map([market_id], |row| {
            Ok(FrameRow { recv_ms: row.get(0)?, upd_ms: row.get(1)?, data: row.get(2)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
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

    /// 一轮录完之后, 把帧数、起止时间、最长缺口记到这一轮上。
    pub fn finish_round(&self, series: &str, start: i64) -> Result<()> {
        let Some(round) = self.round(series, start)? else {
            return Ok(());
        };
        let mut statement = self.db.prepare("SELECT recv_ms FROM frames WHERE market_id = ?1 ORDER BY recv_ms")?;
        let times = statement.query_map([round.market_id], |row| row.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        let gap = longest_gap_ms(&times, round.start * 1000, round.end * 1000);
        self.db.execute(
            "UPDATE rounds SET frames = ?1, first_ms = ?2, last_ms = ?3, gap_ms = ?4 WHERE series = ?5 AND start = ?6",
            params![times.len() as i64, times.first(), times.last(), gap, series, start],
        )?;
        Ok(())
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

    pub fn totals(&self, series: &str) -> Result<Totals> {
        let (rounds, resolved, first_start, last_start): (i64, i64, Option<i64>, Option<i64>) = self.db.query_row(
            "SELECT COUNT(*), COUNT(result), MIN(start), MAX(start) FROM rounds WHERE series = ?1",
            [series],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let (frames, last_frame_ms): (i64, Option<i64>) = self.db.query_row(
            "SELECT COUNT(*), MAX(recv_ms) FROM frames WHERE market_id IN (SELECT market_id FROM rounds WHERE series = ?1)",
            [series],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut file_bytes = 0;
        for suffix in ["", "-wal"] {
            let mut name = self.path.as_os_str().to_owned();
            name.push(suffix);
            file_bytes += std::fs::metadata(&name).map(|meta| meta.len()).unwrap_or(0);
        }
        Ok(Totals { rounds, resolved, frames, first_start, last_start, last_frame_ms, file_bytes })
    }

    /// 删掉开始时间早于 `before` 的轮次的订单簿帧(轮次本身和结算结果留着)。返回删了多少帧。
    pub fn prune_frames(&self, series: &str, before: i64) -> Result<usize> {
        let deleted = self.db.execute(
            "DELETE FROM frames WHERE market_id IN (SELECT market_id FROM rounds WHERE series = ?1 AND start < ?2)",
            params![series, before],
        )?;
        if deleted > 0 {
            self.db.execute(
                "UPDATE rounds SET frames = 0, first_ms = NULL, last_ms = NULL, gap_ms = NULL WHERE series = ?1 AND start < ?2",
                params![series, before],
            )?;
        }
        Ok(deleted)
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
            fee_bps: 200,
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
        assert_eq!(store.totals("btc-updown-5m").unwrap().last_frame_ms, Some(base + 2100));

        store.finish_round("btc-updown-5m", round.start).unwrap();
        let saved = store.round("btc-updown-5m", round.start).unwrap().unwrap();
        assert_eq!(saved.frames, Some(4));
        assert_eq!((saved.first_ms, saved.last_ms), (Some(base - 500), Some(base + 2100)));
        assert_eq!(saved.gap_ms, Some(300_000 - 2100));

        let totals = store.totals("btc-updown-5m").unwrap();
        assert_eq!((totals.rounds, totals.resolved, totals.frames), (1, 0, 4));
        assert_eq!(totals.last_frame_ms, Some(base + 2100));
        assert!(totals.file_bytes > 0);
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

        assert_eq!(store.prune_frames("btc-updown-5m", 1_796_286_900 + 300).unwrap(), 1);
        assert!(store.snapshots(11).unwrap().is_empty());
        assert_eq!(store.snapshots(12).unwrap().len(), 1);
        let pruned = store.round("btc-updown-5m", 1_796_286_900).unwrap().unwrap();
        assert_eq!((pruned.frames, pruned.gap_ms), (Some(0), None));
        assert_eq!(store.prune_frames("btc-updown-5m", 1_796_286_900 + 300).unwrap(), 0);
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
