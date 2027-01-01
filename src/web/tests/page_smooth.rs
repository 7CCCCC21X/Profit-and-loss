//! 用起来顺手的几处: 回测一共要比较多少组(页面数的和看板数的一样, 超过上限的不用等看板拒绝, 页面上先说);
//! 回测明细里的一笔变成回放页的地址、回放页再从地址里读回这一笔(打开就停在成交的那一秒); 回放从 Down 那一边看时,
//! 把 Up 的盘口倒过来。用 node 跑页面的数据层; 机器上没有 node 时跳过。最后核对页面上几处只改局部、不整页重画的写法
//! (界面另用无头浏览器实际走过)。

use serde_json::{json, Value};

use super::page::{embedded, page, run_node};
use super::support::day;
use crate::web::http::split_target;
use crate::web::lab::{book_request, BOOK_MAX_GRID};

/// 一份表单: 先给常用的默认值, 再按 changes 改几项(和策略页上的表单一样, 都是原文)。
fn form(changes: Value) -> Value {
    let mut form = json!({
        "side": ["favorite"], "from": "60", "to": "5", "min": "0", "max": "1", "stake": "100", "latency": "0.5",
        "lookback": "30", "move": "0.05", "spread": "", "tp": "", "sl": "", "exit": ""
    });
    for (key, value) in changes.as_object().unwrap() {
        form[key] = value.clone();
    }
    form
}

/// 页面按表单拼出请求参数, 数出要比较多少组; 同样的参数交给看板: 超过上限的, 看板拒绝时说的组数和页面数的一样;
/// 没超过的看板放行。追涨 / 抄底没勾时, 回看秒数和变动幅度填了几个都不算; 中文逗号、"不设"、空白和看板认的一样。
#[test]
fn the_page_counts_backtest_combos_like_the_board() {
    let tens = "10,20,30,40,50,60,70,80,90,100";
    let eleven = "10,20,30,40,50,60,70,80,90,100,110";
    let cases = [
        // (表单, 页面应当数出的组数)
        (form(json!({})), 1),
        (form(json!({"side": ["up", "down"], "from": "240,180,120", "to": "60,30", "min": "0.5,0.6", "tp": "none,0.95"})), 48),
        // 没勾追涨 / 抄底: 回看秒数、变动幅度不算(填了也不交给看板)
        (form(json!({"side": ["up"], "from": eleven, "to": "1,2,3,4,5", "tp": eleven, "lookback": "5,10,15,20", "move": "0.01,0.02"})), 605),
        (form(json!({"side": ["up"], "from": tens, "to": "1,2,3,4,5", "lookback": "5,10,15,20,25,30,35"})), 50),
        // 勾了: 乘进去; 正好 600 组的放行, 多一点的不放行
        (form(json!({"side": ["favorite", "momentum"], "from": tens, "to": "1,2,3,4,5", "lookback": "5,10,15", "move": "0.01,0.02"})), 600),
        (form(json!({"side": ["favorite", "momentum"], "from": tens, "to": "1,2,3,4,5", "lookback": "5,10,15", "move": "0.01,0.02,0.03"})), 900),
        (form(json!({"side": ["reversal"], "from": tens, "to": "1,2,3,4,5,6", "lookback": "5,10,15,20,25,30,35,40,45,50,55"})), 660),
        // 中文逗号、顿号、"不设"、多余的空白和逗号: 整理以后再数
        (form(json!({"side": ["up", "down"], "from": " 240 , 180，120、", "tp": "不设，0.9、0.95", "sl": ",0.1,0.2,"})), 36),
        // 六个方向全勾: 6 × 10 × 10 = 600; 再给止损两个候选值就是 1200
        (form(json!({"side": ["favorite", "underdog", "up", "down", "momentum", "reversal"], "from": tens, "to": tens})), 600),
        (form(json!({"side": ["favorite", "underdog", "up", "down", "momentum", "reversal"], "from": tens, "to": tens, "sl": "none,0.2"})), 1200),
    ];
    let body = r#"
        output(input.forms.map((form) => {
          const asked = PB.calc.backtestRequest(form, '2026-12-03', 1);
          return { params: asked.params, problem: asked.problem, combos: PB.calc.backtestCombos(asked.params) };
        }));
    "#;
    let forms: Vec<Value> = cases.iter().map(|(form, _)| form.clone()).collect();
    let Some(found) = run_node(&page(body), &json!({"forms": forms})) else {
        return;
    };
    assert_eq!(BOOK_MAX_GRID, 600);
    for ((form, expected), got) in cases.iter().zip(found.as_array().unwrap()) {
        assert_eq!(got["problem"], Value::Null, "{form}: {got}");
        let combos = got["combos"].as_u64().unwrap();
        assert_eq!(combos, *expected, "{form}: {got}");
        let query: Vec<String> = got["params"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| format!("{key}={}", value.as_str().map_or_else(|| value.to_string(), str::to_string)))
            .collect();
        let target = format!("/api/backtest?{}", query.join("&"));
        let (_, params) = split_target(&target);
        let asked = book_request("backtest", &params, day(), |_| unreachable!("这里的请求都按天"));
        if combos > BOOK_MAX_GRID {
            let fail = asked.expect_err(&target).to_string();
            assert!(fail.contains(&format!("({combos} 组)")), "{target}: {fail}");
        } else {
            let request = asked.unwrap_or_else(|fail| panic!("{target}: {fail}")).expect("应当是回测");
            assert_eq!(request.command, "backtest", "{target}");
        }
    }
    // 没勾追涨 / 抄底: 回看秒数、变动幅度根本不交给看板
    assert!(found[2]["params"].get("lookback").is_none() && found[2]["params"].get("move").is_none(), "{}", found[2]);
    assert_eq!(found[7]["params"]["from"], "240,180,120");
    assert_eq!(found[7]["params"]["tp"], "none,0.9,0.95");
    assert_eq!(found[7]["params"]["sl"], "0.1,0.2");
}

/// 回测明细里的一笔 -> 回放页的地址 -> 回放页读回来的这一笔: 进场、出场的秒数往上取整(回放的第 s 秒看到的是那一刻之前
/// 最近的一帧, 往上取整才看得到成交用的那一帧); Down 的从 Down 那一边看; 持有到结算的没有出场。
#[test]
fn a_backtest_trade_opens_the_replay_at_its_second() {
    let round: i64 = 1_796_270_400;
    let ms = |seconds: f64| (round as f64 * 1000.0 + seconds * 1000.0).round() as i64;
    let trades = json!([
        // 第 12.345 秒买 Up, 第 261.15 秒止盈卖出
        {"round": round, "side": "Up", "entryMs": ms(12.345), "entryPrice": 0.61234, "exit": "takeProfit", "exitMs": ms(261.15), "exitPrice": 0.85},
        // 正好第 30 秒整买 Down, 拿到结算
        {"round": round, "side": "Down", "entryMs": ms(30.0), "entryPrice": 0.4, "exit": "settle", "exitMs": null, "exitPrice": null},
        // 开盘前 2.5 秒买的(往上取整是 -2), 到点平仓
        {"round": round, "side": "Up", "entryMs": ms(-2.5), "entryPrice": 0.5, "exit": "timed", "exitMs": ms(275.001), "exitPrice": 0.97},
        // 止损
        {"round": round, "side": "Down", "entryMs": ms(100.999), "entryPrice": 0.75, "exit": "stopLoss", "exitMs": ms(140.5), "exitPrice": 0.55}
    ]);
    let body = r#"
        const seen = {};
        function read(path, first, last) {
          const query = Object.fromEntries(new URLSearchParams(path.split('?')[1]));
          return PB.calc.replayTrade(query, first, last);
        }
        seen.paths = input.trades.map((trade) => PB.calc.replayPath(trade));
        seen.back = seen.paths.map((path) => read(path, -10, 310));
        /* 进场那一秒不在录到的范围里: 当没有这一笔; 出场那一秒不在范围里: 只是没有出场 */
        seen.outside = [read(seen.paths[0], 20, 300), read(seen.paths[0], 0, 200)];
        /* 认不得的值当没带 */
        const odd = (params) => PB.calc.replayTrade(params, -10, 310);
        seen.odd = [
          odd({}), odd({ at: '' }), odd({ at: '12.5' }), odd({ at: '1e2' }), odd({ at: ' 12' }), odd({ at: '0x1f' }), odd({ at: '123456' }),
          odd({ at: '7', side: 'DOWN', px: '0.61234', out: '400', exit: 'settle', opx: '1.5' }),
          odd({ at: '-3', side: 'down', px: '1', out: '-1', exit: 'stopLoss', opx: '0' }),
          odd({ at: '5', px: '0.5.5', exit: '<b>timed</b>', opx: '.5' })
        ];
        output(seen);
    "#;
    let Some(found) = run_node(&page(body), &json!({"trades": trades})) else {
        return;
    };
    let paths = found["paths"].as_array().unwrap();
    assert_eq!(paths[0], format!("/strategy/{round}?at=13&side=up&px=0.612&out=262&exit=takeProfit&opx=0.850"));
    assert_eq!(paths[1], format!("/strategy/{round}?at=30&side=down&px=0.400"));
    assert_eq!(paths[2], format!("/strategy/{round}?at=-2&side=up&px=0.500&out=276&exit=timed&opx=0.970"));
    assert_eq!(paths[3], format!("/strategy/{round}?at=101&side=down&px=0.750&out=141&exit=stopLoss&opx=0.550"));
    // 回放的第 at 秒看到的是 at 秒那一刻之前最近的一帧: 成交的那一刻在它之前, 而上一秒还看不到
    for (trade, path) in trades.as_array().unwrap().iter().zip(paths) {
        let at: i64 = path.as_str().unwrap().split("at=").nth(1).unwrap().split('&').next().unwrap().parse().unwrap();
        let entry = trade["entryMs"].as_i64().unwrap();
        assert!((round + at) * 1000 >= entry && (round + at - 1) * 1000 < entry, "{path}");
    }
    assert_eq!(
        found["back"],
        json!([
            {"at": 13, "side": 0, "price": 0.612, "out": 262, "exit": "takeProfit", "exitPrice": 0.85},
            {"at": 30, "side": 1, "price": 0.4, "out": null, "exit": null, "exitPrice": null},
            {"at": -2, "side": 0, "price": 0.5, "out": 276, "exit": "timed", "exitPrice": 0.97},
            {"at": 101, "side": 1, "price": 0.75, "out": 141, "exit": "stopLoss", "exitPrice": 0.55}
        ])
    );
    assert_eq!(found["outside"][0], Value::Null);
    assert_eq!(found["outside"][1], json!({"at": 13, "side": 0, "price": 0.612, "out": null, "exit": "takeProfit", "exitPrice": 0.85}));
    let odd = found["odd"].as_array().unwrap();
    assert!(odd[..7].iter().all(Value::is_null), "{odd:?}");
    assert_eq!(odd[7], json!({"at": 7, "side": 0, "price": null, "out": null, "exit": null, "exitPrice": null}));
    assert_eq!(odd[8], json!({"at": -3, "side": 1, "price": 1, "out": -1, "exit": "stopLoss", "exitPrice": 0}));
    assert_eq!(odd[9], json!({"at": 5, "side": 0, "price": null, "out": null, "exit": null, "exitPrice": null}));
}

/// 回放从 Down 那一边看: Down 的卖一 = 1 − Up 的买一, Down 的买一 = 1 − Up 的卖一, 两边的量和深度对调;
/// 和订单簿那一块(bookSides)倒过来的一样。从 Up 看就是原样。
#[test]
fn the_down_side_reads_the_up_book_upside_down() {
    let body = r#"
        const point = { t: 5, bid: 0.41, ask: 0.43, bidSize: 100, askSize: 250, bidDepth: 1000, askDepth: 2000 };
        const ladder = { bids: [[0.41, 100], [0.4, 50]], asks: [[0.43, 250], [0.45, 7]] };
        const down = PB.calc.replayPoint(point, 1), book = PB.calc.bookSides(ladder, 1);
        output({
          up: PB.calc.replayPoint(point, 0), down: down,
          odd: [PB.calc.replayPoint({ t: -3, bid: null, ask: 0.07, bidSize: null, askSize: 9, bidDepth: 0, askDepth: 9 }, 1),
            PB.calc.replayPoint({ t: 0, bid: 0.99, ask: 1, bidSize: 1, askSize: 2, bidDepth: 3, askDepth: 4 }, 1)],
          agree: [book.asks[0][0] === down.ask, book.asks[0][1] === down.askSize, book.bids[0][0] === down.bid, book.bids[0][1] === down.bidSize]
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({})) else {
        return;
    };
    assert_eq!(found["up"], json!({"t": 5, "bid": 0.41, "ask": 0.43, "bidSize": 100, "askSize": 250, "bidDepth": 1000, "askDepth": 2000}));
    assert_eq!(found["down"], json!({"t": 5, "ask": 0.59, "bid": 0.57, "askSize": 100, "bidSize": 250, "askDepth": 1000, "bidDepth": 2000}));
    // 没有买盘: Down 就没有卖盘; 1 − 0.07 不写成 0.9299999…
    assert_eq!(found["odd"][0], json!({"t": -3, "ask": null, "bid": 0.93, "askSize": null, "bidSize": 9, "askDepth": 0, "bidDepth": 9}));
    assert_eq!(found["odd"][1], json!({"t": 0, "ask": 0.01, "bid": 0, "askSize": 1, "bidSize": 2, "askDepth": 3, "bidDepth": 4}));
    assert_eq!(found["agree"], json!([true, true, true, true]));
}

/// 页面上只改局部的几处写法: 换榜单、筛选、排序、翻页只重画表格和条件标签(工具栏、指标卡、图原样留着), 地址栏里只改
/// 这一条记录; 后退回到看过的页面滚回原处; 实时成交往下翻着看时不被拽回顶部; 回放和回测明细连起来。
#[test]
fn page_glue_for_smooth_use_is_in_place() {
    for (file, lines) in [
        (
            "js/app.js",
            vec![
                // 页面改了自己的参数: 只改地址栏里这一条记录, 不新增一条, 也不重画
                "try { window.history.replaceState(window.history.state, '', lastHash); } catch (error) { /* 不让改就算了, 不影响使用 */ }",
                // 每条浏览记录起个名字, 记着滚到了哪里; 后退、前进回来时滚回原处(先记下来, 加载时页面变矮会把记着的数挤掉)
                "try { if ('scrollRestoration' in window.history) window.history.scrollRestoration = 'manual'; } catch (error) { /* 不支持就让浏览器自己管 */ }",
                "window.addEventListener('scroll', function () { if (entryKey) scrolls[entryKey] = window.scrollY; }, { passive: true });",
                "render({ top: true, scroll: scrolls[entryKey] });",
                "if (options.top) restoreScroll(options.scroll, token);",
                // 滚回原处以后紧跟着画出来的块(比如排行榜上的走势图)不把位置挪走: 这两帧里不让浏览器挪, 每帧画之前再对一次
                "document.body.style.overflowAnchor = 'none';",
                "function again() { if (token === renderToken && Math.abs(window.scrollY - y) > 1) window.scrollTo(0, y); }",
                "if (--anchorsOff === 0) document.body.style.overflowAnchor = '';",
                // "返回排行榜": 是从那里点进来的就像后退一样回去
                // 回到那一页本身: 中间隔着同一页的子页面(连看了几轮回放)也一起退回去
                "        else window.history.go(-steps - (padded() ? 1 : 0));",
                // 记着自己参数的页面(排行榜)从导航进去时接着用上次的
                "var params = explicit ? parsed.params : (keeps(parsed.view) && lastParams[parsed.view]) || {};",
                // 查到了昵称、改了备注名: 页面自己能只重画名字那一块就不整页重画
                "if (current.view.repaint && current.view.repaint()) return;",
            ],
        ),
        (
            "js/board.js",
            vec![
                "function change(patch) {",
                "    Object.assign(state, patch, { page: 1 });",
                "    syncControls();",
                "    drawTable();",
                "    drawChips();",
                "    writeParams();",
                "    keepsParams: true,",
                "      if (key !== written) { readParams(params, state); written = key; }",
                "    PB.setParams(params);",
                // 生效中的条件: 点 × 去掉一个, 焦点挪到下一个; 一个不剩就挪到搜索框
                "        var next = left[Math.min(index, left.length - 1)] || (live() ? page.controls.search : null);",
            ],
        ),
        (
            "js/live.js",
            vec![
                "if (again) list.scrollTop = again.getBoundingClientRect().top - list.getBoundingClientRect().top - anchor.offset;",
                "      pill.textContent = '上面有 ' + count + ' 笔新成交 · 回到顶部';",
            ],
        ),
        (
            "js/strategy.js",
            vec![
                "        onRow: function (trade) { PB.go(PB.calc.replayPath(trade)); },",
                "    var trade = PB.calc.replayTrade(params || {}, first, last);",
                "      return series.map(function (point) { return PB.calc.replayPoint(point, view.side); })",
                "        marks: marks, cursor: function () { return view.at; }, onPick: function (x) { seek(Math.round(x)); },",
                "      var over = !asked.problem && count > max;",
                "      button.disabled = busy || over;",
                "      if (shown.params) box.appendChild(h('p', { class: 'note card-body run-params' }, h('b', null, '这次回测: '), paramsText(shown.params) +",
                "        (shown.params.hours && shown.data ? ' · 开盘在 ' + windowText(shown.data) + ' 之间的轮次' : '')));",
            ],
        ),
        (
            "js/charts.js",
            vec![
                "          hit.addEventListener('focus', show);",
                "          hit.addEventListener('blur', hide);",
            ],
        ),
        (
            "js/rounds.js",
            vec![
                "    function roam(node) { buttons.forEach(function (other) { other.setAttribute('tabindex', other === node ? '0' : '-1'); }); }",
            ],
        ),
    ] {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    }
}

/// 后退(手机的返回键)先关浮层: 有浮层开着就在浏览记录里垫一条, 自己关掉的把它退掉, 从浮层里点开别的页面的直接换成新页面。
/// 界面另用无头浏览器实际走过(手机和电脑: 弹窗、证据面板、铺满的流向图、设置、星标的小框、开着弹窗刷新、关掉的同时换页、去别的市场)。
#[test]
fn page_glue_for_back_closing_overlays_first_is_in_place() {
    for (file, lines) in [
        (
            "js/app.js",
            vec![
                "        try { window.history.pushState({ pbKey: entryKey, pbOver: true }, ''); } catch (error) { /* 不让加: 后退照旧离开这一页 */ }",
                "        leaving = setTimeout(left, 1500);        // 退的那一下过一会儿才做(做完有 popstate); 万一没有动静, 也不能一直等着",
                "    if (leaving) { waiting = function () { putHash(from); }; return; }      // 垫的那条正在退(见 PB.layer): 退完了再记, 不然会记错地方",
                "    if (!padded() && layers.length) layers[layers.length - 1].close();",
                "    else window.location.replace(link.href);",
            ],
        ),
        (
            "js/ui.js",
            vec![
                "    if (PB.layer) modalShut = PB.layer(function () { ui.closeModal(); });       // 后退(手机的返回键)先关弹窗, 不离开这一页",
                "      openPopover = { node: panel, button: button, align: align, shut: touchLayer(closePopover) };",
            ],
        ),
        ("js/research.js", vec!["    var shut = PB.layer ? PB.layer(function () { closeEvidenceDrawer(); state.tr.selectedId = ''; }) : function () {};    // 后退先关它"]),
        ("js/flow.js", vec!["      shut = on && PB.layer ? PB.layer(onLeave) : null;          // 铺满的时候后退: 先回到原来的大小"]),
    ] {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    }
}
