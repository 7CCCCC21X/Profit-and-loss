// "是不是 API 用户"怎么查: 一步一步带着做的引导。
//
// 这个标记只有 predict.fun 网站自己能查。看板会先自动去查; 查不了的时候(部署在云服务器上通常会被 predict.fun 拒绝),
// 由用户在自己的电脑上、predict.fun 的页面里查, 再把结果导回来。这里负责: 把待查的地址填进查询代码给用户复制、
// 讲清楚每一步怎么做, 最后接到"导入查询结果"。查询代码本身是 tools/api-check.js(用户能在第 1 步里看到全文)。
// 还有"导出全部地址": 看板缓存里这几天出现过的地址(去重), 还没查过的下载下来拿去查, 定期查一遍、导回来。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;

  var SITE = 'https://predict.fun/';
  // 一次带多少个地址。查得越多越容易被 predict.fun 限流, 所以只给这几档, 不提供"全部"
  var SIZES = [100, 300, 1000];
  // 查询代码默认那一档: 同时 3 个请求、每个请求前歇 0.2 秒、一个地址一般只问一次(接口回答按 0.3 秒算): 每个地址大约 0.17 秒
  var SECONDS_EACH = 0.17;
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
    if (minutes <= 1) return '一分钟左右';
    if (minutes < 60) return '大约 ' + minutes + ' 分钟';
    return '大约 ' + Math.floor(minutes / 60) + ' 小时' + (minutes % 60 ? ' ' + (minutes % 60) + ' 分钟' : '');
  }

  // options.status: 现在自动查询是什么情况(一句话); options.onImport: 点"导入查询结果"时做什么;
  // options.addresses: 这次要查的地址("导出全部地址"给的: 还没查过的, 参与轮数多的在前), 不给就用页面上出现过、还不知道标记的;
  // options.onExport: 点"导出全部地址"时做什么
  function open(options) {
    options = options || {};
    var given = options.addresses || null;
    var template = null;                        // 查询代码的原文; 取到之前是 null
    var sizeBox = h('span'), countNote = h('p');
    var preview = h('textarea', { class: 'input code', rows: 9, readonly: true, spellcheck: 'false', wrap: 'off', 'aria-label': '查询代码全文' });
    var copyButton = h('button', { class: 'btn primary', type: 'button', disabled: true }, '复制查询代码');
    var copied = h('p', { class: 'done', role: 'status' });        // 复制成了没有, 写在按钮下面
    var codeBox = h('details', { class: 'help' }, h('summary', null, '这段代码做什么? 可以先看一遍'),
      h('ul', null,
        h('li', null, '只向 predict.fun 自己的查询接口(graphql.predict.fun)发请求, 内容只有要查的地址;'),
        h('li', null, '不带登录信息, 不读页面上的任何内容, 不碰钱包 —— 所以不登录也能查;'),
        h('li', null, '每个地址一般只问一次; 默认同时 3 个请求、每个请求前歇 0.2 秒(窗口里可以换成"稳妥"、"快", 或者自己填同时几个、歇多久); 被限流时自动放慢、顺利了再慢慢恢复, 连续 5 个地址查不成就自己停下, 不硬闯。')),
      preview);

    // 待查的地址: 导出窗口给的(还没查过的, 参与轮数多的在前; 引导开着时有了标记的去掉),
    // 或者页面上出现过、还不知道标记的(最近出现的在前); 这次带上前面的 state.size 个
    function waiting() {
      if (!given) return PB.data.unknownFlags();
      return given.filter(function (address) { return !PB.flags.has(address.toLowerCase()); });
    }
    function chosen() { return waiting().slice(0, state.size); }
    function refresh() {
      var total = waiting().length, taking = Math.min(total, state.size), most = SIZES[SIZES.length - 1];
      PB.clear(sizeBox);
      if (total > SIZES[0]) {
        var sizes = SIZES.filter(function (size, index) { return index === 0 || total > SIZES[index - 1]; });
        sizeBox.appendChild(ui.seg(sizes.map(function (size) {
          return { value: size, label: size >= total ? '全部 ' + fmt.int(total) + ' 个' : (given ? '前 ' : '最近 ') + fmt.int(size) + ' 个' };
        }), sizes.indexOf(state.size) >= 0 ? state.size : sizes[sizes.length - 1], function (size) { state.size = +size; refresh(); }, '这次带上多少个地址'));
      }
      if (given) {
        countNote.textContent = !total
          ? '导出的地址都已经有标记了。代码照样可以复制, 打开查询窗口以后把想查的地址粘贴进去, 或者点"从文件读入"。'
          : '导出的地址里还没查过的有 ' + fmt.int(total) + ' 个(参与轮数多的在前)。'
            + '这次带上' + (taking < total ? '前面的 ' : '全部 ') + fmt.int(taking) + ' 个, 查完' + howLong(taking) + '。'
            + (total > most ? '代码里一次最多带 ' + fmt.int(most) + ' 个; 想一次查更多: 在"导出全部地址"里下载 TXT, 到查询窗口里点"从文件读入"。' : '');
      } else {
        countNote.textContent = !total
          ? '现在没有待查的地址: 页面上出现过的地址都已经有标记了。代码照样可以复制, 打开查询窗口以后把想查的地址粘贴进去就行。'
          : '页面上出现过、还不知道标记的地址有 ' + fmt.int(total) + ' 个(排行榜、轮次、对手方这些页面翻到哪, 那里的地址就排进来)。'
            + '这次带上' + (taking < total ? '最近出现的 ' : '全部 ') + fmt.int(taking) + ' 个, 查完' + howLong(taking) + '。'
            + (total > most ? '一次最多带 ' + fmt.int(most) + ' 个: 查完导入以后再来, 剩下的会接着排上。' : '');
      }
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
    var exportLink = h('button', { class: 'link', type: 'button' }, '打开导出全部地址');
    exportLink.addEventListener('click', function () { if (options.onExport) options.onExport(); });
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
          text('页面上会弹出"Predict API 用户批量查询"窗口, 地址已经填好。点"开始查询", 等进度条走完; 中途可以点"停止", 再点"开始查询"只会接着查没查到的。'),
          text('要查"导出全部地址"下载的 TXT: 在窗口里点"从文件读入", 选那个文件, 再点"开始查询"。')),
        step('把结果导回看板',
          text('查完以后点窗口里的"复制 CSV"(复制不了就点"下载 CSV"), 回到这个页面点下面的按钮, 把结果粘贴进去, 或者选刚下载的文件。'),
          h('div', { class: 'row' }, importButton),
          text('导入以后, 是 API 用户的地址后面会带上"API"。结果存在看板的缓存里: 重启看板、换一台电脑打开都还在。'))),
      h('details', { class: 'help' }, h('summary', null, '常见问题'),
        h('div', { class: 'faq' },
          h('p', null, h('b', null, '粘贴以后没有弹出窗口?'), '看一下地址栏是不是 predict.fun, 粘贴的是不是完整的一段(从 /* 开头到 })(); 结尾); 控制台里如果有红字, 多半是只粘了一半。'),
          h('p', null, h('b', null, '结果里一片"错误"?'), 'predict.fun 暂时不让查, 或者在限流。代码连续查不成会自己停下; 过十几分钟再点"开始查询", 已经查到的不会重查。'),
          h('p', null, h('b', null, '"未找到"是什么意思?'), '这个地址没有在 Predict 注册账户。导入以后看板里显示为"查不到账户"。'),
          h('p', null, h('b', null, '想查名单以外的地址?'), '查询窗口里可以直接粘贴任意地址, 一行一个, 或者点"从文件读入"; 看板这边在地址详情页也能看到每个地址的标记。'),
          h('p', null, h('b', null, '想把这些天出现过的地址都查一遍?'), '用"导出全部地址": 同一个地址只算一次, 能只下载还没查过的。'
            + '量大要查一阵(默认每个地址约 0.17 秒, 1 万个约半小时); 查询中随时可以点"下载 CSV"先导入, 下次导出就只剩没查的。 ',
            options.onExport ? exportLink : null),
          h('p', null, h('b', null, '为什么不能全自动?'), 'predict.fun 通常会拦掉服务器机房发来的查询, 你自己浏览器里的则照常放行。所以看板查不了的时候, 只能借你的浏览器查这一下。'))));
    ui.modal('API 用户怎么查', body, [close], true);
    live = { body: body, refresh: refresh };
    refresh();
    load();
  }

  // ---------- 导出全部地址 ----------
  // 看板缓存里这几天出现过的地址, 同一个地址只算一次, 带着 API 用户标记。还没查过的: 下载成 TXT(查询窗口里"从文件读入")、
  // 复制, 或者直接生成带着它们的查询代码; 全部的下载成 CSV。定期来导一次, 每次只查新出现的。
  // options.onImport: 点"导入查询结果"时做什么; options.onGuide(addresses): 用这些地址生成查询代码(打开引导)
  var RANGES = [7, 30, 60, 120];
  // TXT / 复制一次带多少个(参与轮数多的在前); 0 是全部
  var BATCHES = [1000, 5000, 20000];
  var exportState = { days: 30, batch: 5000 };
  var FLAG_WORDS = { 1: '是', 0: '否', 2: '查不到账户' };

  // 设置里的"导出还没查的地址": 看板管的几个市场这些天(和"导出全部地址"选的天数一样, 默认 30 天)出现过、还没有 API 用户标记
  // (没查过、也没导入过)的地址, 同一个地址只算一次, 参与轮数(几个市场加起来)多的在前, 下载成一行一个的 TXT。
  // onStep(第几个市场, 一共几个) 报进度。返回 Promise: { count 下载了几个, days, failed 读不出来的天数, labels 算了哪几个市场 }
  PB.exportUnchecked = function (onStep) {
    var markets = (PB.meta.markets || []).filter(function (item) { return item && item.series; });
    if (!markets.length) markets = [{ series: PB.meta.series, label: PB.marketLabel() }];
    var merged = new Map(), failed = 0, end = null, index = 0, days = exportState.days;
    function next() {
      if (index >= markets.length) return Promise.resolve();
      var market = markets[index++];
      if (onStep) onStep(index, markets.length);
      return PB.source.allAddresses(null, days, market.series).then(function (reply) {
        end = end || reply.end;
        failed += (reply.failed || []).length;
        PB.data.addressExport(reply).rows.forEach(function (row) {
          if (row.flag != null) return;           // 查过的、导入过的(看板上和这个页面上记着的)都去掉
          var key = row.address.toLowerCase(), have = merged.get(key);
          if (have) have.rounds += row.rounds || 0;
          else merged.set(key, { address: row.address, rounds: row.rounds || 0 });
        });
        return next();
      });
    }
    return next().then(function () {
      var list = Array.from(merged.values()).sort(function (a, b) { return b.rounds - a.rounds; }).map(function (item) { return item.address; });
      var result = { count: list.length, days: days, failed: failed, labels: markets.map(function (item) { return item.label || item.series; }) };
      if (!list.length) return result;
      var name = 'predict-unchecked-' + (markets.length > 1 ? 'all-' : PB.fileTag()) + end + '-' + days + 'd.txt';
      if (!PB.download(PB.partialName(name, failed > 0), list.join('\n') + '\n', 'text/plain;charset=utf-8')) result.count = 0;
      return result;
    });
  };
  PB.uncheckedDays = function () { return exportState.days; };

  // 这一份地址覆盖了哪些日子: 请求几天、有数据几天、没有数据几天、读不出来几天(窗口和导出的文件说的是同一套数)
  function coverage(reply) {
    var failed = (reply.failed || []).length, counted = reply.counted || 0, empty = Math.max(0, reply.days - counted - failed);
    var first = PB.dates.add(reply.end, 1 - reply.days);
    return (reply.days === 1 ? reply.end + ' 当天' : first + ' ~ ' + reply.end + ' 请求 ' + reply.days + ' 天') + ': 有数据 ' + counted + ' 天'
      + (empty ? ', 没有数据 ' + empty + ' 天(还没有已结算的轮次)' : '')
      + (failed ? ', 读不出来 ' + failed + ' 天(没算进来, 详情见看板的运行窗口)' : '');
  }
  function exportAll(options) {
    options = options || {};
    var asked = 0, current = null, page = options.page && PB.dates.valid(options.page.end) && options.page.days > 0 ? options.page : null;
    // 从排行榜打开的: 默认按那一页的日期范围算(和页面说的是同一件事); 也能换成到今天为止的历史范围
    var choice = page ? 'page' : exportState.days;
    function pageLabel() {
      var first = PB.dates.add(page.end, 1 - page.days);
      return '这一页(' + (page.days === 1 ? PB.dates.short(page.end) + (page.end === PB.today() ? ' 今天' : ' 当天') : PB.dates.short(first) + ' ~ ' + PB.dates.short(page.end)) + ')';
    }
    var rangeSeg = ui.seg((page ? [{ value: 'page', label: pageLabel(), title: '和排行榜这一页的日期范围一样' }] : []).concat(RANGES.map(function (days) {
      return { value: days, label: days === RANGES[RANGES.length - 1] ? '全部' : '近 ' + days + ' 天', title: days === RANGES[RANGES.length - 1] ? '到今天为止, 看板最多往前数 ' + days + ' 天' : '到今天为止的 ' + days + ' 天' };
    })), choice, function (value) {
      choice = value === 'page' ? 'page' : +value;
      if (choice !== 'page') exportState.days = choice;
      load();
    }, '算哪几天');
    var status = h('p', { class: 'note', role: 'status' });
    var kpis = h('div', { class: 'kpis export-kpis' });
    var batchBox = h('div', { class: 'row' });
    var takeNote = h('p', { class: 'note' });
    var txtButton = h('button', { class: 'btn primary', type: 'button', disabled: true }, '下载还没查的(TXT)');
    var copyButton = h('button', { class: 'btn', type: 'button', disabled: true }, '复制还没查的');
    var codeButton = h('button', { class: 'btn', type: 'button', disabled: true, title: '打开"API 用户怎么查"的引导: 复制的查询代码里直接带着这些地址(一次最多 1000 个)' }, '生成查询代码…');
    var csvButton = h('button', { class: 'btn', type: 'button', disabled: true, title: '每个地址一行: API 用户标记、出现了几天、参与轮数、净盈亏、最近一天' }, '下载全部(CSV)');
    // 全部地址只要地址本身: 一行一个, 参与轮数多的在前(粘到查询窗口、观察列表的批量添加里都认)
    var allTxtButton = h('button', { class: 'btn primary', type: 'button', disabled: true, title: '这些天玩过的全部地址, 同一个地址只算一次, 一行一个(参与轮数多的在前)' }, '下载全部地址(TXT)');
    var allCopyButton = h('button', { class: 'btn', type: 'button', disabled: true, title: '这些天玩过的全部地址, 同一个地址只算一次, 一行一个' }, '复制全部地址');
    var importButton = h('button', { class: 'btn', type: 'button' }, '导入查询结果…');
    var importedNote = h('p', { class: 'note' });
    var buttons = [txtButton, copyButton, codeButton, csvButton, allTxtButton, allCopyButton];

    // 这次要拿去查的: 还没查过的里参与轮数最多的前 exportState.batch 个(0 是全部)
    function taking() {
      var list = current ? current.unchecked : [];
      return exportState.batch && exportState.batch < list.length ? list.slice(0, exportState.batch) : list;
    }
    function fileName(kind, extension) {
      return 'predict-' + kind + '-' + PB.fileTag() + current.reply.end + '-' + current.reply.days + 'd.' + extension;
    }
    // TXT 里只放地址(一行一个, 拿去查询工具用), 写不了说明: 有日子没读出来、这份不全时, 和 CSV 一样在文件名上加 -partial, 提示里也说
    function txtName(kind) { return PB.partialName(fileName(kind, 'txt'), (current.reply.failed || []).length > 0); }
    function savedNote(count) {
      var failed = (current.reply.failed || []).length;
      return '已经交给浏览器保存: ' + fmt.int(count) + ' 个地址, 一行一个'
        + (failed ? '; 有 ' + failed + ' 天的数据读不出来, 这份不全(文件名带 -partial)' : '');
    }
    function showImported() {
      var info = PB.flagInfo.imported;
      importedNote.textContent = info && info.at
        ? '上次导入查询结果: ' + fmt.dateTime(info.at, PB.meta.utcOffset || 0) + '; 现在有 ' + fmt.int(info.count) + ' 个地址的标记是导入来的。'
        : '还没有导入过查询结果。';
    }
    // 这次查多少个: 下拉框(还没查的很多时档位有 4 个, 一排按钮在手机上放不下); 只列比还没查的少的档位, 再加"全部"
    function showBatch() {
      var waiting = current.unchecked.length;
      PB.clear(batchBox);
      var sizes = BATCHES.filter(function (size) { return size < waiting; });
      if (sizes.length) {
        var picked = exportState.batch && exportState.batch < waiting ? exportState.batch : 0;
        batchBox.appendChild(h('span', { class: 'note' }, '这次查'));
        // 换档只改下面的说明和按钮, 下拉框原样留着(焦点不丢)
        batchBox.appendChild(ui.select(sizes.map(function (size) { return { value: size, label: '前 ' + fmt.int(size) + ' 个' }; })
          .concat([{ value: 0, label: '全部 ' + fmt.int(waiting) + ' 个' }]), picked, function (value) { exportState.batch = +value; showTake(); }, '这次查多少个'));
      }
      showTake();
    }
    function showTake() {
      var waiting = current.unchecked.length, list = taking();
      takeNote.textContent = !waiting ? '这些地址都查过了, 不用再查。等有新的地址出现再来导出。'
        : '这次带上参与轮数最多的 ' + fmt.int(list.length) + ' 个, 查完' + howLong(list.length) + '。'
          + (list.length < waiting ? '查完导入以后再来导出, 剩下的接着排上。' : '');
      [txtButton, copyButton, codeButton].forEach(function (button) { button.disabled = !waiting; });
      txtButton.textContent = waiting ? '下载还没查的 ' + fmt.int(list.length) + ' 个(TXT)' : '下载还没查的(TXT)';
    }
    function show() {
      var reply = current.reply, rows = current.rows, waiting = current.unchecked.length, counts = { 1: 0, 0: 0, 2: 0 };
      rows.forEach(function (row) { if (row.flag != null) counts[row.flag] = (counts[row.flag] || 0) + 1; });
      var share = function (count) { return rows.length ? fmt.pct(count / rows.length) : ''; };
      status.textContent = coverage(reply) + '。';
      PB.clear(kpis);
      kpis.appendChild(ui.kpi('去重后的地址', fmt.int(rows.length), '同一个地址只算一次'));
      kpis.appendChild(ui.kpi('API 用户', fmt.int(counts[1]), share(counts[1])));
      kpis.appendChild(ui.kpi('不是 API 用户', fmt.int(counts[0]), share(counts[0])));
      kpis.appendChild(ui.kpi('平台上查不到', fmt.int(counts[2]), '没有 Predict 账户'));
      kpis.appendChild(ui.kpi('还没查', fmt.int(waiting), waiting ? '全查完' + howLong(waiting) : '都查过了'));
      csvButton.disabled = allTxtButton.disabled = allCopyButton.disabled = !rows.length;
      allTxtButton.textContent = rows.length ? '下载全部 ' + fmt.int(rows.length) + ' 个地址(TXT)' : '下载全部地址(TXT)';
      showBatch();
    }
    function load() {
      var mine = ++asked;
      current = null;
      buttons.forEach(function (button) { button.disabled = true; });
      txtButton.textContent = '下载还没查的(TXT)';           // 按钮上不留上一次数出来的个数
      allTxtButton.textContent = '下载全部地址(TXT)';
      PB.clear(kpis);
      PB.clear(batchBox);
      takeNote.textContent = '';
      var end = choice === 'page' ? page.end : null, days = choice === 'page' ? page.days : exportState.days;
      status.textContent = '正在数这 ' + days + ' 天出现过的地址…(天数多的话要等几秒到几十秒)';
      PB.source.allAddresses(end, days).then(function (reply) {
        if (mine !== asked || !body.isConnected) return;
        var parts = PB.data.addressExport(reply);
        current = { reply: reply, rows: parts.rows, unchecked: parts.unchecked };
        show();
      }, function (error) {
        if (mine !== asked || !body.isConnected) return;
        var msg = (error && error.message) || '请求失败';
        PB.toast('读取全部地址失败: ' + msg, 'bad');
        status.textContent = '没能数出来: ' + msg;
      });
    }
    txtButton.addEventListener('click', function () {
      var list = taking();
      if (list.length && PB.download(txtName('unchecked'), list.join('\n') + '\n', 'text/plain;charset=utf-8')) {
        PB.toast(savedNote(list.length));
      }
    });
    copyButton.addEventListener('click', function () { var list = taking(); if (list.length) PB.copy(list.join('\n')); });
    codeButton.addEventListener('click', function () {
      if (!current || !options.onGuide) return;
      var list = current.unchecked.slice();
      ui.closeModal();
      options.onGuide(list);
    });
    function allAddresses() { return current ? current.rows.map(function (row) { return row.address; }) : []; }
    allTxtButton.addEventListener('click', function () {
      var list = allAddresses();
      if (list.length && PB.download(txtName('addresses'), list.join('\n') + '\n', 'text/plain;charset=utf-8')) {
        PB.toast(savedNote(list.length));
      }
    });
    allCopyButton.addEventListener('click', function () {
      var list = allAddresses();
      if (list.length) PB.copy(list.join('\n'), '已复制 ' + fmt.int(list.length) + ' 个地址, 一行一个');
    });
    csvButton.addEventListener('click', function () {
      if (!current) return;
      var usd = function (value) { return value == null ? '' : (value / PB.MICRO).toFixed(6); };
      var reply = current.reply, mine = withRemarks.checked;
      // 文件开头写明统计范围、实际计入几天、哪几天没读出来; 有日子没读出来, 文件名加 -partial
      var info = PB.rangeNotes({ dates: PB.dates.list(reply.end, reply.days), failed: reply.failed || [], days: [], counted: reply.counted }, [
        ['地址数', current.rows.length + ' 个(同一个地址只算一次)'],
        ['API用户标记', '是 = API 用户; 否 = 不是; 查不到账户 = 平台上没有这个账户; 未查 = 还没查过。这份文件可以原样导回看板'],
        mine ? ['注意', '带着你的备注名(私人的), 发给别人之前先看一眼'] : null
      ]);
      // 平台昵称是公开的; 备注名是你自己起的, 勾了才带上
      PB.csv(PB.partialName(fileName('addresses', 'csv'), info.partial), ['地址', '平台昵称'].concat(mine ? ['备注名'] : []).concat(['API用户标记', '出现天数', '参与轮数', '净盈亏', '最近一天']),
        current.rows.map(function (row) {
          var nick = PB.names.get(row.address.toLowerCase()) || '';
          return [row.address, nick].concat(mine ? [PB.remarkOf(row.address)] : [])
            .concat([row.flag == null ? '未查' : FLAG_WORDS[row.flag] || '', row.days, row.rounds, usd(row.pnl), row.last]);
        }), info.notes);
    });
    var withRemarks = h('input', { type: 'checkbox' });
    importButton.addEventListener('click', function () {
      ui.closeModal();
      if (options.onImport) options.onImport();
    });
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    close.addEventListener('click', ui.closeModal);

    var body = h('div', { class: 'guide export' },
      h('p', { class: 'lead' }, '看板缓存里这些天出现过的地址, 同一个地址只算一次, 带着"是不是 API 用户"的标记。'
        + '还没查过的可以导出来, 到 predict.fun 上查好再导回来; 隔一阵来一次, 每次只查新出现的。'),
      h('div', { class: 'row export-range' }, h('span', { class: 'note' }, '算哪几天'), rangeSeg),
      status,
      kpis,
      h('h3', null, '还没查过的'),
      batchBox,
      takeNote,
      h('div', { class: 'row' }, txtButton, copyButton, options.onGuide ? codeButton : null),
      h('h3', null, '全部地址'),
      h('div', { class: 'row' }, allTxtButton, allCopyButton, h('span', { class: 'note' }, '只有地址, 一行一个, 参与轮数多的在前')),
      h('div', { class: 'row' }, csvButton, h('span', { class: 'note' }, '每个地址一行: 平台昵称、标记、出现了几天、参与轮数、净盈亏、最近一天')),
      h('label', { class: 'note check-line', title: '备注名是你自己起的, 只存在这个看板里; 不勾的话 CSV 里只有平台上公开的昵称' }, withRemarks, ' CSV 里带上我的备注名(私人的, 发给别人时别勾)'),
      h('h3', null, '定期更新 API 标记'),
      h('ol', { class: 'export-steps' },
        h('li', null, '点"下载还没查的(TXT)"(或者"复制还没查的")。'),
        h('li', null, '照"API 用户怎么查"的引导, 在 predict.fun 上打开查询窗口, 点"从文件读入"选这个文件(复制的就直接粘贴), 再点"开始查询"。'
          + '少于 1000 个的话, 点"生成查询代码…"更省事: 代码里直接带着这些地址。'),
        h('li', null, '查完点窗口里的"下载 CSV", 回到看板点下面的"导入查询结果…"选这个文件。'),
        h('li', null, '下次再来导出, 就只剩还没查过的(新出现的地址)。量大可以分几次: 中途停下, 先下载 CSV 导入。')),
      importedNote,
      h('div', { class: 'row' }, importButton));
    ui.modal('导出全部地址(去重)', body, [close], true);
    showImported();
    load();
  }

  PB.guide = { open: open, exportAll: exportAll };
})();
