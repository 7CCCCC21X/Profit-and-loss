// 应用外壳: 导航、日期范围、设置、数据刷新、实时提醒。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var NAV = [
    { view: 'board', label: '排行榜' },
    { view: 'all', label: '全部市场' },
    { view: 'research', label: '钱包研究' },
    { view: 'watch', label: '观察列表' },
    { view: 'rounds', label: '轮次复盘' },
    { view: 'versus', label: '对手方' },
    { view: 'strategy', label: '策略' },
    { view: 'live', label: '实时监控' }
  ];
  var SPANS = [1, 3, 7, 14, 30];

  var route = { view: 'board', arg: '', params: {} };
  var span = { end: null, days: 1, rolling: null };        // end 为 null 表示"今天", rolling 为 24 表示"滚动近 24 小时"
  var settings = Object.assign({ theme: 'auto', pnl: 'green' }, PB.store.get('settings', {}));      // 成交提醒的规则另外存, 见 alerts.js
  var nodes = {};
  var renderToken = 0;
  var current = null;                        // 当前视图已经取到的数据, 重画时不用再取
  var pendingRefresh = false;
  var lagging = null;                        // 页面上的数据没跟上: { at: 什么时候的事, kind: loading 还在等 / kept 没刷新成功、留着旧的 / failed 没读出来 }
  var pageTitle = '', unseen = 0;            // 标签页的标题, 和没在看的时候来了几条提醒(写在标题前面)
  var lastHash = null;
  var started = false;                       // 数据层准备好了、页面外壳画好了没有: 之前地址栏变了、按了快捷键都先不管(启动时按那时的地址栏画)

  // ---------- 外观 ----------
  function applyLook() {
    var root = document.documentElement;
    if (settings.theme === 'auto') root.removeAttribute('data-theme'); else root.setAttribute('data-theme', settings.theme);
    if (settings.pnl === 'red') root.setAttribute('data-pnl', 'red'); else root.removeAttribute('data-pnl');
  }
  function showLook() {
    applyLook();
    if (nodes.themeButton) nodes.themeButton.textContent = nodes.isDark() ? '浅色' : '深色';
  }
  // 只存改了的那几项(changes): 开着几个标签页时, 别的标签页刚改的不会被这一页打开时的旧值盖回去
  function saveSettings(changes) {
    Object.assign(settings, changes);
    PB.store.patch('settings', changes);
    showLook();
  }

  // ---------- 路由 ----------
  function endDate() { return span.end || PB.today(); }
  function parseHash(hash) {
    var text = (hash || '').replace(/^#\/?/, ''), query = '';
    var mark = text.indexOf('?');
    if (mark >= 0) { query = text.slice(mark + 1); text = text.slice(0, mark); }
    var parts = text.split('/').filter(Boolean);
    var parsed = { view: PB.views[parts[0]] ? parts[0] : 'board', arg: parts[1] || '', end: null, days: 1, rolling: null, hasEnd: false, hasDays: false, hasRolling: false, params: {}, query: !!query };
    query.split('&').forEach(function (pair) {
      var bits = pair.split('='), key = bits[0], value = bits.slice(1).join('=');
      if (key === 'end') { if (PB.dates.valid(value)) { parsed.end = value; parsed.hasEnd = true; } return; }
      if (key === 'days') { if (SPANS.indexOf(+value) >= 0) { parsed.days = +value; parsed.hasDays = true; } return; }
      if (key === 'span') { if (value === '24h') { parsed.rolling = 24; parsed.hasRolling = true; } return; }
      // 别的是各个页面自己的(比如排行榜的榜单和筛选): 原样交给页面, 认不认、怎么认由页面定
      try { value = decodeURIComponent(value.replace(/\+/g, ' ')); } catch (error) { return; }
      if (/^[a-z]{1,12}$/.test(key) && value && value.length <= 80) parsed.params[key] = value;
    });
    return parsed;
  }
  function paramsQuery(params) {
    return Object.keys(params || {}).filter(function (key) { return params[key] !== '' && params[key] != null; }).map(function (key) {
      return key + '=' + encodeURIComponent(String(params[key]));
    });
  }
  function buildHash() {
    var text = '#/' + route.view + (route.arg ? '/' + route.arg : ''), query = [];
    var viewObj = PB.views[route.view];
    if (span.rolling && !PB.meta.snapshot && viewObj && viewObj.usesRolling) {
      query.push('span=' + span.rolling + 'h');
    } else {
      if (span.end) query.push('end=' + span.end);
      if (span.days !== 1) query.push('days=' + span.days);
    }
    query = query.concat(paramsQuery(route.params));
    return text + (query.length ? '?' + query.join('&') : '');
  }
  // 地址栏换成现在的页面(新的一条浏览记录); from 是从哪条记录过来的, 给"返回"按钮用
  function syncHash(from) {
    lastHash = buildHash();
    if (leaving) { waiting = function () { putHash(from); }; return; }      // 垫的那条正在退(见 PB.layer): 退完了再记, 不然会记错地方
    putHash(from);
  }
  function putHash(from) {
    try {
      if (window.location.hash !== lastHash) {
        if (padded()) {
          // 从弹窗这类浮层里点开的: 垫的那条直接换成新的页面。这样换网址浏览器不发 hashchange, 补上(铺满窗口的流向图等着它收起来)
          window.history.replaceState({}, '', lastHash);
          setTimeout(function () { window.dispatchEvent(new Event('hashchange')); }, 0);
        } else window.location.hash = lastHash;
        tagEntry();
      }
    } catch (error) { /* 有的环境不让改, 不影响使用 */ }
    if (from && entryKey && entryKey !== from.key) came[entryKey] = from;
  }
  // ---------- 最近查看的地址 ----------
  var RECENT_MAX = 8;
  function recentAddresses() {
    var raw = PB.store.get('recent-addresses', []);
    if (!Array.isArray(raw)) return [];
    return raw.filter(function (item) { return typeof item === 'string' && PB.isAddress(item); }).slice(0, RECENT_MAX);
  }
  function recordRecent(address) {
    if (!PB.isAddress(address)) return;
    var key = address.toLowerCase();
    var next = [address].concat(recentAddresses().filter(function (item) { return item.toLowerCase() !== key; })).slice(0, RECENT_MAX);
    PB.store.set('recent-addresses', next);
  }
  function clearRecent() { PB.store.set('recent-addresses', []); }

  // 记着自己参数的页面(keepsParams, 比如排行榜的榜单和筛选)上次的参数: 从导航、"返回排行榜"进去时接着用, 不会被清掉。
  // 别的页面(比如回放某一轮)的参数只管那一次
  var lastParams = {};
  function keeps(view) { return !!(PB.views[view] && PB.views[view].keepsParams); }
  function setRoute(parsed, explicit) {
    var params = explicit ? parsed.params : (keeps(parsed.view) && lastParams[parsed.view]) || {};
    var changed = parsed.view !== route.view || parsed.arg !== route.arg;
    // 换了页面: 上一页"填的地址不对"这类提示一起收起来
    if (parsed.view !== route.view || parsed.arg !== route.arg) PB.clearPageToasts();
    if (changed && nodes.search && document.activeElement !== nodes.search && nodes.search.value) nodes.search.value = '';
    route = { view: parsed.view, arg: parsed.arg, params: params, hasDays: !!parsed.hasDays, hasEnd: !!parsed.hasEnd };
    if (keeps(parsed.view)) lastParams[parsed.view] = params;
    if ((parsed.view === 'address' || parsed.view === 'versus' || parsed.view === 'all' || parsed.view === 'anomalies') && PB.isAddress(parsed.arg)) recordRecent(parsed.arg);
  }
  // 切换视图; patch 可以顺便改日期范围, 比如 { end: '2026-01-02', days: 1 }。
  // path 里带了参数(比如 /strategy/123?at=5 或 /versus/0x...?end=2026-01-02&days=1)就用它的, 没带就接着用这个页面上次的
  PB.go = function (path, patch) {
    var parsed = parseHash('#' + path), from = { key: entryKey, view: route.view, arg: route.arg };
    setRoute(parsed, parsed.query);
    var spanPatch = null;
    if (parsed.hasRolling) spanPatch = { rolling: parsed.rolling };
    else if (parsed.hasEnd || parsed.hasDays) {
      spanPatch = {};
      if (parsed.hasEnd) spanPatch.end = parsed.end;
      if (parsed.hasDays) spanPatch.days = parsed.days;
    }
    if (patch) spanPatch = spanPatch ? Object.assign(spanPatch, patch) : patch;
    if (spanPatch) applySpan(spanPatch);
    syncHash(from);
    render({ top: true });
  };
  // 页面改了自己的参数(换了榜单、筛选、翻了页): 只改地址栏里这一条记录, 不新增一条(后退不用一下一下退), 也不重画
  PB.setParams = function (params) {
    var clean = {};
    Object.keys(params || {}).forEach(function (key) { if (params[key] !== '' && params[key] != null) clean[key] = String(params[key]); });
    route.params = clean;
    if (current && current.route === route.view + '/' + route.arg && current.ctx) current.ctx.params = clean;
    if (keeps(route.view)) lastParams[route.view] = clean;
    lastHash = buildHash();
    try { window.history.replaceState(window.history.state, '', lastHash); } catch (error) { /* 不让改就算了, 不影响使用 */ }
    drawNav();
  };
  // "返回排行榜"这类按钮: 是从那个页面点进来的, 就像浏览器的后退一样回去(回到原来的那一页、原来滚到的地方);
  // 不是的话(比如直接打开的地址页), 才新开那个页面。中间隔着同一页的子页面(比如从策略页打开一轮回放, 又点了几次"下一轮")
  // 也一起退回去, 回到那一页本身, 而不是上一轮回放
  PB.back = function (view) {
    var key = entryKey, steps = 0;
    while (key && came[key] && steps < 60) {
      var from = came[key];
      steps++;
      if (from.view === route.view && from.arg === route.arg && from.view !== view) { key = from.key; continue; }
      if (from.view !== view) break;
      if (!from.arg) {
        if (leaving) waiting = function () { window.history.go(-steps); };
        else window.history.go(-steps - (padded() ? 1 : 0));
        return;
      }
      key = from.key;
    }
    PB.go('/' + view);
  };
  PB.backHref = function (view) { return '#/' + view + (paramsQuery(lastParams[view]).length ? '?' + paramsQuery(lastParams[view]).join('&') : ''); };

  // ---------- 浏览记录和滚动位置 ----------
  // 每条浏览记录起个名字(存在 history.state 里), 记着在这条记录上滚到了哪里: 后退、前进回到这条记录时滚回原处。
  // 看完一个地址按后退, 回到的是排行榜原来那一页、原来那一行
  var scrolls = {}, entryKey = null, entrySeq = 0, came = {};
  function tagEntry() {
    var state = null;
    try { state = window.history.state; } catch (error) { state = null; }
    if (state && typeof state === 'object' && state.pbKey) { entryKey = state.pbKey; return; }
    entryKey = Date.now().toString(36) + '-' + (++entrySeq);
    try { window.history.replaceState(Object.assign({}, state && typeof state === 'object' ? state : {}, { pbKey: entryKey }), ''); } catch (error) { /* 不让记就不记 */ }
  }
  try { if ('scrollRestoration' in window.history) window.history.scrollRestoration = 'manual'; } catch (error) { /* 不支持就让浏览器自己管 */ }
  window.addEventListener('scroll', function () { if (entryKey) scrolls[entryKey] = window.scrollY; }, { passive: true });
  function syncBackTop() {
    if (nodes.backTop) nodes.backTop.classList.toggle('is-show', window.scrollY > 480);
  }
  window.addEventListener('scroll', syncBackTop, { passive: true });
  function applySpan(patch) {
    if ('rolling' in patch) {
      span.rolling = !PB.meta.snapshot && patch.rolling ? +patch.rolling : null;
      if (span.rolling) { span.end = null; span.days = 1; }
    } else if ('end' in patch || 'days' in patch) {
      span.rolling = null;
    }
    if ('end' in patch) span.end = patch.end && patch.end < PB.today() ? patch.end : null;
    if ('days' in patch) span.days = patch.days;
  }
  PB.setSpan = function (patch) {
    var from = { key: entryKey, view: route.view, arg: route.arg };
    applySpan(patch);
    syncHash(from);
    render({});
  };
  PB.span = function () { return { end: endDate(), days: span.days, rolling: span.rolling }; };
  PB.params = function () { return route.params || {}; };
  window.addEventListener('hashchange', function () {
    if (!started || window.location.hash === lastHash) return;
    var parsed = parseHash(window.location.hash);
    setRoute(parsed, true);
    span = { end: parsed.end && parsed.end < PB.today() ? parsed.end : null, days: parsed.days, rolling: PB.meta.snapshot ? null : (parsed.rolling || null) };
    lastHash = window.location.hash;
    tagEntry();
    // 后退、前进回到看过的记录: 滚回当时的位置(先记下来, 加载的时候页面变矮会把记着的数挤掉)
    render({ top: true, scroll: scrolls[entryKey] });
    settleLayers();
  });

  // ---------- 后退先关浮层 ----------
  // 弹窗、抽屉、手机上的"设置"这类浮层开着时, 后退(手机的返回键)先关掉最上面的那个, 不离开这一页。
  // 做法: 有浮层开着, 就在浏览记录里垫一条(网址不变, 名字和这一页的记录一样), 后退退掉的是垫的这条。自己关掉的(点了关闭、
  // 按了 Esc), 把垫的那条也退掉, 跟没打开过一样; 从浮层里点开别的页面的, 垫的那条直接换成新的页面(见 putHash 和下面的 click)
  var layers = [], layerTimer = null, leaving = null, waiting = null;
  function padded() {
    try { return !!(window.history.state && window.history.state.pbOver); } catch (error) { return false; }
  }
  // 打开浮层时说一声, 关上时再调用拿到的函数; close: 后退时怎么关它
  PB.layer = function (close) {
    var item = { close: close };
    layers.push(item);
    settleLayers();
    return function () {
      var at = layers.indexOf(item);
      if (at >= 0) { layers.splice(at, 1); settleLayers(); }
    };
  };
  // 有浮层就垫着, 没有就退掉。等手上这一下都做完了再看: 一个弹窗换成另一个、关了弹窗接着打开别的页面, 都不用来回折腾
  function settleLayers() {
    clearTimeout(layerTimer);
    layerTimer = setTimeout(function () {
      if (!started || leaving) return;
      if (layers.length && !padded()) {
        try { window.history.pushState({ pbKey: entryKey, pbOver: true }, ''); } catch (error) { /* 不让加: 后退照旧离开这一页 */ }
      } else if (!layers.length && padded()) {
        leaving = setTimeout(left, 1500);        // 退的那一下过一会儿才做(做完有 popstate); 万一没有动静, 也不能一直等着
        window.history.back();
      }
    }, 0);
  }
  function left() {
    clearTimeout(leaving);
    leaving = null;
    if (padded()) { try { window.history.replaceState({ pbKey: entryKey }, ''); } catch (error) { /* 不让改就算了 */ } }
    var next = waiting;
    waiting = null;
    if (next) next(); else keepHash();
    settleLayers();
  }
  // 浮层开着的时候换过筛选、翻过页(网址跟着变了): 退回来的这条还是之前的网址, 改成现在的
  function keepHash() {
    try {
      var state = window.history.state;
      if (state && state.pbKey === entryKey && window.location.hash !== lastHash) window.history.replaceState(state, '', lastHash);
    } catch (error) { /* 不让改就算了 */ }
  }
  window.addEventListener('popstate', function () {
    if (!started) return;
    if (leaving) { left(); return; }
    var state = window.history.state;
    if (!state || state.pbKey !== entryKey) return;                   // 到别的记录去了: 网址不一样, hashchange 里画
    keepHash();
    if (!padded() && layers.length) layers[layers.length - 1].close();
    settleLayers();                                                   // 下面还开着一层的接着垫; 前进到垫的那条上的, 退回来
  });
  window.addEventListener('pageshow', function (event) { if (event.persisted) settleLayers(); });
  // 浮层里不经过 PB.go 的链接(比如去别的市场看那一轮): 也是把垫的那条换成要去的页面, 后退一下就回到这一页
  window.addEventListener('click', function (event) {
    if (event.defaultPrevented || event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || !(padded() || leaving)) return;
    var link = event.target && event.target.closest ? event.target.closest('a[href]') : null;
    if (!link || link.origin !== window.location.origin || (link.target && link.target !== '_self') || link.hasAttribute('download') ||
      link.href === window.location.href) return;
    event.preventDefault();
    if (leaving) waiting = function () { window.location.assign(link.href); };
    else window.location.replace(link.href);
  });

  // ---------- 外壳 ----------
  function buildShell() {
    var app = PB.clear(document.getElementById('app'));
    nodes.nav = h('nav', { class: 'nav', 'aria-label': '主导航' });
    var narrow = !!(window.matchMedia && window.matchMedia('(max-width: 760px)').matches);      // 手机上框窄, 提示写短些
    var compact = !!(window.matchMedia && window.matchMedia('(max-width: 480px)').matches);
    // 组合框(读屏软件按标准的"输入框 + 候选列表"念): 候选列表开着时 aria-expanded, 方向键选到的那一个用 aria-activedescendant 指着
    nodes.search = h('input', { class: 'input', type: 'search', placeholder: compact ? '搜地址/市场' : narrow ? '搜地址/市场/时间' : '搜地址/市场/时间 (Ctrl+K)', 'aria-label': '全站搜索与快速跳转',
      title: '粘贴 1 个地址打开画像、2 个地址直达集群对比；输 eth15/黄金 切市场；输 14:35 跳轮次；输 > 切页面；按 / 或 Ctrl+K 聚焦', autocomplete: 'off', spellcheck: 'false', role: 'combobox', 'aria-autocomplete': 'list', 'aria-expanded': 'false' });
    nodes.searchBox = h('div', { class: 'search' }, nodes.search);
    wireSearch();
    function isDark() {
      return settings.theme === 'dark' || (settings.theme === 'auto' && !!window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches);
    }
    var themeButton = h('button', { class: 'btn ghost theme-toggle', type: 'button', title: '切换浅色 / 深色(也在"设置"里)' }, isDark() ? '浅色' : '深色');
    themeButton.addEventListener('click', function () {
      saveSettings({ theme: isDark() ? 'light' : 'dark' });
    });
    nodes.themeButton = themeButton;
    nodes.isDark = isDark;
    var settingsButton = h('button', { class: 'btn ghost', type: 'button', title: '主题、盈亏配色、成交提醒、API 用户标记、导出快照' }, '设置');
    nodes.routeBar = h('div', { class: 'route-bar', 'aria-hidden': 'true' });
    nodes.cut = h('div', { class: 'cut-note hidden' });
    app.appendChild(h('header', { class: 'topbar' }, h('div', { class: 'topbar-inner' },
      drawBrand(),
      nodes.nav,
      h('div', { class: 'top-tools' }, nodes.searchBox, themeButton, ui.popover(settingsButton, buildSettings))), nodes.cut, nodes.routeBar));
    nodes.banner = h('div');
    nodes.rangebar = h('div', { class: 'rangebar' });
    nodes.view = h('main', { class: 'view', id: 'view' });
    // 页脚: 版本(手机上顶栏放不下, 在这里看)。一段一段的, 每段不拆开; 段和段之间的"·"在段外面, 放不下就在那里换行
    nodes.foot = h('footer', { class: 'app-foot' }, ((PB.meta.snapshot ? PB.marketLabel() + ' · 离线快照, 生成它的看板' : PB.marketLabel() + '盈亏看板') + ' · ' + versionLine()).split(' · ').map(function (part, i) {
      return [i ? ' · ' : null, h('span', null, part)];
    }));
    nodes.backTop = h('button', { class: 'btn back-top', type: 'button', 'aria-label': '回到页面顶部', title: '回到页面顶部' }, '↑ 顶部');
    nodes.backTop.addEventListener('click', function () {
      var reduced = !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
      window.scrollTo({ top: 0, behavior: reduced ? 'auto' : 'smooth' });
    });
    app.appendChild(h('div', { class: 'shell' }, nodes.banner, nodes.rangebar, nodes.view, nodes.foot));
    app.appendChild(nodes.backTop);
  }

  // ---------- 市场 ----------
  // 顶栏左边: 标志、市场的名字、"盈亏看板"和版本。看板管着几个市场时, 名字是个下拉框: 选了就换到那个市场(重新打开一页)
  function drawBrand() {
    var markets = (PB.meta.markets || []).filter(function (item) { return item && item.series && item.label; });
    var tag = h('small', { class: 'build-tag', title: versionLine() }, versionTag());
    if (PB.meta.snapshot || markets.length < 2) {
      return PB.link('/board', { class: 'brand' }, h('span', { class: 'brand-mark' }), PB.marketLabel(), h('small', null, '盈亏看板'), tag);
    }
    var current = PB.meta.series;
    var pick = marketSelect(markets, current, function (value) {
      if (value === current) return;
      pick.disabled = true;
      window.location.assign(marketUrl(value, markets[0].series));
    });
    // 浏览器后退命中 bfcache 时恢复下拉框可用状态与当前选中市场
    window.addEventListener('pageshow', function () { pick.disabled = false; pick.value = current; });
    return h('div', { class: 'brand' },
      PB.link('/board', { class: 'brand-home', title: '回到排行榜', 'aria-label': PB.marketLabel() + ' 排行榜' }, h('span', { class: 'brand-mark' })),
      pick, h('small', null, '盈亏看板'), tag);
  }
  // 市场下拉框: 市场多的时候分组(常用 / 加密 / 黄金 · 原油 / 亚洲个股 / 美股 · ETF, 见 PB.marketGroups), 少的时候排一排
  function marketSelect(markets, current, onChange) {
    var select = h('select', { class: 'input market-pick', 'aria-label': '换一个市场看', title: '换一个市场看' });
    PB.marketGroups(markets).forEach(function (group) {
      var holder = group.label ? h('optgroup', { label: group.label }) : select;
      group.items.forEach(function (item) {
        var option = h('option', { value: item.series }, item.label);
        if (item.series === current) option.selected = true;
        holder.appendChild(option);
      });
      if (holder !== select) select.appendChild(holder);
    });
    select.addEventListener('change', function () { onChange(select.value); });
    return select;
  }
  // 换到另一个市场的地址: 留着在看的页面和日期, 地址页、对手方页留着那个地址; 页面自己的参数(某一轮、第几页……)
  // 是这个市场的, 不带过去 —— 排行榜的榜单和筛选除外(哪个市场都一样用)
  function marketUrl(series, first) {
    var target = (PB.meta.markets || []).filter(function (item) { return item.series === series; })[0] || {};
    var view = route.view, arg = view === 'address' || view === 'versus' ? route.arg : '', end = span.end, days = span.days;
    if (view === 'anomalies' || view === 'research') arg = route.arg;
    // 在"全部市场"点顶栏切换具体市场: 进了某地址就去那个市场看该地址, 否则去该市场的排行榜
    if (view === 'all') {
      if (PB.isAddress(route.arg)) { view = 'address'; arg = route.arg; }
      else { view = 'board'; arg = ''; }
    }
    // 单轮复盘: 一轮一样长的市场(BTC 5 分钟 ↔ ETH 5 分钟)打开同一时刻的那一轮; 不一样长的, 打开那一天的轮次复盘
    // (以前带着单轮的页面名、丢了是哪一轮, 落在"没有这一轮")
    if (view === 'round') {
      var start = parseInt(route.arg, 10);
      if (start > 0 && target.interval && target.interval === PB.meta.interval) arg = String(start);
      else {
        view = 'rounds';
        if (start > 0) {
          var date = new Date((start + PB.offsetAt(start, PB.meta.utcOffset || 0)) * 1000).toISOString().slice(0, 10);
          end = date < PB.today() ? date : null;
          days = 1;
        }
      }
    }
    var text = '#/' + view + (arg ? '/' + arg : ''), query = [];
    var keepRoll = !PB.meta.snapshot && span.rolling && PB.views[view] && PB.views[view].usesRolling && !(route.view === 'round' && view === 'rounds');
    if (keepRoll) {
      query.push('span=' + span.rolling + 'h');
    } else {
      if (end) query.push('end=' + end);
      if (days !== 1) query.push('days=' + days);
    }
    if (keeps(view)) query = query.concat(paramsQuery(Object.assign({}, route.params, { page: '' })));
    else if (view === 'versus' && route.params && route.params.mode === 'pair') {
      var pairKeep = { mode: 'pair' };
      if (PB.isAddress(route.params.a)) pairKeep.a = route.params.a;
      if (PB.isAddress(route.params.b)) pairKeep.b = route.params.b;
      query = query.concat(paramsQuery(pairKeep));
    }
    return window.location.pathname + (series === first ? '' : '?market=' + encodeURIComponent(series)) + text + (query.length ? '?' + query.join('&') : '');
  }

  // ---------- 版本 ----------
  // 顶栏上的短写法: v1.2.0 · 71014ff(提交号); 不知道提交号时只有版本号
  function versionTag() {
    var build = PB.meta.build || {};
    return 'v' + PB.meta.version + (build.commit ? ' · ' + build.commit : '');
  }
  // 完整的一行: 版本 1.2.0 · 提交 71014ff · 12-05 10:30 构建(按看板的时区)
  function versionLine() {
    var build = PB.meta.build || {}, parts = ['版本 ' + PB.meta.version];
    if (build.commit) parts.push('提交 ' + build.commit);
    if (build.time > 0) parts.push(fmt.dateTime(build.time, PB.meta.utcOffset || 0) + ' 构建');
    return parts.join(' · ');
  }

  function visibleNav() {
    var out = [];
    NAV.forEach(function (item) {
      if (item.view === 'live' && !PB.meta.online) return;
      // 全部市场的汇总: 看板只管一个市场、离线快照(只带一个市场)里不要
      if (item.view === 'all' && (PB.meta.snapshot || (PB.meta.markets || []).length < 2)) return;
      if ((item.view === 'versus' || item.view === 'strategy' || item.view === 'anomalies' || item.view === 'research') && PB.meta.snapshot) return;
      out.push(item);
    });
    return out;
  }
  function drawNav() {
    PB.clear(nodes.nav);
    visibleNav().forEach(function (item) {
      var active = route.view === item.view
        || (item.view === 'rounds' && route.view === 'round')
        || (item.view === 'board' && route.view === 'address')
        || (item.view === 'research' && route.view === 'anomalies');
      var query = paramsQuery(lastParams[item.view]);
      nodes.nav.appendChild(PB.link('/' + item.view + (query.length ? '?' + query.join('&') : ''), { class: active ? 'active' : '', 'aria-current': active ? 'page' : null },
        item.view === 'live' ? h('span', { class: 'dot' }) : null, item.label));
    });
    // 手机上一排放不下时导航可以横着滑: 让正在看的那一项露在框里(只挪导航自己, 不滚页面)
    var current = nodes.nav.querySelector('a.active');
    if (current && nodes.nav.scrollWidth > nodes.nav.clientWidth) {
      var left = current.offsetLeft - nodes.nav.offsetLeft, right = left + current.offsetWidth;
      if (left < nodes.nav.scrollLeft || right > nodes.nav.scrollLeft + nodes.nav.clientWidth) nodes.nav.scrollLeft = Math.max(0, left - 24);
    }
  }

  // 停更、等平台结算、换新协议的横幅(见 calc.healthNotes)。停更说的是全部市场: 正在看的市场好好的, 别的停了也要知道
  function healthBanners(sync) {
    if (PB.meta.snapshot) return [];
    var notes = PB.calc.healthNotes(PB.status.health, PB.meta.series, PB.meta.utcOffset || 0, PB.now()), out = [];
    if (notes.stopped) {
      out.push(h('div', { class: 'banner health-note bad' }, h('strong', null, notes.stopped.title), h('span', null, notes.stopped.text)));
    } else if (sync.blocked) {
      out.push(h('div', { class: 'banner' }, h('strong', { class: 'loss' }, '数据同步停了'), sync.blocked));
    }
    if (notes.waiting) out.push(h('div', { class: 'banner' }, h('strong', null, notes.waiting.title), h('span', null, notes.waiting.text)));
    // 正在看的市场已经换过去了: 一直写着(不然会以为没人交易); 别的可以收起, 又有新的市场要换时再出来
    if (notes.moved && (notes.moved.here || PB.store.get('switch-dismissed', '') !== notes.moved.key)) {
      var done = null;
      if (!notes.moved.here) {
        done = h('button', { class: 'btn small', type: 'button', title: '收起这条; 又有别的市场要换时再出来' }, '知道了');
        done.addEventListener('click', function () { PB.store.set('switch-dismissed', notes.moved.key); drawBanner(); });
      }
      out.push(h('div', { class: 'banner health-note' + (notes.moved.here ? ' bad' : '') }, h('strong', null, notes.moved.title), h('span', null, notes.moved.text), done));
    }
    return out;
  }
  function drawBanner() {
    // 横幅隔几秒就重画一次: 焦点在横幅的按钮上(用键盘的人)时, 重画以后放回同一个按钮上
    var focused = document.activeElement && nodes.banner.contains(document.activeElement) ? document.activeElement.textContent : null;
    PB.clear(nodes.banner);
    var meta = PB.meta, sync = PB.status.sync || {};
    if (meta.snapshot) {
      var days = (PB.status.days || []).map(function (info) { return info.date; });
      nodes.banner.appendChild(h('div', { class: 'banner' },
        h('strong', null, '离线快照'),
        '生成于 ' + fmt.dateTime(meta.generatedAt, meta.utcOffset) + ' · 包含 ' + (days.length > 1 ? days[0] + ' ~ ' + days[days.length - 1] : days[0] || '') +
        ' · 排行榜是完整的; 逐轮明细只带了观察列表和盈亏靠前的地址 · 想看任意地址和实时监控, 请运行 predict web'));
    } else if (!meta.online) {
      nodes.banner.appendChild(h('div', { class: 'banner' }, h('strong', null, '只读模式'),
        '没有 API Key 或用了 --offline: 只能看已经缓存的日期, 不能拉取新数据, 也没有实时监控。'));
    }
    healthBanners(sync).forEach(function (node) { nodes.banner.appendChild(node); });
    var disk = meta.snapshot ? null : PB.calc.diskNote(PB.status.disk, sync.held, false);
    if (disk) nodes.banner.appendChild(h('div', { class: 'banner' }, h('strong', { class: disk.full ? 'loss' : null }, disk.title), disk.text));
    // 看板换了新版本(重新部署过), 这个页面还是之前打开的: 提示刷新(旧页面配新服务, 有的功能可能对不上)
    var running = PB.status.build, mine = meta.build && meta.build.id;
    if (!meta.snapshot && running && mine && running !== mine) {
      var reload = h('button', { class: 'btn small primary', type: 'button' }, '刷新页面');
      reload.addEventListener('click', function () { window.location.reload(); });
      nodes.banner.appendChild(h('div', { class: 'banner update-note', role: 'status' }, h('strong', null, '看板更新了'),
        '已经换成新版本' + (/^[0-9a-f]{7}$/.test(running) ? '(提交 ' + running + ')' : '') + ', 这个页面还是更新前打开的(' + versionTag() + '): 刷新一下就能用上新的。', reload));
    }
    var tie = tieBanner();
    if (tie) nodes.banner.appendChild(tie);
    if (focused) {
      var again = Array.prototype.filter.call(nodes.banner.querySelectorAll('button'), function (button) { return button.textContent === focused; })[0];
      if (again) again.focus();
    }
  }

  // ---------- 日期范围 ----------
  function activeJob(date) {
    var jobs = (PB.status.sync && PB.status.sync.jobs) || [];
    for (var i = jobs.length - 1; i >= 0; i--) {
      if (jobs[i].date === date && (jobs[i].state === 'queued' || jobs[i].state === 'running')) return jobs[i];
    }
    return null;
  }
  // soft: 只是数据状态更新了(定时问的)。焦点正在日期栏里(开着日期选择、正按着前一天后一天)就先不重画, 焦点离开再画
  var rangebarLater = false;
  function drawRangebar(soft) {
    if (soft && nodes.rangebar.contains(document.activeElement)) { rangebarLater = true; return; }
    rangebarLater = false;
    var view = PB.views[route.view], bar = PB.clear(nodes.rangebar);
    if (!view || !view.usesRange) { bar.classList.add('hidden'); return; }
    bar.classList.remove('hidden');
    var today = PB.today(), end = endDate(), known = (PB.status.days || []).map(function (info) { return info.date; });
    var earliest = known.length ? known[0] : today, latest = PB.meta.snapshot && known.length ? known[known.length - 1] : today;
    if (end > latest) end = latest;

    function button(text, title, disabled, onClick, cls) {
      var node = h('button', { class: 'btn ' + (cls || ''), type: 'button', title: title, disabled: disabled ? true : null }, text);
      node.addEventListener('click', onClick);
      return node;
    }
    var picker = h('input', { class: 'input num', type: 'date', value: end, max: latest, min: PB.meta.snapshot ? earliest : null, 'aria-label': '选择日期' });
    picker.addEventListener('change', function () { if (PB.dates.valid(picker.value) && picker.value <= latest) PB.setSpan({ end: picker.value }); });
    var single = view.singleDay;
    var canRoll = !PB.meta.snapshot && !!view.usesRolling;
    var rolling = canRoll ? span.rolling : null;
    var options = SPANS.filter(function (count) { return !PB.meta.snapshot || count <= Math.max(1, known.length); });
    bar.appendChild(h('div', { class: 'group' },
      button('‹', '前一天', PB.meta.snapshot && end <= earliest, function () { PB.setSpan({ end: PB.dates.add(end, -1) }); }, 'icon'),
      picker,
      button('›', '后一天', end >= latest, function () { PB.setSpan({ end: PB.dates.add(end, 1) }); }, 'icon'),
      PB.meta.snapshot ? null : button('今天', '回到今天', !rolling && end === today, function () { PB.setSpan({ end: null }); }),
      PB.meta.snapshot ? null : button('昨天', '看昨天', !rolling && end === PB.dates.add(today, -1), function () { PB.setSpan({ end: PB.dates.add(today, -1) }); }),
      single && canRoll ? button('近 24H', '滚动近 24 小时(不按零点截断, 刚过零点也能看完整轮次)', false, function () {
        PB.setSpan({ rolling: rolling ? null : 24 });
      }, rolling ? 'primary' : '') : null));
    if (!single && options.length > 1) {
      var segOpts = options.map(function (count) {
        return { value: count, label: count === 1 ? '当天' : '近 ' + count + ' 天', title: count === 1 ? '只看这一天' : '以所选日期为最后一天, 往前共 ' + count + ' 天合计' };
      });
      if (canRoll) {
        segOpts.unshift({ value: '24h', label: '近 24H', title: '滚动近 24 小时(跨零点不截断, 刚过零点也能看完整 24 小时数据)' });
      }
      bar.appendChild(ui.seg(segOpts, rolling ? '24h' : span.days, function (val) {
        if (val === '24h') PB.setSpan({ rolling: 24 });
        else PB.setSpan({ days: +val });
      }, '统计几天'));
    }
    bar.appendChild(h('span', { class: 'spacer' }));
    // 全部市场的汇总: 下面"已结算几轮""拉取数据"说的是正在看的那一个市场, 放在这里会看错(各市场的进度在页面里)
    if (view && view.allMarkets) return;

    // 数据状态
    if (rolling) {
      var rRange = PB.currentRange && PB.currentRange.rolling === rolling ? PB.currentRange : null;
      var rSettled = rRange ? rRange.settled : 0, rTotal = rRange ? rRange.total : 0;
      var winHint = rRange && rRange.rollingWindow
        ? fmt.dateTime(rRange.rollingWindow.first, PB.meta.utcOffset || 0) + ' ~ ' + fmt.dateTime(rRange.rollingWindow.end, PB.meta.utcOffset || 0)
        : '精确截止到当前最近已结算轮次的过去 24 小时';
      bar.appendChild(h('span', { class: 'chip ok', title: '滚动窗口: ' + winHint },
        h('span', { class: 'dot' }), '滚动近 ' + rolling + 'H' + (rRange ? ' · 已结算 ' + fmt.int(rSettled) + (rTotal ? ' / ' + fmt.int(rTotal) : '') + ' 轮' : '')));
      return;
    }
    var dates = PB.dates.list(end, single ? 1 : span.days), active = [], settled = 0, total = 0;
    dates.forEach(function (date) {
      var info = PB.dayInfo(date), job = activeJob(date);
      if (job) active.push(job);
      if (!info) return;
      settled += info.settled;
      total += info.total - info.missing;
    });
    var behind = PB.calc.behind(dates, today, PB.dayInfo);
    // 所选日期里排着好几天时: 显示正在拉的那一天的进度, 外加后面还排着几天
    var running = active.filter(function (job) { return job.state === 'running'; })[0] || active[0] || null;
    if (running) {
      bar.appendChild(h('span', { class: 'chip busy' }, h('span', { class: 'dot' }),
        '正在拉取 ' + PB.dates.short(running.date) + (running.total ? ' · ' + running.done + ' / ' + running.total + ' 轮' : ' · 排队中') +
        (active.length > 1 ? ' · 另有 ' + (active.length - 1) + ' 天排队' : '')));
    }
    bar.appendChild(h('span', { class: 'chip ' + (behind.dates.length ? '' : 'ok'), title: '所选日期里已经结算并统计进来的轮数' },
      h('span', { class: 'dot' }), '已结算 ' + fmt.int(settled) + ' / ' + fmt.int(total) + ' 轮'));
    // 今天刚结束的那一两轮会自动补上, 不用提示; 差得多了或者包含过去的日期(比如日涨跌市场一天只有 1 轮)就给按钮
    if (behind.dates.length && PB.meta.online && !running) {
      var hasPast = behind.dates.some(function (date) { return date < today; });
      if (behind.lag > 3 || hasPast) {
        bar.appendChild(button('拉取数据', '把所选日期里还没缓存的轮次拉下来(一整天大约需要几分钟)', false, function () {
          PB.data.fetchDays(behind.dates);
        }, 'primary'));
      }
    } else if (behind.dates.length && !PB.meta.online && !PB.meta.snapshot) {
      bar.appendChild(h('span', { class: 'chip' }, '有 ' + behind.dates.length + ' 天的数据不全'));
    }
  }

  // ---------- 顶栏搜索 ----------
  function wireSearch() {
    var list = null, picks = [], active = 0, pickedFor = null;      // pickedFor: picks 是按框里哪段字找出来的
    var fetching = false;         // 正在取全部地址, 到了会再找一遍
    var LIST_ID = 'search-results';
    function close() {
      if (list) { list.remove(); list = null; }
      nodes.search.setAttribute('aria-expanded', 'false');
      nodes.search.removeAttribute('aria-controls');
      nodes.search.removeAttribute('aria-activedescendant');
    }
    // 方向键选到的那一个: 标出来(样式 + aria-selected), 输入框的 aria-activedescendant 指着它; 焦点一直留在输入框里
    function mark() {
      if (!list) return;
      Array.prototype.forEach.call(list.querySelectorAll('[role="option"]'), function (row, index) {
        row.classList.toggle('active', index === active);
        row.setAttribute('aria-selected', index === active ? 'true' : 'false');
      });
      if (picks.length) nodes.search.setAttribute('aria-activedescendant', LIST_ID + '-' + active);
      else nodes.search.removeAttribute('aria-activedescendant');
    }
    function choose(item) { close(); picks = []; pickedFor = null; nodes.search.value = ''; nodes.search.blur(); PB.go('/address/' + item.address); }
    function runPick(item) {
      if (!item) return;
      if (typeof item.run === 'function') {
        close(); picks = []; pickedFor = null; nodes.search.value = ''; nodes.search.blur();
        item.run();
        return;
      }
      choose(item);
    }
    var MARKET_ALIASES = {
      '黄金': ['gold', 'xau'], '白银': ['silver', 'xag'], '原油': ['oil', 'wti', 'crude'],
      '比特币': ['btc'], '大饼': ['btc'], '以太坊': ['eth'], '二饼': ['eth'], '币安': ['bnb'],
      '英伟达': ['nvda'], '特斯拉': ['tsla'], '苹果': ['aapl'], '微软': ['msft'], '谷歌': ['goog', 'googl'],
      '亚马逊': ['amzn'], '美股': ['us'], '港股': ['hk'], '日股': ['jp'], '亚洲': ['asia']
    };
    var PAGE_ALIASES = {
      board: ['board', '排行榜', '榜单', '排行'],
      all: ['all', '全部市场', '全站', '汇总'],
      live: ['live', '实时', '实时监控', '盘口'],
      watch: ['watch', '观察', '观察列表', '自选'],
      rounds: ['rounds', '轮次', '复盘', '轮次复盘'],
      versus: ['versus', '对手', '对手方', '集群', '对比'],
      research: ['research', '研究', '钱包研究', '操控', '聪明钱'],
      strategy: ['strategy', '策略', '回测'],
      anomalies: ['anomalies', '异动', '异常', '异常盈利']
    };
    function matchMarketScore(m, rawLower, compactQ) {
      var label = String(m.label || '').toLowerCase();
      var series = String(m.series || '').toLowerCase();
      var sym = String(m.symbol || '').toLowerCase();
      var grp = String(m.group || '').toLowerCase();
      var compactLbl = label.replace(/[\s·\-_/]/g, '');
      var compactSer = series.replace(/[\s·\-_/]/g, '');
      var spanTok = m.interval === 300 ? '5m' : m.interval === 900 ? '15m' : m.interval === 3600 ? '1h' : m.interval === 86400 ? '1d' : '';
      var spanShort = m.interval === 300 ? '5' : m.interval === 900 ? '15' : m.interval === 3600 ? '1h' : '';
      if (series === rawLower || label === rawLower || compactLbl === compactQ) return 100;
      if (sym && spanTok && (compactQ === sym + spanTok || compactQ === sym + spanShort)) return 95;
      if (label.indexOf(rawLower) >= 0 || series.indexOf(rawLower) >= 0 || compactLbl.indexOf(compactQ) >= 0 || compactSer.indexOf(compactQ) >= 0) return 75;
      // 支持拆词匹配，如 "eth 15"、"btc 5m"、"黄金 1h"
      var tokens = rawLower.split(/[\s\-_/]+/).filter(Boolean);
      var expanded = tokens.map(function (tok) { return MARKET_ALIASES[tok] || [tok]; });
      if (expanded.length) {
        var hay = label + ' ' + series + ' ' + sym + ' ' + grp + ' ' + spanTok + ' ' + spanShort;
        var allOk = expanded.every(function (alts) {
          return alts.some(function (a) { return hay.indexOf(a) >= 0; });
        });
        if (allOk) return 65;
      }
      // 无空格简写，如 "黄金15m" / "以太坊5"
      var aliasKeys = Object.keys(MARKET_ALIASES);
      for (var i = 0; i < aliasKeys.length; i++) {
        var ak = aliasKeys[i];
        if (compactQ.indexOf(ak) >= 0) {
          var rest = compactQ.replace(ak, '');
          var hitBase = MARKET_ALIASES[ak].some(function (a) { return series.indexOf(a) >= 0 || sym.indexOf(a) >= 0 || grp.indexOf(a) >= 0; });
          if (hitBase && (!rest || spanTok.indexOf(rest) >= 0 || spanShort === rest || label.indexOf(rest) >= 0)) return 70;
        }
      }
      return 0;
    }
    function parseTimeRound(text) {
      var tsMatch = text.match(/^1[6-9]\d{8}$/);
      if (tsMatch) {
        var rawTs = parseInt(text, 10), iv0 = (PB.meta && PB.meta.interval) || 300;
        var aligned0 = alignStart(rawTs, iv0);
        return { start: aligned0, iv: iv0, offset: PB.offsetAt(aligned0, (PB.meta && PB.meta.utcOffset) || 0) };
      }
      var m = text.match(/^(?:(\d{4}-\d{2}-\d{2})[\sT]+)?(\d{1,2})[:：](\d{2})$/);
      if (!m) return null;
      var hh = parseInt(m[2], 10), mm = parseInt(m[3], 10);
      if (hh < 0 || hh > 23 || mm < 0 || mm > 59) return null;
      var dateStr = m[1] || endDate();
      var ymd = dateStr.split('-');
      if (ymd.length !== 3) return null;
      var offset = (PB.meta && PB.meta.utcOffset) || 0;
      var utcSec = Math.floor(Date.UTC(+ymd[0], +ymd[1] - 1, +ymd[2], hh, mm, 0) / 1000) - offset;
      var exactOffset = PB.offsetAt(utcSec, offset);
      if (exactOffset !== offset) utcSec = Math.floor(Date.UTC(+ymd[0], +ymd[1] - 1, +ymd[2], hh, mm, 0) / 1000) - exactOffset;
      var iv = (PB.meta && PB.meta.interval) || 300;
      var start = alignStart(utcSec, iv);
      return { start: start, iv: iv, offset: exactOffset, dateStr: dateStr };
    }
    // 某个时刻所在那一轮的开始时间: 轮次是从 roundOffset 起每 iv 秒一轮(日涨跌、整点半开始的小时盘 offset 不是 0;
    // 以前没算 offset, 跳过去的是一个不存在的轮次)
    function alignStart(seconds, iv) {
      var off = (PB.meta && PB.meta.roundOffset) || 0;
      return Math.floor((seconds - off) / iv) * iv + off;
    }
    function renderPicks(label, headNode, footText) {
      list = h('div', { class: 'search-results', role: 'listbox', id: LIST_ID, 'aria-label': label });
      if (headNode) list.appendChild(headNode);
      if (!picks.length) {
        list.appendChild(h('div', { class: 'empty', role: 'status' }, fetching ? '正在取全部地址, 稍等一下…' : PB.data.namesLoading() ? '正在读昵称, 稍等一下再搜…(支持地址、市场名、时间如 14:35 或 >页面)' : '没找到。可输入 0x 地址、市场(如 eth15 / 黄金)、时间(14:35) 或 >页面名。'));
      }
      active = 0;
      picks.forEach(function (item, index) {
        // 选中用 click(鼠标、触屏、读屏软件的"点一下"、按钮上的空格都会触发); mousedown 只是不让输入框先失去焦点、把列表收起来
        var row;
        if (item.kind === 'cmd') {
          row = h('button', { type: 'button', role: 'option', id: LIST_ID + '-' + index, tabindex: -1, class: 'search-cmd-row' },
            h('span', { class: 'search-cmd-main' },
              h('span', { class: 'search-cmd-tag' }, item.tag),
              h('span', { class: 'search-cmd-title' }, item.title)),
            h('span', { class: 'muted' }, item.why));
        } else {
          row = h('button', { type: 'button', role: 'option', id: LIST_ID + '-' + index, tabindex: -1 },
            ui.address(item.address, { star: false, link: false, card: false }), h('span', { class: 'muted' }, item.why));
        }
        row.addEventListener('mousedown', function (event) { event.preventDefault(); });
        row.addEventListener('click', function () { runPick(item); });
        list.appendChild(row);
      });
      if (footText) list.appendChild(h('div', { class: 'search-foot muted', role: 'presentation' }, footText));
      nodes.searchBox.appendChild(list);
      // 候选框不超出屏幕左右(手机上搜索框在中间, 照右边对齐会越过屏幕左边): 宽度和位置按屏幕夹一下
      var box = nodes.searchBox.getBoundingClientRect(), width = Math.min(400, window.innerWidth - 16);
      var left = Math.max(8, Math.min(box.right - width, window.innerWidth - 8 - width));
      list.style.setProperty('width', width + 'px');
      list.style.setProperty('right', 'auto');
      list.style.setProperty('left', Math.round(left - box.left) + 'px');
      nodes.search.setAttribute('aria-expanded', 'true');
      nodes.search.setAttribute('aria-controls', LIST_ID);
      mark();
    }
    function suggest() {
      var text = nodes.search.value.trim(), lower = text.toLowerCase();
      picks = [];
      pickedFor = text;
      fetching = false;
      close();
      var seen = {}, MAX_PICKS = 10;
      function push(address, why) {
        var key = 'addr:' + address.toLowerCase();
        if (seen[key] || picks.length >= MAX_PICKS) return;
        seen[key] = true;
        picks.push({ address: address, why: why });
      }
      function pushCmd(key, tag, title, why, run) {
        if (seen[key] || picks.length >= MAX_PICKS) return;
        seen[key] = true;
        picks.push({ kind: 'cmd', tag: tag, title: title, why: why, run: run });
      }
      if (!text) {
        // 空框聚焦时列出最近查看的地址、观察列表与已备注地址, 高频反复看同一批地址不用每次重输
        var recent = recentAddresses();
        recent.forEach(function (address) { push(address, '最近查看'); });
        PB.watch.items.forEach(function (item) { push(item.address, '观察列表'); });
        var remarked = PB.remarkEntries ? PB.remarkEntries() : [];
        remarked.forEach(function (entry) { push(entry.address, entry.remark ? '备注名' : '观察备注'); });
        if (!picks.length) {
          // 没有任何历史/观察地址时也展示常用页面快速跳转，避免空框没反应
          visibleNav().slice(0, 6).forEach(function (nav) {
            pushCmd('nav:' + nav.view, '页面', nav.label, '快速进入', function () {
              var q = paramsQuery(lastParams[nav.view]);
              PB.go('/' + nav.view + (q.length ? '?' + q.join('&') : ''));
            });
          });
          if (!picks.length) return;
          renderPicks('快速跳转', h('div', { class: 'search-head', role: 'presentation' }, h('span', null, '全站快速跳转')),
            '可输地址、市场(eth15/黄金)、时间(14:35)、两地址对比或 >页面');
          return;
        }
        if (PB.data && PB.data.wantNames) PB.data.wantNames(picks.map(function (item) { return item.address; }));
        var clearBtn = recent.length ? h('button', { type: 'button', class: 'search-clear', tabindex: -1 }, '清空记录') : null;
        if (clearBtn) {
          clearBtn.addEventListener('mousedown', function (event) { event.preventDefault(); });
          clearBtn.addEventListener('click', function () { clearRecent(); suggest(); });
        }
        var allRemarksBtn = remarked.length ? h('button', { type: 'button', class: 'search-clear search-remarks', tabindex: -1, title: '查看全部设置过备注名或观察备注的地址' }, '全部备注 (' + fmt.int(remarked.length) + ') →') : null;
        if (allRemarksBtn) {
          allRemarksBtn.addEventListener('mousedown', function (event) { event.preventDefault(); });
          allRemarksBtn.addEventListener('click', function () { close(); nodes.search.blur(); PB.go('/watch?tab=remarks'); });
        }
        var label = recent.length ? '最近查看 / 观察与备注' : PB.watch.items.length ? '观察列表 / 备注' : '已备注地址';
        var actions = h('span', { class: 'search-actions' }, allRemarksBtn, clearBtn);
        var head = h('div', { class: 'search-head', role: 'presentation' },
          h('span', null, label), actions);
        renderPicks('快速打开地址', head, '还支持输市场(eth15/黄金)、时间(14:35)、贴两地址对比、>页面');
        return;
      }

      // 1) 粘贴 2 个不同钱包地址 → 直达双钱包集群对比
      var addrsFound = text.match(/0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g) || [];
      var uniqAddrs = [];
      addrsFound.forEach(function (a) {
        if (!uniqAddrs.some(function (u) { return u.toLowerCase() === a.toLowerCase(); })) uniqAddrs.push(a);
      });
      if (uniqAddrs.length >= 2 && !PB.meta.snapshot) {
        var addrA = uniqAddrs[0], addrB = uniqAddrs[1];
        pushCmd('pair:' + addrA.toLowerCase() + ':' + addrB.toLowerCase(), '集群对比',
          (PB.nameOf(addrA) || fmt.short(addrA)) + ' ↔ ' + (PB.nameOf(addrB) || fmt.short(addrB)),
          '逐轮比对时间与相似度',
          function () { PB.go('/versus?mode=pair&a=' + addrA + '&b=' + addrB); });
        push(addrA, '打开钱包 A');
        push(addrB, '打开钱包 B');
      }

      // 2) 时间点 / 时间戳 → 直达对应轮次复盘
      var roundJump = parseTimeRound(text);
      if (roundJump) {
        var rSpan = fmt.clock(roundJump.start, roundJump.offset) + '–' + fmt.clock(roundJump.start + roundJump.iv, roundJump.offset);
        pushCmd('round:' + roundJump.start, '轮次',
          (roundJump.dateStr ? roundJump.dateStr + ' ' : '') + rSpan,
          PB.marketLabel() + ' 单轮复盘',
          function () { PB.go('/round/' + roundJump.start); });
      }

      // 3) >页面指令 或直接输入页面关键词
      var navForce = text[0] === '>' || text[0] === '＞';
      var navQ = (navForce ? text.slice(1) : text).trim().toLowerCase();
      var navList = visibleNav().concat([{ view: 'watch?tab=remarks', label: '全部备注', aliases: ['remarks', '备注', '全部备注'] }]);
      if (navForce || (navQ.length >= 2 && !/^0x/i.test(navQ))) {
        navList.forEach(function (nav) {
          var keys = nav.aliases || PAGE_ALIASES[nav.view] || [nav.view, nav.label];
          var hit = !navQ || nav.label.toLowerCase().indexOf(navQ) >= 0 || keys.some(function (k) { return k.indexOf(navQ) >= 0; });
          if (!hit) return;
          pushCmd('nav:' + nav.view, '页面', nav.label, nav.view === route.view ? '当前页面' : '快速进入', function () {
            if (nav.view === 'watch?tab=remarks') { PB.go('/watch?tab=remarks'); return; }
            var q = paramsQuery(lastParams[nav.view]);
            PB.go('/' + nav.view + (q.length ? '?' + q.join('&') : ''));
          });
        });
      }

      // 4) 市场快捷切换（覆盖全部已配置市场，支持 eth15 / btc5 / 黄金 / nvda 等简写）
      var markets = !PB.meta.snapshot ? ((PB.meta && PB.meta.markets) || []).filter(function (m) { return m && m.series && m.label; }) : [];
      var compactQ = lower.replace(/[\s·\-_/]/g, '');
      if (markets.length > 1 && !navForce && !/^0x[0-9a-f]{4,}$/.test(lower) && compactQ.length >= 2) {
        var matchedMarkets = markets.map(function (m) { return { m: m, score: matchMarketScore(m, lower, compactQ) }; })
          .filter(function (x) { return x.score > 0; })
          .sort(function (a, b) { return b.score - a.score || (a.m.series === PB.meta.series ? 1 : -1); })
          .slice(0, 4);
        matchedMarkets.forEach(function (x) {
          var m = x.m, isCur = m.series === PB.meta.series;
          pushCmd('mkt:' + m.series, '市场', m.label, isCur ? '当前市场' : '切换市场', function () {
            if (!isCur) window.location.assign(marketUrl(m.series, markets[0].series));
          });
        });
      }

      // 5) 地址、观察列表、备注名、昵称（原有逻辑完整保留）
      if (!navForce) {
        if (PB.isAddress(text)) push(text, '打开这个地址');
        PB.watch.items.forEach(function (item) {
          if (item.address.toLowerCase().indexOf(lower) >= 0 || PB.remarkOf(item.address).toLowerCase().indexOf(lower) >= 0 || (item.note || '').toLowerCase().indexOf(lower) >= 0) push(item.address, '观察列表');
        });
        // 这一页看着的那几天(策略、实时监控这些不看日期的页面上没有: 别拿上一个页面留下的)
        var view = PB.views[route.view], range = view && view.usesRange ? PB.currentRange : null;
        // 手上只有前几百名(见 data.spanBrief): 去取整份, 到了照框里的字再找一遍; 没到之前不说"不在这一页的日期里"
        var partial = range && range.brief && !range.whole ? range : null;
        if (range && range.whole) range = range.whole;
        if (partial && lower.length >= 2) {
          fetching = true;
          PB.data.wholeOf(partial).then(function () {
            // 已经用方向键往下选了的不打断
            if (pickedFor === text && active === 0 && document.activeElement === nodes.search && nodes.search.value.trim() === text) suggest();
          }, function () {
            // 没取到: 找得到的先就是这些, 接着打字会再取
            fetching = false;
            var note = pickedFor === text && list && list.querySelector('.empty');
            if (note) note.textContent = '没取到全部地址, 只在前 ' + partial.rows.length + ' 名里找过: 没找到';
          });
        }
        // 起了备注名的(不一定在观察列表里): 按名字找; 榜上有的用榜上的写法
        PB.remarks.each(function (name, key) {
          if (picks.length < MAX_PICKS && name.toLowerCase().indexOf(lower) >= 0) push(range && range.index.has(key) ? range.index.get(key)[0] : key, '备注名');
        });
        var hex = /^0x[0-9a-f]{3,}$/.test(lower) || /^[0-9a-f]{4,}$/.test(lower);
        if (range && picks.length < MAX_PICKS) {
          if (lower.length >= 2) {
            PB.names.forEach(function (name, key) {
              if (picks.length < MAX_PICKS && name && name.toLowerCase().indexOf(lower) >= 0 && range.index.has(key)) push(range.index.get(key)[0], '昵称');
            });
          }
          if (hex) {
            for (var i = 0; i < range.rows.length && picks.length < MAX_PICKS; i++) {
              if (range.rows[i][0].toLowerCase().indexOf(lower) >= 0) push(range.rows[i][0], '第 ' + (i + 1) + ' 名');
            }
          }
        }
        // 这一页的日期里没有的(看别的日子时出现过、或者在策略、实时监控这些不看日期的页面上): 从看板认得的全部昵称和地址里接着找,
        // 在哪个页面上搜都一样找得到(以前只认这一页榜单上的, 别的页面上直接"没找到")
        if (picks.length < MAX_PICKS && (lower.length >= 2 || hex)) {
          var outside = range && !partial ? '昵称 · 不在这一页的日期里' : '昵称';
          PB.names.forEach(function (name, key) {
            if (picks.length >= MAX_PICKS || (range && range.index.has(key))) return;
            if ((lower.length >= 2 && name && name.toLowerCase().indexOf(lower) >= 0) || (hex && key.indexOf(lower) >= 0)) push(key, name ? outside : (range && !partial ? '不在这一页的日期里' : '地址'));
          });
        }
      }
      renderPicks('搜索与快速跳转结果', null);
    }
    nodes.search.addEventListener('input', PB.debounce(suggest, 120));
    nodes.search.addEventListener('focus', suggest);
    nodes.search.addEventListener('blur', function () { setTimeout(close, 120); });
    nodes.search.addEventListener('keydown', function (event) {
      if (event.key === 'Enter') {
        var text = nodes.search.value.trim();
        // 刚粘贴、刚敲的字还没来得及找(找是隔一小会儿才找的): 先按框里现在的字找一遍, 不要打开上一次找到的地址
        if (pickedFor !== text) suggest();
        if (picks.length) runPick(picks[active]);
        else if (PB.isAddress(text)) choose({ address: text });
      } else if ((event.key === 'ArrowDown' || event.key === 'ArrowUp') && list && picks.length) {
        event.preventDefault();
        active = (active + (event.key === 'ArrowDown' ? 1 : picks.length - 1)) % picks.length;
        mark();
      } else if (event.key === 'Escape') {
        // 先收起候选; 已经收起了再按一次清空框里的字; 已空则失焦回到页面快捷键
        event.preventDefault();
        if (list) close();
        else if (nodes.search.value) { nodes.search.value = ''; pickedFor = null; }
        else nodes.search.blur();
      }
    });
  }

  // ---------- 设置 ----------
  function severalMarkets() { return (PB.meta.markets || []).length > 1; }
  // 联网自检: Predict 接口、Telegram 机器人、Etherscan Key 连不连得上(部署以后点一下就知道配得对不对)
  function selfCheckBox() {
    var box = h('div', { class: 'tg-settings selfcheck' }), list = h('ul', { class: 'selfcheck-list' }), token = 0;
    var btn = h('button', { class: 'btn small', type: 'button', title: '问一次 Predict 接口(刚收盘的一轮)和 Etherscan(用配置的 Key 查 BNB 链), 看看 Telegram 配置; 不会发 Telegram 消息' }, '联网自检');
    var MARK = { ok: '✓', bad: '✗', off: '–' }, TONE = { ok: 'gain', bad: 'loss', off: 'muted' };
    function draw(reply) {
      PB.clear(list);
      (reply.items || []).forEach(function (row) {
        var result = row.result || {}, state = MARK[result.state] ? result.state : 'off';
        list.appendChild(h('li', { class: 'selfcheck-item' },
          h('span', { class: 'selfcheck-mark ' + TONE[state], 'aria-hidden': 'true' }, MARK[state]),
          h('div', { class: 'selfcheck-body' },
            h('div', null, h('b', { class: 'selfcheck-name' }, row.name + ': '), h('span', { class: state === 'bad' ? 'loss' : '' }, result.text || '')),
            result.detail ? h('div', { class: 'note selfcheck-detail' }, result.detail) : null)));
      });
    }
    btn.addEventListener('click', function () {
      var mine = ++token;
      btn.disabled = true;
      btn.textContent = '检查中…';
      PB.source.selfcheck().then(function (reply) {
        if (mine !== token || !box.isConnected) return;
        btn.disabled = false;
        btn.textContent = '再检查一遍';
        draw(reply || {});
      }, function (error) {
        if (mine !== token || !box.isConnected) return;
        btn.disabled = false;
        btn.textContent = '联网自检';
        PB.toast('自检失败: ' + ((error && error.message) || '请求失败'), 'bad');
      });
    });
    box.appendChild(h('div', { class: 'row tg-actions' }, btn, h('span', { class: 'note tg-meta' }, '看 Predict 接口、Telegram、Etherscan 配得对不对')));
    box.appendChild(list);
    return box;
  }

  function buildSettings(panel, close) {
    // 宽屏上两栏: 左边主题、配色、提醒、登录, 右边 API 用户标记、导出(以前一栏到底, 要在浮层里往下滚才看得到退出登录和版本)
    var left = h('div', { class: 'settings-col' }), right = h('div', { class: 'settings-col' });
    left.appendChild(h('h3', null, '主题'));
    left.appendChild(h('div', { class: 'row' }, ui.seg([{ value: 'auto', label: '跟随系统' }, { value: 'light', label: '浅色' }, { value: 'dark', label: '深色' }],
      settings.theme, function (value) { saveSettings({ theme: value }); close(); }, '主题')));
    left.appendChild(h('h3', null, '盈亏配色'));
    left.appendChild(h('div', { class: 'row' }, ui.seg([{ value: 'green', label: '绿盈红亏' }, { value: 'red', label: '红盈绿亏' }],
      settings.pnl, function (value) { saveSettings({ pnl: value }); close(); }, '盈亏配色')));
    if (PB.meta.online) {
      left.appendChild(h('h3', null, '提醒'));
      left.appendChild(PB.alertSetting(close));
      // 平局提醒(默认开着): 看哪些市场、看平局记录
      var tieBox = h('input', { type: 'checkbox' });
      tieBox.checked = tiesOn();
      tieBox.addEventListener('change', function () { PB.setTieAlerts(tieBox.checked); });
      left.appendChild(h('label', { title: '收盘价和开盘价一样就判平局, 两边每份各兑 0.5。连着平局、几个市场同时平, 多半是价格源停了, 会加重提醒。需要这个页面开着' },
        tieBox, '有一轮判了平局时提示我(连着平局时提醒先别下单)'));
      if (severalMarkets() && cryptoNames()) {
        left.appendChild(h('div', { class: 'row tie-scope' }, ui.seg([{ value: 'crypto', label: '只看 ' + cryptoNames() }, { value: 'all', label: '全部市场' }], tieScope(),
          function (value) { PB.setTieScope(value); close(); }, '平局提醒看哪些市场')));
      }
      // 服务端 Telegram 机器人平局提醒(关闭网页后后台依然会推)
      var tgBox = h('div', { class: 'tg-settings' }), tgToken = 0, testToken = 0;
      // 改一项: 存上了照看板回的重画(焦点留在原来那一项上), 没存上恢复原样。holding 是正在改的输入框: 它还占着焦点时先不重画
      function focusedTg() { var at = document.activeElement; return at && tgBox.contains(at) ? at.getAttribute('data-tg') : null; }
      function saveTg(patch, said, holding) {
        var mine = ++tgToken, from = focusedTg();
        function redraw(tg) {
          if (!tgBox.isConnected) return;
          // 等回答时那个开关是禁用的, 浏览器会把焦点拿走: 这期间没去点别的, 就还给它(用键盘的能接着按)
          var at = document.activeElement, focused = focusedTg() || (!at || at === document.body ? from : null);
          drawTg(tg);
          var again = focused && tgBox.querySelector('[data-tg="' + focused + '"]');
          if (again) again.focus();
        }
        PB.source.setTelegram(patch).then(function (next) {
          if (mine !== tgToken) return;
          PB.meta.telegram = next;
          if (!holding || document.activeElement !== holding) redraw(next);
          PB.toast(said(next));
        }, function (error) {
          if (mine !== tgToken) return;
          redraw(PB.meta.telegram);
          PB.toast('修改失败: ' + ((error && error.message) || '请求失败'), 'bad');
        });
      }
      // 每天早上的小结: 开关、几点发; 有群或频道时多一项"群里也写观察地址"
      function digestRows(digest) {
        var toggle = h('input', { type: 'checkbox', 'data-tg': 'digest' });
        toggle.checked = !!digest.enabled;
        toggle.addEventListener('change', function () {
          saveTg({ digest: { enabled: toggle.checked } }, function (next) { return next.digest.enabled ? '以后每天 ' + next.digest.time + ' 发昨天的小结' : '不再发每天的小结'; });
          toggle.disabled = true;
        });
        var time = h('input', { type: 'time', class: 'input num digest-time', value: digest.time, 'data-tg': 'digest-time', 'aria-label': '每天几点发小结', title: '按看板的时区(' + PB.meta.timezone + ')' });
        // 改一次时间会连着触发好几下(先改小时再改分钟): 停手一会儿再存
        var timer = null, saved = digest.time;
        function save() {
          clearTimeout(timer);
          timer = null;
          if (!time.value) { time.value = saved; return; }
          if (time.value.slice(0, 5) === saved) return;
          saved = time.value.slice(0, 5);
          saveTg({ digest: { time: saved } }, function (next) { return '小结改到每天 ' + next.digest.time + ' 发'; }, time);
        }
        time.addEventListener('input', function () { clearTimeout(timer); timer = setTimeout(save, 900); });
        time.addEventListener('blur', save);
        var rows = [h('label', { title: '昨天各市场的成交额、观察地址的赚亏、平局几轮。看板后台发, 关掉网页照常发; 用的是已经有的数据, 不多占接口额度' }, toggle, '每天发一条昨天的小结')];
        if (digest.enabled) rows.push(h('label', { class: 'digest-sub' }, '几点发', time));
        if (digest.enabled && digest.groups) {
          var group = h('input', { type: 'checkbox', 'data-tg': 'digest-group' });
          group.checked = !!digest.groupWatch;
          group.addEventListener('change', function () {
            saveTg({ digest: { groupWatch: group.checked } }, function (next) { return next.digest.groupWatch ? '群和频道里的小结也写观察地址' : '群和频道里的小结不写观察地址'; });
            group.disabled = true;
          });
          rows.push(h('label', { class: 'digest-sub', title: '默认不写: 写了的话, 群里的人都看得到你在盯哪些地址、它们赚了多少' }, group, '发到群里的也写观察地址的赚亏'));
        }
        return rows;
      }
      function drawTg(tg) {
        PB.clear(tgBox);
        if (!tg || !tg.configured) {
          tgBox.appendChild(h('p', { class: 'note tg-hint' }, 'Telegram 机器人推送未配置(设 PREDICT_TG_BOT_TOKEN 和 PREDICT_TG_CHAT_ID 后启用, 关掉网页也会推送)。'));
          return;
        }
        var tgToggle = h('input', { type: 'checkbox', 'data-tg': 'ties' });
        tgToggle.checked = !!tg.enabled;
        tgToggle.addEventListener('change', function () {
          saveTg({ enabled: tgToggle.checked }, function (next) { return next.enabled ? '已开启 Telegram 平局提醒' : '已暂停 Telegram 平局提醒'; });
          tgToggle.disabled = true;
        });
        tgBox.appendChild(h('label', { title: '看板后台监控新结算平局并通过 Telegram 机器人推送(关闭网页照常生效)' }, tgToggle, '平局时发 Telegram 机器人消息'));
        if (severalMarkets() && cryptoNames()) {
          tgBox.appendChild(h('div', { class: 'row tie-scope' }, ui.seg([{ value: 'crypto', label: '只看 ' + cryptoNames() }, { value: 'all', label: '全部市场' }], tg.scope === 'all' ? 'all' : 'crypto',
            function (value) {
              saveTg({ scope: value }, function () { return 'Telegram 平局提醒范围已改为' + (value === 'all' ? '全部市场' : cryptoNames() + ' 的市场'); });
            }, 'Telegram 平局提醒范围')));
        }
        if (tg.digest) digestRows(tg.digest).forEach(function (row) { tgBox.appendChild(row); });
        var testBtn = h('button', { class: 'btn small', type: 'button', title: '立刻向已配置的 Telegram 会话发一条测试消息' }, '发测试消息');
        var digestBtn = h('button', { class: 'btn small', type: 'button', title: '现在就把昨天的小结发到 Telegram 看看样子; 不影响每天定时的那条' }, '现在发一条小结');
        function sender(button, send, done) {
          var label = button.textContent;
          button.addEventListener('click', function () {
            var mine = ++testToken;
            testBtn.disabled = digestBtn.disabled = true;
            button.textContent = '发送中…';
            send().then(function (reply) {
              if (mine !== testToken) return;
              if (reply && reply.status) PB.meta.telegram = reply.status;
              if (tgBox.isConnected && button.isConnected) drawTg(PB.meta.telegram);
              PB.toast(reply && reply.warning ? '部分会话发送成功(' + reply.delivered + '/' + reply.total + '): ' + reply.warning : done(reply));
            }, function (error) {
              if (mine !== testToken) return;
              testBtn.disabled = digestBtn.disabled = false;
              button.textContent = label;
              PB.toast((error && error.message) || '发送失败', 'bad', 8000);
            });
          });
        }
        sender(testBtn, function () { return PB.source.testTelegram(); }, function () { return 'Telegram 测试消息已发送'; });
        sender(digestBtn, function () { return PB.source.sendDigest(); }, function (reply) { return reply.day.slice(5) + ' 的小结已发到 Telegram'; });
        var metaBits = [(tg.chats || 0) + ' 个会话', '已推 ' + fmt.int(tg.sent || 0) + ' 次'];
        if (tg.lastSentAt) metaBits.push('最近 ' + fmt.dateTime(Math.round(tg.lastSentAt), PB.meta.utcOffset || 0));
        tgBox.appendChild(h('div', { class: 'row tg-actions' }, testBtn, tg.digest ? digestBtn : null, h('span', { class: 'note tg-meta' }, metaBits.join(' · '))));
        if (tg.lastError) tgBox.appendChild(h('p', { class: 'note loss tg-meta' }, '最近失败: ' + tg.lastError));
      }
      drawTg(PB.meta.telegram);
      var initTg = ++tgToken;
      PB.source.telegram().then(function (fresh) { if (initTg === tgToken && tgBox.isConnected) { PB.meta.telegram = fresh; drawTg(fresh); } }, function () {});
      left.appendChild(tgBox);
      left.appendChild(selfCheckBox());
    }
    if (!PB.meta.snapshot) {
      right.appendChild(h('h3', null, '异常盈利监控'));
      var anomBox = h('div', { class: 'tg-settings anom-settings' }), anomToken = 0;
      function drawAnom(info) {
        PB.clear(anomBox);
        var s = (info && info.settings) || {};
        var onBox = h('input', { type: 'checkbox' });
        onBox.checked = s.enabled !== false;
        onBox.addEventListener('change', function () {
          var mine = ++anomToken;
          onBox.disabled = true;
          PB.source.saveAnomalySettings({ enabled: onBox.checked }).then(function (next) {
            if (mine !== anomToken) return;
            PB.meta.anomaly = next;
            if (anomBox.isConnected) drawAnom(next);
            PB.toast(next.settings && next.settings.enabled ? '已启用全站异常盈利检测' : '已暂停全站异常盈利检测');
          }, function (err) {
            if (mine !== anomToken) return;
            onBox.disabled = false;
            onBox.checked = !onBox.checked;
            PB.toast('修改失败: ' + ((err && err.message) || '请求失败'), 'bad');
          });
        });
        anomBox.appendChild(h('label', { title: '跨全站所有短周期市场增量扫描异常盈利钱包，配置持久化到 anomaly.json' }, onBox, '启用全站异常盈利检测'));
        anomBox.appendChild(h('p', { class: 'note tg-meta' }, '仅在看板存档与追踪，不发 Telegram 私信（平局提醒仍正常推送）'));
        var cfgBtn = h('button', { class: 'btn small', type: 'button', title: '调整三级预警、6 条特殊策略、冷却与 +500U 追加记录参数' }, '调阈值…');
        cfgBtn.addEventListener('click', function () { close(); if (PB.openAnomalySettingsModal) PB.openAnomalySettingsModal(); });
        var openPage = h('button', { class: 'btn small', type: 'button' }, '看异动榜');
        openPage.addEventListener('click', function () { close(); PB.go('/anomalies'); });
        anomBox.appendChild(h('div', { class: 'row tg-actions' }, cfgBtn, openPage));
        var metaBits = ['追踪 ' + fmt.int((info && info.trackedCount) || 0), '已存档 ' + fmt.int((info && info.alertsSent) || 0) + ' 次'];
        if (info && info.persisted) metaBits.push('已持久化');
        anomBox.appendChild(h('p', { class: 'note tg-meta' }, metaBits.join(' · ')));
      }
      drawAnom(PB.meta.anomaly);
      var initAnom = ++anomToken;
      PB.source.anomalySettings().then(function (fresh) {
        if (initAnom === anomToken && anomBox.isConnected) { PB.meta.anomaly = fresh; drawAnom(fresh); }
      }, function () {});
      right.appendChild(anomBox);
    }
    var keysButton = h('button', { class: 'btn small', type: 'button', title: '查看全站键盘快捷键 (按 ? 也能打开)' }, '快捷键 (?)');
    keysButton.addEventListener('click', function () { close(); PB.openShortcuts(); });
    if (!PB.meta.snapshot) {
      if (!PB.meta.online) left.appendChild(h('h3', null, '平局'));
      var tieLog = h('button', { class: 'btn small', type: 'button', title: '各个市场最近几天每天几轮平局, 和平局的是哪几轮' }, '看平局记录…');
      tieLog.addEventListener('click', function () { close(); PB.openTieLog(); });
      left.appendChild(h('div', { class: 'row' }, tieLog, keysButton));
    } else {
      left.appendChild(h('h3', null, '操作'));
      left.appendChild(h('div', { class: 'row' }, keysButton));
    }
    if (PB.tightRounds) {
      var tCfg = PB.tightRounds.get();
      left.appendChild(h('h3', null, '轮次复盘 · 微差标注'));
      var tBox = h('input', { type: 'checkbox' });
      tBox.checked = !!tCfg.on;
      var tDesc = h('span', null, '重点标注 ' + PB.marketSymbol() + ' 微差轮（≤' + PB.tightRounds.label(tCfg) + '）');
      tBox.addEventListener('change', function () {
        var next = PB.tightRounds.save({ on: tBox.checked });
        tDesc.textContent = '重点标注 ' + PB.marketSymbol() + ' 微差轮（≤' + PB.tightRounds.label(next) + '）';
        if (route.view === 'rounds' || route.view === 'round') redraw();
        PB.toast(next.on ? ('已开启 ' + PB.marketSymbol() + ' 微差重点标注（≤' + PB.tightRounds.label(next) + '）')
          : ('已关闭 ' + PB.marketSymbol() + ' 微差重点标注（阈值已保留）'));
      });
      left.appendChild(h('label', { title: '在轮次复盘与单轮详情里重点标注 |收盘 − 开盘| 极小的险胜轮（按当前市场独立开关，关闭不丢阈值）' }, tBox, tDesc));
    }
    if (!PB.meta.snapshot) {
      right.appendChild(h('h3', null, 'API 用户标记'));
      var flagText = h('p', { class: 'note', style: { margin: '0 4px 6px' } }, flagStatus());
      var guideButton = h('button', { class: 'btn small primary', type: 'button', title: '一步一步教你在 predict.fun 的页面上查, 再把结果导回来' }, '怎么查? 看引导');
      guideButton.addEventListener('click', function () { close(); PB.openFlagGuide(); });
      var importButton = h('button', { class: 'btn small', type: 'button', title: '把在 predict.fun 页面上查到的结果(CSV、每行"地址 是/否"、或 JSON)导入进来' }, '导入查询结果…');
      importButton.addEventListener('click', function () { close(); importFlags(); });
      var waiting = PB.data.unknownFlags().length;
      var copyButton = h('button', { class: 'btn small', type: 'button', title: '复制页面上出现过、但还不知道是不是 API 用户的地址, 每行一个' }, '复制待查地址' + (waiting ? '(' + waiting + ')' : ''));
      copyButton.addEventListener('click', function () {
        var list = PB.data.unknownFlags();
        if (!list.length) { PB.toast('页面上出现过的地址都已经有标记了'); return; }
        PB.copy(list.join('\n'));
      });
      var allButton = h('button', { class: 'btn small', type: 'button', title: '这些天出现过的全部地址(同一个地址只算一次): 看有多少个还没查, 下载下来拿去查' }, '导出全部地址…');
      allButton.addEventListener('click', function () { close(); PB.openAddressExport(); });
      // 一键导出还没查的: 看板管的几个市场一起算, 查过的、导入过的都去掉
      var several = (PB.meta.markets || []).length > 1, days = PB.uncheckedDays();
      var uncheckedButton = h('button', { class: 'btn small', type: 'button',
        title: (several ? '看板管的几个市场' : '') + '近 ' + days + ' 天出现过、还没查过也没导入过的地址(同一个地址只算一次, 查过的、导入过的都去掉), 下载成一行一个的 TXT, 拿到 predict.fun 的查询窗口里查' }, '导出还没查的地址');
      uncheckedButton.addEventListener('click', function () {
        uncheckedButton.disabled = true;
        PB.exportUnchecked(function (step, total) { uncheckedButton.textContent = total > 1 ? '正在数(' + step + ' / ' + total + ')…' : '正在数…'; }).then(function (result) {
          var scope = (result.labels.length > 1 ? result.labels.join('、') + ' ' : '') + '近 ' + result.days + ' 天';
          if (!result.count) { PB.toast(scope + '出现过的地址都查过了(或者导入过), 没有要查的'); return; }
          PB.toast('已经交给浏览器保存: ' + fmt.int(result.count) + ' 个还没查的地址(' + scope + '; 查过的、导入过的都去掉了), 一行一个'
            + (result.failed ? '; 有 ' + result.failed + ' 天的数据读不出来, 这份不全(文件名带 -partial)' : ''), '', 8000);
        }, function (error) {
          PB.toast('没能导出还没查的地址: ' + ((error && error.message) || '请求失败'), 'bad');
        }).then(function () {
          uncheckedButton.disabled = false;
          uncheckedButton.textContent = '导出还没查的地址';
        });
      });
      right.appendChild(flagText);
      right.appendChild(h('div', { class: 'row', style: { 'justify-content': 'flex-start', 'flex-wrap': 'wrap' } }, guideButton, importButton, uncheckedButton, copyButton, allButton));
      right.appendChild(h('h3', null, '导出'));
      var current = PB.span(), snapDays = Math.min(current.days, 14);
      // 默认是能发给别人的那一版: 不带观察列表、备注名和备注(都是私人的)。勾上才带, 并且先写明会带上哪些
      var keepWatch = h('input', { type: 'checkbox' });
      keepWatch.checked = false;
      var privateNote = h('p', { class: 'note' });
      function showPrivate() {
        var remarks = 0, notes = 0;
        PB.remarks.each(function () { remarks++; });
        PB.watch.items.forEach(function (item) { if (item.note) notes++; });
        privateNote.textContent = keepWatch.checked
          ? '会带上你的: 观察列表 ' + fmt.int(PB.watch.items.length) + ' 个地址、备注名 ' + fmt.int(remarks) + ' 个、备注 ' + fmt.int(notes) + ' 条。这一版留着自己看, 别发给别人。'
          : '不带观察列表、备注名和备注: 可以直接发给别人(里面只有排行榜、轮次这些公开的数据和平台昵称)。';
        privateNote.classList.toggle('loss', keepWatch.checked);
      }
      keepWatch.addEventListener('change', showPrivate);
      showPrivate();
      var exportButton = h('button', { class: 'btn', type: 'button' }, '导出离线快照');
      // 生成要几秒到几十秒: 这期间按钮按不了(连着点几下, 看板服务就得把同一份数据展开好几遍), 做不成的话说明原因
      exportButton.addEventListener('click', function () {
        exportButton.disabled = true;
        exportButton.textContent = '正在生成…';
        PB.source.snapshot(current.end, snapDays, keepWatch.checked).then(function (file) {
          if (PB.download('predict-board-' + PB.fileTag() + current.end + (keepWatch.checked ? '-private' : '') + '.html', file, 'text/html;charset=utf-8')) {
            close();
            PB.toast('离线快照已经交给浏览器保存');
          }
        }, function (error) {
          PB.toast('没能导出快照: ' + error.message, 'bad');
        }).then(function () {
          exportButton.disabled = false;
          exportButton.textContent = '导出离线快照';
        });
      });
      right.appendChild(h('div', { class: 'row' }, exportButton,
        h('span', { class: 'note' }, (current.days > 14 ? '最多 14 天: 导出到 ' + current.end + ' 为止的 14 天' : snapDays > 1 ? '当前这 ' + snapDays + ' 天' : current.end + ' 这一天') + ', 单个网页文件')));
      right.appendChild(h('label', { title: '勾着: 文件里带着你的观察列表、备注名和备注(文件名后面带 -private)。默认不带, 可以直接发给别人' }, keepWatch, '带上我的观察列表、备注名和备注(私人的)'));
      right.appendChild(privateNote);
    }
    if (PB.meta.login) {      // 设了访问密码才有
      left.appendChild(h('h3', null, '登录'));
      var leaveButton = h('button', { class: 'btn small', type: 'button', title: '让这个浏览器不再记着登录; 下次打开要重新输入访问密码' }, '退出登录');
      leaveButton.addEventListener('click', function () {
        leaveButton.disabled = true;
        // 退出之后刷新一下: 没登录时, 看板服务给出来的就是登录页
        PB.source.logout().then(function () { window.location.reload(); }, function (error) {
          // 这个浏览器已经退出了, 只是作废记录没存进看板的磁盘: 说清楚, 过一会儿照样回到登录页
          if (error && error.data && error.data.signedOut) {
            PB.toast(error.message, 'bad', 12000);
            setTimeout(function () { window.location.reload(); }, 6000);
            return;
          }
          leaveButton.disabled = false;
          PB.toast('没能退出登录: ' + error.message, 'bad');
        });
      });
      left.appendChild(h('div', { class: 'row' }, leaveButton, h('span', { class: 'note' }, '登录一次, 这个浏览器记住 30 天')));
    }
    var wide = right.children.length > 0 && !!(window.matchMedia && window.matchMedia('(min-width: 720px)').matches);
    panel.classList.toggle('settings-two', wide);
    panel.style.width = wide ? '640px' : '300px';
    panel.appendChild(left);
    if (right.children.length) panel.appendChild(right);
    panel.appendChild(h('p', { class: 'note settings-foot', style: { margin: '10px 4px 2px' } },
      '数据来自 Predict.fun 接口 · ' + PB.meta.series + ' · 按 ' + PB.meta.timezone + ' 划分每一天 · ' + versionLine()));
  }

  // "是不是 API 用户"现在查得怎么样了
  function flagStatus() {
    // 看板服务存着的总数和这个页面拿到手的, 哪个多算哪个(页面只取它显示过的地址的标记)
    var info = PB.flagInfo, known = Math.max(info.known || 0, PB.flags.size), text = '已知 ' + fmt.int(known) + ' 个地址的标记(地址后面带"API"的就是 API 用户)。'
      + (info.imported && info.imported.at ? '上次导入: ' + fmt.dateTime(info.imported.at, PB.meta.utcOffset || 0) + '。' : '');
    if (!PB.meta.apiCheck) return text + '自动查询没有开(只读模式, 或用了 --no-api-check): 要照引导自己查了再导入。';
    if (info.state === 'ok') return text + '页面上出现的地址会自动去 predict.fun 查, 查得比较慢, 查到的会存下来。';
    if (info.browser === 'running') return text + 'predict.fun 不让看板服务查, 正在改由这个页面直接查。';
    if (info.browser === 'ok') return text + 'predict.fun 不让看板服务查, 已改由这个页面直接查。';
    if (info.browser === 'blocked') return text + '自动查询现在用不了: ' + (info.browserReason || info.reason || 'predict.fun 不让查') + '。半小时后会再试一次; 这期间可以照引导自己查了再导入。';
    return text + '自动查询现在用不了' + (info.reason ? ': ' + info.reason : '') + '。过一阵会再试; 这期间可以照引导自己查了再导入。';
  }
  // "API 用户怎么查"的分步引导(设置里、"API 用户: 待查"的标记上、对手方页面都能点开)
  PB.openFlagGuide = function (addresses) {
    if (PB.meta.snapshot) { PB.toast('快照是离线文件, 查不了也存不了标记。请运行 predict web。'); return; }
    PB.guide.open({ status: flagStatus(), onImport: importFlags, onExport: PB.openAddressExport, addresses: Array.isArray(addresses) ? addresses : null });
  };
  // 导出这些天出现过的全部地址(去重), 还没查过的拿去 predict.fun 查
  // page: 从排行榜打开时那一页的日期范围 { end, days }(窗口里默认按它算); 从设置里打开的没有, 默认近 30 天
  PB.openAddressExport = function (page) {
    if (PB.meta.snapshot) { PB.toast('快照是离线文件, 导不出全部地址。请运行 predict web。'); return; }
    var opt = page ? Object.assign({}, page) : null;
    if (opt && PB.currentRange && PB.currentRange.rolling && PB.currentRange.rollingDates && PB.currentRange.rollingDates.length > (opt.days || 1)) {
      opt.days = PB.currentRange.rollingDates.length;
    }
    PB.guide.exportAll({ page: opt, onImport: importFlags, onGuide: function (list) { PB.openFlagGuide(list); } });
  };
  function importFlags() {
    var area = h('textarea', { class: 'input', rows: 8, placeholder: '0x1234…abcd,是\n0x5678…ef01,否', spellcheck: 'false' });
    var file = h('input', { type: 'file', accept: '.csv,.txt,.json,text/csv,text/plain,application/json' });
    var summary = h('p', { class: 'note', style: { 'margin-top': '8px' } }, '');
    var save = h('button', { class: 'btn primary', type: 'button', disabled: true }, '导入');
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var parsed = { results: {}, skipped: 0 };
    // busy: 正在存(这时改不了文本、点不了导入, 免得两次导入同时在存、后存完的把先存的盖掉);
    // saved: 这个窗口里已经存好了的(地址 -> 值): 中途哪一批没存上, 再点只存剩下的
    var busy = false, saved = new Map();
    function left() { return Object.keys(parsed.results).filter(function (key) { return !(saved.has(key) && saved.get(key) === parsed.results[key]); }).length; }
    function review() {
      if (busy) return;
      parsed = PB.data.parseFlags(area.value);
      var keys = Object.keys(parsed.results), yes = 0, no = 0, none = 0;
      keys.forEach(function (key) { if (parsed.results[key] === true) yes++; else if (parsed.results[key] === false) no++; else none++; });
      var extra = (parsed.unanswered ? ' · 另有 ' + parsed.unanswered + ' 个地址那次没查出结果(出错或中途停下的), 回去再点一次"开始查询"就行' : '')
        + (parsed.skipped ? ' · 另有 ' + parsed.skipped + ' 行没看懂, 已跳过' : '');
      summary.textContent = !area.value.trim() ? '' : keys.length
        ? '认出 ' + keys.length + ' 个地址: 是 API 用户 ' + yes + ' 个, 不是 ' + no + ' 个' + (none ? ', 平台上查不到 ' + none + ' 个' : '') + extra
        : parsed.unanswered ? '这里面的 ' + parsed.unanswered + ' 个地址都没有查出结果(出错或中途停下的)。回到查询窗口再点一次"开始查询"。'
          : '没有认出任何结果。每行要有一个完整的地址, 后面跟"是"或"否"。';
      var rest = left();
      save.disabled = !keys.length || !rest;
      save.textContent = keys.length && rest < keys.length ? (rest ? '接着导入剩下的 ' + fmt.int(rest) + ' 个' : '都导入好了') : '导入';
    }
    area.addEventListener('input', PB.debounce(review, 150));
    file.addEventListener('change', function () {
      var picked = file.files && file.files[0];
      if (!picked) return;
      if (picked.size > 40 * 1024 * 1024) { PB.toast('文件太大了(超过 40 MB)', 'bad'); return; }
      var reader = new FileReader();
      reader.onload = function () { area.value = String(reader.result || ''); review(); };
      reader.onerror = function () { PB.toast('读不了这个文件', 'bad'); };
      reader.readAsText(picked);
    });
    cancel.addEventListener('click', ui.closeModal);
    save.addEventListener('click', function () {
      if (busy) return;
      busy = true;
      save.disabled = true;
      cancel.disabled = true;
      area.disabled = true;
      file.disabled = true;
      // 几万个地址要分几十批存: 按钮上写着存到哪了
      PB.data.importFlags(parsed.results, function (done, total) {
        if (total > 1000) save.textContent = '正在导入 ' + fmt.int(done) + ' / ' + fmt.int(total) + '…';
      }, saved).then(function (count) {
        busy = false;
        if (dialog.isConnected) ui.closeModal();      // 导入期间按 Esc 关了、开了别的弹窗: 不去关别人的
        PB.toast('已导入 ' + fmt.int(count) + ' 个地址的标记');
      }, function (error) {
        busy = false;
        cancel.disabled = false;
        area.disabled = false;
        file.disabled = false;
        review();
        var total = Object.keys(parsed.results).length, done = total - left();
        PB.toast(((error && error.message) || '导入失败') + (done ? '。已经存好 ' + fmt.int(done) + ' 个(页面上已经用上了), 再点一次只存剩下的 ' + fmt.int(total - done) + ' 个' : '。再点一次导入重试'), 'bad', 10000);
      });
    });
    var guideLink = h('button', { class: 'link', type: 'button' }, '还没查? 看分步引导');
    guideLink.addEventListener('click', function () { PB.openFlagGuide(); });
    var dialog = ui.modal('导入 API 用户查询结果', h('div', null,
      h('p', { class: 'note', style: { 'margin-bottom': '10px' } },
        '"是不是 API 用户"只有 predict.fun 网站自己能查。看板自动查不了的时候, 要在 predict.fun 的页面上查好, 再把结果贴到这里, 或者直接选下载的 CSV 文件。 ', guideLink),
      ui.formRow('粘贴结果: CSV(表头里有"地址"和"API用户"两列), 或每行一个"地址 是/否", 或 JSON', area),
      ui.formRow('或者选一个文件', file),
      summary), [cancel, save]);
  }

  // ---------- 渲染 ----------
  function context() {
    var view = PB.views[route.view];
    var rolling = view && view.usesRolling && !PB.meta.snapshot ? span.rolling : null;
    return {
      view: route.view, arg: route.arg, end: endDate(), days: view && view.singleDay ? 1 : span.days, rolling: rolling,
      hasDays: !!route.hasDays, hasEnd: !!route.hasEnd, params: route.params || {},
      redraw: function () { redraw(); }, reload: function () { render({}); }
    };
  }
  function rangeOf(data) { return data && data.failed ? data : data && data.range; }
  // 所选的几天里有的日子没读出来: 页面最上面写明只算了几天、哪天没读出来(为什么), 给一个重试。
  // 轮次复盘只看一天, 那一天没读出来它自己会说。以前读到过、这次没刷新成功的日子(range.kept): 用的还是旧的那一份, 也写明
  function coverage(view, data) {
    var range = rangeOf(data);
    if (!view.usesRange || !range) return null;
    var note = PB.calc.coverageNote(range, view.singleDay, PB.meta.utcOffset || 0, PB.now());
    if (!note) return null;
    return coverageBanner(note.title, note.text, '');
  }
  function coverageBanner(title, text, cls) {
    var retry = h('button', { class: 'btn small', type: 'button', title: '重新读取没读出来的日子' }, '重试');
    retry.addEventListener('click', function () { render({}); });
    return h('div', { class: 'banner coverage' + cls, role: 'status' }, h('strong', { class: 'loss' }, title), text + ' ', retry);
  }
  // 整个页面没刷新成功(同一页、同样的日期): 原来的留着, 顶上写明是几点的(以前换成一张报错卡片, 看着的东西一下全没了)
  function keepOld(error) {
    var old = nodes.view.querySelector('.kept-page'), at = PB.calc.keptAt(current.at, PB.meta.utcOffset || 0, PB.now());
    if (old) old.remove();
    nodes.view.insertBefore(coverageBanner('没刷新成功', ((error && error.message) || String(error)) + ' · 下面还是 ' + at + ' 的数据', ' kept-page'), nodes.view.firstChild);
    nodes.view.classList.remove('is-loading');
    nodes.view.inert = false;
    loadingBar(false);
  }
  function sameAsk(one, two) {
    return one.view === two.view && one.arg === two.arg && one.end === two.end && one.days === two.days && one.rolling === two.rolling &&
      JSON.stringify(one.params) === JSON.stringify(two.params);
  }
  var barTimer = null;
  function loadingBar(on) {
    clearTimeout(barTimer);
    if (!nodes.routeBar) return;
    if (!on) { nodes.routeBar.classList.remove('on'); return; }
    barTimer = setTimeout(function () { if (nodes.routeBar) nodes.routeBar.classList.add('on'); }, 120);
  }
  function place(view, data, ctx) {
    var fresh = document.createDocumentFragment(), holder = h('div'), note = coverage(view, data);
    if (note) fresh.appendChild(note);
    view.draw(holder, data, ctx);
    while (holder.firstChild) fresh.appendChild(holder.firstChild);
    PB.clear(nodes.view).appendChild(fresh);
    nodes.view.classList.remove('is-loading');
    nodes.view.inert = false;
    loadingBar(false);
    PB.charts.flush();
    syncBackTop();
  }
  function showError(error, token) {
    if (token !== renderToken) return;
    var retry = h('button', { class: 'btn', type: 'button' }, '重试');
    retry.addEventListener('click', function () { render({}); });
    PB.clear(nodes.view).appendChild(h('div', { class: 'card' }, ui.empty('没能加载出来', error && error.message ? error.message : String(error), retry)));
    nodes.view.classList.remove('is-loading');
    nodes.view.inert = false;
    loadingBar(false);
    if (window.console) console.error(error);
  }
  // 滚回记着的位置(后退、前进回到看过的记录)。有的块是紧跟着才画出来的(比如用现成数据的走势图), 那一下上面变高,
  // 浏览器为了"眼前的内容不动"会把滚动位置跟着往下挪, 回到的地方就差了一截; 画的途中页面短了一下, 位置也会被截掉一截。
  // 所以这两帧里先不让浏览器挪, 每帧画到屏幕上之前再对一次, 然后照常
  var anchorsOff = 0;
  function restoreScroll(y, token) {
    if (!y || !window.requestAnimationFrame) { window.scrollTo(0, y || 0); return; }
    anchorsOff++;
    document.body.style.overflowAnchor = 'none';
    window.scrollTo(0, y);
    function again() { if (token === renderToken && Math.abs(window.scrollY - y) > 1) window.scrollTo(0, y); }
    window.requestAnimationFrame(function () {
      again();
      window.requestAnimationFrame(function () {
        again();
        if (--anchorsOff === 0) document.body.style.overflowAnchor = '';
      });
    });
  }
  function render(options) {
    var view = PB.views[route.view] || PB.views.board, token = ++renderToken, ctx = context();
    PB.tip.hide();
    ui.closePopover();
    ui.hideCard();
    if (options.top) {
      ui.closeModal();        // 换页了: 之前开着的浮层不再对应当前页面
      if (PB.closeDrawers) PB.closeDrawers();
    }
    drawNav();
    drawRangebar();
    pageTitle = (view.title ? view.title + ' · ' : '') + PB.marketLabel() + '盈亏看板';
    drawTitle();
    nodes.view.classList.add('is-loading');
    loadingBar(true);
    // 新的一页还没到: 还显示着的旧页面点不到, 键盘也进不去(不然等着地址 B 的时候, 还能用 Tab 打开旧地址 A 的备注框)
    nodes.view.inert = true;
    pendingRefresh = false;
    namesLater = false;
    lagging = { at: Date.now(), kind: 'loading' };
    var loaded = false;
    Promise.resolve().then(function () { return view.load(ctx); }).then(function (data) {
      if (token !== renderToken) return;
      loaded = true;
      current = { view: view, data: data, ctx: ctx, route: route.view + '/' + route.arg, at: Date.now() };
      var range = (view.usesRange && rangeOf(data)) || {}, kind = (range.kept || []).length ? 'kept' : (range.failed || []).length ? 'failed' : '';
      lagging = kind ? { at: Date.now(), kind: kind } : null;
      place(view, data, ctx);
      drawRangebar();
      if (options.top) restoreScroll(options.scroll, token);
      schedulePoll();
    }).catch(function (error) {
      if (token !== renderToken) return;
      // 没取到, 页面上正显示着同一页、同样日期的旧数据: 留着
      var keep = !loaded && !!current && current.route === route.view + '/' + route.arg && sameAsk(current.ctx, ctx);
      lagging = loaded ? null : { at: Date.now(), kind: keep && view.usesRange ? 'kept' : 'failed' };
      if (keep) { if (window.console) console.error(error); keepOld(error); return; }
      if (!loaded) current = null;
      showError(error, token);
    });
  }
  function redraw() {
    if (!current || current.route !== route.view + '/' + route.arg) return;
    // 页面整个重画了, 旧页面弹出来的小框(它的按钮已经不在了, 改了也改不到新页面上)一起收起来
    ui.closePopover();
    try { place(current.view, current.data, current.ctx); } catch (error) { showError(error, renderToken); }
  }
  // 名字、标记变了: 页面能自己只重画受影响的那一块(比如排行榜只重画榜单), 就交给它; 不能的话整页原样重画
  function repaint() {
    if (!current || current.route !== route.view + '/' + route.arg) return;
    if (current.view.repaint && current.view.repaint()) return;
    redraw();
  }
  // 正在输入: 焦点在页面里的输入框上, 或者在页面弹出来的小框(轮数 / 数值区间、微差门槛……)里 —— 这些小框挂在页面最外层,
  // 不在 #view 里, 以前没算进来: 一轮结算后页面自动刷新, 正填了一半的数就没了
  function typing() {
    var element = document.activeElement;
    // 正在微差的小框里挑阈值(刚点了"百分比", 焦点在按钮上): 也先不动, 不然正好有一轮结算, 小框就自己关了
    if (element && element.closest && element.closest('.tight-pop')) return true;
    if (!element || !/^(INPUT|TEXTAREA|SELECT)$/.test(element.tagName)) return false;
    return nodes.view.contains(element) || !!(element.closest && element.closest('.popover'));
  }
  // 数据更新后静悄悄地重画; 用户正在输入时先不动
  function softRefresh() {
    if (typing()) { pendingRefresh = true; return; }
    render({});
  }
  function drawTitle() { document.title = (unseen ? '(' + unseen + ') ' : '') + pageTitle; }
  function seen() { if (unseen && !PB.away()) { unseen = 0; drawTitle(); } }
  PB.on('alerted', function () { if (PB.away()) { unseen++; drawTitle(); } });
  window.addEventListener('focus', seen);

  PB.on('status', function (changed) {
    drawBanner();
    drawRangebar(true);
    if (changed && changed.length && PB.data && PB.data.refreshAnomalyBadges) PB.data.refreshAnomalyBadges();
    var view = PB.views[route.view];
    if (!view || !view.usesRange) return;
    // 过了零点: 看的是"今天"的话, 日期已经换成新的一天, 页面也跟着换(不然日期栏写着新的一天, 下面还是昨天的数)
    if (current && current.route === route.view + '/' + route.arg && current.ctx.end !== endDate()) { softRefresh(); return; }
    // 上次没刷新成功, 页面上还是旧的: 隔二十秒自己再试
    if (lagging && lagging.kind === 'kept' && Date.now() - lagging.at > 20000) { softRefresh(); return; }
    if (!changed.length) return;
    var dates = span.rolling && view.usesRolling && !PB.meta.snapshot
      ? [PB.dates.add(PB.today(), -1), PB.today()]
      : PB.dates.list(endDate(), view.singleDay ? 1 : span.days);
    if (changed.some(function (date) { return dates.indexOf(date) >= 0; })) softRefresh();
  });
  // 名字变了(查到了昵称、改了备注名): 原样重画; 正在输入时等焦点离开输入框再画
  var namesLater = false;
  PB.on('names', PB.debounce(function () {
    var view = PB.views[route.view];
    // 只重画受影响那一块的页面(排行榜、研究页等)不会碰到输入框/抽屉, 优先走局部 repaint
    if (current && current.route === route.view + '/' + route.arg && current.view.repaint && current.view.repaint('names')) { namesLater = false; return; }
    if (view && view.ownsRefresh) return;        // 这个视图自己会更新, 不整页重画
    // 正在输入, 或者开着弹窗(多轮交集分析这些): 先不整页重画(后面的页面重画了, 弹窗是打开它的那个按钮也换掉了), 收起再画
    if (typing() || document.querySelector('.modal-back')) { namesLater = true; return; }
    namesLater = false;
    redraw();
  }, 400));
  PB.on('overlay', function () {
    if (pendingRefresh) setTimeout(function () { if (pendingRefresh && !typing()) render({}); }, 300);   // 小框开着时攒下的刷新, 收起来就补上
    if (!namesLater || typing() || document.querySelector('.modal-back')) return;
    namesLater = false;
    repaint();
  });
  // 查到了新的 API 用户标记: 把"API"补到地址后面。标记是一个个陆续查到的, 所以隔一会儿才重画一次
  PB.on('flags', PB.throttle(function () {
    var view = PB.views[route.view];
    if (current && current.route === route.view + '/' + route.arg && current.view.repaint && current.view.repaint('flags')) return;
    if (view && view.ownsRefresh) return;
    if (!typing() && !document.querySelector('.popover') && !document.querySelector('.modal-back')) repaint();
  }, 2000));
  // 看板服务和这个页面都查不了"是不是 API 用户"(predict.fun 拒绝了): 提醒一下可以照引导自己查, 一天最多提醒一次
  PB.on('flagstate', function () {
    if (PB.flagInfo.browser !== 'blocked' || PB.meta.snapshot) return;
    if (Date.now() - PB.store.get('flag-guide-hint', 0) < 24 * 3600000) return;
    PB.store.set('flag-guide-hint', Date.now());
    PB.toast('predict.fun 现在不让自动查"是不是 API 用户"。可以自己查了再导入: 右上角"设置" → "怎么查? 看引导"', '', 12000);
  });
  // 观察列表变了: 观察列表页整页更新; 地址页、单轮页及支持局部重画的视图即时局部更新
  PB.on('watch', function () {
    if (route.view === 'address' || route.view === 'round') { repaint(); return; }
    if (current && current.route === route.view + '/' + route.arg && current.view.repaint && current.view.repaint('watch')) return;
    if (route.view !== 'watch') return;
    setTimeout(function () { if (route.view === 'watch') softRefresh(); }, 60);
  });
  document.addEventListener('focusout', function () {
    if (pendingRefresh) setTimeout(function () { if (pendingRefresh && !typing()) render({}); }, 300);
    else if (namesLater) setTimeout(function () { if (namesLater && !typing()) { namesLater = false; repaint(); } }, 300);
    if (rangebarLater) setTimeout(function () { if (rangebarLater) drawRangebar(true); }, 0);
  });

  // ---------- 定时: 数据状态、实时数据 ----------
  var statusTimer = null, statusBusy = false, statusError = '', liveTimer = null, liveBusy = false, liveDue = 0;
  // 平时 9 秒问一次; 有拉取任务时 4 秒; 每一轮收盘后结果快到的那一分多钟里 3 秒(见 calc.statusWait); 刚才没连上的话两秒半以后就再试
  function pollStatus() {
    clearTimeout(statusTimer);
    if (PB.meta.snapshot || document.hidden) return;
    var busy = ((PB.status.sync && PB.status.sync.jobs) || []).some(function (job) { return job.state === 'queued' || job.state === 'running'; });
    var wait = PB.calc.statusWait(PB.now(), PB.meta.interval, PB.meta.roundOffset, busy, PB.meta.online && PB.calc.awaiting(PB.status.days));
    statusTimer = setTimeout(askStatus, PB.net.shaky() ? Math.min(wait, 2500) : wait);
  }
  // 问完了(成不成都)接着排下一次
  function askStatus() {
    clearTimeout(statusTimer);
    if (PB.meta.snapshot || document.hidden || statusBusy) return;
    statusBusy = true;
    PB.data.refreshStatus().then(function () { statusError = ''; }, function (error) {
      statusError = error && error.cut ? '' : (error && error.message) || String(error);        // 没连上的另外算(PB.net), 这里只记看板报的错
    }).then(function () { statusBusy = false; pollStatus(); });
  }
  function liveWanted() {
    var view = PB.views[route.view];
    return PB.meta.online && ((view && view.wantsLive) || PB.alerts.on());
  }
  var liveAt = 0;
  function schedulePoll() {
    clearTimeout(liveTimer);
    liveDue = 0;
    syncTicker();
    if (!liveWanted() || (document.hidden && !PB.alerts.on())) return;
    var view = PB.views[route.view], wants = !!(view && view.wantsLive), round = PB.liveData && PB.liveData.round;
    var wait = document.hidden ? 6000 : route.view === 'live' ? 3000 : wants ? 5000 : 7000;
    // 看板刚开始取这一轮的成交: 早点再问 —— 取到的头一份里有的算旧的, 之后来的才提醒, 晚问几秒就少提醒几秒里的
    if (PB.liveData && !(round && round.primed)) wait = Math.min(wait, 2000);
    if (Date.now() - liveAt > wait) wait = 150;       // 刚打开页面、刚切到要看实时数据的页面: 马上问一次
    liveDue = Date.now() + wait;
    liveTimer = setTimeout(pollLive, wait);
  }
  function pollLive() {
    clearTimeout(liveTimer);
    liveDue = 0;
    if (liveBusy || !liveWanted() || (document.hidden && !PB.alerts.on())) { schedulePoll(); return; }
    liveBusy = true;
    liveAt = Date.now();
    PB.source.live().then(function (data) { return PB.liveData = data; }, function () { return null; }).then(function (data) {
      // 有没有要提醒的(和正在看哪一页无关), 再给正在看的页面。各干各的: 一边出了错, 另一边照常
      [function () { PB.alerts.read(data); }, function () { PB.emit('live', data); }].forEach(function (work) {
        try { work(); } catch (error) { if (window.console) console.error(error); }
      });
    }).then(function () { liveBusy = false; schedulePoll(); });
  }
  PB.pollLiveNow = function () { pollLive(); };
  PB.on('settings', function () { schedulePoll(); });      // 开了、关了提醒: 该不该问实时数据跟着变

  // 每秒一次: 掐掉等太久的请求、看是不是断线了、提醒里的倒计时。页面切到后台以后, 浏览器会把页面自己的定时器拖慢(最慢一分钟才跑一次),
  // 开着提醒时另外有一个单独线程(js/ticker.js)来喊, 该问看板了也由这里去问
  var ticker = null;
  function syncTicker() {
    var want = started && PB.meta.online && !PB.meta.snapshot && (PB.alerts.on() || (tiesWanted() && tiesBackground()));
    if (want && !ticker && window.Worker) {
      try {
        ticker = new Worker('js/ticker.js');
        ticker.onmessage = function () { if (document.hidden) beat(); };
        ticker.onerror = function () { ticker = null; };
      } catch (error) { ticker = null; }        // 不让建: 后台就只能等浏览器给的一分钟一次
    } else if (!want && ticker) {
      ticker.terminate();
      ticker = null;
    }
  }
  var probed = false;
  function beat() {
    if (!started || PB.meta.snapshot) return;
    var now = Date.now(), shaky = PB.net.shaky();
    PB.net.sweep(now);
    if (shaky && !probed) askStatus();        // 有一个请求没连上: 马上问一次数据状态, 看是断线了还是只有那一个不行
    probed = shaky;
    watchCut(now);
    if (document.hidden) {
      if (liveDue && now >= liveDue) pollLive();
      if (ties.due && now >= ties.due) pollTies();
    }
    PB.alerts.beat();
  }
  setInterval(beat, 1000);

  // ---------- 断线提示 ----------
  // 连不上看板(或者看板一直报错)时, 顶栏底下一直挂着一条红的(跟着顶栏贴在屏幕上方, 往下滚也看得见), 连上了自己收起。
  // 以前断了线页面上什么都不说, 数还是断线前的, 倒计时停在那一刻, 看着跟实时的一样
  var cut = null;      // 挂着的时候: { since: 从什么时候起没有新数据(毫秒), title / age: 写字的两段, height: 那一条多高 }
  function watchCut(now) {
    var look = document.hidden && !cut ? null : PB.net.look(now);
    if (!look && statusError && now - PB.statusAt > 15000 && !document.hidden) look = { since: PB.statusAt, why: statusError, sick: true };
    if (!look) { if (cut) backAgain(now); return; }
    if (!cut) {
      var again = h('button', { class: 'btn small', type: 'button' }, '马上重试');
      again.addEventListener('click', function () {
        again.disabled = true;
        again.textContent = '正在重试…';
        setTimeout(function () { again.disabled = false; again.textContent = '马上重试'; }, 2500);
        PB.net.hurry();                       // 正等着的不等了, 重新问
        setTimeout(pollNow, 50);
      });
      cut = { title: h('strong', { role: 'alert' }), age: h('span', { class: 'cut-age' }) };
      PB.clear(nodes.cut).appendChild(h('div', { class: 'cut-inner' }, cut.title, cut.age, again));
      nodes.cut.classList.remove('hidden');
      nodes.cut.parentNode.classList.add('is-cut');
    }
    var note = PB.calc.cutNote(look, navigator.onLine === false, PB.meta.utcOffset || 0, PB.now()), was = nodes.cut.offsetHeight;
    cut.since = look.since;
    if (cut.title.textContent !== note.title) cut.title.textContent = note.title;
    cut.age.textContent = PB.calc.cutAge((now - look.since) / 1000);
    nodes.cut.title = note.hint;
    if (cut.height !== was || nodes.cut.offsetHeight !== was) { cut.height = nodes.cut.offsetHeight; ui.placeHeads(); }     // 顶栏变高了: 停住的表头跟着往下挪
  }
  function backAgain(now) {
    var lasted = now - cut.since;
    cut = null;
    nodes.cut.classList.add('hidden');
    nodes.cut.parentNode.classList.remove('is-cut');
    PB.clear(nodes.cut);
    ui.placeHeads();
    if (lasted > 15000) PB.toast('又连上看板了, 断了 ' + PB.calc.lasting(lasted / 1000) + ', 正在换上最新的数据');
    pollNow();
    // 断线那会儿没读出来的重新读。还在等的, 断得久了多半等不到了, 也重新要; 断得短的接着等(可能只是看板一时忙)
    if (lagging && lagging.kind === 'kept') softRefresh();
    else if (lagging && (lagging.kind === 'failed' || lasted > 20000)) render({});
  }
  // 数据状态、实时数据、平局都马上问一次
  function pollNow() {
    askStatus();
    if (!liveBusy) pollLive();
    if (!ties.busy) scheduleTies(0);
  }
  ['online', 'offline'].forEach(function (name) { window.addEventListener(name, function () { if (started) pollNow(); }); });

  // ---------- 平局提醒 ----------
  // 看板管的市场新结算的一轮判了平局时提示(默认开着, 设置里能关; 默认只看加密货币的市场, 也可以看全部市场)。连着平局、
  // 几个市场同一时刻收盘的都平, 多半是价格源停了: 红色提示停留久一些, 切到别的窗口时发浏览器通知(允许了的话)。
  // 页头横幅: 最近 1 小时有平局就一直挂着, 点"知道了"收起, 有更晚的平局再出来。只问看板(读它的缓存), 不另外问 predict.fun
  var ties = { timer: null, busy: false, due: 0, seen: null, view: null, toast: null };
  function tiesOn() { return settings.ties !== false; }
  function tieScope() { return settings.tieScope === 'all' ? 'all' : 'crypto'; }
  function tiesWanted() { return started && PB.meta.online && !PB.meta.snapshot && tiesOn(); }
  // 看板管的加密货币市场的币种("BTC / ETH / BNB"); 一个都没管是空的
  function cryptoNames() {
    var names = [];
    (PB.meta.markets || []).forEach(function (market) {
      var name = market.name || market.symbol;
      if (market.group === 'crypto' && name && names.indexOf(name) < 0) names.push(name);
    });
    return names.join(' / ');
  }
  function tieScopeText() {
    if (!severalMarkets()) return '';
    return tieScope() === 'all' || !cryptoNames() ? '看板管的全部市场' : cryptoNames() + ' 的市场';
  }
  function tiesBackground() { return PB.canNotify(); }
  function scheduleTies(wait) {
    clearTimeout(ties.timer);
    ties.due = 0;
    syncTicker();
    if (!tiesWanted() || (document.hidden && !tiesBackground())) return;
    if (wait == null) wait = PB.calc.tieWait(PB.now());
    ties.due = Date.now() + wait;
    ties.timer = setTimeout(pollTies, wait);
  }
  function pollTies() {
    clearTimeout(ties.timer);
    ties.due = 0;
    if (ties.busy || !tiesWanted() || (document.hidden && !tiesBackground())) { scheduleTies(); return; }
    ties.busy = true;
    PB.source.ties(2).then(function (reply) {
      if (!tiesWanted()) return;
      var now = PB.now(), view = PB.calc.tieView(reply, tieScope(), now);
      var first = !ties.seen;           // 刚打开页面(或者刚换了看哪些市场): 之前的平局不算新的, 横幅里看得到
      var fresh = first ? [] : PB.calc.freshTies(view, ties.seen, now);
      if (first) ties.seen = {};
      view.markets.forEach(function (market) { market.ties.forEach(function (tie) { ties.seen[tie.series + ':' + tie.start] = true; }); });
      ties.view = view;
      if (fresh.length) alertTies(view, fresh);
      drawBanner();
    }).catch(function () { /* 看板暂时连不上: 下次再问 */ }).then(function () { ties.busy = false; scheduleTies(); });
  }
  PB.pollTiesNow = function () { if (!ties.busy) scheduleTies(0); };
  function alertTies(view, fresh) {
    var alert = PB.calc.tieAlert(view, fresh);
    if (!alert) return;
    // 平局的提示只留最新的一条(连着几轮平局时不一条条摞起来挡住页面)
    if (ties.toast && ties.toast.isConnected) ties.toast.remove();
    ties.toast = PB.toast(alert.text, alert.bad ? 'bad' : '', alert.bad ? 20000 : 10000);
    // 没在看这个窗口时发一条系统通知; 开着几个标签页时 tag 一样, 只留一条
    var last = fresh[fresh.length - 1];
    PB.notify(alert.title, alert.text, 'predict-tie-' + last.series + '-' + last.start);
  }
  // 换了看不看、看哪些市场: 重新记一遍, 不把早先的平局当成新的
  function restartTies() {
    ties.seen = null;
    ties.view = null;
    scheduleTies(0);
    drawBanner();
  }
  PB.setTieAlerts = function (on) {
    saveSettings({ ties: !!on });
    if (on) PB.askNotify();
    restartTies();
    PB.toast(on ? '已开启平局提醒: ' + (tieScopeText() ? tieScopeText() + '里' : '') + '新结算的一轮判了平局时会提示' : '已关闭平局提醒');
    PB.emit('settings');
  };
  PB.setTieScope = function (scope) {
    saveSettings({ tieScope: scope === 'all' ? 'all' : 'crypto' });
    restartTies();
    PB.emit('settings');
  };
  // 页头横幅(drawBanner 里放): 最近 1 小时(按收盘时间)有平局就挂着; 点"知道了"收起, 收盘更晚的平局出来了再挂
  function tieBanner() {
    var view = ties.view, calc = PB.calc;
    if (!tiesWanted() || !view || !view.recent.length) return null;
    var newest = view.recent[0].end;
    if (PB.store.get('tie-dismissed', 0) >= newest) return null;
    var bad = view.alarm === 'outage', lines = [];
    view.markets.forEach(function (market) {
      var mine = view.recent.filter(function (tie) { return tie.series === market.series; });
      if (!mine.length) return;
      lines.push(market.label + ' ' + mine.length + ' 轮' + (market.run >= 2 ? '(最多连着 ' + market.run + ' 轮)' : '') + ', 最近一轮 ' + calc.tieSpan(mine[0]));
    });
    var together = view.together[0];
    var text = lines.join('; ') + '。' +
      (together ? together.labels.join('、') + ' ' + PB.fmt.clock(together.end, PB.meta.utcOffset || 0) + ' 收盘的那一轮都是平局。' : '') +
      (bad ? (view.ongoing ? '最近结算的一轮还是平局, 先别下单。' : '最近结算的一轮已经正常了。') : '') + '平局时两边每份各兑 0.5。';
    var log = h('button', { class: 'btn small', type: 'button', title: '各个市场最近几天每天几轮平局, 和平局的是哪几轮' }, '看平局记录');
    log.addEventListener('click', function () { PB.openTieLog(); });
    var done = h('button', { class: 'btn small', type: 'button', title: '收起这条; 有更晚的平局时再出来' }, '知道了');
    done.addEventListener('click', function () { PB.store.set('tie-dismissed', newest); drawBanner(); });
    var notify = null;
    if (window.Notification && Notification.permission === 'default') {
      notify = h('button', { class: 'btn small', type: 'button', title: '浏览器会问要不要允许通知; 允许了以后, 这个页面开着、切到别的窗口时也能收到平局提醒' }, '切到别的窗口也提醒我');
      notify.addEventListener('click', function () { PB.askNotify().then(function () { scheduleTies(); drawBanner(); }); });
    }
    // 不设 role: 横幅隔几秒就重画, 读屏软件会一遍遍念; 新的平局右下角的提示会念
    return h('div', { class: 'banner tie-note' + (bad ? ' bad' : '') },
      h('strong', null, bad ? '可能是价格源断了: 连着平局' : '最近 1 小时有平局'), h('span', null, text), log, notify, done);
  }

  // 平局记录: 各个市场最近几天(或者过去 24 小时)每天几轮平局, 和平局的是哪几轮(点开看那一轮)。离线的看板也能看(读的是缓存里有的)
  var TIE_LOG_DAYS = [{ value: '24h', label: '近 24H', title: '过去 24 小时里收盘的轮次, 跨着零点也不截断' }, { value: 2, label: '今天和昨天' },
    { value: 7, label: '近 7 天' }, { value: 30, label: '近 30 天' }];
  // 上次选的: 近 24H 另外记(tie-log-24h), 天数还是记在原来的地方 —— 换回以前的版本时, 那里只认得天数
  function keepTieLog(value) {
    PB.store.set('tie-log-24h', value === '24h');
    if (value !== '24h') PB.store.set('tie-log-days', value);
  }
  // days / startScope: 从别处点进来时指定先看最近几天('24h' 是过去 24 小时)、哪些市场('all' / 'crypto'); 只管这一次, 不改记着的
  PB.openTieLog = function (days, startScope) {
    var calc = PB.calc, count = days || (PB.store.get('tie-log-24h', false) ? '24h' : PB.store.get('tie-log-days', 7)), token = 0, lastReply = null, tgRefreshed = false;
    // 看哪些市场: 只管这个窗口(记着上次的), 不动平局提醒的范围(那个在"设置"里); 没选过的先跟提醒的一样
    var picked = startScope || PB.store.get('tie-log-scope', ''), scope = picked === 'all' || picked === 'crypto' ? picked : tieScope();
    // 指定的天数不在这几档里的, 多放一档: 看得出正在看的是最近几天, 换了还能换回来
    var ranges = TIE_LOG_DAYS.some(function (item) { return item.value === count; }) ? TIE_LOG_DAYS
      : [{ value: count, label: count === 1 ? '今天' : '近 ' + count + ' 天' }].concat(TIE_LOG_DAYS);
    var body = h('div', { class: 'tie-log' });
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    close.addEventListener('click', function () { ui.closeModal(); });
    ui.modal('平局记录', body, [close], 'table');
    function load() {
      var mine = ++token;
      PB.clear(body).appendChild(h('p', { class: 'note' }, '正在读…'));
      var hours = count === '24h' ? 24 : 0;
      PB.source.ties(hours ? 0 : count, hours).then(function (reply) { if (mine === token && body.isConnected) { lastReply = reply; draw(reply); } }, function (error) {
        if (mine !== token || !body.isConnected) return;
        PB.clear(body).appendChild(ui.empty('平局记录没读出来', (error && error.message) || String(error)));
      });
    }
    function draw(reply) {
      var view = calc.tieView(reply, scope, PB.now()), daysList = calc.tieDays(view), rows = calc.tieRows(view);
      var hours = reply.hours || 0;        // 过去几小时的: 头一天和最后一天都只有一部分, 不说"最多的一天", 也不提哪天没有
      PB.clear(body);
      var bar = h('div', { class: 'row tie-log-bar' }, ui.seg(ranges, count, function (value) { count = value; keepTieLog(value); load(); }, '看几天'));
      if (severalMarkets() && cryptoNames()) {
        var which = ui.seg([{ value: 'crypto', label: cryptoNames() + ' 的市场' }, { value: 'all', label: '全部市场' }], scope,
          function (value) { scope = value; PB.store.set('tie-log-scope', value); if (lastReply) draw(lastReply); else load(); }, '看哪些市场');
        which.title = '只管这里看哪些市场; 平局提醒看哪些市场在"设置"里改';
        bar.appendChild(which);
      }
      if (PB.meta.online) {
        bar.appendChild(h('span', { class: 'spacer' }));
        var tgSlot = h('span', { class: 'tg-chip-slot' });
        bar.appendChild(tgSlot);
        function paintTgChip(tg) {
          PB.clear(tgSlot);
          if (!tg || !tg.configured) return;
          tgSlot.appendChild(h('span', { class: 'chip ' + (tg.lastError ? 'bad' : tg.enabled ? 'ok' : ''),
            title: tg.lastError ? '最近发送失败: ' + tg.lastError : '服务端 Telegram 平局提醒(可在右上角"设置"里管理或发测试消息)' },
            h('span', { class: 'dot' }), tg.enabled ? 'TG 提醒已开启' : 'TG 提醒已暂停'));
        }
        paintTgChip(PB.meta.telegram);
        if (!tgRefreshed) {
          tgRefreshed = true;
          PB.source.telegram().then(function (fresh) {
            PB.meta.telegram = fresh;
            if (tgSlot.isConnected) paintTgChip(fresh);
          }, function () {});
        }
      }
      body.appendChild(bar);
      var total = daysList.reduce(function (sum, day) { return sum + day.ties; }, 0);
      var settled = daysList.reduce(function (sum, day) { return sum + day.settled; }, 0);
      var worst = daysList.reduce(function (best, day) { return !best || day.ties > best.ties ? day : best; }, null);
      var where = severalMarkets() ? (scope === 'all' || !cryptoNames() ? '看板管的全部市场' : cryptoNames() + ' 的市场') : PB.marketLabel();
      body.appendChild(h('p', { class: 'tie-log-sum' }, total
        ? (hours ? '过去 ' + hours + ' 小时' : ranges.filter(function (item) { return item.value === count; })[0].label) + ' ' + where + '一共 ' + PB.fmt.int(total) + ' 轮平局(结算了 ' +
          PB.fmt.int(settled) + ' 轮, 占 ' + PB.fmt.part(total / Math.max(1, settled), 2) + ')' + (!hours && worst && worst.ties ? '; 最多的一天是 ' + worst.date + ', ' + PB.fmt.int(worst.ties) + ' 轮' : '') + '。'
        : (hours ? '过去 ' + hours + ' 小时 ' : '这几天 ') + where + '没有平局' + (settled ? '(结算了 ' + PB.fmt.int(settled) + ' 轮)' : '(缓存里还没有结算了的轮次)') + '。'));
      body.appendChild(h('p', { class: 'note' }, '平局: 收盘价和开盘价一样, 两边每份各兑 0.5。正常行情里很少; 连着几轮平局、几个市场同一时刻收盘的都平, 多半是价格源停了。只算看板缓存里有的轮次。'));
      if (!total) return;
      body.appendChild(h('h3', null, '每天几轮' + (hours ? '(只数这 ' + hours + ' 小时里的)' : '')));
      body.appendChild(ui.table({
        columns: [
          { key: 'date', title: '日期', align: 'left', cls: 'nowrap', cell: function (day) { return day.date; } },
          { key: 'ties', title: '平局', cell: function (day) { return day.ties ? PB.fmt.int(day.ties) + ' 轮' : '–'; } },
          { key: 'settled', title: '结算了', tip: '看板缓存里这一天结算了几轮(平局只能从这些里面数)', cell: function (day) { return day.settled ? PB.fmt.int(day.settled) + ' 轮' : '–'; } },
          { key: 'share', title: '占结算的', tip: '平局的轮数 ÷ 这一天结算了的轮数', cell: function (day) { return day.ties && day.settled ? PB.fmt.part(day.ties / day.settled, 2) : '–'; } },
          { key: 'markets', title: '哪些市场', align: 'left', cls: 'tie-markets', cell: function (day) {
            if (!day.markets.length) return '–';
            // 一个市场的"名字 轮数"不拆开换行, 只在市场之间换行
            var cell = h('span');
            day.markets.forEach(function (item, index) {
              if (index) cell.appendChild(document.createTextNode('、'));
              cell.appendChild(h('span', { class: 'nowrap' }, item.label + ' ' + item.ties));
            });
            return cell;
          } }
        ],
        rows: daysList.filter(function (day) { return day.settled > 0; }).reverse(),
        rowClass: function (day) { return day.ties ? '' : 'dim'; }
      }));
      // 缓存里一轮都没有的日子(没拉过, 或者已经清掉了)不一行行列出来
      var blank = hours ? 0 : daysList.filter(function (day) { return !day.settled; }).length;
      if (blank) body.appendChild(h('p', { class: 'note' }, '另外 ' + blank + ' 天看板缓存里没有结算了的轮次(没拉过, 或者已经清掉了), 没列出来。'));
      body.appendChild(h('h3', null, '平局的是哪几轮' + (rows.length > 300 ? '(最近 300 轮)' : '')));
      body.appendChild(ui.table({
        columns: [
          { key: 'when', title: '时间', align: 'left', cls: 'nowrap', cell: function (row) {
            var link = h('a', { class: 'link', href: PB.marketHref(row.tie.series, '/round/' + row.tie.start), title: '看这一轮全部地址的盈亏' }, calc.tieSpan(row.tie, true));
            link.addEventListener('click', function () { ui.closeModal(); });
            return link;
          } },
          { key: 'market', title: '市场', align: 'left', cls: 'nowrap', cell: function (row) { return row.tie.label; } },
          { key: 'price', title: '起止价', align: 'left', cls: 'nowrap', cell: function (row) {
            var tie = row.tie;
            if (tie.startPrice == null || tie.endPrice == null) return '–';
            return tie.startPrice === tie.endPrice ? calc.tiePrice(tie.startPrice) + '(没变)' : calc.tiePrice(tie.startPrice) + ' → ' + calc.tiePrice(tie.endPrice);
          } },
          { key: 'run', title: '连着', tip: '这个市场连着几轮都是平局(这一轮在里面)', cell: function (row) { return row.run > 1 ? row.run + ' 轮' : '–'; } },
          { key: 'with', title: '同一时刻也平的', align: 'left', cls: 'tie-markets', cell: function (row) { return row.with.join('、') || '–'; } }
        ],
        rows: rows.slice(0, 300)
      }));
    }
    load();
  };

  // ---------- 快捷键说明 ----------
  PB.openShortcuts = function () {
    var navs = visibleNav();
    var navList = navs.map(function (item, idx) { return (idx + 1) + ' ' + item.label; }).join(' · ');
    function row(keys, title, detail) {
      return h('div', { class: 'kbd-row' },
        h('div', { class: 'kbd-keys' }, keys.map(function (k) { return h('kbd', null, k); })),
        h('div', { class: 'kbd-desc' }, h('strong', null, title), detail ? ' — ' + detail : ''));
    }
    var body = h('div', null,
      h('div', { class: 'kbd-grid' },
        row(['/', 'Ctrl+K'], '全站搜索与快速跳转', '支持搜地址、输 eth15/黄金 切市场、输 14:35 跳轮次、贴 2 个地址直达集群对比、输 > 切页面'),
        navs.length ? row(['1', '…', String(navs.length)], '切换主页面', navList) : null,
        row(['←', '→'], '切日期 / 切轮次', '榜单、复盘、地址页切上一天 / 下一天；单轮复盘页切上一轮 / 下一轮'),
        row(['↑', '↓'], '在列表或格子间移动', '搜索候选列表上下选择，或在热力图、轮次地图的格子间移动'),
        row(['Esc'], '关闭或清空', '关闭弹窗；搜索框内依次收起候选、清空输入、退出焦点'),
        row(['?'], '快捷键说明', '随时打开或查看本页')),
      h('p', { class: 'note', style: { 'margin-top': '10px' } }, '在输入框内打字或弹窗打开时，单键页面快捷键会自动暂停，避免误触。'));
    var closeBtn = h('button', { class: 'btn primary', type: 'button' }, '知道了');
    closeBtn.addEventListener('click', ui.closeModal);
    ui.modal('键盘快捷键', body, closeBtn);
  };

  // 快捷键: / 或 Ctrl+K 全站搜索与快速跳转, ? 看快捷键, 1-9 切页, ← → 换日期或单轮复盘换轮次
  document.addEventListener('keydown', function (event) {
    if (started && !event.defaultPrevented && (event.metaKey || event.ctrlKey) && !event.altKey && (event.key === 'k' || event.key === 'K')) {
      if (document.querySelector('.modal-back, .res-drawer-backdrop')) return;
      event.preventDefault();
      nodes.search.focus();
      nodes.search.select();
      return;
    }
    if (!started || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
    var target = event.target;
    if (target && /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName)) return;
    if (target && target.isContentEditable) return;
    if (document.querySelector('.modal-back, .res-drawer-backdrop')) return;
    if (event.key === '/') { event.preventDefault(); nodes.search.focus(); return; }
    if (event.key === '?') { event.preventDefault(); PB.openShortcuts(); return; }
    if (!event.shiftKey && /^[1-9]$/.test(event.key)) {
      var navs = visibleNav(), picked = navs[Number(event.key) - 1];
      if (picked) {
        event.preventDefault();
        var query = paramsQuery(lastParams[picked.view]);
        PB.go('/' + picked.view + (query.length ? '?' + query.join('&') : ''));
      }
      return;
    }
    if (route.view === 'round' && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) {
      var curStart = parseInt(route.arg, 10), step = (PB.meta && PB.meta.interval) || 300;
      if (curStart > 0 && step > 0) {
        var nextStart = curStart + (event.key === 'ArrowLeft' ? -step : step);
        if (nextStart > 0) { event.preventDefault(); PB.go('/round/' + nextStart); }
      }
      return;
    }
    var view = PB.views[route.view];
    if (!view || !view.usesRange || (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight')) return;
    var known = (PB.status.days || []).map(function (info) { return info.date; });
    var latest = PB.meta.snapshot && known.length ? known[known.length - 1] : PB.today();
    var next = PB.dates.add(endDate(), event.key === 'ArrowLeft' ? -1 : 1);
    if (next > latest || (PB.meta.snapshot && known.length && next < known[0])) return;
    PB.setSpan({ end: next });
  });

  document.addEventListener('visibilitychange', function () {
    if (!started || !PB.meta) return;
    if (!liveBusy) schedulePoll();                               // 切走了换成后台的间隔, 切回来换回平时的
    if (document.hidden) return;
    seen();
    askStatus();
    if (!ties.busy) scheduleTies(300);                           // 切回来时马上看一眼有没有新的平局
  });
  // 开着几个标签页: 别的标签页改了设置, 这一页也跟着换
  window.addEventListener('storage', function (event) {
    if (!started) return;
    if (event.key === 'predict-board.alerts') { PB.alerts.reload(); return; }
    if (event.key !== 'predict-board.settings') return;
    var was = tiesOn() + tieScope();
    Object.assign(settings, PB.store.get('settings', {}));
    showLook();
    if (was !== tiesOn() + tieScope()) restartTies();
    PB.emit('settings');
  });

  // ---------- 启动 ----------
  applyLook();
  PB.data.init().then(function () {
    buildShell();
    var parsed = parseHash(window.location.hash);
    setRoute(parsed, true);
    span = { end: parsed.end && parsed.end < PB.today() ? parsed.end : null, days: parsed.days, rolling: parsed.rolling || null };
    tagEntry();
    if (PB.meta.snapshot) {     // 快照: 默认停在快照里最后一天
      span.rolling = null;
      var days = (PB.status.days || []).map(function (info) { return info.date; });
      if (days.length && (!span.end || days.indexOf(span.end) < 0)) span.end = days[days.length - 1] < PB.today() ? days[days.length - 1] : null;
      if (span.days > days.length) span.days = 1;
    }
    lastHash = window.location.hash;
    started = true;
    settleLayers();               // 开着弹窗时刷新的: 弹窗没了, 垫的那条浏览记录也退掉
    drawBanner();
    render({});
    pollStatus();
    scheduleTies(0);
    if (PB.marketMissing) PB.toast('看板没有管 ' + PB.marketMissing + ' 这个市场, 现在看的是 ' + PB.marketLabel(), 'bad', 8000);
    // 观察列表、备注名、昵称、API 用户标记: 页面画出来以后在后台读, 读到了各自补上(慢的不拖着整个页面)
    PB.data.loadRest().then(function () {
      // 备注名没读出来: 过几秒再读一次; 还是不行才说(显示的是平台昵称, 改名字照常能存, 存上以后就都回来了)
      if (!PB.remarks.failed) return;
      setTimeout(function () {
        PB.remarks.reload().catch(function () {
          if (PB.remarks.failed) PB.toast('备注名没读出来(' + PB.remarks.failed + '), 现在显示的是平台昵称; 刷新页面会再读一次', 'bad', 10000);
        });
      }, 4000);
    });
  }).catch(function (error) {
    var app = PB.clear(document.getElementById('app'));
    var again = h('button', { class: 'btn primary', type: 'button' }, '重新打开');
    again.addEventListener('click', function () { window.location.reload(); });
    app.appendChild(h('div', { class: 'shell' }, h('div', { class: 'card' },
      ui.empty('看板没能启动', ((error && error.message) || String(error)) + ' · 看板服务刚重启的话, 过几秒再打开就好', again))));
    if (window.console) console.error(error);
  });
})();
