//! 轮次复盘的"微差"阈值: 按价差(BTC ≤5)或者按百分比(占开盘价 ≤0.01%)算。两种怎么换算、正好在边上的算不算、
//! 两种阈值各记各的、换来换去不丢、以前存的设置照样认。用 node 跑页面的脚本; 机器上没有 node 时跳过。

use serde_json::json;

use super::page::{embedded, page, run_node, script_file};

/// 差多少、在不在阈值以内、两种阈值互相换算、百分比怎么写
#[test]
fn the_gap_can_be_measured_in_price_or_in_percent() {
    let body = r#"
        const { gapOf, gapWithin, gapSwap, moveRatio } = PB.calc, { tinyPct } = PB.fmt;
        const hit = (open, close, unit, limit) => gapWithin(gapOf(open, close, unit), limit);
        output({
          price: [hit(50000, 50005, 'abs', 5), hit(50000, 49995, 'abs', 5), hit(50000, 50005.01, 'abs', 5), hit(50000, 50000, 'abs', 5)],
          percent: [hit(50000, 50005, 'pct', 0.01), hit(50000, 49995, 'pct', 0.01), hit(50000, 50005.1, 'pct', 0.01), hit(50000, 50000, 'pct', 0.01)],
          // 同样差 5: 价格 10 万时只有 0.005%, 2000 时有 0.25%
          scale: [hit(100000, 100005, 'pct', 0.005), hit(2000, 2005, 'pct', 0.1), hit(0.12, 0.120012, 'pct', 0.01), hit(0.12, 0.120013, 'pct', 0.01)],
          none: [gapOf(null, 5, 'abs'), gapOf(5, null, 'pct'), gapOf(0, 5, 'pct'), moveRatio(0, 5), hit(null, null, 'pct', 1), hit(50000, 50000, 'pct', 0), hit(50000, 50000, 'abs', null)],
          swap: [gapSwap(5, 'abs', 50000), gapSwap(0.01, 'pct', 50000), gapSwap(0, 'pct', 50000), gapSwap(5, 'abs', null)],
          text: [0.0001, -0.000091, 0.0123, 0, 0.0000004, -0.0000004, null].map((ratio) => tinyPct(ratio, true)),
          plain: [tinyPct(0.0001), tinyPct(-0.0001)],
          presets: [PB.calc.GAP_PCT, PB.calc.GAP_PCTS.includes(PB.calc.GAP_PCT), PB.calc.GAP_PCTS]
        });
    "#;
    let Some(got) = run_node(&page(body), &json!({})) else { return };
    assert_eq!(got["price"], json!([true, true, false, true]));
    assert_eq!(got["percent"], json!([true, true, false, true]), "正好等于阈值的算, 超出一点就不算");
    assert_eq!(got["scale"], json!([true, false, true, false]));
    assert_eq!(got["none"], json!([null, null, null, null, false, false, false]), "没有价格的不算微差");
    assert_eq!(got["swap"], json!([0.01, 5, null, null]));
    assert_eq!(got["text"], json!(["+0.0100%", "-0.0091%", "+1.2300%", "0.0000%", "<0.0001%", "<0.0001%", "–"]));
    assert_eq!(got["plain"], json!(["0.0100%", "-0.0100%"]));
    assert_eq!(got["presets"], json!([0.01, true, [0.005, 0.01, 0.02, 0.05, 0.1]]));
}

/// 设置: 默认按价差; 第一次换成百分比时把自己设的阈值换算过去(没设过的用默认的 0.01%), 之后两种各记各的, 换回价差还是原来那个;
/// 用哪一种各个市场一起换, 阈值和开关按市场分开; 以前存的设置(一个数, 或者没有百分比那一项)照样认
#[test]
fn both_limits_are_remembered_and_the_unit_is_shared_by_all_markets() {
    let script = page(&format!(
        "PB.ui = {{}}; require({}); {}",
        script_file("rounds.js"),
        r#"
        PB.D = { start: 0, win: 1, startPrice: 2, endPrice: 3 };
        const market = (series) => { PB.meta = { series: series }; }, T = PB.tightRounds;
        const btc = { rounds: [[0, 0, 40000, 40001], [300, 1, 50000, 49999], [600, null, null, null]] }, eth = { rounds: [[0, 0, 2000, 2001]] };
        const say = (cfg) => [cfg.on, T.label(cfg), cfg.ties], now = (day) => say(T.get(day));
        const stored = (series) => PB.store.get('round-tight:' + series, null);
        const out = {};
        market('btc-updown-5m');
        out.fresh = now(btc);
        out.toPct = say(T.save({ unit: 'pct' }, btc));
        out.notFrozen = [stored('btc-updown-5m').limit, stored('btc-updown-5m').pct];    // 只换一下算法, 不把默认值写死
        T.save({ on: true, pct: 0.05 }, btc);
        out.backDefault = say(T.save({ unit: 'abs' }, btc));                              // 没设过价差的: 换回来还是原来看到的 5, 不是 0.05% 换算出来的 25
        PB.store.set('round-tight:btc-updown-5m', null);
        out.twenty = say(T.save({ on: true, limit: 20 }, btc));
        out.carried = say(T.save({ unit: 'pct' }, btc));                                  // 20 ÷ 最近一轮的开盘价 50000
        out.ownPct = say(T.save({ on: true, pct: 0.02 }, btc));
        out.back = say(T.save({ unit: 'abs' }, btc));
        out.again = say(T.save({ unit: 'pct' }, btc));
        // 别的市场: 也按百分比, 阈值、开关各是各的
        market('eth-updown-5m');
        out.eth = now(eth);
        out.ethOff = say(T.save({ on: false }, undefined));                               // 设置里开关, 手上没有当天的价格
        out.ethPct = say(T.save({ on: true, pct: 0.1 }, eth));
        out.ethAbs = say(T.save({ unit: 'abs' }, eth));
        market('btc-updown-5m');
        out.btcAbs = now(btc);
        T.save({ unit: 'pct' }, btc);
        out.btcPct = now(btc);
        // 以前存的: 只有一个数(0 是关), 或者 { on, limit, ties }
        const old = (value, unit) => { PB.store.set('round-tight:btc-updown-5m', value); PB.store.set('round-tight-unit', unit); return now(btc); };
        out.old = [old(8, 'abs'), old(0, 'abs'), old({ on: false, limit: 3, ties: false }, 'abs'), old({ on: true, limit: 10, ties: true }, 'pct'), old('坏的', 'abs'), old({ limit: -1, pct: 'x' }, 'pct'), old(8, '别的')];
        PB.store.set('round-tight:btc-updown-5m', 8); PB.store.set('round-tight-unit', 'abs');
        out.oldSwitch = say(T.save({ unit: 'pct' }, btc));
        out.oldKept = stored('btc-updown-5m');
        out.labels = [0.005, 0.01, 0.1, 1, 0.0082, 10, 1e-7].map((pct) => T.label({ unit: 'pct', pct: pct }));
        output(out);
        "#
    ));
    let Some(got) = run_node(&script, &json!({})) else { return };
    assert_eq!(got["fresh"], json!([true, "5", true]), "没动过的还是按价差, 和以前一样");
    assert_eq!(got["toPct"], json!([true, "0.01%", true]));
    assert_eq!(got["notFrozen"], json!([null, null]));
    assert_eq!(got["backDefault"], json!([true, "5", true]));
    assert_eq!(got["twenty"], json!([true, "20", true]));
    assert_eq!(got["carried"], json!([true, "0.04%", true]), "自己设过 20 的, 换成百分比接着用差不多的阈值");
    assert_eq!(got["ownPct"], json!([true, "0.02%", true]));
    assert_eq!(got["back"], json!([true, "20", true]), "换回价差还是原来的 20");
    assert_eq!(got["again"], json!([true, "0.02%", true]), "再换成百分比还是自己设的 0.02%");
    assert_eq!(got["eth"], json!([true, "0.01%", true]));
    assert_eq!(got["ethOff"], json!([false, "0.01%", true]), "关掉不丢阈值");
    assert_eq!(got["ethPct"], json!([true, "0.1%", true]));
    assert_eq!(got["ethAbs"], json!([true, "2", true]));
    assert_eq!(got["btcAbs"], json!([true, "20", true]), "别的市场改的不影响这个市场的阈值");
    assert_eq!(got["btcPct"], json!([true, "0.02%", true]));
    assert_eq!(
        got["old"],
        json!([
            [true, "8", true],
            [false, "5", true],
            [false, "3", false],
            [true, "0.01%", true],
            [true, "5", true],
            [true, "0.01%", true],
            [true, "8", true]
        ])
    );
    assert_eq!(got["oldSwitch"], json!([true, "0.016%", true]));
    assert_eq!(got["oldKept"], json!({ "on": true, "limit": 8, "pct": 0.016, "ties": true }));
    assert_eq!(got["labels"], json!(["0.005%", "0.01%", "0.1%", "1%", "0.0082%", "10%", "1e-7%"]));
}

/// 页面上写阈值的地方都跟着选的算法走: 都从同一个写法来, 没有哪一处还只写价差
#[test]
fn every_label_follows_the_chosen_unit() {
    let rounds = embedded("js/rounds.js");
    for needle in [
        "{ value: 'abs', label: '价差'",
        "{ value: 'pct', label: '百分比'",
        "cfgTxt.textContent = '≤' + tightText(cfg);",
        "'微差 ≤' + tightInfo.label",
        "'微差轮 ≤' + tightInfo.label",
        "moveText(round, tightCfg.unit) + ' (≤' + tightText(tightCfg) + ')'",
        "moveText(round, roundTightCfg.unit) + ' (≤' + roundTightText + ')'",
    ] {
        assert!(rounds.contains(needle), "rounds.js 缺少: {needle}");
    }
    assert!(!rounds.contains("tightLabel(tightInfo"), "还有地方只按价差写阈值");
    let app = embedded("js/app.js");
    assert_eq!(app.matches("PB.tightRounds.label(").count(), 3);
    assert!(!app.contains("Cfg.limit") && !app.contains("next.limit"), "设置里的文字要照选的算法写");
    // 刚点了"百分比"(焦点在按钮上)时正好有一轮结算: 小框不能自己关掉, 攒下的刷新收起来再补
    assert!(app.contains("  function typing() { return ui.typingIn(nodes.view); }"));
    assert!(embedded("js/ui.js").contains("if (element && element.closest && element.closest('.tight-pop')) return true;"));
    assert!(app.contains("if (pendingRefresh) setTimeout(function () { if (pendingRefresh && !typing()) render({}); }, 300);   //"));
}
