// 轮次复盘: 一天的轮次地图(每一轮涨还是跌), 以及单独一轮里谁赚谁亏。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  function sideName(win) { return win === 0 ? 'Up' : win === 1 ? 'Down' : win === 2 ? '平局' : '未结算'; }
  function btc(value) { return value == null ? '–' : fmt.num(value, 2); }
  function span(start, offset, interval) { return fmt.clock(start, offset) + '–' + fmt.clock(start + interval, offset); }
  function change(round) {
    var D = PB.D;
    return round[D.startPrice] != null && round[D.endPrice] != null ? round[D.endPrice] - round[D.startPrice] : null;
  }
  function changeNode(delta) {
    if (delta == null) return h('span', { class: 'muted' }, '–');
    return h('span', { class: 'num ' + ui.tone(delta) }, (delta > 0 ? '+' : '') + fmt.num(delta, 2));
  }
  // 价格走势的每一格: 第 0 格是开盘前, 后面把一轮均分成 10 格
  function bucketLabel(index, interval) {
    if (index === 0) return '开盘前';
    var step = interval / 10;
    function clock(seconds) { return Math.floor(seconds / 60) + ':' + PB.pad(Math.round(seconds % 60)); }
    return clock(step * (index - 1)) + '–' + clock(step * index);
  }
  function pathChart(node, path, interval, height) {
    var step = interval / 10, points = [];
    (path || []).forEach(function (price, index) {
      if (price != null) points.push([index === 0 ? -step / 2 : step * (index - 0.5), price]);
    });
    return PB.charts.line(node, {
      label: 'Up 的成交均价', height: height || 200, series: [{ name: 'Up 价格', cls: 'up', points: points }],
      xDomain: [-step, interval], yDomain: [0, 1], yTicks: [0, 0.25, 0.5, 0.75, 1],
      yFormat: function (value) { return value.toFixed(2); }, valueFormat: function (value) { return value.toFixed(3); },
      xFormat: function (seconds) { return seconds < 0 ? '开盘前' : Math.floor(seconds / 60) + ':' + PB.pad(Math.round(seconds % 60)); },
      head: function (x) { return bucketLabel(x < 0 ? 0 : Math.floor(x / step) + 1, interval); },
      extra: function (index, x) { return [{ label: 'Down 价格', value: (1 - points[index][1]).toFixed(3) }]; }
    });
  }

  // =====================================================================
  // 一天的轮次地图
  // =====================================================================
  var mapState = { selected: null, date: null, sort: 'start', dir: 'desc', page: 1, size: 50 };

  function dayStats(day) {
    var D = PB.D, out = { up: 0, down: 0, tie: 0, volume: 0, accounts: 0, upRun: 0, downRun: 0, first: null, last: null };
    var run = 0, sign = null;
    day.rounds.forEach(function (round) {
      var win = round[D.win];
      if (win === 0) out.up++; else if (win === 1) out.down++; else out.tie++;
      run = win === sign ? run + 1 : 1;
      sign = win;
      if (win === 0) out.upRun = Math.max(out.upRun, run);
      if (win === 1) out.downRun = Math.max(out.downRun, run);
      out.volume += round[D.volume] || 0;
      out.accounts += round[D.accounts] || 0;
      if (round[D.startPrice] != null && out.first == null) out.first = round[D.startPrice];
      if (round[D.endPrice] != null) out.last = round[D.endPrice];
    });
    return out;
  }

  function drawDayKpis(day, stats) {
    var count = day.rounds.length, decided = stats.up + stats.down;
    var move = stats.first != null && stats.last != null ? stats.last - stats.first : null;
    return h('div', { class: 'kpis' },
      ui.kpi('已结算', fmt.int(count) + ' / ' + fmt.int(day.slots), day.complete ? '这一天收齐了' : '还在进行或没拉完'),
      ui.kpi('Up : Down', stats.up + ' : ' + stats.down, (stats.tie ? '平局 ' + stats.tie + ' · ' : '') + 'Up 占 ' + fmt.pct(decided ? stats.up / decided : null, 0)),
      ui.kpi('最长连续', '涨 ' + stats.upRun + ' · 跌 ' + stats.downRun, '连续同一个结果的轮数'),
      ui.kpi('BTC 这一天', move == null ? '–' : (move > 0 ? '+' : '') + fmt.num(move, 2), stats.first == null ? '' : btc(stats.first) + ' → ' + btc(stats.last),
        { tone: move == null ? '' : ui.tone(move), title: '第一轮的开盘价到最后一轮的收盘价' }),
      ui.kpi('成交额合计', fmt.compact(stats.volume), '平均每轮 ' + fmt.compact(count ? stats.volume / count : null), { title: fmt.usd(stats.volume) + ' USDT, 每笔成交只算一次' }),
      ui.kpi('平均每轮地址数', count ? fmt.int(stats.accounts / count) : '–', '每一轮有多少个地址参与'));
  }

  function roundHint(day, round, mine) {
    var D = PB.D, rows = [
      { label: '结果', value: sideName(round[D.win]) },
      { label: 'BTC', value: btc(round[D.startPrice]) + ' → ' + btc(round[D.endPrice]) },
      { label: '成交额', value: fmt.usd(round[D.volume]) },
      { label: '地址数', value: fmt.int(round[D.accounts]) }
    ];
    if (mine) rows.push({ label: '这个地址', value: fmt.signed(mine.pnl), tone: ui.tone(mine.pnl) });
    return { head: span(round[D.start], day.utcOffset, day.interval), rows: rows };
  }

  function drawMap(day, mine, onSelect) {
    var D = PB.D, interval = day.interval;
    var perHour = 3600 % interval === 0 ? 3600 / interval : 12, map = h('div', { class: 'daymap', role: 'grid', 'aria-label': '轮次地图' });
    map.style.setProperty('grid-template-columns', '34px repeat(' + perHour + ', minmax(0, 1fr))');
    map.appendChild(h('span'));
    for (var column = 0; column < perHour; column++) map.appendChild(h('span', { class: 'head' }, ':' + PB.pad(Math.round(column * interval / 60) % 60)));
    var cells = new Map(), missing = new Set(day.missing || []), now = PB.now();
    for (var index = 0; index < day.slots; index++) {
      var start = day.first + index * interval, round = day.roundIndex.get(start);
      if (index % perHour === 0) map.appendChild(h('span', { class: 'hour' }, fmt.clock(start, day.utcOffset).slice(0, 2)));
      var cell;
      if (round) {
        var win = round[D.win], own = mine ? mine.get(start) : null;
        cell = h('button', { type: 'button', class: 'cell ' + (win === 0 ? 'up' : win === 1 ? 'down' : 'tie'),
          'aria-label': span(start, day.utcOffset, interval) + ' ' + sideName(win) }, own ? h('span', { class: 'mark' + (own.pnl < 0 ? ' neg' : '') }) : null);
        (function (roundRow, ownRecord, node) {
          PB.hint(node, function () { return roundHint(day, roundRow, ownRecord); });
          node.addEventListener('click', function () { onSelect(roundRow[D.start]); });
          node.addEventListener('dblclick', function () { PB.go('/round/' + roundRow[D.start]); });
        })(round, own, cell);
      } else {
        var text = missing.has(start) ? '这一轮没有开出来' : start + interval > now ? '还没结束' : '还没结算或没拉取';
        cell = h('span', { class: 'cell wait', title: span(start, day.utcOffset, interval) + ' · ' + text });
      }
      cells.set(start, cell);
      map.appendChild(cell);
    }
    return { node: map, cells: cells };
  }

  function drawSelected(panel, day, start, mine) {
    var D = PB.D, round = day.roundIndex.get(start);
    PB.clear(panel);
    if (!round) { panel.appendChild(ui.empty('点一格看那一轮', '蓝色是 Up, 橙色是 Down。双击直接打开那一轮的全部地址。')); return; }
    var delta = change(round), own = mine ? mine.get(start) : null, chart = h('div');
    pathChart(chart, round[D.path], day.interval, 150);
    function who(label, address, pnl) {
      return address ? h('div', { class: 'addr-row' }, h('span', { class: 'muted' }, label), ui.address(address, { star: false }), ui.pnl(pnl)) : null;
    }
    panel.appendChild(h('div', { class: 'card-head' },
      h('h2', null, span(start, day.utcOffset, day.interval)), ui.side(round[D.win], sideName(round[D.win]) + ' 赢')));
    panel.appendChild(h('div', { class: 'hero' }, h('div', { class: 'facts' },
      h('span', null, 'BTC ', h('b', { class: 'num' }, btc(round[D.startPrice]) + ' → ' + btc(round[D.endPrice])), ' ', changeNode(delta)),
      h('span', null, '成交额 ', h('b', { class: 'num' }, fmt.usd(round[D.volume]))),
      h('span', null, '地址 ', h('b', { class: 'num' }, fmt.int(round[D.accounts]))),
      h('span', null, '笔数 ', h('b', { class: 'num' }, fmt.int(round[D.events]))))));
    panel.appendChild(h('div', { style: { margin: '10px 0 4px' } }, h('div', { class: 'note' }, 'Up 的成交均价(开盘前 + 每 ' + Math.round(day.interval / 10) + ' 秒一格)'), chart));
    panel.appendChild(h('div', { class: 'addr-row', style: { 'margin-top': '6px' } }, h('span', { class: 'muted' }, '买入'), ui.leanBar(round[D.buyA], round[D.buyB])));
    if (own) panel.appendChild(h('div', { class: 'addr-row', style: { 'margin-top': '6px' } }, h('span', { class: 'muted' }, '标记的地址'), ui.pnl(own.pnl),
      h('span', { class: 'muted' }, own.side == null ? '' : '净买 ' + sideName(own.side) + (own.sidePrice ? ' @' + fmt.price(own.sidePrice) : ''))));
    var best = who('最赚', round[D.best], round[D.bestPnl]), worst = who('最亏', round[D.worst], round[D.worstPnl]);
    if (best) panel.appendChild(h('div', { style: { 'margin-top': '6px' } }, best));
    if (worst) panel.appendChild(h('div', { style: { 'margin-top': '2px' } }, worst));
    panel.appendChild(h('div', { style: { 'margin-top': '12px' } }, PB.link('/round/' + start, { class: 'btn primary' }, '看这一轮的全部地址 →')));
    PB.data.wantNames([round[D.best], round[D.worst]].filter(Boolean));
    PB.charts.flush();
  }

  function drawHours(day) {
    var D = PB.D, hours = [], perHour = Math.max(1, Math.round(3600 / day.interval));
    day.rounds.forEach(function (round) {
      var slot = Math.floor((round[D.start] - day.first) / 3600);
      var item = hours[slot] || (hours[slot] = { volume: 0, up: 0, down: 0, accounts: 0, rounds: 0, start: day.first + slot * 3600 });
      item.volume += round[D.volume] || 0;
      item.accounts += round[D.accounts] || 0;
      item.rounds++;
      if (round[D.win] === 0) item.up++; else if (round[D.win] === 1) item.down++;
    });
    var items = [];
    for (var slot = 0; slot < Math.ceil(day.slots / perHour); slot++) {
      var item = hours[slot] || { volume: 0, up: 0, down: 0, accounts: 0, rounds: 0, start: day.first + slot * 3600 };
      items.push({
        label: fmt.clock(item.start, day.utcOffset).slice(0, 2), value: item.volume,
        head: fmt.clock(item.start, day.utcOffset) + '–' + fmt.clock(item.start + 3600, day.utcOffset),
        rows: [{ label: '成交额', value: fmt.usd(item.volume) }, { label: '结果', value: 'Up ' + item.up + ' · Down ' + item.down },
          { label: '平均每轮地址', value: item.rounds ? fmt.int(item.accounts / item.rounds) : '–' }]
      });
    }
    var chart = h('div');
    PB.charts.bars(chart, { label: '每小时成交额', height: 180, tone: 'fill-accent', yFormat: PB.charts.axisMoney, items: items });
    return ui.card('每小时成交额', '看这一天什么时候最热闹(USDT)', chart);
  }

  function drawRoundsTable(holder, day, mine) {
    var D = PB.D, state = mapState;
    var columns = [
      { key: 'start', title: '时间', align: 'left', cls: 'left num', sort: true, value: function (r) { return r[D.start]; }, cell: function (r) {
        return PB.link('/round/' + r[D.start], { class: 'link' }, span(r[D.start], day.utcOffset, day.interval));
      } },
      { key: 'win', title: '结果', align: 'left', cls: 'left', sort: true, value: function (r) { return r[D.win]; }, cell: function (r) { return ui.side(r[D.win]); } },
      { key: 'open', title: 'BTC 开盘', cell: function (r) { return btc(r[D.startPrice]); } },
      { key: 'close', title: 'BTC 收盘', cell: function (r) { return btc(r[D.endPrice]); } },
      { key: 'change', title: '涨跌', sort: true, value: change, cell: function (r) { return changeNode(change(r)); } },
      { key: 'volume', title: '成交额', sort: true, tip: '每笔成交只按吃单一侧算一次', value: function (r) { return r[D.volume]; }, cell: function (r) { return fmt.usd(r[D.volume]); } },
      { key: 'accounts', title: '地址数', sort: true, value: function (r) { return r[D.accounts]; }, cell: function (r) { return fmt.int(r[D.accounts]); } },
      { key: 'events', title: '笔数', sort: true, value: function (r) { return r[D.events]; }, cell: function (r) { return fmt.int(r[D.events]); } },
      { key: 'lean', title: '买入偏向', align: 'left', cls: 'left', sort: true, tip: '全部买入金额里 Up 和 Down 各占多少',
        value: function (r) { var total = r[D.buyA] + r[D.buyB]; return total ? r[D.buyA] / total : null; }, cell: function (r) { return ui.leanBar(r[D.buyA], r[D.buyB]); } },
      { key: 'path', title: 'Up 价格走势', align: 'center', cls: 'center', tip: '这一轮里 Up 的成交均价, 从开盘前到收盘', cell: function (r) {
        var values = (r[D.path] || []).map(function (price) { return price == null ? null : price - 0.5; });
        return PB.charts.spark(values, { width: 88, kind: 'line', cls: 'up' });
      } },
      { key: 'best', title: '最赚的地址', align: 'left', cls: 'left', sort: true, value: function (r) { return r[D.bestPnl]; }, cell: function (r) {
        return r[D.best] ? h('span', { class: 'addr-row' }, ui.address(r[D.best], { star: false }), ui.pnl(r[D.bestPnl], { compact: true })) : '–';
      } },
      { key: 'worst', title: '最亏的地址', align: 'left', cls: 'left', sort: true, value: function (r) { return r[D.worstPnl] == null ? null : -r[D.worstPnl]; }, cell: function (r) {
        return r[D.worst] ? h('span', { class: 'addr-row' }, ui.address(r[D.worst], { star: false }), ui.pnl(r[D.worstPnl], { compact: true })) : '–';
      } }
    ];
    if (mine) {
      columns.splice(2, 0, { key: 'mine', title: '标记的地址', sort: true, tip: '标记的那个地址在这一轮的盈亏',
        value: function (r) { var own = mine.get(r[D.start]); return own ? own.pnl : null; },
        cell: function (r) { var own = mine.get(r[D.start]); return own ? ui.pnl(own.pnl) : h('span', { class: 'muted' }, '–'); } });
    }
    var column = columns.filter(function (item) { return item.key === state.sort; })[0];
    if (!column || !column.value) { state.sort = 'start'; column = columns[0]; }
    var sign = state.dir === 'asc' ? 1 : -1, rows = day.rounds.slice();
    rows.sort(function (a, b) {
      var x = column.value(a), y = column.value(b);
      if (x == null) return y == null ? 0 : 1;
      if (y == null) return -1;
      return x === y ? b[D.start] - a[D.start] : (x < y ? -sign : sign);
    });
    var pages = Math.max(1, Math.ceil(rows.length / state.size));
    if (state.page > pages) state.page = pages;
    var from = (state.page - 1) * state.size, slice = rows.slice(from, from + state.size), names = [];
    slice.forEach(function (r) { if (r[D.best]) names.push(r[D.best]); if (r[D.worst]) names.push(r[D.worst]); });
    PB.data.wantNames(names);
    PB.clear(holder);
    holder.appendChild(ui.table({
      columns: columns, rows: slice, sort: { key: state.sort, dir: state.dir },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc'; else { state.sort = key; state.dir = 'desc'; }
        state.page = 1;
        drawRoundsTable(holder, day, mine);
      },
      onRow: function (r) { PB.go('/round/' + r[D.start]); }
    }));
    holder.appendChild(ui.pager(rows.length, state, function () { drawRoundsTable(holder, day, mine); }));
  }

  PB.views.rounds = {
    title: '轮次复盘',
    usesRange: true,
    singleDay: true,
    load: function (ctx) {
      return PB.data.range(ctx.end, 1).then(function (range) {
        var day = range.days[0] || null, overlay = PB.isAddress(ctx.arg) ? ctx.arg : null;
        if (!day || !overlay) return { range: range, day: day, overlay: null };
        PB.data.wantNames([overlay]);
        return PB.data.addressDays([overlay], day).then(function (found) {
          return { range: range, day: day, overlay: overlay, records: found.get(overlay.toLowerCase()) };
        });
      });
    },
    draw: function (root, data, ctx) {
      var range = data.range, day = data.day, D = PB.D;
      PB.currentRange = range;
      if (!day) {
        root.appendChild(h('div', { class: 'card' }, ui.empty('这一天的数据取不到', range.failed.length ? range.failed[0].error : '')));
        return;
      }
      // 标记的地址: 开始时间 -> 这一轮的记录
      var mine = null, mineTotal = 0;
      if (data.overlay && data.records) {
        mine = new Map();
        data.records.forEach(function (record) { var item = calc.join(record, day); mine.set(item.start, item); mineTotal += item.pnl; });
      }
      if (mapState.date !== day.date) { mapState.date = day.date; mapState.selected = null; mapState.page = 1; }
      if (mapState.selected == null || !day.roundIndex.has(mapState.selected)) {
        mapState.selected = day.rounds.length ? day.rounds[day.rounds.length - 1][D.start] : null;
      }

      // 选要标记哪个地址
      var options = [{ value: '', label: '不标记地址' }];
      PB.watch.items.forEach(function (item) { options.push({ value: item.address, label: '标记: ' + (item.label || PB.names.get(item.address.toLowerCase()) || fmt.short(item.address)) }); });
      if (data.overlay && !PB.watch.has(data.overlay)) options.push({ value: data.overlay, label: '标记: ' + (PB.nameOf(data.overlay) || fmt.short(data.overlay)) });
      var picker = ui.select(options, data.overlay || '', function (value) { PB.go(value ? '/rounds/' + value : '/rounds'); }, '在地图上标记一个地址');
      root.appendChild(h('div', { class: 'page-head' },
        h('div', null, h('h1', null, day.date + ' 的轮次'),
          h('div', { class: 'sub' }, '每一格是一轮(' + Math.round(day.interval / 60) + ' 分钟), 一行是一个小时 · ' + PB.meta.timezone)),
        h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } }, picker,
          data.overlay ? PB.link('/address/' + data.overlay, { class: 'btn' }, '看这个地址的详情') : null)));

      var box = h('div', { class: 'stack' });
      root.appendChild(box);
      if (!day.rounds.length) {
        box.appendChild(h('div', { class: 'card' }, ui.empty('这一天还没有已结算的轮次', PB.meta.online ? '可以点右上方的"拉取数据"。' : '')));
        return;
      }
      box.appendChild(drawDayKpis(day, dayStats(day)));

      var panel = h('section', { class: 'card' });
      var map = drawMap(day, mine, function (start) {
        var before = map.cells.get(mapState.selected);
        if (before) before.classList.remove('sel');
        mapState.selected = start;
        map.cells.get(start).classList.add('sel');
        drawSelected(panel, day, start, mine);
      });
      if (map.cells.get(mapState.selected)) map.cells.get(mapState.selected).classList.add('sel');
      var legend = [{ cls: 'bg-up', label: 'Up 赢' }, { cls: 'bg-down', label: 'Down 赢' }, { cls: 'bg-neutral', label: '平局' }];
      var mapCard = ui.card('轮次地图', '点一格看这一轮, 双击打开全部地址',
        map.node, h('div', { style: { 'margin-top': '10px' } }, ui.legend(legend)),
        mine ? h('p', { class: 'note', style: { 'margin-top': '8px' } },
          '圆点是标记的地址参与的轮次(', h('span', { class: 'gain' }, '● 盈利'), ' / ', h('span', { class: 'loss' }, '● 亏损'), '): 共 ' + mine.size + ' 轮, 净盈亏 ', ui.pnl(mineTotal)) :
          data.overlay ? h('p', { class: 'note', style: { 'margin-top': '8px' } }, data.records === null ? '快照里没有带这个地址的逐轮明细。' : '标记的地址这一天没有成交。') : null);
      box.appendChild(h('div', { class: 'cols-2' }, mapCard, panel));
      drawSelected(panel, day, mapState.selected, mine);
      box.appendChild(drawHours(day));

      var holder = h('div');
      box.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' }, h('h2', { style: { 'font-size': '14px' } }, '全部轮次'), h('span', { class: 'muted' }, '共 ' + fmt.int(day.rounds.length) + ' 轮, 点一行看那一轮')),
        holder));
      drawRoundsTable(holder, day, mine);
    }
  };

  // =====================================================================
  // 单独一轮
  // =====================================================================
  var roundState = { start: null, sort: 'pnl', dir: 'desc', page: 1, size: 50, quick: 'all', query: '' };

  function isoDate(seconds) {
    var date = new Date(seconds * 1000);
    return date.getUTCFullYear() + '-' + PB.pad(date.getUTCMonth() + 1) + '-' + PB.pad(date.getUTCDate());
  }
  // 这一轮属于哪一天: 先按看板时区猜(这一刻的偏移; 浏览器算不了就用今天的), 不对就看前后一天
  function findDay(start) {
    var guess = isoDate(start + PB.offsetAt(start, PB.meta.utcOffset || 0));
    var tries = [guess, PB.dates.add(guess, -1), PB.dates.add(guess, 1)];
    function attempt(index) {
      if (index >= tries.length) return Promise.resolve(null);
      return PB.data.day(tries[index]).then(function (day) {
        return start >= day.first && start < day.end ? day : attempt(index + 1);
      }, function () { return attempt(index + 1); });
    }
    return attempt(0);
  }

  function entryColumns() {
    function bought(amount, shares) {
      return amount ? h('span', null, fmt.usd(amount), shares > 0 ? h('small', { class: 'muted' }, ' @' + fmt.price(amount / shares, 3)) : null) : h('span', { class: 'muted' }, '–');
    }
    return [
      { key: 'pnl', title: '净盈亏', sort: true, value: function (i) { return i.pnl; }, cell: function (i) { return ui.pnl(i.pnl); } },
      { key: 'side', title: '净方向', align: 'left', cls: 'left', sort: true, tip: '净买入的是哪一边', value: function (i) { return i.lean; }, cell: function (i) { return ui.side(i.side, i.side == null ? '两边一样' : null); } },
      { key: 'buyA', title: '买入 Up', sort: true, tip: '金额 @ 平均价格', value: function (i) { return i.buyA; }, cell: function (i) { return bought(i.buyA, i.buySharesA); } },
      { key: 'buyB', title: '买入 Down', sort: true, tip: '金额 @ 平均价格', value: function (i) { return i.buyB; }, cell: function (i) { return bought(i.buyB, i.buySharesB); } },
      { key: 'sell', title: '卖出', sort: true, value: function (i) { return i.sell; }, cell: function (i) { return i.sell ? fmt.usd(i.sell) : h('span', { class: 'muted' }, '–'); } },
      { key: 'volume', title: '成交额', sort: true, value: function (i) { return i.volume; }, cell: function (i) { return fmt.usd(i.volume); } },
      { key: 'first', title: '首笔', sort: true, tip: '第一笔成交距开盘多久', value: function (i) { return i.first; }, cell: function (i) { return fmt.offset(i.first); } },
      { key: 'last', title: '末笔', sort: true, tip: '最后一笔成交距开盘多久', value: function (i) { return i.last; }, cell: function (i) { return fmt.offset(i.last); } },
      { key: 'fills', title: '笔数', sort: true, value: function (i) { return i.fills; }, cell: function (i) { return fmt.int(i.fills); } },
      { key: 'maker', title: '挂单占比', sort: true, value: function (i) { return i.volume ? i.makerVolume / i.volume : null; }, cell: function (i) { return fmt.pct(i.volume ? i.makerVolume / i.volume : null, 0); } },
      { key: 'phases', title: '入场时间', align: 'center', cls: 'center', cell: function (i) { return ui.phaseBars(i.phases); } }
    ];
  }

  function drawEntries(holder, entries) {
    var state = roundState, columns = entryColumns(), query = state.query.trim().toLowerCase();
    var rows = entries.filter(function (item) {
      if (state.quick === 'watch' && !PB.watch.has(item.address)) return false;
      if (state.quick === 'win' && !(item.pnl > 0)) return false;
      if (state.quick === 'lose' && !(item.pnl < 0)) return false;
      if (state.quick === 'up' && item.side !== 0) return false;
      if (state.quick === 'down' && item.side !== 1) return false;
      if (query && item.address.toLowerCase().indexOf(query) < 0 && PB.nameOf(item.address).toLowerCase().indexOf(query) < 0) return false;
      return true;
    });
    var column = columns.filter(function (item) { return item.key === state.sort; })[0] || columns[0];
    var sign = state.dir === 'asc' ? 1 : -1;
    rows.sort(function (a, b) {
      var x = column.value(a), y = column.value(b);
      if (x == null) return y == null ? 0 : 1;
      if (y == null) return -1;
      return x === y ? b.pnl - a.pnl : (x < y ? -sign : sign);
    });
    var pages = Math.max(1, Math.ceil(rows.length / state.size));
    if (state.page > pages) state.page = pages;
    var from = (state.page - 1) * state.size, slice = rows.slice(from, from + state.size);
    PB.data.wantNames(slice.map(function (item) { return item.address; }));
    PB.clear(holder);
    if (!rows.length) { holder.appendChild(ui.empty('没有符合条件的地址')); return; }
    holder.appendChild(ui.table({
      columns: [
        { key: 'rank', title: '#', align: 'center', cls: 'center rank', cell: function (item, index) { return String(index + 1); } },
        { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (item) { return ui.address(item.address); } }
      ].concat(columns),
      rows: slice, offset: from, sort: { key: state.sort, dir: state.dir },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc'; else { state.sort = key; state.dir = 'desc'; }
        state.page = 1;
        drawEntries(holder, entries);
      },
      onRow: function (item) { PB.go('/address/' + item.address); },
      rowClass: function (item) { return PB.watch.has(item.address) ? 'is-watch' : ''; }
    }));
    holder.appendChild(ui.pager(rows.length, state, function () { drawEntries(holder, entries); }));
  }

  PB.views.round = {
    title: '单轮复盘',
    load: function (ctx) {
      var start = parseInt(ctx.arg, 10);
      if (!(start > 0)) return Promise.resolve({ start: null });
      return findDay(start).then(function (day) {
        return PB.data.round(start).then(function (detail) { return { start: start, day: day, detail: detail }; },
          function (error) { return { start: start, day: day, detail: null, error: error.message || String(error) }; });
      });
    },
    draw: function (root, data, ctx) {
      var D = PB.D, start = data.start;
      if (!start) {
        root.appendChild(h('div', { class: 'card' }, ui.empty('没有这一轮', '', PB.link('/rounds', { class: 'btn' }, '回轮次地图'))));
        return;
      }
      var day = data.day, interval = day ? day.interval : PB.meta.interval, offset = day ? day.utcOffset : (PB.meta.utcOffset || 0);
      var round = day ? day.roundIndex.get(start) : null;
      if (roundState.start !== start) roundState = { start: start, sort: 'pnl', dir: 'desc', page: 1, size: roundState.size, quick: 'all', query: '' };

      var back = h('button', { class: 'btn', type: 'button' }, '这一天的轮次地图');
      back.addEventListener('click', function () { PB.go('/rounds', day ? { end: day.date } : null); });
      root.appendChild(h('div', { class: 'page-head' },
        h('div', null,
          h('h1', null, (day ? day.date + ' ' : '') + span(start, offset, interval) + ' 这一轮'),
          h('div', { class: 'sub' }, round ? ['结果: ', ui.side(round[D.win], sideName(round[D.win]) + ' 赢')] : '还没有结算')),
        h('div', { class: 'addr-row' },
          PB.link('/round/' + (start - interval), { class: 'btn', title: '上一轮' }, '‹ 上一轮'),
          PB.link('/round/' + (start + interval), { class: 'btn', title: '下一轮' }, '下一轮 ›'), back)));

      var box = h('div', { class: 'stack' });
      root.appendChild(box);
      if (round) {
        var delta = change(round), sharesA = round[D.sharesA], sharesB = round[D.sharesB];
        box.appendChild(h('div', { class: 'kpis' },
          ui.kpi('BTC 涨跌', delta == null ? '–' : (delta > 0 ? '+' : '') + fmt.num(delta, 2), btc(round[D.startPrice]) + ' → ' + btc(round[D.endPrice]), { tone: delta == null ? '' : ui.tone(delta) }),
          ui.kpi('成交额', fmt.compact(round[D.volume]), '每笔成交只算一次', { title: fmt.usd(round[D.volume]) + ' USDT' }),
          ui.kpi('参与地址', fmt.int(round[D.accounts]), fmt.int(round[D.events]) + ' 笔成交'),
          ui.kpi('买入 Up', fmt.compact(round[D.buyA]), sharesA ? '均价 ' + fmt.price(round[D.buyA] / sharesA) + ' · ' + fmt.compact(sharesA) + ' 份' : ''),
          ui.kpi('买入 Down', fmt.compact(round[D.buyB]), sharesB ? '均价 ' + fmt.price(round[D.buyB] / sharesB) + ' · ' + fmt.compact(sharesB) + ' 份' : ''),
          ui.kpi('手续费', fmt.compact(round[D.fees]), '这一轮平台收的手续费')));

        var path = h('div'), flow = h('div');
        pathChart(path, round[D.path], interval, 220);
        PB.charts.bars(flow, {
          label: '成交额分布', height: 220, tone: 'fill-accent', yFormat: PB.charts.axisMoney, name: '成交额',
          valueFormat: function (value) { return fmt.usd(value) + ' USDT'; },
          items: (round[D.flow] || []).map(function (value, index) {
            return { label: index === 0 ? '盘前' : String(Math.round(interval / 10 * (index - 1))) + 's', value: value || 0, head: bucketLabel(index, interval) };
          })
        });
        box.appendChild(h('div', { class: 'cols-2' },
          ui.card('Up 的价格走势', '每一格里的成交均价; 1 减去它就是 Down 的价格', path),
          ui.card('成交额分布', '钱是什么时候进来的(USDT, 吃单一侧)', flow)));
      }

      if (!data.detail) {
        box.appendChild(h('div', { class: 'card' }, ui.empty('这一轮的地址明细取不到', data.error || '')));
        return;
      }
      var record = function (row) { return [start].concat(row.slice(1)); };
      var joinDay = day || { roundIndex: new Map(), date: '', utcOffset: offset };
      var entries = data.detail.rows.map(function (row) {
        var item = calc.join(record(row), joinDay);
        item.address = row[0];
        return item;
      });

      // 谁赚谁亏: 按净方向分组
      var groups = [{ label: '净买 Up', side: 0, count: 0, pnl: 0, buy: 0, winners: 0 }, { label: '净买 Down', side: 1, count: 0, pnl: 0, buy: 0, winners: 0 },
        { label: '两边一样多', side: null, count: 0, pnl: 0, buy: 0, winners: 0 }];
      entries.forEach(function (item) {
        var group = groups[item.side == null ? 2 : item.side];
        group.count++;
        group.pnl += item.pnl;
        group.buy += item.buy;
        if (item.pnl > 0) group.winners++;
      });
      var watched = entries.filter(function (item) { return PB.watch.has(item.address); });
      box.appendChild(h('div', { class: 'cols-2' },
        ui.card('谁赚谁亏', '按这一轮的净方向分组' + (data.detail.partial ? '(快照里只有部分地址)' : ''), ui.table({
          columns: [
            { key: 'label', title: '净方向', align: 'left', cls: 'left', cell: function (g) { return g.side == null ? g.label : ui.side(g.side, g.label); } },
            { key: 'count', title: '地址数', cell: function (g) { return fmt.int(g.count); } },
            { key: 'win', title: '盈利占比', cell: function (g) { return fmt.pct(g.count ? g.winners / g.count : null, 0); } },
            { key: 'buy', title: '买入额', cell: function (g) { return fmt.usd(g.buy); } },
            { key: 'pnl', title: '合计盈亏', cell: function (g) { return ui.pnl(g.pnl); } }
          ],
          rows: groups
        })),
        ui.card('观察列表里的地址', watched.length ? '这一轮有 ' + watched.length + ' 个在场' : '', watched.length ? ui.table({
          columns: [
            { key: 'address', title: '地址', align: 'left', cls: 'left', cell: function (item) { return ui.address(item.address); } },
            { key: 'side', title: '净方向', align: 'left', cls: 'left', cell: function (item) { return ui.side(item.side, item.side == null ? '两边一样' : null); } },
            { key: 'price', title: '均买价', cell: function (item) { return fmt.price(item.sidePrice); } },
            { key: 'buy', title: '买入额', cell: function (item) { return fmt.usd(item.buy); } },
            { key: 'pnl', title: '净盈亏', cell: function (item) { return ui.pnl(item.pnl); } }
          ],
          rows: watched.sort(function (a, b) { return b.pnl - a.pnl; }),
          onRow: function (item) { PB.go('/address/' + item.address); }
        }) : ui.empty('观察列表里的地址这一轮都没有参与'))));

      var holder = h('div');
      var search = h('input', { class: 'input', type: 'search', placeholder: '搜地址、昵称或标签', value: roundState.query, 'aria-label': '搜索地址', style: { width: '220px' } });
      search.addEventListener('input', PB.debounce(function () { roundState.query = search.value; roundState.page = 1; drawEntries(holder, entries); }, 180));
      box.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' },
          h('h2', { style: { 'font-size': '14px' } }, '这一轮的全部地址'), h('span', { class: 'muted' }, '共 ' + fmt.int(entries.length) + ' 个'),
          search,
          ui.seg([{ value: 'all', label: '全部' }, { value: 'watch', label: '只看观察' }, { value: 'win', label: '盈利' }, { value: 'lose', label: '亏损' },
            { value: 'up', label: '净买 Up' }, { value: 'down', label: '净买 Down' }],
            roundState.quick, function (value) { roundState.quick = value; roundState.page = 1; ctx.redraw(); }, '筛选地址')),
        holder));
      drawEntries(holder, entries);
    }
  };
})();
