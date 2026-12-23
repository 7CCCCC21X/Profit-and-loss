//! 页面上的名字: 备注名的保存(先显示、排队存、只发改了的、失败退回)、显示哪个名字、改名字、名字的整理和看板一样、
//! Predict 主页的网址、快照里的备注名。用 node 跑页面自己的数据层; 机器上没有 node 时跳过。
//! 地址卡片和对话框这些直接改页面元素的, 在最后核对写法(界面另用无头浏览器实际走过)。

use serde_json::json;

use super::page::{embedded, page, run_node};
use crate::web::remarks::tidy;

const A: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const B: &str = "0xb2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
const C: &str = "0xc3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
const D: &str = "0xd4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4d4";
const MIXED_A: &str = "0xA1a1A1a1A1a1A1a1A1a1A1a1A1a1A1a1A1a1A1a1";

/// 改了的名字马上显示; 一次只发一个保存请求, 发的是"这几个地址改成什么"(前一个还没存完时攒着的几步并成一个);
/// 看板交回的整份换上来(顺便看到别的页面改的); 没存上就退回看板上的那一份, 并说一声。本来就是这样的不发请求。
#[test]
fn remark_names_show_at_once_and_only_the_changes_are_sent() {
    let body = r#"
        const { a: A, b: B, c: C, d: D, mixed: MIXED } = input;
        const toasts = [], events = [];
        PB.toast = (message, kind) => toasts.push([message, kind || '']);
        PB.on('names', () => events.push('names'));
        /* 假的看板: 每个保存请求先挂着, 测试说"回答"才照看板的规矩回答 */
        const server = { names: {}, calls: [], waiting: [], down: false };
        PB.source = { saveRemarks: (changes) => new Promise((resolve, reject) => {
          server.calls.push(changes);
          server.waiting.push(() => {
            if (server.down) return reject(new Error('连不上看板服务, 它还在运行吗?'));
            Object.keys(changes).forEach((key) => { if (changes[key]) server.names[key] = changes[key]; else delete server.names[key]; });
            resolve({ names: Object.assign({}, server.names) });
          });
        }) };
        const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((done) => setImmediate(done)); };
        const reply = async () => { server.waiting.shift()(); await settle(); };
        const shown = () => Object.assign({}, PB.remarks.shown);
        (async () => {
          const seen = {};
          /* 看板给的: 地址大小写不论; 名字也整理一遍; 不像地址的、空的不要 */
          PB.remarks.load({ [MIXED]: ' 甲 ', '0x12': '短地址', [B]: '' });
          seen.loaded = [shown(), PB.remarks.get(A.toUpperCase().replace('0X', '0x')), PB.remarks.get(C)];

          const first = PB.remarks.set(A, '  新的   名字 ');
          seen.optimistic = [PB.remarks.get(A), server.calls.length, events.length];
          const second = PB.remarks.set(B, '乙');
          const third = PB.remarks.set(C, '丙');
          const fourth = PB.remarks.set(C, '');
          seen.queued = [shown(), server.calls.length];
          await reply();
          seen.afterFirst = [server.calls[0], server.calls[1], await first];
          server.names[D] = '别的页面起的';
          await reply();
          seen.saved = [await second, await third, await fourth, shown(), server.waiting.length];

          /* 本来就是这样、不像地址的: 不发请求 */
          seen.same = [await PB.remarks.set(A, '新的 名字'), await PB.remarks.set('0x12', '甲'), await PB.remarks.change({}), server.calls.length];

          /* 断网: 先显示新名字, 没存上就退回去, 说一声 */
          server.down = true;
          const failed = PB.remarks.set(B, '改了');
          const later = PB.remarks.set(D, '');
          seen.trying = [PB.remarks.get(B), PB.remarks.get(D)];
          await reply();
          seen.down = [await failed, await later, PB.remarks.get(B), PB.remarks.get(D), server.waiting.length, toasts.splice(0)];
          server.down = false;

          /* 一次改好几个 */
          const many = PB.remarks.change({ [A]: '', [C]: ' 丙 ', [MIXED]: '' });
          await reply();
          seen.many = [server.calls[server.calls.length - 1], await many, shown()];
          seen.events = events.length > 4;
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B, "c": C, "d": D, "mixed": MIXED_A})) else {
        return;
    };
    let lower = |address: &str| address.to_lowercase();
    assert_eq!(found["loaded"], json!([{lower(A): "甲"}, "甲", ""]));
    // 马上显示(名字整理过), 只发了一个请求, 页面也被告知名字变了
    assert_eq!(found["optimistic"], json!(["新的 名字", 1, 1]));
    assert_eq!(found["queued"], json!([{lower(A): "新的 名字", lower(B): "乙"}, 1]));
    // 第一个存完才发第二个: 攒着的三步并成一个, 同一个地址后改的算数(C 起了名字又清掉)
    assert_eq!(found["afterFirst"], json!([{lower(A): "新的 名字"}, {lower(B): "乙", lower(C): ""}, true]));
    // 看板交回的整份换上来: 别的页面刚起的 D 也看得到了
    assert_eq!(found["saved"], json!([true, true, true, {lower(A): "新的 名字", lower(B): "乙", lower(D): "别的页面起的"}, 0]));
    assert_eq!(found["same"], json!([null, null, null, 2]));
    let undone = "备注名没保存上, 已经恢复成保存前的样子: 连不上看板服务, 它还在运行吗?";
    assert_eq!(found["trying"], json!(["改了", ""]));
    assert_eq!(found["down"], json!([false, false, "乙", "别的页面起的", 0, [[undone, "bad"]]]));
    assert_eq!(found["many"], json!([{lower(A): "", lower(C): "丙"}, true, {lower(B): "乙", lower(C): "丙", lower(D): "别的页面起的"}]));
    assert_eq!(found["events"], json!(true));
}

/// 显示的名字: 备注名 > 观察列表里旧版本留下的标签 > 平台昵称。各处改名字改的都是备注名, 不会加入观察列表;
/// 清掉名字时, 旧标签一起清掉(不然它又显示出来)。搜索框里备注名和昵称都搜得到。
#[test]
fn names_come_from_remarks_then_old_labels_then_nicknames() {
    let body = r#"
        const { a: A, b: B, c: C, d: D } = input;
        const calls = [];
        let failing = false, watchFailing = false;
        PB.toast = () => {};
        PB.source = {
          saveRemarks: (changes) => { calls.push(['remarks', changes]); return failing ? Promise.reject(new Error('磁盘满了')) : Promise.resolve({ names: Object.assign({}, PB.remarks.shown) }); },
          saveWatchlist: (items, base) => {
            calls.push(['watch', items.map((item) => [item.address, item.label])]);
            return watchFailing ? Promise.reject(new Error('磁盘满了')) : Promise.resolve({ items: items, revision: 'r' + calls.length });
          }
        };
        const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((done) => setImmediate(done)); };
        const names = (address) => [PB.nameOf(address), PB.remarkOf(address), PB.nameText(address)];
        (async () => {
          const seen = {};
          PB.names.set(A.toLowerCase(), '平台甲');
          PB.names.set(B.toLowerCase(), '平台乙');
          PB.watch.load([{ address: A, label: '旧标签', note: '', addedAt: 1 }, { address: C, label: '', note: '只有备注', addedAt: 1 }], 'r0');
          PB.remarks.load({ [B.toLowerCase()]: '备注乙' });
          seen.before = [A, B, C, D].map(names);

          seen.renamed = await PB.rename(A, ' 新名 ');
          await settle();
          seen.afterRename = [names(A), PB.watch.get(A).label, PB.watch.items.length, calls.splice(0)];
          seen.cleared = await PB.rename(A, '  ');
          await settle();
          seen.afterClear = [names(A), PB.watch.get(A).label, calls.splice(0)];
          /* 没观察的地址也能起名字, 不会因此加进观察列表 */
          seen.stranger = [await PB.rename(D, '路人丁'), names(D), PB.watch.has(D), calls.splice(0)];
          /* 本来就是这样: 不发请求 */
          seen.same = [await PB.rename(B, '备注乙'), await PB.rename(C, ''), calls.length];
          /* 存不上: 说没存上 */
          failing = true;
          seen.failed = [await PB.rename(B, '新的乙'), names(B)];
          /* 清名字时备注名清掉了、观察列表里的旧标签没清掉: 也算没存上(不说"已清除") */
          failing = false;
          watchFailing = true;
          PB.watch.load([{ address: A, label: '又一个旧标签', note: '', addedAt: 1 }], 'r9');
          PB.remarks.load({ [A.toLowerCase()]: '甲' });
          seen.halfFailed = [await PB.rename(A, ''), names(A)];
          output(seen);
        })();
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B, "c": C, "d": D})) else {
        return;
    };
    assert_eq!(
        found["before"],
        json!([
            ["旧标签", "旧标签", "旧标签\n平台甲"],
            ["备注乙", "备注乙", "备注乙\n平台乙"],
            ["", "", "\n"],
            ["", "", "\n"],
        ])
    );
    // 起了备注名: 盖过旧标签; 旧标签原样留在观察列表里(不多存一次), 观察列表还是两个
    assert_eq!(found["renamed"], json!(true));
    assert_eq!(found["afterRename"], json!([["新名", "新名", "新名\n平台甲"], "旧标签", 2, [["remarks", {A.to_lowercase(): "新名"}]]]));
    // 清掉名字: 备注名和旧标签都清掉, 显示回平台昵称
    assert_eq!(found["cleared"], json!(true));
    assert_eq!(
        found["afterClear"],
        json!([["平台甲", "", "\n平台甲"], "", [["remarks", {A.to_lowercase(): ""}], ["watch", [[A, ""], [C, ""]]]]])
    );
    assert_eq!(found["stranger"], json!([true, ["路人丁", "路人丁", "路人丁\n"], false, [["remarks", {D.to_lowercase(): "路人丁"}]]]));
    assert_eq!(found["same"], json!([null, null, 0]));
    assert_eq!(found["failed"], json!([false, ["备注乙", "备注乙", "备注乙\n平台乙"]]));
    // 备注名清掉了, 旧标签又回来了(观察列表没存上就恢复原样): 显示的是旧标签
    assert_eq!(found["halfFailed"], json!([false, ["又一个旧标签", "又一个旧标签", "又一个旧标签\n平台甲"]]));
}

/// 页面整理名字的规矩和看板一样(两头的空白去掉、中间连着的并成一个空格、最多 40 个字, 一个表情算一个字):
/// 页面上先显示的, 和看板存下来交回的一样, 不会一闪变个样。
#[test]
fn the_page_tidies_names_the_same_way_as_the_board() {
    let samples = [
        "  做市   商 A ".to_string(),
        "\t甲\n乙\u{3000}丙\r\n".to_string(),
        "x".repeat(50),
        "名".repeat(41),
        "😀".repeat(45),
        "a\u{1c}b\u{1f}c".to_string(),
        "\u{85}x\u{a0}y\u{2028}z\u{202f}w".to_string(),
        "\u{feff}保留零宽\u{200b}字符".to_string(),
        String::new(),
        "   ".to_string(),
        format!("{}😀", "a".repeat(39)),
    ];
    let Some(found) = run_node(&page("output(input.map((text) => PB.data.tidyName(text)));"), &json!(samples)) else {
        return;
    };
    let board: Vec<String> = samples.iter().map(|text| tidy(text)).collect();
    assert_eq!(found, json!(board));
    assert_eq!((&found[0], &found[2], &found[4]), (&json!("做市 商 A"), &json!("x".repeat(40)), &json!("😀".repeat(40))));
}

/// 去 Predict 主页的网址一律用地址: 有没有平台昵称、起没起备注名都一样。
/// "API 用户怎么查"的那个脚本导出的"主页链接"也是(接口给的地址, 不是昵称)。
#[test]
fn profile_links_always_use_the_address() {
    let body = r#"
        PB.names.set(input.a.toLowerCase(), 'Some One/?#');
        PB.names.set(input.c.toLowerCase(), '');
        PB.remarks.load({ [input.a.toLowerCase()]: '我起的甲', [input.b.toLowerCase()]: '我起的乙' });
        PB.watch.load([{ address: input.c, label: '旧标签丙', note: '', addedAt: 1 }], 'r0');
        output([PB.profileUrl(input.a), PB.profileUrl(input.b), PB.profileUrl(input.c)]);
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": MIXED_A, "b": B, "c": C})) else {
        return;
    };
    let base = "https://predict.fun/zh-cn/portfolio/";
    assert_eq!(found, json!([format!("{base}{MIXED_A}"), format!("{base}{B}"), format!("{base}{C}")]));
    let script = include_str!("../../../web/tools/api-check.js");
    let links: Vec<&str> = script.lines().filter(|line| line.contains(base)).map(str::trim).collect();
    assert_eq!(links.len(), 2, "{links:?}");
    assert!(links.iter().all(|line| line.contains("' + address;") || line.contains("' + account.address;")), "{links:?}");
}

/// 页面开头取备注名; 存的时候发 {"set": {地址: 名字}}, 看板交回的整份换上来。
/// 离线快照: 快照里带的那一份打底, 改了只存在这个浏览器里, 再打开同一个快照还在。
#[test]
fn remark_names_are_loaded_and_saved_through_the_board_or_the_snapshot() {
    let body = r#"
        const { a: A, b: B } = input;
        const asked = [];
        const replies = {
          '/api/meta': { fields: ['address'], recordFields: [], roundFields: [], online: false },
          '/api/status': { now: 1, today: '2026-12-03', days: [], sync: { enabled: false, jobs: [] } },
          '/api/names': { names: {} },
          '/api/watchlist': { items: [], revision: 'r0' },
          '/api/flags': { state: 'off', known: 0, api: [], all: {} }
        };
        global.document = { getElementById: () => null };
        global.fetch = (path, options) => {
          options = options || {};
          if (path === '/api/remarks') asked.push([options.method || 'GET', options.body ? JSON.parse(options.body) : null]);
          const data = path !== '/api/remarks' ? replies[path] : options.method === 'POST' ? { names: { [A.toLowerCase()]: '甲' } } : { names: { [B.toLowerCase()]: '乙' } };
          return Promise.resolve({ status: 200, ok: true, json: () => Promise.resolve(data) });
        };
        (async () => {
          const seen = {};
          await PB.data.init();
          await PB.data.loadRest();
          seen.loaded = [PB.remarks.get(B), PB.nameOf(B)];
          seen.saved = await PB.remarks.set(A, ' 甲 ');
          seen.after = [PB.remarks.get(A), PB.remarks.get(B)];
          seen.asked = asked;

          /* 离线快照 */
          const blob = {
            meta: { fields: ['address'], recordFields: [], roundFields: [], snapshot: true, online: false, generatedAt: 5 },
            status: { now: 1, today: '2026-12-03', days: [], sync: { enabled: false, jobs: [] } },
            days: {}, details: '', detailAddresses: [], names: {}, flags: {},
            watchlist: [{ address: B, label: '快照里的旧标签', note: '', addedAt: 1 }],
            remarks: { [A.toLowerCase()]: '快照里的' }
          };
          global.document = { getElementById: (id) => (id === 'snapshot-data' ? { textContent: JSON.stringify(blob) } : null) };
          await PB.data.init();
          await PB.data.loadRest();
          seen.snapshot = [PB.nameOf(A), PB.nameOf(B)];
          seen.snapshotSaved = [await PB.remarks.set(B, '快照里起的'), await PB.remarks.set(A, '')];
          seen.stored = PB.store.get('snapshot-remarks.5');
          await PB.data.init();
          await PB.data.loadRest();
          seen.reopened = [PB.nameOf(A), PB.nameOf(B)];
          output(seen);
        })().catch((error) => output({ error: String(error && error.stack || error) }));
    "#;
    let Some(found) = run_node(&page(body), &json!({"a": A, "b": B})) else {
        return;
    };
    assert_eq!(found.get("error"), None, "{found}");
    assert_eq!(found["loaded"], json!(["乙", "乙"]));
    assert_eq!(found["saved"], json!(true));
    assert_eq!(found["after"], json!(["甲", ""])); // 看板交回的整份里没有 B 了
    assert_eq!(found["asked"], json!([["GET", null], ["POST", {"set": {A.to_lowercase(): "甲"}}]]));
    assert_eq!(found["snapshot"], json!(["快照里的", "快照里的旧标签"]));
    assert_eq!(found["snapshotSaved"], json!([true, true]));
    assert_eq!(found["stored"], json!({B.to_lowercase(): "快照里起的"}));
    assert_eq!(found["reopened"], json!(["", "快照里起的"]));
}

/// 直接改页面元素的那几行: 跑不了浏览器, 核对写法还在(界面另用无头浏览器实际走过)。
#[test]
fn page_glue_for_names_and_the_address_card_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
    };
    expect(
        "js/ui.js",
        &[
            // 地址卡片: 只给鼠标用; 地址已经不在页面上、或在弹窗背后的背景元素上时不弹(弹窗内的地址允许弹出); 搜索框的下拉里不弹
            "if (event.pointerType !== 'mouse') return;",
            "if (!anchor.isConnected || (modalBack && !modalBack.contains(anchor))) return;",
            "if (options.card !== false) cardFor(link, address);",
            "title: options.card === false ? address : null",
            // 滚动、换页、按 Esc、点别处都收起来
            "window.addEventListener('scroll', function () { if (card) hideCard(); }, true);",
            "closePopover(); ui.closeModal(); hideCard();",
            "document.addEventListener('click', function (event) { if (card && !card.node.contains(event.target)) hideCard(); });",
            // Predict 主页: 新标签页打开, 不带上看板的网址
            "return h('a', Object.assign({ href: PB.profileUrl(address), target: '_blank', rel: 'noopener noreferrer',",
            // 改名字走 PB.rename(不加入观察列表); 名字只当文字放进页面
            "rename.addEventListener('click', function () { hideCard(); ui.renameDialog(address); });",
            "PB.rename(address, name).then(function (saved) {",
            "name || nick ? h('b', null, name || nick) : null,",
        ],
    );
    expect("js/app.js", &["ui.hideCard();", "ui.address(item.address, { star: false, link: false, card: false })", "PB.remarks.each(function (name, key) {"]);
    expect(
        "js/address.js",
        // 页头: 备注名和观察备注一个"备注…"按钮、一个对话框
        &["ui.profileLink(address, { class: 'btn small' }), notes,", "    notes.addEventListener('click', function () { notesDialog(address); });",
          "      if (named !== current) PB.rename(address, name.value).then(function (saved) { if (saved) PB.toast(named ? '备注名已保存' : '备注名已清除'); });"],
    );
    expect(
        "js/watch.js",
        &[
            "input.addEventListener('change', function () { PB.rename(entry.item.address, input.value); });",
            "var items = PB.watch.items.map(function (item) { return Object.assign({}, item, { label: PB.remarkOf(item.address) }); });",
            "Promise.all([result.saved, named ? PB.remarks.change(changes) : null]).then(function (saved) {",
            "return [entry.address, PB.remarkOf(entry.item.address), entry.item.note]",
        ],
    );
    // 页面上任何地方都不把名字当成 HTML
    for file in ["js/ui.js", "js/watch.js", "js/address.js", "js/data.js", "js/app.js"] {
        let text = embedded(file);
        assert!(!text.contains("innerHTML") && !text.contains("insertAdjacentHTML") && !text.contains("outerHTML"), "{file}");
    }
}

/// 全部已备注地址列表: 合并 remarks.json 的独立备注名与观察列表里的观察备注(去重、保留原大小写、过滤纯空白观察备注与无备注观察项),
/// 并检查排行榜、全部市场、顶栏搜索与观察列表"全部备注"标签页的接线。
#[test]
fn remark_entries_unify_standalone_remarks_and_watchlist_notes() {
    let body = r#"
        const { a: A, b: B, c: C, d: D, mixed: MIXED } = input;
        const pendingBefore = PB.remarks.pending;
        PB.remarks.load({ [A]: '独立大户', [B]: '重点观察' });
        PB.watch.load([
          { address: B.toUpperCase().replace('0X', '0x'), label: '', note: '高频尾盘扫单', addedAt: 1 },
          { address: C, label: '', note: '只写了观察备注', addedAt: 2 },
          { address: D, label: '', note: '   ', addedAt: 3 }
        ], 'rev-1');
        PB.names.set(D, '仅平台昵称');
        const entries = PB.remarkEntries();
        output({
          pending: [pendingBefore, PB.remarks.pending],
          has: [PB.hasRemark(MIXED), PB.hasRemark(B), PB.hasRemark(C), PB.hasRemark(D)],
          entries: entries.map((e) => [e.key, e.address, e.remark, e.note, e.watched])
        });
    "#;
    let Some(found) = run_node(&page(body), &json!({ "a": A, "b": B, "c": C, "d": D, "mixed": MIXED_A })) else {
        return;
    };
    assert_eq!(found["pending"], json!([true, false]));
    assert_eq!(found["has"], json!([true, true, true, false]), "独立备注名、观察备注都算已备注; 纯空白备注和平台昵称不算");
    let upper_b = format!("0x{}", B[2..].to_uppercase());
    assert_eq!(
        found["entries"],
        json!([
            [A, A, "独立大户", "", false],
            [B, upper_b, "重点观察", "高频尾盘扫单", true],
            [C, C, "", "只写了观察备注", true],
        ]),
        "应去重合并独立备注名与带观察备注的地址, 并排除无备注的观察项"
    );
    assert!(embedded("js/watch.js").contains("drawRemarksTab(mount, range, remarkEntries, ctx);"));
    assert!(embedded("js/board.js").contains("if (state.quick === 'remark' && !PB.hasRemark(row[0])) return false;"));
    assert!(embedded("js/all.js").contains("if (state.scope === 'remark' && !PB.hasRemark(row.address)) return false;"));
    assert!(embedded("js/app.js").contains("PB.go('/watch?tab=remarks');"));
}

