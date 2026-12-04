//! HTTP 服务: 一个连接一个线程, 只认 GET / HEAD / POST, 支持长连接。
//!
//! 这一层只管协议: 读请求、写应答、压缩, 以及三道检查(Host、登录、来源)。请求交给谁处理见 routes.rs。
//!
//! 登录: 设了访问密码时, 先在登录页输一次密码, 之后浏览器带着一个签过名的 Cookie(见 `Gate`)。

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ring::{hmac, pbkdf2};
use subtle::ConstantTimeEq as _;

use crate::py;

use super::app::App;
use super::{gunzip, gzip, Fail, Out, MAX_BODY};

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
/// 从密码的摘要算出"给登录状态签名的钥匙"时, 来回算多少遍: 有人拿到一个 Cookie 想反推密码, 每猜一次都得这么算一遍
const SESSION_KEY_ROUNDS: u32 = 200_000;
/// 一个连接多久没动静就断开
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 请求行、每一行请求头最长多少字节
const MAX_LINE: usize = 65536;
const MAX_HEADERS: usize = 100;
/// 同时最多多少个连接(再多的直接拒绝, 免得线程开个没完)
const MAX_CONNECTIONS: usize = 512;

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
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str()).unwrap_or_default()
    }

    /// 请求是不是带着(还没读的)请求体。
    pub fn has_body(&self) -> bool {
        let length = self.header("content-length");
        !self.header("transfer-encoding").is_empty() || py::strip(if length.is_empty() { "0" } else { length }) != "0"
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
        if !self.request.header("transfer-encoding").is_empty() {
            return Err(Fail::bad("不支持分块传输的请求体"));
        }
        let length = py::parse_int(self.request.header("content-length")).ok_or_else(|| Fail::bad("缺少 Content-Length"))?;
        let length = usize::try_from(length).ok().filter(|length| *length <= limit).ok_or_else(|| Fail::bad("请求体太大"))?;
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
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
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
    put("Content-Type", content_type);
    put("Content-Length", &body.bytes().len().to_string());
    if gzipped {
        put("Content-Encoding", "gzip");
    }
    put("Vary", "Accept-Encoding");
    put("Cache-Control", "no-store");
    put("X-Content-Type-Options", "nosniff");
    put("X-Frame-Options", "DENY");
    put("Cross-Origin-Resource-Policy", "same-origin");
    // 这两样个别应答(登录页)会自己另给: 那就只发它给的, 不能两份都发 —— 两份策略同时生效, 取的是更严的那份
    for (name, usual) in [("Referrer-Policy", "no-referrer"), ("Content-Security-Policy", PAGE_CSP)] {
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
    recent: VecDeque<Instant>,
    /// 上一次因为"输错太多"而说要记日志是什么时候
    warned: Option<Instant>,
}

/// 谁的请求可以进来。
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
    /// `login_window` 秒之内最多可以输错 `login_tries` 次
    pub login_tries: usize,
    pub login_window: f64,
    attempts: Mutex<Attempts>,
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
            attempts: Mutex::default(),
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
            attempts: Mutex::default(),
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
    /// 输错了会等一下再回答; 一阵子里输错得太多(所有人合在一起算), 就连核对都不做了 —— 哪怕这一次是对的,
    /// 不然"试密码"照样试得下去。
    pub fn try_password(&self, supplied: &str) -> Login {
        let Some(expected) = &self.password_digest else {
            return Login::Wrong;
        };
        // 先占一个"输错"的名额, 密码对了再退掉: 这样同时来的一大批也超不过上限
        {
            let mut attempts = self.attempts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            let expired = |at: &Instant| now.duration_since(*at).as_secs_f64() >= self.login_window;
            while attempts.recent.front().is_some_and(expired) {
                attempts.recent.pop_front();
            }
            if attempts.recent.len() >= self.login_tries {
                let first = !attempts.warned.is_some_and(|at| !expired(&at));
                if first {
                    attempts.warned = Some(now);
                }
                return Login::Busy { first };
            }
            attempts.recent.push_back(now);
        }
        // 比的是摘要: 花的时间和密码对了几位、有多长都没有关系
        let digest = ring::digest::digest(&ring::digest::SHA256, py::strip(supplied).as_bytes());
        if bool::from(digest.as_ref().ct_eq(expected)) {
            self.attempts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).recent.pop_back();
            return Login::Granted;
        }
        std::thread::sleep(Duration::from_secs_f64(self.login_delay.clamp(0.0, 10.0)));
        Login::Wrong
    }

    /// 登录凭证: 写明到什么时候(Unix 秒)为止有效, 后面跟着用钥匙签的名。没设密码就没有。
    pub fn session_token(&self, expires: i64) -> Option<String> {
        let key = self.session_key.as_ref()?;
        let tag = hmac::sign(key, signed_text(expires).as_bytes());
        Some(format!("v1.{expires}.{}", hex(tag.as_ref())))
    }

    /// 这个凭证是不是这里签发的, 而且还没过期。只认 `session_token` 写出来的那一种写法。
    pub fn session_valid(&self, token: &str, now: i64) -> bool {
        let Some(key) = &self.session_key else {
            return false;
        };
        let mut parts = token.split('.');
        let (Some("v1"), Some(expires), Some(tag), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let plain = !expires.is_empty() && expires.len() <= 12 && expires.bytes().all(|byte| byte.is_ascii_digit()) && !expires.starts_with('0');
        let (Some(expires), Some(tag)) = (plain.then(|| expires.parse::<i64>().ok()).flatten(), unhex(tag)) else {
            return false;
        };
        hmac::verify(key, signed_text(expires).as_bytes(), &tag).is_ok() && expires > now
    }

    /// 这个请求算不算登录了: 带着一个有效的登录凭证(Cookie)。没设访问密码时, 谁都算。
    pub fn logged_in(&self, request: &Request, now: i64) -> bool {
        if !self.locked() {
            return true;
        }
        request
            .headers
            .iter()
            .filter(|(name, _)| name == "cookie")
            .flat_map(|(_, value)| value.split(';'))
            .filter_map(|pair| pair.trim_matches([' ', '\t']).split_once('='))
            .filter(|(name, _)| *name == SESSION_COOKIE)
            .take(8) // 同名的 Cookie 正常只有一个; 塞一大串来的, 只看前几个
            .any(|(_, token)| self.session_valid(token, now))
    }

    /// 登录成功时发给浏览器的 Cookie。`secure`: 页面是经 HTTPS 打开的 —— 那就只许它经 HTTPS 带回来。
    pub fn session_cookie(&self, now: i64, secure: bool) -> Option<String> {
        Some(cookie_text(&self.session_token(now + SESSION_SECONDS)?, SESSION_SECONDS, secure))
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
}

/// 让浏览器把登录的 Cookie 删掉(退出登录)。
pub fn expired_cookie(secure: bool) -> String {
    cookie_text("", 0, secure)
}

/// HttpOnly: 页面里的脚本读不到它; SameSite=Lax: 别的网站发起的请求(除了点链接过来)不带它。
fn cookie_text(value: &str, max_age: i64, secure: bool) -> String {
    format!("{SESSION_COOKIE}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{}", if secure { "; Secure" } else { "" })
}

/// 浏览器是不是经 HTTPS 打开看板的: 前面的反向代理这么说了, 或者浏览器带来的来源就是 https 的。
/// (看板自己只说 http; 这里只用来决定登录的 Cookie 要不要标上"只走 HTTPS"。)
pub fn over_https(request: &Request) -> bool {
    let forwarded = request.header("x-forwarded-proto").split(',').next().map(py::strip).unwrap_or_default();
    forwarded.eq_ignore_ascii_case("https") || request.header("origin").to_ascii_lowercase().starts_with("https://")
}

/// 凭证里被签名的那句话。
fn signed_text(expires: i64) -> String {
    format!("predict-board/session/v1/{expires}")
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
/// 一个请求读不出来的几种情形。
enum Broken {
    /// 对方关了连接, 或者连接出了问题: 什么也不用回
    Closed,
    /// 请求不合规矩: 回这个状态码和说明, 然后断开
    Reject(u16, String),
}

/// 请求行和请求头按 Latin-1 读(每个字节就是一个字符), 和浏览器、反向代理的做法一致。
fn latin1(raw: &[u8]) -> String {
    raw.iter().map(|byte| char::from(*byte)).collect()
}

/// 读一行(含结尾的换行); 读到头了返回 `None`。超过 `limit` 个字节还没换行返回 `Err(true)`。
fn read_line(reader: &mut impl BufRead, limit: usize) -> Result<Option<Vec<u8>>, bool> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(false),
        };
        if available.is_empty() {
            return Ok(if line.is_empty() { None } else { Some(line) });
        }
        let (taken, done) = match memchr::memchr(b'\n', available) {
            Some(position) => (position + 1, true),
            None => (available.len(), false),
        };
        line.extend_from_slice(&available[..taken]);
        reader.consume(taken);
        if line.len() > limit {
            return Err(true);
        }
        if done {
            return Ok(Some(line));
        }
    }
}

/// `HTTP/1.1` -> (1, 1)。
fn http_version(text: &str) -> Option<(u32, u32)> {
    let (major, minor) = text.strip_prefix("HTTP/")?.split_once('.')?;
    let number = |part: &str| (!part.is_empty() && part.len() <= 10 && part.bytes().all(|byte| byte.is_ascii_digit())).then(|| part.parse::<u32>().ok())?;
    Some((number(major)?, number(minor)?))
}

fn read_request(reader: &mut impl BufRead) -> Result<Request, Broken> {
    let raw = match read_line(reader, MAX_LINE) {
        Ok(Some(raw)) => raw,
        Ok(None) | Err(false) => return Err(Broken::Closed),
        Err(true) => return Err(Broken::Reject(414, "请求行太长".into())),
    };
    let line = latin1(&raw).trim_end_matches(['\r', '\n']).to_string();
    let words: Vec<&str> = line.split(py::is_space).filter(|word| !word.is_empty()).collect();
    let (method, target, version) = match words[..] {
        [] => return Err(Broken::Closed),
        [method, target, version] => (method, target, version),
        _ => return Err(Broken::Reject(400, "请求行不合规矩".into())),
    };
    let Some(version) = http_version(version) else {
        return Err(Broken::Reject(400, "请求行里的协议版本不对".into()));
    };
    if version >= (2, 0) {
        return Err(Broken::Reject(505, "只支持 HTTP/1.x".into()));
    }
    let mut request = Request {
        method: method.to_string(),
        target: target.to_string(),
        line: line.clone(),
        keep_alive: version >= (1, 1),
        headers: Vec::new(),
    };
    loop {
        let raw = match read_line(reader, MAX_LINE) {
            Ok(Some(raw)) => raw,
            Ok(None) => break,
            Err(false) => return Err(Broken::Closed),
            Err(true) => return Err(Broken::Reject(431, "请求头太长".into())),
        };
        let text = latin1(&raw);
        let text = text.trim_end_matches(['\r', '\n']);
        if text.is_empty() {
            break;
        }
        if text.starts_with([' ', '\t']) {
            // 折行: 接在上一个请求头的值后面
            if let Some((_, value)) = request.headers.last_mut() {
                value.push(' ');
                value.push_str(text.trim_matches([' ', '\t']));
            }
            continue;
        }
        if let Some((name, value)) = text.split_once(':') {
            if request.headers.len() >= MAX_HEADERS {
                return Err(Broken::Reject(431, "请求头太多".into()));
            }
            request.headers.push((name.trim().to_ascii_lowercase(), value.trim_matches([' ', '\t']).to_string()));
        }
    }
    match request.header("connection").to_ascii_lowercase().as_str() {
        "close" => request.keep_alive = false,
        "keep-alive" => request.keep_alive = true,
        _ => {}
    }
    if !matches!(method, "GET" | "HEAD" | "POST") {
        return Err(Broken::Reject(501, format!("不支持的请求方法: {}", py::repr_str(py::head(method, 40)))));
    }
    Ok(request)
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
}

/// 启动不了的两种情形。
#[derive(Debug)]
pub enum Refusal {
    /// 参数不对(--public-url 写错了、密码太短、端口被占用)
    Usage(String),
    /// 系统不让(比如地址绑不上)
    Io(std::io::Error),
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

impl Server {
    /// 监听 `host:port`(端口给 0 的话由系统挑一个)。
    pub fn open(host: &str, port: u16, app: Arc<App>, public_urls: &[String], password: Option<&str>, verbose: bool) -> Result<Server, Refusal> {
        // 写错了就直接报错, 不要先把端口占上
        let mut public = Vec::new();
        for url in public_urls {
            public.push(public_origin(url).map_err(Refusal::Usage)?);
        }
        let digest = password_digest(password).map_err(Refusal::Usage)?;
        let mut addresses: Vec<SocketAddr> = (host.trim_matches(['[', ']']), port).to_socket_addrs().map_err(Refusal::Io)?.collect();
        addresses.sort_by_key(|address| !address.is_ipv4()); // localhost 两种都能解析出来时先用 IPv4
        let listener = TcpListener::bind(&addresses[..]).map_err(|err| match err.kind() {
            std::io::ErrorKind::AddrInUse => Refusal::Usage(format!(
                "端口 {port} 已经被占用(是不是已经开着一个看板?), 可以换一个: --port {}",
                u32::from(port) + 1
            )),
            _ => Refusal::Io(err),
        })?;
        let address = listener.local_addr().map_err(Refusal::Io)?;
        let site = Arc::new(Site { app, gate: Gate::new(address, &public, digest), verbose });
        Ok(Server { listener, site, address, stopping: Arc::new(AtomicBool::new(false)), connections: Arc::new(AtomicUsize::new(0)) })
    }

    /// 浏览器里打开用的地址。
    pub fn url(&self) -> String {
        let shown: IpAddr = if self.address.ip().is_unspecified() { IpAddr::from([127, 0, 0, 1]) } else { self.address.ip() };
        format!("http://{}/", SocketAddr::new(shown, self.address.port()))
    }

    /// 一直接受连接, 直到 `stop()` 被调用。
    pub fn serve(&self) {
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
                serve_connection(&site, stream);
                connections.fetch_sub(1, Ordering::SeqCst);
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

fn serve_connection(site: &Site, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IDLE_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let peer = stream.peer_addr().map(|address| address.ip().to_string()).unwrap_or_else(|_| "?".into());
    let Ok(reading) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::with_capacity(16 * 1024, reading);
    loop {
        let request = match read_request(&mut reader) {
            Ok(request) => request,
            Err(Broken::Closed) => return,
            Err(Broken::Reject(status, message)) => {
                reject(&mut stream, status, &message);
                return;
            }
        };
        if request.keep_alive && request.header("expect").eq_ignore_ascii_case("100-continue") && stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
            return;
        }
        let mut exchange = Exchange::new(&request, &mut reader);
        let Some(reply) = super::routes::respond(site, &mut exchange) else {
            return; // 对方中途断开或迟迟不发完: 不算服务出错
        };
        let unread_body = exchange.unread_body;
        let status = reply.status;
        let (mut message, body) = encode(reply, &request, unread_body);
        if request.method != "HEAD" {
            message.extend_from_slice(body.bytes());
        }
        if site.verbose {
            eprintln!("{peer} - \"{}\" {status} -", printable(&request.line));
        }
        if stream.write_all(&message).is_err() || stream.flush().is_err() {
            return;
        }
        if unread_body || !request.keep_alive {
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
