//! 网页服务的测试台: 用假的接口和假的 predict.fun 网站搭一个看板, 在本机回环地址的随机端口上把服务起起来,
//! 再通过真的连接发请求 —— 像浏览器那样发, 或者故意不守规矩地发。
//!
//! 用法: `Board::offline("名字")` / `Board::online("名字", 假接口)` 直接得到一个在服务的看板;
//! 要先改零件(页面文件从哪来、换一个钟……)的, 用 `Kit::new` 改完再 `open`。

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::cli::Common;
use crate::py::{dumps, Json};
use crate::web::app::{App, Parts};
use crate::web::assets::Assets;
use crate::web::http::{public_origin, Gate, Listening, LoginClock, Patience, Server, Site};
use crate::web::lab::Lab;
use crate::web::remarks::Remarks;
use crate::web::watch::Watchlist;
use crate::web::{Log, SharedApi};

pub use super::support::*;

/// 等服务的一个应答最多等多久(正常是几毫秒的事)
const PATIENCE: Duration = Duration::from_secs(10);

// --------------------------------------------------------------------------- //
// 发请求的这一头
// --------------------------------------------------------------------------- //
/// 服务的一个应答。
#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    /// (名字, 值), 按收到的先后
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    /// 某个应答头的值(名字不分大小写); 没有这个应答头就是 `None`。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.body.clone()).expect("应答体应当是 UTF-8 的文字")
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|err| panic!("应答体不是 JSON({err}): {}", self.excerpt()))
    }

    /// 某个应答头的所有值, 按收到的先后。
    pub fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str()).collect()
    }

    /// 应答让浏览器记下的 Cookie, 写成之后请求里带回来的样子(`名字=值`); 没让记就是 `None`。
    pub fn cookie(&self) -> Option<String> {
        self.header("Set-Cookie").map(|set| set.split(';').next().unwrap_or_default().to_string())
    }

    /// 应答体开头的一小段(断言不成立时拿来看)。
    pub fn excerpt(&self) -> String {
        String::from_utf8_lossy(&self.body[..self.body.len().min(200)]).into_owned()
    }
}

/// 到服务的一条连接: 可以接着发好几个请求(长连接), 也可以发不合规矩的字节。
pub struct Wire {
    stream: TcpStream,
    /// 已经收到、还没用掉的字节
    pending: Vec<u8>,
    /// 写不出去过, 或者读到一半出了错(不是对方好好关上的)
    broken: bool,
}

impl Wire {
    pub fn open(port: u16) -> Wire {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap_or_else(|err| panic!("连不上 127.0.0.1:{port}: {err}"));
        stream.set_read_timeout(Some(PATIENCE)).expect("设不了读超时");
        stream.set_write_timeout(Some(PATIENCE)).expect("设不了写超时");
        let _ = stream.set_nodelay(true);
        Wire { stream, pending: Vec::new(), broken: false }
    }

    /// 把字节原样发出去。服务可以不等请求体发完就回答并断开, 所以发不出去不算错。
    pub fn send(&mut self, bytes: &[u8]) {
        if self.stream.write_all(bytes).is_err() {
            self.broken = true;
        }
    }

    /// 再收一些字节; 对方关了连接(或者直接断开了)返回 `false`。
    fn more(&mut self) -> bool {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(count) => {
                    self.pending.extend_from_slice(&chunk[..count]);
                    return true;
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    panic!("等了 {} 秒, 服务既不回答也不断开", PATIENCE.as_secs())
                }
                Err(_) => {
                    self.broken = true;
                    return false;
                }
            }
        }
    }

    /// 最多等 `wait` 这么久, 看服务有没有动静: 说了话, 或者断开了。有就返回 `true`(说的话还留着, 之后照常读)。
    pub fn heard_within(&mut self, wait: Duration) -> bool {
        if !self.pending.is_empty() {
            return true;
        }
        self.stream.set_read_timeout(Some(wait)).expect("设不了读超时");
        let heard = match self.stream.peek(&mut [0u8; 1]) {
            Ok(_) => true,
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => false,
            Err(_) => {
                self.broken = true; // 这个错误系统只报一次: 记下来, 不然之后再读就像是好好关上的
                true
            }
        };
        self.stream.set_read_timeout(Some(PATIENCE)).expect("设不了读超时");
        heard
    }

    /// 读一个应答: 状态行、应答头, 再按 Content-Length 读应答体。对方什么都没回答就断开了, 返回 `None`。
    pub fn reply(&mut self) -> Option<Reply> {
        self.read(true)
    }

    /// 读 HEAD 请求的应答: 只有状态行和应答头, 后面没有应答体。
    pub fn head(&mut self) -> Option<Reply> {
        self.read(false)
    }

    fn read(&mut self, with_body: bool) -> Option<Reply> {
        let end = loop {
            if let Some(end) = memchr::memmem::find(&self.pending, b"\r\n\r\n") {
                break end;
            }
            if !self.more() {
                assert!(self.pending.is_empty(), "应答头没收完连接就断了: {}", String::from_utf8_lossy(&self.pending));
                return None;
            }
        };
        let head = String::from_utf8_lossy(&self.pending[..end]).into_owned();
        self.pending.drain(..end + 4);
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or_default();
        let status = status_line
            .strip_prefix("HTTP/1.1 ")
            .and_then(|rest| rest.split(' ').next())
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("状态行不对: {status_line}"));
        let headers = lines
            .map(|line| {
                let (name, value) = line.split_once(':').unwrap_or_else(|| panic!("应答头不对: {line}"));
                (name.to_string(), value.trim().to_string())
            })
            .collect();
        let mut reply = Reply { status, headers, body: Vec::new() };
        // "没变"(304)的应答按规矩没有应答体
        if with_body && status != 304 {
            let length: usize =
                reply.header("Content-Length").and_then(|text| text.parse().ok()).unwrap_or_else(|| panic!("应答没有写明长度:\n{head}"));
            while self.pending.len() < length {
                assert!(self.more(), "应答体没收完连接就断了(应当有 {length} 个字节, 只收到 {})", self.pending.len());
            }
            reply.body = self.pending.drain(..length).collect();
        }
        Some(reply)
    }

    /// 不再发了。读到对方关连接为止, 返回这期间又收到的字节(正常应当什么都没有)。
    pub fn rest(mut self) -> Vec<u8> {
        let _ = self.stream.shutdown(Shutdown::Write);
        while self.more() {}
        self.pending
    }

    /// 同 [`Wire::rest`], 另外说明连接是不是好好关上的。
    ///
    /// 服务要是在还有没读的字节时直接关了连接, 系统会给这边发一个"复位": 这边要么写不出去, 要么读到一半出错。
    pub fn finish(mut self) -> (Vec<u8>, bool) {
        let _ = self.stream.shutdown(Shutdown::Write);
        while self.more() {}
        // 服务先说了"不再发了"、紧接着又复位的话, 上面读到的是正常的结束; 复位记在连接的错误里(稍等一下, 让它到)
        std::thread::sleep(Duration::from_millis(50));
        if !matches!(self.stream.take_error(), Ok(None)) {
            self.broken = true;
        }
        (self.pending, !self.broken)
    }
}

/// 准备发的一个请求: 请求行、Host、(有请求体时的)Content-Length, 再加上另外给的请求头。
pub struct Ask {
    port: u16,
    method: String,
    path: String,
    host: Option<String>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl Ask {
    pub fn new(port: u16, method: &str, path: &str) -> Ask {
        Ask { port, method: method.to_string(), path: path.to_string(), host: None, headers: Vec::new(), body: None }
    }

    /// Host 请求头; 不给就是 `127.0.0.1:端口`。
    pub fn host(mut self, host: &str) -> Ask {
        self.host = Some(host.to_string());
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Ask {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn headers(mut self, pairs: &[(&str, &str)]) -> Ask {
        self.headers.extend(pairs.iter().map(|(name, value)| (name.to_string(), value.to_string())));
        self
    }

    /// 请求体, 原样的字节。
    pub fn body(mut self, body: &[u8]) -> Ask {
        self.body = Some(body.to_vec());
        self
    }

    /// 请求体是这份 JSON(冒号和逗号后面带空格, 非 ASCII 的字写成 \uXXXX)。
    pub fn json(self, data: &Value) -> Ask {
        self.body(dumps(data, Json::SPACED_ASCII).as_bytes())
    }

    /// 要发出去的字节。
    pub fn bytes(&self) -> Vec<u8> {
        let host = self.host.clone().unwrap_or_else(|| format!("127.0.0.1:{}", self.port));
        let mut lines = vec![format!("{} {} HTTP/1.1", self.method, self.path), format!("Host: {host}")];
        if let Some(body) = &self.body {
            lines.push(format!("Content-Length: {}", body.len()));
        }
        lines.extend(self.headers.iter().map(|(name, value)| format!("{name}: {value}")));
        let head = lines.join("\r\n") + "\r\n\r\n";
        // 请求头按 Latin-1 发(浏览器也是这样): 一个字符一个字节
        let mut bytes: Vec<u8> = head.chars().map(|ch| u8::try_from(u32::from(ch)).expect("请求头里只能有 Latin-1 的字符")).collect();
        bytes.extend_from_slice(self.body.as_deref().unwrap_or_default());
        bytes
    }

    /// 新开一条连接发出去, 读回应答。应答之后服务不应当再发别的: 连接关掉之前多出来的任何字节都算错。
    pub fn send(self) -> Reply {
        let what = format!("{} {}", self.method, self.path);
        let mut wire = Wire::open(self.port);
        wire.send(&self.bytes());
        let reply = if self.method == "HEAD" { wire.head() } else { wire.reply() };
        let reply = reply.unwrap_or_else(|| panic!("{what}: 服务没有回答就断开了"));
        let extra = wire.rest();
        assert!(
            extra.is_empty(),
            "{what}: 应答之后又多出来 {} 个字节: {}",
            extra.len(),
            String::from_utf8_lossy(&extra[..extra.len().min(300)])
        );
        reply
    }

    /// 发出去; 应答必须是这个状态码, 而且是 JSON。返回解析好的应答体。
    pub fn expect(self, status: u16) -> Value {
        let what = format!("{} {}", self.method, self.path);
        let reply = self.send();
        assert_eq!(reply.status, status, "{what}: {}", reply.excerpt());
        assert!(reply.header("Content-Type").is_some_and(|kind| kind.starts_with("application/json")), "{what}: 应答不是 JSON");
        reply.json()
    }
}

// --------------------------------------------------------------------------- //
// 服务
// --------------------------------------------------------------------------- //
/// 起服务时可以改的几样。
pub struct Listen<'a> {
    /// 来路检查照"对外监听"(--host 0.0.0.0)时的样子来: 不再限定 Host。
    /// 测试里并不真的对外监听 —— 端口照旧只开在 127.0.0.1 上, 换掉的只是这道检查。
    pub exposed: bool,
    /// --public-url 写的地址
    pub public_urls: &'a [&'a str],
    pub password: Option<&'a str>,
    /// 密码不对时等多久再回答。测试里默认不等; `None` 表示不改, 用服务自己定的。
    pub login_delay: Option<f64>,
    /// 多少秒之内最多可以输错几次: (次数, 秒数)。`None` 表示不改, 用服务自己定的。
    pub login_limit: Option<(usize, f64)>,
    /// 登录成功过的浏览器, 每一个在同样的秒数之内最多可以输错几次。`None` 表示不改。
    pub device_limit: Option<usize>,
    /// 读请求时各个环节最多等多久。`None` 表示不改, 用服务自己定的。
    pub patience: Option<Patience>,
    /// 离线快照同时只生成一份: 后来的最多排多久的队、最多几个排队。`None` 表示不改。
    pub snapshot_line: Option<(Duration, usize)>,
    /// 数输错次数用的钟。`None` 表示不改(真的钟)。
    pub login_clock: Option<LoginClock>,
}

/// 能拨的钟(数输错次数用): 从建好的那一刻开始, 只有拨它才走。
#[derive(Clone)]
pub struct HandClock(Arc<Mutex<Instant>>);

impl HandClock {
    pub fn new() -> HandClock {
        HandClock(Arc::new(Mutex::new(Instant::now())))
    }

    pub fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }

    /// 交给看板用的钟。
    pub fn clock(&self) -> LoginClock {
        let shared = self.0.clone();
        Arc::new(move || *shared.lock().unwrap())
    }
}

impl Default for Listen<'_> {
    fn default() -> Self {
        Listen {
            exposed: false,
            public_urls: &[],
            password: None,
            login_delay: Some(0.0),
            login_limit: None,
            device_limit: None,
            patience: None,
            snapshot_line: None,
            login_clock: None,
        }
    }
}

/// 一个正在服务的监听地址。丢掉的时候让服务停下, 并等接受连接的那个线程退出。
pub struct Door {
    pub port: u16,
    site: Arc<Site>,
    stop: Box<dyn Fn() + Send + Sync>,
    /// 接受连接的线程退出时, 这一头会知道
    done: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Door {
    fn open(app: Arc<App>, listen: Listen) -> Door {
        let urls: Vec<String> = listen.public_urls.iter().map(|url| url.to_string()).collect();
        // 这里试的是请求怎么放行: 写了对外的地址又没设密码的, 也让它起来(启动时的那道检查另有测试, 见 cli.rs)
        let listening = Listening {
            host: "127.0.0.1".into(),
            public_urls: urls.clone(),
            password: listen.password.map(String::from),
            no_password: true,
            ..Listening::default()
        };
        let mut server = match Server::open(&listening, app) {
            Ok(server) => server,
            Err(refusal) => panic!("服务起不来: {refusal:?}"),
        };
        let port = server.address.port();
        let site = Arc::get_mut(&mut server.site).expect("服务还没开始, 不该有别处拿着它");
        if let Some(patience) = listen.patience {
            site.patience = patience;
        }
        if let Some((wait, line)) = listen.snapshot_line {
            (site.snapshots.wait, site.snapshots.line) = (wait, line);
        }
        let gate = &mut site.gate;
        if listen.exposed {
            let public: Vec<(String, Vec<String>)> = urls.iter().map(|url| public_origin(url).expect("--public-url 写得不对")).collect();
            // 只换"认哪些 Host、哪些来源"这两样; 别的(密码、已经作废的登录)照旧
            let outside = Gate::new(SocketAddr::from(([0, 0, 0, 0], port)), &public, None);
            (gate.allowed_hosts, gate.allowed_origins) = (outside.allowed_hosts, outside.allowed_origins);
        }
        if let Some(delay) = listen.login_delay {
            gate.login_delay = delay;
        }
        if let Some((tries, window)) = listen.login_limit {
            (gate.login_tries, gate.login_window) = (tries, window);
        }
        if let Some(tries) = listen.device_limit {
            gate.device_tries = tries;
        }
        if let Some(clock) = &listen.login_clock {
            gate.clock = clock.clone();
        }
        let (site, stop) = (server.site.clone(), server.stopper());
        let (alive, done) = mpsc::channel::<()>();
        let thread = crate::web::spawn("test-accept", move || {
            let _alive = alive;
            server.serve();
        });
        Door { port, site, stop: Box::new(stop), done, thread: Some(thread.expect("起不了接受连接的线程")) }
    }

    /// 这个服务放谁的请求进来。
    pub fn gate(&self) -> &Gate {
        &self.site.gate
    }

    /// 这个服务本身(测试里要占住它的某个名额时用)。
    pub fn site(&self) -> &Site {
        &self.site
    }

    /// 准备一个发到这个服务的请求。
    pub fn ask(&self, method: &str, path: &str) -> Ask {
        Ask::new(self.port, method, path)
    }

    pub fn get(&self, path: &str) -> Reply {
        self.ask("GET", path).send()
    }

    /// 页面发的那种 POST: 请求体是 JSON, Content-Type 是 application/json。
    pub fn post(&self, path: &str, body: &Value) -> Ask {
        self.ask("POST", path).header("Content-Type", "application/json").json(body)
    }

    /// 登录页交上来的那种 POST: 一个表单, 里面只有密码(照浏览器的办法编码: 空格写成 +, 别的符号和汉字写成 %XX)。
    pub fn login(&self, password: &str) -> Ask {
        let mut form = String::from("password=");
        for byte in password.bytes() {
            match byte {
                b' ' => form.push('+'),
                byte if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_') => form.push(char::from(byte)),
                byte => form.push_str(&format!("%{byte:02X}")),
            }
        }
        self.ask("POST", "/login").header("Content-Type", "application/x-www-form-urlencoded").body(form.as_bytes())
    }

    fn close(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        (self.stop)();
        // 万一没能把它叫醒, 也不能把整个测试卡死在这里
        if self.done.recv_timeout(Duration::from_secs(5)) != Err(mpsc::RecvTimeoutError::Timeout) {
            let _ = thread.join();
        }
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.close();
    }
}

// --------------------------------------------------------------------------- //
// 看板
// --------------------------------------------------------------------------- //
/// 看板的一套零件, 测试里的默认: 两个线程拉取, 不自动补拉, 页面文件用打进程序里的,
/// "是不是 API 用户"问的是假的网站(测试里绝不去连真的 predict.fun), 不录订单簿。
pub fn parts(bench: &Bench, watchlist: Watchlist, api: Option<Arc<FakeApi>>, graph: &FakeGraph, log: Log) -> Parts {
    let common = Common {
        series: Some(SERIES.to_string()),
        cache_dir: Some(bench.dir.0.clone().into_os_string()),
        tz: shanghai().label,
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    Parts {
        engine: bench.engine(),
        watchlist,
        remarks: Remarks::open(None).unwrap(),
        api: api.map(|api| api as SharedApi),
        rebate_rate: rate(),
        workers: 2,
        auto_days: -1,
        keep_days: 0,
        assets: Assets::Embedded,
        log: log.clone(),
        api_check: true,
        poster: Some(Box::new(graph.clone())),
        lab: Arc::new(Lab::new(common, false, log)),
        more: Vec::new(),
        telegram: None,
        tg_poster: None,
    }
}

/// 一套还没拼起来的看板: 缓存里已经有两轮结算好的数据(第一轮 ME 买 Up 赢了, 第二轮买 Up 输了, 对手都是 OTHER)。
/// 零件(`parts`)可以先改, 改完 `open`。
pub struct Kit {
    pub bench: Bench,
    pub parts: Parts,
    pub graph: FakeGraph,
    /// 看板往运行窗口里写的话
    pub lines: Lines,
    pub watch_path: PathBuf,
    api: Option<Arc<FakeApi>>,
}

impl Kit {
    /// 离线的看板(没有接口可用)。
    pub fn new(name: &str) -> Kit {
        let bench = Bench::new(name);
        settle(&bench.cache, MIDNIGHT, &Trade::default());
        settle(&bench.cache, MIDNIGHT + 300, &Trade { winner: Some("Down"), ..Trade::default() });
        let (graph, lines) = (FakeGraph::default(), Lines::default());
        let watch_path = bench.dir.0.join("watchlist.json");
        let watchlist = Watchlist::open(Some(&watch_path)).expect("观察列表应当打得开");
        let mut parts = parts(&bench, watchlist, None, &graph, lines.log());
        parts.remarks = Remarks::open(Some(&bench.dir.0.join("remarks.json"))).expect("备注名应当打得开");
        Kit { bench, parts, graph, lines, watch_path, api: None }
    }

    /// 联网的看板。
    pub fn online(name: &str, api: FakeApi) -> Kit {
        let mut kit = Kit::new(name);
        kit.connect(api);
        kit
    }

    /// 接上假的接口: 看板从此是联网的。
    pub fn connect(&mut self, api: FakeApi) {
        let api = Arc::new(api);
        self.parts.api = Some(api.clone() as SharedApi);
        self.api = Some(api);
    }

    /// 拼起来, 在 127.0.0.1 的随机端口上开始服务。后台线程没有开: 测试里要它们干活时手动走一步。
    pub fn open(self) -> Board {
        self.open_with(|_| {})
    }

    /// 同上; 看板拼好以后、交给服务之前, 先用 `tweak` 再改几样(之后它由几个线程共用, 改不了了)。
    pub fn open_with(self, tweak: impl FnOnce(&mut App)) -> Board {
        let Kit { bench, parts, graph, lines, watch_path, api } = self;
        let mut app = App::new(parts);
        tweak(&mut app);
        let app = Arc::new(app);
        let door = Door::open(app.clone(), Listen::default());
        Board { port: door.port, door, app, api, graph, lines, watch_path, bench }
    }
}

/// 一个正在服务的看板。丢掉的时候先停服务, 再停看板。
pub struct Board {
    /// 默认的那个服务: 只在本机监听, 没有密码
    pub door: Door,
    /// 默认那个服务的端口
    pub port: u16,
    pub app: Arc<App>,
    api: Option<Arc<FakeApi>>,
    pub graph: FakeGraph,
    /// 看板往运行窗口里写的话
    pub lines: Lines,
    pub watch_path: PathBuf,
    pub bench: Bench,
}

impl Board {
    pub fn offline(name: &str) -> Board {
        Kit::new(name).open()
    }

    pub fn online(name: &str, api: FakeApi) -> Board {
        Kit::online(name, api).open()
    }

    /// 假的接口(只有联网的看板有)。
    pub fn api(&self) -> &FakeApi {
        self.api.as_deref().expect("这个看板是离线的, 没有接口")
    }

    /// 在同一个看板上再起一个服务(换一种监听方式, 加上对外的地址或者密码)。
    pub fn serve(&self, listen: Listen) -> Door {
        Door::open(self.app.clone(), listen)
    }

    /// 准备一个发到默认那个服务的请求。
    pub fn ask(&self, method: &str, path: &str) -> Ask {
        self.door.ask(method, path)
    }

    /// 页面发的那种 POST(见 `Door::post`), 发到默认那个服务。
    pub fn post(&self, path: &str, body: &Value) -> Ask {
        self.door.post(path, body)
    }

    pub fn get(&self, path: &str) -> Reply {
        self.ask("GET", path).send()
    }

    /// GET 一个接口, 应答必须是 200 的 JSON。
    pub fn get_json(&self, path: &str) -> Value {
        self.ask("GET", path).expect(200)
    }

    /// POST 一份 JSON, 应答必须是 200 的 JSON。
    pub fn post_json(&self, path: &str, body: &Value) -> Value {
        self.post(path, body).expect(200)
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        self.door.close();
        self.app.stop();
    }
}

// --------------------------------------------------------------------------- //
// 零碎
// --------------------------------------------------------------------------- //
/// 取出几个字段排成一个数组(好几个字段一起比); 哪个字段没有就算错。
pub fn pick(data: &Value, keys: &[&str]) -> Value {
    Value::Array(keys.iter().map(|key| data.get(key).unwrap_or_else(|| panic!("没有 {key} 这个字段: {data}")).clone()).collect())
}

/// 数组的每一项各算出一个值, 排成新的数组。
pub fn each(list: &Value, take: impl Fn(&Value) -> Value) -> Value {
    Value::Array(list.as_array().unwrap_or_else(|| panic!("应当是一个数组: {list}")).iter().map(take).collect())
}

/// 这些地址的小写写法, 排好序。
pub fn sorted_lower(addresses: &[&str]) -> Value {
    let mut keys: Vec<String> = addresses.iter().map(|address| address.to_lowercase()).collect();
    keys.sort();
    json!(keys)
}

/// 解开 gzip 压缩的数据。
pub fn unzip(packed: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(packed).read_to_end(&mut raw).expect("不是 gzip 压缩的数据");
    raw
}

/// `text` 里每一处 `open + 名字 + close`(名字里没有引号, 至少一个字符)的名字。
fn quoted(text: &str, open: &str, close: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(open) {
        rest = &rest[at + open.len()..];
        if let Some(length) = rest.find('"').filter(|length| *length > 0 && rest[*length..].starts_with(close)) {
            found.push(rest[..length].to_string());
        }
    }
    found
}

/// 页面引用的外部文件: 先是脚本(`<script src="…"></script>`), 再是样式(`<link rel="stylesheet" href="…">`)。
pub fn references(page: &str) -> Vec<String> {
    let mut names = quoted(page, "<script src=\"", "\"></script>");
    names.extend(quoted(page, "<link rel=\"stylesheet\" href=\"", "\">"));
    names
}
