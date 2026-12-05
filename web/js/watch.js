// 观察列表: 把关注的地址放在一起, 看它们在所选日期的表现、互相对比, 以及这一轮正在做什么。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var SLOTS = ['accent', 'down', 's3', 's4'];        // 对比曲线的颜色, 一个地址占一个, 选定后不变
  var state = { sort: 'pnl', dir: 'desc', compare: [], touched: false, query: '' };

  function compared(address) {
    var key = address.toLowerCase();
    return state.compare.filter(function (entry) { return entry.key === key; })[0] || null;
  }
  function toggleCompare(address) {
    var key = address.toLowerCase();
    state.touched = true;
    if (compared(address)) { state.compare = state.compare.filter(function (entry) { return entry.key !== key; }); return true; }
    if (state.compare.length >= SLOTS.length) { PB.toast('最多同时对比 ' + SLOTS.length + ' 个地址, 先取消一个', 'bad'); return false; }
    var used = state.compare.map(function (entry) { return entry.slot; });
    for (var slot = 0; slot < SLOTS.length; slot++) if (used.indexOf(slot) < 0) break;
    state.compare.push({ key: key, slot: slot });
    return true;
  }

  // ---------- 导入 / 导出 ----------
  function parseImport(text) {
    var items = [], bad = 0;
    text = text.trim();
    if (!text) return { items: items, bad: bad };
    if (text[0] === '{' || text[0] === '[') {
      try {
        var parsed = JSON.parse(text), list = Array.isArray(parsed) ? parsed : (parsed.items || []);
        list.forEach(function (entry) {
          var address = typeof entry === 'string' ? entry : entry && entry.address;
          if (PB.isAddress(address)) items.push({ address: address, label: String((entry && entry.label) || '').slice(0, 40), note: String((entry && entry.note) || '').slice(0, 200) });
          else bad++;
        });
        return { items: items, bad: bad };
      } catch (error) { /* 不是 JSON, 按一行一个地址来读 */ }
    }
    text.split(/\r?\n/).forEach(function (line) {
      line = line.trim();
      if (!line) return;
      var found = line.match(/0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g);
      if (!found) { bad++; return; }
      if (found.length > 1) { found.forEach(function (address) { items.push({ address: address, label: '', note: '' }); }); return; }
      var rest = line.slice(line.indexOf(found[0]) + 42).replace(/^[\s,;\t]+/, '');
      var parts = rest.split(/[,\t]/);
      items.push({ address: found[0], label: (parts[0] || '').trim().slice(0, 40), note: parts.slice(1).join(',').trim().slice(0, 200) });
    });
    return { items: items, bad: bad };
  }
  // 一次加好几个: 名字(label)存成备注名, 观察列表里只放地址和备注。
  // message({ added, updated, named }) 是都存上以后要说的话(没存上的话那边会说原因)
  function addMany(found, message) {
    var names = {}, changes = {};
    found.forEach(function (entry) { if (entry.label) names[entry.address.toLowerCase()] = entry.label; });
    var result = PB.watch.merge(found.map(function (entry) { return { address: entry.address, label: '', note: entry.note || '' }; }));
    if (!result) return null;
    Object.keys(names).forEach(function (key) { if (PB.data.tidyName(names[key]) !== PB.remarkOf(key)) changes[key] = names[key]; });
    var named = Object.keys(changes).length;
    Promise.all([result.saved, named ? PB.remarks.change(changes) : null]).then(function (saved) {
      if ((saved[0] || !(result.added || result.updated)) && saved[1] !== false) PB.toast(message({ added: result.added, updated: result.updated, named: named }));
    });
    return result;
  }
  function openImport() {
    var area = h('textarea', { class: 'input', rows: 9, spellcheck: 'false', 'aria-label': '要导入的地址, 一行一个', placeholder: '0x1234…abcd, 备注名, 备注\n0x5678…ef01\n\n也可以直接贴导出的 JSON' });
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var ok = h('button', { class: 'btn primary', type: 'button' }, '导入');
    cancel.addEventListener('click', ui.closeModal);
    ok.addEventListener('click', function () {
      var parsed = parseImport(area.value);
      if (!parsed.items.length) { PB.toast('没有找到地址', 'bad'); return; }
      var result = addMany(parsed.items, function (done) {
        return '新增 ' + done.added + ' 个' + (done.updated ? ', 更新了 ' + done.updated + ' 个的备注' : '') + (done.named ? ', 填了 ' + done.named + ' 个备注名' : '') +
          (parsed.bad ? ', 有 ' + parsed.bad + ' 行没认出来' : '');
      });
      if (result) ui.closeModal();
    });
    ui.modal('批量导入', h('div', null,
      h('p', { class: 'note', style: { 'margin-bottom': '8px' } }, '一行一个地址, 后面可以用逗号跟上备注名和备注。已经在列表里的地址只更新填了的备注名和备注。'),
      area), [cancel, ok]);
  }
  function exportList() {
    // 名字(备注名)写在 label 里: 再导入、给旧版本的看板用, 都认得
    var items = PB.watch.items.map(function (item) { return Object.assign({}, item, { label: PB.remarkOf(item.address) }); });
    PB.download('watchlist.json', JSON.stringify({ items: items }, null, 2) + '\n', 'application/json;charset=utf-8');
  }

  // ---------- 这一轮的动向(实时) ----------
  function fillLive(cell, position) {
    PB.clear(cell);
    if (!position) { cell.appendChild(h('span', { class: 'muted' }, '–')); return; }
    var net = position.sharesA - position.sharesB;
    cell.appendChild(Math.abs(net) < PB.MICRO ? h('span', { class: 'muted' }, '两边持平') : ui.side(net > 0 ? 0 : 1, (net > 0 ? 'Up ' : 'Down ') + fmt.usd(Math.abs(net), 0) + ' 份'));
    cell.title = '这一轮: 买入 Up ' + fmt.usd(position.buyA) + ' / Down ' + fmt.usd(position.buyB) + ' USDT · 卖出 ' + fmt.usd(position.sellA + position.sellB) + ' · ' + position.fills + ' 笔';
  }
  function stampText(data) {
    if (data === undefined) return '正在连接实时数据…';
    if (!data) return '实时数据暂时连不上';
    if (data.error) return data.error;
    var round = data.round, offset = PB.meta.utcOffset || 0;
    return round ? '这一轮 ' + fmt.clock(round.start, offset) + '–' + fmt.clock(round.end, offset) + ' · ' + fmt.int(round.accounts) + ' 个地址在交易' : '正在连接实时数据…';
  }
  PB.on('live', function (data) {
    var cells = document.querySelectorAll('[data-live]');
    if (!cells.length) return;
    var positions = {};
    ((data && data.round && data.round.positions) || []).forEach(function (position) { positions[position.address.toLowerCase()] = position; });
    Array.prototype.forEach.call(cells, function (cell) { fillLive(cell, positions[cell.dataset.live]); });
    var stamp = document.querySelector('[data-live-stamp]');
    if (stamp) stamp.textContent = stampText(data);
  });

  // ---------- 逐轮记录 ----------
  // 汇总(上面的指标、表格)直接用排行榜里的行先画出来; 逐轮记录(当天的迷你曲线、对比曲线)随后再取, 取到了只补那几处
  function roundsOf(range, addresses) {
    return Promise.all(range.days.map(function (day) { return PB.data.addressDays(addresses, day); })).then(function (perDay) {
      var details = new Map();
      addresses.forEach(function (address) {
        var key = address.toLowerCase(), rounds = [], available = true;
        perDay.forEach(function (found, position) {
          var records = found.get(key);
          if (records === null) { available = false; return; }
          (records || []).forEach(function (record) { rounds.push(calc.join(record, range.days[position])); });
        });
        details.set(key, available ? rounds : null);
      });
      return details;
    });
  }

  // ---------- 画 ----------
  // rounds: undefined 还没取到(或没取); null 读不到(只读模式里没存过); 数组是这几天的逐轮记录。error: 上次取的时候出的错
  function buildRows(range) {
    return PB.watch.items.map(function (item) {
      var row = range.row(item.address), key = item.address.toLowerCase();
      var standing = row ? range.standing(item.address) : null;
      return { item: item, address: row ? row[0] : item.address, key: key, row: row, rank: standing ? standing.rank : null, standing: standing, rounds: undefined, error: null };
    });
  }
  // 表格里"累计盈亏 / 每日盈亏"那一格。当天的要等逐轮记录, 取到以后 fillTrends 照这个再画一遍
  function trendCell(range, entry) {
    var cell = h('span', { 'data-trend': entry.key });
    if (!entry.row) cell.appendChild(h('span', { class: 'muted' }, '–'));
    else if (range.multi) cell.appendChild(PB.charts.spark(range.daily(entry.address), { width: Math.max(40, Math.min(120, range.days.length * 10)) }));
    else if (entry.error) cell.appendChild(h('span', { class: 'muted', title: '逐轮记录没读出来: ' + entry.error }, '–'));
    else if (entry.rounds === undefined) cell.appendChild(h('span', { class: 'muted', title: '正在读取逐轮记录…' }, '…'));
    else if (!entry.rounds) cell.appendChild(h('span', { class: 'muted', title: '只读模式里没有这一天的逐轮记录' }, '–'));
    else {
      var total = 0;
      cell.appendChild(PB.charts.spark([0].concat(entry.rounds.map(function (item) { total += item.pnl; return total; })), { width: 96, kind: 'line' }));
    }
    return cell;
  }

  function columns(range, onCompare) {
    var R = PB.R;
    function metric(key, title, tip, value, cell) {
      return { key: key, title: title, tip: tip, sort: true, value: function (entry) { return entry.row ? value(entry.row) : null; },
        cell: function (entry) { return entry.row ? cell(entry.row, entry) : h('span', { class: 'muted' }, '–'); } };
    }
    function editor(entry, field, placeholder, limit) {
      var input = h('input', { class: 'inline-edit', value: entry.item[field] || '', placeholder: placeholder, maxlength: limit, 'aria-label': placeholder });
      input.addEventListener('change', function () {
        var patch = {};
        patch[field] = input.value.trim();
        PB.watch.update(entry.item.address, patch);
      });
      input.addEventListener('keydown', function (event) { if (event.key === 'Enter') input.blur(); });
      return input;
    }
    // 名字改的是备注名(和地址旁边的菜单、地址页上改的是同一个)
    function nameEditor(entry) {
      var input = h('input', { class: 'inline-edit', value: PB.remarkOf(entry.item.address), placeholder: '起个名字', maxlength: 40, 'aria-label': '备注名' });
      input.addEventListener('change', function () { PB.rename(entry.item.address, input.value); });
      input.addEventListener('keydown', function (event) { if (event.key === 'Enter') input.blur(); });
      return input;
    }
    var list = [
      { key: 'compare', title: '对比', align: 'center', cls: 'center', tip: '勾上的地址会画进上面的对比曲线(最多 ' + SLOTS.length + ' 个)', cell: function (entry) {
        var box = h('input', { type: 'checkbox', 'aria-label': '对比这个地址' });
        box.checked = !!compared(entry.address);
        box.disabled = !entry.row;
        box.addEventListener('change', function () { if (toggleCompare(entry.address)) onCompare(); else box.checked = false; });
        return box;
      } },
      { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (entry) { return ui.address(entry.address); } },
      { key: 'label', title: '备注名', align: 'left', cls: 'left', tip: '显示在地址旁边的名字。和地址菜单里、地址页上改的是同一个; 从观察列表移除以后名字还留着', cell: nameEditor },
      metric('pnl', '净盈亏', '所选日期内的净盈亏', function (r) { return r[R.pnl]; }, function (r) { return ui.pnl(r[R.pnl]); }),
      { key: 'rank', title: '排名', sort: true, tip: '在所选日期的全部地址里排第几: 赚了的写盈利榜上的名次, 亏了的写亏损榜上的名次(从亏得最多的数起), 和排行榜上这两张榜一样; 下面一行是一共多少个地址',
        value: function (entry) { return entry.rank == null ? null : -entry.rank; }, cell: function (entry) { return ui.standing(entry.standing); } },
      metric('rounds', '轮数', '参与并已结算的轮数', function (r) { return r[R.rounds]; }, function (r) { return fmt.int(r[R.rounds]); }),
      metric('winRate', '胜率', '盈利的轮数 ÷ 参与的轮数', calc.winRate, function (r) { return fmt.pct(calc.winRate(r)); }),
      metric('dirRate', '方向胜率', '净方向押对的比例', calc.dirRate, function (r) { return fmt.pct(calc.dirRate(r)); }),
      metric('volume', '成交额', '买入额 + 卖出额', calc.volume, function (r) { return fmt.usd(calc.volume(r)); }),
      { key: 'lean', title: '方向偏好', align: 'left', cls: 'left', cell: function (entry) { return entry.row ? ui.leanBar(entry.row[R.buy_a], entry.row[R.buy_b]) : h('span', { class: 'muted' }, '–'); } },
      { key: 'trend', title: range.multi ? '每日盈亏' : '累计盈亏', align: 'center', cls: 'center', tip: range.multi ? '所选日期里每天的盈亏' : '当天每一轮结算后的累计盈亏', cell: function (entry) {
        return trendCell(range, entry);
      } },
      metric('last', '最近活跃', '最后一次成交所在的轮次', function (r) { return r[R.last]; }, function (r) {
        var start = r[R.last], offset = range.offsetFor(start);
        return range.multi ? fmt.dateTime(start, offset) : fmt.clock(start, offset);
      })
    ];
    // 手机上先看净盈亏和排名: 备注名那一栏(一个输入框, 占地方)挪到它们后面
    if (PB.narrow()) list.splice(4, 0, list.splice(2, 1)[0]);
    if (PB.meta.online) {
      list.push({ key: 'live', title: '这一轮', align: 'left', cls: 'left', tip: '正在进行的这一轮里的净持仓, 每几秒更新一次', cell: function (entry) {
        var cell = h('span', { dataset: { live: entry.key } });
        var positions = (PB.liveData && PB.liveData.round && PB.liveData.round.positions) || [];
        fillLive(cell, positions.filter(function (position) { return position.address.toLowerCase() === entry.key; })[0]);
        return cell;
      } });
    }
    list.push({ key: 'note', title: '备注', align: 'left', cls: 'left wide', cell: function (entry) { return editor(entry, 'note', '写点观察…', 200); } });
    return list;
  }

  function drawCompare(range, rows, retry) {
    var interval = PB.meta.interval, chosen = [], loading = 0, failed = null;
    state.compare.forEach(function (entry) {
      var row = rows.filter(function (item) { return item.key === entry.key; })[0];
      if (!row || !row.row) return;
      if (row.error) { failed = row.error; return; }
      if (row.rounds === undefined) { loading++; return; }
      if (row.rounds && row.rounds.length) chosen.push({ entry: entry, row: row });
    });
    var again = null;
    if (failed) {
      again = h('button', { class: 'btn small', type: 'button', 'data-keep': 'retry' }, '重试');
      again.addEventListener('click', retry);
    }
    if (!chosen.length) {
      if (loading) return ui.card('对比', '累计盈亏曲线', h('p', { class: 'note', role: 'status' }, '正在读取要对比的 ' + loading + ' 个地址的逐轮记录…'));
      if (failed) return ui.card('对比', '累计盈亏曲线', ui.empty('逐轮记录没读出来', failed, again));
      return ui.card('对比', '累计盈亏曲线', ui.empty('勾选要对比的地址', '在下面的表格里勾上"对比", 最多 ' + SLOTS.length + ' 个。'));
    }
    var offset = range.offsetFor(range.days.length ? range.days[range.days.length - 1].first : 0);
    var series = chosen.map(function (pick) {
      var total = 0, points = [[pick.row.rounds[0].start, 0]];
      pick.row.rounds.forEach(function (item) { total += item.pnl; points.push([item.start + interval, total]); });
      return { name: PB.nameOf(pick.row.address) || fmt.short(pick.row.address), cls: SLOTS[pick.entry.slot], points: points };
    });
    var chart = h('div');
    PB.charts.line(chart, {
      label: '累计盈亏对比', height: 260, zero: true, time: { offset: offset }, series: series,
      yFormat: PB.charts.axisMoney, valueFormat: function (value) { return fmt.signed(value); },
      head: function (x) { return fmt.dateTime(x, offset); }
    });
    return ui.card('对比', '累计盈亏(USDT), 每一轮结算后更新',
      ui.legend(series.map(function (item) { return { cls: 'bg-' + item.cls, label: item.name, line: true }; })), chart,
      loading ? h('p', { class: 'note', role: 'status' }, '还有 ' + loading + ' 个地址的逐轮记录在读, 读到了加进来…') : null,
      failed ? h('p', { class: 'note' }, h('span', { class: 'loss' }, '有地址的逐轮记录没读出来(' + failed + ') '), again) : null);
  }

  function drawUndo() {
    // 最近一次移除(在哪个页面点的都算)的那几个, 一分钟以内、还没加回来的可以撤销
    var removed = PB.watch.removed;
    if (!removed || Date.now() - removed.at > 60000) return null;
    var gone = removed.items.filter(function (item) { return !PB.watch.has(item.address); });
    if (!gone.length) return null;
    var undo = h('button', { class: 'link', type: 'button' }, '撤销');
    undo.addEventListener('click', function () {
      PB.watch.restore(gone);
    });
    return h('div', { class: 'banner' }, '已从观察列表移除 ' + (gone.length === 1 ? (PB.nameOf(gone[0].address) || fmt.short(gone[0].address)) : gone.length + ' 个地址') + '(备注一起删掉了, 备注名还留着)。', undo);
  }

  PB.views.watch = {
    title: '观察列表',
    usesRange: true,
    wantsLive: true,
    load: function (ctx) {
      return PB.data.range(ctx.end, ctx.days).then(function (range) {
        var addresses = PB.watch.addresses();
        PB.data.wantNames(addresses);
        state.compare = state.compare.filter(function (entry) { return PB.watch.has(entry.key); });
        if (!state.touched && !state.compare.length) {     // 第一次进来: 默认对比盈亏最多的三个
          addresses.map(function (address) { return range.row(address); }).filter(Boolean)
            .sort(function (a, b) { return Math.abs(b[PB.R.pnl]) - Math.abs(a[PB.R.pnl]); }).slice(0, 3)
            .forEach(function (row, slot) { state.compare.push({ key: row[0].toLowerCase(), slot: slot }); });
        }
        return { range: range };       // 逐轮记录等汇总画出来以后再取(见 draw 里的 fetchRounds)
      });
    },
    draw: function (root, data, ctx) {
      var range = data.range, R = PB.R;
      PB.currentRange = range;

      var input = h('input', { class: 'input', placeholder: '粘贴地址, 可以一次贴多个', 'aria-label': '要添加的地址', spellcheck: 'false', style: { width: '360px', 'max-width': '100%' } });
      var label = h('input', { class: 'input', placeholder: '备注名(可不填)', maxlength: 40, 'aria-label': '备注名', style: { width: '160px' } });
      var add = h('button', { class: 'btn primary', type: 'button' }, '添加');
      function submit() {
        var found = (input.value.match(/0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g) || []).map(function (address, position) {
          return { address: address, label: position === 0 ? label.value.trim() : '', note: '' };
        });
        if (!found.length) { PB.toast('没有找到地址: 地址是 0x 开头、后面 40 位十六进制字符', 'bad'); return; }
        addMany(found, function (done) { return done.added ? '已添加 ' + done.added + ' 个地址' : done.named ? '备注名改好了' : '这些地址已经在列表里了'; });
      }
      add.addEventListener('click', submit);
      [input, label].forEach(function (node) { node.addEventListener('keydown', function (event) { if (event.key === 'Enter') submit(); }); });
      var importButton = h('button', { class: 'btn', type: 'button' }, '批量导入');
      importButton.addEventListener('click', openImport);
      var exportButton = h('button', { class: 'btn', type: 'button', title: '导出成 JSON, 可以再导入, 也可以直接放到启动看板的目录里当 watchlist.json' }, '导出');
      exportButton.addEventListener('click', exportList);

      root.appendChild(h('div', { class: 'page-head' },
        h('div', null, h('h1', null, '观察列表'),
          h('div', { class: 'sub' }, fmt.int(PB.watch.items.length) + ' 个地址 · ' +
            (PB.meta.snapshot ? '改动只保存在这个浏览器里' : '保存在本机的 watchlist.json 里') + ' · 在任何地方点地址前面的 ☆ 都可以加进来')),
        h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } }, input, label, add, importButton, PB.watch.items.length ? exportButton : null)));
      var undo = drawUndo();
      if (undo) root.appendChild(undo);

      // 打开页面时观察列表没读出来: 不能当它是空的(这时候加地址一存, 看板上存着的列表就被冲掉了), 给一个重新读取
      if (PB.watch.failed) {
        var again = h('button', { class: 'btn primary', type: 'button' }, '重新读取');
        again.addEventListener('click', function () {
          again.disabled = true;
          again.textContent = '正在读…';
          // 读到了会发 'watch', 这一页跟着重画; 没读到就说一声, 按钮恢复
          PB.watch.reload().catch(function (error) {
            PB.toast('还是没读出来: ' + ((error && error.message) || String(error)), 'bad');
            if (again.isConnected) { again.disabled = false; again.textContent = '重新读取'; }
          });
        });
        root.appendChild(h('div', { class: 'card' }, ui.empty('观察列表没读出来', PB.watch.failed +
          '。看板上存着的列表没有动过; 读出来之前先不能添加或移除地址, 免得把它冲掉。', again)));
        return;
      }

      if (!PB.watch.items.length) {
        var quick = h('button', { class: 'btn', type: 'button' }, '把盈利榜前 10 名加进来');
        quick.addEventListener('click', function () {
          addMany(range.rows.slice(0, 10).map(function (row) { return { address: row[0], label: '', note: '' }; }),
            function (done) { return '已添加 ' + done.added + ' 个地址'; });
        });
        root.appendChild(h('div', { class: 'card' }, ui.empty('还没有观察的地址',
          '在上面粘贴地址, 或者到排行榜里点地址前面的 ☆。加进来以后可以对比它们的盈亏曲线、给它们写备注, 实时监控里也会单独盯着它们。',
          range.rows.length ? quick : null)));
        return;
      }

      var rows = buildRows(range);
      var active = rows.filter(function (entry) { return entry.row; });
      var total = PB.sum(active, function (entry) { return entry.row[R.pnl]; });
      var winners = active.filter(function (entry) { return entry.row[R.pnl] > 0; }).length;
      var best = active.slice().sort(function (a, b) { return b.row[R.pnl] - a.row[R.pnl]; })[0];
      var box = h('div', { class: 'stack' });
      root.appendChild(box);
      box.appendChild(h('div', { class: 'kpis' },
        ui.kpi('合计净盈亏', fmt.compact(total, true), range.label(), { tone: ui.tone(total), title: fmt.signed(total) + ' USDT' }),
        ui.kpi('有成交的地址', fmt.int(active.length) + ' / ' + fmt.int(rows.length), '盈利 ' + winners + ' · 亏损 ' + active.filter(function (entry) { return entry.row[R.pnl] < 0; }).length),
        ui.kpi('合计成交额', fmt.compact(PB.sum(active, function (entry) { return calc.volume(entry.row); })), '买入额 + 卖出额'),
        ui.kpi('赚得最多', best ? fmt.compact(best.row[R.pnl], true) : '–', best ? (PB.nameOf(best.address) || fmt.short(best.address)) : '', { tone: best ? ui.tone(best.row[R.pnl]) : '' })));
      var compareBox = h('div');
      box.appendChild(compareBox);
      // 对比图是逐轮记录回来以后才画的(不在整页重画里): 画完自己让图表按宽度画出来
      function paintCompare() {
        ui.keepFocus(compareBox, function () { PB.clear(compareBox).appendChild(drawCompare(range, rows, retryRounds)); });
        PB.charts.flush();
      }
      // 取逐轮记录: 当天的每个有成交的地址都要(画表格里的迷你曲线); 多天的只要勾了对比的那几个。取过的不再取
      function fetchRounds() {
        var want = rows.filter(function (entry) { return entry.row && entry.rounds === undefined && !entry.error && !entry.loading && (!range.multi || compared(entry.address)); });
        paintCompare();
        if (!want.length) return;
        want.forEach(function (entry) { entry.loading = true; });
        roundsOf(range, want.map(function (entry) { return entry.address; })).then(function (details) {
          want.forEach(function (entry) { entry.loading = false; entry.rounds = details.get(entry.key); });
        }, function (error) {
          want.forEach(function (entry) { entry.loading = false; entry.error = (error && error.message) || String(error); });
        }).then(function () {
          if (!box.isConnected) return;
          fillTrends();
          paintCompare();
        });
      }
      function retryRounds() {
        rows.forEach(function (entry) { entry.error = null; });
        fetchRounds();
        fillTrends();
      }
      // 只换表格里"累计盈亏"那几格, 不重画整张表(正在填的备注名、备注不受影响)
      function fillTrends() {
        Array.prototype.forEach.call(holder.querySelectorAll('[data-trend]'), function (cell) {
          var entry = rows.filter(function (item) { return item.key === cell.getAttribute('data-trend'); })[0];
          if (entry) cell.parentNode.replaceChild(trendCell(range, entry), cell);
        });
      }

      var cols = columns(range, fetchRounds), holder = h('div'), shown = [];
      function drawTable() {
        var column = cols.filter(function (item) { return item.key === state.sort; })[0];
        if (!column || !column.value) { state.sort = 'pnl'; column = cols.filter(function (item) { return item.key === 'pnl'; })[0]; }
        var sign = state.dir === 'asc' ? 1 : -1, query = state.query.trim().toLowerCase();
        shown = rows.filter(function (entry) {
          if (!query) return true;
          return entry.key.indexOf(query) >= 0 || PB.nameText(entry.item.address).indexOf(query) >= 0 || (entry.item.note || '').toLowerCase().indexOf(query) >= 0;
        });
        shown.sort(function (a, b) {
          var x = column.value(a), y = column.value(b);
          if (x == null) return y == null ? a.item.addedAt - b.item.addedAt : 1;
          if (y == null) return -1;
          return x === y ? 0 : (x < y ? -sign : sign);
        });
        PB.clear(holder).appendChild(shown.length ? ui.table({
          columns: cols, rows: shown, sort: { key: state.sort, dir: state.dir },
          onSort: function (key) {
            if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc'; else { state.sort = key; state.dir = 'desc'; }
            drawTable();
          },
          onRow: function (entry) { PB.go('/address/' + entry.address); }
        }) : ui.empty('列表里没有符合的地址'));
      }
      var search = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '在列表里找: 地址、名字、备注', value: state.query, 'aria-label': '在观察列表里搜索' });
      search.addEventListener('input', PB.debounce(function () { state.query = search.value; drawTable(); }, 180));
      var csv = h('button', { class: 'btn', type: 'button' }, '导出表格 CSV');
      csv.addEventListener('click', function () {
        var usd = function (value) { return (value / PB.MICRO).toFixed(6); }, ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
        PB.csv('predict-watch-' + range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '') + '.csv',
          ['地址', '备注名', '备注', '净盈亏', '排名', '轮数', '胜率', '方向胜率', '成交额', '均买价', '挂单占比'],
          shown.map(function (entry) {
            var r = entry.row;
            return [entry.address, PB.remarkOf(entry.item.address), entry.item.note].concat(r ? [usd(r[R.pnl]), entry.rank, r[R.rounds], ratio(calc.winRate(r)), ratio(calc.dirRate(r)),
              usd(calc.volume(r)), ratio(calc.avgBuy(r)), ratio(calc.makerShare(r))] : ['', '', '', '', '', '', '', '']);
          }));
      });
      drawTable();
      box.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' }, search,
          PB.meta.online ? h('span', { class: 'chip ok', title: '表格里"这一轮"一列每几秒更新一次' }, h('span', { class: 'pulse' }), h('span', { dataset: { liveStamp: '1' } }, stampText(PB.liveData))) : null,
          h('span', { class: 'spacer' }), csv),
        holder));
      fetchRounds();
    }
  };
})();
