//! 实时监控的排版(顶上一行、两栏各自往下排、手机上合成一栏时订单簿挪到走势图后面、观察的地址三页换着看)和
//! 对手方页的一键复制地址: 页面上这几处的写法。界面另用无头浏览器实际走过(全是造的数据)。

use super::page::embedded;

#[test]
fn page_glue_for_live_layout_and_copying_is_in_place() {
    let expect = |file: &str, lines: &[&str]| {
        let text = embedded(file);
        for line in lines {
            assert!(text.contains(line), "{file} 里没有这一句: {line}");
        }
        assert!(!text.contains("innerHTML"), "{file} 不用 innerHTML");
    };
    expect(
        "js/live.js",
        &[
            "      parts.box.appendChild(parts.hero);",
            "        h('div', { class: 'stack' }, chartCard, flowsCard, who),",
            "        h('div', { class: 'stack' }, bookBox, fillsCard)));",
            "        panes[tab.value].classList.toggle('hidden', tab.value !== state.who);",
            "      return h('div', { class: 'flow-row', title: hint }, h('span', { class: 'what' }, title), slimBar(a, b, 'Up', 'Down'), h('span', { class: 'figure' }, figure));",
            "    var how = h('span', { title: fill.maker ? '它挂的单被别人吃掉了' : '它主动吃掉了别人挂的单' }, fill.maker ? '挂单' : '吃单');",
        ],
    );
    expect(
        "js/versus.js",
        &[
            "      copy.addEventListener('click', function () { copyAddresses(all, what); });",
            "      var rows = listRows(self.merged).filter(function (item) { return !item.self; });",
            "    PB.copy(items.map(function (item) { return item.address; }).join('\\n'), '已复制 ' + fmt.int(items.length) + ' 个' + what + '的地址, 一行一个');",
        ],
    );
    expect("js/util.js", &["    var done = function (ok) { PB.toast(ok ? note || '已复制' : '复制失败, 请手动选中复制', ok ? '' : 'bad'); return ok; };"]);
    let style = embedded("app.css");
    for line in [".live-status {", ".flow-row {", ".live-cols > .stack { display: contents; }", ".live-chart { order: 1; } .live-book { order: 2; }"] {
        assert!(style.contains(line), "app.css 里没有 {line}");
    }
}
