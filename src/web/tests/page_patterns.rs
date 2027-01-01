//! 策略页"从已经拉下来的轮次里找规律": 把 /api/rounds 的回答整理成各轮、涨跌各几轮、每一段领先的一边最后赢了多少、
//! 连续以后的下一轮、常见打法挑哪边按什么价买和它们的成绩。用 node 跑页面的数据层(全是虚构的数据); 机器上没有 node 时跳过。
//! 卡片怎么画在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use crate::web::engine::PATTERN_FIELDS;

/// 两天(UTC 偏移 8 小时, 5 分钟一轮)。价格走势是开盘前 + 十段, 每段 Up 的成交均价, 没写的段是 null。
/// 第一天: R1 Up 赢、R2 Up 赢、R3 Up 赢、R4 Down 赢、R5 平局、R6 Down 赢, 一轮挨着一轮(故意打乱了顺序给);
/// 第二天: 隔了一轮(缺了)以后 R7 Down 赢; R8 还没结算。
const ROUNDS: &str = r#"
    const S = 1796083200, P = (cells) => { const path = Array(11).fill(null); Object.keys(cells).forEach((k) => { path[k] = cells[k]; }); return path; };
    const line = (start, win, cells) => [start, win, 100000, 100010, 5000000, P(cells), Array(11).fill(0)];
    const R1 = line(S, 0, { 0: 0.5, 1: 0.53, 2: 0.6, 3: 0.62, 6: 0.7, 7: 0.72, 8: 0.8, 9: 0.85, 10: 0.95 });
    const R2 = line(S + 300, 0, { 0: 0.4, 1: 0.44, 2: 0.3, 3: 0.35, 8: 0.6, 9: 0.7, 10: 0.9 });
    const R3 = line(S + 600, 0, { 0: 0.52, 1: 0.56 });
    const R4 = line(S + 900, 1, { 0: 0.55, 1: 0.6, 2: 0.5, 3: 0.45, 8: 0.2, 9: 0.1, 10: 0.05 });
    const R5 = line(S + 1200, 2, { 0: 0.5, 1: 0.48, 2: 0.6, 3: 0.6 });
    const R6 = line(S + 1500, 1, { 0: 0.45, 1: 0.42 });
    const R7 = line(S + 2100, 1, { 0: 0.6, 1: 0.58 });
    const R8 = line(S + 2400, null, { 0: 0.5 });
    const reply = { end: '2026-12-02', pending: 0, fields: input.fields, days: [
      { date: '2026-12-01', utcOffset: 28800, interval: 300, slots: 288, settled: 6, complete: false, rounds: [R4, R2, R6, R1, R5, R3] },
      { date: '2026-12-02', utcOffset: 28800, interval: 300, slots: 288, settled: 1, complete: false, rounds: [R8, R7] }
    ] };
    // 按价格 p 吃单买 1 USDT、兑付 pay 时的盈亏(手续费 2% × min(p, 1 − p) × 份数, 从份数里扣)
    const ret = (p, pay) => (1 / p) * (1 - 0.02 * Math.min(p, 1 - p) / p) * pay - 1;
    const round3 = (value) => Math.round(value * 1000) / 1000;
"#;

fn inputs() -> Value {
    json!({"fields": PATTERN_FIELDS})
}

/// 整理: 只留分出了结果的(平局也算), 按开始时间排好, 带着是哪一天、时区偏移、一轮多长;
/// 涨跌各几轮; 每一段领先的一边(正好 0.5 不算领先, 平局的轮次不算)最后赢了几轮、领先一边的价格加起来多少。
#[test]
fn rounds_and_who_leads_when() {
    let body = format!(
        "{ROUNDS}{}",
        r#"
        const rounds = PB.calc.patternRounds(reply);
        const stats = PB.calc.patterns(rounds);
        output({
          rounds: rounds.map((r) => [r.start - S, r.win, r.date, r.offset, r.interval]),
          counts: [stats.rounds, stats.up, stats.down, stats.ties],
          lead: stats.lead.map((slot) => [slot.n, slot.wins, round3(slot.price)])
        });
        "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found["rounds"],
        json!([
            [0, 0, "2026-12-01", 28800, 300], [300, 0, "2026-12-01", 28800, 300], [600, 0, "2026-12-01", 28800, 300], [900, 1, "2026-12-01", 28800, 300],
            [1200, 2, "2026-12-01", 28800, 300], [1500, 1, "2026-12-01", 28800, 300], [2100, 1, "2026-12-02", 28800, 300]
        ])
    );
    assert_eq!(found["counts"], json!([7, 3, 3, 1]));
    assert_eq!(
        found["lead"],
        json!([
            [5, 2, 2.82], [6, 3, 3.41], [2, 1, 1.3], [3, 2, 1.82], [0, 0, 0], [0, 0, 0],
            [1, 1, 0.7], [1, 1, 0.72], [3, 3, 2.2], [3, 3, 2.45], [3, 3, 2.8]
        ]),
        "开盘前: R1 正好 0.5 不算, R2 Down 领先输了, R3 Up 领先赢了, R4 Up 领先输了, R6 Down 领先赢了, R7 Up 领先输了; 平局的 R5 哪一段都不算"
    );
}

/// 连续以后的下一轮: 正好连着 k 轮同一边以后下一轮接着的有几次; 平局、中间缺了轮次都会断开, 下一轮是平局的不算。
#[test]
fn what_follows_a_streak() {
    let body = format!(
        "{ROUNDS}{}",
        r#"
        const stats = PB.calc.patterns(PB.calc.patternRounds(reply));
        // 再造一串: Up ×7 都挨着, 接着一轮 Down: 连着 6 轮以上的合在一起算
        const long = [];
        for (let i = 0; i < 8; i++) long.push({ start: S + i * 300, win: i < 7 ? 0 : 1, date: 'd', interval: 300, path: [] });
        const merged = PB.calc.patterns(long);
        output({ streaks: stats.streaks, long: merged.streaks.map((cell) => [cell.k, cell.n, cell.same]) });
        "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    let none = json!({"n": 0, "same": 0});
    assert_eq!(
        found["streaks"],
        json!([
            {"k": 1, "n": 1, "same": 1, "up": {"n": 1, "same": 1}, "down": none},
            {"k": 2, "n": 1, "same": 1, "up": {"n": 1, "same": 1}, "down": none},
            {"k": 3, "n": 1, "same": 0, "up": {"n": 1, "same": 0}, "down": none},
            {"k": 4, "n": 0, "same": 0, "up": none, "down": none},
            {"k": 5, "n": 0, "same": 0, "up": none, "down": none},
            {"k": 6, "n": 0, "same": 0, "up": none, "down": none}
        ]),
        "R1 之后 R2 接着(连 1), R3 接着(连 2), R4 反过来(连 3); R5 平局断开, R6 是新的开头, R7 前面缺了一轮"
    );
    assert_eq!(found["long"], json!([[1, 1, 1], [2, 1, 1], [3, 1, 1], [4, 1, 1], [5, 1, 1], [6, 2, 1]]), "连 6 轮、连 7 轮都算在最后一行");
}

/// 公平的市场(价格就是到那一刻为止的胜率)里, 哪种打法都只该亏掉手续费: 上一轮的结果会影响下一轮(接着的机会 60%),
/// 但开盘时大家都知道了, 价格也跟着变成 0.6。按开盘前的 0.5 去算"买上一轮赢的一边"会凭空赚 17%, 其实买不到那个价。
#[test]
fn a_fair_market_leaves_only_the_fee() {
    let body = r#"
        let seed = 20261223;
        const random = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
        const rounds = [];
        let last = 0;
        for (let i = 0; i < 20000; i++) {
          const up = i === 0 ? 0.5 : last === 0 ? 0.6 : 0.4;        // 知道上一轮结果以后, Up 的胜率
          const path = Array(11).fill(null), win = random() < up ? 0 : 1;
          path[0] = 0.5; path[1] = up;
          // 盘中: 走到第 k 格时的胜率(鞅: 往上往下的机会按胜率来, 价格就是胜率)
          let p = up;
          for (let k = 2; k <= 10; k++) {
            const step = Math.min(p, 1 - p) * 0.4, rise = win === 0 ? (p + step) / (2 * p) : (1 - p - step) / (2 * (1 - p));
            p += random() < rise ? step : -step;
            path[k] = p;
          }
          rounds.push({ start: i * 300, win, date: 'd' + Math.floor(i / 288), interval: 300, path, volume: 1 });
          last = win;
        }
        const fee = (p) => -0.02 * Math.min(p, 1 - p) / p;          // 公平的价格下每 1 USDT 正好亏这么多
        output(PB.calc.patterns(rounds).plays.map((play) => [play.key, play.n, play.mean, play.err, fee(play.price)]));
        "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    for play in found.as_array().unwrap() {
        let number = |at: usize| play[at].as_f64().unwrap();
        assert!(number(1) > 3000.0, "{play}");
        // 手续费按每一笔的价格算, 不是按均价: 价格变动大的打法差一点点(0.5 个百分点以内); 其余是抽样误差
        assert!((number(2) - number(4)).abs() < 3.5 * number(3) + 0.005, "公平的市场里不该有别的盈亏: {play}");
    }
}

/// 常见打法挑哪边、按什么价买: 开盘前的按开盘前那一段; 跟着 / 反着上一轮要紧挨着、上一轮不是平局, 连着 3 轮以后的也一样,
/// 按开盘后第一段的价格买(上一轮收盘才知道谁赢, 开盘前的价格那时候已经买不到了);
/// 盘中、收盘前的看上一段谁领先(正好 0.5 不买), 按下一段的价格买。成绩: 次数、胜率(平局算半次)、平均买入价、每 1 USDT 的平均和标准误、
/// 每次 100 USDT 的合计和最大回撤、赚钱的天数。
#[test]
fn common_plays_and_their_scores() {
    let body = format!(
        "{ROUNDS}{}",
        r#"
        const stats = PB.calc.patterns(PB.calc.patternRounds(reply));
        const byKey = {};
        stats.plays.forEach((play) => { byKey[play.key] = play; });
        // 照着上面的规则, 每个打法应当买的几笔: [价格, 兑付]
        const want = {
          preUp: [[0.5, 1], [0.4, 1], [0.52, 1], [0.55, 0], [0.5, 0.5], [0.45, 0], [0.6, 0]],
          preDown: [[0.5, 0], [0.6, 0], [0.48, 0], [0.45, 1], [0.5, 0.5], [0.55, 1], [0.4, 1]],
          follow: [[0.44, 1], [0.56, 1], [0.6, 0], [0.52, 0.5]],
          fade: [[0.56, 0], [0.44, 0], [0.4, 1], [0.48, 0.5]],
          runFade: [[0.4, 1]],
          runFollow: [[0.6, 0]],
          lead: [[0.62, 1], [0.65, 0], [0.6, 0.5]],
          lag: [[0.38, 0], [0.35, 1], [0.4, 0.5]],
          leadMid: [[0.72, 1]],
          leadLate: [[0.85, 1], [0.7, 1], [0.9, 1]],
          leadLast: [[0.95, 1], [0.9, 1], [0.95, 1]],
          lagLate: [[0.15, 0], [0.3, 0], [0.1, 0]]
        };
        const close = (a, b) => a === b || (a != null && b != null && Math.abs(a - b) < 1e-9);
        const wrong = [];
        Object.keys(want).forEach((key) => {
          const trades = want[key], play = byKey[key], n = trades.length;
          const rets = trades.map(([p, pay]) => ret(p, pay)), sum = rets.reduce((a, b) => a + b, 0), mean = sum / n;
          const err = n > 1 ? Math.sqrt(rets.reduce((a, r) => a + (r - mean) * (r - mean), 0) / (n - 1) / n) : null;
          const expect = { n, wins: trades.reduce((a, t) => a + t[1], 0), price: trades.reduce((a, t) => a + t[0], 0) / n, mean, err, total: sum * 100 };
          Object.keys(expect).forEach((name) => { if (!close(play[name], expect[name])) wrong.push([key, name, play[name], expect[name]]); });
        });
        output({
          keys: stats.plays.map((play) => play.key),
          groups: stats.plays.map((play) => play.group),
          wrong,
          preUp: [byKey.preUp.days, byKey.preUp.upDays, round3(byKey.preUp.drawdown)],
          leadLast: [byKey.leadLast.days, byKey.leadLast.upDays, byKey.leadLast.drawdown],
          free: round3(PB.calc.patterns(PB.calc.patternRounds(reply), { fee: 0, stake: 10 }).plays[0].total),
          bets: [1, 0, 0.5].map((pay) => PB.calc.betReturn(0.5, pay, 0.02)),
          noise: [PB.calc.isNoise(0.05, 0.02), PB.calc.isNoise(0.05, 0.03), PB.calc.isNoise(-0.05, 0.025), PB.calc.isNoise(null, 0.01), PB.calc.isNoise(0.05, null)],
          empty: PB.calc.patterns([]).plays.map((play) => [play.n, play.mean, play.days])[0]
        });
        "#
    );
    let Some(found) = run_node(&page(&body), &inputs()) else {
        return;
    };
    assert_eq!(
        found["keys"],
        json!(["preUp", "preDown", "follow", "fade", "runFade", "runFollow", "lead", "lag", "leadMid", "leadLate", "leadLast", "lagLate"])
    );
    assert_eq!(found["groups"], json!(["pre", "pre", "open", "open", "open", "open", "mid", "mid", "mid", "late", "late", "late"]));
    assert_eq!(found["wrong"], json!([]), "每个打法买的几笔、成绩都要对得上");
    // 开盘前买 Up: 第一天合计赚、第二天亏, 赚钱的天 1 / 2; 累计盈亏从 329.76 跌到 27.76, 回撤 302
    assert_eq!(found["preUp"], json!([2, 1, 302]));
    assert_eq!(found["leadLast"], json!([1, 1, 0]));
    // 不收手续费、每次 10 USDT: 开盘前买 Up 七笔 = 10 × (1 + 1.5 + 0.923 − 1 + 0 − 1 − 1)
    assert_eq!(found["free"], json!(4.231));
    // 0.5 的价格: 1 USDT 买到 1.96 份(扣了 0.04 份手续费), 赢 +0.96, 输 −1, 平局兑回一半 −0.02
    let bets: Vec<f64> = found["bets"].as_array().unwrap().iter().map(|value| (value.as_f64().unwrap() * 1e9).round() / 1e9).collect();
    assert_eq!(bets, [0.96, -1.0, -0.02]);
    assert_eq!(found["noise"], json!([false, true, false, true, true]), "离 0 不到两个标准误(正好两个不算)、没有标准误的都算运气");
    assert_eq!(found["empty"], json!([0, null, 0]));
}

#[test]
fn page_glue_for_round_patterns_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/data.js",
        &[
            "      rounds: function (end, days, hours) { return request('/api/rounds?' + (hours ? 'hours=' + hours : 'end=' + end + '&days=' + days)); },",
            "  calc.PATTERN_FIELDS = ['start', 'win', 'startPrice', 'endPrice', 'volume', 'path', 'flow'];",
        ],
    );
    expect(
        "js/strategy.js",
        &[
            "      var stack = h('div', { class: 'stack' }, h('div', { class: 'card' }, rangeBar(ctx)), patterns);",
            "      return lab('recorder').catch(soft).then(function (recorder) { return { recorder: recorder, end: endDay() }; });",
            "      var stats = calc.patterns(rounds, { fee: calc.TAKER_FEE, stake: STAKE });",
        ],
    );
    let style = embedded("app.css");
    for line in [".facts-list {", ".section-head {", ".play-name {"] {
        assert!(style.contains(line), "app.css 里没有 {line}");
    }
}

/// 页面上的字段名和看板一致。
#[test]
fn page_and_board_agree_on_the_round_fields() {
    let text = embedded("js/data.js");
    let listed = format!("calc.PATTERN_FIELDS = {};", serde_json::to_string(&PATTERN_FIELDS).unwrap().replace('"', "'").replace(',', ", "));
    assert!(text.contains(&listed), "data.js 里应当有: {listed}");
}

/// "多早能看出结果"的趋势按实际的数: 准的比例下降就不说更准, 价格持平就不说更贵, 只有一段不说趋势。
/// 比的是第一段和最后一段, 准的比例差 5 个百分点、价格差 0.02 以上才算变了。
/// 导出文件自己说清楚覆盖了什么: 开头几行 # 起头的说明(统计范围、时区、实际计入几天、哪几天没读出来、还没有数据的日子、
/// 这份导出自己的几行、导出时间), 空一行再接表头; 有日子没读出来的文件名加 -partial。
#[test]
fn exports_say_what_they_cover() {
    let body = r#"
        PB.meta = { timezone: 'Asia/Shanghai', utcOffset: 28800 };
        PB.now = () => 1796313600;           /* 2026-12-04 00:00 北京时间 */
        let file = null;
        PB.download = (name, text) => { file = { name, text }; return true; };
        const range = { dates: ['2026-12-01', '2026-12-02', '2026-12-03'], failed: [{ date: '2026-12-02', error: '看板忙不过来' }],
          days: [{ date: '2026-12-01', settled: 288 }, { date: '2026-12-03', settled: 0 }] };
        const info = PB.rangeNotes(range, [['筛选条件', '只看盈利的'], null]);
        PB.csv(PB.partialName('predict-rank-2026-12-01_2026-12-03.csv', info.partial), ['地址', '净盈亏'], [['0xabc', '1.5'], ['=1+1', '-2']], info.notes);
        const whole = PB.rangeNotes({ dates: ['2026-12-03'], failed: [], days: [{ date: '2026-12-03', settled: 10 }] });
        output({ info, file, whole, plain: PB.partialName('a.csv', false), names: [PB.partialName('x.y.csv', true), PB.partialName('t.txt', true)] });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(
        found["info"]["notes"],
        json!([
            ["统计范围", "2026-12-01 ~ 2026-12-03(3 天)"],
            ["市场", "BTC 5 分钟"],
            ["时区", "Asia/Shanghai(每一天按这个时区划分)"],
            ["实际计入", "2 / 3 天"],
            ["没读出来的日子(不在这份数里)", "2026-12-02(看板忙不过来)"],
            ["还没有数据的日子", "2026-12-03"],
            ["筛选条件", "只看盈利的"],
            ["导出时间", "2026-12-04 00:00(Asia/Shanghai)"]
        ])
    );
    assert_eq!(found["info"]["partial"], json!(true));
    assert_eq!(found["file"]["name"], json!("predict-rank-2026-12-01_2026-12-03-partial.csv"));
    let text = found["file"]["text"].as_str().unwrap();
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').split("\r\n").collect();
    assert_eq!(lines[0], "# 统计范围,2026-12-01 ~ 2026-12-03(3 天)");
    assert_eq!(lines[4], "# 没读出来的日子(不在这份数里),2026-12-02(看板忙不过来)");
    assert_eq!(&lines[8..], ["", "地址,净盈亏", "0xabc,1.5", "'=1+1,-2", ""], "说明后面空一行接表头; 像公式的格子照旧加 '");
    assert_eq!(found["whole"]["partial"], json!(false));
    assert_eq!(found["whole"]["notes"][3], json!(["实际计入", "1 / 1 天"]));
    assert_eq!((&found["plain"], &found["names"]), (&json!("a.csv"), &json!(["x.y-partial.csv", "t-partial.txt"])));
}

/// 占比(fmt.part): 不是 0 的不写成 0%、不到 100% 的不写成 100%; 别的和 fmt.pct 一样。
#[test]
fn small_shares_are_not_rounded_away() {
    let body = r#"
        const part = PB.fmt.part;
        output([part(0, 0), part(0.004, 0), part(0.005, 0), part(0.996, 0), part(1, 0), part(0.8, 0),
          part(0.0004), part(0.9996), part(0.25), part(null), part(NaN)]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found, json!(["0%", "<1%", "1%", ">99%", "100%", "80%", "<0.1%", ">99.9%", "25.0%", "–", "–"]));
}

#[test]
fn the_lead_trend_follows_the_numbers() {
    let body = r#"
        const slot = (n, wins, price) => ({ n, wins, price: price * n });
        output([
          PB.calc.leadTrend([slot(20, 15, 0.60), slot(20, 8, 0.68)]),                 // 命中率 75% -> 40%, 价格涨
          PB.calc.leadTrend([slot(20, 10, 0.64), slot(20, 16, 0.64)]),                // 命中率 50% -> 80%, 价格不变
          PB.calc.leadTrend([slot(20, 13, 0.63)]),                                     // 只有一段
          PB.calc.leadTrend([]),
          PB.calc.leadTrend([slot(40, 36, 0.60), slot(40, 30, 0.75), slot(40, 20, 0.90)]), // 一路往下、一路变贵
          PB.calc.leadTrend([slot(100, 50, 0.60), slot(100, 55, 0.62)]),              // 正好 5 个百分点、0.02: 算变了
          PB.calc.leadTrend([slot(100, 50, 0.60), slot(100, 54, 0.619)]),             // 差一点: 不算
          PB.calc.leadTrend([slot(40, 32, 0.65), slot(40, 30, 0.55)]),                // 准的比例降 5 个点、价格便宜 0.10
          PB.calc.leadTrend([slot(40, 20, 0.60), slot(40, 36, 0.80), slot(40, 24, 0.65)]), // 50% -> 90% -> 60%: 中段最高(以前说越来越高)
          PB.calc.leadTrend([slot(40, 24, 0.60), slot(40, 20, 0.60), slot(40, 28, 0.60)]), // 60% -> 50% -> 70%: 中段最低
          PB.calc.leadTrend([slot(100, 50, 0.6), slot(100, 70, 0.6), slot(100, 62, 0.6), slot(100, 80, 0.6)]), // 有起有落
          PB.calc.leadTrend([slot(100, 50, 0.6), slot(100, 53, 0.6), slot(100, 56, 0.6), slot(100, 59, 0.6)])  // 每步只差 3 个点, 一路往上
        ]);
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    // 变化是 0 的写成整数 0(node 写出来的是 0, 不是 0.0)
    let trend = |rate: &str, price: &str, rate_change: f64, price_change: f64, rate_at: Value, price_at: Value| {
        let number = |value: f64| if value == 0.0 { json!(0) } else { json!(value) };
        json!({"rate": rate, "price": price, "rateChange": number(rate_change), "priceChange": number(price_change), "rateAt": rate_at, "priceAt": price_at})
    };
    assert_eq!(
        found,
        json!([
            trend("down", "up", -0.35, 0.08, Value::Null, Value::Null),
            trend("up", "flat", 0.3, 0.0, Value::Null, Value::Null),
            {"rate": null, "price": null},
            {"rate": null, "price": null},
            trend("down", "up", -0.4, 0.3, Value::Null, Value::Null),
            trend("up", "up", 0.05, 0.02, Value::Null, Value::Null),
            trend("flat", "flat", 0.04, 0.019, Value::Null, Value::Null),
            trend("down", "down", -0.05, -0.1, Value::Null, Value::Null),
            trend("peak", "peak", 0.1, 0.05, json!(1), json!(1)),
            trend("dip", "flat", 0.1, 0.0, json!(1), Value::Null),
            trend("mixed", "flat", 0.3, 0.0, Value::Null, Value::Null),
            trend("up", "flat", 0.09, 0.0, Value::Null, Value::Null)
        ])
    );
}
