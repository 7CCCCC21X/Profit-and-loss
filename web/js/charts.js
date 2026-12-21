// 图表: 手写的 SVG。折线(带十字准线)、柱状、迷你图, 以及共用的提示框。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, s = PB.s;
  var charts = PB.charts = {};
  charts.extent = function (values) {
    var min = Infinity, max = -Infinity, any = false;
    for (var i = 0; i < values.length; i++) {
      var v = values[i];
      if (v == null || v !== v) continue;
      if (!any || v < min) min = v;
      if (!any || v > max) max = v;
      any = true;
    }
    return any ? { min: min, max: max } : null;
  };

  // ---------- 提示框 ----------
  var tipNode = null;
  // 用键盘走到的那个元素和它的提示: 走到屏幕外的元素时浏览器会把页面滚过去, 滚完了提示跟着它, 不收起来
  var focused = null;
  var tip = PB.tip = {
    // rows: [{ label, value, cls }], cls 是色块的类名(可省)
    show: function (x, y, head, rows) {
      focused = null;
      if (!tipNode) { tipNode = h('div', { class: 'tip', role: 'tooltip' }); document.body.appendChild(tipNode); }
      PB.clear(tipNode);
      if (head) tipNode.appendChild(h('div', { class: 'tip-head' }, head));
      (rows || []).forEach(function (row) {
        tipNode.appendChild(h('div', { class: 'tip-row' },
          h('span', { class: 'tip-key' }, row.cls ? h('i', { class: row.cls }) : null, row.label),
          h('b', { class: row.tone || '' }, row.value)));
      });
      tipNode.classList.remove('hidden');
      var box = tipNode.getBoundingClientRect(), left = x + 14, top = y + 14;
      if (left + box.width > window.innerWidth - 8) left = x - box.width - 14;
      if (top + box.height > window.innerHeight - 8) top = y - box.height - 14;
      tipNode.style.left = Math.max(8, left) + 'px';
      tipNode.style.top = Math.max(8, top) + 'px';
    },
    hide: function () { focused = null; if (tipNode) tipNode.classList.add('hidden'); },
    // 焦点停在 node 上时出的提示: 摆在它下面; 页面滚动时跟着它挪
    showAt: function (node, head, rows) {
      var box = node.getBoundingClientRect();
      tip.show(box.left + box.width / 2, box.bottom, head, rows);
      focused = { node: node, head: head, rows: rows };
    }
  };
  // 给任意元素挂一个提示: make() 返回 { head, rows }
  PB.hint = function (node, make) {
    function show(event) {
      var info = make();
      if (!info) return;
      var x = event.clientX, y = event.clientY;
      if (event.type === 'focus' || x == null || (x === 0 && y === 0)) { tip.showAt(node, info.head, info.rows); return; }
      tip.show(x, y, info.head, info.rows);
    }
    node.addEventListener('pointerenter', show);
    node.addEventListener('pointermove', show);
    node.addEventListener('pointerleave', tip.hide);
    node.addEventListener('focus', show);
    node.addEventListener('blur', tip.hide);
    return node;
  };
  window.addEventListener('scroll', function () {
    if (focused && document.activeElement === focused.node) tip.showAt(focused.node, focused.head, focused.rows);
    else tip.hide();
  }, true);

  // ---------- 挂载: 图表要知道容器宽度, 所以等进了页面再画; 窗口变宽变窄时重画 ----------
  var mounted = [];
  charts.mount = function (node, draw) {
    node.classList.add('chart');
    mounted.push({ node: node, draw: draw, created: Date.now() });
    return node;
  };
  charts.flush = function () {
    var now = Date.now();   // 已经从页面上拿掉的图不再管; 刚建好还没放进页面的先留着
    mounted = mounted.filter(function (item) { return item.node.isConnected || (!item.done && now - item.created < 30000); });
    mounted.forEach(function (item) {
      var width = item.node.clientWidth;
      if (!width) return;
      if (item.width === width && item.done) return;
      item.width = width;
      item.done = true;
      PB.clear(item.node);
      try { item.draw(item.node, width); } catch (error) { item.node.appendChild(h('p', { class: 'note' }, '这张图画不出来: ' + error.message)); }
    });
  };
  window.addEventListener('resize', PB.debounce(function () { charts.flush(); }, 150));
  // 图的选项改了(比如换了选中的那一根): 照原来的宽度马上重画。还没画过的不用管, 进了页面画的时候自然按新的选项
  charts.redraw = function (node) {
    for (var i = 0; i < mounted.length; i++) {
      var item = mounted[i];
      if (item.node !== node) continue;
      if (!item.done || !node.isConnected) return;
      PB.clear(node);
      try { item.draw(node, item.width); } catch (error) { node.appendChild(h('p', { class: 'note' }, '这张图画不出来: ' + error.message)); }
      return;
    }
  };

  // ---------- 坐标轴刻度 ----------
  // 图上一行字大概多宽(11px 的字: 汉字约 11px, 数字和字母约 6.5px), 用来判断两处标记的字会不会叠在一起
  function textWidth(text) {
    var width = 0;
    for (var i = 0; i < String(text).length; i++) width += String(text).charCodeAt(i) > 255 ? 11 : 6.5;
    return width;
  }
  function niceStep(span, count) {
    var raw = span / Math.max(count, 1), power = Math.pow(10, Math.floor(Math.log10(raw))), unit = raw / power;
    return (unit <= 1 ? 1 : unit <= 2 ? 2 : unit <= 2.5 ? 2.5 : unit <= 5 ? 5 : 10) * power;
  }
  function ticks(low, high, count) {
    if (!(high > low)) { high = low + 1; }
    var step = niceStep(high - low, count), first = Math.ceil(low / step - 1e-9) * step, out = [];
    for (var value = first; value <= high + step * 1e-9; value += step) out.push(Math.abs(value) < step * 1e-9 ? 0 : value);
    // 步长挑得太大, 范围里只落下一个刻度(比如 -29 到 49 挑了 50, 只剩 0): 换细一点的步长再挑
    if (out.length < 2 && count < 16) return ticks(low, high, count * 2);
    return out;
  }
  // 柱状图纵轴的刻度: 有朝上的也有朝下的柱子(有赚有亏)时, 上下都要有刻度 —— 只有一边有(比如 -180 到 220 挑了 200,
  // 只剩 0 和 200)就换细一点的步长; 细一点也还是只有一边(朝下的很短)就照原来的
  function barTicks(low, high, count) {
    var out = ticks(low, high, count);
    if (low < 0 && high > 0 && !(out[0] < 0 && out[out.length - 1] > 0)) {
      var finer = ticks(low, high, count * 2);
      if (finer[0] < 0 && finer[finer.length - 1] > 0) out = finer;
    }
    return out;
  }
  function padRange(low, high, zero) {
    if (zero) { low = Math.min(low, 0); high = Math.max(high, 0); }
    if (low === high) { low -= 1; high += 1; }
    var pad = (high - low) * 0.08;
    return [low === 0 && zero ? 0 : low - pad, high === 0 && zero ? 0 : high + pad];
  }
  // 时间轴刻度: 当地的整点或整天。offset 是这段时间开头那天午夜的偏移; 中间换了夏令时的话, 后面的刻度挪到当地的整点上
  function timeTicks(low, high, offset, maxCount) {
    var span = high - low, steps = [900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800], step = steps[steps.length - 1];
    for (var i = 0; i < steps.length; i++) if (span / steps[i] <= maxCount) { step = steps[i]; break; }
    var reach = Math.max(step, 7200);           // 挪动最多两个小时: 范围两头外面的刻度也看一眼
    var out = [], first = Math.ceil((low - reach + offset) / step) * step - offset;
    for (var value = first; value <= high + reach; value += step) {
      var shifted = value - (PB.offsetAt(value, offset) - offset);
      if (shifted < low || shifted > high || out.indexOf(shifted) >= 0) continue;
      if (((shifted + PB.offsetAt(shifted, offset)) % step + step) % step) continue;    // 挪过去正好跨了切换点: 不是整点, 不要
      out.push(shifted);
    }
    return { values: out, step: step };
  }
  charts.timeTicks = timeTicks;
  charts.ticks = ticks;
  charts.barTicks = barTicks;
  charts.axisMoney = function (value) {      // 纵轴上的金额(单位 USDT, 传进来的是百万分之一)
    var usd = value / PB.MICRO, size = Math.abs(usd);
    if (size >= 1e8) return PB.fmt.num(usd / 1e8, 1) + '亿';
    if (size >= 1e4) return PB.fmt.num(usd / 1e4, size >= 1e5 ? 0 : 1) + '万';
    return PB.fmt.num(usd, size < 10 && size > 0 ? 1 : 0);
  };

  // ---------- 折线 ----------
  // options: { series: [{ name, cls, points: [[x, y], ...] }], height, zero, area, yFormat, xFormat, time: { offset },
  //            yDomain: [low, high], yTicks, head(x) -> 提示框标题, extra(index, x) -> 提示框里追加的行,
  //            gap: 相邻两个点横向隔得比这还远就断开不连(中间没有数据), gapText: 鼠标落在所有线都断开的地方时提示里写的话,
  //            marks: [{ x, label, cls }] 在这些位置画竖线(比如进场、出场), cursor() -> 现在选中的位置(画一条竖线, 之后用
  //            node.moveCursor(x) 挪), onPick(x): 点图上某处(x 是那里的横坐标) }
  // 把点按 gap 分成连着的几段(没给 gap 就是一整段)
  function pieces(points, gap) {
    if (!gap) return [points];
    var out = [], piece = [];
    points.forEach(function (point, index) {
      if (index && point[0] - points[index - 1][0] > gap) { out.push(piece); piece = []; }
      piece.push(point);
    });
    out.push(piece);
    return out;
  }
  charts.pieces = pieces;
  charts.line = function (node, options) {
    return charts.mount(node, function (root, width) {
      var series = options.series.filter(function (item) { return item.points.length; });
      var height = options.height || 220, left = 52, right = 14, top = 10, bottom = 24;
      var svg = s('svg', { width: width, height: height, viewBox: '0 0 ' + width + ' ' + height, role: 'img', 'aria-label': options.label || '折线图' });
      root.appendChild(svg);
      if (!series.length) { svg.appendChild(s('text', { x: width / 2, y: height / 2, 'text-anchor': 'middle' }, '没有数据')); return; }
      var xLow = Infinity, xHigh = -Infinity, yLow = Infinity, yHigh = -Infinity;
      for (var si = 0; si < series.length; si++) {
        var pts = series[si].points;
        for (var pi = 0; pi < pts.length; pi++) {
          var pt = pts[pi];
          if (pt[0] < xLow) xLow = pt[0];
          if (pt[0] > xHigh) xHigh = pt[0];
          if (pt[1] < yLow) yLow = pt[1];
          if (pt[1] > yHigh) yHigh = pt[1];
        }
      }
      if (options.xDomain) { xLow = options.xDomain[0]; xHigh = options.xDomain[1]; }
      if (xLow === xHigh) { xLow -= 1; xHigh += 1; }
      var domain = options.yDomain || padRange(yLow, yHigh, options.zero);
      var yTicks = options.yTicks || ticks(domain[0], domain[1], Math.max(2, Math.round(height / 55)));
      if (!options.yDomain) { domain = [Math.min(domain[0], yTicks[0]), Math.max(domain[1], yTicks[yTicks.length - 1])]; }
      var plotW = width - left - right, plotH = height - top - bottom;
      function px(x) { return left + (x - xLow) / (xHigh - xLow) * plotW; }
      function py(y) { return top + (1 - (y - domain[0]) / (domain[1] - domain[0])) * plotH; }
      var yFormat = options.yFormat || String;

      yTicks.forEach(function (value) {
        var y = Math.round(py(value)) + 0.5;
        svg.appendChild(s('line', { class: value === 0 && options.zero ? 'axisline' : 'gridline', x1: left, x2: width - right, y1: y, y2: y }));
        svg.appendChild(s('text', { x: left - 8, y: y + 4, 'text-anchor': 'end' }, yFormat(value)));
      });
      var xLabels;
      if (options.time) {
        var tt = timeTicks(xLow, xHigh, options.time.offset || 0, Math.max(2, Math.floor(plotW / 70)));
        xLabels = tt.values.map(function (value) {
          return { x: value, text: tt.step >= 86400 ? PB.fmt.monthDay(value, options.time.offset) : PB.fmt.clock(value, options.time.offset) };
        });
      } else {
        xLabels = ticks(xLow, xHigh, Math.max(2, Math.floor(plotW / 70))).map(function (value) {
          return { x: value, text: (options.xFormat || String)(value) };
        });
      }
      xLabels.forEach(function (item) {
        if (item.x < xLow || item.x > xHigh) return;
        svg.appendChild(s('text', { x: px(item.x), y: height - 6, 'text-anchor': 'middle' }, item.text));
      });

      series.forEach(function (item) {
        // 一段一段地画: 断开的地方不连线; 只有一个点的一段画成一个圆点(零长度的线段配圆头)
        var parts = pieces(item.points, options.gap), path = '', fill = '';
        var base = py(Math.max(domain[0], Math.min(domain[1], 0)));
        parts.forEach(function (piece) {
          var line = piece.map(function (point, index) { return (index ? 'L' : 'M') + px(point[0]).toFixed(1) + ' ' + py(point[1]).toFixed(1); }).join('');
          path += line + (piece.length === 1 ? 'h0' : '');
          var first = piece[0], last = piece[piece.length - 1];
          fill += line + 'L' + px(last[0]).toFixed(1) + ' ' + base.toFixed(1) + 'L' + px(first[0]).toFixed(1) + ' ' + base.toFixed(1) + 'Z';
        });
        if (options.area && series.length === 1) {
          svg.appendChild(s('path', { class: 'fill-' + item.cls, 'fill-opacity': 0.1, stroke: 'none', d: fill }));
        }
        svg.appendChild(s('path', { class: 'stroke-' + item.cls, d: path, fill: 'none', 'stroke-width': 2, 'stroke-linejoin': 'round', 'stroke-linecap': 'round' }));
        var end = item.points[item.points.length - 1];
        svg.appendChild(s('circle', { class: 'fill-' + item.cls + ' dot-ring', cx: px(end[0]), cy: py(end[1]), r: 4 }));
        if (options.endLabels) {
          svg.appendChild(s('text', { class: 'label-strong', x: Math.min(px(end[0]) + 8, width - 2), y: py(end[1]) - 8, 'text-anchor': 'end' }, item.name));
        }
      });

      // 标出来的几个位置(进场、出场、回撤的高点和最低点……): 一条竖线, 顶上写字。
      // 两处挨得近、字会叠在一起时, 后一处的字往下挪一行
      var placed = [];
      (options.marks || []).forEach(function (mark) {
        if (mark.x == null || mark.x < xLow || mark.x > xHigh) return;
        var mx = Math.round(px(mark.x)) + 0.5, flip = mx > left + plotW - 40, width = textWidth(mark.label);
        var x0 = flip ? mx - 4 - width : mx + 4, x1 = x0 + width, row = 0;
        while (placed.some(function (box) { return box.row === row && x0 < box.x1 + 6 && x1 > box.x0 - 6; })) row++;
        placed.push({ x0: x0, x1: x1, row: row });
        svg.appendChild(s('line', { class: 'mark-line ' + (mark.cls || ''), x1: mx, x2: mx, y1: top, y2: top + plotH }));
        svg.appendChild(s('text', { class: 'mark-text', x: flip ? mx - 4 : mx + 4, y: top + 11 + row * 13, 'text-anchor': flip ? 'end' : 'start' }, mark.label));
      });
      // 现在选中的位置(比如回放的滑块停在哪一秒)
      if (options.cursor) {
        var cursor = s('line', { class: 'cursor-line', y1: top, y2: top + plotH });
        root.moveCursor = function (x) {
          if (x == null || x < xLow || x > xHigh) { cursor.classList.add('hidden'); return; }
          var cx = Math.round(px(x)) + 0.5;
          cursor.setAttribute('x1', cx);
          cursor.setAttribute('x2', cx);
          cursor.classList.remove('hidden');
        };
        svg.appendChild(cursor);
        root.moveCursor(options.cursor());
      }
      // 十字准线: 鼠标只需要对准某个时间, 不用对准线
      var cross = s('line', { class: 'crosshair hidden', y1: top, y2: top + plotH });
      var dots = series.map(function (item) { return s('circle', { class: 'fill-' + item.cls + ' dot-ring hidden', r: 4 }); });
      svg.appendChild(cross);
      dots.forEach(function (dot) { svg.appendChild(dot); });
      function nearest(points, x) {
        var low = 0, high = points.length - 1;
        while (high - low > 1) { var middle = (low + high) >> 1; if (points[middle][0] < x) low = middle; else high = middle; }
        return Math.abs(points[low][0] - x) <= Math.abs(points[high][0] - x) ? low : high;
      }
      function move(event) {
        var box = svg.getBoundingClientRect();
        var x = xLow + (PB.clamp(event.clientX - box.left, left, left + plotW) - left) / plotW * (xHigh - xLow);
        var picked = series.map(function (item) {
          var index = nearest(item.points, x), point = item.points[index];
          return { index: index, point: point, dist: Math.abs(point[0] - x) };
        });
        var anchor = null, anchorIndex = 0, bestDist = Infinity;
        picked.forEach(function (entry) {
          if (options.gap && entry.dist > options.gap) return;
          if (entry.dist < bestDist) {
            bestDist = entry.dist;
            anchor = entry.point[0];
            anchorIndex = entry.index;
          }
        });
        var rows = [];
        series.forEach(function (item, position) {
          var entry = picked[position], index = entry.index, point = entry.point;
          var missing = anchor == null;
          if (!missing && series.length > 1) {
            index = nearest(item.points, anchor);
            point = item.points[index];
            var pts = item.points, firstX = pts[0][0], lastX = pts[pts.length - 1][0];
            if (options.gap) missing = Math.abs(point[0] - anchor) > options.gap * 0.5 && Math.abs(point[0] - anchor) > 1e-6;
            else missing = anchor < firstX || anchor > lastX;
          } else if (!missing && options.gap && entry.dist > options.gap) {
            missing = true;
          }
          // 鼠标落在这条线断开的地方(或这段时间内没有点): 这条线这里没有数, 不拿旁边的数冒充
          if (missing) {
            dots[position].classList.add('hidden');
            rows.push({ label: item.name, value: '–', cls: 'bg-' + item.cls });
            return;
          }
          dots[position].setAttribute('cx', px(point[0]));
          dots[position].setAttribute('cy', py(point[1]));
          dots[position].classList.remove('hidden');
          rows.push({ label: item.name, value: (options.valueFormat || yFormat)(point[1]), cls: 'bg-' + item.cls });
        });
        var blank = anchor == null;           // 所有线在这里都断开了: 十字线停在鼠标所在的那一格
        if (blank) { anchor = Math.round(x / options.gap) * options.gap; anchorIndex = -1; }
        var cx = Math.round(px(anchor)) + 0.5;
        cross.setAttribute('x1', cx);
        cross.setAttribute('x2', cx);
        cross.classList.remove('hidden');
        if (blank && options.gapText) rows.push({ label: options.gapText, value: '' });
        else if (options.extra) rows = rows.concat(options.extra(anchorIndex, anchor) || []);
        tip.show(event.clientX, event.clientY, options.head ? options.head(anchor, anchorIndex) : '', rows);
      }
      function leave() {
        cross.classList.add('hidden');
        dots.forEach(function (dot) { dot.classList.add('hidden'); });
        tip.hide();
      }
      var hit = s('rect', { class: 'hit', x: left, y: top, width: plotW, height: plotH });
      hit.addEventListener('pointermove', move);
      hit.addEventListener('pointerdown', move);
      hit.addEventListener('pointerleave', leave);
      if (options.onPick) {
        hit.style.cursor = 'pointer';
        hit.addEventListener('click', function (event) {
          var box = svg.getBoundingClientRect();
          options.onPick(xLow + (PB.clamp(event.clientX - box.left, left, left + plotW) - left) / plotW * (xHigh - xLow));
        });
      }
      svg.appendChild(hit);
    });
  };

  // ---------- 柱状(以 0 为基线, 正的朝上负的朝下) ----------
  // options: { items: [{ label, value, cls, head, rows, marked, keep, part, partCls }], height, yFormat, tone: 'sign' | 类名, labels: true 在柱顶标数值,
  //            labelMin: 柱位窄于这么多像素就不标数值, xLabels: 'all' | 'sparse' | 'none', labelWidth: 横轴一个标签至少占几像素(默认 64),
  //            labelEnd: true 横轴标签隔几个标一个时从最后一根数起, guide: 在这个数的高度画一条虚线(比如平均), onClick(item) }
  // marked 的柱位垫一块浅底色(比如"正在看的日子"); part: 柱子里从底下算起的一部分(朝上的柱子才有), 用 partCls(默认 fill-pre)另画一段
  function barPath(x, y0, y1, width) {
    var radius = Math.min(4, width / 2, Math.abs(y1 - y0)), up = y1 < y0, r = up ? -radius : radius;
    return 'M' + x + ' ' + y0 + 'V' + (y1 - r) + 'Q' + x + ' ' + y1 + ' ' + (x + radius) + ' ' + y1 +
      'H' + (x + width - radius) + 'Q' + (x + width) + ' ' + y1 + ' ' + (x + width) + ' ' + (y1 - r) + 'V' + y0 + 'Z';
  }
  charts.bars = function (node, options) {
    return charts.mount(node, function (root, width) {
      var items = options.items, height = options.height || 180;
      var left = options.left == null ? 52 : options.left, right = 10, top = options.labels ? 20 : 10;
      var bottom = options.xLabels === 'none' ? 8 : 24;
      var svg = s('svg', { width: width, height: height, viewBox: '0 0 ' + width + ' ' + height, role: 'img', 'aria-label': options.label || '柱状图' });
      root.appendChild(svg);
      if (!items.length) { svg.appendChild(s('text', { x: width / 2, y: height / 2, 'text-anchor': 'middle' }, '没有数据')); return; }
      var min = Infinity, max = -Infinity, any = false;
      for (var bi = 0; bi < items.length; bi++) {
        var v = items[bi].value;
        if (v == null || v !== v) continue;
        if (!any || v < min) min = v;
        if (!any || v > max) max = v;
        any = true;
      }
      if (options.guide != null) {
        if (!any || options.guide < min) min = options.guide;
        if (!any || options.guide > max) max = options.guide;
      }
      var domain = padRange(min, max, true);
      var yTicks = barTicks(domain[0], domain[1], Math.max(2, Math.round(height / 55)));
      domain = [Math.min(domain[0], yTicks[0]), Math.max(domain[1], yTicks[yTicks.length - 1])];
      var plotW = width - left - right, plotH = height - top - bottom;
      var band = plotW / items.length, barW = Math.max(1, Math.min(24, band - (band > 6 ? 2 : band > 3 ? 1 : 0)));
      function py(y) { return top + (1 - (y - domain[0]) / (domain[1] - domain[0])) * plotH; }
      var yFormat = options.yFormat || String, zero = Math.round(py(0)) + 0.5;
      items.forEach(function (item, index) {
        if (item.marked) svg.appendChild(s('rect', { class: 'bar-mark', x: left + band * index, y: top, width: band, height: plotH }));
      });
      yTicks.forEach(function (value) {
        var y = Math.round(py(value)) + 0.5;
        if (value !== 0) svg.appendChild(s('line', { class: 'gridline', x1: left, x2: width - right, y1: y, y2: y }));
        if (left > 0) svg.appendChild(s('text', { x: left - 8, y: y + 4, 'text-anchor': 'end' }, yFormat(value)));
      });
      var every = options.xLabels === 'all' ? 1 : Math.max(1, Math.ceil(items.length / Math.max(1, Math.floor(plotW / (options.labelWidth || 64)))));
      items.forEach(function (item, index) {
        var x = left + band * index + (band - barW) / 2, y = py(item.value);
        var cls = item.cls || (options.tone === 'sign' || !options.tone ? (item.value >= 0 ? 'fill-gain' : 'fill-loss') : options.tone);
        var bar = null, part = null;
        if (item.value !== 0) {
          bar = s('path', { class: cls, d: barPath(+x.toFixed(2), zero, +y.toFixed(2), +barW.toFixed(2)) });
          svg.appendChild(bar);
        }
        // 柱子里的一部分(比如成交额里开盘前成交的): 从底下叠一段别的颜色, 和上面那段之间空 2px; 整根都是的就整根换色
        if (item.part > 0 && item.value > 0) {
          var partY = py(Math.min(item.part, item.value)), partCls = item.partCls || 'fill-pre';
          if (item.part >= item.value || zero - partY < 3) {
            part = s('path', { class: partCls, d: barPath(+x.toFixed(2), zero, +Math.min(partY, zero - 1).toFixed(2), +barW.toFixed(2)) });
            if (item.part >= item.value && bar) { svg.removeChild(bar); bar = null; }
          } else {
            part = s('rect', { class: partCls, x: +x.toFixed(2), y: +partY.toFixed(2), width: +barW.toFixed(2), height: +(zero - partY).toFixed(2) });
          }
          svg.appendChild(part);
          if (bar && zero - partY >= 3) svg.appendChild(s('line', { class: 'bar-sep', x1: +x.toFixed(2), x2: +(x + barW).toFixed(2), y1: +partY.toFixed(2), y2: +partY.toFixed(2) }));
        }
        if (options.labels && item.text && band >= (options.labelMin || 0)) {
          svg.appendChild(s('text', { class: 'label-strong', x: x + barW / 2, y: (item.value >= 0 ? y - 5 : y + 13), 'text-anchor': 'middle' }, item.text));
        }
        if (options.xLabels !== 'none' && item.label && (options.labelEnd ? items.length - 1 - index : index) % every === 0) {
          // 柱位太窄放不下完整的名字时, 用短名
          svg.appendChild(s('text', { x: x + barW / 2, y: height - 6, 'text-anchor': 'middle' }, band < 72 && item.short ? item.short : item.label));
        }
        // 命中区比柱子大: 整个柱位都算
        // keep: 重画这张图时焦点留在同一根柱子上(见 ui.keepFocus)
        var hit = s('rect', { class: 'hit', x: left + band * index, y: top, width: band, height: plotH, tabindex: options.onClick ? 0 : null, 'data-keep': item.keep || null });
        function show(event) {
          if (bar) bar.classList.add('bar-hover');
          if (part) part.classList.add('bar-hover');
          var rows = item.rows || [{ label: options.name || '数值', value: (options.valueFormat || yFormat)(item.value) }];
          if (event.type === 'focus' || event.clientX == null) { tip.showAt(hit, item.head || item.label, rows); return; }
          tip.show(event.clientX, event.clientY, item.head || item.label, rows);
        }
        function hide() { if (bar) bar.classList.remove('bar-hover'); if (part) part.classList.remove('bar-hover'); tip.hide(); }
        hit.addEventListener('pointermove', show);
        hit.addEventListener('pointerleave', hide);
        if (options.onClick) {
          hit.style.cursor = 'pointer';
          // 用键盘走到这根柱子上: 和鼠标停上去一样, 柱子变色、出提示; 按回车或空格等于点它
          hit.setAttribute('role', 'button');
          hit.setAttribute('aria-label', (item.head || item.label) + ' ' + (item.text || (options.valueFormat || yFormat)(item.value)));
          hit.addEventListener('focus', show);
          hit.addEventListener('blur', hide);
          hit.addEventListener('click', function () { options.onClick(item); });
          hit.addEventListener('keydown', function (event) {
            if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); options.onClick(item); }
          });
        }
        svg.appendChild(hit);
      });
      svg.appendChild(s('line', { class: 'axisline', x1: left, x2: width - right, y1: zero, y2: zero }));
      if (options.guide != null) {
        var guide = Math.round(py(options.guide)) + 0.5;
        svg.appendChild(s('line', { class: 'guide', x1: left, x2: width - right, y1: guide, y2: guide }));
      }
    });
  };

  // ---------- 一天的走势: 每一轮一根, 从开盘价到收盘价 ----------
  // options: { slots, first, interval, offset, items: [null | { open, close, cls }](按第几轮排, 没有价格的是 null),
  //            bands: [{ from, to, cls, label }] 标出来的几段(底色, 上面写字), shade: { from, to } 只看的那个钟点(浅底色),
  //            selected: 选中的第几轮, now: 现在走到第几轮(小数; 今天才有), height: 价格那一块多高,
  //            lane: { label, values: [盈亏 | null] } 下面再加一条(标记的地址每一轮的盈亏, 赚的朝上、亏的朝下),
  //            label, hint(index) -> { head, rows } 提示框, onPick(index) 点一根, onOpen(index) 双击一根 }
  // 画好以后 node.slotPoint(index) 是那一根在屏幕上的位置(键盘换一轮时提示框跟过去), node.selectSlot(index) 换选中的一轮,
  // node.moveNow(now) 挪"现在"那条线; 别的选项(底色、只看的钟点)改了用 charts.redraw(node) 重画
  var candleGradSeq = 0;
  charts.candles = function (node, options) {
    return charts.mount(node, function (root, width) {
      var slots = options.slots, lane = options.lane, priceH = options.height || 240;
      var left = 60, right = 12, top = 38, bottom = 24, laneGap = lane ? 14 : 0, laneH = lane ? 60 : 0;
      var height = top + priceH + laneGap + laneH + bottom, plotW = width - left - right;
      var svg = s('svg', { width: width, height: height, viewBox: '0 0 ' + width + ' ' + height, role: 'img', 'aria-label': options.label || '走势图' });
      root.appendChild(svg);
      var min = Infinity, max = -Infinity, any = false;
      for (var ci = 0; ci < options.items.length; ci++) {
        var citem = options.items[ci];
        if (!citem) continue;
        if (!any || citem.open < min) min = citem.open;
        if (citem.open > max) max = citem.open;
        if (citem.close < min) min = citem.close;
        if (citem.close > max) max = citem.close;
        any = true;
      }
      if (!any) { svg.appendChild(s('text', { x: width / 2, y: height / 2, 'text-anchor': 'middle' }, '没有价格数据')); return; }
      var domain = padRange(min, max, false);
      var yTicks = ticks(domain[0], domain[1], Math.max(2, Math.round(priceH / 50)));
      domain = [Math.min(domain[0], yTicks[0]), Math.max(domain[1], yTicks[yTicks.length - 1])];
      var step = yTicks.length > 1 ? yTicks[1] - yTicks[0] : 1, digits = step >= 1 ? 0 : step >= 0.1 ? 1 : 2;
      var slotW = plotW / slots, bodyW = Math.max(1, Math.min(9, slotW * 0.72));
      function at(index) { return left + index * slotW; }
      function mid(index) { return left + (index + 0.5) * slotW; }
      function py(value) { return top + (1 - (value - domain[0]) / (domain[1] - domain[0])) * priceH; }
      var bottomY = top + priceH + laneGap + laneH;

      // 连涨/连跌背景渐变定义(顶部略浓、底部渐隐, 浅深色双主题均有层次)
      var gid = ++candleGradSeq;
      var defs = s('defs');
      function makeGrad(id, cls) {
        var g = s('linearGradient', { id: id, x1: '0', y1: '0', x2: '0', y2: '1' });
        g.appendChild(s('stop', { offset: '0%', class: 'run-stop-top ' + cls }));
        g.appendChild(s('stop', { offset: '100%', class: 'run-stop-bot ' + cls }));
        return g;
      }
      defs.appendChild(makeGrad('pb-rg-up-' + gid, 'up'));
      defs.appendChild(makeGrad('pb-rg-down-' + gid, 'down'));
      svg.appendChild(defs);

      // 只看的钟点、标出来的几段: 底色垫在最下面(滚动 24H 跨零点拆分的边界小时可能分成两段)
      if (options.shade) {
        var shades = Array.isArray(options.shade) ? options.shade : [options.shade];
        shades.forEach(function (seg) {
          svg.appendChild(s('rect', { class: 'hour-band', x: at(seg.from), y: top, width: (seg.to - seg.from + 1) * slotW, height: bottomY - top }));
        });
      }
      // faint: 段太碎时只垫淡淡的底色, 别的轮次也不淡下去(也不写角标, 见 rounds.js)
      var bands = options.bands || [], inBand = new Set(), faint = bands.some(function (band) { return band.faint; });
      var bandRefs = [];
      bands.forEach(function (band) {
        var bx = at(band.from), bw = Math.max(2, (band.to - band.from + 1) * slotW);
        var bNodes = [];
        var rectAttrs = { class: 'run-band ' + band.cls + (band.faint ? ' faint' : ''), x: bx.toFixed(2), y: top, width: bw.toFixed(2), height: priceH };
        if (!band.faint) rectAttrs.fill = 'url(#pb-rg-' + band.cls + '-' + gid + ')';
        bNodes.push(svg.appendChild(s('rect', rectAttrs)));
        if (!band.faint) {
          bNodes.push(svg.appendChild(s('line', { class: 'run-band-edge ' + band.cls, x1: (Math.round(bx) + 0.5), x2: (Math.round(bx) + 0.5), y1: top, y2: top + priceH })));
          bNodes.push(svg.appendChild(s('line', { class: 'run-band-edge ' + band.cls, x1: (Math.round(bx + bw) + 0.5), x2: (Math.round(bx + bw) + 0.5), y1: top, y2: top + priceH })));
          bNodes.push(svg.appendChild(s('rect', { class: 'run-band-cap ' + band.cls, x: bx.toFixed(2), y: top, width: bw.toFixed(2), height: 3, rx: 1.5 })));
        }
        bandRefs.push({ from: band.from, to: band.to, nodes: bNodes });
        for (var i = band.from; i <= band.to; i++) inBand.add(i);
      });
      yTicks.forEach(function (value) {
        var y = Math.round(py(value)) + 0.5;
        svg.appendChild(s('line', { class: 'gridline', x1: left, x2: width - right, y1: y, y2: y }));
        svg.appendChild(s('text', { x: left - 8, y: y + 4, 'text-anchor': 'end' }, PB.fmt.num(value, digits)));
      });
      var span = timeTicks(options.first, options.first + slots * options.interval, options.offset || 0, Math.max(2, Math.floor(plotW / 56)));
      span.values.forEach(function (value) {
        var x = left + (value - options.first) / options.interval * slotW, text = PB.fmt.clock(value, options.offset || 0), half = textWidth(text) / 2;
        if (x - half < 0 || x + half > width) return;      // 最右边那一刻(第二天的 00:00)写不下就不写
        svg.appendChild(s('text', { x: x, y: height - 6, 'text-anchor': 'middle' }, text));
      });
      // 每一轮一根: 开盘价到收盘价(平局开收盘同价时画加粗横杠并加圆点标出, 避免淹没在 288 根里); 标出了几段时, 别的轮次淡下去
      var candleAt = {}, pinAt = {};
      options.items.forEach(function (item, index) {
        if (!item) return;
        var y1 = py(item.open), y2 = py(item.close), spanY = Math.abs(y2 - y1), isTie = item.cls === 'tie';
        var tall = Math.max(isTie ? 3 : 1, spanY);
        var y = isTie && spanY < 3 ? y1 - 1.5 : Math.min(y1, y2);
        var cls = 'candle ' + item.cls + (bands.length && !faint && !inBand.has(index) ? ' dim' : '');
        candleAt[index] = svg.appendChild(s('rect', { class: cls, x: (mid(index) - bodyW / 2).toFixed(2), y: y.toFixed(2), width: bodyW.toFixed(2), height: tall.toFixed(2) }));
        if (isTie) {
          pinAt[index] = svg.appendChild(s('circle', { class: 'tie-pin', cx: mid(index).toFixed(2), cy: y1.toFixed(2), r: Math.max(2.4, Math.min(3.4, bodyW * 0.65)).toFixed(2) }));
        } else if (item.tight) {
          candleAt[index].classList.add('tight');
          var tcx = mid(index), tcy = (y1 + y2) / 2, tr = Math.max(3.2, Math.min(4.4, bodyW * 0.85));
          var tpts = tcx.toFixed(2) + ',' + (tcy - tr).toFixed(2) + ' ' + (tcx + tr).toFixed(2) + ',' + tcy.toFixed(2) + ' ' +
            tcx.toFixed(2) + ',' + (tcy + tr).toFixed(2) + ' ' + (tcx - tr).toFixed(2) + ',' + tcy.toFixed(2);
          pinAt[index] = svg.appendChild(s('polygon', { class: 'tight-pin', points: tpts }));
        }
      });
      // 下面一条: 标记的地址每一轮的盈亏
      if (lane) {
        var laneTop = top + priceH + laneGap, zero = laneTop + laneH / 2, biggest = 0;
        lane.values.forEach(function (value) { if (value) biggest = Math.max(biggest, Math.abs(value)); });
        svg.appendChild(s('line', { class: 'axisline', x1: left, x2: width - right, y1: Math.round(zero) + 0.5, y2: Math.round(zero) + 0.5 }));
        svg.appendChild(s('text', { x: left - 8, y: zero + 4, 'text-anchor': 'end' }, lane.label));
        lane.values.forEach(function (value, index) {
          if (!value || !biggest) return;
          var tall = Math.max(1, Math.abs(value) / biggest * (laneH / 2 - 3));
          svg.appendChild(s('rect', { class: value > 0 ? 'fill-gain' : 'fill-loss', x: (mid(index) - bodyW / 2).toFixed(2), y: (value > 0 ? zero - tall : zero).toFixed(2),
            width: bodyW.toFixed(2), height: tall.toFixed(2) }));
        });
      }
      // 选中的那一轮: 那一根描边、一条竖线; 同步高亮它所在的连涨/连跌区段与顶部胶囊
      var cursor = s('line', { class: 'cursor-line hidden', y1: top, y2: bottomY });
      svg.appendChild(cursor);
      function markBandState(clsName, check) {
        bandRefs.forEach(function (ref) {
          var hit = check(ref);
          ref.nodes.forEach(function (el) { el.classList.toggle(clsName, hit); });
        });
      }
      root.selectSlot = function (index) {
        var old = candleAt[options.selected];
        if (old) old.classList.remove('sel');
        options.selected = index;
        var shown = index != null, chosen = shown ? candleAt[index] : null, sx = shown ? Math.round(mid(index)) + 0.5 : 0;
        if (chosen) chosen.classList.add('sel');
        cursor.classList.toggle('hidden', !shown);
        cursor.setAttribute('x1', sx);
        cursor.setAttribute('x2', sx);
        markBandState('is-active', function (ref) { return shown && index >= ref.from && index <= ref.to; });
      };
      root.hoverBand = function (from, to) {
        markBandState('is-hover', function (ref) { return from != null && ref.from === from && ref.to === to; });
      };
      var hoveredSlot = null;
      root.hoverSlot = function (index) {
        if (hoveredSlot === index) return;
        if (hoveredSlot != null) {
          if (candleAt[hoveredSlot]) candleAt[hoveredSlot].classList.remove('is-hover');
          if (pinAt[hoveredSlot]) pinAt[hoveredSlot].classList.remove('is-hover');
        }
        hoveredSlot = index != null ? index : null;
        if (hoveredSlot != null) {
          if (candleAt[hoveredSlot]) candleAt[hoveredSlot].classList.add('is-hover');
          if (pinAt[hoveredSlot]) pinAt[hoveredSlot].classList.add('is-hover');
        }
      };
      // "现在"那条线: 一直放着, 不在这一天里就藏起来; 时间走了只挪它(root.moveNow), 不用整张重画
      var nowLine = s('line', { class: 'now-line', y1: top, y2: bottomY }), nowText = s('text', { class: 'now-text', y: bottomY - 4 }, '现在');
      svg.appendChild(nowLine);
      svg.appendChild(nowText);
      root.moveNow = function (now) {
        options.now = now;
        var shown = now != null && now >= 0 && now <= slots, nx = shown ? Math.round(at(now)) + 0.5 : 0;
        nowLine.classList.toggle('hidden', !shown);
        nowText.classList.toggle('hidden', !shown);
        nowLine.setAttribute('x1', nx);
        nowLine.setAttribute('x2', nx);
        nowText.setAttribute('x', nx + 4);
      };
      root.moveNow(options.now);
      // 鼠标: 对准哪个时间就是哪一轮(不用对准那一根)
      var cross = s('line', { class: 'crosshair hidden', y1: top, y2: bottomY });
      svg.appendChild(cross);
      function slotOf(event) {
        var box = svg.getBoundingClientRect();
        return Math.max(0, Math.min(slots - 1, Math.floor((event.clientX - box.left - left) / slotW)));
      }
      function move(event) {
        var index = slotOf(event), cx = Math.round(mid(index)) + 0.5;
        cross.setAttribute('x1', cx);
        cross.setAttribute('x2', cx);
        cross.classList.remove('hidden');
        var info = options.hint ? options.hint(index) : null;
        if (info) tip.show(event.clientX, event.clientY, info.head, info.rows); else tip.hide();
      }
      var hit = s('rect', { class: 'hit', x: left, y: top, width: plotW, height: bottomY - top });
      hit.addEventListener('pointermove', move);
      hit.addEventListener('pointerdown', move);
      hit.addEventListener('pointerleave', function () { cross.classList.add('hidden'); tip.hide(); });
      if (options.onPick) {
        hit.style.cursor = 'pointer';
        hit.addEventListener('click', function (event) { options.onPick(slotOf(event)); });
      }
      if (options.onOpen) hit.addEventListener('dblclick', function (event) { options.onOpen(slotOf(event)); });
      svg.appendChild(hit);

      // 标出来的几段顶部彩色胶囊角标(如 "▲ 涨 7" / "▼ 跌 6", 窄屏压缩为 "▲7"/"▼6"); 放在 hit 之上以便直接点击定位
      var placed = [], tight = width < 520;
      bands.forEach(function (band, bIdx) {
        if (!band.label) return;
        var numMatch = String(band.label).match(/\d+/);
        var arrow = band.cls === 'up' ? '▲' : '▼';
        var pillText = tight && numMatch ? (arrow + numMatch[0]) : (arrow + ' ' + band.label);
        var pillW = Math.max(tight ? 26 : 44, textWidth(pillText) + (tight ? 10 : 14));
        var half = pillW / 2;
        var rawCenter = (at(band.from) + at(band.to + 1)) / 2;
        var center = Math.max(left + half + 1, Math.min(width - right - half - 1, rawCenter));
        for (var row = 0; row < 2; row++) {
          if (placed.some(function (box) { return box.row === row && center - half < box.x1 + 3 && center + half > box.x0 - 3; })) continue;
          placed.push({ x0: center - half, x1: center + half, row: row });
          var pillH = 16, pyTop = top - pillH - 4 - row * 17;
          var g = s('g', { class: 'run-tag ' + band.cls + (options.onPick ? ' clickable' : '') });
          g.appendChild(s('rect', { class: 'run-pill', x: (center - half).toFixed(1), y: pyTop.toFixed(1), width: pillW.toFixed(1), height: pillH, rx: 8, ry: 8 }));
          g.appendChild(s('text', { class: 'run-label ' + band.cls, x: center.toFixed(1), y: (pyTop + 11.5).toFixed(1), 'text-anchor': 'middle' }, pillText));
          if (options.onPick) {
            (function (targetSlot) {
              g.addEventListener('click', function (ev) { ev.stopPropagation(); options.onPick(targetSlot); });
            })(band.from);
          }
          svg.appendChild(g);
          if (bandRefs[bIdx]) bandRefs[bIdx].nodes.push(g);
          break;
        }
      });
      root.selectSlot(options.selected);

      root.slotPoint = function (index) {
        var box = svg.getBoundingClientRect(), item = options.items[index];
        return { x: box.left + mid(index), y: box.top + (item ? py(Math.max(item.open, item.close)) : top + priceH / 2) };
      };
    });
  };

  // ---------- 迷你图(表格里用, 固定尺寸, 不用挂载) ----------
  // values 里的 null 表示这一格没有数据
  charts.spark = function (values, options) {
    options = options || {};
    var width = options.width || 84, height = options.height || 22;
    var svg = s('svg', { class: 'spark', width: width, height: height, viewBox: '0 0 ' + width + ' ' + height, 'aria-hidden': 'true' });
    var low = 0, high = 0, any = false, last = 0;
    for (var si = 0; si < values.length; si++) {
      var val = values[si];
      if (val == null || val !== val) continue;
      if (val < low) low = val;
      if (val > high) high = val;
      last = val;
      any = true;
    }
    if (!any) return svg;
    if (low === high) high = low + 1;
    function py(value) { return 1 + (1 - (value - low) / (high - low)) * (height - 2); }
    if (options.kind === 'line') {
      var step = values.length > 1 ? (width - 2) / (values.length - 1) : 0, path = '', started = false;
      values.forEach(function (value, index) {
        if (value == null) return;
        path += (started ? 'L' : 'M') + (1 + step * index).toFixed(1) + ' ' + py(value).toFixed(1);
        started = true;
      });
      svg.appendChild(s('line', { class: 'gridline', x1: 0, x2: width, y1: py(0), y2: py(0) }));
      var tone = options.cls ? 'stroke-' + options.cls : (last >= 0 ? 'stroke-gain' : 'stroke-loss');
      svg.appendChild(s('path', { class: tone, d: path, fill: 'none', 'stroke-width': 1.5, 'stroke-linejoin': 'round', 'stroke-linecap': 'round' }));
    } else {
      var band = width / values.length, barW = Math.max(1, Math.min(10, band - 1)), zero = py(0);
      values.forEach(function (value, index) {
        if (value == null || value === 0) return;
        var y = py(value);
        svg.appendChild(s('rect', {
          class: value > 0 ? 'fill-gain' : 'fill-loss', x: (band * index + (band - barW) / 2).toFixed(1), width: barW.toFixed(1),
          y: Math.min(y, zero).toFixed(1), height: Math.max(1, Math.abs(zero - y)).toFixed(1), rx: Math.min(1.5, barW / 2)
        }));
      });
      svg.appendChild(s('line', { class: 'gridline', x1: 0, x2: width, y1: zero, y2: zero }));
    }
    return svg;
  };
})();
