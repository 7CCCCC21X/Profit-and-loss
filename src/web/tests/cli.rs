//! `predict web` 的启动参数: 默认只在本机开、--public-url、访问密码、按参数搭看板、导出快照。

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{json, Value};

use super::support::*;
use crate::cli::parse_web;
use crate::error::Error;
use crate::web::app::{App, Parts};
use crate::web::assets::Assets;
use crate::web::http::{exposure, password_digest, public_origin, Gate, Listening, Refusal, Server};
use crate::web::lab::Lab;
use crate::web::run::{export_snapshot, make_app, run, Options};
use crate::web::remarks::Remarks;
use crate::web::watch::Watchlist;
use crate::web::{gunzip, SharedApi, WEB_MARGIN};

/// 数据都放在测试自己的临时目录里的启动参数。
fn options(bench: &Bench) -> Options {
    Options { cache_dir: bench.dir.0.clone(), watchlist: bench.dir.0.join("w.json"), ..Options::default() }
}

/// 一个不联网、什么数据也没有的看板。
fn plain_app(bench: &Bench) -> Arc<App> {
    let log = Lines::default().log();
    let common = crate::cli::Common {
        series: Some(SERIES.into()),
        cache_dir: Some(bench.dir.0.clone().into_os_string()),
        tz: "UTC+08:00".into(),
        api_key: None,
        testnet: false,
        base_url: None,
        help: None,
    };
    Arc::new(App::new(Parts {
        engine: bench.engine(),
        watchlist: Watchlist::open(None).unwrap(),
        remarks: Remarks::open(None).unwrap(),
        api: None,
        rebate_rate: rate(),
        workers: 2,
        auto_days: -1,
        keep_days: 0,
        assets: Assets::Embedded,
        log: log.clone(),
        api_check: false,
        poster: None,
        lab: Arc::new(Lab::new(common, false, log)),
        more: Vec::new(),
        telegram: None,
        tg_poster: None,
    }))
}

/// 跑一遍整个启动命令, 它应当拒绝启动, 返回它说的话。
///
/// 万一它真的启动了, `run` 会一直服务下去不返回: 所以放在另一个线程里跑, 等一会儿没有结果就判这项测试不过,
/// 而不是让整套测试卡在这里。
fn turned_down(options: &Options) -> crate::web::run::Halt {
    let (done, outcome) = std::sync::mpsc::channel();
    let options = options.clone();
    std::thread::spawn(move || {
        let _ = done.send(run(&options));
    });
    match outcome.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(Err(halt)) => halt,
        Ok(Ok(())) => panic!("启动命令自己正常结束了, 本该拒绝启动"),
        Err(_) => panic!("看板启动了(等了 20 秒它还在运行), 本该拒绝启动"),
    }
}

/// 监听 `host:port`, 写了这些对外的地址; 没有密码, 也没说"不要密码"。
fn listening(host: &str, port: u16, public_urls: &[&str]) -> Listening {
    Listening { host: host.into(), port, public_urls: public_urls.iter().map(|url| url.to_string()).collect(), ..Listening::default() }
}

/// 同上, 但明说了不要密码(--no-password)。
fn unlocked(host: &str, port: u16, public_urls: &[&str]) -> Listening {
    Listening { no_password: true, ..listening(host, port, public_urls) }
}

fn usage(result: Result<Server, Refusal>) -> String {
    match result {
        Err(Refusal::Usage(message)) => message,
        Err(Refusal::Io(err)) => panic!("应当是参数不对, 却是系统不让: {err}"),
        Ok(_) => panic!("应当被拒绝"),
    }
}

fn set(items: &[&str]) -> HashSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// 本机上一个现在没人用的端口。
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// 快照网页里带的那份数据。
fn embedded(page: &str) -> Value {
    let opening = r#"<script type="application/json" id="snapshot-data">"#;
    let from = page.find(opening).expect("快照里没有数据") + opening.len();
    let until = from + page[from..].find("</script>").unwrap();
    serde_json::from_str(&page[from..until]).unwrap()
}

/// 快照里压缩过的一块数据。
fn unpack(packed: &Value) -> Value {
    let raw = base64::engine::general_purpose::STANDARD.decode(packed.as_str().unwrap()).unwrap();
    serde_json::from_slice(&gunzip(&raw).unwrap()).unwrap()
}

#[test]
fn defaults_keep_the_board_on_this_machine() {
    let parsed = parse_web(&[], &[]).unwrap();
    assert_eq!(
        (parsed.host.as_str(), parsed.port, parsed.backfill, parsed.offline, parsed.days),
        ("127.0.0.1", 8787, 1, false, 1)
    );
    assert!(!parsed.record && parsed.export.is_none() && parsed.password.is_none());
    // 排行缓存默认一直留着; 给了保留天数就带上, 写错了说清楚是哪一项
    assert_eq!(parsed.cache_keep_days, 0);
    assert_eq!(parse_web(&["--cache-keep-days", " 60 "], &[]).unwrap().cache_keep_days, 60);
    for wrong in ["abc", "-1", "1.5", ""] {
        let message = parse_web(&["--cache-keep-days", wrong], &[]).unwrap_err();
        assert!(message.contains("排行缓存的保留天数") && message.contains("PREDICT_CACHE_KEEP_DAYS"), "{wrong}: {message}");
    }
    // 以前用来指明 predict-book 程序在哪的选项: 用不着了, 但旧的启动命令还能用
    assert!(parse_web(&["--book-bin", "/opt/tools/predict-book"], &[]).is_ok());
    // 只在本机监听时才限制 Host
    let gate = |address: &str| Gate::new(address.parse::<SocketAddr>().unwrap(), &[], None);
    assert!(gate("127.0.0.1:8787").allowed_hosts.is_some() && gate("[::1]:8787").allowed_hosts.is_some());
    assert!(gate("0.0.0.0:8787").allowed_hosts.is_none() && gate("192.168.1.5:8787").allowed_hosts.is_none());
    let bench = Bench::new("cli-defaults");
    let server = Server::open(&unlocked("0.0.0.0", 0, &[]), plain_app(&bench)).map_err(|_| "开不了").unwrap();
    assert!(server.site.gate.allowed_hosts.is_none()); // 对外监听时不限制 Host
}

/// 对外开放的看板必须有访问密码: 没设就不启动, 除非明说了不要(--no-password / PREDICT_WEB_NO_PASSWORD)。
#[test]
fn an_exposed_board_needs_a_password() {
    let bench = Bench::new("cli-exposed");
    let app = plain_app(&bench);
    let secret = "long enough password";
    let with = |listening: Listening, password: Option<&str>| Listening { password: password.map(String::from), ..listening };
    // 只在本机监听、没写对外的地址: 不要密码也能起
    for host in ["127.0.0.1", "localhost", "[::1]", "::1"] {
        // 这台机器要是没有 IPv6 的回环地址, 后两个会因为绑不上而起不来: 那不是这里要查的
        match Server::open(&listening(host, 0, &[]), app.clone()) {
            Ok(server) => assert!(server.site.gate.allowed_hosts.is_some() && !server.site.gate.locked(), "{host}"),
            Err(Refusal::Io(_)) if host.contains(':') => {}
            Err(refusal) => panic!("{host}: {refusal:?}"),
        }
    }
    // 监听的不是本机地址, 或者写了对外的地址(放在反向代理后面): 没设密码就不启动, 而且端口没有被占上
    let port = free_port();
    let refused = [listening("0.0.0.0", port, &[]), listening("::", port, &[]), listening("127.0.0.1", port, &["https://board.example"])];
    for (index, wanted) in refused.into_iter().enumerate() {
        let problem = usage(Server::open(&wanted, app.clone()));
        assert!(problem.contains("PREDICT_WEB_PASSWORD") && problem.contains("--no-password") && problem.contains("PREDICT_WEB_NO_PASSWORD"), "{problem}");
        assert!(problem.contains(if index < 2 { "不是本机地址" } else { "https://board.example/" }), "{problem}");
        // 空的、全是空白的密码等于没设
        for blank in ["", "  \n"] {
            assert!(Server::open(&with(wanted.clone(), Some(blank)), app.clone()).is_err(), "{index} {blank:?}");
        }
        assert!(TcpListener::bind(("127.0.0.1", port)).is_ok(), "{index}: 没启动的话不该占着端口");
    }
    // 设了密码, 或者明说了不要密码: 起得来
    for (host, urls) in [("0.0.0.0", &[][..]), ("127.0.0.1", &["https://board.example"][..])] {
        let locked = Server::open(&with(listening(host, 0, urls), Some(secret)), app.clone()).map_err(|_| "开不了").unwrap();
        assert!(locked.site.gate.locked(), "{host}");
        let open = Server::open(&unlocked(host, 0, urls), app.clone()).map_err(|_| "开不了").unwrap();
        assert!(!open.site.gate.locked(), "{host}");
    }
    // 既设了密码又说了不要密码: 听密码的
    let both = Server::open(&with(unlocked("0.0.0.0", 0, &[]), Some(secret)), app.clone()).map_err(|_| "开不了").unwrap();
    assert!(both.site.gate.locked());
    // 太短的密码不算数: 报的是密码太短
    let short = usage(Server::open(&with(listening("0.0.0.0", port, &[]), Some("short")), app.clone()));
    assert!(short.contains("太短") && !short.contains("short"), "{short}");

    // 怎么算对外开放
    let at = |text: &str| text.parse::<SocketAddr>().unwrap();
    let public = [public_origin("https://board.example").unwrap()];
    assert_eq!(exposure("127.0.0.1", &[at("127.0.0.1:8787")], &[]), None);
    assert_eq!(exposure("localhost", &[at("127.0.0.1:8787"), at("[::1]:8787")], &[]), None);
    assert!(exposure("0.0.0.0", &[at("0.0.0.0:8787")], &[]).is_some_and(|how| how.contains("0.0.0.0")));
    assert!(exposure("192.168.1.5", &[at("192.168.1.5:8787")], &[]).is_some());
    assert!(exposure("::", &[at("[::]:8787")], &[]).is_some());
    // 主机名解析出来的地址里只要有一个不是本机的, 就算
    assert!(exposure("box.lan", &[at("127.0.0.1:8787"), at("10.0.0.5:8787")], &[]).is_some());
    assert!(exposure("127.0.0.1", &[at("127.0.0.1:8787")], &public).is_some_and(|how| how.contains("https://board.example/")));

    // 命令行: --no-password, 或者环境变量(容器里改启动命令不方便)
    assert!(!parse_web(&[], &[]).unwrap().no_password);
    assert!(parse_web(&["--no-password"], &[]).unwrap().no_password);
    for (value, expected) in [("1", true), (" Yes ", true), ("true", true), ("on", true), ("0", false), ("", false), ("no", false)] {
        assert_eq!(parse_web(&[], &[("PREDICT_WEB_NO_PASSWORD", value)]).unwrap().no_password, expected, "{value:?}");
    }
    // 整个启动命令: 对外监听、没有密码 -> 说明原因, 以"参数不对"退出
    let cache = crate::cache::Cache::open(&bench.dir.0.join(crate::cache::DB_FILE)).unwrap();
    cache.save_series_info(SERIES, 300, 0, 2500, 4_102_444_800.0).unwrap(); // 很久以后才过期: 不会去请求接口
    drop(cache);
    let exposed = Options { host: "0.0.0.0".into(), port, backfill: -1, offline: true, ..options(&bench) };
    let halt = turned_down(&exposed);
    assert!(halt.line.contains("PREDICT_WEB_PASSWORD") && halt.line.contains("--no-password"), "{}", halt.line);
    assert_eq!(halt.code, 2);
    // 启动命令把这几样原样交给监听的那一层: 默认是"要密码", 说了不要才不要
    let asked = crate::web::run::listening(&exposed);
    assert_eq!((asked.host.as_str(), asked.port, asked.password.as_deref(), asked.no_password, asked.verbose), ("0.0.0.0", port, None, false, false));
    let told = Options { no_password: true, password: Some(secret.into()), public_urls: vec!["https://board.example".into()], verbose: true, ..exposed };
    let asked = crate::web::run::listening(&told);
    assert_eq!((asked.no_password, asked.password.as_deref(), asked.verbose), (true, Some(secret), true));
    assert_eq!(asked.public_urls, ["https://board.example"]);
}

#[test]
fn public_url() {
    assert!(parse_web(&[], &[]).unwrap().public_urls.is_empty());
    let twice = parse_web(&["--public-url", "https://a.example", "--public-url", "https://b.example"], &[]).unwrap();
    assert_eq!(twice.public_urls, ["https://a.example", "https://b.example"]);
    // 容器里用环境变量写更方便
    let listed = [("PREDICT_PUBLIC_URL", " https://c.example, https://d.example:8443 ")];
    assert_eq!(parse_web(&["--public-url", "https://a.example"], &[]).unwrap().public_urls, ["https://a.example"]);
    assert_eq!(
        parse_web(&["--public-url", "https://a.example"], &listed).unwrap().public_urls,
        ["https://a.example", "https://c.example", "https://d.example:8443"]
    );
    assert!(parse_web(&[], &[("PREDICT_PUBLIC_URL", "")]).unwrap().public_urls.is_empty());

    let good: [(&str, &str, &[&str]); 11] = [
        ("https://board.example", "https://board.example", &["board.example", "board.example:443"]),
        (" HTTPS://Board.Example:443/ ", "https://board.example", &["board.example", "board.example:443"]),
        ("http://board.example", "http://board.example", &["board.example", "board.example:80"]),
        ("https://board.example:8443", "https://board.example:8443", &["board.example", "board.example:8443"]),
        ("http://10.0.0.5:8787/", "http://10.0.0.5:8787", &["10.0.0.5", "10.0.0.5:8787"]),
        ("http://[2001:DB8:0:0::1]:9000", "http://[2001:db8::1]:9000", &["[2001:db8::1]", "[2001:db8::1]:9000"]),
        ("https://例子.测试", "https://xn--fsqu00a.xn--0zwm56d", &["xn--fsqu00a.xn--0zwm56d", "xn--fsqu00a.xn--0zwm56d:443"]),
        ("https://board.example:", "https://board.example", &["board.example", "board.example:443"]),
        ("https://board.example:00080", "https://board.example:80", &["board.example", "board.example:80"]),
        ("https://[0:0:0:0:0:0:0:1]", "https://[::1]", &["[::1]", "[::1]:443"]),
        ("https://[1:0:0:2:0:0:0:3]:8443", "https://[1:0:0:2::3]:8443", &["[1:0:0:2::3]", "[1:0:0:2::3]:8443"]),
    ];
    for (url, origin, hosts) in good {
        let (found, names) = public_origin(url).unwrap_or_else(|problem| panic!("{url}: {problem}"));
        assert_eq!((found.as_str(), names.into_iter().collect::<HashSet<_>>()), (origin, set(hosts)), "{url}");
    }
    let bad = [
        "", "board.example", "//board.example", "ftp://board.example", "javascript:alert(1)", "https://",
        "https://board.example/predict", // 看板只能放在根路径下
        "https://board.example/?a=1", "https://board.example/#x", "https://user:secret@board.example",
        "https://board.example:99999", "https://board.example:port", "https://*.example", "https://a b.example",
        "https://[::1", "https://[nope]", "https://[1.2.3.4]", "https://[::1]x", "https://::1", "https://a:b:c",
        "https://a..b", "https://board.example:65536",
    ];
    for url in bad {
        assert!(public_origin(url).is_err(), "{url}");
    }

    let bench = Bench::new("cli-public-url");
    let app = plain_app(&bench);
    let port = free_port(); // 地址写错时不应该先把端口占上
    let problem = usage(Server::open(&unlocked("127.0.0.1", port, &["https://board.example/predict"]), app.clone()));
    assert!(problem.contains("--public-url"), "{problem}");
    let server = Server::open(&unlocked("127.0.0.1", port, &["https://board.example"]), app.clone()).map_err(|_| "开不了").unwrap();
    let local = [format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")];
    let mut expected = set(&["board.example", "board.example:443"]);
    expected.extend(local);
    assert_eq!(server.site.gate.allowed_hosts, Some(expected));
    let outside = Server::open(&unlocked("0.0.0.0", 0, &["https://board.example"]), app).map_err(|_| "开不了").unwrap();
    assert!(outside.site.gate.allowed_hosts.is_none());
    assert_eq!(outside.site.gate.allowed_origins.iter().collect::<Vec<_>>(), ["https://board.example"]);
}

#[test]
fn access_password_setting() {
    assert_eq!(password_digest(None), Ok(None));
    assert_eq!(password_digest(Some("")), Ok(None));
    assert_eq!(password_digest(Some("  \n")), Ok(None));
    assert_eq!(password_digest(Some(" 12345678\n")), password_digest(Some("12345678")));
    assert_ne!(password_digest(Some("12345678")), password_digest(Some("12345679")));
    assert!(password_digest(Some("密码密码密码密码")).unwrap().is_some()); // 按字数算, 不是按字节
    for short in ["1234567", "口令", " 1234567 "] {
        let problem = password_digest(Some(short)).unwrap_err();
        assert!(problem.contains("PREDICT_WEB_PASSWORD"), "{problem}");
        assert!(!problem.contains(short.trim()), "{problem}"); // 报错里不把密码写出来
    }
    // 密码只从环境变量里读
    assert_eq!(parse_web(&[], &[("PREDICT_WEB_PASSWORD", "long-enough-secret")]).unwrap().password.as_deref(), Some("long-enough-secret"));

    // 变量写得太短: 启动时就报错, 而不是悄悄地不设密码
    let bench = Bench::new("cli-password");
    let cache = crate::cache::Cache::open(&bench.dir.0.join(crate::cache::DB_FILE)).unwrap(); // run() 自己打开的就是这个文件
    cache.save_series_info(SERIES, 300, 0, 2500, 4_102_444_800.0).unwrap(); // 很久以后才过期: 不会去请求接口
    drop(cache);
    let short = Options { port: 0, backfill: -1, offline: true, password: Some("short".into()), ..options(&bench) };
    let halt = turned_down(&short);
    assert!(halt.line.contains("PREDICT_WEB_PASSWORD") && !halt.line.contains("short"), "{}", halt.line);
    assert_eq!(halt.code, 2);
}

#[test]
fn recording_is_opt_in_and_needs_a_key() {
    // 测试里的 Key 都用选项给(真正运行时建议放在环境变量里); 给空的表示没有
    let record = |extra: &[&str], env: &[(&str, &str)]| {
        let parsed = parse_web(extra, env).unwrap();
        let bench = Bench::new("cli-record");
        bench.cache.save_series_info(SERIES, 300, 0, 2500, bench.clock.get()).unwrap();
        let fake: SharedApi = Arc::new(FakeApi::new());
        let api = if parsed.offline { None } else { Some(fake) };
        let ready = Options { export: None, ..Options { cache_dir: bench.dir.0.clone(), watchlist: bench.dir.0.join("w.json"), ..parsed.clone() } };
        let app = make_app(&ready, bench.cache.clone(), api, bench.clock.clock(), Lines::default().log()).unwrap();
        // 导出快照时不录: 这里不真的导出, 只看决定
        let exporting = parsed.export.is_some();
        (app.primary().lab.record && !exporting, parsed)
    };
    let key = ["--api-key", "sk-test-not-real"];
    let none = ["--api-key", ""];
    assert!(!record(&key, &[]).0); // 默认不录
    assert!(!record(&[none[0], none[1], "--record"], &[]).0); // 主网没有 Key: 录不了
    assert!(record(&[key[0], key[1], "--record"], &[]).0);
    assert!(record(&key, &[("PREDICT_RECORD", "1")]).0);
    assert!(record(&key, &[("PREDICT_RECORD", " Yes ")]).0);
    assert!(!record(&key, &[("PREDICT_RECORD", "0")]).0);
    assert!(!record(&[key[0], key[1], "--record", "--offline"], &[]).0);
    assert!(record(&[none[0], none[1], "--record", "--testnet"], &[]).0);
    let (recording, made) = record(&["--record", "--api-key", "sk-from-argument", "--base-url", "http://127.0.0.1:9"], &[]);
    assert!(recording);
    assert_eq!((made.api_key.as_deref(), made.base_url.as_deref()), (Some("sk-from-argument"), Some("http://127.0.0.1:9")));

    // 导出快照时不录
    let bench = Bench::new("cli-record-export");
    bench.cache.save_series_info(SERIES, 300, 0, 2500, bench.clock.get()).unwrap();
    let exporting = Options { record: true, api_key: Some("sk-test-not-real".into()), export: Some(bench.dir.0.join("x.html")), ..options(&bench) };
    let fake: SharedApi = Arc::new(FakeApi::new());
    let app = make_app(&exporting, bench.cache.clone(), Some(fake), bench.clock.clock(), Lines::default().log()).unwrap();
    assert!(!app.primary().lab.record);
}

#[test]
fn app_from_arguments() {
    let bench = Bench::new("cli-app");
    let api: SharedApi = Arc::new(FakeApi::new()); // 接口说: 一轮 300 秒, 返佣 25%
    let log = Lines::default().log();
    let made = Options { tz: "UTC+8".into(), backfill: 0, ..options(&bench) };
    let app = make_app(&made, bench.cache.clone(), Some(api.clone()), bench.clock.clock(), log.clone()).unwrap();
    assert_eq!((app.engine.interval, app.engine.offset, app.engine.series.as_str()), (300, 0, SERIES));
    assert_eq!(app.primary().rebate_rate, d("0.25"));
    let meta = app.meta();
    assert_eq!((&meta["online"], &meta["timezone"]), (&json!(true), &json!("UTC+08:00")));
    assert_eq!(meta["apiCheck"], json!(true)); // 联网时默认会去查"是不是 API 用户"
    assert!(app.primary().syncer.is_some() && app.primary().live.is_some() && app.primary().book.is_some());
    let settings = app.primary().syncer.as_ref().unwrap().settings();
    assert_eq!((settings.rebate_rate.clone(), settings.auto_days), (d("0.25"), 0)); // --backfill 0: 只自动拉今天
    assert_eq!(settings.keep_days, 0);
    let keeping = make_app(&Options { cache_keep_days: 45, ..made.clone() }, bench.cache.clone(), Some(api.clone()), bench.clock.clock(), log.clone()).unwrap();
    assert_eq!(keeping.primary().syncer.as_ref().unwrap().settings().keep_days, 45);
    let manual = make_app(&Options { no_api_check: true, ..options(&bench) }, bench.cache.clone(), Some(api.clone()), bench.clock.clock(), log.clone()).unwrap();
    assert_eq!((&manual.meta()["apiCheck"], &manual.meta()["online"], manual.flags.state().0), (&json!(false), &json!(true), "off"));

    // 系列信息已经在缓存里: 离线也能搭起来
    let offline = Options { offline: true, maker_rebate_bps: Some(1000), ..options(&bench) };
    let offline = make_app(&offline, bench.cache.clone(), None, bench.clock.clock(), log.clone()).unwrap();
    assert!(offline.primary().syncer.is_none() && offline.primary().live.is_none() && offline.primary().book.is_none());
    assert_eq!((&offline.meta()["online"], &offline.meta()["apiCheck"]), (&json!(false), &json!(false)));
    assert_eq!(offline.primary().rebate_rate, d("0.1"));
    let bad = [
        Options { series: " , ".into(), ..options(&bench) },
        Options { series: "btc-updown-5m;eth".into(), ..options(&bench) },
        Options { workers: 0, ..options(&bench) },
        Options { tz: "Mars/Olympus".into(), ..options(&bench) },
    ];
    for wrong in bad {
        let refused = make_app(&wrong, bench.cache.clone(), Some(api.clone()), bench.clock.clock(), log.clone());
        assert!(matches!(refused, Err(Error::Usage(_))));
    }
}

/// 备注名文件: 没写 --remarks 就放在观察列表旁边(Docker 里观察列表在 /data, 备注名也就跟着在 /data);
/// 和观察列表是同一个文件的不让启动。头一回用时把观察列表里旧的标签抄成备注名, 在运行窗口里说一声。
#[test]
fn remark_names_live_next_to_the_watchlist() {
    let parsed = parse_web(&[], &[]).unwrap();
    assert_eq!((parsed.remarks.clone(), parsed.remarks_path()), (None, std::path::PathBuf::from("remarks.json")));
    let parsed = parse_web(&["--watchlist", "/data/watchlist.json"], &[]).unwrap();
    assert_eq!(parsed.remarks_path(), Path::new("/data/remarks.json"));
    let parsed = parse_web(&["--watchlist", "/data/watchlist.json", "--remarks", "names.json"], &[]).unwrap();
    assert_eq!(parsed.remarks_path(), Path::new("names.json"));

    let bench = Bench::new("cli-remarks");
    bench.cache.save_series_info(SERIES, 300, 0, 2500, bench.clock.get()).unwrap();
    let offline = Options { offline: true, ..options(&bench) };
    std::fs::write(&offline.watchlist, json!({"items": [{"address": ME, "label": "旧标签"}, {"address": ME2}]}).to_string()).unwrap();
    let lines = Lines::default();
    let app = make_app(&offline, bench.cache.clone(), None, bench.clock.clock(), lines.log()).unwrap();
    let path = bench.dir.0.join("remarks.json");
    assert_eq!(app.remarks.get().into_iter().collect::<Vec<_>>(), [(ME.to_string(), "旧标签".to_string())]);
    assert!(lines.joined().contains("1 个标签已经抄成备注名") && lines.joined().contains(path.to_str().unwrap()), "{}", lines.joined());
    assert!(path.exists());
    // 以后启动不再抄: 在页面上删掉的名字不会因为观察列表里还留着旧标签又冒出来
    app.remarks.change(&json!({ME: ""})).unwrap();
    let again = Lines::default();
    let app = make_app(&offline, bench.cache.clone(), None, bench.clock.clock(), again.log()).unwrap();
    assert!(app.remarks.get().is_empty());
    assert!(!again.joined().contains("备注名"), "{}", again.joined());

    // 写法不一样的同一个文件也认得出来(备注名要是写进观察列表的文件, 观察列表就没了)
    std::fs::create_dir_all(bench.dir.0.join("sub")).unwrap();
    for same in [offline.watchlist.clone(), bench.dir.0.join(".").join("w.json"), bench.dir.0.join("sub").join("..").join("w.json")] {
        let clash = Options { remarks: Some(same), ..offline.clone() };
        let refused = make_app(&clash, bench.cache.clone(), None, bench.clock.clock(), Lines::default().log());
        assert!(matches!(&refused, Err(Error::Usage(message)) if message.contains("--remarks")), "{:?}", refused.err());
    }
    let broken = Options { remarks: Some(bench.dir.0.join("broken.json")), ..offline.clone() };
    std::fs::write(broken.remarks.as_ref().unwrap(), "{不是 JSON").unwrap();
    let refused = make_app(&broken, bench.cache.clone(), None, bench.clock.clock(), Lines::default().log());
    assert!(matches!(&refused, Err(Error::Usage(message)) if message.contains("broken.json")), "{:?}", refused.err());
}

#[test]
fn port_in_use_is_explained() {
    let bench = Bench::new("cli-port");
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let problem = usage(Server::open(&listening("127.0.0.1", port, &[]), plain_app(&bench)));
    assert!(problem.contains(&format!("--port {}", port + 1)), "{problem}");
}

#[test]
fn first_run_without_a_key_says_what_is_missing() {
    let bench = Bench::new("cli-first-run");
    let log = Lines::default().log();
    let online = make_app(&options(&bench), bench.cache.clone(), None, bench.clock.clock(), log.clone());
    assert!(matches!(&online, Err(Error::Usage(message)) if message.contains("PREDICT_API_KEY")));
    let offline = make_app(&Options { offline: true, ..options(&bench) }, bench.cache.clone(), None, bench.clock.clock(), log);
    assert!(matches!(&offline, Err(Error::Usage(message)) if message.contains("联网")));
}

#[test]
fn export_writes_a_snapshot_after_fetching_what_is_missing() {
    let bench = Bench::new("cli-export");
    bench.clock.set((MIDNIGHT + 2 * 300 + WEB_MARGIN) as f64); // 两轮已经结束, 也过了等结算的时间
    let down = Trade { winner: Some("Down"), ..Trade::default() };
    let api: SharedApi = Arc::new(
        FakeApi::new().round(MIDNIGHT, round_events(MIDNIGHT, &Trade::default())).round(MIDNIGHT + 300, round_events(MIDNIGHT + 300, &down)),
    );
    let target = bench.dir.0.join("快照.html");
    let lines = Lines::default();
    let export = Options { export: Some(target.clone()), date: "2026-12-03".into(), backfill: -1, ..options(&bench) };
    let app = make_app(&export, bench.cache.clone(), Some(api), bench.clock.clock(), lines.log()).unwrap();
    export_snapshot(&export, &app, &lines.log()).unwrap();
    let data = embedded(&std::fs::read_to_string(&target).unwrap());
    assert_eq!(unpack(&data["days"]["2026-12-03"])["settled"], json!(2));
    assert!(lines.all().iter().any(|line| line.contains("快照已写入")));
    assert!(lines.all().iter().any(|line| line.contains(Path::new("快照.html").to_str().unwrap())));
    for bad in [0, 15] {
        let halt = export_snapshot(&Options { days: bad, ..export.clone() }, &app, &lines.log()).unwrap_err();
        assert!(halt.line.contains("--days"), "{}", halt.line);
    }
}
