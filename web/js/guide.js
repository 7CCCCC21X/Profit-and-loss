// "是不是 API 用户"怎么查: 一步一步带着做的引导。
//
// 这个标记只有 predict.fun 网站自己能查。看板会先自动去查; 查不了的时候(部署在云服务器上通常会被 predict.fun 拒绝),
// 由用户在自己的电脑上、predict.fun 的页面里查, 再把结果导回来。这里负责: 把待查的地址填进查询代码给用户复制、
// 讲清楚每一步怎么做, 最后接到"导入查询结果"。查询代码本身是 tools/api-check.js(用户能在第 1 步里看到全文)。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;

  var SITE = 'https://predict.fun/';
  // 一次带多少个地址。查得越多越容易被 predict.fun 限流, 所以只给这几档, 不提供"全部"
  var SIZES = [100, 300, 1000];
  // 查询代码同时发 2 个请求、每个请求前歇 0.3 秒、一个地址要问两次: 算下来每个地址大约 0.6 秒
  var SECONDS_EACH = 0.6;
  var state = { size: 300 };
  // 开着的那个引导: 引导开着的时候又有地址有了标记(自动查到的、别的窗口导入的), 把待查的地址重新数一遍
  var live = null;
  PB.on('flags', function () {
    if (live && document.body.contains(live.body)) live.refresh();
    else live = null;
  });

  function step(title) {
    var item = h('li', null, h('h3', null, title));
    for (var i = 1; i < arguments.length; i++) if (arguments[i]) item.appendChild(arguments[i]);
    return item;
  }
  function text() { return h.apply(null, ['p', null].concat(Array.prototype.slice.call(arguments))); }
  function key(label) { return h('kbd', null, label); }
  function howLong(count) {
    var minutes = Math.ceil(count * SECONDS_EACH / 60);
    return minutes <= 1 ? '一分钟左右' : '大约 ' + minutes + ' 分钟';
  }

  // options.status: 现在自动查询是什么情况(一句话); options.onImport: 点"导入查询结果"时做什么
  function open(options) {
    options = options || {};
    var template = null;                        // 查询代码的原文; 取到之前是 null
    var sizeBox = h('span'), countNote = h('p');
    var preview = h('textarea', { class: 'input code', rows: 9, readonly: true, spellcheck: 'false', wrap: 'off', 'aria-label': '查询代码全文' });
    var copyButton = h('button', { class: 'btn primary', type: 'button', disabled: true }, '复制查询代码');
    var copied = h('p', { class: 'done', role: 'status' });        // 复制成了没有, 写在按钮下面
    var codeBox = h('details', { class: 'help' }, h('summary', null, '这段代码做什么? 可以先看一遍'),
      h('ul', null,
        h('li', null, '只向 predict.fun 自己的查询接口(graphql.predict.fun)发请求, 内容只有要查的地址;'),
        h('li', null, '不带登录信息, 不读页面上的任何内容, 不碰钱包 —— 所以不登录也能查;'),
        h('li', null, '同时最多 2 个请求, 每个请求前歇 0.3 秒; 连续 5 个地址查不成就自己停下, 不硬闯。')),
      preview);

    // 页面上出现过、还不知道标记的地址, 最近出现的在前; 这次带上前面的 state.size 个
    function chosen() { return PB.data.unknownFlags().slice(0, state.size); }
    function refresh() {
      var total = PB.data.unknownFlags().length, taking = Math.min(total, state.size);
      PB.clear(sizeBox);
      if (total > SIZES[0]) {
        var sizes = SIZES.filter(function (size, index) { return index === 0 || total > SIZES[index - 1]; });
        sizeBox.appendChild(ui.seg(sizes.map(function (size) {
          return { value: size, label: size >= total ? '全部 ' + fmt.int(total) + ' 个' : '最近 ' + fmt.int(size) + ' 个' };
        }), sizes.indexOf(state.size) >= 0 ? state.size : sizes[sizes.length - 1], function (size) { state.size = +size; refresh(); }, '这次带上多少个地址'));
      }
      countNote.textContent = !total
        ? '现在没有待查的地址: 页面上出现过的地址都已经有标记了。代码照样可以复制, 打开查询窗口以后把想查的地址粘贴进去就行。'
        : '页面上出现过、还不知道标记的地址有 ' + fmt.int(total) + ' 个(排行榜、轮次、对手方这些页面翻到哪, 那里的地址就排进来)。'
          + '这次带上' + (taking < total ? '最近出现的 ' : '全部 ') + fmt.int(taking) + ' 个, 查完' + howLong(taking) + '。'
          + (total > SIZES[SIZES.length - 1] ? '一次最多带 ' + fmt.int(SIZES[SIZES.length - 1]) + ' 个: 查完导入以后再来, 剩下的会接着排上。' : '');
      if (template !== null) preview.value = PB.data.flagScript(template, chosen()).code;
    }
    function load() {
      copyButton.disabled = true;
      preview.value = '正在取查询代码…';
      PB.source.checkScript().then(function (source) {
        template = source;
        copyButton.disabled = false;
        // 引导刚打开时这个按钮还点不了, 焦点落不上去; 现在补上, 用键盘的人可以直接回车
        if (live && live.body === body && !body.contains(document.activeElement)) copyButton.focus();
        refresh();
      }, function (error) {
        preview.value = (error && error.message) || '取不到查询代码';
        PB.toast((error && error.message) || '取不到查询代码', 'bad');
      });
    }
    copyButton.addEventListener('click', function () {
      if (template === null) return;
      var built = PB.data.flagScript(template, chosen());
      PB.copy(built.code).then(function (ok) {
        copied.classList.toggle('bad', !ok);
        if (ok) {
          copied.textContent = '已复制' + (built.count ? ', 里面带着 ' + fmt.int(built.count) + ' 个待查的地址' : '') + '。接着做第 2 步。';
          return;
        }
        // 浏览器不让这个页面写剪贴板(比如看板是用 http 打开的): 把代码全文展开、全选, 让用户自己按复制
        copied.textContent = '没能自动复制。代码已经在下面全选好了: 按 Ctrl+C(Mac 按 ⌘C)复制, 再接着做第 2 步。';
        codeBox.open = true;
        preview.focus();
        preview.select();
      });
    });

    var importButton = h('button', { class: 'btn', type: 'button' }, '导入查询结果…');
    importButton.addEventListener('click', function () {
      ui.closeModal();
      if (options.onImport) options.onImport();
    });
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    close.addEventListener('click', ui.closeModal);
    // 明文 http、又不是在本机打开的看板: 网络上经过的人能把查询代码换掉, 在最上面先说清楚。
    // (真被人从中间改了的话, 这句警告也能被一起删掉; 它是在出事之前提醒部署的人换成 https)
    var exposed = PB.data.sentInTheClear(location.protocol, location.hostname);

    var body = h('div', { class: 'guide' },
      h('p', { class: 'lead' },
        '"API 用户"是在 Predict 开通了程序化下单的账户, 多半是机器人或做市程序。这个标记只有 predict.fun 网站自己能查'
        + '(不是公开接口, 用 API Key 查不了)。看板会先自动去查; 自动查不了的时候 —— 看板部署在云服务器上通常是这样 —— '
        + '照下面四步, 在你自己的电脑上查好再导回来, 几分钟的事。'),
      options.status ? h('p', { class: 'note' }, '现在的情况: ' + options.status) : null,
      exposed ? h('p', { class: 'caution danger' },
        h('b', null, '这个看板是用 http:// 打开的, 没有加密。'),
        '网络上经过的人能把查询代码换成别的, 粘到 predict.fun 上就能动你的账户。请换成 https:// 打开(Railway 给的地址就是 https), '
        + '或者在你自己的电脑上运行看板、用 http://127.0.0.1 打开, 再来复制。') : null,
      h('ol', { class: 'steps' },
        step('复制查询代码',
          h('p', { class: 'caution' }, h('b', null, '先确认: '),
            '这段代码要粘到 predict.fun 的控制台里运行, 能做你在那个页面上能做的任何事。'
            + '只从你自己部署的(或者你完全信任的人部署的)、用 https:// 打开的看板复制; 别人发来的、来历不明的代码不要粘。'),
          countNote,
          h('div', { class: 'row' }, copyButton, sizeBox),
          copied,
          codeBox),
        step('在电脑上打开 predict.fun, 再打开控制台',
          text('查询不需要登录, 也不用连钱包。请开一个无痕(隐身)窗口来做, 不要在登录着 Predict、连着钱包的普通标签页里粘贴: '
            + '右键下面的链接, 选"在无痕窗口中打开"(Edge 叫 InPrivate, Firefox 叫隐私窗口)。'),
          h('div', { class: 'row' }, h('a', { class: 'btn', href: SITE, target: '_blank', rel: 'noopener noreferrer' }, '打开 predict.fun ↗')),
          text('页面打开以后按 ', key('F12'), '(Mac 按 ', key('⌥'), key('⌘'), key('J'), '), 在弹出的面板顶上点 Console(中文界面叫"控制台")。'),
          h('details', { class: 'help' }, h('summary', null, '各个浏览器怎么打开控制台'),
            h('ul', null,
              h('li', null, 'Chrome / Edge: ', key('F12'), ' 或 ', key('Ctrl'), key('Shift'), key('J'), '; Mac 是 ', key('⌥'), key('⌘'), key('J'), '。'),
              h('li', null, 'Firefox: ', key('F12'), ' 或 ', key('Ctrl'), key('Shift'), key('K'), '; Mac 是 ', key('⌥'), key('⌘'), key('K'), '。'),
              h('li', null, 'Safari: 先在"设置 → 高级"里勾上"显示网页开发者功能", 再按 ', key('⌥'), key('⌘'), key('C'), '。'),
              h('li', null, '手机浏览器没有控制台, 这一步要在电脑上做。')))),
        step('粘贴代码, 回车, 点"开始查询"',
          text('在控制台最下面的输入行里点一下, 粘贴(', key('Ctrl'), key('V'), ', Mac 是 ', key('⌘'), key('V'), '), 按回车。'),
          text('第一次粘贴多半会被浏览器拦住: 它会要你先亲手输入一句话(英文界面是 allow pasting)再回车, 然后重新粘贴一次。'
            + '这是浏览器在提醒大家, 别把来历不明的代码粘到这里 —— 这一段是你自己的看板给的, 全文在第 1 步里。'),
          text('页面上会弹出"Predict API 用户批量查询"窗口, 地址已经填好。点"开始查询", 等进度条走完; 中途可以点"停止", 再点"开始查询"只会接着查没查到的。')),
        step('把结果导回看板',
          text('查完以后点窗口里的"复制 CSV"(复制不了就点"下载 CSV"), 回到这个页面点下面的按钮, 把结果粘贴进去, 或者选刚下载的文件。'),
          h('div', { class: 'row' }, importButton),
          text('导入以后, 是 API 用户的地址后面会带上"API"。结果存在看板的缓存里: 重启看板、换一台电脑打开都还在。'))),
      h('details', { class: 'help' }, h('summary', null, '常见问题'),
        h('div', { class: 'faq' },
          h('p', null, h('b', null, '粘贴以后没有弹出窗口?'), '看一下地址栏是不是 predict.fun, 粘贴的是不是完整的一段(从 /* 开头到 })(); 结尾); 控制台里如果有红字, 多半是只粘了一半。'),
          h('p', null, h('b', null, '结果里一片"错误"?'), 'predict.fun 暂时不让查, 或者在限流。代码连续查不成会自己停下; 过十几分钟再点"开始查询", 已经查到的不会重查。'),
          h('p', null, h('b', null, '"未找到"是什么意思?'), '这个地址没有在 Predict 注册账户。导入以后看板里显示为"查不到账户"。'),
          h('p', null, h('b', null, '想查名单以外的地址?'), '查询窗口里可以直接粘贴任意地址, 一行一个; 看板这边在地址详情页也能看到每个地址的标记。'),
          h('p', null, h('b', null, '为什么不能全自动?'), 'predict.fun 通常会拦掉服务器机房发来的查询, 你自己浏览器里的则照常放行。所以看板查不了的时候, 只能借你的浏览器查这一下。'))));
    ui.modal('API 用户怎么查', body, [close], true);
    live = { body: body, refresh: refresh };
    refresh();
    load();
  }

  PB.guide = { open: open };
})();
