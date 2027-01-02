//! 搜索框认得哪些写法(web/js/find.js): 地址(整个的、链接里的、页面上的短写、只记得其中一段)、时间和日期、场次的编号和链接、
//! 市场的名字。顶栏搜索、各页表格上面的搜索框、"看哪个地址"的输入框用的是同一套。地址、名字全是编的。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use crate::clock::{round_slug, round_start_of};
use crate::web::app::{market_asset, market_label, market_symbol};
use crate::web::run::DEFAULT_MARKETS;

/// 整个的地址: 主页链接、一段话里的、全大写的、复制时丢了 0x 的都认得出; 一次贴几个也行; 交易哈希(64 位)、多一位少一位的不算。
/// 短写: 页面上的"0xa1b2…d4e5", 三个点、星号、中间空一格也行 —— 要头尾都对上。只记得一段的: 开头、最后比夹在中间的排得前;
/// 写了 0x 的只对开头。
#[test]
fn an_address_is_recognised_however_it_is_written() {
    let body = r#"
        const A = '0x' + 'a1b2c3d4e5'.repeat(4), B = '0x' + '0f1e2d3c4b'.repeat(4);
        const full = (text) => PB.find.address(text).full.map((key) => key === A ? 'A' : key === B ? 'B' : key).join('');
        const at = (text) => PB.find.address(text).at(A);
        output({
          full: [A, '  ' + A.toUpperCase().replace('0X', '0x') + ' ', 'https://predict.fun/zh-cn/portfolio/' + A + '?tab=activity', '看看这个' + A + '怎么样',
            A.slice(2), A + ',' + B + '\n' + A, '0x' + 'ab'.repeat(32), A + 'f', A.slice(0, 41), 'alpha', ''].map(full),
          short: ['0xa1b2…d4e5', '0xA1B2...D4E5', 'a1b2***d4e5', '0xa1b2 … d4e5', '0xa1b2~d4e5', 'a1b2 d4e5', '0xa1b2…0000', '0xffff…d4e5', 'a1 e5'].map(at),
          part: ['0xa', '0xa1b2c3', '0xb2c3', 'a1b2', 'd4e5', 'b2c3', 'ffff', '0x', 'xyz', '夹'].map(at),
          length: ['0x' + 'ab'.repeat(32), A + 'f', A.slice(0, 41), A, '0x12', '12', 'hello'].map(PB.find.wrongLength),
          filter: [PB.find.filter('  '), ['d4e5', '0xa1b2…d4e5', 'https://predict.fun/portfolio/' + A, '阿猫', 'MAO', 'ffff'].map((text) => PB.find.filter(text)(A, '阿猫\nmao-trader'))]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["full"], json!(["A", "A", "A", "A", "A", "AB", "", "", "", "", ""]), "整个的地址");
    assert_eq!(found["short"], json!([3, 3, 3, 3, 3, 3, 0, 0, 0]), "短写要头尾都对上; 隔着空格的每段至少 3 位");
    assert_eq!(found["part"], json!([2, 2, 0, 2, 2, 1, 0, 2, 0, 0]), "写了 0x 的只对开头; 没写的开头、最后 > 中间");
    assert_eq!(found["length"], json!([64, 41, 39, 0, 2, 0, 0]), "位数不对的说得出有几位");
    assert_eq!(found["filter"], json!([null, [true, true, true, true, true, false]]), "表格上面的搜索框: 空着不筛, 名字、短写、链接都行");
}

/// 时间和日期: 北京时间 2027-01-02 12:00。只写时间的是页面上选的那天, 今天还没到这个点的算昨天的; 没写年份的是最近过去的那一天;
/// 一段时间取开头; 写得不对的(25 点、2 月 30 日)不认。
#[test]
fn a_time_or_a_date_can_be_written_many_ways() {
    let body = r#"
        const utc = (date, minutes) => Date.parse(date + 'T00:00:00Z') / 1000 - 8 * 3600 + minutes * 60;
        const base = (day) => ({ today: '2027-01-02', day, now: utc('2027-01-02', 720), utc });
        const show = (day) => (text) => {
          const got = PB.find.when(text, base(day));
          if (!got) return null;
          if (got.at != null && got.date && got.at !== utc(got.date, got.minutes)) return '对不上';
          return got.date ? got.date + (got.minutes == null ? '' : ' ' + Math.floor(got.minutes / 60) + ':' + String(got.minutes % 60).padStart(2, '0')) : got.at;
        };
        output([input.today.map(show('2027-01-02')), input.other.map(show('2026-12-30')), input.wrong.map(show('2027-01-02'))]);
    "#;
    let today = [
        ("10:35", "2027-01-02 10:35"),
        ("１０：３５", "2027-01-02 10:35"),
        ("23:55", "2027-01-01 23:55"),
        ("10点", "2027-01-02 10:00"),
        ("10点半", "2027-01-02 10:30"),
        ("9点05分", "2027-01-02 9:05"),
        ("10:35–10:40", "2027-01-02 10:35"),
        ("10:35 - 10:40", "2027-01-02 10:35"),
        ("昨天", "2027-01-01"),
        ("前天 9:00", "2026-12-31 9:00"),
        ("昨天的 10:35", "2027-01-01 10:35"),
        ("01-01 10:35", "2027-01-01 10:35"),
        ("1/1 10:35", "2027-01-01 10:35"),
        ("1月1日", "2027-01-01"),
        ("1月1日10:35", "2027-01-01 10:35"),
        ("12-31", "2026-12-31"),
        ("12/31 23:55–00:00", "2026-12-31 23:55"),
        ("2026-12-31", "2026-12-31"),
        ("2026/12/31 14:35:20", "2026-12-31 14:35"),
        ("2026-12-31T14:35", "2026-12-31 14:35"),
        ("2026年12月31日 14点35分", "2026-12-31 14:35"),
    ];
    let other = [("10:35", "2026-12-30 10:35"), ("23:55", "2026-12-30 23:55"), ("今天 8:00", "2027-01-02 8:00")];
    let wrong = ["25:00", "10:75", "13-45", "2-30", "5", "btc 10:35", "0xab", "1035", "12-31 zz", "", "2026-12-31 25:00"];
    let pick = |pairs: &[(&str, &str)]| -> (Vec<Value>, Vec<Value>) { pairs.iter().map(|(text, shown)| (json!(text), json!(shown))).unzip() };
    let ((today_in, today_out), (other_in, other_out)) = (pick(&today), pick(&other));
    let Some(found) = run_node(&page(body), &json!({"today": today_in, "other": other_in, "wrong": wrong})) else {
        return;
    };
    assert_eq!(found[0], json!(today_out), "页面上看的是今天");
    assert_eq!(found[1], json!(other_out), "页面上看的是别的日子: 只写时间就是那天的");
    assert_eq!(found[2], json!(vec![Value::Null; wrong.len()]), "写得不对的不认");
    let script = page("output(['1798862400', '1798862400123'].map((text) => PB.find.when(text, { today: '2027-01-02', day: '2027-01-02', now: 0, utc: () => 0 })));");
    let Some(stamps) = run_node(&script, &json!({})) else {
        return;
    };
    assert_eq!(stamps, json!([{"date": null, "minutes": null, "at": 1_798_862_400}, {"date": null, "minutes": null, "at": 1_798_862_400}]), "Unix 秒、毫秒");
}

/// 场次的编号和 Predict 的链接: 读出是哪个市场、哪一轮。1 小时和日涨跌按美东日期起名, 页面算的要和服务这头(clock.rs)一样 ——
/// 拿一整年的编号对一遍, 包括换夏令时、冬令时的那两天。
#[test]
fn a_round_link_says_which_market_and_which_round() {
    let mut slugs: Vec<(String, String, i64)> = Vec::new();
    let from = 1_767_200_400; // 2025-12-31 12:00 ET
    for coin in ["btc", "eth", "bnb"] {
        for hour in 0..9000 {
            // 换时间的那几天每个小时都对, 别的日子隔着取
            let start = from + hour * 3600;
            let near = [1_772_953_200_i64, 1_793_512_800].iter().any(|edge| (start - edge).abs() < 30 * 3600);
            if near || hour % 29 == 0 {
                slugs.push((round_slug(&format!("{coin}-updown-1h"), start), format!("{coin}-updown-1h"), start));
            }
        }
        for day in 0..370 {
            let start = from + day * 86_400;
            slugs.push((round_slug(&format!("{coin}-updown-1d"), start), format!("{coin}-updown-1d"), start));
        }
    }
    let named = "bitcoin-up-or-down-december-6-2026-2am-et";
    slugs.push((named.into(), "btc-updown-1h".into(), round_start_of(named).unwrap()));
    slugs.push(("btc-updown-5m-1796227200".into(), "btc-updown-5m".into(), 1_796_227_200));
    slugs.push(("xau-updown-15m-1796227200".into(), "xau-updown-15m".into(), 1_796_227_200));
    assert!(slugs.iter().any(|(slug, ..)| slug == "bitcoin-up-or-down-on-december-5-2026"), "日涨跌的编号");
    let body = r#"
        output({ rounds: input.map((slug, index) => PB.find.round(index % 3 === 0 ? slug : index % 3 === 1 ? 'https://predict.fun/zh-cn/market/' + slug : '看 https://predict.fun/market/' + slug + '?a=1 这一轮')),
          none: ['btc-updown-5m', 'hello', '0x' + 'ab'.repeat(20), '1796227200', 'bitcoin-up-or-down-december-6-2026', 'bitcoin-up-or-down-on-december-6-2026-2am-et', 'solana-up-or-down-on-december-5-2026'].map(PB.find.round) });
    "#;
    let asked: Vec<&String> = slugs.iter().map(|(slug, ..)| slug).collect();
    let Some(found) = run_node(&page(body), &json!(asked)) else {
        return;
    };
    for (index, (slug, series, _)) in slugs.iter().enumerate() {
        assert_eq!(found["rounds"][index], json!({"series": series, "start": round_start_of(slug)}), "{slug}");
    }
    assert_eq!(found["none"], json!(vec![Value::Null; 7]), "不是场次的不认");
}

/// 市场: 写了一轮多长就只列一样长的("5m"以前列出来的全是 15 分钟的), 正在看的排前面、其余照原来的次序(以前是反的);
/// 中文名、代号、简写都行。列不下的说还有几个。
#[test]
fn markets_match_the_length_that_was_typed() {
    let markets: Vec<Value> = DEFAULT_MARKETS
        .iter()
        .map(|series| {
            let interval = match series.rsplit('-').next().unwrap() {
                "5m" => 300,
                "15m" => 900,
                "1h" => 3600,
                "1d" => 86_400,
                other => panic!("{other}"),
            };
            let (name, group) = market_asset(series);
            json!({"series": series, "label": market_label(series, interval), "symbol": market_symbol(series), "interval": interval, "name": name, "group": group})
        })
        .collect();
    let body = r#"
        const names = (text, current) => { const got = PB.find.markets(input, text, current || 'btc-updown-5m', 6); return got.list.map((m) => m.series.replace('-updown-', ' ')).join(', ') + (got.more ? ' +' + got.more : ''); };
        output({ five: names('5m'), fiveWords: names('5分钟'), hour: names('1h'), day: names('日'), btc: names('btc'), btcThere: names('btc', 'btc-updown-1h'),
          exact: ['btc5', 'btc 5m', 'BTC 5 分钟', 'btc-updown-5m', '比特币5分钟', 'btc 15', 'eth15', 'ETH 15m', '黄金', '黄金15', '黄金 15分钟', 'gold', '原油', '英伟达', 'nvda', 'nvda15m', '大饼 1h', 'bnb日涨跌', 'bitcoin 5m', '标普', 'Google 15'].map((text) => names(text)),
          fifteen: names('15m'), none: ['5x', '0xab', 'zzz', '', '黄金5m', '10:35'].map((text) => names(text)) });
    "#;
    let Some(found) = run_node(&page(body), &json!(markets)) else {
        return;
    };
    assert_eq!(found["five"], "btc 5m, eth 5m, bnb 5m");
    assert_eq!(found["fiveWords"], "btc 5m, eth 5m, bnb 5m");
    assert_eq!(found["hour"], "btc 1h, eth 1h, bnb 1h");
    assert_eq!(found["day"], "btc 1d, eth 1d, bnb 1d");
    assert_eq!(found["btc"], "btc 5m, btc 15m, btc 1h, btc 1d");
    assert_eq!(found["btcThere"], "btc 1h, btc 5m, btc 15m, btc 1d", "正在看的排前面");
    assert_eq!(
        found["exact"],
        json!([
            "btc 5m", "btc 5m", "btc 5m", "btc 5m", "btc 5m", "btc 15m", "eth 15m", "eth 15m", "xau 15m", "xau 15m", "xau 15m", "xau 15m", "cl 15m", "nvda 15m", "nvda 15m",
            "nvda 15m", "btc 1h", "bnb 1d", "btc 5m", "spy 15m", "googl 15m"
        ])
    );
    let fifteen = DEFAULT_MARKETS.iter().filter(|series| series.ends_with("-15m")).count();
    assert!(found["fifteen"].as_str().unwrap().ends_with(&format!(" +{}", fifteen - 6)), "{}", found["fifteen"]);
    assert_eq!(found["none"], json!(["", "", "", "", "", ""]));
}

/// 从看板认得的地址里找: 短写头尾都对上的最前, 然后是观察列表、备注名、昵称, 再按名次列开头或最后对得上的, 夹在中间的最后;
/// 列不下的说还有几个。填地址的输入框回车时: 链接里有一个地址就是它, 短写、最后几位只有一个对得上就是它。
#[test]
fn known_addresses_are_listed_in_a_fixed_order() {
    let body = r#"
        const make = (head, tail, fill) => '0x' + head + (fill || '7').repeat(40 - head.length - tail.length) + tail;
        const HEAD = make('beef', '1111'), TAIL = make('2222', 'beef'), MIDDLE = '0x3333' + '7'.repeat(10) + 'beef' + '7'.repeat(18) + '4444';
        const WATCHED = '0x5555' + '8'.repeat(12) + 'beef' + '8'.repeat(16) + '6666', NAMED = make('9999', 'abcd'), NOTED = make('aaaa', '0001'), FAR = make('beef', 'eeee');
        PB.watch.load([{ address: WATCHED, note: '看他的尾盘' }], 1);
        PB.remarks.load({ [NOTED]: 'beef 大户' });
        PB.names.set(NAMED, 'BeefLover'); PB.names.set(FAR, '');
        const rows = [MIDDLE, TAIL, NAMED, HEAD].map((address) => [address]);
        const range = { rows, index: new Map(rows.map((row) => [row[0], row])) };
        const tag = { [HEAD]: '头', [TAIL]: '尾', [MIDDLE]: '中', [WATCHED]: '观', [NAMED]: '名', [NOTED]: '备', [FAR]: '远' };
        const list = (text, options) => { const got = PB.data.searchAddresses(text, Object.assign({ range, limit: 10 }, options)); return got.list.map((hit) => tag[hit.address] + ':' + hit.why).concat(got.more ? ['还有' + got.more] : []); };
        const find = (text) => { const got = PB.data.findAddress(text); return tag[got.address] || got.error; };
        PB.currentRange = range;
        output({ beef: list('beef'), cut: list('beef', { limit: 3 }), partial: list('0xbeef', { partial: true }), noRange: list('beef', { range: null }), short: list('0x2222…beef'), two: list('be'), note: list('尾盘'),
          find: ['https://predict.fun/zh-cn/portfolio/' + HEAD, '0x2222…beef', '0x2222...beef', '2222 beef', '1111', '0xbeef', HEAD + ' ' + TAIL, '0x2222…0000', 'BeefLover'].map(find) });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["beef"],
        json!(["观:观察列表", "备:备注名", "名:昵称", "尾:第 2 名", "头:第 4 名", "远:不在这一页的日期里", "中:第 1 名"]),
        "名次靠前但夹在中间的, 排在开头、最后对得上的后面"
    );
    assert_eq!(found["cut"], json!(["观:观察列表", "备:备注名", "名:昵称", "还有4"]));
    assert_eq!(found["partial"], json!(["头:第 4 名", "远:地址"]), "只取了前几百名时不说\"不在这一页的日期里\"; 写了 0x 的只对开头");
    assert_eq!(found["noRange"], json!(["观:观察列表", "备:备注名", "名:昵称", "远:地址"]));
    assert_eq!(found["short"], json!(["尾:第 2 名"]));
    assert_eq!(found["two"], json!(["备:备注名", "名:昵称"]), "只填两位: 只按名字找");
    assert_eq!(found["note"], json!(["观:观察列表"]));
    assert_eq!(
        found["find"],
        json!([
            "头",
            "尾",
            "尾",
            "尾",
            "头",
            "有 2 个地址对得上\"0xbeef\", 多填几位, 或者从下拉里选一个",
            "这里有 2 个地址, 一次填一个",
            "没找到叫\"0x2222…0000\"的地址; 也可以粘贴完整的 0x 地址",
            "名"
        ])
    );
}

/// 每个搜索框都用 find.js 里的, 没有哪一处还自己拿字去比(以前各比各的: 链接、短写在哪儿都搜不到)。
/// 候选框在手机上不超过看得见的那一段; 粘了整个地址、时间、场次链接时不去取全部地址。
#[test]
fn every_search_box_uses_the_same_rules() {
    for (file, times) in [("js/board.js", 1), ("js/all.js", 1), ("js/rounds.js", 2), ("js/versus.js", 1), ("js/watch.js", 2)] {
        let text = embedded(file);
        assert_eq!(text.matches("PB.find.filter(").count(), times, "{file}");
        for old in ["indexOf(query)", "indexOf(q)", "indexOf(text) >= 0"] {
            let left = text.lines().filter(|line| line.contains(old) && !line.contains("note || ''")).count();
            assert_eq!(left, 0, "{file} 里还有自己比的: {old}");
        }
    }
    let app = embedded("js/app.js");
    for needle in [
        "var whole = PB.find.address(text).full;",
        "var round = PB.find.round(text);",
        "var when = PB.find.when(text, { today: PB.today(), day: endDate(), now: PB.now(), utc: utcSeconds });",
        "var found = PB.find.markets(markets, text, PB.meta.series, 6);",
        "PB.data.searchAddresses(text, { range: range, partial: !!partial, limit: MAX_PICKS - picks.length });",
        "if (window.visualViewport) window.visualViewport.addEventListener('resize', fitList);",
        "if (partial && lower.length >= 2 && !when) {",          // 写的是时间、日期: 名字照样找, 不去取全部地址
        "[[340, '搜索'], [380, '搜地址'], [480, '搜地址/市场'], [1439, '搜地址/市场/时间']]",   // 提示字按框有多宽写, 不露半截
    ] {
        assert!(app.contains(needle), "{needle}");
    }
    let (whole, fetch) = (app.find("renderPicks('打开地址', null,").unwrap(), app.find("PB.data.wholeOf(partial).then").unwrap());
    assert!(whole < fetch && app[whole..fetch].contains("return;"), "粘了整个地址就直接给, 不去取全部地址");
    let index = embedded("index.html");
    let order = |name: &str| index.find(&format!("<script src=\"js/{name}\"></script>")).unwrap_or_else(|| panic!("index.html 里没有 {name}"));
    assert!(order("util.js") < order("find.js") && order("find.js") < order("data.js"));
}
