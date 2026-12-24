// 资金流向图: 一个地址和它的对手之间, 钱往哪边走。
// 中间是这个地址("它"); 付钱给它的(它卖给对方)摆在左边, 收它钱的(它从对方买)摆在右边。线越粗成交额越大, 颜色是它对这个对手
// 是赢(绿)是输(红), 没输赢或者还没结算的是灰的。点一个对手旁边的"+"再展开它的对手方(往外多一层, 像链上的资金追踪图);
// 下面是事件时间轴(从晚到早), 点卡片高亮那条线, 点线也会找到卡片。拖动平移, 按住 Ctrl(Mac 上 ⌘)滚轮缩放, 两指捏合缩放;
// 右上角 − + 适合宽度 全图; 可以铺满整个窗口、导出成图片。
// 数据(建图、折叠、摆位置、时间轴的先后)都在 data.js 的 calc.flow* 里, 这里只管画和操作。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, s = PB.s, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  var flow = PB.flow = {};
  var serial = 0;
  var MORE = 12;                         // 点"其余 N 个"再多画几个
  var LIMITS = [6, 12, 24, 48];          // 每边先画几个
  var MIN_ZOOM = 0.2, MAX_ZOOM = 2.5, STEP = 1.25;
  var WIDE = { width: 176, height: 46, focusWidth: 204, focusHeight: 62, gap: 16, blockGap: 30, column: 420 };
  // 手机: 方框窄、列挨得近, 整张图缩到屏幕宽时字还看得清; 线上只写金额(输赢看颜色, 点一下看详情)
  var NARROW = { width: 118, height: 42, focusWidth: 132, focusHeight: 54, gap: 12, blockGap: 22, column: 220 };
  var PAD = 36;                          // "全图"时四周留的空
  var TOP = 34;                          // 上面再多留一点: 右上角有缩放按钮
  // 画布的高: 对手少的时候矮一些(不空着一大片); 最高: 宽屏按窗口的高(480 ~ 760), 手机 440
  var STAGE = { narrow: 440, least: 300, low: 480, high: 760 };
  function stageMost(narrow) { return narrow ? STAGE.narrow : clamp((window.innerHeight || 900) - 220, STAGE.low, STAGE.high); }
  var EXPORT_KEEP = ['fill', 'fill-opacity', 'stroke', 'stroke-width', 'stroke-opacity', 'stroke-dasharray', 'stroke-linecap', 'stroke-linejoin',
    'opacity', 'font-family', 'font-size', 'font-weight', 'paint-order', 'visibility'];

  // 最近建的几张图(弹窗里的): 查到了昵称、改了备注名时重画, 方框上的名字跟着变。最多记 8 张, 早的不管了(免得越积越多)
  var alive = [];
  PB.on('names', PB.debounce(function () { alive.forEach(function (view) { view.refresh(); }); }, 200));
  function label(address) { return (address && PB.nameOf(address)) || fmt.short(address || ''); }
  // 方框里放得下的字: 汉字算 1 个字宽, 别的算半个多一点; 放不下的截掉加"…"
  function fit(text, room) {
    var used = 0, out = '', chars = Array.from(String(text || ''));
    for (var i = 0; i < chars.length; i++) {
      var step = chars[i].charCodeAt(0) > 0x2e80 ? 1 : 0.58;
      if (used + step > room) return out + '…';
      used += step;
      out += chars[i];
    }
    return out;
  }
  function money(micro) { return fmt.compact(micro) + ' U'; }
  function tone(value) { return value > 0 ? 'gain' : value < 0 ? 'loss' : 'flat'; }
  function clamp(value, low, high) { return Math.max(low, Math.min(high, value)); }
  // 三次贝塞尔曲线上的一点
  function bezier(p, t) {
    var u = 1 - t;
    return { x: u * u * u * p[0] + 3 * u * u * t * p[2] + 3 * u * t * t * p[4] + t * t * t * p[6],
      y: u * u * u * p[1] + 3 * u * u * t * p[3] + 3 * u * t * t * p[5] + t * t * t * p[7] };
  }

  // 图例里写的时区: 看板时区的名字和那一刻的 UTC 偏移(比如 "Asia/Shanghai(UTC+8)"); 本来就是 UTC±几 的只写偏移
  flow.zone = function (seconds) {
    var name = (PB.meta && PB.meta.timezone) || 'UTC', offset = PB.offsetAt(seconds, (PB.meta && PB.meta.utcOffset) || 0);
    var sign = offset < 0 ? '-' : '+', size = Math.abs(offset), hours = Math.floor(size / 3600), minutes = Math.round((size % 3600) / 60);
    var text = 'UTC' + (size ? sign + hours + (minutes ? ':' + PB.pad(minutes) : '') : '');
    return /^utc/i.test(name) ? text : name + '(' + text + ')';
  };

  // ---------- 一轮的成交时间线: 每个对手一行, 横轴是这一轮从开盘前到收盘, 一根条从和它的第一笔到最后一笔 ----------
  // 第一笔早的在上面; 条的颜色是它对这个对手赢(绿)还是输(红)(没结算的灰), 粗细是成交额; 右边写金额和输赢。鼠标停上去看详情。
  // options: { rows(同流向图的行, first / last 是 Unix 秒), focus 它自己的地址(自成交那一行不画), start 这一轮开始的 Unix 秒, interval 一轮几秒,
  //   clock(seconds) 一个时刻写成几点几分几秒, live 还没结算(写若涨 / 若跌), limit 最多列几个(默认 40, 多的按成交额挑) }
  // 返回 { root, update(rows) }
  var TIMELINE_LIMIT = 40;
  function sinceOpen(seconds) { return seconds < 0 ? '开盘前 ' + fmt.beforeOpen(-seconds) : Math.floor(seconds / 60) + ':' + PB.pad(Math.floor(seconds % 60)); }
  flow.timeline = function (options) {
    var root = h('div', { class: 'timeline' }), interval = options.interval || 300;
    function draw(rows) {
      PB.clear(root);
      var me = String(options.focus || '').toLowerCase();
      var all = rows.filter(function (row) { return (row.buy || 0) + (row.sell || 0) > 0 && row.first != null && String(row.address).toLowerCase() !== me; });
      var self = rows.some(function (row) { return me && String(row.address).toLowerCase() === me; });
      if (!all.length) { root.appendChild(h('p', { class: 'note' }, '没有成交。')); return; }
      var limit = options.limit || TIMELINE_LIMIT, picked = all;
      if (all.length > limit) picked = all.slice().sort(function (a, b) { return (b.buy + b.sell) - (a.buy + a.sell); }).slice(0, limit);
      picked = picked.slice().sort(function (a, b) { return a.first - b.first || (b.buy + b.sell) - (a.buy + a.sell); });
      var start = options.start, early = Infinity, late = -Infinity, top = 1;
      for (var i = 0; i < picked.length; i++) {
        var row = picked[i], e = row.first - start, l = (row.last == null ? row.first : row.last) - start, amt = row.buy + row.sell;
        if (e < early) early = e;
        if (l > late) late = l;
        if (amt > top) top = amt;
      }
      var low = Math.min(0, early), high = Math.max(interval, late), span = Math.max(1, high - low);
      low -= span * 0.02;
      high += span * 0.02;
      span = high - low;
      function at(seconds) { return ((seconds - low) / span * 100).toFixed(2) + '%'; }
      var preOpen = all.filter(function (row) { return row.first < start; }).length, lastMinute = all.filter(function (row) { return row.last != null && row.last >= start + interval - 60; }).length;
      root.appendChild(h('p', { class: 'note' }, fmt.int(all.length) + ' 个对手(按和它第一笔成交的先后排' + (all.length > picked.length ? ', 列了成交额最大的 ' + picked.length + ' 个' : '') + ') · ' +
        '开盘前就成交的 ' + fmt.int(preOpen) + ' 个 · 收盘前最后一分钟还在成交的 ' + fmt.int(lastMinute) + ' 个' + (self ? ' · 自成交没画' : '')));
      // 刻度: 开盘、收盘, 中间每分钟(太长就隔几分钟); 开盘前那一段也标出来
      var step = span > 1200 ? 300 : span > 600 ? 120 : 60, ticks = [];
      for (var t = Math.ceil(low / step) * step; t <= high; t += step) ticks.push(t);
      if (ticks.indexOf(interval) < 0) ticks.push(interval);
      var axis = h('div', { class: 'tl-row tl-axis', 'aria-hidden': 'true' }, h('span', { class: 'tl-name' }),
        h('span', { class: 'tl-track' }, ticks.map(function (tick) {
          var mark = h('span', { class: 'tl-tick' + (tick === 0 ? ' open' : tick === interval ? ' close' : '') }, tick === 0 ? '开盘' : tick === interval ? '收盘' : sinceOpen(tick));
          mark.style.left = at(tick);
          return mark;
        })), h('span', { class: 'tl-figure' }));
      root.appendChild(axis);
      picked.forEach(function (row) {
        var first = row.first - start, last = (row.last == null ? row.first : row.last) - start, amount = row.buy + row.sell;
        var kind = row.edge == null ? 'flat' : tone(row.edge);
        var bar = h('i', { class: 'tl-bar ' + kind });
        bar.style.left = at(first);
        bar.style.width = 'calc(' + ((last - first) / span * 100).toFixed(2) + '% + 4px)';
        bar.style.height = (3 + 9 * Math.sqrt(amount / top)).toFixed(1) + 'px';
        var open = h('i', { class: 'tl-guide' }), close = h('i', { class: 'tl-guide close' });
        open.style.left = at(0);
        close.style.left = at(interval);
        var pnl = row.edge != null ? fmt.compact(row.edge, true) : row.ifUp != null ? '若涨 ' + fmt.compact(row.ifUp, true) + ' / 若跌 ' + fmt.compact(row.ifDown, true) : '';
        var line = h('div', { class: 'tl-row', tabindex: '0' },
          h('span', { class: 'tl-name', title: row.address }, label(row.address)),
          h('span', { class: 'tl-track' }, open, close, bar),
          h('span', { class: 'tl-figure' }, money(amount), ' ', h('b', { class: row.edge == null ? 'muted' : tone(row.edge) === 'flat' ? 'muted' : tone(row.edge) }, pnl)));
        PB.hint(line, function () {
          var list = [{ label: '成交时间', value: fmt.openSpan(first, last, sinceOpen) + (options.clock ? '(' + options.clock(row.first) + (last !== first ? '–' + options.clock(row.first - first + last) : '') + ')' : '') }];
          if (row.buy) list.push({ label: '它买入', value: money(row.buy) });
          if (row.sell) list.push({ label: '它卖出', value: money(row.sell) });
          list.push({ label: '笔数', value: fmt.int(row.fills) + ' 笔 · 它吃单 ' + fmt.pct(amount ? row.taker / amount : null, 0) });
          if (row.edge != null) list.push({ label: '它的输赢', value: fmt.signed(row.edge), tone: tone(row.edge) === 'flat' ? '' : tone(row.edge) });
          else if (row.ifUp != null) { list.push({ label: '若 Up 赢', value: fmt.signed(row.ifUp) }); list.push({ label: '若 Down 赢', value: fmt.signed(row.ifDown) }); }
          return { head: label(row.address), rows: list };
        });
        root.appendChild(line);
      });
      root.appendChild(ui.legend([{ cls: 'bg-gain', label: options.live ? '它赢(已结算)' : '它赢' }, { cls: 'bg-loss', label: options.live ? '它输(已结算)' : '它输' },
        { cls: 'bg-flat', label: options.live ? '还没结算 / 没输赢' : '没输赢' }]));
      root.appendChild(h('p', { class: 'note' }, '一根条从它和这个对手的第一笔成交画到最后一笔, 越粗成交额越大; 竖线是开盘和收盘, 开盘线左边的是开盘以前就成交了的(早早挂着的单被吃了)。'));
    }
    draw(options.rows || []);
    return { root: root, update: function (rows) { draw(rows || []); } };
  };

  // options: {
  //   focus 中间的地址, rows 它的对手(一行的样子见 data.js 的 calc.flowGraph),
  //   when(first, last) 成交时间写成字(标签和时间轴用), zone 时区的说明(比如 "UTC+8"),
  //   kindOf(address) 对手像哪类交易者(写在方框里, 没有就不写), live 是不是还没结算的(实时监控: 输赢写"若涨 / 若跌"),
  //   expand(address, progress) 拉一个对手的对手方, 返回 Promise(行); 没有就不能展开。progress(text) 报进度
  //   heavy(address) 展开它要拉很久的话返回一句提醒(要再点一次才拉), 不然 null,
  //   peer(address) 看它俩逐轮的往来(只对和中间那个地址直接相连的), center(address) 换成以它为中心, open(address) 打开地址页,
  //   title 图的名字(导出用), file 导出的文件名(不带扩展名), note 图例下面再写一句,
  //   names: false 名字变了不用它自己重画(页面自己会重画的, 比如对手方页) }
  // 返回 { root, update(rows, note) 中间那个地址的对手换了(展开过的留着; note: 换掉上面那句的补充说明, 比如只画了筛出来的),
  //   refresh() 名字这些变了重画 }
  flow.create = function (options) {
    var id = 'flow' + (++serial), focus = options.focus, focusKey = String(focus).toLowerCase();
    var narrow = PB.narrow(), size = narrow ? NARROW : WIDE;
    var state = {
      layers: [{ owner: focus, rows: options.rows || [] }], limits: {}, limit: narrow ? 8 : calc.FLOW_LIMIT, rank: 'usd',
      selected: null,             // { type: 'node' | 'edge', key }
      // moved: 自己拖过、缩放过(之后图变了也不动它); 没动过时按 fit 放: 'first' 先看全貌(太大就按宽度), 'all' 全图, 'width' 适合宽度
      view: { k: 1, x: 0, y: 0 }, moved: false, fit: 'first', max: false,
      loading: {},                // 正在展开的: 小写地址 -> 进度
      failed: {},                 // 上次没展开成的: 小写地址 -> 原因(详情里一直写着, 再点一次重试)
      confirm: null               // 展开它要拉很久: 等着再点一次的地址
    };
    var graph = null, at = null, bounds = null, nodeMap = new Map(), edgeMap = new Map();

    // ---------- 架子 ----------
    var legend = h('div', { class: 'flow-legend' });
    var summary = h('div', { class: 'flow-summary note' });
    var rankSeg = ui.seg([{ value: 'usd', label: '按成交额', title: '每边先画成交额大的对手, 大的在上面' }, { value: 'edge', label: '按输赢', title: '每边先画输赢金额大的对手(赢得多、输得多的)' },
      { value: 'time', label: '按时间', title: '还是画成交额大的那几个, 从上往下按第一笔成交的先后排: 看谁先、谁后和它成交' }],
      state.rank, function (value) { state.rank = value; render(); }, '每边先画哪几个对手');
    var limitSelect = ui.select(LIMITS.map(function (count) { return { value: count, label: '每边 ' + count + ' 个' }; }).concat(
      LIMITS.indexOf(state.limit) < 0 ? [{ value: state.limit, label: '每边 ' + state.limit + ' 个' }] : []).sort(function (a, b) { return a.value - b.value; }),
    state.limit, function (value) { state.limit = +value; state.limits = {}; render(); }, '每边先画几个对手(多的合成"其余 N 个")');
    var exportButton = h('button', { class: 'btn small', type: 'button', title: '把整张图(不只是现在看到的这一块)存成 PNG 图片' }, '导出图片');
    var maxButton = h('button', { class: 'btn small', type: 'button', title: '铺满整个窗口(按 Esc 退出)' }, '全屏');
    var tools = h('div', { class: 'flow-tools' }, rankSeg, limitSelect, exportButton, maxButton);
    var svg = s('svg', { class: 'flow-svg', role: 'group', 'aria-label': '资金流向图' });
    var view = s('g', { class: 'flow-view' });
    var edgeLayer = s('g', { class: 'flow-edges' }), labelLayer = s('g', { class: 'flow-labels' }), nodeLayer = s('g', { class: 'flow-nodes' });
    var defs = s('defs');
    ['gain', 'loss', 'flat'].forEach(function (kind) {
      defs.appendChild(s('marker', { id: id + '-' + kind, class: 'flow-arrow ' + kind, viewBox: '0 0 10 10', refX: 9, refY: 5, markerWidth: 9, markerHeight: 9,
        markerUnits: 'userSpaceOnUse', orient: 'auto' }, s('path', { d: 'M0,0 L10,5 L0,10 z' })));
    });
    view.appendChild(edgeLayer);
    view.appendChild(labelLayer);
    view.appendChild(nodeLayer);
    svg.appendChild(defs);
    svg.appendChild(view);
    function zoomButton(text, title, act) {
      var button = h('button', { type: 'button', title: title, 'aria-label': title }, text);
      button.addEventListener('click', act);
      return button;
    }
    var zoomBar = h('div', { class: 'flow-zoom' },
      zoomButton('−', '缩小', function () { zoomBy(1 / STEP); }),
      zoomButton('+', '放大', function () { zoomBy(STEP); }),
      zoomButton('适合宽度', '按宽度放下整张图, 中间那个地址在正中', function () { state.fit = 'width'; fitWidth(true); }),
      zoomButton('全图', '整张图都放进来', function () { state.fit = 'all'; fitAll(true); }));
    var hint = h('div', { class: 'flow-hint', 'aria-hidden': 'true' });
    var stage = h('div', { class: 'flow-stage' }, svg, zoomBar, hint);
    var detail = h('div', { class: 'flow-detail', role: 'status' });
    var events = h('div', { class: 'flow-events', role: 'group', 'aria-label': '事件时间轴' });
    var eventsHead = h('div', { class: 'flow-timeline-head' }, h('b', null, '事件时间轴'), h('span', { class: 'muted' }));
    var root = h('div', { class: 'flow' },
      h('div', { class: 'flow-top' }, legend, tools), summary, stage, detail,
      h('div', { class: 'flow-timeline' }, eventsHead, events));

    // ---------- 画 ----------
    function nodeRole(node) {
      if (node.focus) return 'me';
      return node.column < 0 ? 'in' : node.column > 0 ? 'out' : 'mid';
    }
    function nodeTitle(node) {
      if (node.fold) return '其余 ' + fmt.int(node.fold.count) + ' 个对手';
      var name = PB.nameOf(node.address);
      if (node.focus) return fit(name || '查的地址', 12);
      var kind = options.kindOf ? options.kindOf(node.address) : null;
      return fit(name || kind || '对手', narrow ? 6.5 : 11);
    }
    function nodeSub(node) {
      if (node.fold) {
        var line = edgeMap.get(node.key);
        return line ? '合计 ' + money(line.amount) + ' · 点开多画' : '';
      }
      var loading = state.loading[node.key];
      if (loading) return fit(loading, narrow ? 10 : 16);
      return narrow ? node.address.slice(0, 6) + '…' + node.address.slice(-3) : fmt.short(node.address);
    }
    // 线多的方框加高: 一边接着 n 条线, 接线的地方要排得开(每条隔 9 像素)
    function heights() {
      var count = new Map(), tall = new Map();
      graph.edges.forEach(function (line) {
        [line.from, line.to].forEach(function (key) { count.set(key, (count.get(key) || 0) + 1); });
      });
      count.forEach(function (n, key) { if (n > 3) tall.set(key, Math.min(260, 24 + n * 9)); });
      return tall;
    }
    // 一条线两头接在方框的哪一边、接在哪个高度: 同一边的几条按另一头的高低排开, 免得挤在一个点上
    var sideCount = new Map();
    function placeEnds() {
      var sides = new Map();
      function push(id, item) { var list = sides.get(id); if (!list) sides.set(id, list = []); list.push(item); }
      graph.edges.forEach(function (line) {
        var a = at.get(line.from), b = at.get(line.to), dir = b.x - a.x;
        line.fromSide = dir >= 0 ? 'R' : 'L';
        line.toSide = dir > 0 ? 'L' : 'R';
        push(line.from + '#' + line.fromSide, { line: line, end: 'from', other: b });
        push(line.to + '#' + line.toSide, { line: line, end: 'to', other: a });
      });
      sideCount = new Map();
      sides.forEach(function (list, key) {
        var box = at.get(key.slice(0, key.lastIndexOf('#'))), n = list.length;
        sideCount.set(key, n);
        list.sort(function (p, q) { return p.other.y - q.other.y || p.other.x - q.other.x; });
        var step = n > 1 ? Math.min(10, (box.h - 16) / (n - 1)) : 0;
        list.forEach(function (item, i) { item.line[item.end + 'Y'] = box.y + (i - (n - 1) / 2) * step; });
      });
    }
    function pathOf(line) {
      var a = at.get(line.from), b = at.get(line.to);
      var x1 = a.x + (line.fromSide === 'R' ? a.w / 2 : -a.w / 2), y1 = line.fromY;
      var x2 = b.x + (line.toSide === 'R' ? b.w / 2 + 3 : -b.w / 2 - 3), y2 = line.toY;
      if (line.fromSide === line.toSide) {        // 同一列的两个: 从右边绕出去再绕回来
        var bulge = 70 + Math.abs(y2 - y1) * 0.25;
        return [x1, y1, x1 + bulge, y1, x2 + bulge, y2, x2, y2];
      }
      var dx = (x2 - x1) / 2;
      return [x1, y1, x1 + dx, y1, x2 - dx, y2, x2, y2];
    }
    function moneyLine(line) {
      return line.buy > 0 && line.sell > 0 ? '买 ' + fmt.compact(line.buy) + ' / 卖 ' + fmt.compact(line.sell) + ' U' : money(line.amount);
    }
    // 输赢那一行: 本方是中间那个地址的写"它 +12.3"; 还没结算的写若涨 / 若跌
    function edgeText(line) {
      if (line.edge != null) return (line.owner === focusKey ? '它 ' : '') + fmt.compact(line.edge, true);
      if (line.ifUp != null || line.ifDown != null) return '若涨 ' + fmt.compact(line.ifUp, true) + ' / 若跌 ' + fmt.compact(line.ifDown, true);
      return '';
    }
    function lineTone(line) { return line.edge == null ? 'flat' : tone(line.edge); }
    function whenText(line) { return options.when && (line.first != null || line.last != null) ? options.when(line.first, line.last) : ''; }

    function drawEdges() {
      PB.clear(edgeLayer);
      PB.clear(labelLayer);
      // 线的粗细按单个对手里最大的那个算: "其余 N 个"合起来的金额常常比单个大得多, 拿它当标尺别的线都成了细线; 它自己封顶(淡一些)
      var single = graph.edges.filter(function (line) { return !line.fold; }), list = single.length ? single : graph.edges, top = 1;
      for (var ei = 0; ei < list.length; ei++) { if (list[ei].amount > top) top = list[ei].amount; }
      graph.edges.forEach(function (line) {
        var p = pathOf(line), d = 'M' + p[0] + ',' + p[1] + ' C' + p[2] + ',' + p[3] + ' ' + p[4] + ',' + p[5] + ' ' + p[6] + ',' + p[7];
        var width = line.cross ? 1.4 : 1.5 + 5 * Math.sqrt(Math.min(1, line.amount / top)), kind = lineTone(line);
        line.points = p;
        var group = s('g', { class: 'flow-edge ' + kind + (line.cross ? ' cross' : '') + (line.fold ? ' fold' : ''), 'data-key': line.key, 'data-from': line.from, 'data-to': line.to },
          s('path', { class: 'hit', d: d }),
          s('path', { class: 'line', d: d, 'stroke-width': width.toFixed(2), 'marker-end': 'url(#' + id + '-' + kind + ')' }));
        edgeLayer.appendChild(group);
        if (line.cross) return;            // 另外的往来(虚线)不写字, 鼠标停上去、时间轴里看
        // 字写在外面那一头(对手那边)的方框旁边: 那里各条线还分得开。那个方框这一边还接着别的线(它被展开过)的话,
        // 那里挤, 改写在这条线的正中间(只写金额和输赢, 时间在时间轴和提示里)
        var other = at.get(line.other), side = line.other === line.from ? line.fromSide : line.toSide, y = line.other === line.from ? line.fromY : line.toY;
        var busy = (sideCount.get(line.other + '#' + side) || 0) > 1, text;
        if (narrow) {
          var spot = busy ? bezier(p, 0.5) : { x: other.x + (side === 'R' ? other.w / 2 + 8 : -other.w / 2 - 10), y: y };
          text = s('text', { x: spot.x, y: spot.y - 5, 'text-anchor': busy ? 'middle' : side === 'R' ? 'start' : 'end' },
            s('tspan', { class: 'amount ' + kind }, fmt.compact(line.amount)));
        } else if (busy) {
          var middle = bezier(p, 0.5);
          text = s('text', { x: middle.x, y: middle.y, 'text-anchor': 'middle' },
            s('tspan', { class: 'amount', x: middle.x, dy: -18 }, line.fold ? money(line.amount) : moneyLine(line)),
            s('tspan', { class: 'pnl ' + kind, x: middle.x, dy: 13 }, edgeText(line) || ''));
        } else {
          var x = other.x + (side === 'R' ? other.w / 2 + 10 : -other.w / 2 - 12), anchor = side === 'R' ? 'start' : 'end';
          text = s('text', { x: x, y: y, 'text-anchor': anchor },
            s('tspan', { class: 'amount', x: x, dy: -20 }, line.fold ? money(line.amount) : moneyLine(line)),
            s('tspan', { class: 'pnl ' + kind, x: x, dy: 13 }, edgeText(line) || ''));
          var when = line.fold ? '' : whenText(line);
          if (when) text.appendChild(s('tspan', { class: 'when', x: x, dy: 22 }, when));
        }
        labelLayer.appendChild(s('g', { class: 'flow-label', 'data-key': line.key }, text));
      });
    }
    function drawNodes() {
      PB.clear(nodeLayer);
      graph.nodes.forEach(function (node) {
        var box = at.get(node.key), role = nodeRole(node);
        var group = s('g', { class: 'flow-node ' + role + (node.fold ? ' fold' : ''), 'data-key': node.key, tabindex: '0', role: 'button',
          transform: 'translate(' + (box.x - box.w / 2) + ',' + (box.y - box.h / 2) + ')',
          'aria-label': node.fold ? nodeTitle(node) + ', 点开再多画几个' : (node.focus ? '中间的地址 ' : '对手 ') + label(node.address) });
        group.appendChild(s('rect', { class: 'box', width: box.w, height: box.h, rx: 8 }));
        group.appendChild(s('circle', { class: 'dot', cx: 14, cy: box.h / 2, r: 4.5 }));
        var roomy = node.focus && box.h >= 96, top = roomy ? box.h / 2 - 16 : box.h / 2;
        group.appendChild(s('text', { class: 'title', x: 26, y: top - 4 }, nodeTitle(node)));
        group.appendChild(s('text', { class: 'sub', x: 26, y: top + 12 }, nodeSub(node)));
        if (roomy) {
          var tally = focusTally();
          group.appendChild(s('text', { class: 'meta', x: 26, y: top + 32 }, '左 ' + fmt.int(tally.left) + ' · 右 ' + fmt.int(tally.right) + ' 个对手'));
          if (tally.edge != null) group.appendChild(s('text', { class: 'meta pnl ' + tone(tally.edge), x: 26, y: top + 48 }, '输赢 ' + fmt.compact(tally.edge, true)));
        }
        // 展开 / 收起的小圆钮: 在外侧(左边的对手在左、右边的在右)
        if (!node.focus && !node.fold && options.expand) {
          var outerLeft = node.column <= 0, loading = !!state.loading[node.key];
          var knob = s('g', { class: 'flow-handle' + (loading ? ' busy' : ''), 'data-act': 'expand', transform: 'translate(' + (outerLeft ? -13 : box.w + 13) + ',' + box.h / 2 + ')' },
            s('title', null, node.expanded ? '收起它的对手方' : loading ? '正在拉它的对手方…' : '展开它的对手方'),
            s('circle', { r: 9 }), s('text', { y: 4.5, 'text-anchor': 'middle' }, loading ? '…' : node.expanded ? '−' : '+'));
          group.appendChild(knob);
        }
        nodeLayer.appendChild(group);
      });
    }
    function measure() {
      var left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
      at.forEach(function (box) {
        left = Math.min(left, box.x - box.w / 2 - 28);
        right = Math.max(right, box.x + box.w / 2 + 28);
        top = Math.min(top, box.y - box.h / 2 - 30);
        bottom = Math.max(bottom, box.y + box.h / 2 + 24);
      });
      graph.edges.forEach(function (line) {      // 同一列绕出去的线
        if (line.fromSide === line.toSide && line.points) right = Math.max(right, Math.max(line.points[2], line.points[4]) - 10);
      });
      return { left: left, top: top, right: right, bottom: bottom };
    }
    function drawLegend() {
      PB.clear(legend);
      function item(cls, text, title) { return h('span', { title: title || null }, h('i', { class: cls }), text); }
      [item('dot in', '付钱给它的(它卖给对方)', '左边: 它卖给这些对手, 钱从他们那流进来'), item('dot me', '它', '中间: 查的这个地址'),
        item('dot out', '收它钱的(它从对方买)', '右边: 它从这些对手那买, 钱付给了他们'),
        item('line gain', options.live ? '它赢(已结算)' : '它赢'), item('line loss', options.live ? '它输(已结算)' : '它输'),
        item('line flat', options.live ? '还没结算 / 没输赢' : '没输赢')].forEach(function (node) { legend.appendChild(node); });
      legend.appendChild(h('span', { class: 'muted' }, '线越粗成交额越大' + (options.zone ? ' · 时间 ' + options.zone : '')));
    }
    // 中间那个地址的对手: 左右各几个(合起来的"其余 N 个"按 N 个算)、它一共买了多少卖了多少、输赢合计(有没结算的是 null)
    function focusTally() {
      var tally = { left: 0, right: 0, buy: 0, sell: 0, edge: 0, count: 0 };
      graph.edges.forEach(function (line) {
        if (line.owner !== focusKey) return;
        var count = line.fold ? nodeMap.get(line.other).fold.count : 1;
        if (line.side === 'in') tally.left += count; else tally.right += count;
        tally.buy += line.buy;
        tally.sell += line.sell;
        tally.count += 1;
        tally.edge = tally.edge == null || line.edge == null ? null : tally.edge + line.edge;
      });
      return tally;
    }
    function drawSummary() {
      var tally = focusTally(), known = tally.edge != null;
      PB.clear(summary);
      if (!tally.count) {
        summary.appendChild(document.createTextNode('它在这段时间里没有和别人的成交' + (graph.self ? '(只有自成交)' : '') + '。'));
        return;
      }
      summary.appendChild(document.createTextNode(fmt.int(tally.left + tally.right) + ' 个对手: 左边 ' + fmt.int(tally.left) + ' 个付钱给它, 右边 ' + fmt.int(tally.right) +
        ' 个收它的钱 · 它买入 ' + money(tally.buy) + '、卖出 ' + money(tally.sell) + (known ? ' · 它对这些对手的输赢合计 ' : '')));
      var edge = tally.edge;
      if (known) summary.appendChild(ui.pnl(edge));
      if (known) summary.appendChild(document.createTextNode('(按结算价, 不含手续费和返佣)'));
      if (graph.self) summary.appendChild(document.createTextNode(' · 自成交没画'));
      var note = state.note != null ? state.note : options.note;
      if (note) summary.appendChild(document.createTextNode(' · ' + note));
    }

    // ---------- 事件时间轴 ----------
    function cardText(line) {
      var owner = line.owner === focusKey ? '它' : fit(label(line.owner), 8);
      var verb = line.buy > 0 && line.sell > 0 ? '买 ' + fmt.compact(line.buy) + ' / 卖 ' + fmt.compact(line.sell) + ' U' : (line.side === 'out' ? '买入 ' : '卖出 ') + money(line.amount);
      return { what: owner + ' ' + verb, who: '对手 ' + label(line.other) };
    }
    function drawEvents() {
      var list = calc.flowEvents(graph);
      PB.clear(events);
      eventsHead.lastChild.textContent = list.length ? '每条线一张 · ' + fmt.int(list.length) + ' 条 · 从晚到早' : '';
      if (!list.length) { events.appendChild(h('p', { class: 'note' }, '没有成交。')); return; }
      list.forEach(function (line) {
        var text = cardText(line), pnl = edgeText(line);
        var card = h('button', { class: 'flow-event', type: 'button', 'data-key': line.key, title: '点一下在图上找到这条线' },
          h('span', { class: 'when' }, whenText(line) || '时间不详'),
          h('span', { class: 'what' }, text.what),
          h('span', { class: 'who' }, text.who),
          h('span', { class: 'pnl ' + (line.edge == null || lineTone(line) === 'flat' ? 'muted' : lineTone(line)) }, pnl || ' '));
        card.addEventListener('click', function () { select({ type: 'edge', key: line.key }, true); });
        card.addEventListener('pointerenter', function () { hover(line.key, true); });
        card.addEventListener('pointerleave', function () { hover(line.key, false); });
        events.appendChild(card);
      });
    }
    function hover(key, on) {
      var group = edgeLayer.querySelector('[data-key="' + cssKey(key) + '"]');
      if (group) group.classList.toggle('is-hover', on);
    }
    function cssKey(key) { return String(key).replace(/["\\]/g, '\\$&'); }

    // ---------- 选中、高亮 ----------
    function select(picked, reveal) {
      state.selected = picked;
      state.confirm = null;
      paintSelection();
      drawDetail();
      if (picked && reveal) showPicked(picked);
    }
    function paintSelection() {
      var picked = state.selected, onNodes = null, onEdges = null;
      if (picked && picked.type === 'node' && nodeMap.has(picked.key)) {
        onNodes = new Set([picked.key]);
        onEdges = new Set();
        graph.edges.forEach(function (line) {
          if (line.from === picked.key || line.to === picked.key) { onEdges.add(line.key); onNodes.add(line.from); onNodes.add(line.to); }
        });
      } else if (picked && picked.type === 'edge' && edgeMap.has(picked.key)) {
        var line = edgeMap.get(picked.key);
        onEdges = new Set([line.key]);
        onNodes = new Set([line.from, line.to]);
      } else {
        state.selected = picked = null;
      }
      Array.prototype.forEach.call(nodeLayer.children, function (group) {
        var key = group.getAttribute('data-key');
        group.classList.toggle('is-on', !!picked && picked.type === 'node' && picked.key === key);
        group.classList.toggle('is-dim', !!onNodes && !onNodes.has(key));
      });
      [edgeLayer, labelLayer].forEach(function (layer) {
        Array.prototype.forEach.call(layer.children, function (group) {
          var key = group.getAttribute('data-key');
          group.classList.toggle('is-on', !!onEdges && onEdges.has(key));
          group.classList.toggle('is-dim', !!onEdges && !onEdges.has(key));
        });
      });
      // 被选中的线、点的那个地址连着的线: 浮到最上面, 不被别的线盖住
      if (onEdges) Array.prototype.slice.call(edgeLayer.children).forEach(function (group) { if (onEdges.has(group.getAttribute('data-key'))) edgeLayer.appendChild(group); });
      var first = null;
      Array.prototype.forEach.call(events.children, function (card) {
        var on = !!onEdges && onEdges.has(card.getAttribute('data-key'));
        card.classList.toggle('is-on', on);
        card.setAttribute('aria-pressed', on ? 'true' : 'false');
        if (on && !first) first = card;
      });
      if (first && picked) {
        // 时间轴横着滚到这张卡片(只滚时间轴自己, 不动页面)
        var left = first.offsetLeft - events.offsetLeft, right = left + first.offsetWidth;
        if (left < events.scrollLeft || right > events.scrollLeft + events.clientWidth) events.scrollLeft = Math.max(0, left - 24);
      }
    }
    // 选中的东西不在看得到的地方: 平移过去(不改缩放)
    function showPicked(picked) {
      var box = null;
      if (picked.type === 'node' && at.has(picked.key)) {
        var node = at.get(picked.key);
        box = { left: node.x - node.w / 2, right: node.x + node.w / 2, top: node.y - node.h / 2, bottom: node.y + node.h / 2 };
      } else if (picked.type === 'edge' && edgeMap.has(picked.key)) {
        var p = edgeMap.get(picked.key).points;
        box = { left: Math.min(p[0], p[6]), right: Math.max(p[0], p[6]), top: Math.min(p[1], p[7]) - 24, bottom: Math.max(p[1], p[7]) + 24 };
      }
      if (!box) return;
      var width = stage.clientWidth, height = stage.clientHeight, v = state.view;
      if (!width || !height) return;
      var sx1 = box.left * v.k + v.x, sx2 = box.right * v.k + v.x, sy1 = box.top * v.k + v.y, sy2 = box.bottom * v.k + v.y;
      var dx = 0, dy = 0;
      if (sx2 - sx1 > width - 40 || sx1 < 20 || sx2 > width - 20) dx = width / 2 - (sx1 + sx2) / 2;
      if (sy2 - sy1 > height - 40 || sy1 < 20 || sy2 > height - 20) dy = height / 2 - (sy1 + sy2) / 2;
      if (dx || dy) { v.x += dx; v.y += dy; state.moved = true; applyView(); }
    }

    // ---------- 详情条 ----------
    function act(text, title, run, cls) {
      var button = h('button', { class: 'btn small' + (cls ? ' ' + cls : ''), type: 'button', title: title || null }, text);
      button.addEventListener('click', run);
      return button;
    }
    function figures(line, who) {
      var parts = [];
      if (line.buy) parts.push(who + '买入 ' + money(line.buy));
      if (line.sell) parts.push(who + '卖出 ' + money(line.sell));
      parts.push(fmt.int(line.fills) + ' 笔');
      if (line.rounds > 1) parts.push('相遇 ' + fmt.int(line.rounds) + ' 轮');
      if (line.amount) parts.push(who + '吃单 ' + fmt.pct(line.taker / line.amount, 0));
      var when = whenText(line);
      if (when) parts.push(when);
      return parts.join(' · ');
    }
    function pnlNodes(line, who) {
      if (line.edge != null) return [' · ' + who + '的输赢 ', ui.pnl(line.edge)];
      if (line.ifUp != null || line.ifDown != null) return [' · 若 Up 赢 ', ui.pnl(line.ifUp), ' · 若 Down 赢 ', ui.pnl(line.ifDown)];
      return [];
    }
    function drawDetail() {
      PB.clear(detail);
      var picked = state.selected;
      if (!picked) {
        detail.appendChild(h('p', { class: 'note' }, (narrow ? '点' : '点一个地址或一条线看详情; 点') + '对手旁边的 + 展开它的对手方。' +
          (narrow ? '一个手指拖动, 两个手指缩放。' : '拖动平移, 按住 Ctrl(Mac 上 ⌘)滚轮缩放。')));
        return;
      }
      if (picked.type === 'edge') { edgeDetail(edgeMap.get(picked.key)); return; }
      var node = nodeMap.get(picked.key);
      if (node.fold) { foldDetail(node); return; }
      if (node.focus) { focusDetail(node); return; }
      var link = edgeMap.get(node.key) || null;
      if (!link) graph.edges.some(function (line) { if (!line.cross && line.other === node.key) { link = line; return true; } return false; });
      var owner = link ? link.owner : node.parent, who = owner === focusKey ? '它' : label(owner);
      var line1 = h('div', { class: 'addr-row flow-detail-head' }, ui.address(node.address, { star: false }),
        options.kindOf && options.kindOf(node.address) ? h('span', { class: 'chip' }, options.kindOf(node.address)) : null);
      detail.appendChild(line1);
      if (link) {
        detail.appendChild(h('p', { class: 'flow-figures' }, '和' + (owner === focusKey ? '它' : ' ' + who + ' ') + '的往来: 成交 ' + money(link.amount) + '(' + figures(link, owner === focusKey ? '它' : '') + ')', pnlNodes(link, owner === focusKey ? '它' : '')));
      }
      var loading = state.loading[node.key];
      if (loading) detail.appendChild(h('p', { class: 'note' }, loading));
      if (state.failed[node.key] && !loading) detail.appendChild(h('p', { class: 'note loss', role: 'alert' }, '没能拉到它的对手方: ' + state.failed[node.key] + '。点"展开它的对手方"再试一次。'));
      if (state.confirm === node.key) detail.appendChild(h('p', { class: 'note loss' }, options.heavy(node.address) + ' 再点一次"展开它的对手方"开始拉。'));
      var buttons = h('div', { class: 'flow-actions' });
      if (options.expand) {
        buttons.appendChild(node.expanded ? act('收起它的对手方', '把从它展开出来的那一层去掉', function () { collapse(node.key); })
          : act(loading ? '正在拉…' : '展开它的对手方', '把它自己的对手方也画出来(往外多一层)', function () { expand(node); }, loading ? 'is-busy' : ''));
      }
      if (options.peer && owner === focusKey) buttons.appendChild(act('看它俩逐轮的往来', '它和这个对手每一轮的成交', function () { options.peer(node.address); }));
      if (options.center) buttons.appendChild(act('以它为中心', '换成看这个对手自己的资金流向', function () { options.center(node.address); }));
      buttons.appendChild(act('打开地址页', '这个地址自己的盈亏和每一轮的明细', function () { (options.open || defaultOpen)(node.address); }));
      buttons.appendChild(act('复制地址', null, function () { PB.copy(node.address, '已复制地址'); }));
      detail.appendChild(buttons);
    }
    function focusDetail(node) {
      detail.appendChild(h('div', { class: 'addr-row flow-detail-head' }, ui.address(node.address, { star: false }), h('span', { class: 'chip' }, '中间的地址')));
      detail.appendChild(h('p', { class: 'flow-figures' }, summary.textContent));
      var buttons = h('div', { class: 'flow-actions' });
      buttons.appendChild(act('打开地址页', null, function () { (options.open || defaultOpen)(node.address); }));
      buttons.appendChild(act('复制地址', null, function () { PB.copy(node.address, '已复制地址'); }));
      detail.appendChild(buttons);
    }
    function foldDetail(node) {
      var line = edgeMap.get(node.key), owner = node.fold.owner, who = owner === focusKey ? '它' : label(owner);
      detail.appendChild(h('p', { class: 'flow-figures' }, h('b', null, '其余 ' + fmt.int(node.fold.count) + ' 个对手'),
        (node.side === 'in' ? '(付钱给' : '(收') + (owner === focusKey ? '它' : ' ' + who + ' ') + (node.side === 'in' ? '的' : '的钱的') + ', 没单独画出来): 合计成交 ' + money(line.amount), pnlNodes(line, owner === focusKey ? '它' : '')));
      var buttons = h('div', { class: 'flow-actions' });
      buttons.appendChild(act('再画 ' + Math.min(MORE, node.fold.count) + ' 个', null, function () { more(node, MORE); }));
      if (node.fold.count > MORE && node.fold.count <= 120) buttons.appendChild(act('全部画出来', '这 ' + node.fold.count + ' 个都单独画', function () { more(node, node.fold.count); }));
      detail.appendChild(buttons);
    }
    function edgeDetail(line) {
      var payer = label(line.from), payee = label(line.to), ownerName = line.owner === focusKey ? '它' : label(line.owner);
      if (line.fold) { foldDetail(nodeMap.get(line.other)); return; }
      detail.appendChild(h('div', { class: 'addr-row flow-detail-head' }, ui.address(line.from, { star: false }), h('span', { class: 'muted' }, '付钱给 →'), ui.address(line.to, { star: false }),
        line.cross ? h('span', { class: 'chip', title: '这两个地址都已经在图上了, 这是它俩之间另外的往来(虚线)' }, '另外的往来') : null));
      detail.appendChild(h('p', { class: 'flow-figures' }, '成交 ' + money(line.amount) + '(' + figures(line, ownerName) + ')', pnlNodes(line, ownerName),
        h('span', { class: 'muted' }, ' · 钱的方向: ' + payer + ' → ' + payee)));
      var buttons = h('div', { class: 'flow-actions' });
      if (options.peer && line.owner === focusKey) buttons.appendChild(act('看它俩逐轮的往来', null, function () { options.peer(line.other); }));
      detail.appendChild(buttons);
    }
    function defaultOpen(address) { ui.closeModal(); PB.go('/address/' + address); }

    // ---------- 展开、收起、多画几个 ----------
    function expand(node) {
      if (!options.expand || node.expanded || state.loading[node.key]) return;
      var warning = options.heavy ? options.heavy(node.address) : null;
      if (warning && state.confirm !== node.key) { state.confirm = node.key; state.selected = { type: 'node', key: node.key }; paintSelection(); drawDetail(); return; }
      state.confirm = null;
      var key = node.key, address = node.address;
      delete state.failed[key];
      state.loading[key] = '正在拉它的对手方…';
      render();
      options.expand(address, function (text) {
        if (!state.loading[key]) return;
        state.loading[key] = text;
        if (!root.isConnected) return;
        var group = nodeLayer.querySelector('[data-key="' + cssKey(key) + '"] .sub');
        if (group) group.textContent = fit(text, narrow ? 10 : 16);
        if (state.selected && state.selected.key === key) drawDetail();
      }).then(function (rows) {
        delete state.loading[key];
        if (!rows) { render(); return; }
        state.layers.push({ owner: address, rows: rows });
        render();
        var added = graph.nodes.filter(function (item) { return item.parent === key; });
        if (!added.length) PB.toast(label(address) + ' 没有别的对手了(只和图上已有的地址成交过)', 'ok', 0, true);
        // 没动过的: 上面重画时已经重新放好了; 自己挪过的: 把新画出来的平移进来
        if (state.moved) revealAll(added.map(function (item) { return item.key; }).concat([key]));
      }, function (error) {
        delete state.loading[key];
        state.failed[key] = (error && error.message) || String(error);
        render();
        PB.toast('没能拉到它的对手方: ' + state.failed[key], 'bad', 6000, true);
      });
    }
    // 收起: 去掉它那一层, 以及因此不在图上了的地址展开的层(再展开它时重新拉, 一般很快: 看板存着)
    function collapse(key) {
      state.layers = state.layers.filter(function (layer, index) { return index === 0 || String(layer.owner).toLowerCase() !== key; });
      for (var guard = 0; guard < 20; guard++) {
        var probe = calc.flowGraph({ focus: focus, layers: state.layers, limit: state.limit, limits: state.limits, rank: state.rank });
        var alive = new Set(probe.nodes.map(function (node) { return node.key; }));
        var kept = state.layers.filter(function (layer, index) { return index === 0 || alive.has(String(layer.owner).toLowerCase()); });
        if (kept.length === state.layers.length) break;
        state.layers = kept;
      }
      render();
    }
    function more(node, count) {
      var id = node.fold.owner + '|' + node.fold.side;
      state.limits[id] = (state.limits[id] || state.limit) + count;
      state.selected = null;
      render();
    }
    // 新画出来的那几个不在看得到的地方: 平移过去(还放不下就缩小一点)
    function revealAll(keys) {
      var boxes = keys.map(function (key) { return at.get(key); }).filter(Boolean);
      if (!boxes.length) return;
      var left = Infinity, right = -Infinity, top = Infinity, bottom = -Infinity;
      boxes.forEach(function (box) {
        left = Math.min(left, box.x - box.w / 2 - 20); right = Math.max(right, box.x + box.w / 2 + 20);
        top = Math.min(top, box.y - box.h / 2 - 30); bottom = Math.max(bottom, box.y + box.h / 2 + 24);
      });
      var width = stage.clientWidth, height = stage.clientHeight, v = state.view;
      if (!width || !height) return;
      var k = Math.min(v.k, (width - 40) / (right - left), (height - 40) / (bottom - top));
      k = clamp(k, MIN_ZOOM, MAX_ZOOM);
      var inside = left * k + v.x >= 0 && right * k + v.x <= width && top * k + v.y >= 0 && bottom * k + v.y <= height;
      if (inside && k === v.k) return;
      v.k = k;
      v.x = width / 2 - (left + right) / 2 * k;
      v.y = height / 2 - (top + bottom) / 2 * k;
      state.moved = true;
      applyView();
    }

    // ---------- 缩放、平移 ----------
    function applyView() {
      var v = state.view;
      view.setAttribute('transform', 'translate(' + v.x.toFixed(1) + ',' + v.y.toFixed(1) + ') scale(' + v.k.toFixed(4) + ')');
    }
    function zoomAt(k, cx, cy) {
      var v = state.view;
      k = clamp(k, MIN_ZOOM, MAX_ZOOM);
      v.x = cx - (cx - v.x) * (k / v.k);
      v.y = cy - (cy - v.y) * (k / v.k);
      v.k = k;
      state.moved = true;
      applyView();
    }
    function zoomBy(factor) { zoomAt(state.view.k * factor, stage.clientWidth / 2, stage.clientHeight / 2); }
    // 全图: 整张图放进来(最多放到原样大小); 上面留出缩放按钮的地方
    function allScale() {
      var width = stage.clientWidth, height = stage.clientHeight;
      return clamp(Math.min(1, (width - PAD * 2) / (bounds.right - bounds.left), (height - PAD * 2 - TOP) / (bounds.bottom - bounds.top)), MIN_ZOOM, MAX_ZOOM);
    }
    function fitAll(auto) {
      var width = stage.clientWidth, height = stage.clientHeight;
      if (!width || !height || !bounds) return;
      var k = allScale();
      state.view = { k: k, x: width / 2 - (bounds.left + bounds.right) / 2 * k, y: (height + TOP) / 2 - (bounds.top + bounds.bottom) / 2 * k };
      state.moved = !auto;
      applyView();
    }
    function applyFit() {
      if (state.fit === 'all') fitAll(true);
      else if (state.fit === 'width') fitWidth(true);
      else fitFirst();
    }
    // 刚画出来(或者大小变了、没动过)时: 整张图放得下、字还看得清就放全图, 不然按宽度放、中间那个地址在正中。
    // 手机上先看全貌(字小, 捏合放大或者点一下看详情; 时间轴里的字是正常大小)
    function fitFirst() {
      if (!stage.clientWidth || !stage.clientHeight || !bounds) return;
      if (allScale() >= (narrow ? 0.42 : 0.6)) fitAll(true); else fitWidth(true);
    }
    // 适合宽度: 宽度放得下(最多放到原样大小), 中间那个地址在正中; 太高的上下拖着看
    function fitWidth(auto) {
      var width = stage.clientWidth, height = stage.clientHeight;
      if (!width || !height || !bounds) return;
      var k = clamp(Math.min(1, (width - PAD) / (bounds.right - bounds.left)), MIN_ZOOM, MAX_ZOOM);
      if (narrow) k = Math.max(k, 0.45);       // 手机上缩得太小就什么都看不清了: 先看中间一块, 左右拖
      // 太高放不下的: 从最上面看起(每一列成交额大的在上面), 往下拖看别的
      var tall = (bounds.bottom - bounds.top) * k > height - PAD - TOP;
      var middle = (bounds.right - bounds.left) * k <= width ? (bounds.left + bounds.right) / 2 : 0;
      var y = tall ? PAD / 2 + TOP - bounds.top * k : (height + TOP) / 2 - (bounds.top + bounds.bottom) / 2 * k;
      state.view = { k: k, x: width / 2 - middle * k, y: y };
      state.moved = !auto;
      applyView();
    }
    var pointers = new Map(), drag = null, pinch = null, hintTimer = null;
    function flash(text) {
      hint.textContent = text;
      hint.classList.add('is-on');
      clearTimeout(hintTimer);
      hintTimer = setTimeout(function () { hint.classList.remove('is-on'); }, 1300);
    }
    stage.addEventListener('wheel', function (event) {
      if (!(event.ctrlKey || event.metaKey || state.max)) { flash('按住 Ctrl(Mac 上 ⌘)再滚轮缩放'); return; }
      event.preventDefault();
      var rect = stage.getBoundingClientRect();
      zoomAt(state.view.k * Math.exp(-event.deltaY * (event.deltaMode === 1 ? 0.05 : 0.0018)), event.clientX - rect.left, event.clientY - rect.top);
    }, { passive: false });
    stage.addEventListener('pointerdown', function (event) {
      if (event.button !== 0 && event.pointerType === 'mouse') return;
      if (event.target.closest && event.target.closest('.flow-zoom')) return;
      pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
      if (pointers.size === 2) {
        var list = Array.from(pointers.values());
        pinch = { distance: Math.hypot(list[0].x - list[1].x, list[0].y - list[1].y), k: state.view.k };
        drag = null;
        return;
      }
      drag = { x: event.clientX, y: event.clientY, vx: state.view.x, vy: state.view.y, moved: false, target: event.target, id: event.pointerId };
    });
    stage.addEventListener('pointermove', function (event) {
      if (!pointers.has(event.pointerId)) return;
      pointers.set(event.pointerId, { x: event.clientX, y: event.clientY });
      if (pinch && pointers.size >= 2) {
        var list = Array.from(pointers.values()), rect = stage.getBoundingClientRect();
        var distance = Math.hypot(list[0].x - list[1].x, list[0].y - list[1].y);
        if (pinch.distance > 0) zoomAt(pinch.k * distance / pinch.distance, (list[0].x + list[1].x) / 2 - rect.left, (list[0].y + list[1].y) / 2 - rect.top);
        return;
      }
      if (!drag) return;
      var dx = event.clientX - drag.x, dy = event.clientY - drag.y;
      if (!drag.moved && Math.hypot(dx, dy) < 5) return;
      if (!drag.moved) {
        drag.moved = true;
        stage.classList.add('is-panning');
        PB.tip.hide();
        try { stage.setPointerCapture(drag.id); } catch (error) { /* 拿不到也能拖 */ }
      }
      state.view.x = drag.vx + dx;
      state.view.y = drag.vy + dy;
      state.moved = true;
      applyView();
    });
    function release(event) {
      pointers.delete(event.pointerId);
      if (pinch) { if (pointers.size < 2) pinch = null; drag = null; return; }
      if (!drag || drag.id !== event.pointerId) return;
      var finished = drag;
      drag = null;
      stage.classList.remove('is-panning');
      if (finished.moved || event.type === 'pointercancel') return;
      click(finished.target);
    }
    stage.addEventListener('pointerup', release);
    stage.addEventListener('pointercancel', release);
    // 点了一下(没拖): 圆钮是展开 / 收起, 方框是选中这个地址("其余 N 个"是再多画几个), 线是选中这条线, 空白处取消选中
    function click(target) {
      var knob = target.closest && target.closest('[data-act="expand"]');
      var nodeGroup = target.closest && target.closest('.flow-node'), edgeGroup = target.closest && target.closest('.flow-edge, .flow-label');
      if (knob && nodeGroup) {
        var node = nodeMap.get(nodeGroup.getAttribute('data-key'));
        if (node) {
          if (node.expanded) collapse(node.key);
          else { state.selected = { type: 'node', key: node.key }; expand(node); paintSelection(); drawDetail(); }
        }
        return;
      }
      if (nodeGroup) {
        var key = nodeGroup.getAttribute('data-key'), picked = nodeMap.get(key);
        if (picked && picked.fold) { more(picked, MORE); return; }
        select(state.selected && state.selected.type === 'node' && state.selected.key === key ? null : { type: 'node', key: key });
        return;
      }
      if (edgeGroup) {
        var edgeKey = edgeGroup.getAttribute('data-key');
        select(state.selected && state.selected.type === 'edge' && state.selected.key === edgeKey ? null : { type: 'edge', key: edgeKey });
        return;
      }
      if (state.selected) select(null);
    }
    nodeLayer.addEventListener('keydown', function (event) {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      var group = event.target.closest && event.target.closest('.flow-node');
      if (!group) return;
      event.preventDefault();
      var key = group.getAttribute('data-key'), node = nodeMap.get(key);
      if (node && node.fold) { more(node, MORE); return; }
      select({ type: 'node', key: key }, true);
    });
    // 鼠标停在线、方框上: 提示框写明白
    function tipFor(target) {
      var nodeGroup = target.closest && target.closest('.flow-node'), edgeGroup = target.closest && target.closest('.flow-edge, .flow-label');
      if (nodeGroup) {
        var node = nodeMap.get(nodeGroup.getAttribute('data-key'));
        if (!node) return null;
        if (node.fold) {
          var folded = edgeMap.get(node.key);
          return { head: '其余 ' + fmt.int(node.fold.count) + ' 个对手', rows: [{ label: '合计成交', value: money(folded.amount) }].concat(folded.edge == null ? [] : [{ label: '输赢合计', value: fmt.signed(folded.edge), tone: tone(folded.edge) === 'flat' ? '' : tone(folded.edge) }], [{ label: '', value: '点一下再多画 ' + Math.min(MORE, node.fold.count) + ' 个' }]) };
        }
        var rows = [{ label: '地址', value: fmt.short(node.address) }];
        var kind = !node.focus && options.kindOf ? options.kindOf(node.address) : null;
        if (kind) rows.push({ label: '像', value: kind });
        if (!node.focus) {
          var link = null;
          graph.edges.some(function (line) { if (!line.cross && line.other === node.key) { link = line; return true; } return false; });
          if (link) {
            rows.push({ label: link.side === 'out' ? (link.owner === focusKey ? '它付给对方' : label(link.owner) + ' 付给它') : (link.owner === focusKey ? '对方付给它' : '它付给 ' + label(link.owner)), value: money(link.amount) });
            if (link.edge != null) rows.push({ label: link.owner === focusKey ? '它的输赢' : label(link.owner) + ' 的输赢', value: fmt.signed(link.edge), tone: tone(link.edge) === 'flat' ? '' : tone(link.edge) });
          }
        }
        if (node.expanded && !node.focus) rows.push({ label: '', value: '已展开它的对手方' });
        return { head: label(node.address), rows: rows };
      }
      if (edgeGroup) {
        var line = edgeMap.get(edgeGroup.getAttribute('data-key'));
        if (!line) return null;
        var owner = line.owner === focusKey ? '它' : label(line.owner);
        var list = [{ label: '成交额', value: money(line.amount) }];
        if (line.buy) list.push({ label: owner + '买入', value: money(line.buy) });
        if (line.sell) list.push({ label: owner + '卖出', value: money(line.sell) });
        if (line.edge != null) list.push({ label: owner + '的输赢', value: fmt.signed(line.edge), tone: tone(line.edge) === 'flat' ? '' : tone(line.edge) });
        else if (line.ifUp != null) { list.push({ label: '若 Up 赢', value: fmt.signed(line.ifUp) }); list.push({ label: '若 Down 赢', value: fmt.signed(line.ifDown) }); }
        if (!line.fold) list.push({ label: '笔数', value: fmt.int(line.fills) + (line.rounds > 1 ? ' · ' + fmt.int(line.rounds) + ' 轮' : '') });
        var when = line.fold ? '' : whenText(line);
        if (when) list.push({ label: '时间', value: when });
        return { head: line.fold ? '其余 ' + fmt.int(nodeMap.get(line.other).fold.count) + ' 个对手' : label(line.from) + ' → ' + label(line.to), rows: list };
      }
      return null;
    }
    stage.addEventListener('pointermove', function (event) {
      if (drag && drag.moved) return;
      if (pinch || event.pointerType === 'touch') return;
      var info = tipFor(event.target);
      if (info) PB.tip.show(event.clientX, event.clientY, info.head, info.rows); else PB.tip.hide();
    });
    stage.addEventListener('pointerleave', function () { PB.tip.hide(); });
    nodeLayer.addEventListener('focusin', function (event) {
      var info = tipFor(event.target);
      if (info) PB.tip.showAt(event.target, info.head, info.rows);
    });
    nodeLayer.addEventListener('focusout', function () { PB.tip.hide(); });

    // ---------- 铺满窗口 ----------
    function onKey(event) {
      if (event.key !== 'Escape' || !state.max) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      setMax(false);
    }
    function onLeave() { if (state.max) setMax(false); }
    var watch = null, shut = null;
    function setMax(on) {
      if (shut) shut();
      shut = on && PB.layer ? PB.layer(onLeave) : null;          // 铺满的时候后退: 先回到原来的大小
      state.max = on;
      root.classList.toggle('is-max', on);
      document.documentElement.classList.toggle('flow-max', on);
      maxButton.textContent = on ? '退出全屏' : '全屏';
      maxButton.title = on ? '回到原来的大小(Esc)' : '铺满整个窗口(按 Esc 退出)';
      if (on) {
        window.addEventListener('keydown', onKey, true);
        window.addEventListener('hashchange', onLeave);
        // 页面换掉了(这张图不在页面上了)还开着的话: 收起来, 不然整页都滚不动
        watch = setInterval(function () { if (!root.isConnected) setMax(false); }, 800);
      } else {
        window.removeEventListener('keydown', onKey, true);
        window.removeEventListener('hashchange', onLeave);
        clearInterval(watch);
      }
      if (!on) sizeStage();
      requestAnimationFrame(function () { if (on) fitAll(true); else if (!state.moved) applyFit(); else applyView(); });
    }
    maxButton.addEventListener('click', function () { setMax(!state.max); });

    // ---------- 导出图片 ----------
    exportButton.addEventListener('click', function () {
      if (!bounds) return;
      var pad = 28, head = 44, width = Math.ceil(bounds.right - bounds.left + pad * 2), height = Math.ceil(bounds.bottom - bounds.top + pad * 2 + head);
      // 导出的是干净的整张图: 先把选中、变淡的去掉(导完再放回来)
      var picked = state.selected;
      state.selected = null;
      paintSelection();
      Array.prototype.forEach.call(edgeLayer.querySelectorAll('.is-hover'), function (node) { node.classList.remove('is-hover'); });
      var clone = svg.cloneNode(true), live = svg.querySelectorAll('*'), copies = clone.querySelectorAll('*');
      // 颜色、字体这些写在样式表里(跟着深浅色变): 导出的图里没有样式表, 照现在算出来的样子一项项写进去
      for (var i = 0; i < live.length; i++) {
        var computed = getComputedStyle(live[i]);
        EXPORT_KEEP.forEach(function (name) {
          var value = computed.getPropertyValue(name);
          if (value) copies[i].setAttribute(name, value);
        });
        copies[i].removeAttribute('class');
        copies[i].removeAttribute('tabindex');
      }
      state.selected = picked;
      paintSelection();
      Array.prototype.forEach.call(clone.querySelectorAll('[data-act]'), function (node) { node.remove(); });
      Array.prototype.forEach.call(clone.querySelectorAll('[data-key]'), function (node) { node.removeAttribute('data-key'); });
      var x0 = bounds.left - pad, y0 = bounds.top - pad - head;
      clone.setAttribute('xmlns', 'http://www.w3.org/2000/svg');
      clone.setAttribute('width', width);
      clone.setAttribute('height', height);
      clone.setAttribute('viewBox', [x0, y0, width, height].join(' '));
      clone.removeAttribute('class');
      clone.querySelector('g').removeAttribute('transform');
      var styles = getComputedStyle(stage), font = getComputedStyle(root).fontFamily;
      var back = s('rect', { x: x0, y: y0, width: width, height: height, fill: styles.backgroundColor || '#ffffff' });
      var title = s('text', { x: x0 + 18, y: y0 + 28, fill: getComputedStyle(root).color, 'font-size': 15, 'font-weight': 600, 'font-family': font },
        (options.title || '资金流向图') + ' · ' + label(focus) + (options.zone ? ' · 时间 ' + options.zone : ''));
      clone.insertBefore(title, clone.firstChild);
      clone.insertBefore(back, clone.firstChild);
      var text = new XMLSerializer().serializeToString(clone), name = (options.file || 'flow') + '.png';
      var scale = Math.min(2, 8000 / width, 8000 / height), image = new Image();
      image.onload = function () {
        try {
          var canvas = h('canvas', { width: Math.round(width * scale), height: Math.round(height * scale) });
          var context = canvas.getContext('2d');
          context.scale(scale, scale);
          context.drawImage(image, 0, 0, width, height);
          canvas.toBlob(function (blob) {
            if (blob) PB.saveBlob(name, blob);
            else PB.download(name.replace(/\.png$/, '.svg'), text, 'image/svg+xml');
          }, 'image/png');
        } catch (error) {
          PB.download(name.replace(/\.png$/, '.svg'), text, 'image/svg+xml');     // 这个浏览器不让把图画进画布: 存成 SVG
        }
      };
      image.onerror = function () { PB.download(name.replace(/\.png$/, '.svg'), text, 'image/svg+xml'); };
      image.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(text);
    });

    // ---------- 整张重画 ----------
    function render() {
      graph = calc.flowGraph({ focus: focus, layers: state.layers, limit: state.limit, limits: state.limits, rank: state.rank });
      at = calc.flowLayout(graph, Object.assign({ heights: heights() }, size));
      nodeMap = new Map(graph.nodes.map(function (node) { return [node.key, node]; }));
      edgeMap = new Map(graph.edges.map(function (line) { return [line.key, line]; }));
      PB.data.wantNames(graph.nodes.filter(function (node) { return node.address; }).slice(0, 120).map(function (node) { return node.address; }));
      placeEnds();
      drawEdges();
      drawNodes();
      bounds = measure();
      sizeStage();
      drawLegend();
      drawSummary();
      drawEvents();
      paintSelection();
      drawDetail();
      if (!state.moved) applyFit(); else applyView();
    }
    // 画布的高跟着图走: 按宽度放得下时有多高就多高(对手少的矮一些, 不空着一大片), 最高看窗口有多高(手机 440), 再高的拖着看、或者放到整个窗口
    function sizeStage() {
      if (!bounds || state.max) return;
      var width = stage.clientWidth, k = width ? clamp(Math.min(1, (width - PAD * 2) / (bounds.right - bounds.left)), MIN_ZOOM, 1) : 1;
      var want = Math.round(clamp((bounds.bottom - bounds.top) * k + PAD * 2 + TOP, STAGE.least, stageMost(narrow)));
      if (stage.style.height !== want + 'px') stage.style.height = want + 'px';
    }
    // 第一次挂到页面上、或者大小变了(铺满窗口、换了横竖屏): 重新定高, 没动过的重新放好
    if (window.ResizeObserver) {
      var lastWidth = 0, lastSize = '', mounted = false;
      var ro = new ResizeObserver(function () {
        if (stage.isConnected) mounted = true;
        else if (mounted) { ro.disconnect(); return; }
        if (!stage.clientWidth) return;
        if (stage.clientWidth !== lastWidth) { lastWidth = stage.clientWidth; sizeStage(); }
        var now = stage.clientWidth + 'x' + stage.clientHeight;
        if (now === lastSize) return;
        lastSize = now;
        if (!state.moved) applyFit();
      });
      ro.observe(stage);
    }
    render();
    var api = {
      root: root,
      update: function (rows, note) {
        state.layers[0] = { owner: focus, rows: rows || [] };
        if (note !== undefined) state.note = note;
        render();
      },
      refresh: function () { if (root.isConnected) render(); }
    };
    if (options.names !== false) {
      alive.push(api);
      if (alive.length > 8) alive.shift();
    }
    return api;
  };
})();
