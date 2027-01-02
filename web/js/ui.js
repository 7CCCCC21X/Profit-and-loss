// 通用界面组件: 指标卡、表格、分页、地址、方向标记、浮层等。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt;
  var ui = PB.ui = {};

  // 站内链接: 点了直接切换视图(有些环境里改地址栏的 # 不管用, 所以不依赖它)
  PB.link = function (path, attrs) {
    var node = h('a', Object.assign({ href: '#' + path }, attrs || {}));
    node.addEventListener('click', function (event) {
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.button) return;
      event.preventDefault();
      PB.go(path);
    });
    for (var i = 2; i < arguments.length; i++) {
      var child = arguments[i];
      if (child != null) node.appendChild(child instanceof Node ? child : document.createTextNode(String(child)));
    }
    return node;
  };

  // "返回排行榜"这类按钮: 从那个页面点进来的, 就像浏览器的后退一样回去(回到原来的那一页、原来滚到的地方)
  PB.backLink = function (view, attrs, text) {
    var node = h('a', Object.assign({ href: PB.backHref ? PB.backHref(view) : '#/' + view }, attrs || {}), text);
    node.addEventListener('click', function (event) {
      if (event.metaKey || event.ctrlKey || event.shiftKey || event.button) return;
      event.preventDefault();
      PB.back(view);
    });
    return node;
  };

  ui.pnl = function (micro, options) {
    options = options || {};
    var text = options.compact ? fmt.compact(micro, true) : fmt.signed(micro, options.digits);
    return h('span', { class: 'num ' + (micro > 0 ? 'gain' : micro < 0 ? 'loss' : 'muted') }, text);
  };
  ui.tone = function (value) { return value > 0 ? 'gain' : value < 0 ? 'loss' : ''; };
  // ROI(净盈亏 ÷ 投入): 赚的绿、亏的红, 鼠标停上去写着怎么算的; 没有投入的写"–"。
  // stake: { invested 投入, minted 其中铸造的本金(没有就不写), buy 买入额 }(都是百万分之一 USDT); 带 * 的是投入里算了铸造本金的
  ui.roi = function (pnl, stake, digits) {
    var invested = stake ? stake.invested : null;
    if (!(invested > 0)) return h('span', { class: 'num muted', title: '没有投入(一笔买入都没有), 算不了 ROI' }, '–');
    var minted = stake.minted > 0;
    return h('span', { class: 'num roi ' + (pnl > 0 ? 'gain' : pnl < 0 ? 'loss' : 'muted'),
      title: '净盈亏 ' + fmt.signed(pnl) + ' ÷ 投入 ' + fmt.usd(invested) + (minted ? '(买入 ' + fmt.usd(stake.buy != null ? stake.buy : invested - stake.minted) + ' + 铸造后卖出的本金约 ' + fmt.usd(stake.minted) +
        ': 它卖出的份额比买入的多, 多卖的是先按 1 USDT 一份铸造出来的)' : '') },
      fmt.signedPct(pnl / invested, digits == null ? 1 : digits), minted ? h('small', { class: 'muted' }, '*') : null);
  };

  // 方向 / 结果: 0 = Up, 1 = Down, 2 = 平局
  ui.side = function (value, text) {
    if (value === 0) return h('span', { class: 'side up' }, text || 'Up');
    if (value === 1) return h('span', { class: 'side down' }, text || 'Down');
    if (value === 2) return h('span', { class: 'side' }, text || '平局');
    return h('span', { class: 'muted' }, text || '–');
  };

  // 观察列表的星标: ☆ 点一下就加入; ★(已经在观察列表里)点一下先问一声要不要移除(取消收藏容易误点), 移除以后提示里能撤销
  function paintStar(button, lit) {
    button.className = 'star' + (lit ? ' on' : '');
    button.textContent = lit ? '★' : '☆';
    button.setAttribute('aria-pressed', lit ? 'true' : 'false');
    button.title = lit ? '已在观察列表里; 点一下会先问要不要移除' : '加入观察列表';
  }
  ui.star = function (address) {
    var button = h('button', { class: 'star', type: 'button', 'data-star': address });
    paintStar(button, PB.watch.has(address));
    button.addEventListener('click', function (event) {
      event.stopPropagation();
      if (PB.watch.has(address)) { askRemove(button, address); return; }
      paintStar(button, true);
      // 存上了才说"已加入"; 没存上(观察列表那边会说原因)就把星标改回去
      PB.watch.add(address).then(function (saved) {
        if (saved) PB.toast('已加入观察列表' + (severalMarkets() ? '(各市场共用)' : ''));
        else paintStar(button, PB.watch.has(address));
      });
    });
    return button;
  };
  function severalMarkets() { return (PB.meta.markets || []).length > 1; }
  // 观察列表变了(在哪儿改的都算, 也包括撤销): 页面上所有星标照着改, 同一个地址出现几次的都一样
  PB.on('watch', function () {
    Array.prototype.forEach.call(document.querySelectorAll('button.star[data-star]'), function (button) {
      paintStar(button, PB.watch.has(button.getAttribute('data-star')));
    });
  });

  // 要不要移除的小框: 挂在页面最外层(表格是能横着滑的框, 挂在里面会被裁掉), 贴着星标; 默认的按钮是"保留"。
  // 点外面、按 Esc、页面滚动都算保留; 框开着时再点一次星标也是关掉 —— 连点两下不会移除("移除"不在星标的位置上)
  var starAsk = null;
  function closeStarAsk(refocus) {
    if (!starAsk) return;
    var ask = starAsk;
    starAsk = null;
    ask.panel.remove();
    ask.shut();
    ask.button.setAttribute('aria-expanded', 'false');
    if (refocus && ask.button.isConnected) ask.button.focus({ preventScroll: true });
  }
  ui.closeStarAsk = closeStarAsk;
  document.addEventListener('pointerdown', function (event) {
    if (starAsk && !starAsk.panel.contains(event.target) && !starAsk.button.contains(event.target)) closeStarAsk(false);
  }, true);
  window.addEventListener('scroll', function (event) {
    if (starAsk && !(event.target instanceof Node && starAsk.panel.contains(event.target))) closeStarAsk(false);
  }, true);
  window.addEventListener('resize', function () { closeStarAsk(false); });
  function askRemove(button, address) {
    if (starAsk && starAsk.button === button) { closeStarAsk(true); return; }
    closeStarAsk(false);
    var item = PB.watch.get(address) || {}, name = PB.nameOf(address) || fmt.short(address);
    var keep = h('button', { class: 'btn small primary', type: 'button' }, '保留');
    var drop = h('button', { class: 'btn small danger', type: 'button' }, '移除');
    var panel = h('div', { class: 'popover star-ask', role: 'dialog', 'aria-label': '从观察列表移除 ' + name + '?' },
      h('p', { class: 'ask-title' }, '从观察列表移除 ', h('b', null, name), '?'),
      item.note ? h('p', { class: 'note' }, '它的观察备注会一起删掉(备注名留着); 移除以后提示里可以撤销。') : h('p', { class: 'note' }, '移除以后提示里可以撤销。'),
      severalMarkets() ? h('p', { class: 'note' }, '观察列表各市场共用: 移除以后所有市场都不再观察它。') : null,
      h('div', { class: 'actions' }, keep, drop));
    keep.addEventListener('click', function () { closeStarAsk(true); });
    drop.addEventListener('click', function () {
      closeStarAsk(true);
      removeWithUndo(address, name);
    });
    panel.addEventListener('keydown', function (event) {
      if (event.key === 'Escape') { event.stopPropagation(); closeStarAsk(true); return; }
      if (event.key !== 'Tab') return;
      // Tab 在两个按钮之间转
      event.preventDefault();
      (document.activeElement === keep ? drop : keep).focus({ preventScroll: true });
    });
    document.body.appendChild(panel);
    // 放在星标下面(下面放不下就放上面), 左边和星标对齐, 不伸出屏幕
    var edge = button.getBoundingClientRect(), width = panel.offsetWidth, height = panel.offsetHeight;
    var room = document.documentElement.clientWidth, tall = window.innerHeight;
    var top = edge.bottom + 6;
    if (top + height > tall - 8 && edge.top - 6 - height >= 8) top = edge.top - 6 - height;
    panel.style.top = Math.round(Math.max(8, top)) + 'px';
    panel.style.left = Math.round(Math.max(8, Math.min(edge.left, room - 8 - width))) + 'px';
    button.setAttribute('aria-expanded', 'true');
    starAsk = { panel: panel, button: button, address: address, shut: touchLayer(function () { closeStarAsk(true); }) };
    keep.focus({ preventScroll: true });
  }
  // 移除, 提示里给"撤销"(观察备注一起放回来); 没存上的观察列表那边会说原因, 星标跟着 watch 事件改回去
  function removeWithUndo(address, name) {
    var item = PB.watch.get(address);
    if (!item) return;
    PB.watch.remove(address).then(function (saved) {
      if (!saved) return;
      var undo = h('button', { class: 'link toast-undo', type: 'button' }, '撤销');
      var toast = PB.toast(['已从观察列表移除 ' + name + (severalMarkets() ? '(各市场共用)' : '') + ' ', undo], '', 10000);
      undo.addEventListener('click', function () {
        undo.disabled = true;
        PB.watch.restore([item]).then(function (back) {
          toast.remove();
          PB.toast(back ? '已放回观察列表' + (item.note ? '(观察备注也回来了)' : '') : '没放回去, 观察列表那边写着原因', back ? '' : 'bad');
        });
      });
    });
  }

  // "API 用户"标记: 平时显示"API"(是)和"待查"(没查过、也没导入过; 查过不是的什么都不写); full 为真时, "不是 / 查不到"也写出来
  var WAIT_TIP = '待查: 还没查过这个地址是不是 API 用户, 也没导入过。右上角"设置"里可以导出还没查的地址, 拿去 predict.fun 查完再导回来';
  ui.apiTag = function (address, full) {
    var flag = PB.flagOf(address);
    if (flag === 1) return h('span', { class: 'tag api', title: 'API 用户: 这个账户在 Predict 开通了程序化下单, 多半是机器人或做市程序' }, 'API');
    if (!full) return PB.flagUnknown && PB.flagUnknown(address) ? h('span', { class: 'tag wait', title: WAIT_TIP }, '待查') : null;
    if (flag === 0) return h('span', { class: 'tag', title: '查过了: 这个账户没有开通程序化下单' }, '非 API 用户');
    if (flag === 2) return h('span', { class: 'tag', title: 'Predict 上查不到这个地址对应的账户' }, 'API 用户: 查不到账户');
    if (PB.meta.snapshot || !PB.openFlagGuide) return h('span', { class: 'tag wait', title: WAIT_TIP }, 'API 用户: 待查');
    var unknown = h('button', { class: 'tag ask', type: 'button', title: '还没查过这个地址是不是 API 用户, 也没导入过。点一下看怎么查' }, 'API 用户: 待查 · 怎么查?');
    unknown.addEventListener('click', function (event) { event.preventDefault(); event.stopPropagation(); PB.openFlagGuide(); });
    return unknown;
  };

  // 地址: 有名字(备注名/昵称)时显示名字 + 缩写地址, 没有就只显示缩写地址; 是 API 用户的后面带一个"API"。
  // 鼠标停在上面一会儿, 弹出地址卡片(见下面); options.card === false 时不弹(比如搜索框的下拉里), 改成提示完整地址
  ui.address = function (address, options) {
    options = options || {};
    var name = options.name != null ? options.name : PB.nameOf(address);
    var body = h('span', { class: 'addr' + (name ? '' : ' plain'), title: options.card === false ? address : null },
      name ? h('span', { class: 'name' }, name) : null,
      h('span', { class: 'hex' }, options.full ? address : fmt.short(address)));
    var link = options.link === false ? body : PB.link('/address/' + address, {}, body);
    if (options.card !== false) cardFor(link, address);
    return h('span', { class: 'addr-row', 'data-addr': options.tag === false ? null : address.toLowerCase(), 'data-show-anom': options.anomaly === true ? '1' : null }, options.star === false ? null : ui.star(address), link,
      options.tag === false ? null : ui.apiTag(address),
      options.tag === false || options.anomaly !== true ? null : ui.anomalyBadge(address));
  };
  ui.anomalyBadge = function (address) {
    var badges = PB.anomalyBadges;
    if (!badges || !address) return null;
    var info = badges[address.toLowerCase()];
    if (!info) return null;
    var lvl = info.level || 0;
    var icon = lvl >= 3 ? '🔴' : lvl === 2 ? '🟠' : lvl === 1 ? '🟡' : '★';
    var cls = 'anom-pill ' + (lvl >= 3 ? 'lvl-3' : lvl === 2 ? 'lvl-2' : lvl === 1 ? 'lvl-1' : 'lvl-pin');
    var label = lvl >= 3 ? '三级' : lvl === 2 ? '二级' : lvl === 1 ? '一级' : '追踪';
    var tip = (info.strategy ? info.strategy + ' · ' : '') + ((info.rules && info.rules.length) ? info.rules.join(' / ') : '重点追踪异常钱包');
    var el = h('span', { class: cls, title: tip }, icon, h('span', { class: 'anom-pill-lbl' }, label));
    el.addEventListener('click', function (ev) {
      ev.preventDefault();
      ev.stopPropagation();
      PB.go('/anomalies/' + address);
    });
    return el;
  };
  // 问过看板才知道哪些地址"待查"(见 PB.flagUnknown): 知道了不整页重画, 只给已经画出来、还没有标记的地址补上
  PB.on('flagsnone', function (keys) {
    var waiting = new Set(keys || []);
    Array.prototype.forEach.call(document.querySelectorAll('.addr-row[data-addr]'), function (row) {
      var key = row.getAttribute('data-addr');
      if (!waiting.has(key) || row.querySelector('.tag')) return;
      var tag = ui.apiTag(key);
      if (tag) row.appendChild(tag);
    });
  });
  PB.on('anomalybadges', function () {
    Array.prototype.forEach.call(document.querySelectorAll('.addr-row[data-addr][data-show-anom="1"]'), function (row) {
      var key = row.getAttribute('data-addr');
      var existing = row.querySelector('.anom-pill');
      var next = ui.anomalyBadge(key);
      if (existing && !next) existing.remove();
      else if (!existing && next) row.appendChild(next);
      else if (existing && next && existing.textContent !== next.textContent) existing.replaceWith(next);
    });
  });

  // 填地址的输入框: 也认备注名和昵称。打字时下拉里给候选(观察列表、备注名、看板认得的昵称), 选一个就填进完整地址;
  // 回车时框里写的是名字也能对上(名字一样的只有一个, 或者只有一个名字里带着这几个字)。返回 { input, list, resolve() }:
  // list(datalist)要和 input 一起放进页面; resolve() 给 { address } 或 { error: 给人看的一句 }
  var choiceSeq = 0;
  ui.addressInput = function (attrs) {
    var id = 'address-choices-' + (++choiceSeq);
    var list = h('datalist', { id: id });
    var input = h('input', Object.assign({ class: 'input', type: 'text', autocomplete: 'off', spellcheck: 'false', list: id }, attrs || {}));
    function fill() {
      var lower = input.value.trim().toLowerCase(), found = [], seen = {};
      function add(address, name) {
        var key = address.toLowerCase();
        if (seen[key] || found.length >= 20) return;
        seen[key] = true;
        found.push({ address: key, name: name || '' });
      }
      if (lower && !PB.isAddress(lower)) {
        PB.watch.items.forEach(function (item) {
          var name = PB.nameOf(item.address);
          if ((name && name.toLowerCase().indexOf(lower) >= 0) || item.address.toLowerCase().indexOf(lower) >= 0) add(item.address, name);
        });
        PB.remarks.each(function (name, key) { if (name.toLowerCase().indexOf(lower) >= 0) add(key, name); });
        if (lower.length >= 2) PB.names.forEach(function (name, key) { if (name && name.toLowerCase().indexOf(lower) >= 0) add(key, PB.nameOf(key) || name); });
      }
      PB.clear(list);
      found.forEach(function (item) { list.appendChild(h('option', { value: item.address, label: (item.name ? item.name + ' · ' : '') + fmt.short(item.address) })); });
    }
    input.addEventListener('input', PB.debounce(fill, 120));
    return { input: input, list: list, resolve: function () { return PB.data.findAddress(input.value); } };
  };

  // 去 predict.fun 上看这个地址的个人主页: 新标签页打开, 不告诉那边是从哪个网页点过去的
  ui.profileLink = function (address, attrs) {
    return h('a', Object.assign({ href: PB.profileUrl(address), target: '_blank', rel: 'noopener noreferrer',
      title: '在新标签页打开它在 predict.fun 上的个人主页' }, attrs || {}), 'Predict 主页 ↗');
  };

  // 起备注名 / 改备注名: 显示在各处的地址旁边; 只存在这个看板里, 不会把地址加进观察列表。留空保存 = 不要名字了
  ui.renameDialog = function (address) {
    var current = PB.remarkOf(address), nick = PB.names.get(address.toLowerCase()) || '';
    var input = h('input', { class: 'input', maxlength: 40, value: current, placeholder: '比如: 做市商 A、尾盘狙击手', spellcheck: 'false' });
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var clear = current ? h('button', { class: 'btn', type: 'button' }, '清除名字') : null;
    var save = h('button', { class: 'btn primary', type: 'button' }, '保存');
    function finish(name) {
      ui.closeModal();
      PB.rename(address, name).then(function (saved) {
        if (saved) PB.toast(PB.data.tidyName(name) ? '备注名已保存' : '备注名已清除');
      });
    }
    cancel.addEventListener('click', ui.closeModal);
    if (clear) clear.addEventListener('click', function () { finish(''); });
    save.addEventListener('click', function () { finish(input.value); });
    input.addEventListener('keydown', function (event) { if (event.key === 'Enter') { event.preventDefault(); finish(input.value); } });
    // 标题里写明是给哪个地址起的(名字之外再写一遍地址的头尾): 弹窗开着时页面换了, 也不会弄错是谁
    var who = (current || nick ? (current || nick) + ' · ' : '') + PB.fmt.short(address);
    ui.modal((current ? '改备注名: ' : '起备注名: ') + who, h('div', { class: 'rename' },
      h('p', { class: 'note' }, h('span', { class: 'hex' }, address)),
      nick ? h('p', { class: 'note' }, 'Predict 上的昵称: ' + nick) : null,
      ui.formRow('备注名(显示在地址旁边, 最多 40 个字)', input),
      h('p', { class: 'note' }, '只存在这个看板里, 不会改 Predict 上的昵称, 也不会把地址加进观察列表。留空保存就是不要名字了' +
        (nick ? ', 显示回平台昵称' : '') + '。')), [cancel, clear, save]);
    input.select();
  };

  // ---------- 地址卡片 ----------
  // 鼠标在地址上停一会儿, 旁边弹出一张小卡片: 完整地址、Predict 上的主页、查看对手方、起备注名、复制地址。
  // 只给鼠标用: 触屏一点就进了地址页, 键盘一格一格 Tab 过去也不会弹; 同样几样在地址页上方都有按钮。
  // 卡片挂在 body 上(表格外面套着可以横着滚动的框, 挂在格子里会被裁掉), 滚动、点别处、按 Esc、换页都会收起来。
  var card = null;          // 开着的卡片: { node, anchor }
  var cardTimer = 0;        // 等着弹出或者等着收起的那一个
  var CARD_WAIT = 240, CARD_SWITCH = 120, CARD_LINGER = 220;
  function hideCard() {
    clearTimeout(cardTimer);
    cardTimer = 0;
    if (card) { card.node.remove(); card = null; }
  }
  function hideCardSoon() {
    clearTimeout(cardTimer);
    cardTimer = setTimeout(hideCard, CARD_LINGER);
  }
  function showCard(anchor, address) {
    hideCard();
    var modalBack = document.querySelector('.modal-back');
    if (!anchor.isConnected || (modalBack && !modalBack.contains(anchor))) return;
    var name = PB.remarkOf(address), nick = PB.names.get(address.toLowerCase()) || '';
    var link = ui.profileLink(address, { class: 'act' });
    // 离线快照里没有对手方页
    var peers = PB.meta && PB.meta.snapshot ? null : PB.link('/versus/' + address, { class: 'act', title: '看它的成交都是和谁做的' }, '查看对手方');
    var rename = h('button', { class: 'act', type: 'button' }, name ? '改备注名…' : '起备注名…');
    var copy = h('button', { class: 'act', type: 'button' }, '复制地址');
    link.addEventListener('click', hideCard);
    if (peers) peers.addEventListener('click', hideCard);
    rename.addEventListener('click', function () { hideCard(); ui.renameDialog(address); });
    copy.addEventListener('click', function () { hideCard(); PB.copy(address); });
    var node = h('div', { class: 'addr-card' },
      h('div', { class: 'who' },
        name || nick ? h('b', null, name || nick) : null,
        name && nick && nick !== name ? h('div', { class: 'also' }, '平台昵称: ' + nick) : null,
        h('div', { class: 'full' }, address)),
      link, peers, rename, copy);
    node.addEventListener('pointerenter', function () { clearTimeout(cardTimer); });
    node.addEventListener('pointerleave', hideCardSoon);
    document.body.appendChild(node);
    // 默认放在地址下面、左边对齐; 下面放不下就放到上面, 伸出屏幕就往回挪
    var edge = anchor.getBoundingClientRect(), room = document.documentElement.clientWidth, tall = document.documentElement.clientHeight;
    var top = edge.bottom + 6;
    if (top + node.offsetHeight > tall - 8 && edge.top - 6 - node.offsetHeight >= 8) top = edge.top - 6 - node.offsetHeight;
    node.style.left = Math.round(Math.max(8, Math.min(edge.left, room - 8 - node.offsetWidth))) + 'px';
    node.style.top = Math.round(top) + 'px';
    card = { node: node, anchor: anchor };
  }
  function cardFor(anchor, address) {
    anchor.addEventListener('pointerenter', function (event) {
      if (event.pointerType !== 'mouse') return;
      clearTimeout(cardTimer);
      if (card && card.anchor === anchor) return;
      // 已经开着一张(从一个地址挪到另一个): 换得快一点
      cardTimer = setTimeout(function () { showCard(anchor, address); }, card ? CARD_SWITCH : CARD_WAIT);
    });
    anchor.addEventListener('pointerleave', function (event) {
      if (event.pointerType !== 'mouse') return;
      if (card) hideCardSoon();
      else { clearTimeout(cardTimer); cardTimer = 0; }
    });
    anchor.addEventListener('click', hideCard);
  }
  window.addEventListener('scroll', function () { if (card) hideCard(); }, true);
  window.addEventListener('resize', hideCard);
  window.addEventListener('blur', hideCard);
  document.addEventListener('click', function (event) { if (card && !card.node.contains(event.target)) hideCard(); });
  ui.hideCard = hideCard;
  ui.bindAddressCard = cardFor;

  // 页内跳转(排行榜的"跳到榜单"、策略页顶上的直达、地址页的定位条): 滚到 node, 上边正好露在顶栏下面(顶栏是停在上面的),
  // 焦点也放过去(键盘接着 Tab 就是那一块里的东西)
  ui.jumpTo = function (node) {
    if (!node || !node.isConnected) return;
    var bar = document.querySelector('.topbar');
    window.scrollTo(0, Math.max(0, node.getBoundingClientRect().top + window.scrollY - (bar ? bar.offsetHeight : 0) - 10));
    if (!node.hasAttribute('tabindex')) node.setAttribute('tabindex', '-1');
    node.focus({ preventScroll: true });
  };
  // 一排页内跳转的按钮: items 是 [{ label, target(节点), title }], 没有 target 的不画
  ui.jumpBar = function (label, items, attrs) {
    var bar = h('nav', Object.assign({ class: 'jump-bar', 'aria-label': label }, attrs || {}));
    items.filter(function (item) { return item.target; }).forEach(function (item) {
      var button = h('button', { class: 'btn small', type: 'button', title: item.title || null }, item.label);
      button.addEventListener('click', function () { ui.jumpTo(item.target); });
      bar.appendChild(button);
    });
    return bar;
  };

  // 表单里的一行: 说明文字 + 输入框, 用 for / id 连起来(读屏软件念得出这个框是填什么的, 点说明文字光标也会进框)
  var formRows = 0;
  ui.formRow = function (text, control) {
    if (!control.id) control.id = 'field-' + (++formRows);
    return h('div', { class: 'form-row' }, h('label', { for: control.id }, text), control);
  };

  // 表格里的小比例条
  ui.mini = function (ratio, cls) {
    var width = PB.clamp((ratio || 0) * 100, 0, 100);
    return h('span', { class: 'mini' }, h('i', { class: cls || '', style: { width: width.toFixed(1) + '%' } }));
  };

  ui.kpi = function (label, value, note, options) {
    options = options || {};
    return h('div', { class: 'kpi' + (options.cls ? ' ' + options.cls : ''), title: options.title || null },
      h('div', { class: 'label' }, label),
      h('div', { class: 'value ' + (options.tone || '') }, value),
      note ? h('div', { class: 'note' }, note) : null);
  };

  ui.card = function (title, sub) {
    var card = h('section', { class: 'card' });
    if (title) card.appendChild(h('div', { class: 'card-head' }, h('h2', null, title), sub ? h('span', { class: 'sub' }, sub) : null));
    for (var i = 2; i < arguments.length; i++) {
      var child = arguments[i];
      if (child == null || child === false) continue;
      if (Array.isArray(child)) child.forEach(function (item) { if (item) card.appendChild(item); });
      else card.appendChild(child instanceof Node ? child : document.createTextNode(String(child)));
    }
    return card;
  };

  ui.seg = function (options, current, onChange, label, reclick) {
    var box = h('div', { class: 'seg', role: 'group', 'aria-label': label || null });
    options.forEach(function (option) {
      var button = h('button', { type: 'button', 'aria-pressed': String(option.value) === String(current) ? 'true' : 'false', title: option.title || null, 'data-value': String(option.value) }, option.label);
      button.addEventListener('click', function () {
        if (!reclick) {
          if (button.getAttribute('aria-pressed') === 'true') return;
        }
        // 先自己标出选了哪个: 调用方只重画受影响的那一块的话, 这一排按钮(和它上面的焦点)原样留着
        Array.prototype.forEach.call(box.children, function (other) { other.setAttribute('aria-pressed', other === button ? 'true' : 'false'); });
        onChange(option.value);
      });
      box.appendChild(button);
    });
    return box;
  };

  // 条件不是在这排按钮上改的(比如点了别处的"清空"): 照新的值标出选中的那个(都不是就一个也不标)
  ui.segSet = function (box, value) {
    Array.prototype.forEach.call(box.children, function (button) {
      button.setAttribute('aria-pressed', button.getAttribute('data-value') === String(value) ? 'true' : 'false');
    });
  };

  ui.select = function (options, current, onChange, label) {
    var select = h('select', { class: 'input', 'aria-label': label || null, title: label || null });
    options.forEach(function (option) {
      var node = h('option', { value: String(option.value) }, option.label);
      if (String(option.value) === String(current)) node.selected = true;
      select.appendChild(node);
    });
    select.addEventListener('change', function () { onChange(select.value); });
    return select;
  };

  // 自定义轮数区间筛选器: 支持任意整数下限(至少 ≥)、上限(以下/最多 ≤)、快捷档位和常用组合
  ui.roundsFilter = function (config) {
    config = config || {};
    var minPresets = config.minPresets || [0, 5, 10, 30, 50, 100, 200];
    var maxPresets = config.maxPresets || [0, 5, 10, 20, 50, 100];
    var combos = config.combos || [
      { label: '低频 1–10 轮', min: 1, max: 10, tip: '适合筛选低频狙击、精选出手的地址' },
      { label: '中频 10–50 轮', min: 10, max: 50, tip: '排除偶发小号与高频做市地址' },
      { label: '排除高频 ≤80 轮', min: 0, max: 80, tip: '过滤全天高频刷单与做市机器人' }
    ];
    var curMin = parseBound(config.min), curMax = parseBound(config.max);
    if (curMin > 0 && curMax > 0 && curMin > curMax) { var tmp = curMin; curMin = curMax; curMax = tmp; }

    function parseBound(raw) {
      if (raw == null || raw === '') return 0;
      var text = String(raw).trim();
      if (!text) return 0;
      var num = parseInt(text, 10);
      if (!isFinite(num) || num <= 0) return 0;
      return Math.min(num, 99999);
    }
    function labelText(min, max) {
      if (min > 0 && max > 0) return min === max ? '正好 ' + min + ' 轮' : min + '–' + max + ' 轮';
      if (min > 0) return '轮数 ≥ ' + min;
      if (max > 0) return '轮数 ≤ ' + max;
      return '轮数不限';
    }
    function titleText(min, max) {
      var base = config.label || '轮数范围筛选';
      if (min > 0 && max > 0) return base + '：' + (min === max ? '正好 ' + min + ' 轮' : '至少 ' + min + ' 轮且最多 ' + max + ' 轮') + '（点击自定义）';
      if (min > 0) return base + '：至少 ' + min + ' 轮（点击可自定义或设上限）';
      if (max > 0) return base + '：最多 ' + max + ' 轮（点击可自定义或设下限）';
      return base + '：当前不限，点击自定义最少/最多轮数';
    }

    var textSpan = h('span', { class: 'rounds-trigger-txt' }, labelText(curMin, curMax));
    var caret = h('span', { class: 'rounds-trigger-caret', 'aria-hidden': 'true' }, '▾');
    var button = h('button', {
      type: 'button',
      class: 'input rounds-trigger' + (curMin || curMax ? ' is-active' : ''),
      'aria-label': titleText(curMin, curMax),
      title: titleText(curMin, curMax)
    }, textSpan, caret);

    function paintTrigger() {
      textSpan.textContent = labelText(curMin, curMax);
      var tip = titleText(curMin, curMax);
      button.title = tip;
      button.setAttribute('aria-label', tip);
      button.classList.toggle('is-active', !!(curMin || curMax));
    }

    var recount = null;
    var anchor = ui.popover(button, function (panel, close) {
      panel.classList.add('rounds-pop');
      var dirty = false;

      var minIn = h('input', {
        class: 'input num rounds-in', type: 'number', min: 0, max: 99999, step: 1, inputmode: 'numeric',
        placeholder: '最少(不限)', value: curMin || '', 'aria-label': '最少轮数'
      });
      var maxIn = h('input', {
        class: 'input num rounds-in', type: 'number', min: 0, max: 99999, step: 1, inputmode: 'numeric',
        placeholder: '最多/以下', value: curMax || '', 'aria-label': '最多轮数(含该轮数)'
      });
      var applyBtn = h('button', { class: 'btn primary small', type: 'button' }, '应用');
      var preview = h('div', { class: 'rounds-hint muted' });
      var minBtns = [], maxBtns = [];
      var countSpan = h('span', { class: 'rounds-count muted' });
      var resetBtn = h('button', { class: 'btn small ghost', type: 'button' }, '重置不限');
      var doneBtn = h('button', { class: 'btn small', type: 'button' }, '完成');

      function readInputs() {
        var lo = parseBound(minIn.value), hi = parseBound(maxIn.value);
        var swapped = false;
        if (lo > 0 && hi > 0 && lo > hi) { var t = lo; lo = hi; hi = t; swapped = true; }
        return { min: lo, max: hi, swapped: swapped };
      }
      function refreshPanel() {
        var r = readInputs();
        if (r.swapped) {
          preview.textContent = '最少大于最多，应用时将自动互换为 ' + r.min + '–' + r.max + ' 轮';
          preview.classList.add('warn');
        } else {
          preview.classList.remove('warn');
          if (r.min > 0 && r.max > 0) preview.textContent = '区间：' + (r.min === r.max ? '正好 ' + r.min + ' 轮' : r.min + '–' + r.max + ' 轮（含边界）') + ' · 按回车或点应用生效';
          else if (r.min > 0) preview.textContent = '筛选：至少 ' + r.min + ' 轮（≥ ' + r.min + '） · 留空右侧表示不设上限';
          else if (r.max > 0) preview.textContent = '筛选：最多 ' + r.max + ' 轮（≤ ' + r.max + '，含 ' + r.max + ' 轮）';
          else preview.textContent = '输入任意整数自定义区间，留空或填 0 表示不限';
        }
        minBtns.forEach(function (item) { item.btn.setAttribute('aria-pressed', item.val === curMin ? 'true' : 'false'); });
        maxBtns.forEach(function (item) { item.btn.setAttribute('aria-pressed', item.val === curMax ? 'true' : 'false'); });
        resetBtn.disabled = !(curMin || curMax || minIn.value.trim() || maxIn.value.trim());
        countSpan.textContent = typeof config.countText === 'function' ? (config.countText() || '') : '';
      }
      function commit(nextMin, nextMax, closeAfter) {
        if (nextMin > 0 && nextMax > 0 && nextMin > nextMax) { var t = nextMin; nextMin = nextMax; nextMax = t; }
        var changed = nextMin !== curMin || nextMax !== curMax;
        curMin = nextMin;
        curMax = nextMax;
        dirty = false;
        minIn.value = curMin || '';
        maxIn.value = curMax || '';
        paintTrigger();
        if (changed && typeof config.onChange === 'function') config.onChange(curMin, curMax);
        refreshPanel();
        if (closeAfter) close();
        else {
          placePopover();
          if (window.requestAnimationFrame) window.requestAnimationFrame(placePopover);
        }
      }
      function commitInputs(closeAfter) {
        var r = readInputs();
        commit(r.min, r.max, closeAfter);
      }

      minIn.addEventListener('input', function () { dirty = true; refreshPanel(); });
      maxIn.addEventListener('input', function () { dirty = true; refreshPanel(); });
      minIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { ev.preventDefault(); commitInputs(true); } });
      maxIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { ev.preventDefault(); commitInputs(true); } });
      applyBtn.addEventListener('click', function () { commitInputs(true); });
      resetBtn.addEventListener('click', function () { commit(0, 0, true); });
      doneBtn.addEventListener('click', function () {
        if (dirty) commitInputs(true);
        else close();
      });

      var minRow = h('div', { class: 'rounds-pills' });
      minPresets.forEach(function (val) {
        var b = h('button', { type: 'button', class: 'rounds-pill', 'aria-pressed': val === curMin ? 'true' : 'false' }, val ? '≥' + val : '不限');
        b.addEventListener('click', function () {
          var nextMax = curMax > 0 && val > curMax ? 0 : curMax;
          commit(val, nextMax, false);
        });
        minBtns.push({ val: val, btn: b });
        minRow.appendChild(b);
      });

      var maxRow = h('div', { class: 'rounds-pills' });
      maxPresets.forEach(function (val) {
        var b = h('button', { type: 'button', class: 'rounds-pill', 'aria-pressed': val === curMax ? 'true' : 'false' }, val ? '≤' + val : '不限');
        b.addEventListener('click', function () {
          var nextMin = val > 0 && curMin > val ? 0 : curMin;
          commit(nextMin, val, false);
        });
        maxBtns.push({ val: val, btn: b });
        maxRow.appendChild(b);
      });

      var comboRow = h('div', { class: 'rounds-combos' });
      combos.forEach(function (c) {
        var b = h('button', { type: 'button', class: 'rounds-combo-btn', title: c.tip || null }, c.label);
        b.addEventListener('click', function () { commit(c.min, c.max, true); });
        comboRow.appendChild(b);
      });

      panel.appendChild(h('h3', null, '自定义轮数区间'));
      panel.appendChild(h('div', { class: 'rounds-inputs' }, minIn, h('span', { class: 'rounds-sep' }, '–'), maxIn, applyBtn));
      panel.appendChild(preview);
      panel.appendChild(h('h3', null, '快捷下限（至少多少轮）'));
      panel.appendChild(minRow);
      panel.appendChild(h('h3', null, '快捷上限（多少轮以下 / 最多）'));
      panel.appendChild(maxRow);
      if (combos.length) {
        panel.appendChild(h('h3', null, '常用场景'));
        panel.appendChild(comboRow);
      }
      panel.appendChild(h('div', { class: 'rounds-foot' }, countSpan, h('span', { class: 'spacer' }), resetBtn, doneBtn));
      recount = function () { if (countSpan.isConnected && typeof config.countText === 'function') countSpan.textContent = config.countText() || ''; };
      refreshPanel();
    }, 'left');

    anchor.classList.add('rounds-anchor');
    return {
      node: anchor,
      button: button,
      // 小框开着的时候数据换了: "符合几个"跟着换
      recount: function () { if (recount) recount(); },
      sync: function (min, max) {
        curMin = parseBound(min);
        curMax = parseBound(max);
        if (curMin > 0 && curMax > 0 && curMin > curMax) { var t = curMin; curMin = curMax; curMax = t; }
        paintTrigger();
      }
    };
  };

  ui.empty = function (title, text, action) {
    return h('div', { class: 'empty' }, h('h3', null, title), text ? h('p', null, text) : null, action || null);
  };

  // 几天里有读不出来的日子(看板照样回 200, 那一天带着 error): 说一声, 给"重试"(只重新要这一块)
  ui.failedDays = function (count, retry) {
    var again = h('button', { class: 'btn small', type: 'button' }, '重试');
    again.addEventListener('click', function () { again.disabled = true; again.textContent = '正在重试…'; retry(); });
    return h('span', { class: 'failed-days loss', role: 'status' }, '有 ' + count + ' 天的数据读不出来(详情见看板运行窗口), 没算进来 ', again);
  };
  ui.legend = function (items) {
    return h('div', { class: 'legend' }, items.map(function (item) {
      return h('span', null, h('i', { class: item.cls + (item.line ? ' line' : '') }), item.label);
    }));
  };

  // 正在输入: 焦点在 root 里的输入框上, 或者在页面弹出来的小框(轮数 / 数值区间、微差门槛……)里 —— 这些小框挂在页面最外层,
  // 不在 root 里; 这时候整块重画, 正填了一半的数就没了
  ui.typingIn = function (root) {
    var element = document.activeElement;
    // 正在微差的小框里挑阈值(刚点了"百分比", 焦点在按钮上): 也先不动, 不然正好有一轮结算, 小框就自己关了
    if (element && element.closest && element.closest('.tight-pop')) return true;
    if (!element || !/^(INPUT|TEXTAREA|SELECT)$/.test(element.tagName)) return false;
    return root.contains(element) || !!(element.closest && element.closest('.popover'));
  };
  // 手机、窄窗口: 大份的数据用到才取(省流量), 占地方的块默认收起
  ui.phoneScreen = function () { return !!(window.matchMedia && window.matchMedia('(max-width: 760px)').matches); };
  // 手机这么窄的屏幕(热力图一格只有十来个像素宽, 手指点不准): "逐小时明细"默认展开, 一行一个钟点, 点一行就是选那个小时
  ui.narrowScreen = function () { return !!(window.matchMedia && window.matchMedia('(max-width: 480px)').matches); };
  ui.hourSpan = function (hour) { return PB.pad(hour) + ':00–' + PB.pad((hour + 1) % 24) + ':00'; };

  // 日期 × 钟点的格子图: 一行一天(按 rows 的先后从上往下), 一格一个钟点(按钮), 最右一列是这一天的合计。
  // 整张图只占一个 Tab 位置, 方向键在格子间移动: 走到边上就停住(不会变成页面的"← → 换日期", 也不滚页面)。
  // config: {
  //   label: 整张图读出来的名字, rows: [{ date, marked(正在看的那一天), total(合计那一格的内容), totalTitle }],
  //   cell(row, hour) -> { cls(颜色等, 接在 hm-cell 后面), label(读出来的这一格), hint() -> { head, rows }(悬停的提示) },
  //   current: 正在看的钟点(在 marked 的那一行标出来), onCell(date, hour): 点了一格
  // }
  // 一行不是一天的(比如一行一个星期几): 行给 head(行头的字, 读出来也用它)、headTitle 和 key(点格子时代替日期交给 onCell)
  ui.hourGrid = function (config) {
    var grid = h('div', { class: 'hourmap', role: 'grid', 'aria-label': config.label });
    var head = h('div', { class: 'hm-row hm-head', role: 'row' }, h('span', { role: 'columnheader' }));
    for (var hour = 0; hour < 24; hour++) head.appendChild(h('span', { role: 'columnheader', class: hour % 3 ? 'minor' : null }, PB.pad(hour)));
    head.appendChild(h('span', { role: 'columnheader', class: 'hm-total' }, '合计'));
    grid.appendChild(head);
    var buttons = [], first = null;
    config.rows.forEach(function (row) {
      var key = row.key != null ? row.key : row.date, name = row.head != null ? row.head : row.date;
      var header;
      if (row.head != null) header = h('span', { class: 'hm-date', role: 'rowheader', title: (row.headTitle || row.head) + (row.marked ? ' · 正在看' : '') }, row.head);
      else {
        var weekday = PB.dates.weekday(row.date);
        header = h('span', { class: 'hm-date', role: 'rowheader', title: row.date + ' ' + weekday + (row.marked ? ' · 正在看' : '') },
          PB.dates.short(row.date), h('span', { class: 'wd' }, ' ' + weekday));
      }
      var line = h('div', { class: 'hm-row' + (row.marked ? ' marked' : ''), role: 'row' }, header);
      for (var hour = 0; hour < 24; hour++) {
        var look = config.cell(row, hour), picked = !!row.marked && config.current === hour;
        var node = h('button', {
          type: 'button', role: 'gridcell', tabindex: '-1', class: 'hm-cell ' + look.cls + (picked ? ' sel' : ''),
          'aria-label': name + ' ' + ui.hourSpan(hour) + ' ' + look.label
        });
        if (look.hint) PB.hint(node, look.hint);
        (function (at) { node.addEventListener('click', function () { config.onCell(key, at); }); })(hour);
        if (!first || (picked && !first.picked)) first = { node: node, picked: picked };
        buttons.push(node);
        line.appendChild(node);
      }
      line.appendChild(h('span', { class: 'hm-total', title: row.totalTitle || null }, row.total));
      grid.appendChild(line);
    });
    if (first) first.node.setAttribute('tabindex', '0');
    grid.addEventListener('keydown', function (event) {
      var index = buttons.indexOf(document.activeElement), move = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -24, ArrowDown: 24 }[event.key];
      if (index < 0 || move == null) return;
      event.preventDefault();      // 方向键归这张图: 走到边上就停在那儿, 不会变成"换日期"、也不滚页面
      var next = index + move;
      if (next < 0 || next >= buttons.length || (Math.abs(move) === 1 && Math.floor(next / 24) !== Math.floor(index / 24))) return;
      buttons[index].setAttribute('tabindex', '-1');
      buttons[next].setAttribute('tabindex', '0');
      buttons[next].focus();
    });
    return grid;
  };

  // 交易类型的小标签: 名字; 轮数太少的(仅供参考)淡一些。提示里说像到什么程度。row 是这个地址在 range 里的那一行(排行榜、对手方都用)
  ui.kindTag = function (range, row) {
    var judged = range.styleOf(row), verdict = judged.verdict, name = PB.calc.STYLE_NAMES[verdict.kind];
    var level = verdict.level === 'strong' ? '很像' : verdict.level === 'fair' ? '比较像' : '只有 ' + judged.m.rounds + ' 轮, 仅供参考';
    return h('span', { class: 'kind-tag ' + verdict.level, title: name + ' · ' + level + ' · 按成交行为推断, 点地址进去看依据' }, name);
  };

  // 名次(range.standing 给的): 赚了的写"盈利榜第 N", 亏了的写"亏损榜第 N"(从亏得最多的数起), 和排行榜上这两张榜的名次一样;
  // 不赚不亏的写"第 N"。光写一个"第 9,224"看不出是靠前还是靠后
  ui.standingText = function (standing) {
    return standing.pnl > 0 ? '盈利榜第 ' + fmt.int(standing.rank)
      : standing.pnl < 0 ? '亏损榜第 ' + fmt.int(standing.lossRank) : '第 ' + fmt.int(standing.rank);
  };
  ui.standingTitle = function (standing) {
    return '所选日期一共 ' + fmt.int(standing.total) + ' 个地址, 按净盈亏从高到低它排第 ' + fmt.int(standing.rank) +
      (standing.pnl < 0 ? '; 从亏得最多的数起是第 ' + fmt.int(standing.lossRank) + '(排行榜的"亏损榜"上就是这个名次)' : '');
  };
  // 表格里的名次: 上面一行是名次, 下面小字是一共多少个地址
  ui.standing = function (standing) {
    if (!standing) return h('span', { class: 'muted' }, '–');
    return h('span', { class: 'standing', title: ui.standingTitle(standing) },
      h('b', null, ui.standingText(standing)), h('small', null, '共 ' + fmt.int(standing.total) + ' 个'));
  };

  // 重画 holder 里的一块(paint)时, 焦点在里面的某个控件上的话, 重画完挪到新画出来的"同一个"控件上:
  // 认 data-keep(输入框连光标位置一起), 其次认翻页条的 data-pager、表头的列。认不出来的就不挪
  ui.keepFocus = function (holder, paint) {
    var active = document.activeElement, inside = !!(active && active !== holder && holder.contains(active));
    var key = null, caret = null;
    if (inside) {
      var th = active.closest('th[data-key]');
      key = active.getAttribute('data-keep') ? '[data-keep="' + CSS.escape(active.getAttribute('data-keep')) + '"]'
        : active.getAttribute('data-pager') ? '[data-pager="' + CSS.escape(active.getAttribute('data-pager')) + '"]'
          : th && th.contains(active) && active.tagName === 'BUTTON' ? 'th[data-key="' + CSS.escape(th.getAttribute('data-key')) + '"] button' : null;
      if (key && typeof active.selectionStart === 'number') caret = [active.selectionStart, active.selectionEnd];
    }
    paint();
    if (!key || active.isConnected) return;
    var again = holder.querySelector(key);
    if (!again) return;
    again.focus({ preventScroll: true });
    if (caret) try { again.setSelectionRange(caret[0], caret[1]); } catch (error) { /* 有的输入框(比如数字框)没有光标位置 */ }
  };

  ui.help = function (title, items) {
    return h('details', { class: 'help' }, h('summary', null, title),
      h('dl', null, items.map(function (item) { return [h('dt', null, item[0]), h('dd', null, item[1])]; })));
  };

  // Up / Down 两边的金额对比: 细的分段条 + 文字
  ui.leanBar = function (a, b, options) {
    options = options || {};
    var total = a + b, bar = h('span', { class: 'segbar', role: 'img', 'aria-label': total ? 'Up ' + fmt.pct(a / total, 0) + ', Down ' + fmt.pct(b / total, 0) : '没有买入' });
    if (!total) bar.appendChild(h('span', { class: 'none' }));
    else {
      if (a > 0) bar.appendChild(h('span', { class: 'a', style: { width: (a / total * 100).toFixed(1) + '%' } }));
      if (b > 0) bar.appendChild(h('span', { class: 'b', style: { width: (b / total * 100).toFixed(1) + '%' } }));
    }
    if (options.bare) return bar;
    var text = !total ? '–' : a >= b ? 'Up ' + fmt.pct(a / total, 0) : 'Down ' + fmt.pct(b / total, 0);
    return h('span', { class: 'lean', title: total ? '买入 Up ' + fmt.usd(a) + ' / Down ' + fmt.usd(b) : null }, bar, h('span', { class: 'num' }, text));
  };

  // 买入金额在一轮里的时间分布: 开盘前 + 五段
  ui.phaseBars = function (phases) {
    var top = Math.max.apply(null, phases), box = h('span', { class: 'phases', role: 'img' });
    var total = PB.sum(phases), names = ['开盘前', '第 1 段', '第 2 段', '第 3 段', '第 4 段', '第 5 段'];
    box.title = total ? phases.map(function (value, index) { return names[index] + ' ' + fmt.pct(value / total, 0); }).join(' · ') : '没有买入';
    box.setAttribute('aria-label', box.title);
    phases.forEach(function (value, index) {
      box.appendChild(h('i', { class: index === 0 ? 'pre' : '', style: { height: (top ? Math.max(1, value / top * 18) : 1).toFixed(1) + 'px' } }));
    });
    return box;
  };

  // 每行一个比例: 名称 + 条 + 数值
  ui.meters = function (rows, options) {
    options = options || {};
    var top = Math.max.apply(null, rows.map(function (row) { return row.value; }).concat([0]));
    return h('div', { class: 'meters' }, rows.map(function (row) {
      var width = top > 0 ? Math.max(0, row.value / top * 100) : 0;
      var line = h('div', { class: 'meter' },
        h('span', null, row.label),
        h('span', { class: 'track' }, h('span', { class: 'fill ' + (row.cls || ''), style: { width: width.toFixed(1) + '%' } })),
        h('span', { class: 'figure' }, row.text, row.note ? h('small', { class: row.tone || '' }, row.note) : null));
      if (row.title) line.title = row.title;
      return line;
    }));
  };

  // ---------- 表格 ----------
  // columns: [{ key, title, tip, align: 'left' | 'center', sort: true, sticky, cls, cell(row, index) }]
  // config: { columns, rows, sort: { key, dir }, onSort(key), onRow(row), rowClass(row), offset, foot }
  ui.table = function (config) {
    var head = h('tr');
    config.columns.forEach(function (column) {
      var th = h('th', { class: (column.align || '') + (column.sticky ? ' sticky' : ''), title: column.tip || null, scope: 'col', 'data-key': column.key || null });
      if (column.sort && config.onSort) {
        var active = config.sort && config.sort.key === column.key;
        if (active) th.setAttribute('aria-sort', config.sort.dir === 'asc' ? 'ascending' : 'descending');
        var button = h('button', { type: 'button' }, column.title, h('span', { class: 'arrow' }, active ? (config.sort.dir === 'asc' ? '▲' : '▼') : ''));
        button.addEventListener('click', function () {
          // 调用方排好序会在原来的地方重画一张新表: 焦点在表头上的话, 挪到新表的同一列上(用键盘排序的人不用从头找)
          var wrap = th.closest('.table-wrap'), parent = wrap && wrap.parentNode, focused = document.activeElement === button;
          config.onSort(column.key);
          if (!focused || !parent || button.isConnected) return;
          var again = Array.prototype.filter.call(parent.querySelectorAll('th[data-key] button'), function (node) {
            return node.parentNode.getAttribute('data-key') === String(column.key);
          })[0];
          if (again) again.focus();
        });
        th.appendChild(button);
      } else th.appendChild(column.title instanceof Node ? column.title : document.createTextNode(column.title));
      head.appendChild(th);
    });
    var body = h('tbody');
    config.rows.forEach(function (row, index) {
      var tr = h('tr', { class: (config.onRow ? 'clickable ' : '') + (config.rowClass ? config.rowClass(row) || '' : '') });
      config.columns.forEach(function (column) {
        var td = h('td', { class: (column.align || '') + (column.sticky ? ' sticky' : '') + (column.cls ? ' ' + column.cls : ' num') });
        var content = column.cell(row, (config.offset || 0) + index);
        if (content != null) td.appendChild(content instanceof Node ? content : document.createTextNode(String(content)));
        tr.appendChild(td);
      });
      if (config.onRow) {
        tr.addEventListener('click', function (event) {
          if (event.target.closest('button, a, input, select, textarea, label')) return;
          config.onRow(row);
        });
      }
      body.appendChild(tr);
    });
    var table = h('table', { class: 'tbl' }, h('thead', null, head), body);
    if (config.foot) table.appendChild(h('tfoot', null, config.foot));
    if (!config.stickyHead) return h('div', { class: 'table-wrap' }, table);
    // 长表格: 往下翻时表头停在顶栏下面(见下面的"表头吸顶")。调用方挂到页面上以后摆一次: 换了排序、翻了页, 新表一出来表头就在
    setTimeout(scheduleHeads, 0);
    return h('div', { class: 'table-wrap sticky-head' }, table);
  };

  // ---------- 长表格的表头吸顶 ----------
  // 往下翻长表格(排行榜、观察列表、逐轮明细……)时表头停在顶栏下面。表格外面套着能横着滑的框(手机上列多),
  // CSS 的 position: sticky 只认这个框, 跟着页面滚不起来; 所以另放一份表头: 原来的表头滚到顶栏后面时把它摆在顶栏下面,
  // 列宽照原来的量, 横着滑表格时跟着挪, 表格快翻完时跟着往上走; 点上面的表头排序就是点原来的那个。
  // 这一份对读屏软件和 Tab 键是藏起来的(原来的表头一直都在)。它挂在表格的框里: 表格重画、换页时跟着一起没了
  var headFrame = 0;
  function scheduleHeads() {
    if (headFrame) return;
    headFrame = window.requestAnimationFrame ? window.requestAnimationFrame(placeHeads) : setTimeout(placeHeads, 16);
  }
  function placeHeads() {
    headFrame = 0;
    var bar = document.querySelector('.topbar'), top = bar ? Math.max(0, bar.getBoundingClientRect().bottom) : 0;
    var wraps = document.querySelectorAll('.table-wrap.sticky-head'), plans = [];
    // 先量完再改, 不来回逼浏览器重新排版
    for (var i = 0; i < wraps.length; i++) plans.push(measureHead(wraps[i], top));
    plans.forEach(function (plan) { if (plan) applyHead(plan); });
  }
  function measureHead(wrap, top) {
    var table = wrap.firstElementChild, head = table && table.tHead, float = wrap.lastElementChild;
    if (!head || !head.rows.length) return null;
    if (!float.classList.contains('float-head')) float = null;
    var box = table.getBoundingClientRect(), headBox = head.getBoundingClientRect();
    // 原来的表头已经滚到顶栏后面、表格还没翻完才要; 表格快翻完时跟着表格的底边往上走(像 CSS 的 sticky)
    var show = box.height > 0 && headBox.top < top && box.bottom > top + 4;
    if (!show) return float ? { float: float, show: false } : null;
    var cells = head.rows[0].cells, widths = [];
    for (var n = 0; n < cells.length; n++) widths.push(cells[n].getBoundingClientRect().width);
    return {
      wrap: wrap, head: head, float: float, show: true, widths: widths, tableWidth: box.width,
      top: Math.min(top, box.bottom - headBox.height), left: wrap.getBoundingClientRect().left, width: wrap.clientWidth
    };
  }
  function applyHead(plan) {
    var float = plan.float;
    if (!plan.show) { float.classList.add('hidden'); return; }
    if (!float) {
      var head = plan.head;
      float = h('div', { class: 'float-head', 'aria-hidden': 'true' }, h('table', { class: 'tbl' }, head.cloneNode(true)));
      Array.prototype.forEach.call(float.querySelectorAll('button, input, select, a'), function (node) { node.tabIndex = -1; });
      // 点停住的表头 = 点原来的那个(排序按钮; 还有"全选本页"的勾选框 —— 以前只转按钮, 勾的是这份复制品, 什么都没选上)
      float.addEventListener('click', function (event) {
        var th = event.target.closest('th');
        if (!th) return;
        var real = head.rows[0].cells[Array.prototype.indexOf.call(th.parentNode.children, th)];
        var box = real && real.querySelector('input[type="checkbox"]');
        if (box && event.target.closest('input, label')) {
          event.preventDefault();            // 复制品自己不变, 跟着原来的那个走
          box.click();
          var copy = th.querySelector('input[type="checkbox"]');
          if (copy && copy.isConnected) { copy.checked = box.checked; copy.indeterminate = box.indeterminate; }
          return;
        }
        var button = real && real.querySelector('button');
        if (button) button.click();
      });
      plan.wrap.appendChild(float);
    }
    float.classList.remove('hidden');
    float.style.setProperty('top', Math.round(plan.top) + 'px');
    float.style.setProperty('left', Math.round(plan.left) + 'px');
    float.style.setProperty('width', plan.width + 'px');
    var copy = float.firstElementChild, clones = copy.tHead.rows[0].cells;
    copy.style.setProperty('width', plan.tableWidth + 'px');
    for (var n = 0; n < clones.length && n < plan.widths.length; n++) {
      var width = plan.widths[n] + 'px';
      if (clones[n].style.getPropertyValue('width') === width) continue;
      clones[n].style.setProperty('width', width);
      clones[n].style.setProperty('min-width', width);
      clones[n].style.setProperty('max-width', width);
    }
    float.scrollLeft = plan.wrap.scrollLeft;
  }
  // 页面滚动和表格横着滑都要跟着(滚动事件不冒泡, 在捕获阶段一起听)
  document.addEventListener('scroll', scheduleHeads, { capture: true, passive: true });
  window.addEventListener('resize', scheduleHeads);
  ui.placeHeads = scheduleHeads;

  // state: { page, size }; total 行数
  ui.pager = function (total, state, onChange, extra) {
    var pages = Math.max(1, Math.ceil(total / state.size));
    if (state.page > pages) state.page = pages;
    var from = total ? (state.page - 1) * state.size + 1 : 0, to = Math.min(total, state.page * state.size);
    var bar;
    // 调用方翻页时会在原来的地方重画一个新的翻页条: 焦点在翻页按钮上的话, 挪到新翻页条上的同一个按钮
    // (那个按钮用不了了, 比如翻到了最后一页, 就挪到页码框), 用键盘翻页的人不用从页面开头重新找
    function change(sizeChanged) {
      var parent = bar.parentNode, focused = document.activeElement;
      var key = focused && bar.contains(focused) ? focused.getAttribute('data-pager') : null;
      onChange(sizeChanged);
      if (!key || !parent) return;
      var again = parent.querySelector('[data-pager="' + key + '"]');
      if (again && again.disabled) again = parent.querySelector('[data-pager="jump"]');
      if (again && again !== focused) again.focus();
    }
    function go(page) { state.page = PB.clamp(page, 1, pages); change(); }
    function button(text, page, disabled, title, key) {
      var node = h('button', { class: 'btn small', type: 'button', title: title, disabled: disabled ? true : null, 'data-pager': key }, text);
      node.addEventListener('click', function () { go(page); });
      return node;
    }
    // 页码框不挪焦点: 它是在失去焦点(点了别处)时才生效的, 那时候焦点该去用户点的地方
    var jump = h('input', { class: 'input', type: 'number', min: 1, max: pages, value: state.page, 'aria-label': '跳到第几页', 'data-pager': 'jump', style: { width: '64px', height: '26px' } });
    jump.addEventListener('change', function () { state.page = PB.clamp(parseInt(jump.value, 10) || 1, 1, pages); onChange(); });
    var size = ui.select([25, 50, 100, 200].map(function (count) { return { value: count, label: '每页 ' + count }; }), state.size, function (value) {
      state.size = parseInt(value, 10); state.page = 1; change(true);
    }, '每页行数');
    size.setAttribute('data-pager', 'size');
    bar = h('div', { class: 'pager' },
      h('span', null, '第 ' + fmt.int(from) + '–' + fmt.int(to) + ' 条, 共 ' + fmt.int(total) + ' 条'),
      extra || null,
      h('span', { class: 'spacer' }),
      size,
      button('«', 1, state.page <= 1, '第一页', 'first'),
      button('‹', state.page - 1, state.page <= 1, '上一页', 'prev'),
      jump, h('span', null, '/ ' + fmt.int(pages)),
      button('›', state.page + 1, state.page >= pages, '下一页', 'next'),
      button('»', pages, state.page >= pages, '最后一页', 'last'));
    return bar;
  };

  // ---------- 浮层 ----------
  // 小面板(设置、列、轮数区间这类)只在触屏和窄屏上占着"返回": 手机上按返回先关它; 电脑上点一下别处就收起来了, 后退照常后退
  function touchLayer(close) {
    var hand = !!(window.matchMedia && window.matchMedia('(max-width: 760px), (pointer: coarse)').matches);
    return hand && PB.layer ? PB.layer(close) : function () {};
  }
  var openPopover = null;
  function placePopover() {
    if (!openPopover) return;
    if (!openPopover.button.isConnected) { closePopover(); return; }
    var panel = openPopover.node, edge = openPopover.button.getBoundingClientRect();
    var roomW = document.documentElement.clientWidth, roomH = window.innerHeight || document.documentElement.clientHeight;
    var topbar = document.querySelector('.topbar');
    var minTop = topbar && !topbar.contains(openPopover.button) ? topbar.getBoundingClientRect().bottom : 0;
    if (edge.bottom <= minTop || edge.top >= roomH) { closePopover(); return; }
    var width = panel.offsetWidth, height = panel.offsetHeight;
    var left = openPopover.align === 'left' ? edge.left : edge.right - width;
    if (left < 8) left = edge.left;
    left = Math.max(8, Math.min(left, roomW - 8 - width));
    // 默认摆在按钮下面; 下面放不下且上面空间更大时自动翻到上面, 不被窗口底边裁掉
    var below = roomH - edge.bottom - 14, above = edge.top - 14;
    var top = below >= height || below >= above ? edge.bottom + 6 : Math.max(8, edge.top - 6 - height);
    var maxH = Math.max(140, Math.min(560, below >= height || below >= above ? Math.max(160, roomH - top - 8) : Math.max(160, edge.top - 14)));
    panel.style.left = Math.round(left) + 'px';
    panel.style.top = Math.round(top) + 'px';
    panel.style.maxHeight = Math.round(maxH) + 'px';
  }
  function closePopover() {
    if (openPopover) {
      // 焦点在浮层里(用键盘在里面操作, 或者从里面打开了弹窗): 还给打开它的那个按钮 —— 不然浮层一拿掉焦点就掉到正文上,
      // 从这里打开的弹窗关了也回不到原处
      var inside = openPopover.node.contains(document.activeElement), button = openPopover.button;
      openPopover.node.remove();
      openPopover.shut();
      button.setAttribute('aria-expanded', 'false');
      openPopover = null;
      if (inside && button.isConnected) button.focus({ preventScroll: true });
      PB.emit('overlay');
    }
  }
  document.addEventListener('click', function (event) {
    if (openPopover && !openPopover.node.contains(event.target) && !openPopover.button.contains(event.target)) closePopover();
  });
  document.addEventListener('scroll', function (event) {
    if (openPopover && !openPopover.node.contains(event.target)) placePopover();
  }, { capture: true, passive: true });
  window.addEventListener('resize', placePopover);
  document.addEventListener('keydown', function (event) { if (event.key === 'Escape') { closePopover(); ui.closeModal(); hideCard(); } });
  // 点按钮弹出一个小面板(挂在 body 上用 fixed 定位, 不被 .card.flush 的 overflow: hidden 裁掉); build(panel, close) 往里面填内容
  ui.popover = function (button, build, align) {
    var anchor = h('span', { class: 'anchor' }, button);
    button.setAttribute('aria-haspopup', 'true');
    button.setAttribute('aria-expanded', 'false');
    button.addEventListener('click', function () {
      if (openPopover && openPopover.button === button) { closePopover(); return; }
      closePopover();
      var panel = h('div', { class: 'popover fixed-pop', tabindex: '-1' });
      build(panel, closePopover);
      document.body.appendChild(panel);
      button.setAttribute('aria-expanded', 'true');
      openPopover = { node: panel, button: button, align: align, shut: touchLayer(closePopover) };
      placePopover();
      var first = panel.querySelector('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href]');
      (first || panel).focus({ preventScroll: true });
    });
    return anchor;
  };
  ui.closePopover = closePopover;
  ui.repositionPopover = placePopover;

  var openModal = null;
  var returnFocus = null;     // 打开弹窗之前焦点在哪, 关的时候还回去
  // 弹窗开着的时候, 页面上别的部分点不到、Tab 也进不去(inert); 提示条除外, 要让读屏软件照样念出来
  function setInert(on) {
    Array.prototype.forEach.call(document.body.children, function (node) {
      if (on) {
        if (node === openModal || node.classList.contains('toasts') || node.inert) return;
        node.inert = true;
        node.setAttribute('data-modal-inert', '');
      } else if (node.hasAttribute('data-modal-inert')) {
        node.inert = false;
        node.removeAttribute('data-modal-inert');
      }
    });
  }
  // 弹窗里能用 Tab 停留的控件(看得见、没被禁用的)
  function focusables(box) {
    return Array.prototype.filter.call(box.querySelectorAll('a[href], button, input, textarea, select, [tabindex]'), function (node) {
      return !node.disabled && node.tabIndex >= 0 && node.getClientRects().length > 0;
    });
  }
  var modalGuard = null, modalShut = null;
  ui.closeModal = function (force) {
    if (!openModal) return;
    if (!force && modalGuard && modalGuard() === false) return;
    hideCard();
    closeStarAsk(false);
    openModal.remove();
    openModal = null;
    modalGuard = null;
    if (modalShut) modalShut();
    modalShut = null;
    setInert(false);
    var back = returnFocus;
    returnFocus = null;
    if (back && back.isConnected && typeof back.focus === 'function') back.focus();
    PB.emit('overlay');       // 浮层关了: 开着它时没重画的(实时监控)可以画了
  };
  ui.modal = function (title, body, actions, wide, canClose) {
    // 一个弹窗换成另一个时, 关掉以后焦点还是回到最初打开弹窗的地方
    var opener = openModal ? returnFocus : document.activeElement;
    ui.closeModal(true);
    var box = h('div', { class: 'modal' + (wide ? ' wide' : '') + (wide === 'table' ? ' wide-table' : ''), role: 'dialog', 'aria-modal': 'true', 'aria-label': title },
      h('h2', null, title), body, h('div', { class: 'actions' }, actions));
    openModal = h('div', { class: 'modal-back' }, box);
    modalGuard = typeof canClose === 'function' ? canClose : null;
    openModal.addEventListener('click', function (event) { if (event.target === openModal) ui.closeModal(); });
    // Tab 在弹窗里转圈: 从最后一个往后跳回第一个, 从第一个往前跳到最后一个(Esc 关弹窗见上面的 keydown)
    box.addEventListener('keydown', function (event) {
      if (event.key !== 'Tab') return;
      var list = focusables(box);
      if (!list.length) { event.preventDefault(); return; }
      var first = list[0], last = list[list.length - 1], at = document.activeElement;
      if (event.shiftKey && (at === first || !box.contains(at))) { event.preventDefault(); last.focus(); }
      else if (!event.shiftKey && (at === last || !box.contains(at))) { event.preventDefault(); first.focus(); }
    });
    document.body.appendChild(openModal);
    if (PB.layer) modalShut = PB.layer(function () { ui.closeModal(); });       // 后退(手机的返回键)先关弹窗, 不离开这一页
    returnFocus = opener && opener !== document.body ? opener : null;
    setInert(true);
    var first = box.querySelector('input, textarea, select, button');
    if (first) first.focus();
    return box;
  };

  // 没有逐轮明细时的说明(快照里只带了重点地址)
  ui.noDetail = function () {
    return ui.empty('这个地址没有逐轮明细', PB.meta.snapshot
      ? '快照文件里只带了观察列表和每天盈亏靠前的地址的明细。运行 predict web 可以查看任意地址。'
      : '暂时取不到这个地址的明细, 请稍后再试。');
  };
})();
