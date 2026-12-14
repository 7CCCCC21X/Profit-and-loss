//! HTTP 服务: 一个连接一个线程, 只认 GET / HEAD / POST, 支持长连接。
//!
//! 这一层只管协议: 读请求、写应答、压缩, 以及三道检查(Host、登录、来源)。请求交给谁处理见 routes.rs。
//!
//! 登录: 设了访问密码时, 先在登录页输一次密码, 之后浏览器带着一个签过名的 Cookie(见 `Gate`)。

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ring::{hmac, pbkdf2};
use subtle::ConstantTimeEq as _;

use crate::py;

use super::app::App;
use super::{gunzip, gzip, locked, Fail, Out, Pool, Turn, MAX_BODY};

pub const PAGE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
connect-src 'self' https://graphql.predict.fun; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
/// 登录页用的: 和上面一样严, 只是允许把表单交回看板自己(登录就是交一个表单)
pub const LOGIN_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src data:; \
object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
pub const PUBLIC_URL_ENV: &str = "PREDICT_PUBLIC_URL";
pub const PASSWORD_ENV: &str = "PREDICT_WEB_PASSWORD";
pub const PASSWORD_MIN: usize = 8;
/// 密码不对时等这么久再回答
pub const LOGIN_DELAY: f64 = 0.5;
/// 登录之后浏览器带着的那个 Cookie 的名字
pub const SESSION_COOKIE: &str = "predict_session";
/// 登录一次管多久(秒): 30 天
pub const SESSION_SECONDS: i64 = 30 * 86_400;
/// `LOGIN_WINDOW` 秒之内, 密码最多可以输错这么多次(所有来访的人合在一起算); 再多就先不让登录
pub const LOGIN_TRIES: usize = 30;
pub const LOGIN_WINDOW: f64 = 60.0;
/// 登录的表单最多这么多字节(里面只有一个密码)
pub const MAX_LOGIN_BODY: usize = 4096;
/// 登录成功过的浏览器另外带着的一个 Cookie: 凭它, 这个浏览器输密码的次数单独算(见 `Gate::try_password`)
pub const DEVICE_COOKIE: &str = "predict_device";
/// 这个 Cookie 留多久(秒): 400 天, 浏览器允许的最长时间
pub const DEVICE_SECONDS: i64 = 400 * 86_400;
/// 登录成功过的浏览器, `LOGIN_WINDOW` 秒之内最多可以输错这么多次(每个浏览器各算各的)
pub const DEVICE_TRIES: usize = 10;
/// 最多同时记着多少个"登录成功过的浏览器"输错的次数
const DEVICE_BUCKETS: usize = 256;
/// 从密码的摘要算出"给登录状态签名的钥匙"时, 来回算多少遍: 有人拿到一个 Cookie 想反推密码, 每猜一次都得这么算一遍
const SESSION_KEY_ROUNDS: u32 = 200_000;
/// 一个连接多久没动静就断开(等下一个请求的时候)
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 请求行和请求头: 从收到第一个字节算起, 整个要在这么久之内发完(一点一点慢慢发、占着连接不放的, 到点就断开)
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(15);
/// 请求体: 从请求头收完算起, 整个要在这么久之内发完
pub const BODY_TIMEOUT: Duration = Duration::from_secs(60);
/// 应答说完要断开时, 最多再等对方这么久(把它还在发的读掉), 最多读掉这么多字节
const LINGER: Duration = Duration::from_secs(2);
const LINGER_BYTES: usize = 1024 * 1024;
/// 请求行最长多少字节
pub const MAX_LINE: usize = 16 * 1024;
/// 请求行和所有请求头加在一起最多多少字节
pub const MAX_HEAD: usize = 64 * 1024;
pub const MAX_HEADERS: usize = 100;
/// 同时最多多少个连接(再多的直接拒绝, 免得线程开个没完)
const MAX_CONNECTIONS: usize = 512;
/// 离线快照同时只生成一份: 后来的请求最多排这么久的队, 排队的最多这么多个
pub const SNAPSHOT_WAIT: Duration = Duration::from_secs(30);
pub const SNAPSHOT_LINE: usize = 3;
/// 对外开放又不设访问密码: 要用这个环境变量(或 --no-password)明说
pub const NO_PASSWORD_ENV: &str = "PREDICT_WEB_NO_PASSWORD";

pub fn proxy_hint() -> String {
    format!("看板放在反向代理后面时, 要用启动参数 --public-url(或环境变量 {PUBLIC_URL_ENV})写上网页实际打开的地址")
}

// --------------------------------------------------------------------------- //
// 请求和应答
// --------------------------------------------------------------------------- //
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// GET / HEAD / POST
    pub method: String,
    /// 请求行里的目标(路径和 ? 后面的参数), 原样
    pub target: String,
    /// 整个请求行(记日志用)
    pub line: String,
    /// 应答之后连接要不要留着
    pub keep_alive: bool,
    /// (小写的名字, 值), 按收到的先后
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// 测试里拼一个请求用。
    #[cfg(test)]
    pub fn new(method: &str, target: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            method: method.to_string(),
            target: target.to_string(),
            line: format!("{method} {target} HTTP/1.1"),
            keep_alive: true,
            headers: headers.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect(),
        }
    }

    /// 某个请求头的值(同名的给了几个时取第一个); 没有就是空串。
    /// Host、Content-Length、Content-Type、Origin 这几个不会有同名的: 给了两个的请求读的时候就拒绝了。
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str()).unwrap_or_default()
    }

    /// 有没有这个请求头(值是空的也算有)。
    pub fn has(&self, name: &str) -> bool {
        self.headers.iter().any(|(key, _)| key == name)
    }

    /// 请求是不是带着(还没读的)请求体。
    pub fn has_body(&self) -> bool {
        self.has("transfer-encoding") || (self.has("content-length") && self.header("content-length").parse::<u64>() != Ok(0))
    }

    /// 某个 Cookie 的各个值, 按收到的先后(同名的正常只有一个; 塞一大串来的, 只看前几个)。
    pub fn cookies<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(|(key, _)| key == "cookie")
            .flat_map(|(_, value)| value.split(';'))
            .filter_map(|pair| pair.trim_matches([' ', '\t']).split_once('='))
            .filter(move |(key, _)| *key == name)
            .map(|(_, value)| value)
            .take(8)
    }
}

pub enum Body {
    Owned(Vec<u8>),
    Shared(Arc<Vec<u8>>),
}

impl Body {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Body::Owned(bytes) => bytes,
            Body::Shared(bytes) => bytes,
        }
    }
}

pub struct Reply {
    pub status: u16,
    pub body: Body,
    pub content_type: &'static str,
    /// body 是不是已经用 gzip 压过了
    pub gzipped: bool,
    pub extra: Vec<(&'static str, String)>,
}

impl Reply {
    pub fn new(status: u16, body: Vec<u8>, content_type: &'static str) -> Reply {
        Reply { status, body: Body::Owned(body), content_type, gzipped: false, extra: Vec::new() }
    }
}

/// 请求体读不出来的两种情形。
pub enum BodyError {
    /// 对方没发够就关了
    Short,
    /// 连接出了问题, 或者迟迟不发完
    Gone,
}

/// 一次请求: 请求本身, 加上"接着往下读请求体"的能力。
pub struct Exchange<'a> {
    pub request: &'a Request,
    source: &'a mut dyn Read,
    /// 请求体还没读: 应答后得断开, 否则剩下的字节会被当成下一个请求
    pub unread_body: bool,
}

impl<'a> Exchange<'a> {
    pub fn new(request: &'a Request, source: &'a mut dyn Read) -> Exchange<'a> {
        Exchange { request, source, unread_body: request.has_body() }
    }

    /// 读出 `length` 个字节的请求体。
    pub fn read_body(&mut self, length: usize) -> Result<Vec<u8>, BodyError> {
        let mut raw = vec![0u8; length];
        let mut filled = 0;
        while filled < length {
            match self.source.read(&mut raw[filled..]) {
                Ok(0) => return Err(BodyError::Short),
                Ok(count) => filled += count,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(BodyError::Gone),
            }
        }
        self.unread_body = false;
        Ok(raw)
    }

    /// 读 POST 的 JSON。必须是 application/json(别的网站的表单发不出这种请求), 来源也必须是本页面。
    pub fn read_json(&mut self, gate: &Gate) -> Out<serde_json::Value> {
        let content_type = self.request.header("content-type").split(';').next().map(py::strip).unwrap_or_default().to_lowercase();
        if content_type != "application/json" {
            return Err(Fail::bad("请求体必须是 application/json"));
        }
        gate.check_origin(self.request)?;
        let raw = self.read_sized(MAX_BODY)?;
        serde_json::from_slice(&raw).map_err(|_| Fail::bad("请求体不是合法的 JSON"))
    }

    /// 按 Content-Length 读出整个请求体, 最多 `limit` 个字节。
    pub fn read_sized(&mut self, limit: usize) -> Out<Vec<u8>> {
        if self.request.has("transfer-encoding") {
            return Err(Fail::bad("不支持分块传输的请求体"));
        }
        if !self.request.has("content-length") {
            return Err(Fail::bad("缺少 Content-Length"));
        }
        // 读请求头的时候已经查过: 这里只可能是一串数字(太长的数字放不进 usize, 那也是太大)
        let length = self.request.header("content-length").parse::<usize>().ok().filter(|length| *length <= limit);
        let length = length.ok_or_else(|| Fail::bad("请求体太大"))?;
        match self.read_body(length) {
            Ok(raw) => Ok(raw),
            Err(BodyError::Short) => Err(Fail::bad("请求体不完整")),
            Err(BodyError::Gone) => Err(Fail::Gone),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        303 => "See Other",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        414 => "Request-URI Too Long",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Unknown",
    }
}

fn http_date() -> String {
    jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC).strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// 把应答变成要发出去的字节: (状态行和应答头, 应答体)。请求方不认 gzip 的话先解开, 认的话大一点的应答现压。
pub fn encode(reply: Reply, request: &Request, unread_body: bool) -> (Vec<u8>, Body) {
    let accepts = request.header("accept-encoding").to_lowercase().contains("gzip");
    let Reply { status, mut body, content_type, mut gzipped, extra } = reply;
    if gzipped && !accepts {
        body = Body::Owned(gunzip(body.bytes()).unwrap_or_default());
        gzipped = false;
    } else if !gzipped && accepts && body.bytes().len() > 1024 {
        body = Body::Owned(gzip(body.bytes(), 5));
        gzipped = true;
    }
    let mut head = format!("HTTP/1.1 {status} {}\r\nServer: PredictBoard\r\nDate: {}\r\n", reason(status), http_date());
    let mut put = |name: &str, value: &str| {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    };
    if unread_body {
        put("Connection", "close");
    }
    // "没变"(304)只是告诉浏览器接着用它留着的那份: 不带内容, 也不能带内容的类型和长度(那是留着的那份的)
    if status != 304 {
        put("Content-Type", content_type);
        put("Content-Length", &body.bytes().len().to_string());
        if gzipped {
            put("Content-Encoding", "gzip");
        }
    }
    put("Vary", "Accept-Encoding");
    put("X-Content-Type-Options", "nosniff");
    put("X-Frame-Options", "DENY");
    put("Cross-Origin-Resource-Policy", "same-origin");
    // 这几样个别应答会自己另给(登录页的两样, 脚本和样式的缓存办法): 那就只发它给的, 不能两份都发 ——
    // 两份策略同时生效, 取的是更严的那份
    for (name, usual) in [("Cache-Control", "no-store"), ("Referrer-Policy", "no-referrer"), ("Content-Security-Policy", PAGE_CSP)] {
        if !extra.iter().any(|(given, _)| given.eq_ignore_ascii_case(name)) {
            put(name, usual);
        }
    }
    for (name, value) in &extra {
        put(name, value);
    }
    head.push_str("\r\n");
    (head.into_bytes(), body)
}

// --------------------------------------------------------------------------- //
// 三道检查
// --------------------------------------------------------------------------- //
/// 输一次访问密码的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    /// 密码对
    Granted,
    /// 密码不对
    Wrong,
    /// 最近输错的次数太多, 这一次没有核对。`first`: 这一阵里头一回这样(记一行日志用)
    Busy { first: bool },
}

/// 最近输错密码的那些时刻。
#[derive(Default)]
struct Attempts {
    /// 没登录成功过的浏览器(和别的程序)输错的: 合在一起算
    strangers: VecDeque<Instant>,
    /// 登录成功过的浏览器输错的: 一个浏览器一份(它的编号 -> 时刻)
    devices: HashMap<String, VecDeque<Instant>>,
    /// 上一次因为"输错太多"而说要记日志是什么时候
    warned: Option<Instant>,
}

/// 谁的请求可以进来。
/// 数输错次数用的钟(见 [`Gate::clock`])。
pub type LoginClock = Arc<dyn Fn() -> Instant + Send + Sync>;

pub struct Gate {
    /// 只在本机监听时, Host 必须是这里面的一个; `None` 表示不检查(看板对外开放了)
    pub allowed_hosts: Option<HashSet<String>>,
    /// --public-url 写明的来源
    pub allowed_origins: BTreeSet<String>,
    /// 访问密码的 SHA-256; `None` 表示不要求登录
    pub password_digest: Option<[u8; 32]>,
    /// 给登录状态签名的钥匙。它是从密码的摘要算出来的: 看板重启以后, 已经登录的浏览器不用重新登录; 换了密码就全部失效
    session_key: Option<hmac::Key>,
    /// 密码不对时等多久再回答(不让人很快地一个个试)
    pub login_delay: f64,
    /// `login_window` 秒之内最多可以输错 `login_tries` 次(没登录成功过的浏览器合在一起算)
    pub login_tries: usize,
    pub login_window: f64,
    /// 登录成功过的浏览器, 每一个在 `login_window` 秒之内最多可以输错几次
    pub device_tries: usize,
    /// 数输错次数用的钟。平时就是 `Instant::now`; 测试里换成能拨的钟, 查"一阵子以后恢复"不用真等、也不受机器忙不忙影响
    pub clock: LoginClock,
    attempts: Mutex<Attempts>,
    /// 退出登录时作废的登录凭证: 凭证的摘要 -> 它本来到什么时候(Unix 秒)过期
    revoked: Mutex<HashMap<String, i64>>,
    /// 这个时刻(Unix 秒)以前发出的登录凭证一概不认: 启动时读不出以前退出登录的记录, 就当它们都作废了(大家重新登录一次)
    distrust_before: AtomicI64,
}

impl Gate {
    /// `local`: 实际监听的地址; `public`: 各个 --public-url 解析出来的(来源, 几种 Host 写法)。
    pub fn new(local: SocketAddr, public: &[(String, Vec<String>)], password_digest: Option<[u8; 32]>) -> Gate {
        let port = local.port();
        let mut allowed_hosts: Option<HashSet<String>> = local
            .ip()
            .is_loopback()
            .then(|| [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")].into_iter().collect());
        let mut allowed_origins = BTreeSet::new();
        // 放在反向代理后面时: 浏览器带来的来源是对外的地址, 代理转发过来的 Host 也可能是它
        for (origin, hosts) in public {
            allowed_origins.insert(origin.clone());
            if let Some(allowed) = &mut allowed_hosts {
                allowed.extend(hosts.iter().cloned());
            }
        }
        Gate {
            allowed_hosts,
            allowed_origins,
            session_key: password_digest.as_ref().map(session_key),
            password_digest,
            login_delay: LOGIN_DELAY,
            login_tries: LOGIN_TRIES,
            login_window: LOGIN_WINDOW,
            device_tries: DEVICE_TRIES,
            clock: Arc::new(Instant::now),
            attempts: Mutex::default(),
            revoked: Mutex::default(),
            distrust_before: AtomicI64::new(i64::MIN),
        }
    }

    /// 什么都不拦(测试里用)。
    #[cfg(test)]
    pub fn open() -> Gate {
        Gate {
            allowed_hosts: None,
            allowed_origins: BTreeSet::new(),
            password_digest: None,
            session_key: None,
            login_delay: 0.0,
            login_tries: LOGIN_TRIES,
            login_window: LOGIN_WINDOW,
            device_tries: DEVICE_TRIES,
            clock: Arc::new(Instant::now),
            attempts: Mutex::default(),
            revoked: Mutex::default(),
            distrust_before: AtomicI64::new(i64::MIN),
        }
    }

    /// 只在本机监听时, Host 必须是本机地址(或 --public-url 写明的地址) —— 防止恶意网页通过 DNS 重绑定读到这里的数据。
    pub fn check_host(&self, request: &Request) -> Out<()> {
        match &self.allowed_hosts {
            Some(allowed) if !allowed.contains(&request.header("host").to_lowercase()) => {
                Err(Fail::Forbidden(format!("不接受这个 Host({})", proxy_hint())))
            }
            _ => Ok(()),
        }
    }

    /// 设没设访问密码(设了才要登录)。
    pub fn locked(&self) -> bool {
        self.session_key.is_some()
    }

    /// 核对一次输入的访问密码(两头的空白不算, 和读环境变量时一样)。
    ///
    /// 输错了会等一下再回答; 一阵子里输错得太多, 就连核对都不做了 —— 哪怕这一次是对的, 不然"试密码"照样试得下去。
    ///
    /// 输错的次数分两处记。`device` 是登录成功过的浏览器的编号(见 `known_device`): 这样的浏览器各算各的;
    /// 其余的(没登录成功过的浏览器、别的程序)合在一起算。这样有人在外面不停地试密码、把合在一起的名额用光时,
    /// 平常用的那个浏览器照样能登录 —— 而外面的人拿不到这种编号(它是登录成功以后才发的, 签过名)。
    pub fn try_password(&self, supplied: &str, device: Option<&str>) -> Login {
        let Some(expected) = &self.password_digest else {
            return Login::Wrong;
        };
        let now = (self.clock)();
        let window = self.login_window;
        let expired = |at: &Instant| now.duration_since(*at).as_secs_f64() >= window;
        // 先占一个"输错"的名额, 密码对了再退掉: 这样同时来的一大批也超不过上限
        let device = {
            let mut guard = locked(&self.attempts);
            let attempts = &mut *guard;
            attempts.devices.retain(|_, recent| {
                while recent.front().is_some_and(expired) {
                    recent.pop_front();
                }
                !recent.is_empty()
            });
            // 记不下更多的浏览器了(正常到不了这一步): 这一个就和没登录成功过的一样算
            let device = device.filter(|id| attempts.devices.contains_key(*id) || attempts.devices.len() < DEVICE_BUCKETS);
            let (recent, limit) = match device {
                Some(id) => (attempts.devices.entry(id.to_string()).or_default(), self.device_tries),
                None => (&mut attempts.strangers, self.login_tries),
            };
            while recent.front().is_some_and(expired) {
                recent.pop_front();
            }
            if recent.len() >= limit {
                // 合在一起算的那一份满了才记日志: 多半是有人在试密码。认得的浏览器自己输错太多, 不用记
                let first = device.is_none() && !attempts.warned.is_some_and(|at| !expired(&at));
                if first {
                    attempts.warned = Some(now);
                }
                return Login::Busy { first };
            }
            recent.push_back(now);
            device
        };
        // 比的是摘要: 花的时间和密码对了几位、有多长都没有关系
        let digest = ring::digest::digest(&ring::digest::SHA256, py::strip(supplied).as_bytes());
        if bool::from(digest.as_ref().ct_eq(expected)) {
            // 退掉的是自己占的那一个(按时刻认), 不是别的请求刚占的
            let mut guard = locked(&self.attempts);
            let recent = match device {
                Some(id) => guard.devices.get_mut(id),
                None => Some(&mut guard.strangers),
            };
            if let Some(recent) = recent {
                if let Some(mine) = recent.iter().rposition(|at| *at == now) {
                    recent.remove(mine);
                }
            }
            return Login::Granted;
        }
        std::thread::sleep(Duration::from_secs_f64(self.login_delay.clamp(0.0, 10.0)));
        Login::Wrong
    }

    /// 登录凭证: 写明到什么时候(Unix 秒)为止有效, 再加一个随机的编号, 后面跟着用钥匙签的名。没设密码就没有。
    ///
    /// 编号让每一次登录拿到的凭证都不一样: 退出登录作废的只是那一次登录的凭证, 碰巧在同一秒登录的别的浏览器不受牵连。
    pub fn session_token(&self, expires: i64) -> Option<String> {
        let key = self.session_key.as_ref()?;
        let mut serial = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut serial).ok()?;
        let serial = hex(&serial);
        let tag = hmac::sign(key, signed_text(expires, &serial).as_bytes());
        Some(format!("v2.{expires}.{serial}.{}", hex(tag.as_ref())))
    }

    /// 以前的版本签发的登录凭证的写法(没有编号, 同一秒登录的拿到的是同一个)。现在不再签发, 只是还认:
    /// 更新之前登录的浏览器不用重新登录, 它们的凭证最多 30 天后自己过期。
    #[cfg(test)]
    pub fn old_session_token(&self, expires: i64) -> Option<String> {
        let tag = hmac::sign(self.session_key.as_ref()?, old_signed_text(expires).as_bytes());
        Some(format!("v1.{expires}.{}", hex(tag.as_ref())))
    }

    /// 这个凭证要是这里签发的, 返回它写明的到期时间(Unix 秒)。只认 `session_token` 写出来的那一种写法,
    /// 外加以前的版本签发的那一种(`v1`, 没有编号)。
    fn session_expiry(&self, token: &str) -> Option<i64> {
        let key = self.session_key.as_ref()?;
        let mut parts = token.split('.');
        let (version, expires) = (parts.next()?, parts.next()?);
        let plain = !expires.is_empty() && expires.len() <= 12 && expires.bytes().all(|byte| byte.is_ascii_digit()) && !expires.starts_with('0');
        let expires = plain.then(|| expires.parse::<i64>().ok()).flatten()?;
        let signed = match version {
            "v2" => signed_text(expires, parts.next()?), // 编号写成什么样不用另外查: 它在签名里, 改一个字签名就对不上
            "v1" => old_signed_text(expires),
            _ => return None,
        };
        let (Some(tag), None) = (parts.next(), parts.next()) else {
            return None;
        };
        hmac::verify(key, signed.as_bytes(), &unhex(tag)?).is_ok().then_some(expires)
    }

    /// 这个凭证是不是这里签发的, 还没过期, 也没有因为退出登录而作废(也不是"一概不认"的那个时刻以前发的)。
    pub fn session_valid(&self, token: &str, now: i64) -> bool {
        let distrust = self.distrust_before.load(Ordering::Relaxed);
        self.session_expiry(token).is_some_and(|expires| expires > now && expires - SESSION_SECONDS >= distrust)
            && !locked(&self.revoked).contains_key(&token_digest(token))
    }

    /// 从现在起, 以前发出的登录凭证一概不认(读不出退出登录的记录时用: 宁可大家重新登录一次, 也不放过退出过的凭证)。
    pub fn distrust_earlier(&self, now: i64) {
        self.distrust_before.store(now, Ordering::Relaxed);
    }

    /// 这个请求算不算登录了: 带着一个有效的登录凭证(Cookie)。没设访问密码时, 谁都算。
    pub fn logged_in(&self, request: &Request, now: i64) -> bool {
        !self.locked() || request.cookies(SESSION_COOKIE).any(|token| self.session_valid(token, now))
    }

    /// 登录成功时发给浏览器的 Cookie。`secure`: 页面是经 HTTPS 打开的 —— 那就只许它经 HTTPS 带回来。
    pub fn session_cookie(&self, now: i64, secure: bool) -> Option<String> {
        let token = self.session_token(now + SESSION_SECONDS)?;
        Some(cookie_text(SESSION_COOKIE, &token, "/", SESSION_SECONDS, secure))
    }

    /// 退出登录: 把这个请求带着的登录凭证作废 —— 不只是让这个浏览器把 Cookie 删掉, 别处留着的同一个凭证也不能再用。
    /// 返回新作废的那些(摘要, 到期时间), 调用的人负责把它们存下来(看板重启以后还得记得)。
    pub fn revoke(&self, request: &Request, now: i64) -> Vec<(String, i64)> {
        let mut added = Vec::new();
        let mut revoked = locked(&self.revoked);
        revoked.retain(|_, expires| *expires > now); // 本来就过期了的不用再记
        for token in request.cookies(SESSION_COOKIE) {
            if let Some(expires) = self.session_expiry(token).filter(|expires| *expires > now) {
                let digest = token_digest(token);
                if revoked.insert(digest.clone(), expires).is_none() {
                    added.push((digest, expires));
                }
            }
        }
        added
    }

    /// 启动时把以前作废的登录凭证读回来。
    pub fn restore_revoked(&self, entries: impl IntoIterator<Item = (String, i64)>) {
        locked(&self.revoked).extend(entries);
    }

    /// 给登录成功的浏览器发的"认得它"的凭证: 一个随机的编号, 后面跟着用钥匙签的名。没设密码就没有。
    /// 它不能用来登录, 只决定这个浏览器输错密码的次数记在哪儿(见 `try_password`)。
    pub fn device_token(&self) -> Option<String> {
        let key = self.session_key.as_ref()?;
        let mut id = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut id).ok()?;
        let id = hex(&id);
        let tag = hmac::sign(key, device_text(&id).as_bytes());
        Some(format!("v1.{id}.{}", hex(tag.as_ref())))
    }

    /// 这个请求要是从登录成功过的浏览器来的, 返回那个浏览器的编号。
    pub fn known_device(&self, request: &Request) -> Option<String> {
        let key = self.session_key.as_ref()?;
        request.cookies(DEVICE_COOKIE).find_map(|token| {
            let mut parts = token.split('.');
            let (Some("v1"), Some(id), Some(tag), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
                return None;
            };
            let plain = id.len() == 32 && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
            let tag = unhex(tag)?;
            (plain && hmac::verify(key, device_text(id).as_bytes(), &tag).is_ok()).then(|| id.to_string())
        })
    }

    /// 登录成功时, 给还不认得的浏览器发的那个 Cookie。只在交密码的时候带回来(Path=/login), 平常的请求不带。
    pub fn device_cookie(&self, secure: bool) -> Option<String> {
        Some(cookie_text(DEVICE_COOKIE, &self.device_token()?, "/login", DEVICE_SECONDS, secure))
    }

    /// 浏览器给 POST 带的来源必须是看板自己的页面: 主机就是这次请求的 Host, 或者是 --public-url 写明的地址。
    /// 协议不限 —— 页面经过 HTTPS 反向代理打开时来源是 https 的, 而到这里的请求是 http。
    pub fn check_origin(&self, request: &Request) -> Out<()> {
        let origin = request.header("origin").to_lowercase();
        if origin.is_empty() {
            return Ok(());
        }
        let host = request.header("host").to_lowercase();
        if origin == format!("http://{host}") || origin == format!("https://{host}") || self.allowed_origins.contains(&origin) {
            return Ok(());
        }
        Err(Fail::Forbidden(format!("不接受来自其他网页的请求({})", proxy_hint())))
    }

    /// 浏览器是不是经 HTTPS 打开看板的。看板自己只说 http, 所以只能靠别人说:
    /// 前面的反向代理说了(X-Forwarded-Proto), 或者浏览器带来的来源是 https 的 —— 有一样就算;
    /// 这两样都没说话的时候(代理没配那一行、浏览器也没带来源), 看这次请求的 Host 是不是 --public-url 写明的一个 https 地址。
    /// 只用来决定登录的 Cookie 要不要标上"只走 HTTPS": 该标的没标, Cookie 会跟着明文请求发出去;
    /// 不该标的标了, 用 http 打开看板的浏览器就存不下它(登录不上), 所以有人明说是 http 的时候不去猜。
    pub fn over_https(&self, request: &Request) -> bool {
        let forwarded = request.header("x-forwarded-proto").split(',').next().map(py::strip).unwrap_or_default();
        let origin = request.header("origin").to_ascii_lowercase();
        if forwarded.eq_ignore_ascii_case("https") || origin.starts_with("https://") {
            return true;
        }
        if !forwarded.is_empty() || origin.starts_with("http://") {
            return false;
        }
        let host = request.header("host").to_ascii_lowercase();
        !host.is_empty() && self.allowed_origins.contains(&format!("https://{}", host.strip_suffix(":443").unwrap_or(&host)))
    }
}

/// 让浏览器把登录的 Cookie 删掉(退出登录)。
pub fn expired_cookie(secure: bool) -> String {
    cookie_text(SESSION_COOKIE, "", "/", 0, secure)
}

/// HttpOnly: 页面里的脚本读不到它; SameSite=Lax: 别的网站发起的请求(除了点链接过来)不带它。
fn cookie_text(name: &str, value: &str, path: &str, max_age: i64, secure: bool) -> String {
    format!("{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; SameSite=Lax{}", if secure { "; Secure" } else { "" })
}

/// 登录凭证里被签名的那句话。
fn signed_text(expires: i64, serial: &str) -> String {
    format!("predict-board/session/v2/{expires}/{serial}")
}

/// 以前的版本签发的登录凭证里被签名的那句话(见 `Gate::old_session_token`)。
fn old_signed_text(expires: i64) -> String {
    format!("predict-board/session/v1/{expires}")
}

/// "认得这个浏览器"的凭证里被签名的那句话(和登录凭证的不是一句: 一种凭证冒充不了另一种)。
fn device_text(id: &str) -> String {
    format!("predict-board/device/v1/{id}")
}

/// 登录凭证的摘要: 记"哪些凭证作废了"时用它, 不把凭证本身存下来。
fn token_digest(token: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref())
}

/// 从密码的摘要算出给登录状态签名的钥匙。
fn session_key(digest: &[u8; 32]) -> hmac::Key {
    let mut key = [0u8; 32];
    let rounds = NonZeroU32::new(SESSION_KEY_ROUNDS).unwrap_or(NonZeroU32::MIN);
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, rounds, b"predict-board/session-key/v1", digest, &mut key);
    hmac::Key::new(hmac::HMAC_SHA256, &key)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 64 位小写十六进制 -> 32 个字节; 别的写法一律不认。
fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let raw = text.as_bytes();
    if raw.len() != 64 {
        return None;
    }
    raw.chunks(2).map(|pair| Some((digit(pair[0])? << 4) | digit(pair[1])?)).collect()
}

/// 访问密码(环境变量 PREDICT_WEB_PASSWORD)。没设就是 `None`: 不要求登录。只留摘要, 不留原文。
pub fn password_digest(password: Option<&str>) -> Result<Option<[u8; 32]>, String> {
    let password = py::strip(password.unwrap_or_default());
    if password.is_empty() {
        return Ok(None);
    }
    if password.chars().count() < PASSWORD_MIN {
        return Err(format!("{PASSWORD_ENV} 太短了: 访问密码至少要 {PASSWORD_MIN} 位"));
    }
    let mut digest = [0u8; 32];
    digest.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, password.as_bytes()).as_ref());
    Ok(Some(digest))
}

/// IPv6 地址的缩写形式: 最长的一串 0(至少两段)缩成 `::`, 十六进制小写。
fn compressed(address: Ipv6Addr) -> String {
    let segments = address.segments();
    let (mut best_start, mut best_length) = (0usize, 0usize);
    let mut index = 0;
    while index < segments.len() {
        if segments[index] != 0 {
            index += 1;
            continue;
        }
        let start = index;
        while index < segments.len() && segments[index] == 0 {
            index += 1;
        }
        if index - start > best_length {
            (best_start, best_length) = (start, index - start);
        }
    }
    let hex = |part: &[u16]| part.iter().map(|segment| format!("{segment:x}")).collect::<Vec<_>>().join(":");
    if best_length < 2 {
        return hex(&segments);
    }
    format!("{}::{}", hex(&segments[..best_start]), hex(&segments[best_start + best_length..]))
}

fn is_hostname(host: &str) -> bool {
    let body = host.strip_suffix('.').unwrap_or(host);
    !body.is_empty()
        && body.split('.').all(|label| !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')))
}

/// `--public-url`: 看板放在反向代理后面时, 网页实际打开的地址, 例如 https://board.example.com。
///
/// 返回浏览器会带来的来源(Origin), 和反向代理可能转发过来的几种 Host 写法(带端口的、不带端口的)。
pub fn public_origin(url: &str) -> Result<(String, Vec<String>), String> {
    let problem = || {
        format!(
            "--public-url 应当像 https://board.example.com 这样, 只写到域名(和端口)为止 —— 看板只能放在根路径下: {}",
            py::repr_str(url)
        )
    };
    let text = py::strip(url);
    let (scheme, rest) = text.split_once(':').ok_or_else(problem)?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(problem());
    }
    let rest = rest.strip_prefix("//").ok_or_else(problem)?;
    let (netloc, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    // 后面只能是空的或者一个 "/"(问号、井号后面空着的也算空)
    let (before, fragment) = tail.split_once('#').unwrap_or((tail, ""));
    let (path, query) = before.split_once('?').unwrap_or((before, ""));
    if !matches!(path, "" | "/") || !query.is_empty() || !fragment.is_empty() || netloc.contains('@') {
        return Err(problem());
    }
    // 方括号里只能是 IPv6 地址
    let (host, port, bracketed) = match netloc.strip_prefix('[') {
        Some(rest) => {
            let (inside, after) = rest.split_once(']').ok_or_else(problem)?;
            let port = match after {
                "" => "",
                after => after.strip_prefix(':').ok_or_else(problem)?,
            };
            (inside, port, true)
        }
        None if netloc.contains(['[', ']']) => return Err(problem()),
        None => {
            let (host, port) = netloc.split_once(':').unwrap_or((netloc, ""));
            (host, port, false)
        }
    };
    let default = if scheme == "https" { 443 } else { 80 };
    let port: u32 = match port {
        "" => default,
        digits if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            // 前面的 0 不算; 再长的数字也只看大小
            match digits.trim_start_matches('0') {
                "" => 0,
                value if value.len() <= 5 => value.parse::<u32>().ok().filter(|port| *port <= 65535).ok_or_else(problem)?,
                _ => return Err(problem()),
            }
        }
        _ => return Err(problem()),
    };
    let mut host = host.to_lowercase();
    if !host.is_ascii() {
        // 中文域名: 浏览器发过来的是转写后的 xn-- 形式
        host = idna::domain_to_ascii(&host).map_err(|_| problem())?;
    }
    if bracketed {
        host = format!("[{}]", compressed(host.parse::<Ipv6Addr>().map_err(|_| problem())?));
    } else if !is_hostname(&host) {
        return Err(problem());
    }
    let origin = if port == default { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:{port}") };
    let with_port = format!("{host}:{port}");
    Ok((origin, vec![host, with_port]))
}

// --------------------------------------------------------------------------- //
// 读请求
// --------------------------------------------------------------------------- //
/// 各个环节最多等多久。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Patience {
    /// 等下一个请求的第一个字节
    pub idle: Duration,
    /// 请求行和请求头: 从第一个字节算起, 整个发完
    pub head: Duration,
    /// 请求体: 从请求头收完算起, 整个发完
    pub body: Duration,
}

impl Default for Patience {
    fn default() -> Patience {
        Patience { idle: IDLE_TIMEOUT, head: HEAD_TIMEOUT, body: BODY_TIMEOUT }
    }
}

/// 从连接上读, 带一个期限: 到了那个时刻还没读到, 就不再等。
/// 只给"每一次读"设超时是不够的: 隔一会儿发一个字节, 每一次都不超时, 连接(和它占着的线程)就一直放不掉。
struct Timed {
    stream: TcpStream,
    deadline: Instant,
    /// 最近一次没读到, 是不是因为到了期限
    expired: bool,
}

impl Timed {
    /// 从现在起, 最多再等这么久。
    fn within(&mut self, patience: Duration) {
        self.deadline = Instant::now() + patience;
        self.expired = false;
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.expired = true;
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        let outcome = self.stream.read(buffer);
        if let Err(err) = &outcome {
            self.expired = matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
        }
        outcome
    }
}

/// 一个请求读不出来的几种情形。
#[derive(Debug, PartialEq)]
enum Broken {
    /// 对方关了连接, 或者连接出了问题: 什么也不用回
    Closed,
    /// 请求不合规矩: 回这个状态码和说明, 然后断开
    Reject(u16, String),
}

/// 一行读不出来的几种情形。
enum LineFault {
    /// 没发完连接就关了、连接出了问题, 或者等到期限也没发完
    Closed,
    /// 超过了允许的字节数
    TooLong,
    /// 不是以 \r\n 结尾的
    Ending,
}

/// 请求行和请求头按 Latin-1 读(每个字节就是一个字符), 和浏览器、反向代理的做法一致。
fn latin1(raw: &[u8]) -> String {
    raw.iter().map(|byte| char::from(*byte)).collect()
}

/// 读一行, 返回去掉结尾的 \r\n 之后的内容。连同 \r\n 在内最多 `limit` 个字节。
fn read_line(reader: &mut impl BufRead, limit: usize) -> Result<Vec<u8>, LineFault> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(LineFault::Closed),
        };
        if available.is_empty() {
            return Err(LineFault::Closed); // 一行没发完就关了: 不能当它是完整的
        }
        let (taken, done) = match memchr::memchr(b'\n', available) {
            Some(position) => (position + 1, true),
            None => (available.len(), false),
        };
        if line.len() + taken > limit {
            return Err(LineFault::TooLong);
        }
        line.extend_from_slice(&available[..taken]);
        reader.consume(taken);
        if done {
            line.pop();
            // 只认 \r\n: 光一个 \n 也算换行的话, 前面的反向代理和这里对"一个请求到哪儿结束"可能看法不一
            return if line.pop() == Some(b'\r') { Ok(line) } else { Err(LineFault::Ending) };
        }
    }
}

/// 请求方法、请求头的名字里可以出现的字符(RFC 9110 的 token)。
fn is_token(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

fn malformed(message: &str) -> Broken {
    Broken::Reject(400, message.to_string())
}

/// 这几个请求头只能有一个。给了两个的话, 前面的反向代理和这里可能各认各的(一个认前一个, 一个认后一个), 所以一律不接。
const SINGLE_HEADERS: [&str; 5] = ["host", "content-length", "content-type", "origin", "transfer-encoding"];

/// 读出请求行和请求头。写法上有一点含糊的都不接(回 400, 然后断开), 不去猜对方的意思 ——
/// 猜的结果要是和前面那层反向代理猜的不一样, 就可能被人利用。
fn parse_head(reader: &mut impl BufRead) -> Result<Request, Broken> {
    // 请求行和请求头加在一起还能有多少字节
    let mut left = MAX_HEAD;
    // 请求行。它前面多出来的一个空行不算错(有的客户端会在请求体后面多发一个换行)
    let mut spare = true;
    let raw = loop {
        let raw = match read_line(reader, left.min(MAX_LINE)) {
            Ok(raw) => raw,
            Err(LineFault::Closed) => return Err(Broken::Closed),
            Err(LineFault::TooLong) => return Err(Broken::Reject(414, "请求行太长".into())),
            Err(LineFault::Ending) => return Err(malformed("请求行不合规矩")),
        };
        left -= raw.len() + 2;
        if !(raw.is_empty() && std::mem::take(&mut spare)) {
            break raw;
        }
    };
    let line = latin1(&raw);
    // 方法、地址、版本, 中间各隔一个空格
    let mut words = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (words.next(), words.next(), words.next(), words.next()) else {
        return Err(malformed("请求行不合规矩"));
    };
    // 地址里只能是看得见的 ASCII 字符(别的字符浏览器会写成 %XX)
    if !is_token(method) || target.is_empty() || !target.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(malformed("请求行不合规矩"));
    }
    let minor = match version.as_bytes() {
        [b'H', b'T', b'T', b'P', b'/', b'1', b'.', minor @ b'0'..=b'9'] => minor - b'0',
        [b'H', b'T', b'T', b'P', b'/', b'0'..=b'9', b'.', b'0'..=b'9'] => return Err(Broken::Reject(505, "只支持 HTTP/1.x".into())),
        _ => return Err(malformed("请求行里的协议版本不对")),
    };
    let mut request = Request { method: method.to_string(), target: target.to_string(), line: line.clone(), keep_alive: minor >= 1, headers: Vec::new() };
    loop {
        let raw = match read_line(reader, left) {
            Ok(raw) => raw,
            Err(LineFault::Closed) => return Err(Broken::Closed),
            Err(LineFault::TooLong) => return Err(Broken::Reject(431, "请求头太大".into())),
            Err(LineFault::Ending) => return Err(malformed("请求头不合规矩")),
        };
        left -= raw.len() + 2;
        if raw.is_empty() {
            break;
        }
        // 以空白开头的一行是"折行"(接在上一个请求头的后面): 早就废弃了, 浏览器不会发
        if matches!(raw[0], b' ' | b'\t') {
            return Err(malformed("不接受折行的请求头"));
        }
        // 名字和冒号之间不能有空白; 值里不能有控制字符
        let Some(colon) = memchr::memchr(b':', &raw) else {
            return Err(malformed("请求头不合规矩"));
        };
        let (name, value) = (latin1(&raw[..colon]), latin1(&raw[colon + 1..]));
        let value = value.trim_matches([' ', '\t']);
        if !is_token(&name) || value.chars().any(|ch| ch.is_ascii_control() && ch != '\t') {
            return Err(malformed("请求头不合规矩"));
        }
        if request.headers.len() >= MAX_HEADERS {
            return Err(Broken::Reject(431, "请求头太多".into()));
        }
        request.headers.push((name.to_ascii_lowercase(), value.to_string()));
    }
    for name in SINGLE_HEADERS {
        if request.headers.iter().filter(|(key, _)| key == name).count() > 1 {
            return Err(malformed(&format!("请求头 {name} 给了不止一个")));
        }
    }
    // HTTP/1.1 的请求必须写明 Host; 里面只能是主机名(或地址)和端口
    let host_fits = request.header("host").bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-_:[]".contains(&byte));
    if (minor >= 1 && !request.has("host")) || !host_fits {
        return Err(malformed("请求头 Host 不合规矩"));
    }
    if request.has("content-length") {
        // 只能是一串数字: "+5"、"5, 5"、"0x10" 这些各家读出来的数不一样
        let length = request.header("content-length");
        if length.is_empty() || length.len() > 15 || !length.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(malformed("请求头 Content-Length 不合规矩"));
        }
        if request.has("transfer-encoding") {
            return Err(malformed("请求体有多长, 请求里有两种说法"));
        }
    }
    let (mut close, mut keep) = (false, false);
    for (_, value) in request.headers.iter().filter(|(name, _)| name == "connection") {
        for word in value.split(',') {
            match word.trim_matches([' ', '\t']).to_ascii_lowercase().as_str() {
                "close" => close = true,
                "keep-alive" => keep = true,
                _ => {}
            }
        }
    }
    request.keep_alive = !close && (keep || minor >= 1);
    if !matches!(request.method.as_str(), "GET" | "HEAD" | "POST") {
        return Err(Broken::Reject(501, format!("不支持的请求方法: {}", py::repr_str(py::head(&request.method, 40)))));
    }
    Ok(request)
}

/// 等下一个请求, 读出它的请求行和请求头。
fn read_request(reader: &mut BufReader<Timed>, patience: &Patience) -> Result<Request, Broken> {
    // 等第一个字节: 长连接上迟迟没有下一个请求, 就悄悄断开
    reader.get_mut().within(patience.idle);
    loop {
        match reader.fill_buf() {
            Ok([]) => return Err(Broken::Closed),
            Ok(_) => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(Broken::Closed),
        }
    }
    // 从这一刻起, 整个请求头要在限定的时间里发完
    reader.get_mut().within(patience.head);
    match parse_head(reader) {
        Err(Broken::Closed) if reader.get_ref().expired => Err(Broken::Reject(408, "请求头迟迟没有发完".into())),
        outcome => outcome,
    }
}

// --------------------------------------------------------------------------- //
// 服务
// --------------------------------------------------------------------------- //
/// 这个网站: 应用, 加上谁的请求可以进来。
pub struct Site {
    pub app: Arc<App>,
    pub gate: Gate,
    /// 把每一个网页请求都写到运行窗口里
    pub verbose: bool,
    /// 读请求时各个环节最多等多久
    pub patience: Patience,
    /// 同时只生成一份离线快照(生成一份要把那几天的榜单逐天展开, 很占内存); 后来的排队等
    pub snapshots: Turn,
    /// 重分析接口(/api/roundclusters、/api/cohorts、/api/pair)同时最多跑 4 个, 防止压满 CPU 与 SQLite 读池
    pub analytics: Pool,
}

impl Site {
    pub fn new(app: Arc<App>, gate: Gate, verbose: bool) -> Site {
        Site {
            app,
            gate,
            verbose,
            patience: Patience::default(),
            snapshots: Turn::new(SNAPSHOT_WAIT, SNAPSHOT_LINE),
            analytics: Pool::new(4, Duration::from_secs(10), 12),
        }
    }
}

/// 启动不了的两种情形。
#[derive(Debug)]
pub enum Refusal {
    /// 参数不对(--public-url 写错了、密码太短、对外开放却没设密码、端口被占用)
    Usage(String),
    /// 系统不让(比如地址绑不上)
    Io(std::io::Error),
}

/// 怎么监听。
#[derive(Clone, Default)]
pub struct Listening {
    pub host: String,
    /// 端口; 给 0 的话由系统挑一个
    pub port: u16,
    /// --public-url 写的地址
    pub public_urls: Vec<String>,
    /// 访问密码的原文; 没设就是 `None`
    pub password: Option<String>,
    /// 对外开放又没设访问密码时也照样启动(--no-password): 前面另有访问控制
    pub no_password: bool,
    /// 把每一个网页请求都写到运行窗口里
    pub verbose: bool,
}

pub struct Server {
    listener: TcpListener,
    pub site: Arc<Site>,
    /// 实际监听的地址
    pub address: SocketAddr,
    stopping: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
}

/// 记日志时把控制字符写成 \xNN, 免得请求里的怪字符弄乱运行窗口。
fn printable(text: &str) -> String {
    text.chars().map(|ch| if ch.is_control() { format!("\\x{:02x}", ch as u32) } else { ch.to_string() }).collect()
}

/// 看板要是对外开放的, 说出是怎么个开放法(监听的不是本机地址, 或者写了对外的地址); 只有本机能访问就是 `None`。
pub fn exposure(host: &str, addresses: &[SocketAddr], public: &[(String, Vec<String>)]) -> Option<String> {
    if addresses.iter().any(|address| !address.ip().is_loopback()) {
        Some(format!("看板监听的 {host} 不是本机地址(别的机器也能连上)"))
    } else if let Some((origin, _)) = public.first() {
        Some(format!("看板写了对外的地址 {origin}/(放在反向代理后面)"))
    } else {
        None
    }
}

impl Server {
    /// 按 `listening` 说的监听。
    ///
    /// 对外开放(监听的不是本机地址, 或者写了 --public-url)而又没设访问密码的, 不启动 —— 那样能连上的人都能看、能改;
    /// 确实要这样(前面另有访问控制)得明说: --no-password。
    pub fn open(listening: &Listening, app: Arc<App>) -> Result<Server, Refusal> {
        // 写错了就直接报错, 不要先把端口占上
        let mut public = Vec::new();
        for url in &listening.public_urls {
            public.push(public_origin(url).map_err(Refusal::Usage)?);
        }
        let digest = password_digest(listening.password.as_deref()).map_err(Refusal::Usage)?;
        let port = listening.port;
        let mut addresses: Vec<SocketAddr> = (listening.host.trim_matches(['[', ']']), port).to_socket_addrs().map_err(Refusal::Io)?.collect();
        addresses.sort_by_key(|address| !address.is_ipv4()); // localhost 两种都能解析出来时先用 IPv4
        if let (None, false, Some(how)) = (&digest, listening.no_password, exposure(&listening.host, &addresses, &public)) {
            return Err(Refusal::Usage(format!(
                "{how}, 却没有设访问密码: 这样能连上的人都能打开它、修改观察列表、触发数据拉取, 所以不启动。\n\
                 请设置环境变量 {PASSWORD_ENV}(至少 {PASSWORD_MIN} 位)。前面已经另有访问控制(反向代理的密码、IP 白名单、VPN)、\
                 确实不要密码的, 加上 --no-password(或者设环境变量 {NO_PASSWORD_ENV}=1)"
            )));
        }
        let listener = TcpListener::bind(&addresses[..]).map_err(|err| match err.kind() {
            std::io::ErrorKind::AddrInUse => Refusal::Usage(format!(
                "端口 {port} 已经被占用(是不是已经开着一个看板?), 可以换一个: --port {}",
                if port == u16::MAX { port - 1 } else { port + 1 }
            )),
            _ => Refusal::Io(err),
        })?;
        let address = listener.local_addr().map_err(Refusal::Io)?;
        let gate = Gate::new(address, &public, digest);
        if gate.locked() {
            // 以前退出登录时作废的登录凭证: 重启以后照样不认
            match app.engine.cache.signed_out(app.engine.now() as i64) {
                Ok(entries) => gate.restore_revoked(entries),
                Err(err) => {
                    // 不知道哪些凭证退出过: 这次启动以前发的一概不认, 大家重新登录一次(不能让退出过的凭证又能用)
                    gate.distrust_earlier(app.engine.now() as i64);
                    (app.log)(&format!("[注意] 读不出以前退出登录的记录, 为了安全, 这次启动以前的登录都作废了(要重新输一次密码): {err}"));
                }
            }
        }
        let site = Arc::new(Site::new(app, gate, listening.verbose));
        Ok(Server { listener, site, address, stopping: Arc::new(AtomicBool::new(false)), connections: Arc::new(AtomicUsize::new(0)) })
    }

    /// 浏览器里打开用的地址。
    pub fn url(&self) -> String {
        let shown: IpAddr = if self.address.ip().is_unspecified() { IpAddr::from([127, 0, 0, 1]) } else { self.address.ip() };
        format!("http://{}/", SocketAddr::new(shown, self.address.port()))
    }

    /// 一直接受连接, 直到 `stop()` 被调用。
    pub fn serve(&self) {
        struct ConnGuard(Arc<AtomicUsize>);
        impl Drop for ConnGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        for incoming in self.listener.incoming() {
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            let Ok(stream) = incoming else {
                // 一时接不了(比如打开的文件太多了): 歇一下再接, 不要空转
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            if self.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                self.connections.fetch_sub(1, Ordering::SeqCst);
                continue; // 连接太多: 这一个直接关掉
            }
            let (site, connections) = (self.site.clone(), self.connections.clone());
            let spawned = super::spawn("predict-http", move || {
                let _guard = ConnGuard(connections);
                serve_connection(&site, stream);
            });
            if spawned.is_err() {
                // 线程开不出来: 这个连接随着没跑起来的那段代码一起关掉了
                self.connections.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// 让 `serve()` 返回(可以在别的线程里调用)。
    pub fn stopper(&self) -> impl Fn() + Send + Sync + 'static {
        let (stopping, address) = (self.stopping.clone(), self.address);
        move || {
            stopping.store(true, Ordering::SeqCst);
            // serve() 正等着下一个连接: 自己连一下把它叫醒
            let target: IpAddr = match address.ip() {
                ip if ip.is_unspecified() && ip.is_ipv4() => IpAddr::from([127, 0, 0, 1]),
                ip if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            let _ = TcpStream::connect_timeout(&SocketAddr::new(target, address.port()), Duration::from_secs(1));
        }
    }
}

fn reject(stream: &mut TcpStream, status: u16, message: &str) {
    let body = format!("{message}\n");
    let head = format!(
        "HTTP/1.1 {status} {}\r\nServer: PredictBoard\r\nDate: {}\r\nConnection: close\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
        reason(status),
        http_date(),
        body.len()
    );
    let _ = stream.write_all(format!("{head}{body}").as_bytes());
}

/// 话说完了要断开, 可对方也许还在发(没读的请求体、没发完的请求头)。这时直接关连接的话, 系统会因为还有没读的字节
/// 给对方发一个"复位", 对方可能连刚才的应答都收不到。所以先告诉对方这边不再发了, 再把它还在发的读掉扔掉
/// (不多等, 也不多读), 然后才关。
fn linger(stream: &TcpStream, reader: &mut BufReader<Timed>) {
    let _ = stream.shutdown(Shutdown::Write);
    reader.get_mut().within(LINGER);
    let mut left = LINGER_BYTES;
    while left > 0 {
        match reader.fill_buf() {
            Ok(available) if !available.is_empty() => {
                let count = available.len();
                left = left.saturating_sub(count);
                reader.consume(count);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            _ => return,
        }
    }
}

fn serve_connection(site: &Site, mut stream: TcpStream) {
    let _ = stream.set_write_timeout(Some(IDLE_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let peer = stream.peer_addr().map(|address| address.ip().to_string()).unwrap_or_else(|_| "?".into());
    let Ok(reading) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::with_capacity(16 * 1024, Timed { stream: reading, deadline: Instant::now(), expired: false });
    loop {
        let request = match read_request(&mut reader, &site.patience) {
            Ok(request) => request,
            Err(Broken::Closed) => return,
            Err(Broken::Reject(status, message)) => {
                reject(&mut stream, status, &message);
                linger(&stream, &mut reader);
                return;
            }
        };
        // 请求体(有的话)从现在起要在限定的时间里发完
        reader.get_mut().within(site.patience.body);
        if request.keep_alive && request.header("expect").eq_ignore_ascii_case("100-continue") && stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
            return;
        }
        let mut exchange = Exchange::new(&request, &mut reader);
        let Some(reply) = super::routes::respond(site, &mut exchange) else {
            return; // 对方中途断开或迟迟不发完: 不算服务出错
        };
        let unread_body = exchange.unread_body;
        let status = reply.status;
        let (mut head, body) = encode(reply, &request, unread_body);
        if site.verbose {
            eprintln!("{peer} - \"{}\" {status} -", printable(&request.line));
        }
        let body: &[u8] = if request.method == "HEAD" { &[] } else { body.bytes() };
        // 小的应答连头带体一次发出去; 大的分两次发, 不为了拼成一块把应答体再抄一遍
        let sent = if body.len() <= 64 * 1024 {
            head.extend_from_slice(body);
            stream.write_all(&head)
        } else {
            stream.write_all(&head).and_then(|()| stream.write_all(body))
        };
        if sent.is_err() || stream.flush().is_err() {
            return;
        }
        if unread_body {
            linger(&stream, &mut reader);
            return;
        }
        if !request.keep_alive {
            return;
        }
    }
}

/// `urllib.parse.unquote`: `%XX` 还原成字节, 再按 UTF-8 读(读不出来的地方用替换字符)。
pub fn unquote(text: &str) -> String {
    percent_encoding::percent_decode_str(text).decode_utf8_lossy().into_owned()
}

/// 请求目标 -> (路径, 参数)。路径不做 `%XX` 还原; 参数里同一个名字给了几次的取最后一次, 空着的不算。
pub fn split_target(target: &str) -> (String, super::Params) {
    // 代理有时会发来带协议和主机的完整地址: 只看路径以后的部分
    let lowered = target.get(..8).unwrap_or(target).to_ascii_lowercase();
    let mut rest = target;
    for scheme in ["http://", "https://"] {
        if lowered.starts_with(scheme) {
            let after = &target[scheme.len()..];
            rest = &after[after.find(['/', '?', '#']).unwrap_or(after.len())..];
        }
    }
    // 连着几个斜杠开头的, 当成一个
    let collapsed;
    if rest.starts_with("//") {
        collapsed = format!("/{}", rest.trim_start_matches('/'));
        rest = &collapsed;
    }
    let rest = rest.split_once('#').map(|(before, _)| before).unwrap_or(rest);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut params = super::Params::new();
    for pair in query.split('&') {
        if let Some((name, value)) = pair.split_once('=') {
            if !value.is_empty() {
                params.insert(unquote(&name.replace('+', " ")), unquote(&value.replace('+', " ")));
            }
        }
    }
    (path.to_string(), params)
}
