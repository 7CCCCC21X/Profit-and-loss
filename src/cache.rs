//! 本地缓存(SQLite): 每一轮的结果存一行, 地址明细压缩后放在 data 里。
//!
//! 已经结算的轮次不会再变, 算完就存下来, 以后再看当天或昨天的排名都直接读缓存。
//! 表结构和存法与原先的 Python 版完全相同, 所以以前攒下来的缓存文件可以原样接着用。
//! 所有方法都加了锁, 多个线程可以共用同一个实例; 锁只在读写数据库的那一会儿拿着, 解压、解析都在锁外面做。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use jiff::civil::Date;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::{Map, Value};

use crate::error::{Error, Res};
use crate::py::{dumps, Json};
use crate::rounds::{RoundResult, RoundSignal, State, Stats, CACHE_VERSION, FIELDS, PAIR_VERSION};
use crate::space::Space;

/// 缓存文件的名字(放在数据目录里)
pub const DB_FILE: &str = "predict_rank.sqlite3";
/// 昵称缓存多久
pub const NAME_TTL: i64 = 7 * 86400;
/// 预写日志忙完以后收回到这个大小以内(字节)
const WAL_KEEP_BYTES: i64 = 32 * 1024 * 1024;
/// 清理过期缓存时, 一批最多删的对手方数据是轮次的这么多倍(一条只是一个地址在一轮里的, 很小)
const PAIRS_PER_ROUND: usize = 20;
/// WAL 只读连接池大小
const READ_POOL_SIZE: usize = 12;
/// 磁盘空间统计缓存时长
const SPACE_CACHE_TTL: Duration = Duration::from_secs(10);

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS rounds (
        series TEXT NOT NULL,
        start INTEGER NOT NULL,
        version INTEGER NOT NULL,
        state TEXT NOT NULL,
        market_id INTEGER,
        result TEXT NOT NULL,
        events INTEGER NOT NULL,
        accounts INTEGER NOT NULL,
        fetched_at INTEGER NOT NULL,
        data BLOB NOT NULL,
        meta TEXT NOT NULL DEFAULT '{}',
        PRIMARY KEY (series, start)
    );
    CREATE TABLE IF NOT EXISTS series_info (
        series TEXT PRIMARY KEY,
        interval INTEGER NOT NULL,
        offset INTEGER NOT NULL,
        rebate_bps INTEGER NOT NULL,
        fetched_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS names (
        address TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        fetched_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS days (
        series TEXT NOT NULL,
        first INTEGER NOT NULL,
        last INTEGER NOT NULL,
        signature TEXT NOT NULL,
        payload BLOB NOT NULL,
        PRIMARY KEY (series, first, last)
    );
    CREATE TABLE IF NOT EXISTS pairs (
        series TEXT NOT NULL,
        address TEXT NOT NULL,
        start INTEGER NOT NULL,
        version INTEGER NOT NULL,
        ok INTEGER NOT NULL,
        events INTEGER NOT NULL,
        fetched_at INTEGER NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (series, address, start)
    );
    -- 对手方数据是照着哪一份记录拉的(这个地址在这一轮的排行记录, 逗号隔开): 这一轮后来重拉过、记录变了, 这份对手方数据就作废。
    -- 单独一张表: 旧版本不认识它, 照样读写 pairs
    CREATE TABLE IF NOT EXISTS pair_basis (
        series TEXT NOT NULL,
        address TEXT NOT NULL,
        start INTEGER NOT NULL,
        basis TEXT NOT NULL,
        PRIMARY KEY (series, address, start)
    );
    -- 一个地址在一轮里按成交价位的账(和对手方数据同一次拉的, 每行见 LEVEL_FIELDS), 带着拉的时候照着的那份记录:
    -- 记录变了(这一轮后来重拉过)就作废。单独一张表: 旧版本不认识它, 照样读写 pairs
    CREATE TABLE IF NOT EXISTS pair_levels (
        series TEXT NOT NULL,
        address TEXT NOT NULL,
        start INTEGER NOT NULL,
        basis TEXT NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (series, address, start)
    );
    -- 一个地址在一轮里自己的每一笔(和对手方数据同一次拉的, 每行见 TRADE_FIELDS), 带着拉的时候照着的那份记录。
    -- 跟单实测要知道它先买后卖还是反手, 每轮的合计里没有。单独一张表: 旧版本不认识它, 照样读写 pairs
    CREATE TABLE IF NOT EXISTS pair_trades (
        series TEXT NOT NULL,
        address TEXT NOT NULL,
        start INTEGER NOT NULL,
        basis TEXT NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (series, address, start)
    );
    -- 刚收盘就拉下来、还要再核对一次的轮次(看板重启了也接着核对): 什么时候核对、拉的时候最新那笔成交、出错后又试了几次
    CREATE TABLE IF NOT EXISTS round_checks (
        series TEXT NOT NULL,
        start INTEGER NOT NULL,
        due REAL NOT NULL,
        newest TEXT,
        tries INTEGER NOT NULL,
        PRIMARY KEY (series, start)
    );
    CREATE TABLE IF NOT EXISTS api_users (
        address TEXT PRIMARY KEY,
        flag INTEGER NOT NULL,
        source TEXT NOT NULL,
        fetched_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS signed_out (
        token TEXT PRIMARY KEY,
        expires INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS accounts (
        address TEXT PRIMARY KEY,
        first_trade INTEGER,
        fetched_at INTEGER NOT NULL
    );
    -- accounts 里哪些第一笔成交是一直找到底(最早那一段一页装不下就接着往前找)查到的, 记着当时查到的时间。
    -- 单独一张表: 旧版本往 accounts 里写的时候不写列名, 加不了列
    CREATE TABLE IF NOT EXISTS first_trade_exact (
        address TEXT PRIMARY KEY,
        first_trade INTEGER NOT NULL
    );
    -- 一个地址在 Predict 上某一天(按看板时区)有没有成交: 已过去的日子存一次就不再问接口;
    -- 今天有成交的当天也不再问, 今天没成交的过一会儿再问。单独一张表, 旧版本不受影响
    CREATE TABLE IF NOT EXISTS account_activity (
        address TEXT NOT NULL,
        tz TEXT NOT NULL,
        day TEXT NOT NULL,
        active INTEGER NOT NULL,
        checked_at INTEGER NOT NULL,
        PRIMARY KEY (address, tz, day)
    );
    -- 每一轮各地址的异常检测细粒度信号(前 60s 低价主动买、<=30c 买入、吃单笔数等), 单独存表保持旧版本兼容
    CREATE TABLE IF NOT EXISTS anomaly_signals (
        series TEXT NOT NULL,
        start INTEGER NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (series, start)
    );
    -- 异常盈利报警记录与触发时完整数据快照(供回测、冷却与事后复盘)
    CREATE TABLE IF NOT EXISTS anomaly_alerts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        address TEXT NOT NULL,
        level INTEGER NOT NULL,
        rules TEXT NOT NULL,
        strategy TEXT NOT NULL,
        triggered_at INTEGER NOT NULL,
        window_pnl INTEGER NOT NULL,
        roi REAL,
        tg_sent INTEGER NOT NULL,
        snapshot TEXT NOT NULL
    );
    -- 异常钱包重点追踪名单(auto 自动加入 / pinned 永久关注 / ignored 忽略提醒)
    CREATE TABLE IF NOT EXISTS anomaly_watch (
        address TEXT PRIMARY KEY,
        status TEXT NOT NULL,
        first_alert_at INTEGER NOT NULL,
        last_alert_at INTEGER NOT NULL,
        last_level INTEGER NOT NULL,
        last_pnl INTEGER NOT NULL,
        last_strategy TEXT NOT NULL,
        last_rules TEXT NOT NULL,
        note TEXT NOT NULL DEFAULT ''
    );
    -- 按需缓存的异常/已查看钱包逐笔成交(含 txHash、精确撮合时间、单笔价格/份额/Maker-Taker)
    CREATE TABLE IF NOT EXISTS wallet_fills (
        address TEXT PRIMARY KEY,
        fetched_at INTEGER NOT NULL,
        from_ts INTEGER NOT NULL,
        data BLOB NOT NULL
    );
    -- 按需缓存的 BSC 链上外部 USDT 充提与转账流水(Etherscan V2, 已过滤交易所合约交互)
    CREATE TABLE IF NOT EXISTS wallet_funding (
        address TEXT PRIMARY KEY,
        fetched_at INTEGER NOT NULL,
        status TEXT NOT NULL,
        error TEXT NOT NULL DEFAULT '',
        scanned INTEGER NOT NULL DEFAULT 0,
        filtered INTEGER NOT NULL DEFAULT 0,
        data BLOB NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_rounds_series_ver_state_start
        ON rounds(series, version, state, start);
    CREATE INDEX IF NOT EXISTS idx_rounds_series_ver_start_stats
        ON rounds(series, version, start, state, fetched_at);
    CREATE INDEX IF NOT EXISTS idx_rounds_prune
        ON rounds(series, start, fetched_at);
    CREATE INDEX IF NOT EXISTS idx_pairs_prune
        ON pairs(series, start, fetched_at);
    CREATE INDEX IF NOT EXISTS idx_pair_basis_prune
        ON pair_basis(series, start, address);
    CREATE INDEX IF NOT EXISTS idx_pair_levels_prune
        ON pair_levels(series, start, address);
    CREATE INDEX IF NOT EXISTS idx_pair_trades_prune
        ON pair_trades(series, start, address);
    CREATE INDEX IF NOT EXISTS idx_api_users_source
        ON api_users(source, fetched_at);
    CREATE INDEX IF NOT EXISTS idx_anomaly_alerts_addr_time
        ON anomaly_alerts(address, triggered_at DESC);
    CREATE INDEX IF NOT EXISTS idx_anomaly_alerts_time
        ON anomaly_alerts(triggered_at DESC);
";

fn db_error(err: rusqlite::Error) -> Error {
    Error::usage(format!("缓存数据库出错: {err}"))
}

fn data_error(what: &str, err: impl std::fmt::Display) -> Error {
    Error::usage(format!("缓存里的{what}读不出来: {err}"))
}

/// 一轮的胜负方向(0 = Up, 1 = Down, 2 = 平局)。result 一列写着 Up / Down / 平局 的直接用(查询里这时也不读 meta ——
/// meta 存在几十 KB 的明细后面, 读它要把明细整块翻过去, 以前看几十天的胜负要读几百 MB); 别的写法再看 meta 里的 win。
fn parse_win_cell(result: &str, win_val: &rusqlite::types::Value, raw_meta: Option<&str>) -> Option<i64> {
    match result {
        "Up" => return Some(0),
        "Down" => return Some(1),
        "平局" => return Some(2),
        _ => {}
    }
    let from_json = match win_val {
        rusqlite::types::Value::Integer(n) if (0..=2).contains(n) => Some(*n),
        rusqlite::types::Value::Real(x) if x.is_finite() => {
            let n = *x as i64;
            ((*x - n as f64).abs() < 1e-9 && (0..=2).contains(&n)).then_some(n)
        }
        _ => None,
    };
    if from_json.is_some() {
        return from_json;
    }
    if let Some(text) = raw_meta {
        if let Ok(meta) = parse_meta(text) {
            if let Some(n) = meta.get("win").and_then(|v| v.as_i64()).filter(|n| (0..=2).contains(n)) {
                return Some(n);
            }
        }
    }
    if result == "平局" || result.eq_ignore_ascii_case("tie") {
        Some(2)
    } else {
        None
    }
}

/// 已缓存的一轮, 明细还没解开。
#[derive(Clone, Debug, PartialEq)]
pub struct RawRound {
    pub start: i64,
    /// settled / missing
    pub state: String,
    pub market_id: Option<i64>,
    pub result: String,
    pub events: i64,
    pub accounts: i64,
    /// 这一轮本身的信息(JSON 文本)
    pub meta: String,
    /// 压缩的地址明细; 查询时说了不要明细就是 `None`
    pub data: Option<Vec<u8>>,
}

impl RawRound {
    pub fn state(&self) -> State {
        // 不认识的状态当作"还没结算": 既不计入排名, 也不算不存在
        State::parse(&self.state).unwrap_or(State::Open)
    }

    pub fn meta(&self) -> Res<Map<String, Value>> {
        parse_meta(&self.meta)
    }

    /// 解开成完整的一轮。
    pub fn decode(&self, series: &str) -> Res<RoundResult> {
        Ok(RoundResult {
            series: series.to_string(),
            start: self.start,
            state: self.state(),
            market_id: self.market_id,
            result: self.result.clone(),
            events: self.events,
            stats: decode_stats(self.data.as_deref())?,
            meta: self.meta()?,
        })
    }
}

/// 读一轮的 meta。Python 的 json 模块会把"不是数"写成 NaN / Infinity, 标准 JSON 里没有这两个词, 遇到就当作 null。
pub fn parse_meta(text: &str) -> Res<Map<String, Value>> {
    let parsed = serde_json::from_str::<Value>(text).or_else(|err| {
        let mut patched = String::with_capacity(text.len());
        let (mut in_string, mut escaped) = (false, false);
        let mut rest = text;
        while let Some(ch) = rest.chars().next() {
            if in_string {
                in_string = escaped || ch != '"';
                escaped = !escaped && ch == '\\';
            } else if ch == '"' {
                in_string = true;
            } else if let Some(word) = ["-Infinity", "Infinity", "NaN"].into_iter().find(|word| rest.starts_with(word)) {
                patched.push_str("null");
                rest = &rest[word.len()..];
                continue;
            }
            patched.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
        serde_json::from_str::<Value>(&patched).map_err(|_| err)
    });
    match parsed {
        Ok(Value::Object(meta)) => Ok(meta),
        Ok(_) => Ok(Map::new()),
        Err(err) => Err(data_error("轮次信息", err)),
    }
}

fn compress(text: &str) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::with_capacity(text.len() / 3 + 16), flate2::Compression::new(6));
    let _ = encoder.write_all(text.as_bytes());
    encoder.finish().unwrap_or_default()
}

fn decompress(blob: &[u8]) -> Res<Vec<u8>> {
    let mut raw = Vec::with_capacity(blob.len() * 4);
    flate2::read::ZlibDecoder::new(blob).read_to_end(&mut raw).map_err(|err| data_error("明细", err))?;
    Ok(raw)
}

/// `{"地址":[数, 数, ...], ...}` 写成一行(和 Python 的 `json.dumps(stats, separators=(",", ":"))` 一样)。
pub(crate) fn stats_json(stats: &Stats) -> String {
    let mut text = String::with_capacity(stats.len() * 160 + 2);
    text.push('{');
    for (position, (address, values)) in stats.iter().enumerate() {
        if position > 0 {
            text.push(',');
        }
        text.push_str(&dumps(&Value::from(address.as_str()), Json::COMPACT_ASCII));
        text.push_str(":[");
        for (index, value) in values.iter().enumerate() {
            if index > 0 {
                text.push(',');
            }
            let _ = write!(text, "{value}");
        }
        text.push(']');
    }
    text.push('}');
    text
}

/// 地址明细 -> 存进缓存的那一块压缩数据。
pub fn encode_stats(stats: &Stats) -> Vec<u8> {
    compress(&stats_json(stats))
}

/// 缓存里的一块压缩数据 -> 地址明细(排行榜的每条记录不足 FIELDS 那么多项时补 0)。
pub fn decode_stats(blob: Option<&[u8]>) -> Res<Stats> {
    let Some(blob) = blob.filter(|blob| !blob.is_empty()) else {
        return Ok(Stats::new());
    };
    let mut stats: Stats = serde_json::from_slice(&decompress(blob)?).map_err(|err| data_error("明细", err))?;
    for values in stats.values_mut() {
        if values.len() < FIELDS.len() {
            values.resize(FIELDS.len(), 0);
        }
    }
    Ok(stats)
}

fn parse_i64_array(slice: &[u8]) -> Option<Vec<i64>> {
    let inner = slice.strip_prefix(b"[")?.strip_suffix(b"]")?;
    let mut out = Vec::with_capacity(FIELDS.len());
    let mut i = 0;
    let len = inner.len();
    while i < len {
        while i < len && inner[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let neg = if inner[i] == b'-' {
            i += 1;
            true
        } else {
            false
        };
        let start = i;
        let mut acc: i128 = 0;
        while i < len && inner[i].is_ascii_digit() {
            acc = acc * 10 + (inner[i] - b'0') as i128;
            if acc > (i64::MAX as i128) + 1 {
                return None;
            }
            i += 1;
        }
        if i == start {
            return None;
        }
        let val = if neg { (-acc).try_into().ok()? } else { acc.try_into().ok()? };
        out.push(val);
        while i < len && inner[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len {
            if inner[i] != b',' {
                return None;
            }
            i += 1;
        }
    }
    Some(out)
}

/// 从一轮的压缩明细里只取这些地址的记录, 返回 小写地址 -> 记录(这一轮没有成交的地址不在结果里)。
///
/// 比整轮解析快得多: 解压后原地转小写, 直接在字节串里找每个地址的键并用快速整型解析。
pub fn find_records<A: AsRef<str>>(blob: &[u8], addresses: &[A]) -> Res<IndexMap<String, Vec<i64>>> {
    let mut raw = decompress(blob)?;
    raw.make_ascii_lowercase();
    let mut found = IndexMap::new();
    let mut needle = Vec::with_capacity(48);
    for address in addresses {
        let key = address.as_ref().to_lowercase();
        needle.clear();
        needle.push(b'"');
        needle.extend(key.bytes().filter(u8::is_ascii));
        needle.extend_from_slice(b"\":[");
        let Some(position) = memchr::memmem::find(&raw, &needle) else {
            continue;
        };
        let begin = position + needle.len() - 1;
        let end = memchr::memchr(b']', &raw[begin..]).ok_or_else(|| data_error("明细", "记录没有结尾"))? + begin;
        let slice = &raw[begin..=end];
        let mut values = match parse_i64_array(slice) {
            Some(values) => values,
            None => serde_json::from_slice::<Vec<i64>>(slice).map_err(|err| data_error("明细", err))?,
        };
        if values.len() < FIELDS.len() {
            values.resize(FIELDS.len(), 0); // 和 decode_stats 一样: 更早的版本存的记录字段少, 补 0
        }
        found.insert(key, values);
    }
    Ok(found)
}

/// 从一轮的压缩明细里只取某个地址的那条记录(不区分大小写), 没有则返回 `None`。
#[cfg(test)]
pub fn find_record(blob: &[u8], address: &str) -> Res<Option<Vec<i64>>> {
    Ok(find_records(blob, &[address])?.swap_remove(&address.to_lowercase()))
}

struct ReadPool {
    conns: Mutex<Vec<Connection>>,
    ready: Condvar,
}

struct CheckedOut<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
}

impl Drop for CheckedOut<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool.conns.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(conn);
            self.pool.ready.notify_one();
        }
    }
}

impl ReadPool {
    fn open(path: &Path) -> Res<ReadPool> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut conns = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let conn = Connection::open_with_flags(path, flags).map_err(db_error)?;
            conn.busy_timeout(Duration::from_secs(5)).map_err(db_error)?;
            conn.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -8000; PRAGMA temp_store = MEMORY;")
                .map_err(db_error)?;
            conns.push(conn);
        }
        Ok(ReadPool { conns: Mutex::new(conns), ready: Condvar::new() })
    }

    fn checkout(&self) -> CheckedOut<'_> {
        let mut conns = self.conns.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(conn) = conns.pop() {
                return CheckedOut { pool: self, conn: Some(conn) };
            }
            conns = self.ready.wait(conns).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

pub struct Cache {
    db: Mutex<Connection>,
    readers: Option<ReadPool>,
    /// 缓存文件所在的目录(看磁盘还剩多少用); 只在内存里的是 `None`
    folder: Option<PathBuf>,
    space_cache: Mutex<Option<(Instant, Option<Space>)>>,
    flags_version: AtomicU64,
    rounds_version: AtomicU64,
    all_rounds_version: AtomicU64,
    /// 异常报警表写入版本号(钱包研究的结果缓存用)
    alerts_version: AtomicU64,
    accounts_version: AtomicU64,
    series_versions: Mutex<HashMap<String, u64>>,
}

/// 一个地址在一些轮次里存着的对手方数据: 开始时间 -> (和记录对得上吗, 对手 -> 数值, 拉的时候照着的记录)。
pub type PairRows = IndexMap<i64, (bool, Stats, Option<String>)>;
/// 开始时间 -> (拉的时候照着的那份记录, 按价位的账: 每行见 LEVEL_FIELDS)
pub type LevelRows = IndexMap<i64, (String, Vec<Vec<i64>>)>;

/// 一轮要再核对: (开始时间, 什么时候核对, 拉的时候最新那笔成交, 出错后又试了几次)。
pub type RoundCheck = (i64, f64, Option<String>, u32);

/// 缓存里一个地址的第一笔成交。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FirstTrade {
    /// 第一笔成交的时间(Unix 毫秒); 查过但一笔成交都没有的是 None
    pub first: Option<i64>,
    /// 什么时候查的(Unix 秒)
    pub checked: i64,
    /// 是一直找到底查到的。以前的版本在最早那一小时里成交很多(一页装不下)时, 报的可能比真正的第一笔晚(不到一小时)
    pub exact: bool,
}

/// 清理一批过期缓存的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pruned {
    /// 删了几轮
    pub rounds: usize,
    /// 删了几条对手方数据(某个地址在某一轮的)
    pub pairs: usize,
    /// 删了几天的汇总
    pub days: usize,
    /// 还有没删完的(下一批接着删)
    pub more: bool,
}

impl Pruned {
    pub fn add(&mut self, other: Pruned) {
        self.rounds += other.rounds;
        self.pairs += other.pairs;
        self.days += other.days;
        self.more = other.more;
    }
}

impl Cache {
    /// 打开(没有就新建)缓存文件; 上级目录不存在时一并建好。
    pub fn open(path: &Path) -> Res<Cache> {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|err| Error::usage(format!("建不了缓存目录 {}: {err}", parent.display())))?;
        }
        let db = Connection::open(path).map_err(|err| Error::usage(format!("打不开缓存 {}: {err}", path.display())))?;
        let folder = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        Cache::prepare(db, Some(folder), Some(path))
    }

    /// 只放在内存里的缓存(测试用)。
    #[cfg(test)]
    pub fn memory() -> Res<Cache> {
        Cache::prepare(Connection::open_in_memory().map_err(db_error)?, None, None)
    }

    fn prepare(db: Connection, folder: Option<PathBuf>, path: Option<&Path>) -> Res<Cache> {
        db.busy_timeout(Duration::from_secs(5)).map_err(db_error)?;
        // 预写日志: 写的时候, 别的线程、别的进程(比如同时跑着的 predict rank)照样能读, 不用等。
        // 改不了(比如文件在只读的目录里)就照旧用原来的方式, 不影响别的。
        // synchronous 保持默认(FULL): 每次写完都落盘 —— 退出登录作废的凭证也记在这里, 不能因为断电就丢
        let _ = db.pragma_update(None, "journal_mode", "WAL");
        let _ = db.pragma_update(None, "journal_size_limit", WAL_KEEP_BYTES);
        let _ = db.pragma_update(None, "cache_size", -32000i64);
        let _ = db.pragma_update(None, "temp_store", "MEMORY");
        let columns: Vec<String> = db
            .prepare("PRAGMA table_info(rounds)")
            .and_then(|mut query| query.query_map([], |row| row.get::<_, String>(1))?.collect())
            .map_err(db_error)?;
        if !columns.is_empty() && !columns.iter().any(|column| column == "meta") {
            // 早期版本的表, 里面的数据新代码都用不了
            db.execute("DROP TABLE rounds", []).map_err(db_error)?;
        }
        db.execute_batch(SCHEMA).map_err(db_error)?;
        // 旧版本算出来的轮次缺少现在要用的字段, 读不了, 留着只占地方; 用到时会重新拉取
        db.execute("DELETE FROM rounds WHERE version <> ?", [CACHE_VERSION]).map_err(db_error)?;
        let mode: String = db.query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap_or_default();
        let readers = match path {
            Some(path) if mode.eq_ignore_ascii_case("wal") => Some(ReadPool::open(path)?),
            _ => None,
        };
        Ok(Cache {
            db: Mutex::new(db),
            readers,
            folder,
            space_cache: Mutex::default(),
            flags_version: AtomicU64::new(0),
            rounds_version: AtomicU64::new(1),
            all_rounds_version: AtomicU64::new(1),
            accounts_version: AtomicU64::new(1),
            alerts_version: AtomicU64::new(1),
            series_versions: Mutex::new(HashMap::new()),
        })
    }

    pub fn flags_version(&self) -> u64 {
        self.flags_version.load(Ordering::Acquire)
    }

    /// 轮次表或异常信号表写入版本号(任意本进程写入递增), 供异常监控做零查询快速跳过。
    pub fn rounds_version(&self) -> u64 {
        self.rounds_version.load(Ordering::Acquire)
    }

    /// 单个系列的写入版本号(至少不小于全表版本号)。
    pub fn series_version(&self, series: &str) -> u64 {
        let global = self.all_rounds_version.load(Ordering::Acquire);
        let guard = self.series_versions.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(series).copied().unwrap_or(0).max(global)
    }

    /// 异常报警表写入版本号(每存一条报警加一)。
    pub fn alerts_version(&self) -> u64 {
        self.alerts_version.load(Ordering::Acquire)
    }

    /// `accounts`(首次交易时间)表写入版本号。
    pub fn accounts_version(&self) -> u64 {
        self.accounts_version.load(Ordering::Acquire)
    }

    fn bump_rounds(&self, series: Option<&str>) {
        let next = self.rounds_version.fetch_add(1, Ordering::Release) + 1;
        match series {
            Some(s) => {
                let mut guard = self.series_versions.lock().unwrap_or_else(|p| p.into_inner());
                guard.insert(s.to_string(), next);
            }
            None => {
                self.all_rounds_version.store(next, Ordering::Release);
            }
        }
    }

    fn with_reader<T>(&self, read: impl FnOnce(&Connection) -> Res<T>) -> Res<T> {
        match &self.readers {
            Some(pool) => {
                let checked = pool.checkout();
                let conn = checked.conn.as_ref().expect("checked out connection");
                read(conn)
            }
            None => {
                let db = self.db();
                read(&db)
            }
        }
    }

    fn invalidate_space(&self) {
        *self.space_cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// 缓存文件里空着、可以直接再用的字节数(删掉的数据腾出来的; 文件本身不会变小)。
    pub fn spare_bytes(&self) -> Res<u64> {
        self.with_reader(|db| {
            let pages: i64 = db.query_row("PRAGMA freelist_count", [], |row| row.get(0)).map_err(db_error)?;
            let size: i64 = db.query_row("PRAGMA page_size", [], |row| row.get(0)).map_err(db_error)?;
            Ok(pages.max(0) as u64 * size.max(0) as u64)
        })
    }

    /// 缓存眼下的空间: 盘上剩的, 加上文件里空着的。只在内存里、或者盘的情况读不出来时是 `None`。
    pub fn space(&self) -> Option<Space> {
        let folder = self.folder.as_deref()?;
        {
            let guard = self.space_cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((at, cached)) = &*guard {
                if at.elapsed() < SPACE_CACHE_TTL {
                    return *cached;
                }
            }
        }
        let fresh = Space::of(folder, self.spare_bytes().unwrap_or(0));
        *self.space_cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((Instant::now(), fresh));
        fresh
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 直接执行一条 SQL(测试里用来伪造旧数据)。
    #[cfg(test)]
    pub fn execute(&self, sql: &str) -> Res<usize> {
        let changed = self.db().execute(sql, []).map_err(db_error)?;
        self.bump_rounds(None);
        self.accounts_version.fetch_add(1, Ordering::Release);
        Ok(changed)
    }

    /// 按一条查询把表原样读出来(测试里用来和原先的 Python 版写下的内容逐项对照); 压缩的列解开成文字。
    #[cfg(test)]
    pub fn dump(&self, sql: &str) -> Vec<Vec<Value>> {
        use rusqlite::types::ValueRef;
        let db = self.db();
        let mut statement = db.prepare(sql).unwrap();
        let width = statement.column_count();
        let rows = statement.query_map([], |row| {
            (0..width)
                .map(|index| {
                    Ok(match row.get_ref(index)? {
                        ValueRef::Null => Value::Null,
                        ValueRef::Integer(number) => Value::from(number),
                        ValueRef::Real(number) => Value::from(number),
                        ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text).into_owned()),
                        ValueRef::Blob(blob) => Value::from(String::from_utf8(decompress(blob).unwrap()).unwrap()),
                    })
                })
                .collect::<rusqlite::Result<Vec<Value>>>()
        });
        rows.unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    }

    // -- 轮次 --------------------------------------------------------------- //
    pub fn save_round(&self, result: &RoundResult, now: f64) -> Res<()> {
        let blob = encode_stats(&result.stats);
        let meta = dumps(&Value::Object(result.meta.clone()), Json::COMPACT);
        self.db()
            .execute(
                "INSERT OR REPLACE INTO rounds (series, start, version, state, market_id, result, events, accounts,
                 fetched_at, data, meta) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    result.series,
                    result.start,
                    CACHE_VERSION,
                    result.state.as_str(),
                    result.market_id,
                    result.result,
                    result.events,
                    result.stats.len() as i64,
                    now as i64,
                    blob,
                    meta
                ],
            )
            .map_err(db_error)?;
        self.bump_rounds(Some(&result.series));
        Ok(())
    }

    /// 这些开始时间里已缓存的轮次(版本不符的当作没有), 按时间先后。
    pub fn raw_rounds(&self, series: &str, starts: &[i64], with_data: bool) -> Res<Vec<RawRound>> {
        let (Some(first), Some(last)) = (starts.iter().min(), starts.iter().max()) else {
            return Ok(Vec::new());
        };
        let wanted: HashSet<i64> = starts.iter().copied().collect();
        let column = if with_data { "data" } else { "NULL" };
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(&format!(
                    "SELECT start, state, market_id, result, events, accounts, meta, {column} FROM rounds
                     WHERE series = ? AND version = ? AND start BETWEEN ? AND ? ORDER BY start"
                ))
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, first, last], |row| {
                    Ok(RawRound {
                        start: row.get(0)?,
                        state: row.get(1)?,
                        market_id: row.get(2)?,
                        result: row.get(3)?,
                        events: row.get(4)?,
                        accounts: row.get(5)?,
                        meta: row.get(6)?,
                        data: row.get(7)?,
                    })
                })
                .map_err(db_error)?;
            let mut found = Vec::new();
            for row in rows {
                let row = row.map_err(db_error)?;
                if wanted.contains(&row.start) {
                    found.push(row);
                }
            }
            Ok(found)
        })
    }

    /// 按精确 `start IN (...)` 读出指定轮次, 避免稀疏时间戳的 `BETWEEN min AND max` 扫描大量无关 BLOB。
    pub fn raw_rounds_exact(&self, series: &str, starts: &[i64], with_data: bool) -> Res<Vec<RawRound>> {
        if starts.is_empty() {
            return Ok(Vec::new());
        }
        let mut ordered = starts.to_vec();
        ordered.sort_unstable();
        ordered.dedup();
        let column = if with_data { "data" } else { "NULL" };
        self.with_reader(|db| {
            let mut found = Vec::with_capacity(ordered.len());
            for chunk in ordered.chunks(200) {
                let marks = vec!["?"; chunk.len()].join(",");
                let mut query = db
                    .prepare(&format!(
                        "SELECT start, state, market_id, result, events, accounts, meta, {column} FROM rounds
                         WHERE series = ? AND version = ? AND start IN ({marks}) ORDER BY start"
                    ))
                    .map_err(db_error)?;
                let params = std::iter::once(rusqlite::types::Value::from(series.to_string()))
                    .chain(std::iter::once(rusqlite::types::Value::from(CACHE_VERSION)))
                    .chain(chunk.iter().map(|start| rusqlite::types::Value::from(*start)));
                let rows = query
                    .query_map(rusqlite::params_from_iter(params), |row| {
                        Ok(RawRound {
                            start: row.get(0)?,
                            state: row.get(1)?,
                            market_id: row.get(2)?,
                            result: row.get(3)?,
                            events: row.get(4)?,
                            accounts: row.get(5)?,
                            meta: row.get(6)?,
                            data: row.get(7)?,
                        })
                    })
                    .map_err(db_error)?;
                for row in rows {
                    found.push(row.map_err(db_error)?);
                }
            }
            Ok(found)
        })
    }

    /// 轻量读取 `[first, last]` 内已结算轮次的胜负方向(`0=Up, 1=Down, 2=平局`), 直接在 SQLite 用 `json_extract` 取值。
    pub fn settled_wins_in(&self, series: &str, first: i64, last: i64) -> Res<BTreeMap<i64, i64>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT start, result,
                            CASE WHEN result IN ('Up', 'Down', '平局') THEN NULL WHEN json_valid(meta) THEN json_extract(meta, '$.win') ELSE NULL END,
                            CASE WHEN result IN ('Up', 'Down', '平局') THEN NULL WHEN json_valid(meta) THEN NULL ELSE meta END
                     FROM rounds
                     WHERE series = ? AND version = ? AND state = ? AND start BETWEEN ? AND ?
                     ORDER BY start",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, State::Settled.as_str(), first, last], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, rusqlite::types::Value>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .map_err(db_error)?;
            let mut out = BTreeMap::new();
            for row in rows {
                let (start, result, win_val, raw_meta) = row.map_err(db_error)?;
                if let Some(w) = parse_win_cell(&result, &win_val, raw_meta.as_deref()) {
                    out.insert(start, w);
                }
            }
            Ok(out)
        })
    }

    /// 按精确 `start IN (...)` 轻量读取指定已结算轮次的胜负方向(`0=Up, 1=Down, 2=平局`)。
    pub fn settled_wins_for(&self, series: &str, starts: &[i64]) -> Res<BTreeMap<i64, i64>> {
        if starts.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut ordered = starts.to_vec();
        ordered.sort_unstable();
        ordered.dedup();
        self.with_reader(|db| {
            let mut out = BTreeMap::new();
            for chunk in ordered.chunks(300) {
                let marks = vec!["?"; chunk.len()].join(",");
                let mut query = db
                    .prepare(&format!(
                        "SELECT start, result,
                                CASE WHEN result IN ('Up', 'Down', '平局') THEN NULL WHEN json_valid(meta) THEN json_extract(meta, '$.win') ELSE NULL END,
                                CASE WHEN result IN ('Up', 'Down', '平局') THEN NULL WHEN json_valid(meta) THEN NULL ELSE meta END
                         FROM rounds
                         WHERE series = ? AND version = ? AND state = ? AND start IN ({marks})
                         ORDER BY start"
                    ))
                    .map_err(db_error)?;
                let params = std::iter::once(rusqlite::types::Value::from(series.to_string()))
                    .chain(std::iter::once(rusqlite::types::Value::from(CACHE_VERSION)))
                    .chain(std::iter::once(rusqlite::types::Value::from(State::Settled.as_str().to_string())))
                    .chain(chunk.iter().map(|start| rusqlite::types::Value::from(*start)));
                let rows = query
                    .query_map(rusqlite::params_from_iter(params), |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, rusqlite::types::Value>(2)?,
                            row.get::<_, Option<String>>(3)?,
                        ))
                    })
                    .map_err(db_error)?;
                for row in rows {
                    let (start, result, win_val, raw_meta) = row.map_err(db_error)?;
                    if let Some(w) = parse_win_cell(&result, &win_val, raw_meta.as_deref()) {
                        out.insert(start, w);
                    }
                }
            }
            Ok(out)
        })
    }

    /// 逐个读出这些开始时间里已缓存的轮次, 按时间先后, 每读出一轮就交给 `each`。
    ///
    /// 一轮有上千个地址, 多天合计时轮次很多, 所以分批读、读完即汇总, 不一次全放进内存。
    pub fn each_round(&self, series: &str, starts: &[i64], mut each: impl FnMut(RoundResult) -> Res<()>) -> Res<()> {
        let mut ordered = starts.to_vec();
        ordered.sort_unstable();
        for batch in ordered.chunks(300) {
            for row in self.raw_rounds(series, batch, true)? {
                each(row.decode(series)?)?;
            }
        }
        Ok(())
    }

    /// 这些开始时间里已缓存的轮次: 开始时间 -> 这一轮(测试用: 一次全放进内存)。
    #[cfg(test)]
    pub fn load_rounds(&self, series: &str, starts: &[i64]) -> Res<IndexMap<i64, RoundResult>> {
        let mut rounds = IndexMap::new();
        self.each_round(series, starts, |result| {
            rounds.insert(result.start, result);
            Ok(())
        })?;
        Ok(rounds)
    }

    pub fn cached_starts(&self, series: &str, starts: &[i64]) -> Res<HashSet<i64>> {
        if starts.is_empty() {
            return Ok(HashSet::new());
        }
        self.with_reader(|db| {
            let mut found = HashSet::new();
            for chunk in starts.chunks(400) {
                let marks = vec!["?"; chunk.len()].join(",");
                let mut query = db
                    .prepare(&format!(
                        "SELECT start FROM rounds WHERE series = ? AND version = ? AND start IN ({marks})"
                    ))
                    .map_err(db_error)?;
                let params = std::iter::once(rusqlite::types::Value::from(series.to_string()))
                    .chain(std::iter::once(rusqlite::types::Value::from(CACHE_VERSION)))
                    .chain(chunk.iter().map(|start| rusqlite::types::Value::from(*start)));
                let rows = query
                    .query_map(rusqlite::params_from_iter(params), |row| row.get::<_, i64>(0))
                    .map_err(db_error)?;
                for row in rows {
                    found.insert(row.map_err(db_error)?);
                }
            }
            Ok(found)
        })
    }

    pub fn delete_rounds(&self, series: &str, starts: &[i64]) -> Res<()> {
        {
            let mut db = self.db();
            let batch = db.transaction().map_err(db_error)?;
            {
                let mut delete = batch.prepare("DELETE FROM rounds WHERE series = ? AND start = ?").map_err(db_error)?;
                for start in starts {
                    delete.execute(params![series, start]).map_err(db_error)?;
                }
            }
            batch.commit().map_err(db_error)?;
        }
        self.invalidate_space();
        self.bump_rounds(Some(series));
        Ok(())
    }

    /// 开始时间在 [first, last] 里的轮次: (已结算几轮, 确认不存在几轮, 最近一次写入的时间, 最大的写入序号)。
    ///
    /// 不读明细, 很快。写入序号见 [`Cache::round_stamps`]: 这四个数都没变, 就说明这一段缓存没有变过。
    pub fn span_stats(&self, series: &str, first: i64, last: i64) -> Res<(i64, i64, i64, i64)> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT state, COUNT(*), MAX(fetched_at), MAX(rowid) FROM rounds
                     WHERE series = ? AND version = ? AND start BETWEEN ? AND ? GROUP BY state",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, first, last], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<i64>>(2)?, row.get::<_, Option<i64>>(3)?))
                })
                .map_err(db_error)?;
            let (mut settled, mut missing, mut newest, mut serial) = (0, 0, 0, 0);
            for row in rows {
                let (state, count, fetched, rowid) = row.map_err(db_error)?;
                match State::parse(&state) {
                    Some(State::Settled) => settled = count,
                    Some(State::Missing) => missing = count,
                    _ => {}
                }
                newest = newest.max(fetched.unwrap_or(0));
                serial = serial.max(rowid.unwrap_or(0));
            }
            Ok((settled, missing, newest, serial))
        })
    }

    /// 一次查询多个区间的 `(已结算几轮, 确认不存在几轮, 最近一次写入时间, 最大写入序号)`，返回顺序与 `spans` 一一对应。
    pub fn span_stats_batch(&self, series: &str, spans: &[(i64, i64)]) -> Res<Vec<(i64, i64, i64, i64)>> {
        let mut out = vec![(0, 0, 0, 0); spans.len()];
        let mut sorted: Vec<(i64, i64, usize)> = spans
            .iter()
            .enumerate()
            .filter(|(_, &(first, last))| first <= last)
            .map(|(index, &(first, last))| (first, last, index))
            .collect();
        if sorted.is_empty() {
            return Ok(out);
        }
        sorted.sort_unstable();
        let min_first = sorted.iter().map(|item| item.0).min().unwrap_or(0);
        let max_last = sorted.iter().map(|item| item.1).max().unwrap_or(0);
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT start, state, fetched_at, rowid FROM rounds
                     WHERE series = ? AND version = ? AND start BETWEEN ? AND ? ORDER BY start",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, min_first, max_last], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?))
                })
                .map_err(db_error)?;
            let mut cursor = 0usize;
            let mut active: Vec<(i64, usize)> = Vec::new();
            for row in rows {
                let (start, state, fetched, rowid) = row.map_err(db_error)?;
                while cursor < sorted.len() && sorted[cursor].0 <= start {
                    if sorted[cursor].1 >= start {
                        active.push((sorted[cursor].1, sorted[cursor].2));
                    }
                    cursor += 1;
                }
                active.retain(|&(last, _)| last >= start);
                if active.is_empty() {
                    continue;
                }
                let kind = State::parse(&state);
                for &(_, idx) in &active {
                    let entry = &mut out[idx];
                    match kind {
                        Some(State::Settled) => entry.0 += 1,
                        Some(State::Missing) => entry.1 += 1,
                        _ => {}
                    }
                    entry.2 = entry.2.max(fetched);
                    entry.3 = entry.3.max(rowid);
                }
            }
            Ok(out)
        })
    }

    /// 开始时间在 [first, last] 里已经结算的轮次, 从早到晚: (开始时间, 判了平局的话是这一轮的 meta 文本)。
    ///
    /// 平局是 result 那一列写着 [`TIE_LABEL`](crate::ledger::TIE_LABEL) 的(赢的不是正好一个方向, 两边每份各兑 0.5)。
    /// 按主键 (series, start) 只读这段时间的; 不是平局的只读开始时间, 不读 meta。看板的平局提醒用。
    pub fn settled_ties(&self, series: &str, first: i64, last: i64) -> Res<Vec<(i64, Option<String>)>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT start, CASE WHEN result = ? THEN meta END FROM rounds
                     WHERE series = ? AND version = ? AND state = ? AND start BETWEEN ? AND ? ORDER BY start",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![crate::ledger::TIE_LABEL, series, CACHE_VERSION, State::Settled.as_str(), first, last], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(db_error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_error)
        })
    }

    /// 开始时间在 [first, last] 里已缓存的轮次: 开始时间 -> (写入序号, 状态, 写入时间)。
    ///
    /// 同一轮每重新写入一次, 写入序号都会变大(SQLite 的 rowid), 所以拿它判断"这一轮是不是被重拉过"。
    pub fn round_stamps(&self, series: &str, first: i64, last: i64) -> Res<HashMap<i64, (i64, String, i64)>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT start, rowid, state, fetched_at FROM rounds
                     WHERE series = ? AND version = ? AND start BETWEEN ? AND ?",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, first, last], |row| {
                    Ok((row.get::<_, i64>(0)?, (row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?)))
                })
                .map_err(db_error)?;
            rows.collect::<Result<_, _>>().map_err(db_error)
        })
    }

    /// 缓存里最早和最晚一轮已结算轮次的开始时间; 一轮都没有时返回 `None`。
    pub fn settled_span(&self, series: &str) -> Res<Option<(i64, i64)>> {
        self.with_reader(|db| {
            let span: (Option<i64>, Option<i64>) = db
                .query_row(
                    "SELECT MIN(start), MAX(start) FROM rounds WHERE series = ? AND version = ? AND state = ?",
                    params![series, CACHE_VERSION, State::Settled.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(db_error)?;
            Ok(span.0.zip(span.1))
        })
    }

    /// 缓存里最新一轮已结算轮次的开始时间(走索引, 很快: 每个市场的"更新到几点"用)。
    pub fn last_settled(&self, series: &str) -> Res<Option<i64>> {
        self.with_reader(|db| {
            db.prepare_cached("SELECT MAX(start) FROM rounds WHERE series = ? AND version = ? AND state = ?")
                .and_then(|mut query| query.query_row(params![series, CACHE_VERSION, State::Settled.as_str()], |row| row.get(0)))
                .map_err(db_error)
        })
    }

    /// `start` 以前最近 `count` 轮已结算轮次各有多少笔成交, 新的在前。
    pub fn events_before(&self, series: &str, start: i64, count: usize) -> Res<Vec<i64>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT events FROM rounds WHERE series = ? AND version = ? AND state = ? AND start < ? ORDER BY start DESC LIMIT ?",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, State::Settled.as_str(), start, count as i64], |row| row.get(0))
                .map_err(db_error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_error)
        })
    }

    /// `start` 以后有没有存下来的、有成交的轮次。
    pub fn traded_after(&self, series: &str, start: i64) -> Res<bool> {
        self.with_reader(|db| {
            db.prepare_cached("SELECT EXISTS(SELECT 1 FROM rounds WHERE series = ? AND version = ? AND state = ? AND start > ? AND events > 0)")
                .and_then(|mut query| query.query_row(params![series, CACHE_VERSION, State::Settled.as_str(), start], |row| row.get(0)))
                .map_err(db_error)
        })
    }

    /// `first` 起(含)存下来的已结算轮次的开始时间, 新的在前, 最多 `most` 个。
    pub fn settled_since(&self, series: &str, first: i64, most: usize) -> Res<Vec<i64>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached("SELECT start FROM rounds WHERE series = ? AND version = ? AND state = ? AND start >= ? ORDER BY start DESC LIMIT ?")
                .map_err(db_error)?;
            let rows =
                query.query_map(params![series, CACHE_VERSION, State::Settled.as_str(), first, most as i64], |row| row.get(0)).map_err(db_error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_error)
        })
    }

    /// 试着往库里真写一笔再删掉: 写入出过错(磁盘满了、库被占着、只读了)以后, 拿它看是不是好了。
    pub fn probe_write(&self) -> Res<()> {
        const NOBODY: &str = "-";
        self.save_round_check(NOBODY, 0, 0.0, None, 0)?;
        self.drop_round_check(NOBODY, 0)
    }

    /// 清理过期的缓存: 删掉开始时间早于 `before` 的轮次 —— 但只删在 `fetched_before`(Unix 秒)之前拉的
    /// (刚在页面上点"拉取这一天"重新拉回来的旧日子, 至少留一天), 连同这些轮次的对手方数据; 轮次都删光了的日子,
    /// 整天的汇总也删掉。一次最多删 `most` 轮(一批是一个事务), 删完一批就把库让出来, 别的线程不用等太久。
    pub fn prune_before(&self, series: &str, before: i64, fetched_before: i64, most: usize) -> Res<Pruned> {
        let mut db = self.db();
        let batch = db.transaction().map_err(db_error)?;
        let mut pruned = Pruned::default();
        {
            let mut due: Vec<i64> = {
                let mut query = batch
                    .prepare_cached(
                        "SELECT start FROM rounds WHERE series = ? AND start < ? AND fetched_at < ? ORDER BY start LIMIT ?",
                    )
                    .map_err(db_error)?;
                let rows = query
                    .query_map(params![series, before, fetched_before, most as i64 + 1], |row| row.get::<_, i64>(0))
                    .map_err(db_error)?;
                rows.collect::<rusqlite::Result<_>>().map_err(db_error)?
            };
            pruned.more = due.len() > most;
            due.truncate(most);
            let mut delete = batch.prepare_cached("DELETE FROM rounds WHERE series = ? AND start = ?").map_err(db_error)?;
            let mut del_sig = batch.prepare_cached("DELETE FROM anomaly_signals WHERE series = ? AND start = ?").map_err(db_error)?;
            for start in &due {
                pruned.rounds += delete.execute(params![series, start]).map_err(db_error)?;
                let _ = del_sig.execute(params![series, start]);
            }
            // 对手方数据: 每个地址每一轮一条, 也是一批批删
            let limit = most.max(1) * PAIRS_PER_ROUND;
            pruned.pairs = batch
                .execute(
                    "DELETE FROM pairs WHERE rowid IN
                     (SELECT rowid FROM pairs WHERE series = ? AND start < ? AND fetched_at < ? LIMIT ?)",
                    params![series, before, fetched_before, limit as i64],
                )
                .map_err(db_error)?;
            pruned.more |= pruned.pairs >= limit;
            // 对手方数据照着的记录、按价位的账、逐笔: 对手方数据删了的就不用留着(没有 fetched_at, 按对应的那条还在不在)
            for table in ["pair_basis", "pair_levels", "pair_trades"] {
                batch
                    .execute(
                        &format!(
                            "DELETE FROM {table} WHERE rowid IN
                             (SELECT b.rowid FROM {table} b WHERE b.series = ? AND b.start < ? AND NOT EXISTS
                              (SELECT 1 FROM pairs p WHERE p.series = b.series AND p.address = b.address AND p.start = b.start) LIMIT ?)"
                        ),
                        params![series, before, limit as i64],
                    )
                    .map_err(db_error)?;
            }
            batch.execute("DELETE FROM round_checks WHERE series = ? AND start < ?", params![series, before]).map_err(db_error)?;
            pruned.days = batch
                .execute(
                    "DELETE FROM days WHERE series = ? AND last < ? AND NOT EXISTS
                     (SELECT 1 FROM rounds WHERE rounds.series = days.series AND rounds.start BETWEEN days.first AND days.last)",
                    params![series, before],
                )
                .map_err(db_error)?;
        }
        batch.commit().map_err(db_error)?;
        drop(db);
        self.invalidate_space();
        if pruned.rounds > 0 {
            self.bump_rounds(Some(series));
        }
        Ok(pruned)
    }

    // -- 整天的汇总(网页看板用) --------------------------------------------- //
    /// 某一天(第一轮和最后一轮的开始时间)存下来的汇总: (当时的数据签名, 内容)。
    pub fn get_day(&self, series: &str, first: i64, last: i64) -> Res<Option<(String, Vec<u8>)>> {
        self.with_reader(|db| {
            db.query_row(
                "SELECT signature, payload FROM days WHERE series = ? AND first = ? AND last = ?",
                params![series, first, last],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error)
        })
    }

    pub fn save_day(&self, series: &str, first: i64, last: i64, signature: &str, payload: &[u8]) -> Res<()> {
        self.db()
            .execute("INSERT OR REPLACE INTO days VALUES (?, ?, ?, ?, ?)", params![series, first, last, signature, payload])
            .map_err(db_error)?;
        Ok(())
    }

    // -- 系列信息 ----------------------------------------------------------- //
    /// 返回 (轮长秒数, 对齐偏移, 返佣万分比, 保存时间)。
    pub fn get_series_info(&self, series: &str) -> Res<Option<(i64, i64, i64, i64)>> {
        self.with_reader(|db| {
            db.query_row("SELECT interval, offset, rebate_bps, fetched_at FROM series_info WHERE series = ?", [series], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()
            .map_err(db_error)
        })
    }

    pub fn save_series_info(&self, series: &str, interval: i64, offset: i64, rebate_bps: i64, now: f64) -> Res<()> {
        self.db()
            .execute(
                "INSERT OR REPLACE INTO series_info VALUES (?, ?, ?, ?, ?)",
                params![series, interval, offset, rebate_bps, now as i64],
            )
            .map_err(db_error)?;
        Ok(())
    }

    // -- 昵称 --------------------------------------------------------------- //
    /// 这些地址里昵称还没过期的: 小写地址 -> 昵称(查过但没有昵称的是空串)。
    pub fn get_names<A: AsRef<str>>(&self, addresses: &[A], now: f64) -> Res<HashMap<String, String>> {
        self.with_reader(|db| {
            let mut query = db.prepare_cached("SELECT name, fetched_at FROM names WHERE address = ?").map_err(db_error)?;
            let mut names = HashMap::new();
            for address in addresses {
                let key = address.as_ref().to_lowercase();
                let row: Option<(String, i64)> =
                    query.query_row([&key], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(db_error)?;
                if let Some((name, fetched)) = row {
                    if now - (fetched as f64) < NAME_TTL as f64 {
                        names.insert(key, name);
                    }
                }
            }
            Ok(names)
        })
    }

    /// 批量按主键查询指定地址的已缓存昵称(不限过期时间, 避免全表扫描 `names`)。
    pub fn names_of<A: AsRef<str>>(&self, addresses: &[A]) -> Res<HashMap<String, String>> {
        if addresses.is_empty() {
            return Ok(HashMap::new());
        }
        let mut keys: Vec<String> = addresses.iter().map(|a| a.as_ref().to_ascii_lowercase()).collect();
        keys.sort_unstable();
        keys.dedup();
        self.with_reader(|db| {
            let mut out = HashMap::with_capacity(keys.len());
            for chunk in keys.chunks(400) {
                let marks = vec!["?"; chunk.len()].join(",");
                let sql = format!("SELECT address, name FROM names WHERE address IN ({marks})");
                let mut stmt = db.prepare(&sql).map_err(db_error)?;
                let params = chunk.iter().map(|k| rusqlite::types::Value::Text(k.clone()));
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(params), |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                    .map_err(db_error)?;
                for row in rows {
                    let (addr, name) = row.map_err(db_error)?;
                    if !name.is_empty() {
                        out.insert(addr, name);
                    }
                }
            }
            Ok(out)
        })
    }

    /// 缓存里所有查到过昵称的地址(小写) -> 昵称; 不管是否过期, 给看板显示用。
    pub fn all_names(&self) -> Res<IndexMap<String, String>> {
        self.with_reader(|db| {
            let mut query = db.prepare("SELECT address, name FROM names").map_err(db_error)?;
            let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).map_err(db_error)?;
            let mut names = IndexMap::new();
            for row in rows {
                let (address, name) = row.map_err(db_error)?;
                if !name.is_empty() {
                    names.insert(address, name);
                }
            }
            Ok(names)
        })
    }

    /// 记下一批昵称: (地址, 昵称), 地址存成小写。
    pub fn save_names<A: AsRef<str>, N: AsRef<str>>(&self, names: &[(A, N)], now: f64) -> Res<()> {
        let mut db = self.db();
        let batch = db.transaction().map_err(db_error)?;
        {
            let mut insert = batch.prepare("INSERT OR REPLACE INTO names VALUES (?, ?, ?)").map_err(db_error)?;
            for (address, name) in names {
                insert.execute(params![address.as_ref().to_lowercase(), name.as_ref(), now as i64]).map_err(db_error)?;
            }
        }
        batch.commit().map_err(db_error)
    }

    // -- 对手方(网页看板用) ------------------------------------------------- //
    /// 某个地址在这些轮次里已经存下来的对手方数据: 开始时间 -> (和缓存里的记录是否对得上, 对手 -> 数值, 拉的时候照着的记录)。
    /// 最后一项是 [`Cache::save_pairs`] 存的 `basis`; 旧版本存的没有。
    pub fn get_pairs(&self, series: &str, address: &str, starts: &[i64]) -> Res<PairRows> {
        let (Some(first), Some(last)) = (starts.iter().min(), starts.iter().max()) else {
            return Ok(IndexMap::new());
        };
        let wanted: HashSet<i64> = starts.iter().copied().collect();
        // 先把要的几行原样取出来就放开库; 解压、解析在锁外面做(一个地址一天的对手方数据能有几百轮)
        let raw: Vec<(i64, i64, Vec<u8>, Option<String>)> = self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT p.start, p.ok, p.data, b.basis FROM pairs p LEFT JOIN pair_basis b
                     ON b.series = p.series AND b.address = p.address AND b.start = p.start
                     WHERE p.series = ? AND p.address = ? AND p.version = ? AND p.start BETWEEN ? AND ?",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, address.to_lowercase(), PAIR_VERSION, first, last], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, Vec<u8>>(2)?, row.get::<_, Option<String>>(3)?))
                })
                .map_err(db_error)?;
            let mut raw = Vec::new();
            for row in rows {
                let row = row.map_err(db_error)?;
                if wanted.contains(&row.0) {
                    raw.push(row);
                }
            }
            Ok(raw)
        })?;
        let mut pairs = IndexMap::new();
        for (start, ok, blob, basis) in raw {
            let stats: Stats = serde_json::from_slice(&decompress(&blob)?).map_err(|err| data_error("对手方数据", err))?;
            pairs.insert(start, (ok != 0, stats, basis));
        }
        Ok(pairs)
    }

    /// 存一个地址在一轮里的对手方数据。`basis`: 拉的时候照着的那份排行记录(见 [`Cache::get_pairs`]), 和它一起存。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn save_pairs(&self, series: &str, address: &str, start: i64, pairs: &Stats, ok: bool, events: i64, now: f64, basis: &str) -> Res<()> {
        let blob = encode_stats(pairs);
        let key = address.to_lowercase();
        let mut db = self.db();
        let batch = db.transaction().map_err(db_error)?;
        batch
            .execute(
                "INSERT OR REPLACE INTO pairs VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![series, key, start, PAIR_VERSION, i64::from(ok), events, now as i64, blob],
            )
            .map_err(db_error)?;
        batch
            .execute("INSERT OR REPLACE INTO pair_basis VALUES (?, ?, ?, ?)", params![series, key, start, basis])
            .map_err(db_error)?;
        batch.commit().map_err(db_error)
    }

    /// 存一个地址在一轮里按价位的账(和对手方数据同一次拉的), 带着拉的时候照着的那份记录。
    #[cfg(test)]
    pub fn save_levels(&self, series: &str, address: &str, start: i64, basis: &str, levels: &[Vec<i64>]) -> Res<()> {
        let blob = compress(&serde_json::to_string(levels).map_err(|err| data_error("按价位的账", err))?);
        self.db()
            .execute("INSERT OR REPLACE INTO pair_levels VALUES (?, ?, ?, ?, ?)", params![series, address.to_lowercase(), start, basis, blob])
            .map_err(db_error)?;
        Ok(())
    }

    /// 同一次事务写入对手方、对照 basis、按价位账与逐笔，减少写锁争用。
    #[allow(clippy::too_many_arguments)]
    pub fn save_pairs_and_levels(
        &self,
        series: &str,
        address: &str,
        start: i64,
        pairs: &Stats,
        ok: bool,
        events: i64,
        now: f64,
        basis: &str,
        levels: &[Vec<i64>],
        trades: &[Vec<i64>],
    ) -> Res<()> {
        let pairs_blob = encode_stats(pairs);
        let levels_blob = compress(&serde_json::to_string(levels).map_err(|err| data_error("按价位的账", err))?);
        let trades_blob = compress(&serde_json::to_string(trades).map_err(|err| data_error("逐笔成交", err))?);
        let key = address.to_lowercase();
        let mut db = self.db();
        let batch = db.transaction().map_err(db_error)?;
        batch
            .execute(
                "INSERT OR REPLACE INTO pairs VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![series, key, start, PAIR_VERSION, i64::from(ok), events, now as i64, pairs_blob],
            )
            .map_err(db_error)?;
        batch
            .execute("INSERT OR REPLACE INTO pair_basis VALUES (?, ?, ?, ?)", params![series, key, start, basis])
            .map_err(db_error)?;
        batch
            .execute("INSERT OR REPLACE INTO pair_levels VALUES (?, ?, ?, ?, ?)", params![series, key, start, basis, levels_blob])
            .map_err(db_error)?;
        batch
            .execute("INSERT OR REPLACE INTO pair_trades VALUES (?, ?, ?, ?, ?)", params![series, key, start, basis, trades_blob])
            .map_err(db_error)?;
        batch.commit().map_err(db_error)
    }

    /// 一个地址在这几轮里按价位的账(存过的才有)。照着的记录对不对得上由调用方比(见 [`Cache::save_levels`])。
    pub fn get_levels(&self, series: &str, address: &str, starts: &[i64]) -> Res<LevelRows> {
        self.pair_rows_in("pair_levels", "按价位的账", series, address, starts)
    }

    /// 一个地址在这几轮里自己的每一笔(TRADE_FIELDS; 存过的才有)。照着的记录对不对得上由调用方比。
    pub fn get_trades(&self, series: &str, address: &str, starts: &[i64]) -> Res<LevelRows> {
        self.pair_rows_in("pair_trades", "逐笔成交", series, address, starts)
    }

    /// 和对手方数据一起存的那几张表(每轮一份 `[[整数, ...], ...]`): 开始时间 -> (照着的那份记录, 这几行)。
    fn pair_rows_in(&self, table: &str, what: &str, series: &str, address: &str, starts: &[i64]) -> Res<LevelRows> {
        let (Some(first), Some(last)) = (starts.iter().min(), starts.iter().max()) else {
            return Ok(IndexMap::new());
        };
        let wanted: HashSet<i64> = starts.iter().copied().collect();
        let raw: Vec<(i64, String, Vec<u8>)> = self.with_reader(|db| {
            let mut query = db
                .prepare_cached(&format!("SELECT start, basis, data FROM {table} WHERE series = ? AND address = ? AND start BETWEEN ? AND ?"))
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, address.to_lowercase(), first, last], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Vec<u8>>(2)?))
                })
                .map_err(db_error)?;
            let mut raw = Vec::new();
            for row in rows {
                let row = row.map_err(db_error)?;
                if wanted.contains(&row.0) {
                    raw.push(row);
                }
            }
            Ok(raw)
        })?;
        let mut found = IndexMap::new();
        for (start, basis, blob) in raw {
            let rows: Vec<Vec<i64>> = serde_json::from_slice(&decompress(&blob)?).map_err(|err| data_error(what, err))?;
            found.insert(start, (basis, rows));
        }
        Ok(found)
    }

    /// 去掉一个地址按价位的账(测试里装作是以前的版本拉的对手方数据: 那时候还没有这份账)。
    #[cfg(test)]
    pub fn drop_levels(&self, series: &str, address: &str) {
        self.db().execute("DELETE FROM pair_levels WHERE series = ? AND address = ?", params![series, address.to_lowercase()]).unwrap();
    }

    /// 去掉一个地址的逐笔(测试里装作是以前的版本拉的对手方数据: 那时候还没有这一份)。
    #[cfg(test)]
    pub fn drop_trades(&self, series: &str, address: &str) {
        self.db().execute("DELETE FROM pair_trades WHERE series = ? AND address = ?", params![series, address.to_lowercase()]).unwrap();
    }

    /// 去掉对手方数据照着的记录(测试里装作是旧版本存的)。
    #[cfg(test)]
    pub fn drop_pair_basis(&self, series: &str, address: &str, start: i64) {
        self.db()
            .execute("DELETE FROM pair_basis WHERE series = ? AND address = ? AND start = ?", params![series, address.to_lowercase(), start])
            .unwrap();
    }

    /// 弄坏作废登录凭证那张表(测试里装作写盘出错)。
    #[cfg(test)]
    pub fn break_signed_out(&self) {
        self.db().execute("DROP TABLE signed_out", []).unwrap();
    }

    // -- 收盘后的核对(网页看板用) --------------------------------------------- //
    /// 还没核对的轮次: (开始时间, 什么时候核对, 拉的时候最新那笔成交, 出错后又试了几次)。
    pub fn round_checks(&self, series: &str) -> Res<Vec<RoundCheck>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare("SELECT start, due, newest, tries FROM round_checks WHERE series = ? ORDER BY start")
                .map_err(db_error)?;
            let rows = query
                .query_map([series], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, i64>(3)?.clamp(0, 1_000) as u32))
                })
                .map_err(db_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
        })
    }

    /// 记下(或者更新)一轮要再核对。
    pub fn save_round_check(&self, series: &str, start: i64, due: f64, newest: Option<&str>, tries: u32) -> Res<()> {
        self.db()
            .execute("INSERT OR REPLACE INTO round_checks VALUES (?, ?, ?, ?, ?)", params![series, start, due, newest, i64::from(tries)])
            .map_err(db_error)?;
        Ok(())
    }

    /// 这一轮核对完了(或者不再核对了)。
    pub fn drop_round_check(&self, series: &str, start: i64) -> Res<()> {
        self.db().execute("DELETE FROM round_checks WHERE series = ? AND start = ?", params![series, start]).map_err(db_error)?;
        Ok(())
    }

    // -- 是不是 API 用户(网页看板用) ----------------------------------------- //
    /// 小写地址 -> (标记, 来源, 查到的时间); 不给地址就返回全部。
    pub fn get_flags<A: AsRef<str>>(&self, addresses: Option<&[A]>) -> Res<IndexMap<String, (i64, String, i64)>> {
        self.with_reader(|db| {
            let mut flags = IndexMap::new();
            let mut read = |sql: &str, keys: &[String]| -> Res<()> {
                let mut query = db.prepare(sql).map_err(db_error)?;
                let rows = query
                    .query_map(rusqlite::params_from_iter(keys), |row| {
                        Ok((row.get::<_, String>(0)?, (row.get::<_, i64>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?)))
                    })
                    .map_err(db_error)?;
                for row in rows {
                    let (address, flag) = row.map_err(db_error)?;
                    flags.insert(address, flag);
                }
                Ok(())
            };
            match addresses {
                None => read("SELECT address, flag, source, fetched_at FROM api_users", &[])?,
                Some(addresses) => {
                    let keys: Vec<String> = addresses.iter().map(|address| address.as_ref().to_lowercase()).collect();
                    for chunk in keys.chunks(400) {
                        let marks = vec!["?"; chunk.len()].join(",");
                        read(&format!("SELECT address, flag, source, fetched_at FROM api_users WHERE address IN ({marks})"), chunk)?;
                    }
                }
            }
            Ok(flags)
        })
    }

    /// 记下一批标记: (地址, 标记), 地址存成小写。
    pub fn save_flags<A: AsRef<str>>(&self, flags: &[(A, i64)], source: &str, now: f64) -> Res<()> {
        {
            let mut db = self.db();
            let batch = db.transaction().map_err(db_error)?;
            {
                let mut insert = batch.prepare("INSERT OR REPLACE INTO api_users VALUES (?, ?, ?, ?)").map_err(db_error)?;
                for (address, flag) in flags {
                    insert.execute(params![address.as_ref().to_lowercase(), flag, source, now as i64]).map_err(db_error)?;
                }
            }
            batch.commit().map_err(db_error)?;
        }
        self.flags_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// 某个来源(比如 "import": 用户导入的)存下的标记: (最近一次存的时间, 现在还是这个来源的有几个); 一个都没有返回 None。
    #[cfg(test)]
    pub fn flag_source(&self, source: &str) -> Res<Option<(i64, i64)>> {
        self.with_reader(|db| {
            db.query_row("SELECT MAX(fetched_at), COUNT(*) FROM api_users WHERE source = ?", params![source], |row| {
                Ok(row.get::<_, Option<i64>>(0)?.map(|latest| (latest, row.get::<_, i64>(1).unwrap_or(0))))
            })
            .map_err(db_error)
        })
    }

    // -- 账号: 在 Predict 上的第一笔成交(网页看板用) --------------------------- //
    /// 某个地址查到的第一笔成交; 没查过返回 None。
    pub fn get_first_trade(&self, address: &str) -> Res<Option<FirstTrade>> {
        self.with_reader(|db| {
            db.query_row(
                "SELECT a.first_trade, a.fetched_at, e.first_trade FROM accounts a
                 LEFT JOIN first_trade_exact e ON e.address = a.address WHERE a.address = ?",
                [address.to_lowercase()],
                |row| {
                    let first: Option<i64> = row.get(0)?;
                    let exact: Option<i64> = row.get(2)?;
                    Ok(FirstTrade { first, checked: row.get(1)?, exact: first.is_some() && first == exact })
                },
            )
            .optional()
            .map_err(db_error)
        })
    }

    /// 批量读取已缓存的地址首次交易时间(Unix 毫秒, 仅返回非空的记录; 零外网请求)。
    pub fn get_first_trades_batch<A: AsRef<str>>(&self, addresses: &[A]) -> Res<HashMap<String, i64>> {
        let mut out = HashMap::new();
        if addresses.is_empty() {
            return Ok(out);
        }
        let keys: Vec<String> = addresses.iter().map(|a| a.as_ref().to_ascii_lowercase()).collect();
        self.with_reader(|db| {
            for chunk in keys.chunks(400) {
                let sql = format!(
                    "SELECT address, first_trade FROM accounts WHERE first_trade IS NOT NULL AND address IN ({})",
                    vec!["?"; chunk.len()].join(",")
                );
                let mut stmt = db.prepare(&sql).map_err(db_error)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(chunk.iter())).map_err(db_error)?;
                while let Some(row) = rows.next().map_err(db_error)? {
                    let addr: String = row.get(0).map_err(db_error)?;
                    let first_ms: i64 = row.get(1).map_err(db_error)?;
                    out.insert(addr, first_ms);
                }
            }
            Ok(out)
        })
    }

    /// 记下某个地址的第一笔成交(Unix 毫秒; 一笔成交都没有的是 None), 地址存成小写。存的都是一直找到底查到的。
    pub fn save_first_trade(&self, address: &str, first: Option<i64>, now: f64) -> Res<()> {
        let key = address.to_lowercase();
        {
            let mut db = self.db();
            let batch = db.transaction().map_err(db_error)?;
            batch.execute("INSERT OR REPLACE INTO accounts VALUES (?, ?, ?)", params![key, first, now as i64]).map_err(db_error)?;
            match first {
                Some(first) => batch.execute("INSERT OR REPLACE INTO first_trade_exact VALUES (?, ?)", params![key, first]),
                None => batch.execute("DELETE FROM first_trade_exact WHERE address = ?", [&key]),
            }
            .map_err(db_error)?;
            batch.commit().map_err(db_error)?;
        }
        self.accounts_version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// 装作是以前的版本存的第一笔成交(没有"找到底"的记号), 测试用。
    #[cfg(test)]
    pub fn save_old_first_trade(&self, address: &str, first: i64, now: f64) {
        let key = address.to_lowercase();
        {
            let db = self.db();
            db.execute("INSERT OR REPLACE INTO accounts VALUES (?, ?, ?)", params![key, first, now as i64]).unwrap();
            db.execute("DELETE FROM first_trade_exact WHERE address = ?", [&key]).unwrap();
        }
        self.accounts_version.fetch_add(1, Ordering::Release);
    }

    /// 某个地址在 Predict 上 `[since, until]` 之间(按看板时区 `tz`)已经核对过的日子: 日期 -> (有没有成交, 核对时间)。
    pub fn get_account_activity(&self, address: &str, tz: &str, since: Date, until: Date) -> Res<HashMap<Date, (bool, i64)>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached("SELECT day, active, checked_at FROM account_activity WHERE address = ? AND tz = ? AND day BETWEEN ? AND ?")
                .map_err(db_error)?;
            let rows = query
                .query_map(params![address.to_lowercase(), tz, since.to_string(), until.to_string()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
                })
                .map_err(db_error)?;
            let mut out = HashMap::new();
            for row in rows {
                let (day_text, active, checked) = row.map_err(db_error)?;
                if let Ok(day) = day_text.parse::<Date>() {
                    out.insert(day, (active != 0, checked));
                }
            }
            Ok(out)
        })
    }

    /// 记下某个地址在 Predict 上若干天(按看板时区 `tz`)有没有成交, 地址存成小写。
    pub fn save_account_activity(&self, address: &str, tz: &str, entries: &[(Date, bool)], now: f64) -> Res<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let key = address.to_lowercase();
        let mut db = self.db();
        let batch = db.transaction().map_err(db_error)?;
        {
            let mut insert = batch.prepare("INSERT OR REPLACE INTO account_activity VALUES (?, ?, ?, ?, ?)").map_err(db_error)?;
            for (day, active) in entries {
                insert
                    .execute(params![key, tz, day.to_string(), i64::from(*active), now as i64])
                    .map_err(db_error)?;
            }
        }
        batch.commit().map_err(db_error)
    }

    // -- 退出登录时作废的登录凭证(网页看板用) --------------------------------- //
    /// 还没到期的那些: (凭证的摘要, 到期时间)。已经到期的顺手删掉 —— 到期了的凭证本来就不能用, 不必再记着。
    pub fn signed_out(&self, now: i64) -> Res<Vec<(String, i64)>> {
        let db = self.db();
        db.execute("DELETE FROM signed_out WHERE expires <= ?", [now]).map_err(db_error)?;
        let mut query = db.prepare("SELECT token, expires FROM signed_out").map_err(db_error)?;
        let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))).map_err(db_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
    }

    /// 记下一批作废的登录凭证。存的是凭证的摘要, 不是凭证本身。
    pub fn save_signed_out(&self, entries: &[(String, i64)]) -> Res<()> {
        let mut db = self.db();
        let batch = db.transaction().map_err(db_error)?;
        {
            let mut insert = batch.prepare("INSERT OR REPLACE INTO signed_out VALUES (?, ?)").map_err(db_error)?;
            for (digest, expires) in entries {
                insert.execute(params![digest, expires]).map_err(db_error)?;
            }
        }
        batch.commit().map_err(db_error)
    }

    // -- 全站异常盈利检测 ---------------------------------------------------- //
    /// 某个系列自 `since_start`(含)以来已结算轮次的 `(start, fetched_at)`, 走 `idx_rounds_series_ver_start_stats` 纯覆盖索引供增量刷新。
    pub fn settled_round_headers(&self, series: &str, since_start: i64) -> Res<Vec<(i64, i64)>> {
        self.with_reader(|db| {
            let mut query = db
                .prepare_cached(
                    "SELECT start, state, fetched_at FROM rounds
                     WHERE series = ? AND version = ? AND start >= ?
                     ORDER BY start",
                )
                .map_err(db_error)?;
            let rows = query
                .query_map(params![series, CACHE_VERSION, since_start], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
                })
                .map_err(db_error)?;
            let mut out = Vec::new();
            for row in rows {
                let (start, state, fetched_at) = row.map_err(db_error)?;
                if state == "settled" {
                    out.push((start, fetched_at));
                }
            }
            Ok(out)
        })
    }

    /// 缓存里全部已知的首次交易时间(小写地址 -> Unix 毫秒)。
    pub fn all_first_trades(&self) -> Res<HashMap<String, i64>> {
        self.with_reader(|db| {
            let mut query = db.prepare_cached("SELECT address, first_trade FROM accounts WHERE first_trade IS NOT NULL").map_err(db_error)?;
            let rows = query
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
                .map_err(db_error)?;
            let mut out = HashMap::new();
            for row in rows {
                let (addr, ts) = row.map_err(db_error)?;
                out.insert(addr, ts);
            }
            Ok(out)
        })
    }

    /// 存一轮各地址的细粒度异常信号(空映射时清理旧记录)。
    pub fn save_round_signals(&self, series: &str, start: i64, signals: &HashMap<String, RoundSignal>) -> Res<()> {
        if signals.is_empty() {
            self.db()
                .execute("DELETE FROM anomaly_signals WHERE series = ? AND start = ?", params![series, start])
                .map_err(db_error)?;
            self.bump_rounds(Some(series));
            return Ok(());
        }
        let mut map = Map::with_capacity(signals.len());
        for (addr, sig) in signals {
            map.insert(
                addr.to_ascii_lowercase(),
                Value::Array(vec![
                    Value::from(sig.taker_fills),
                    Value::from(sig.early60_rev_a_usd),
                    Value::from(sig.early60_rev_a_shares),
                    Value::from(sig.early60_rev_b_usd),
                    Value::from(sig.early60_rev_b_shares),
                    Value::from(sig.low30_a_usd),
                    Value::from(sig.low30_a_shares),
                    Value::from(sig.low30_b_usd),
                    Value::from(sig.low30_b_shares),
                ]),
            );
        }
        let blob = compress(&dumps(&Value::Object(map), Json::COMPACT));
        self.db()
            .execute("INSERT OR REPLACE INTO anomaly_signals (series, start, data) VALUES (?, ?, ?)", params![series, start, blob])
            .map_err(db_error)?;
        self.bump_rounds(Some(series));
        Ok(())
    }

    /// 批量读出指定轮次的细粒度异常信号。
    pub fn round_signals(&self, series: &str, starts: &[i64]) -> Res<HashMap<i64, HashMap<String, RoundSignal>>> {
        let mut out = HashMap::new();
        if starts.is_empty() {
            return Ok(out);
        }
        let mut raw_blobs: Vec<(i64, Vec<u8>)> = Vec::new();
        self.with_reader(|db| {
            for chunk in starts.chunks(400) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let sql = format!("SELECT start, data FROM anomaly_signals WHERE series = ? AND start IN ({placeholders})");
                let mut stmt = db.prepare(&sql).map_err(db_error)?;
                let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
                values.push(rusqlite::types::Value::Text(series.to_string()));
                for &s in chunk {
                    values.push(rusqlite::types::Value::Integer(s));
                }
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(values), |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)))
                    .map_err(db_error)?;
                for row in rows {
                    raw_blobs.push(row.map_err(db_error)?);
                }
            }
            Ok(())
        })?;
        for (start, blob) in raw_blobs {
            let Ok(bytes) = decompress(&blob) else {
                continue;
            };
            let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let mut per_round = HashMap::with_capacity(map.len());
            for (addr, val) in map {
                let Some(arr) = val.as_array() else {
                    continue;
                };
                if arr.len() < 9 {
                    continue;
                }
                let at = |i: usize| arr[i].as_i64().unwrap_or(0);
                per_round.insert(
                    addr,
                    RoundSignal {
                        taker_fills: at(0),
                        early60_rev_a_usd: at(1),
                        early60_rev_a_shares: at(2),
                        early60_rev_b_usd: at(3),
                        early60_rev_b_shares: at(4),
                        low30_a_usd: at(5),
                        low30_a_shares: at(6),
                        low30_b_usd: at(7),
                        low30_b_shares: at(8),
                    },
                );
            }
            out.insert(start, per_round);
        }
        Ok(out)
    }

    /// 持久化一次异常盈利报警与触发时的完整快照, 返回新记录 ID。
    pub fn save_anomaly_alert(&self, record: &AnomalyAlertRecord) -> Res<i64> {
        let db = self.db();
        db.execute(
            "INSERT INTO anomaly_alerts (address, level, rules, strategy, triggered_at, window_pnl, roi, tg_sent, snapshot)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                record.address.to_ascii_lowercase(),
                record.level,
                record.rules,
                record.strategy,
                record.triggered_at,
                record.window_pnl,
                record.roi,
                i64::from(record.tg_sent),
                record.snapshot,
            ],
        )
        .map_err(db_error)?;
        let id = db.last_insert_rowid();
        self.alerts_version.fetch_add(1, Ordering::Release);
        // 防止报警历史无限增长: 保留最近 2000 条
        let _ = db.execute(
            "DELETE FROM anomaly_alerts WHERE id NOT IN (SELECT id FROM anomaly_alerts ORDER BY id DESC LIMIT 2000)",
            [],
        );
        Ok(id)
    }

    /// 读出报警历史(按时间倒序); `address` 给了就只查该钱包。
    pub fn list_anomaly_alerts(&self, address: Option<&str>, limit: usize) -> Res<Vec<AnomalyAlertRecord>> {
        let cap = limit.clamp(1, 500) as i64;
        self.with_reader(|db| {
            let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<AnomalyAlertRecord> {
                Ok(AnomalyAlertRecord {
                    id: row.get(0)?,
                    address: row.get(1)?,
                    level: row.get(2)?,
                    rules: row.get(3)?,
                    strategy: row.get(4)?,
                    triggered_at: row.get(5)?,
                    window_pnl: row.get(6)?,
                    roi: row.get(7)?,
                    tg_sent: row.get::<_, i64>(8)? != 0,
                    snapshot: row.get(9)?,
                })
            };
            match address {
                Some(addr) => {
                    let mut stmt = db
                        .prepare_cached(
                            "SELECT id, address, level, rules, strategy, triggered_at, window_pnl, roi, tg_sent, snapshot
                             FROM anomaly_alerts WHERE address = ? ORDER BY triggered_at DESC, id DESC LIMIT ?",
                        )
                        .map_err(db_error)?;
                    let rows = stmt.query_map(params![addr.to_ascii_lowercase(), cap], map_row).map_err(db_error)?;
                    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
                }
                None => {
                    let mut stmt = db
                        .prepare_cached(
                            "SELECT id, address, level, rules, strategy, triggered_at, window_pnl, roi, tg_sent, snapshot
                             FROM anomaly_alerts ORDER BY triggered_at DESC, id DESC LIMIT ?",
                        )
                        .map_err(db_error)?;
                    let rows = stmt.query_map(params![cap], map_row).map_err(db_error)?;
                    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
                }
            }
        })
    }

    /// 按时间窗 [start_sec, end_sec) 与可选等级在 SQL 侧过滤后列出异常报警记录，防止新报警在 LIMIT 截断前挤掉历史窗口内的报警。
    pub fn list_anomaly_alerts_window(
        &self,
        level: Option<i64>,
        start_sec: Option<i64>,
        end_sec: Option<i64>,
        limit: usize,
    ) -> Res<Vec<AnomalyAlertRecord>> {
        let cap = limit.clamp(1, 2000) as i64;
        self.with_reader(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT id, address, level, rules, strategy, triggered_at, window_pnl, roi, tg_sent, snapshot
                     FROM anomaly_alerts
                     WHERE (?1 IS NULL OR level = ?1)
                       AND (?2 IS NULL OR triggered_at >= ?2)
                       AND (?3 IS NULL OR triggered_at < ?3)
                     ORDER BY triggered_at DESC, id DESC
                     LIMIT ?4",
                )
                .map_err(db_error)?;
            let rows = stmt
                .query_map(params![level, start_sec, end_sec, cap], |row| {
                    Ok(AnomalyAlertRecord {
                        id: row.get(0)?,
                        address: row.get(1)?,
                        level: row.get(2)?,
                        rules: row.get(3)?,
                        strategy: row.get(4)?,
                        triggered_at: row.get(5)?,
                        window_pnl: row.get(6)?,
                        roi: row.get(7)?,
                        tg_sent: row.get::<_, i64>(8)? != 0,
                        snapshot: row.get(9)?,
                    })
                })
                .map_err(db_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_error)
        })
    }

    /// 读出全部异常重点追踪名单(小写地址 -> 记录)。
    pub fn load_anomaly_watch(&self) -> Res<HashMap<String, AnomalyWatchRecord>> {
        self.with_reader(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT address, status, first_alert_at, last_alert_at, last_level, last_pnl, last_strategy, last_rules, note
                     FROM anomaly_watch",
                )
                .map_err(db_error)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(AnomalyWatchRecord {
                        address: row.get(0)?,
                        status: row.get(1)?,
                        first_alert_at: row.get(2)?,
                        last_alert_at: row.get(3)?,
                        last_level: row.get(4)?,
                        last_pnl: row.get(5)?,
                        last_strategy: row.get(6)?,
                        last_rules: row.get(7)?,
                        note: row.get(8)?,
                    })
                })
                .map_err(db_error)?;
            let mut out = HashMap::new();
            for row in rows {
                let rec = row.map_err(db_error)?;
                out.insert(rec.address.clone(), rec);
            }
            Ok(out)
        })
    }

    pub fn upsert_anomaly_watch(&self, rec: &AnomalyWatchRecord) -> Res<()> {
        self.db()
            .execute(
                "INSERT OR REPLACE INTO anomaly_watch
                 (address, status, first_alert_at, last_alert_at, last_level, last_pnl, last_strategy, last_rules, note)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    rec.address.to_ascii_lowercase(),
                    rec.status,
                    rec.first_alert_at,
                    rec.last_alert_at,
                    rec.last_level,
                    rec.last_pnl,
                    rec.last_strategy,
                    rec.last_rules,
                    rec.note,
                ],
            )
            .map_err(db_error)?;
        Ok(())
    }

    pub fn delete_anomaly_watch(&self, address: &str) -> Res<()> {
        self.db()
            .execute("DELETE FROM anomaly_watch WHERE address = ?", params![address.to_ascii_lowercase()])
            .map_err(db_error)?;
        Ok(())
    }

    /// 读出缓存的单钱包逐笔成交(解压后的 JSON 数组字符串 + 抓取时间与起始时间戳)。
    pub fn load_wallet_fills(&self, address: &str) -> Res<Option<(i64, i64, Value)>> {
        let found: Option<(i64, i64, Vec<u8>)> = self.with_reader(|db| {
            db.prepare_cached("SELECT fetched_at, from_ts, data FROM wallet_fills WHERE address = ?")
                .map_err(db_error)?
                .query_row(params![address.to_ascii_lowercase()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .optional()
                .map_err(db_error)
        })?;
        let Some((fetched_at, from_ts, blob)) = found else {
            return Ok(None);
        };
        let bytes = decompress(&blob)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|err| data_error("钱包逐笔缓存", err))?;
        Ok(Some((fetched_at, from_ts, value)))
    }

    /// 写入单钱包逐笔成交缓存(自动控制总条数不超过 200 个钱包, 防止库无限膨胀)。
    pub fn save_wallet_fills(&self, address: &str, fetched_at: i64, from_ts: i64, data: &Value) -> Res<()> {
        let blob = compress(&dumps(data, Json::COMPACT));
        let db = self.db();
        db.execute(
            "INSERT OR REPLACE INTO wallet_fills (address, fetched_at, from_ts, data) VALUES (?, ?, ?, ?)",
            params![address.to_ascii_lowercase(), fetched_at, from_ts, blob],
        )
        .map_err(db_error)?;
        let _ = db.execute(
            "DELETE FROM wallet_fills WHERE address NOT IN (SELECT address FROM wallet_fills ORDER BY fetched_at DESC LIMIT 200)",
            [],
        );
        Ok(())
    }

    /// 读出缓存的单钱包链上外部充提记录。
    pub fn load_wallet_funding(&self, address: &str) -> Res<Option<WalletFundingRecord>> {
        let key = address.to_ascii_lowercase();
        let found: Option<(i64, String, String, i64, i64, Vec<u8>)> = self.with_reader(|db| {
            db.prepare_cached("SELECT fetched_at, status, error, scanned, filtered, data FROM wallet_funding WHERE address = ?")
                .map_err(db_error)?
                .query_row(params![key], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)))
                .optional()
                .map_err(db_error)
        })?;
        let Some((fetched_at, status, error, scanned, filtered, blob)) = found else {
            return Ok(None);
        };
        let bytes = decompress(&blob)?;
        let flows: Value = serde_json::from_slice(&bytes).map_err(|err| data_error("链上资金缓存", err))?;
        Ok(Some(WalletFundingRecord {
            address: address.to_ascii_lowercase(),
            fetched_at,
            status,
            error,
            scanned,
            filtered,
            flows,
        }))
    }

    /// 批量读出已缓存的多个钱包链上外部充提记录(供钱包集群资金关联分析复用, 零外网请求)。
    pub fn load_wallet_funding_batch<A: AsRef<str>>(&self, addresses: &[A]) -> Res<HashMap<String, WalletFundingRecord>> {
        let mut out = HashMap::new();
        if addresses.is_empty() {
            return Ok(out);
        }
        let keys: Vec<String> = addresses.iter().map(|a| a.as_ref().to_ascii_lowercase()).collect();
        self.with_reader(|db| {
            for chunk in keys.chunks(400) {
                let sql = format!(
                    "SELECT address, fetched_at, status, error, scanned, filtered, data FROM wallet_funding WHERE address IN ({})",
                    vec!["?"; chunk.len()].join(",")
                );
                let mut stmt = db.prepare(&sql).map_err(db_error)?;
                let mut rows = stmt.query(rusqlite::params_from_iter(chunk.iter())).map_err(db_error)?;
                while let Some(row) = rows.next().map_err(db_error)? {
                    let addr: String = row.get(0).map_err(db_error)?;
                    let blob: Vec<u8> = row.get(6).map_err(db_error)?;
                    if let Ok(bytes) = decompress(&blob) {
                        if let Ok(flows) = serde_json::from_slice::<Value>(&bytes) {
                            out.insert(
                                addr.clone(),
                                WalletFundingRecord {
                                    address: addr,
                                    fetched_at: row.get(1).map_err(db_error)?,
                                    status: row.get(2).map_err(db_error)?,
                                    error: row.get(3).map_err(db_error)?,
                                    scanned: row.get(4).map_err(db_error)?,
                                    filtered: row.get(5).map_err(db_error)?,
                                    flows,
                                },
                            );
                        }
                    }
                }
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// 写入单钱包链上外部充提缓存(上限 500 个钱包, 供异常详情页和集群分析复用)。
    pub fn save_wallet_funding(&self, rec: &WalletFundingRecord) -> Res<()> {
        let blob = compress(&dumps(&rec.flows, Json::COMPACT));
        let db = self.db();
        db.execute(
            "INSERT OR REPLACE INTO wallet_funding (address, fetched_at, status, error, scanned, filtered, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![rec.address.to_ascii_lowercase(), rec.fetched_at, rec.status, rec.error, rec.scanned, rec.filtered, blob],
        )
        .map_err(db_error)?;
        let _ = db.execute(
            "DELETE FROM wallet_funding WHERE address NOT IN (SELECT address FROM wallet_funding ORDER BY fetched_at DESC LIMIT 500)",
            [],
        );
        Ok(())
    }
}

/// 缓存的单钱包 BSC 链上外部 USDT 充提与转账流水。
#[derive(Clone, Debug)]
pub struct WalletFundingRecord {
    pub address: String,
    pub fetched_at: i64,
    /// `ok` / `error`
    pub status: String,
    pub error: String,
    pub scanned: i64,
    pub filtered: i64,
    /// JSON 数组: `[{"direction","counterparty","amountUsdt","timestamp","txHash","isExchangeHot","exchangeName"}]`
    pub flows: Value,
}

/// 一条已落库的异常盈利报警记录。
#[derive(Clone, Debug, PartialEq)]
pub struct AnomalyAlertRecord {
    pub id: i64,
    pub address: String,
    pub level: i64,
    pub rules: String,
    pub strategy: String,
    pub triggered_at: i64,
    pub window_pnl: i64,
    pub roi: Option<f64>,
    pub tg_sent: bool,
    pub snapshot: String,
}

/// 一个异常重点追踪钱包的持久化状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnomalyWatchRecord {
    pub address: String,
    /// `auto` / `pinned` / `ignored`
    pub status: String,
    pub first_alert_at: i64,
    pub last_alert_at: i64,
    pub last_level: i64,
    pub last_pnl: i64,
    pub last_strategy: String,
    pub last_rules: String,
    pub note: String,
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
