// 排行榜: 所选日期里每个地址的盈亏排名, 可以搜索、筛选、换榜单、导出。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var saved = PB.store.get('board', {});
  var state = {
    preset: 'profit', sort: 'pnl', dir: 'desc', page: 1, size: saved.size || 50,
    quick: 'all', query: '', minRounds: 0, minVolume: 0, role: 'all',
    hidden: saved.hidden || ['fees', 'rebates', 'stake', 'perRound', 'last']
  };
  function persist() { PB.store.set('board', { size: state.size, hidden: state.hidden }); }

  var PRESETS = [
    { key: 'profit', label: '盈利榜', sort: 'pnl', dir: 'desc', minRounds: 0, minVolume: 0, tip: '按净盈亏从高到低' },
    { key: 'loss', label: '亏损榜', sort: 'pnl', dir: 'asc', minRounds: 0, minVolume: 0, tip: '按净盈亏从低到高' },
    { key: 'winrate', label: '胜率榜', sort: 'winRate', dir: 'desc', minRounds: 30, minVolume: 0, tip: '至少参与 30 轮, 按胜率排' },
    { key: 'direction', label: '方向榜', sort: 'dirRate', dir: 'desc', minRounds: 30, minVolume: 0, tip: '至少参与 30 轮, 按方向胜率排: 找方向判断准的地址' },
    { key: 'margin', label: '利润率榜', sort: 'margin', dir: 'desc', minRounds: 10, minVolume: 1000, tip: '至少 10 轮、成交额 1000 以上, 按利润率排' },
    { key: 'volume', label: '成交额榜', sort: 'volume', dir: 'desc', minRounds: 0, minVolume: 0, tip: '按成交额从高到低' },
    { key: 'steady', label: '稳定榜', sort: 'days', dir: 'desc', minRounds: 30, minVolume: 0, multi: true, tip: '看多天时才有: 按盈利的天数排, 找天天都赚的地址(至少 30 轮)' }
  ];

  function columns(range) {
    var R = PB.R;
    var list = [
      { key: 'pnl', title: '净盈亏', tip: '所选日期内已结算轮次的盈亏合计, 手续费和返佣都算在内', value: function (r) { return r[R.pnl]; }, cell: function (r) { return ui.pnl(r[R.pnl]); } },
      { key: 'rounds', title: '轮数', tip: '参与并已结算的轮数', value: function (r) { return r[R.rounds]; }, cell: function (r) { return fmt.int(r[R.rounds]); } },
      { key: 'winRate', title: '胜率', tip: '盈利的轮数 ÷ 参与的轮数', value: calc.winRate, cell: function (r) { return fmt.pct(calc.winRate(r)); } },
      { key: 'dirRate', title: '方向胜率', tip: '净方向押对的轮数 ÷ 有净方向的轮数。只看方向判断准不准, 不管仓位大小', value: calc.dirRate, cell: function (r) { return fmt.pct(calc.dirRate(r)); } },
      { key: 'pf', title: '盈亏比', tip: '盈利轮次的总盈利 ÷ 亏损轮次的总亏损, 大于 1 才是赚的', value: calc.profitFactor, cell: function (r) { return fmt.ratio(calc.profitFactor(r)); } },
      { key: 'volume', title: '成交额', tip: '买入额 + 卖出额', value: calc.volume, cell: function (r) { return fmt.usd(calc.volume(r)); } },
      { key: 'buy', title: '买入额', tip: '买入花掉的 USDT', value: calc.buy, cell: function (r) { return fmt.usd(calc.buy(r)); } },
      { key: 'sell', title: '卖出额', tip: '卖出的成交金额(未扣手续费)', value: calc.sell, cell: function (r) { return fmt.usd(calc.sell(r)); } },
      { key: 'avgBuy', title: '均买价', tip: '买入金额 ÷ 买入份额。接近 0.5 多是开盘就进, 接近 1 多是临收盘追确定性', value: calc.avgBuy, cell: function (r) { return fmt.price(calc.avgBuy(r)); } },
      { key: 'margin', title: '利润率', tip: '净盈亏 ÷ 成交额', value: calc.margin, cell: function (r) { return fmt.pct(calc.margin(r)); } },
      { key: 'maker', title: '挂单占比', tip: '挂单(maker)成交额 ÷ 成交额, 高的多是做市地址', value: calc.makerShare, cell: function (r) { return fmt.pct(calc.makerShare(r)); } },
      { key: 'fees', title: '手续费', tip: '付出的手续费', value: function (r) { return r[R.fees]; }, cell: function (r) { return fmt.usd(r[R.fees]); } },
      { key: 'rebates', title: '返佣', tip: '挂单拿到的返佣', value: function (r) { return r[R.rebates]; }, cell: function (r) { return fmt.usd(r[R.rebates]); } },
      { key: 'stake', title: '每轮买入', tip: '买入额 ÷ 轮数', value: calc.stake, cell: function (r) { return fmt.usd(calc.stake(r)); } },
      { key: 'perRound', title: '每轮盈亏', tip: '净盈亏 ÷ 轮数', value: calc.perRound, cell: function (r) { var v = calc.perRound(r); return v == null ? '–' : ui.pnl(v); } },
      { key: 'lean', title: '方向偏好', align: 'left', cls: 'left', tip: '买入金额里 Up 和 Down 各占多少; 按 Up 的占比排序', value: calc.upShare, cell: function (r) { return ui.leanBar(r[R.buy_a], r[R.buy_b]); } },
      { key: 'phases', title: '入场时间', align: 'center', cls: 'center', tip: '买入金额在一轮里的时间分布: 灰色是开盘前, 后面每根是一段(5 分钟市场每段 1 分钟); 按最后两段的占比排序', value: calc.lateShare, cell: function (r) { return ui.phaseBars(calc.phases(r)); } },
      { key: 'last', title: '最近活跃', tip: '最后一次成交所在的轮次', value: function (r) { return r[R.last]; }, cell: function (r) {
        var start = r[R.last], offset = range.offsetFor(start);
        return range.multi ? fmt.dateTime(start, offset) : fmt.clock(start, offset);
      } }
    ];
    if (range.multi) {
      list.push({ key: 'days', title: '盈利天数', tip: '盈利的天数 / 有成交的天数', value: calc.daysWon, cell: function (r) { return calc.daysWon(r) + ' / ' + calc.daysActive(r); } });
      list.push({ key: 'trend', title: '每日盈亏', align: 'center', cls: 'center', tip: '所选日期里每天的盈亏', fixed: true, cell: function (r) {
        return PB.charts.spark(range.daily(r[0]), { width: Math.max(40, Math.min(120, range.days.length * 10)) });
      } });
    }
    return list;
  }

  // ---------- 筛选与排序 ----------
  var listCache = { key: null, rows: null };
  function listRows(range, cols) {
    var key = [range.key, state.sort, state.dir, state.quick, state.query, state.minRounds, state.minVolume, state.role,
      state.quick === 'watch' ? PB.watch.items.length : 0].join('~');
    if (listCache.key === key) return listCache.rows;
    var R = PB.R, rows = range.rows, query = state.query.trim().toLowerCase();
    var minVolume = state.minVolume * PB.MICRO;
    if (state.quick !== 'all' || query || state.minRounds || minVolume || state.role !== 'all') {
      rows = rows.filter(function (row) {
        if (state.quick === 'watch' && !PB.watch.has(row[0])) return false;
        if (state.quick === 'win' && !(row[R.pnl] > 0)) return false;
        if (state.quick === 'lose' && !(row[R.pnl] < 0)) return false;
        if (state.minRounds && row[R.rounds] < state.minRounds) return false;
        if (minVolume && calc.volume(row) < minVolume) return false;
        if (state.role !== 'all') {
          var share = calc.makerShare(row);
          if (share == null) return false;
          if (state.role === 'taker' && share >= 0.2) return false;
          if (state.role === 'maker' && share <= 0.8) return false;
          if (state.role === 'mixed' && (share < 0.2 || share > 0.8)) return false;
        }
        if (query) {
          var lower = row[0].toLowerCase();
          if (lower.indexOf(query) < 0 && PB.nameOf(row[0]).toLowerCase().indexOf(query) < 0) return false;
        }
        return true;
      });
    }
    var column = cols.filter(function (item) { return item.key === state.sort; })[0];
    if (column && column.value && !(state.sort === 'pnl' && state.dir === 'desc')) {
      var keyed = rows.map(function (row) { return { row: row, value: column.value(row) }; });
      var sign = state.dir === 'asc' ? 1 : -1;
      keyed.sort(function (a, b) {
        var x = a.value, y = b.value;
        if (x == null || x !== x) return (y == null || y !== y) ? 0 : 1;      // 没有数值的排最后
        if (y == null || y !== y) return -1;
        if (x === y) return b.row[R.pnl] - a.row[R.pnl];
        return x < y ? -sign : sign;
      });
      rows = keyed.map(function (item) { return item.row; });
    } else if (rows === range.rows) {
      rows = range.rows;        // 默认就是按盈亏从高到低
    }
    listCache = { key: key, rows: rows };
    return rows;
  }

  function exportCsv(range, rows) {
    var R = PB.R, usd = function (value) { return value == null ? '' : (value / PB.MICRO).toFixed(6); };
    var ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
    var header = ['序号', '地址', '名称', '净盈亏', '轮数', '盈利轮数', '亏损轮数', '胜率', '方向胜率', '盈亏比', '成交额', '买入额', '卖出额',
      '均买价', '利润率', '挂单占比', '手续费', '返佣', '买入Up金额', '买入Down金额', '最近活跃'];
    var body = rows.map(function (row, index) {
      return [index + 1, row[0], PB.nameOf(row[0]), usd(row[R.pnl]), row[R.rounds], row[R.wins], row[R.losses], ratio(calc.winRate(row)),
        ratio(calc.dirRate(row)), ratio(calc.profitFactor(row)), usd(calc.volume(row)), usd(calc.buy(row)), usd(calc.sell(row)),
        ratio(calc.avgBuy(row)), ratio(calc.margin(row)), ratio(calc.makerShare(row)), usd(row[R.fees]), usd(row[R.rebates]),
        usd(row[R.buy_a]), usd(row[R.buy_b]), fmt.dateTime(row[R.last], range.offsetFor(row[R.last]))];
    });
    PB.csv('predict-rank-' + range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '') + '.csv', header, body);
  }

  // ---------- 上半部分: 指标卡、盈亏分布、谁在赚钱 ----------
  function drawSummary(range) {
    var R = PB.R, sum = range.summary();
    var kpis = h('div', { class: 'kpis' },
      ui.kpi('参与地址', fmt.int(sum.accounts), '盈利 ' + fmt.int(sum.winners) + ' · 亏损 ' + fmt.int(sum.losers),
        { title: '在已结算的轮次里有过成交的地址数' }),
      ui.kpi('盈利地址占比', fmt.pct(sum.accounts ? sum.winners / sum.accounts : null), '赚钱的地址占多少'),
      ui.kpi('市场成交额', fmt.compact(sum.marketVolume), '每笔成交只算一次(吃单一侧)', { title: fmt.usd(sum.marketVolume) + ' USDT' }),
      ui.kpi('手续费合计', fmt.compact(sum.fees), '其中返佣给挂单方 ' + fmt.compact(sum.rebates), { title: fmt.usd(sum.fees) + ' USDT' }),
      ui.kpi('全体合计盈亏', fmt.compact(sum.net, true), '也就是平台净收的手续费', { tone: ui.tone(sum.net), title: '所有地址的盈亏加起来: ' + fmt.signed(sum.net) + ' USDT。大家互相输赢会抵消, 剩下亏掉的就是平台净收的手续费' }),
      ui.kpi('已结算轮次', fmt.int(range.settled) + (range.total ? ' / ' + fmt.int(range.total) : ''),
        'Up ' + sum.up + ' · Down ' + sum.down + (sum.tie ? ' · 平 ' + sum.tie : '')));

    var hist = calc.histogram(range.rows);
    var chart = h('div');
    PB.charts.bars(chart, {
      height: 190, labels: true, xLabels: 'all', left: 0, label: '盈亏分布',
      items: hist.buckets.map(function (bucket) {
        return {
          label: bucket.label.replace(/ /g, ''), short: bucket.short,
          value: bucket.count, text: fmt.int(bucket.count), cls: bucket.sign < 0 ? 'fill-loss' : 'fill-gain', head: bucket.label + ' USDT',
          rows: [{ label: '地址数', value: fmt.int(bucket.count) }, { label: '合计盈亏', value: fmt.signed(bucket.pnl), tone: ui.tone(bucket.pnl) }]
        };
      })
    });
    var distribution = ui.card('盈亏分布', '按净盈亏(USDT)分档的地址数' + (hist.flat ? ' · 另有 ' + fmt.int(hist.flat) + ' 个不赚不亏' : ''), chart);

    // 谁在赚钱: 按成交方式把地址分三类
    var groups = [
      { label: '吃单为主', hint: '挂单占比低于 20%', count: 0, pnl: 0, winners: 0 },
      { label: '两种都有', hint: '挂单占比 20% ~ 80%', count: 0, pnl: 0, winners: 0 },
      { label: '挂单为主', hint: '挂单占比高于 80%', count: 0, pnl: 0, winners: 0 }
    ];
    range.rows.forEach(function (row) {
      var share = calc.makerShare(row);
      if (share == null) return;
      var group = groups[share < 0.2 ? 0 : share > 0.8 ? 2 : 1];
      group.count++;
      group.pnl += row[R.pnl];
      if (row[R.pnl] > 0) group.winners++;
    });
    var bottom = 0;
    for (var n = range.rows.length - 1; n >= Math.max(0, range.rows.length - 10); n--) if (range.rows[n][R.pnl] < 0) bottom += range.rows[n][R.pnl];
    var who = ui.card('谁在赚钱', '按成交方式分组',
      ui.table({
        columns: [
          { key: 'label', title: '类型', align: 'left', cls: 'left', cell: function (g) { return h('span', { title: g.hint }, g.label); } },
          { key: 'count', title: '地址数', cell: function (g) { return fmt.int(g.count); } },
          { key: 'win', title: '盈利占比', cell: function (g) { return fmt.pct(g.count ? g.winners / g.count : null); } },
          { key: 'pnl', title: '合计盈亏', cell: function (g) { return ui.pnl(g.pnl); } }
        ],
        rows: groups
      }),
      h('p', { class: 'note', style: { 'margin-top': '10px' } },
        '盈利前 10 名合计 ', ui.pnl(sum.topGain), sum.gain ? '(占全部盈利的 ' + fmt.pct(sum.topGain / sum.gain, 0) + ')' : '',
        ' · 亏损前 10 名合计 ', ui.pnl(bottom)));
    return [kpis, h('div', { class: 'cols-main' }, distribution, who)];
  }

  // ---------- 表格 ----------
  function drawTable(holder, range, ctx) {
    var R = PB.R, all = columns(range);
    var visible = all.filter(function (column) { return state.hidden.indexOf(column.key) < 0; });
    var rows = listRows(range, all);
    var pages = Math.max(1, Math.ceil(rows.length / state.size));
    if (state.page > pages) state.page = pages;
    var from = (state.page - 1) * state.size, slice = rows.slice(from, from + state.size);
    PB.data.wantNames(slice.map(function (row) { return row[0]; }));

    var tableColumns = [
      { key: 'rank', title: '#', align: 'center', cls: 'center rank', tip: '在当前排序和筛选下的名次', cell: function (row, index) { return String(index + 1); } },
      { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (row) { return ui.address(row[0]); } }
    ].concat(visible.map(function (column) {
      return { key: column.key, title: column.title, tip: column.tip, align: column.align, cls: column.cls, sort: !column.fixed, cell: column.cell };
    }));

    PB.clear(holder);
    if (!rows.length) {
      holder.appendChild(ui.empty(range.rows.length ? '没有符合条件的地址' : '这段时间还没有已结算的轮次',
        range.rows.length ? '放宽筛选条件或清空搜索再试试。' : (PB.meta.online ? '可以点右上方的"拉取数据"。' : '')));
      return rows;
    }
    holder.appendChild(ui.table({
      columns: tableColumns, rows: slice, offset: from,
      sort: { key: state.sort, dir: state.dir },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc';
        else { state.sort = key; state.dir = 'desc'; }
        state.preset = '';
        state.page = 1;
        ctx.redraw();
      },
      onRow: function (row) { PB.go('/address/' + row[0]); },
      rowClass: function (row) { return PB.watch.has(row[0]) ? 'is-watch' : ''; }
    }));
    holder.appendChild(ui.pager(rows.length, state, function (sizeChanged) {
      if (sizeChanged) persist();
      drawTable(holder, range, ctx);
    }));
    return rows;
  }

  PB.views.board = {
    title: '排行榜',
    usesRange: true,
    load: function (ctx) { return PB.data.range(ctx.end, ctx.days); },
    draw: function (root, range, ctx) {
      PB.currentRange = range;
      var all = columns(range);
      if (!all.some(function (column) { return column.key === state.sort; })) { state.sort = 'pnl'; state.dir = 'desc'; state.preset = 'profit'; state.minRounds = 0; }
      root.appendChild(h('div', { class: 'stack' }, drawSummary(range)));

      var holder = h('div');
      var search = h('input', { class: 'input', type: 'search', placeholder: '搜地址、昵称或标签', value: state.query, 'aria-label': '搜索地址', style: { width: '220px' } });
      search.addEventListener('input', PB.debounce(function () {
        state.query = search.value;
        state.page = 1;
        drawTable(holder, range, ctx);
      }, 180));

      var columnButton = h('button', { class: 'btn', type: 'button' }, '显示列');
      var columnMenu = ui.popover(columnButton, function (panel) {
        panel.classList.add('two');
        panel.appendChild(h('h3', null, '要显示哪些列'));
        all.forEach(function (column) {
          var box = h('input', { type: 'checkbox' });
          box.checked = state.hidden.indexOf(column.key) < 0;
          box.addEventListener('change', function () {
            state.hidden = state.hidden.filter(function (key) { return key !== column.key; });
            if (!box.checked) state.hidden.push(column.key);
            persist();
            drawTable(holder, range, ctx);
          });
          panel.appendChild(h('label', null, box, column.title));
        });
      });
      var exportButton = h('button', { class: 'btn', type: 'button', title: '把当前筛选出来的全部地址导出成 CSV' }, '导出 CSV');
      exportButton.addEventListener('click', function () { exportCsv(range, listRows(range, all)); });

      function set(patch) { Object.assign(state, patch, { page: 1 }); ctx.redraw(); }
      var toolbar = h('div', { class: 'toolbar' },
        ui.seg(PRESETS.filter(function (preset) { return !preset.multi || range.multi; }).map(function (preset) { return { value: preset.key, label: preset.label, title: preset.tip }; }), state.preset, function (key) {
          var preset = PRESETS.filter(function (item) { return item.key === key; })[0];
          set({ preset: key, sort: preset.sort, dir: preset.dir, minRounds: preset.minRounds, minVolume: preset.minVolume });
        }, '榜单'),
        search,
        ui.seg([{ value: 'all', label: '全部' }, { value: 'watch', label: '只看观察' }, { value: 'win', label: '盈利' }, { value: 'lose', label: '亏损' }],
          state.quick, function (value) { set({ quick: value }); }, '快速筛选'),
        ui.select([0, 5, 10, 30, 50, 100, 200].map(function (value) { return { value: value, label: value ? '至少 ' + value + ' 轮' : '轮数不限' }; }),
          state.minRounds, function (value) { set({ minRounds: +value, preset: '' }); }, '最少轮数'),
        ui.select([0, 100, 1000, 10000, 100000].map(function (value) { return { value: value, label: value ? '成交额 ≥ ' + fmt.int(value) : '成交额不限' }; }),
          state.minVolume, function (value) { set({ minVolume: +value, preset: '' }); }, '最低成交额'),
        ui.select([{ value: 'all', label: '全部类型' }, { value: 'taker', label: '吃单为主' }, { value: 'mixed', label: '两种都有' }, { value: 'maker', label: '挂单为主' }],
          state.role, function (value) { set({ role: value }); }, '成交方式'),
        h('span', { class: 'spacer' }), columnMenu, exportButton);

      var table = h('section', { class: 'card flush', style: { 'margin-top': '14px' } }, toolbar, holder);
      root.appendChild(table);
      drawTable(holder, range, ctx);

      root.appendChild(h('div', { style: { 'margin-top': '14px' } }, ui.help('这些指标是怎么算的', [
        ['净盈亏', '每一轮: 卖出所得(扣手续费) + 返佣 − 买入花费 + 结算时手里份额的兑付。期间买了又卖的也都算进去。'],
        ['胜率', '盈利的轮数 ÷ 参与的轮数。'],
        ['方向胜率', '只看净方向(买得多的那一边)有没有押对, 和仓位大小无关。平局和两边一样多的轮次不计。'],
        ['盈亏比', '盈利轮次的总盈利 ÷ 亏损轮次的总亏损。大于 1 说明整体是赚的。'],
        ['均买价', '买入金额 ÷ 买入份额。0.5 附近多是开盘就进场; 接近 1 多是临近收盘、结果快确定时追进去。'],
        ['挂单占比', '以挂单(maker)方式成交的金额占比。高的通常是做市地址, 它们还会拆分/合并份额, 所以卖出额可能远大于买入额。'],
        ['入场时间', '买入金额在一轮里的分布: 开盘前, 以及把一轮均分成 5 段(5 分钟市场就是每分钟一段)。'],
        ['市场成交额', '每笔成交只按吃单一侧计一次, 所以比各地址成交额相加要小。']
      ])));
    }
  };
})();
