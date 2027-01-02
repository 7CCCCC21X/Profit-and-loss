// 策略: 先从已经拉下来的各轮里找规律(不用录订单簿): 这段时间的结论、常见打法的成绩、多早能看出结果、连续以后的下一轮;
// 再往下是订单簿: 录订单簿 -> 看市场定价准不准、盘口有多厚 -> 在录下来的订单簿上回测吃单规则。
// 订单簿的录制、统计和回测都在看板服务那一头做; 各轮的规律在页面上算(PB.calc.patterns)。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var SPANS = [1, 3, 7, 14, 30];
  var SIDES = [
    { value: 'favorite', label: '买热门方', title: '卖一价更高(市场认为更可能赢)的一边' },
    { value: 'underdog', label: '买冷门方', title: '卖一价更低的一边' },
    { value: 'up', label: '只买 Up' },
    { value: 'down', label: '只买 Down' },
    { value: 'momentum', label: '追涨', title: '最近一段时间价格涨了的一边' },
    { value: 'reversal', label: '抄底', title: '最近一段时间价格跌了的一边' }
  ];
  var SIDE_LABEL = {};
  SIDES.forEach(function (side) { SIDE_LABEL[side.value] = side.label; });
  var EXIT_LABEL = { settle: '结算', takeProfit: '止盈', stopLoss: '止损', timed: '到点平仓' };
  var RESULT_LABEL = { up: 'Up', down: 'Down', tie: '平局' };
  var DEFAULT_FORM = {
    side: ['favorite'], from: '60', to: '5', min: '0', max: '1', lookback: '30', move: '0.05',
    stake: '100', latency: '0.5', spread: '', tp: '', sl: '', exit: '',
    entries: '', top: '', sort: 'pnl'          // 批量比较时: 至少成交几次、显示前几组、按盈亏还是收益率排
  };

  // 统计范围记在这个标签页里(sessionStorage): 刷新、换市场(会重新打开一页)、从回放退回来都还是这个范围; 关了标签页再开是默认的近 7 天。
  // hours: 看的是滚动近几个小时(近 24H), 这时 end / days 不看; 0 是按天看
  var RANGE_KEY = 'predict-board.strategy-range';
  function savedRange() {
    var saved = null;
    try { saved = JSON.parse(window.sessionStorage.getItem(RANGE_KEY) || 'null'); } catch (error) { saved = null; }
    saved = saved && typeof saved === 'object' ? saved : {};
    return { end: PB.dates.valid(saved.end) ? saved.end : null, days: SPANS.indexOf(saved.days) >= 0 ? saved.days : 7, hours: saved.hours === 24 ? 24 : 0 };
  }
  function saveRange() {
    try { window.sessionStorage.setItem(RANGE_KEY, JSON.stringify({ end: state.end, days: state.days, hours: state.hours })); } catch (error) { /* 记不下来就算了 */ }
  }
  var state = Object.assign(savedRange(), { mode: 'ret' });
  var STAKE = 100;               // 常见打法: 每次投多少 USDT(算合计和回撤用)
  var calc = PB.calc;
  var form = Object.assign({}, DEFAULT_FORM, PB.store.get('strategy-form', {}));
  if (!Array.isArray(form.side) || !form.side.length) form.side = ['favorite'];
  // 最近一次回测: { loading } / { error } / { data }, 都带着它是按哪个统计范围(range)算的。
  // 批量比较的还可能带着 detail: 在对比表里点了"看明细"的那一组 { index, params, loading / error / data }
  var run = null;
  var painter = null;            // 当前页面上负责把回测结果画出来的函数
  var pager = { page: 1, size: 25 };

  function lab(name, params) { return PB.source.lab(name, params || {}); }
  function endDay() { return state.end && state.end < PB.today() ? state.end : PB.today(); }
  // 滚动近几个小时; 离线快照里只有整天的数据, 没有
  function rolling() { return PB.meta.snapshot ? 0 : state.hours; }
  function rangeKey() { return rolling() ? rolling() + 'h' : endDay() + ' ' + state.days; }
  function rangeText(key) {
    if (/^\d+h$/.test(key)) return '过去 ' + parseInt(key, 10) + ' 小时';
    var parts = key.split(' ');
    return parts[1] === '1' ? parts[0] + ' 当天' : '截止到 ' + parts[0] + ' 的近 ' + parts[1] + ' 天';
  }
  function signed(value, digits) {
    if (value == null || !isFinite(value)) return '–';
    var text = fmt.num(value, digits == null ? 2 : digits);
    return value > 0 && !/^0(\.0+)?$/.test(text) ? '+' + text : text;
  }
  function money(value) { return h('span', { class: ui.tone(value) }, signed(value)); }
  function percent(value, digits) { return value == null ? '–' : signed(value * 100, digits == null ? 1 : digits) + '%'; }
  function clockOf(seconds) { return fmt.clock(seconds, PB.meta.utcOffset); }
  function dayTime(seconds) { return fmt.dateTime(seconds, PB.meta.utcOffset); }
  var bytes = fmt.bytes;

  // ---------- 录制状态 ----------
  function recorderCard(recorder, ctx) {
    var store = recorder.store, refresh = h('button', { class: 'btn small', type: 'button' }, '刷新');
    refresh.addEventListener('click', function () { ctx.reload(); });
    var chip;
    if (store && store.recording) chip = h('span', { class: 'chip ok' }, h('span', { class: 'dot' }), '正在录');
    else if (recorder.managed && recorder.running) chip = h('span', { class: 'chip busy' }, h('span', { class: 'dot' }), '已经开始录, 等第一帧');
    else chip = h('span', { class: 'chip bad' }, h('span', { class: 'dot' }), '没在录');
    var card = ui.card('订单簿录制', null);
    card.querySelector('.card-head').appendChild(h('span', { class: 'head-tools' }, chip, refresh));
    // 看板只在后台录第一个市场的订单簿(录制每秒都要问一次接口): 别的市场没录过的, 说清楚要另外怎么录
    var first = (PB.meta.markets || [])[0], other = !!first && first.series !== PB.meta.series && !recorder.managed;
    var elsewhere = other ? '看板只在后台录 ' + first.label + ' 的订单簿(录制每秒都要问一次接口)。这个市场想录的话, 另外运行 predict book record --series '
      + PB.meta.series + '(和看板用同一个数据目录)。' : '';
    if (!store || !store.exists || (other && !store.rounds)) {
      card.appendChild(h('div', { class: 'card-body' }, ui.empty('还没有录制数据',
        other ? elsewhere : recorder.error && !/不存在/.test(recorder.error) ? recorder.error
          : (recorder.managed ? '刚开始录, 过一会儿点"刷新"。' : '启动看板时加上 --record(或设置环境变量 PREDICT_RECORD=1), 看板就会在后台一直录; 也可以单独运行 predict book record。'),
        h('p', { class: 'note' }, '录制只读公开的订单簿, 每秒一次。至少录满几轮(每轮 ' + PB.roundSpan() + '), 下面的统计才有内容; 想得出靠谱的结论, 要录上好几天。'))));
      return card;
    }
    card.appendChild(h('div', { class: 'card-body' }, h('div', { class: 'kpis' },
      ui.kpi('已录轮数', fmt.int(store.rounds), '其中 ' + fmt.int(store.resolved) + ' 轮已结算'),
      ui.kpi('订单簿帧数', fmt.int(store.frames), store.lastFrameMs ? '最新一帧 ' + fmt.clockSeconds(store.lastFrameMs / 1000, PB.meta.utcOffset) : null),
      ui.kpi('数据大小', bytes(store.fileBytes), '每天大约 20 ~ 30 MB'),
      ui.kpi('时间范围', store.firstStart ? dayTime(store.firstStart) : '–', store.lastStart ? '到 ' + dayTime(store.lastStart) : null))));
    // 磁盘快满了 / 有轮次很久没拿到结算结果: 各说一句
    var disk = PB.calc.diskNote(store.disk, false, true);
    if (disk) card.appendChild(h('p', { class: 'note card-body' + (disk.full ? ' loss' : '') }, h('strong', null, disk.title + ': '), disk.text));
    if (store.unresolved > 0) {
      card.appendChild(h('p', { class: 'note card-body' }, fmt.int(store.unresolved) + ' 轮收盘很久了还没拿到结算结果(最早的是 ' +
        dayTime(store.oldestUnresolved) + ' 那一轮); 录制器开着的时候会慢慢补收盘 30 天以内的。'));
    }
    if (!store.recording) {
      // 看板负责录的时候分两种: 录制在运行但还没有新的一帧(刚启动, 或者暂时拿不到数据); 录制停了(过一会儿会自动重新开始)
      card.appendChild(h('p', { class: 'note card-body' }, !recorder.managed
        ? (other ? '现在没有在录。' + elsewhere : '现在没有在录。启动看板时加上 --record, 或者单独运行 predict book record。')
        : recorder.running
          ? '录制在运行, 但最近半分钟没有录到新的一帧: 刚启动的话, 过几秒点"刷新"就好; 一直这样的话, 原因见下面的输出。'
          : '看板负责的录制现在停着' + (recorder.exit != null ? '(上次结束时的代码 ' + recorder.exit + ')' : '') + ', 它会自动重新开始; 原因见下面的输出。'));
    }
    if (recorder.log && recorder.log.length) {
      card.appendChild(h('details', { class: 'help card-body' }, h('summary', null, '录制最近的输出'),
        h('pre', { class: 'loglines' }, recorder.log.join('\n'))));
    }
    return card;
  }

  // ---------- 日期范围 ----------
  function rangeBar(ctx) {
    var today = PB.today(), end = endDay();
    var picker = h('input', { class: 'input num', type: 'date', value: end, max: today, 'aria-label': '统计到哪一天' });
    // 和别的页面的日期栏一样: 选近 24H 就回到今天; 从近 24H 挑了别的日子, 看的是那一天
    function use(range) {
      state.hours = range.hours || 0;
      if (range.hours) { state.end = null; state.days = 1; }
      if ('end' in range) state.end = range.end < today ? range.end : null;
      if (range.days) state.days = range.days;
      saveRange();
      ctx.reload();
    }
    function pick(date) { use({ end: date }); }
    picker.addEventListener('change', function () {
      if (!PB.dates.valid(picker.value) || picker.value > today) return;
      pick(picker.value);
    });
    // 和别的页面的日期栏一样: 往前、往后一天
    var earlier = h('button', { class: 'btn icon', type: 'button', title: '往前一天', 'aria-label': '往前一天' }, '‹');
    earlier.addEventListener('click', function () { pick(PB.dates.add(end, -1)); });
    var later = h('button', { class: 'btn icon', type: 'button', title: '往后一天', 'aria-label': '往后一天', disabled: end >= today ? true : null }, '›');
    later.addEventListener('click', function () { if (end < today) pick(PB.dates.add(end, 1)); });
    return h('div', { class: 'toolbar range-tools' },
      h('span', { class: 'note' }, '统计范围: 截止到'), earlier, picker, later,
      ui.seg((PB.meta.snapshot ? [] : [{ value: '24h', label: '近 24H', title: '滚动近 24 小时(跨零点不截断, 刚过零点也能看完整 24 小时数据)' }])
        .concat(SPANS.map(function (count) { return { value: count, label: count === 1 ? '当天' : '近 ' + count + ' 天' }; })),
      // 这一页不会自己更新: 选着的那一档再点一次也重新取(近 24 小时的跟着时间往前走)
      rolling() ? rolling() + 'h' : state.days, function (value) { use(value === '24h' ? { hours: 24 } : { days: +value }); }, '统计几天', true),
      h('span', { class: 'spacer' }),
      h('span', { class: 'note' }, '下面的规律、定价、盘口和回测都按这个范围算' + (rolling() ? '; 再点一次"近 24H"换成最新的' : '')));
  }

  // ---------- 定价校准 ----------
  function heatCell(cell, checkpoint) {
    if (!cell.n) return h('td', { class: 'heat none' }, '–');
    var edge = cell.winRate - cell.avgPrice, value = state.mode === 'ret' ? cell.ret : edge;
    var strength = PB.clamp(Math.abs(value) / (state.mode === 'ret' ? 0.3 : 0.15), 0, 1) * PB.clamp(cell.n / 20, 0.25, 1);
    var td = h('td', { class: 'heat' + (cell.n < 5 ? ' thin' : ''), tabindex: 0 },
      h('i', { class: 'heat-fill ' + (value >= 0 ? 'bg-gain' : 'bg-loss'), style: { opacity: (0.06 + 0.4 * strength).toFixed(2) } }),
      h('span', { class: 'heat-value' }, state.mode === 'ret' ? percent(value) : signed(value * 100, 1)),
      h('small', null, cell.n + ' 次'));
    PB.hint(td, function () {
      return {
        head: '收盘前 ' + checkpoint + ' 秒 · 卖一价 ' + fmt.price(cell.from, 2) + '~' + fmt.price(cell.to, 2),
        rows: [
          { label: '买入机会', value: cell.n + ' 次' },
          { label: '实际赢了', value: fmt.num(cell.wins, cell.wins % 1 ? 1 : 0) + ' 次 (' + fmt.pct(cell.winRate, 0) + ')' },
          { label: '平均买入价', value: fmt.price(cell.avgPrice, 3) },
          { label: '胜率 − 买入价', value: signed(edge * 100, 1) + ' 个百分点', tone: ui.tone(edge) },
          { label: '每 1 USDT 平均', value: percent(cell.ret) + (cell.retErr != null ? ' ± ' + fmt.num(cell.retErr * 100, 1) + '%' : ''), tone: ui.tone(cell.ret) }
        ]
      };
    });
    return td;
  }
  // 定价校准的那张表(按 state.mode 写每 1 USDT 赚多少, 或者胜率 − 买入价)
  function heatTable(analysis) {
    var head = h('tr', null, h('th', { class: 'left', scope: 'col' }, '卖一价'));
    analysis.calibration.forEach(function (column) { head.appendChild(h('th', { class: 'num', scope: 'col' }, '前 ' + column.secondsLeft + ' 秒')); });
    var body = h('tbody');
    for (var bucket = analysis.buckets - 1; bucket >= 0; bucket--) {
      var first = analysis.calibration[0].cells[bucket];
      var row = h('tr', null, h('th', { scope: 'row', class: 'nowrap' }, fmt.price(first.from, 2) + ' ~ ' + fmt.price(first.to, 2)));
      for (var index = 0; index < analysis.calibration.length; index++) {
        row.appendChild(heatCell(analysis.calibration[index].cells[bucket], analysis.calibration[index].secondsLeft));
      }
      body.appendChild(row);
    }
    return h('div', { class: 'table-wrap' }, h('table', { class: 'tbl heat-table' }, h('thead', null, head), body));
  }
  function calibrationCard(analysis) {
    // 换看哪一项只重画这张表: 页面不跳, 焦点留在按钮上(以前整页重画, 滚动位置往上跳一截、焦点掉到页面最上面)
    var tableBox = h('div');
    var toggle = ui.seg([
      { value: 'ret', label: '每 1 USDT 赚多少', title: '按卖一价买入、拿到结算, 扣掉吃单手续费后平均每投入 1 USDT 的盈亏' },
      { value: 'edge', label: '胜率 − 买入价', title: '实际胜率比买入价高出多少个百分点; 大于 0 才说明价格偏便宜(还没扣手续费)' }
    ], state.mode, function (mode) { state.mode = mode; PB.clear(tableBox).appendChild(heatTable(analysis)); }, '显示什么');
    var card = ui.card('市场定价准不准', '已结算 ' + fmt.int(analysis.resolved) + ' 轮 · Up ' + analysis.up + ' / Down ' + analysis.down + (analysis.ties ? ' / 平局 ' + analysis.ties : ''));
    card.appendChild(h('div', { class: 'toolbar' }, toggle, h('span', { class: 'spacer' }),
      h('span', { class: 'note' }, '行: 当时的卖一价 · 列: 距收盘还有多久 · 每一轮每个方向只算一次')));
    if (!analysis.resolved) {
      card.appendChild(h('div', { class: 'card-body' }, ui.empty('这段时间还没有已结算的轮次', '录制满一轮并结算之后, 这里才有数。')));
      return card;
    }
    tableBox.appendChild(heatTable(analysis));
    card.appendChild(tableBox);
    card.appendChild(h('div', { class: 'card-body' },
      ui.legend([{ cls: 'bg-gain', label: '买了划算(颜色越深越明显)' }, { cls: 'bg-loss', label: '买了吃亏' }]),
      h('p', { class: 'note' }, '次数少于 5 的格子数字是灰的: 样本太少, 别当真。' +
        (analysis.resolved < 200 ? '目前一共只有 ' + analysis.resolved + ' 轮已结算的数据, 整张表的波动都还很大, 多录几天再下结论。' : '') + staleNote(analysis.staleFrames) +
        (analysis.guessedFees > 0 ? '有 ' + fmt.int(analysis.guessedFees) + ' 轮接口没给吃单费率, "每 1 USDT 赚多少"里这些轮的手续费按最近一次知道的费率(一次都没有就按 2%)估的。' : ''))));
    return card;
  }

  // ---------- 盘口厚度 ----------
  function liquidityCard(analysis) {
    var rows = analysis.liquidity.filter(function (row) { return row.samples > 0; });
    var columns = [
      { title: '距收盘', align: 'left', cls: 'nowrap', cell: function (row) { return row.secondsLeft + ' 秒'; } },
      { title: '价差', align: 'num', tip: '卖一价 − 买一价的中位数', cell: function (row) { return fmt.price(row.spread, 3); } },
      { title: '卖一量(份)', align: 'num', cell: function (row) { return row.top == null ? '–' : fmt.int(row.top); } },
      { title: '0.02 以内(份)', align: 'num', tip: '卖一价往上 0.02 以内一共挂了多少份', cell: function (row) { return row.depth2c == null ? '–' : fmt.int(row.depth2c); } },
      { title: '0.05 以内(份)', align: 'num', cell: function (row) { return row.depth5c == null ? '–' : fmt.int(row.depth5c); } }
    ];
    ((rows[0] || analysis.liquidity[0] || {}).slip || []).forEach(function (slot, position) {
      columns.push({
        title: '吃 ' + fmt.num(slot.budget, 0) + ' U 多付', align: 'num', tip: '一次吃单买这么多, 成交均价比卖一价高出多少(只算吃得满的时候)',
        cell: function (row) {
          var item = row.slip[position];
          return fmt.price(item.slip, 4) + (item.short >= 0.005 ? ' (' + fmt.pct(item.short, 0) + ' 吃不满)' : '');
        }
      });
    });
    columns.push({ title: '没卖盘', align: 'num', tip: '这个方向根本没有人挂卖单的比例(快收盘时赢面大的一边常常这样)', cell: function (row) { return fmt.pct(row.noAsk, 0); } });
    var card = ui.card('盘口有多厚', '各时刻的中位数, 两个方向都算');
    card.appendChild(rows.length ? ui.table({ columns: columns, rows: rows })
      : h('div', { class: 'card-body' }, ui.empty('这段时间没有录到订单簿')));
    return card;
  }

  // ---------- 回测 ----------
  function field(label, key, placeholder, tip) {
    var input = h('input', { id: 'strategy-' + key, class: 'input num', type: 'text', value: form[key], placeholder: placeholder || '', title: tip || null, autocomplete: 'off', spellcheck: 'false', inputmode: 'decimal' });
    input.addEventListener('input', function () { form[key] = input.value; });
    return ui.formRow(label, input);
  }
  function request() { return PB.calc.backtestRequest(form, endDay(), state.days, rolling()); }
  function shortStrategy(strategy) {
    var parts = [SIDE_LABEL[strategy.side] || strategy.side, '前 ' + strategy.from + '~' + strategy.to + ' 秒',
      '价 ' + fmt.price(strategy.minPrice, 2) + '~' + fmt.price(strategy.maxPrice, 2)];
    if (strategy.side === 'momentum' || strategy.side === 'reversal') parts.push(strategy.lookback + ' 秒变动 ≥ ' + fmt.price(strategy.minMove, 2));
    if (strategy.takeProfit != null) parts.push('止盈 ' + fmt.price(strategy.takeProfit, 2));
    if (strategy.stopLoss != null) parts.push('止损 ' + fmt.price(strategy.stopLoss, 2));
    if (strategy.exitAt != null) parts.push('前 ' + strategy.exitAt + ' 秒平仓');
    return parts.join(' · ');
  }
  function adopt(strategy) {       // 把批量比较里的一组参数填回表单
    form.side = [strategy.side];
    form.from = String(strategy.from); form.to = String(strategy.to);
    form.min = String(strategy.minPrice); form.max = String(strategy.maxPrice);
    form.lookback = String(strategy.lookback); form.move = String(strategy.minMove);
    form.tp = strategy.takeProfit == null ? '' : String(strategy.takeProfit);
    form.sl = strategy.stopLoss == null ? '' : String(strategy.stopLoss);
    form.exit = strategy.exitAt == null ? '' : String(strategy.exitAt);
  }

  // 批量比较的结果: 对比表一直留着; 点一组的"看明细", 只回测那一组, 明细画在表下面(表单不动, 想接着改可以把那组参数填回表单)
  function gridResult(owner, hooks) {
    var data = owner.data, params = owner.params || {}, box = h('div');
    var entries = +(params.entries || 1), picked = owner.detail ? data.results[owner.detail.index] : null;
    var csv = h('button', { class: 'btn small', type: 'button', title: '把这张对比表导出成 CSV' }, '导出 CSV');
    csv.addEventListener('click', function () { exportGrid(owner); });
    box.appendChild(h('div', { class: 'toolbar card-body grid-head' }, h('span', { class: 'note' }, '比较了 ' + data.combinations + ' 组参数, ' + data.qualified + ' 组' +
      (entries > 1 ? '成交不少于 ' + entries + ' 次' : '有成交') + ', 按' + (params.sort === 'roi' ? '收益率' : '盈亏') + '从高到低显示前 ' + data.results.length + ' 组(共 ' + data.rounds + ' 轮数据)。' +
      staleNote(data.staleFrames) + (data.results.some(function (row) { return row.guessedFees > 0; }) ?
        '有的组合里有交易所在的那一轮接口没给吃单费率, 手续费按最近一次知道的费率(一次都没有就按 2%)估的。' : '')), h('span', { class: 'spacer' }), data.results.length ? csv : null));
    box.appendChild(ui.table({
      rows: data.results,
      columns: [
        { title: '#', align: 'num', cell: function (row, index) { return index + 1; } },
        { title: '策略', align: 'left', cls: 'nowrap', cell: function (row) { return shortStrategy(row.strategy); } },
        { title: '次数', align: 'num', cell: function (row) { return fmt.int(row.entries); } },
        { title: '胜率', align: 'num', cell: function (row) { return fmt.pct(row.winRate, 0); } },
        { title: '盈亏', align: 'num', cell: function (row) { return money(row.pnl); } },
        { title: '收益率', align: 'num', cell: function (row) { return h('span', { class: ui.tone(row.roi) }, percent(row.roi)); } },
        { title: '最大回撤', align: 'num', cell: function (row) { return fmt.num(row.maxDrawdown, 2); } },
        { title: '前半段', align: 'num', tip: '按时间先后把交易对半分, 前一半的盈亏', cell: function (row) { return money(row.firstHalf); } },
        { title: '后半段', align: 'num', cell: function (row) { return money(row.secondHalf); } },
        { title: '', align: 'left', cls: 'nowrap', cell: function (row, index) {
          var button = h('button', { class: 'btn small', type: 'button', 'aria-pressed': row === picked ? 'true' : 'false', 'data-keep': 'detail-' + index }, row === picked ? '正在看' : '看明细');
          button.addEventListener('click', function () { if (row !== picked) hooks.detail(index); });
          return button;
        } }
      ],
      rowClass: function (row) { return row === picked ? 'is-picked' : ''; },
      // 点整行(策略的名字也在这一行里)就是看这一组的明细: 手机上表比屏幕宽, 不用滑到最右边找按钮
      onRow: function (row) { if (row !== picked) hooks.detail(data.results.indexOf(row)); }
    }));
    box.appendChild(h('p', { class: 'note card-body' }, '从很多组参数里挑出来的最好成绩, 多半有运气成分。前半段、后半段都赚, 而且次数够多的, 才值得再看。'));
    if (owner.detail) box.appendChild(detailBox(owner, hooks));
    return box;
  }
  function detailBox(owner, hooks) {
    var detail = owner.detail, row = owner.data.results[detail.index];
    var fill = h('button', { class: 'btn small', type: 'button', title: '把这一组的参数填回上面的表单, 可以接着改了再回测' }, '把这组参数填回表单');
    fill.addEventListener('click', function () { hooks.adopt(row.strategy); });
    var close = h('button', { class: 'btn small', type: 'button' }, '收起明细');
    close.addEventListener('click', function () { hooks.close(); });
    var body = detail.loading ? timerNote(detail.startedAt)
      : detail.error ? h('div', { class: 'card-body' }, ui.empty('没能算出来', detail.error)) : singleResult(detail.data);
    return h('section', { class: 'grid-detail', 'aria-label': '第 ' + (detail.index + 1) + ' 组的明细' },
      h('div', { class: 'toolbar card-body' }, h('b', null, '第 ' + (detail.index + 1) + ' 组的明细'), h('span', { class: 'note' }, shortStrategy(row.strategy)),
        h('span', { class: 'spacer' }), fill, close), body);
  }
  // 一次回测看的是哪一段开盘的轮次(回答里的 from / to, 含头不含尾): 近 24 小时的跟着时间走, 写清楚算的时候是哪一段
  function windowText(data) { return dayTime(data.from) + ' ~ ' + dayTime(data.to); }
  // 对比表导出成 CSV: 每一组的规则拆成几列, 后面是成绩。文件开头写明样本(几轮、几天、丢了几帧、哪些手续费是估的)、
  // 怎么挑的(成交至少几次、按什么排)和每一组都一样的执行条件(每次投多少、下单延迟、价差), 离开页面也知道这些数是怎么来的
  function exportGrid(owner) {
    var params = owner.params || {}, data = owner.data || {};
    function num(value, digits) { return value == null || !isFinite(value) ? '' : (+value).toFixed(digits); }
    var days = +params.days || 1, guessed = (data.results || []).filter(function (row) { return row.guessedFees > 0; }).length;
    var notes = [
      ['统计范围', params.hours ? '滚动近 ' + params.hours + ' 小时(' + windowText(data) + ', ' + PB.meta.timezone + ')'
        : (days > 1 ? PB.dates.add(params.date, 1 - days) + ' ~ ' : '') + params.date + '(' + days + ' 天, ' + PB.meta.timezone + ')'],
      ['市场', PB.marketLabel()],
      ['样本', fmt.int(data.rounds || 0) + ' 轮有录制的订单簿' + (data.staleFrames ? '; ' + fmt.int(data.staleFrames) + ' 帧接口给的是旧盘口, 当作没录到' : '')],
      ['比较了几组', fmt.int(data.combinations || 0) + ' 组参数, ' + fmt.int(data.qualified || 0) + ' 组' + (+params.entries > 1 ? '成交不少于 ' + params.entries + ' 次' : '有成交') +
        ', 按' + (params.sort === 'roi' ? '收益率' : '盈亏') + '从高到低列了前 ' + (data.results || []).length + ' 组'],
      ['每一组都一样的', '每次 ' + params.stake + ' USDT · 下单延迟 ' + params.latency + ' 秒' + (params.spread ? ' · 价差 ≤ ' + params.spread : ' · 价差不限')],
      guessed ? ['手续费', guessed + ' 组里有交易所在的那一轮接口没给费率, 按最近一次知道的(一次都没有就按 2%)估的'] : null,
      ['导出时间', PB.exportTime()]
    ].filter(Boolean);
    PB.csv('backtest-' + PB.fileTag() + (params.hours ? PB.today() + '-' + params.hours + 'h' : params.date + (params.days > 1 ? '-' + params.days + 'd' : '')) + '.csv',
      ['名次', '方向', '进场开始(距收盘秒)', '进场结束(距收盘秒)', '卖一价下限', '卖一价上限', '回看秒数', '至少变动', '止盈', '止损', '平仓(距收盘秒)',
        '次数', '胜率', '盈亏', '收益率', '最大回撤', '前半段', '后半段'],
      owner.data.results.map(function (row, index) {
        var s = row.strategy, moving = s.side === 'momentum' || s.side === 'reversal';
        return [index + 1, SIDE_LABEL[s.side] || s.side, s.from, s.to, s.minPrice, s.maxPrice, moving ? s.lookback : '', moving ? s.minMove : '',
          s.takeProfit == null ? '' : s.takeProfit, s.stopLoss == null ? '' : s.stopLoss, s.exitAt == null ? '' : s.exitAt,
          row.entries, num(row.winRate, 4), num(row.pnl, 2), num(row.roi, 4), num(row.maxDrawdown, 2), num(row.firstHalf, 2), num(row.secondHalf, 2)];
      }), notes);
  }
  // "正在算…": 每秒写一下已经算了多久(批量比较、录得多的时候要算一会儿)。秒数读屏不念, 只念"正在算"
  function timerNote(startedAt) {
    var seconds = h('span', { 'aria-hidden': 'true' }), note = h('p', { class: 'note card-body', role: 'status' }, '正在算…', seconds);
    function tick() { seconds.textContent = ' 已用 ' + Math.max(0, Math.floor((Date.now() - (startedAt || Date.now())) / 1000)) + ' 秒'; }
    tick();
    var timer = setInterval(function () { if (!note.isConnected) { clearInterval(timer); return; } tick(); }, 1000);
    return note;
  }
  // 有帧因为"交易所标的更新时间比录到它的时间早了很多"(接口给的可能是旧盘口)没有用的时候, 提醒一句
  function staleNote(frames) {
    return frames > 0 ? '有 ' + fmt.int(frames) + ' 帧订单簿在交易所那边的更新时间比录到它的时间早了 10 秒以上(接口给的可能是旧盘口), 已经当作没录到。' : '';
  }
  // 有的交易所在的那一轮接口没给吃单费率: 手续费按这个系列最近一次知道的费率(一次都没有就按 2%)算的, 说一声
  function guessedFeeNote(count) {
    return count > 0 ? '有 ' + fmt.int(count) + ' 笔交易所在的那一轮接口没给吃单费率, 手续费按最近一次知道的费率(一次都没有就按 2%)估的。' : '';
  }
  function singleResult(data) {
    var box = h('div');
    box.appendChild(h('p', { class: 'note card-body' }, data.strategy.text));
    if (!data.entries) {
      box.appendChild(h('div', { class: 'card-body' }, ui.empty('一笔都没成交',
        data.rounds + ' 轮数据里: ' + data.noSignal + ' 轮没出现信号, ' + data.unfilled + ' 轮有信号但没成交, ' + data.unresolved + ' 轮还没结算。可以放宽价格区间或进场窗口再试。')));
      return box;
    }
    box.appendChild(h('div', { class: 'card-body' }, h('div', { class: 'kpis' },
      ui.kpi('盈亏', signed(data.pnl), '投入 ' + fmt.num(data.cost, 2) + ' · 手续费 ' + fmt.num(data.fees, 2), { tone: ui.tone(data.pnl) }),
      ui.kpi('收益率', percent(data.roi), '盈亏 ÷ 投入', { tone: ui.tone(data.roi) }),
      ui.kpi('进场 / 胜率', fmt.int(data.entries) + ' 次 · ' + fmt.pct(data.winRate, 1), '平均买入价 ' + fmt.price(data.avgPrice, 3)),
      ui.kpi('单笔平均', signed(data.mean), data.stdErr != null ? '± ' + fmt.num(data.stdErr, 2) + ' (标准误)' : '只有一笔', { tone: ui.tone(data.mean) }),
      ui.kpi('最大回撤', fmt.num(data.maxDrawdown, 2), '最好 ' + signed(data.best) + ' · 最差 ' + signed(data.worst)),
      ui.kpi('前半段盈亏', signed(data.firstHalf), '后半段 ' + signed(data.secondHalf),
        { tone: ui.tone(data.firstHalf), title: '把交易按时间先后对半分, 两段各自的盈亏。只有一段赚钱的策略, 多半靠的是运气' }))));
    box.appendChild(h('p', { class: 'note card-body' }, data.rounds + ' 轮有录制: ' + data.noSignal + ' 轮没出现信号, ' + data.unfilled + ' 轮有信号但没成交, ' + data.unresolved + ' 轮还没结算。' +
      (data.entries < 30 ? '只有 ' + data.entries + ' 笔交易, 结果很可能只是运气, 多录几天再看。' : '') + staleNote(data.staleFrames) + guessedFeeNote(data.guessedFees)));

    var total = 0, points = data.trades.map(function (trade, index) { total += trade.pnl; return [index + 1, total]; });
    box.appendChild(h('div', { class: 'card-body' }, h('h3', { class: 'sub-title' }, '累计盈亏(USDT)'), PB.charts.line(h('div'), {
      series: [{ name: '累计盈亏', cls: 'accent', points: [[0, 0]].concat(points) }], height: 200, zero: true, area: true, label: '累计盈亏',
      yFormat: function (value) { return fmt.num(value, 0); }, valueFormat: function (value) { return signed(value); },
      xFormat: function (value) { return value % 1 ? '' : '第 ' + value + ' 笔'; },
      head: function (x) { var trade = data.trades[x - 1]; return trade ? '第 ' + x + ' 笔 · ' + dayTime(trade.round) + ' 轮' : '开始'; },
      extra: function (index) { var trade = data.trades[index - 1]; return trade ? [{ label: '这一笔', value: signed(trade.pnl), tone: ui.tone(trade.pnl) }] : []; }
    })));

    if (data.days.length > 1) {
      box.appendChild(ui.table({
        rows: data.days,
        columns: [
          { title: '日期', align: 'left', cls: 'nowrap', cell: function (row) { return row.day; } },
          { title: '次数', align: 'num', cell: function (row) { return fmt.int(row.entries); } },
          { title: '胜率', align: 'num', cell: function (row) { return fmt.pct(row.entries ? row.wins / row.entries : null, 0); } },
          { title: '投入', align: 'num', cell: function (row) { return fmt.num(row.cost, 2); } },
          { title: '盈亏', align: 'num', cell: function (row) { return money(row.pnl); } },
          { title: '收益率', align: 'num', cell: function (row) { return h('span', { class: ui.tone(row.roi) }, percent(row.roi)); } }
        ]
      }));
    }
    // 交易明细单独一块: 翻页只重画这一块, 上面的数字、曲线和按日的表不动
    var shown = data.trades.slice().reverse(), trades = h('div');
    function drawTrades() {
      PB.clear(trades);
      trades.appendChild(ui.table({
        rows: shown.slice((pager.page - 1) * pager.size, pager.page * pager.size),
        onRow: function (trade) { PB.go(PB.calc.replayPath(trade)); },
        columns: [
          { title: '轮次', align: 'left', cls: 'nowrap', cell: function (trade) {
            return PB.link(PB.calc.replayPath(trade), { title: '回放这一笔: 打开就停在成交的那一秒, 图上标出进场和出场' }, dayTime(trade.round));
          } },
          { title: '方向', align: 'left', cls: 'nowrap', cell: function (trade) { return trade.side; } },
          { title: '成交时刻', align: 'num', cell: function (trade) { return fmt.clockSeconds(trade.entryMs / 1000, PB.meta.utcOffset); } },
          { title: '均价', align: 'num', cell: function (trade) { return fmt.price(trade.entryPrice, 3); } },
          { title: '投入', align: 'num', cell: function (trade) { return fmt.num(trade.cost, 2); } },
          { title: '份数', align: 'num', cell: function (trade) { return fmt.num(trade.shares, 2); } },
          { title: '出场', align: 'left', cls: 'nowrap', cell: function (trade) {
            var text = (EXIT_LABEL[trade.exit] || trade.exit) + (trade.exitPrice != null ? ' ' + fmt.price(trade.exitPrice, 3) : '');
            // 买盘不够厚、只卖掉一部分的, 标出来: 剩下的是拿到结算的
            if (trade.exitPrice != null && trade.sold != null && trade.sold < trade.shares - 1e-9) text += ' · 只卖出 ' + fmt.num(trade.sold, 2) + ' 份';
            return text;
          } },
          { title: '结果', align: 'left', cls: 'nowrap', cell: function (trade) { return RESULT_LABEL[trade.result] || '–'; } },
          { title: '盈亏', align: 'num', cell: function (trade) { return money(trade.pnl); } }
        ]
      }));
      trades.appendChild(ui.pager(shown.length, pager, drawTrades));
    }
    drawTrades();
    box.appendChild(trades);
    return box;
  }

  // 这次回测用的参数, 写成一句话(放在结果上面: 表单改了以后, 还看得出屏幕上的结果是按哪组参数算的)
  function paramsText(params) {
    function list(text) { return String(text).split(',').join(' / '); }
    var sides = String(params.side || '').split(',').filter(Boolean).map(function (side) { return SIDE_LABEL[side] || side; }).join('、');
    var parts = [sides, '距收盘 ' + list(params.from) + ' 秒起到 ' + list(params.to) + ' 秒止进场', '卖一价 ' + list(params.min) + ' ~ ' + list(params.max),
      '每次 ' + params.stake + ' USDT', '延迟 ' + params.latency + ' 秒'];
    if (params.lookback) parts.push('和 ' + list(params.lookback) + ' 秒前比至少变动 ' + list(params.move));
    if (params.spread) parts.push('价差 ≤ ' + params.spread);
    if (params.tp) parts.push('止盈 ' + list(params.tp));
    if (params.sl) parts.push('止损 ' + list(params.sl));
    if (params.exit) parts.push('距收盘 ' + list(params.exit) + ' 秒平仓');
    if (+params.entries > 1) parts.push('至少成交 ' + params.entries + ' 次的');
    if (params.sort === 'roi') parts.push('按收益率排');
    if (params.top) parts.push('列前 ' + params.top + ' 组');
    return parts.join(' · ');
  }
  // "执行条件"收起来的时候, 标题上写着现在是什么
  function execText() {
    return ['下单延迟 ' + (form.latency || '?') + ' 秒', form.spread ? '价差 ≤ ' + form.spread : '价差不限', form.tp ? '止盈 ' + form.tp : '不止盈',
      form.sl ? '止损 ' + form.sl : '不止损', form.exit ? '距收盘 ' + form.exit + ' 秒平仓' : '拿到结算'].join(' · ');
  }
  var execOpen = null;         // "执行条件"展开着没有; null: 还没点过, 填了止盈止损这些就展开
  function backtestCard(data) {
    var card = ui.card('回测吃单策略', '按规则进场 → 按当时录到的盘口逐档成交 → 扣手续费 → 持有到结算或中途平仓');
    var checks = h('div', { class: 'checks', role: 'group', 'aria-label': '买哪一边' });
    SIDES.forEach(function (side) {
      var box = h('input', { type: 'checkbox' });
      box.checked = form.side.indexOf(side.value) >= 0;
      box.addEventListener('change', function () {
        form.side = SIDES.map(function (item) { return item.value; }).filter(function (value) {
          return value === side.value ? box.checked : form.side.indexOf(value) >= 0;
        });
      });
      checks.appendChild(h('label', { title: side.title || null }, box, side.label));
    });
    card.appendChild(checks);
    // 先填的: 进场窗口、价格区间、投入。追涨 / 抄底的两项勾了它们才出来; 延迟、价差、止盈止损收在"执行条件"里
    card.appendChild(h('div', { class: 'form-grid' },
      field('进场: 距收盘多少秒开始', 'from', '60'),
      field('进场: 到距收盘多少秒为止', 'to', '5'),
      field('卖一价不低于', 'min', '0'),
      field('卖一价不高于(也是限价)', 'max', '1'),
      field('每次投入(USDT)', 'stake', '100')));
    var momentum = h('div', { class: 'form-grid' },
      field('追涨 / 抄底: 和多少秒前比', 'lookback', '30', '只有勾了追涨或抄底才用得上'),
      field('追涨 / 抄底: 至少变动', 'move', '0.05', '只有勾了追涨或抄底才用得上'));
    card.appendChild(momentum);
    // 批量比较的设置: 要比较好几组时才出来
    var sortSelect = ui.select([{ value: 'pnl', label: '按盈亏' }, { value: 'roi', label: '按收益率' }], form.sort === 'roi' ? 'roi' : 'pnl', function (value) { form.sort = value; }, '批量比较时按什么排');
    sortSelect.id = 'strategy-sort';
    var gridSettings = h('div', { class: 'form-grid grid-settings' },
      field('批量比较: 至少成交几次', 'entries', '1', '成交次数比这少的组合不列出来(次数太少的成绩多半是运气)'),
      field('批量比较: 显示前几组', 'top', '20', '1 ~ 999'),
      ui.formRow('批量比较: 排序', sortSelect));
    card.appendChild(gridSettings);
    var execSummary = h('summary', null, '执行条件');
    var exec = h('details', { class: 'help exec' }, execSummary, h('div', { class: 'form-grid' },
      field('下单延迟(秒)', 'latency', '0.5', '决定下单到订单到达交易所要多久; 成交按那之后的订单簿算'),
      field('价差不超过', 'spread', '不限'),
      field('止盈: 高出买入价多少', 'tp', '不设'),
      field('止损: 低于买入价多少', 'sl', '不设'),
      field('距收盘多少秒强制平仓', 'exit', '持有到结算')));
    exec.open = execOpen == null ? !!(form.spread || form.tp || form.sl || form.exit) : execOpen;
    exec.addEventListener('toggle', function () { execOpen = exec.open; });
    card.appendChild(exec);
    var button = h('button', { class: 'btn primary', type: 'button' }, '开始回测');
    var reset = h('button', { class: 'btn', type: 'button' }, '恢复默认');
    var combos = h('span', { class: 'note', 'aria-live': 'polite' });
    var box = h('div');
    var stale = h('p', { class: 'note card-body hidden' }, '表单改过了: 下面还是按上面这组参数算的, 点"开始回测"按新的参数重算。');
    var busy = false;
    // 表单每改一下: 追涨抄底那两项出不出来、执行条件的标题、这次要比较多少组、屏幕上的结果是不是还对得上表单
    function update() {
      var asked = request(), count = PB.calc.backtestCombos(asked.params), max = (PB.meta.lab && PB.meta.lab.maxGrid) || 600;
      momentum.classList.toggle('hidden', !form.side.some(function (side) { return side === 'momentum' || side === 'reversal'; }));
      gridSettings.classList.toggle('hidden', !(count > 1));
      execSummary.textContent = '执行条件: ' + execText();
      var over = !asked.problem && count > max;
      combos.className = 'note' + (asked.problem || over ? ' loss' : '');
      combos.textContent = asked.problem ? asked.problem
        : over ? '参数组合太多了: ' + fmt.int(count) + ' 组, 页面上一次最多比较 ' + fmt.int(max) + ' 组, 少给几个候选值'
          : count > 1 ? '将比较 ' + fmt.int(count) + ' 组参数' : '单组回测';
      button.disabled = busy || over;
      var shown = run && run.range === rangeKey() && run.params && !run.loading ? run : null;
      stale.classList.toggle('hidden', !(shown && JSON.stringify(asked.params) !== JSON.stringify(shown.params)));
    }
    card.addEventListener('input', update);
    card.addEventListener('change', update);
    // 对比表上的几个按钮: 看某一组的明细、收起明细、把那组参数填回表单
    var hooks = {
      detail: function (index) { openDetail(run, index); },
      // 收起明细: 焦点回到那一组的"看明细"上(收起按钮没了, 不然焦点会掉到页面最上面)
      close: function () {
        var index = run && run.detail ? run.detail.index : -1;
        if (run) run.detail = null;
        paint();
        var back = index >= 0 ? box.querySelector('[data-keep="detail-' + index + '"]') : null;
        if (back) back.focus();
      },
      adopt: function (strategy) { adopt(strategy); PB.store.set('strategy-form', form); data.ctx.redraw(); }
    };
    function openDetail(owner, index) {
      var row = owner.data.results[index];
      var detail = owner.detail = { index: index, loading: true, startedAt: Date.now(), params: PB.calc.strategyParams(owner.params, row.strategy) };
      pager.page = 1;
      paint({ reveal: true });
      lab('backtest', detail.params).then(function (reply) {
        if (owner.detail !== detail) return;
        detail.loading = false;
        detail.data = reply;
        if (run === owner && painter) painter();
      }, function (error) {
        if (owner.detail !== detail) return;
        detail.loading = false;
        detail.error = error.message;
        if (run === owner && painter) painter();
      });
    }
    // 结果那一块重画(焦点在对比表的按钮上的话, 挪到新画出来的同一个按钮上: 点了"看明细", 焦点落在变成"正在看"的那个按钮上)
    function paint(options) {
      if (!box.isConnected) return;
      ui.keepFocus(box, function () { paintBox(); });
      PB.charts.flush();
      // 刚点了"看明细": 明细在下面看不到的话滚过去
      var detailNode = options && options.reveal ? box.querySelector('.grid-detail') : null;
      if (detailNode && detailNode.getBoundingClientRect().top > window.innerHeight - 120) {
        var still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
        detailNode.scrollIntoView({ block: 'start', behavior: still ? 'auto' : 'smooth' });
      }
    }
    function paintBox() {
      PB.clear(box);
      // 上一次回测(算完的、还在算的都算)是按别的统计范围算的: 先不显示, 说一句; 换回那个范围就又显示出来
      var shown = run && run.range === rangeKey() ? run : null;
      busy = !!(shown && shown.loading);
      update();
      if (!shown) {
        if (run) box.appendChild(h('p', { class: 'note card-body' }, '统计范围换了: 上一次回测是按 ' + rangeText(run.range) +
          ' 算的, 换回那个范围才显示; 点"开始回测"按现在的范围(' + rangeText(rangeKey()) + ')重新算。'));
        return;
      }
      if (shown.params) box.appendChild(h('p', { class: 'note card-body run-params' }, h('b', null, '这次回测: '), paramsText(shown.params) +
        (shown.params.hours && shown.data ? ' · 开盘在 ' + windowText(shown.data) + ' 之间的轮次' : '')));
      box.appendChild(stale);
      if (shown.loading) box.appendChild(timerNote(shown.startedAt));
      else if (shown.error) box.appendChild(h('div', { class: 'card-body' }, ui.empty('没能算出来', shown.error)));
      else box.appendChild(shown.data.results ? gridResult(shown, hooks) : singleResult(shown.data));
    }
    painter = paint;
    function start() {
      var asked = request(), range = rangeKey();
      if (asked.problem) { run = { error: asked.problem, range: range }; paint(); return; }
      PB.store.set('strategy-form', form);
      var mine = run = { loading: true, range: range, params: asked.params };
      mine.startedAt = Date.now();
      pager.page = 1;
      paint();
      // 结果回来时只重画结果那一块, 不动用户可能正在改的输入框
      lab('backtest', asked.params).then(function (reply) {
        if (run === mine) { run = { data: reply, range: range, params: asked.params }; if (painter) painter(); }
      }, function (error) {
        if (run === mine) { run = { error: error.message, range: range, params: asked.params }; if (painter) painter(); }
      });
    }
    button.addEventListener('click', function () { start(); });
    reset.addEventListener('click', function () { form = Object.assign({}, DEFAULT_FORM, { side: ['favorite'] }); run = null; execOpen = null; data.ctx.redraw(); });
    card.appendChild(h('div', { class: 'toolbar' }, button, reset, combos));
    card.appendChild(h('p', { class: 'note card-body' }, '一个格子里填多个值(逗号隔开)就是批量比较, 例如进场开始填 240,120,60; 止盈止损里想把"不设"也算一组就写 none'));
    card.appendChild(box);
    card.appendChild(h('div', { class: 'card-body' }, ui.help('这个回测算的是什么、不算什么', [
      ['进场', '进场窗口里, 第一次出现"要买的那一边卖一价落在价格区间内"的时刻下单; 每轮最多进一次。'],
      ['成交', '订单过了"下单延迟"才到, 按那之后录到的第一帧订单簿从卖一价开始逐档吃, 不超过限价, 吃不满就只成交一部分。'],
      ['手续费', '按平台公式: 费率 × min(价格, 1 − 价格) × 份数, 买入时从到手的份数里扣, 卖出时从拿回的钱里扣。'],
      ['没算的', '只模拟吃单。挂单(做市)要知道排在队列第几位, 光靠订单簿快照回测不了; 你自己的单对盘口的影响也没有算。'],
      ['别太当真', '录制是每秒一帧, 两帧之间的变化看不到; 数据少的时候结果主要是运气。']
    ])));
    paintBox();                  // 这时还没放进页面, paint 会跳过: 直接画(图等放进页面以后再量宽度)
    return card;
  }

  // ---------- 已录的轮次 ----------
  function roundsCard(rounds, end, hours) {
    var card = ui.card('已录的轮次', (hours ? '过去 ' + hours + ' 小时' : end) + ' · 点一行回放这一轮的订单簿');
    var rows = (rounds || []).slice().reverse();
    card.appendChild(rows.length ? ui.table({
      rows: rows,
      onRow: function (round) { PB.go('/strategy/' + round.start); },
      columns: [
        { title: '轮次', align: 'left', cls: 'nowrap', cell: function (round) { return PB.link('/strategy/' + round.start, null, (hours ? dayTime : clockOf)(round.start)); } },
        { title: '帧数', align: 'num', cell: function (round) { return round.frames == null ? '录制中' : fmt.int(round.frames); } },
        { title: '最长缺口(秒)', align: 'num', tip: '开盘到收盘之间, 最长有多久没录到新的一帧', cell: function (round) { return round.gapMs == null ? '–' : fmt.num(round.gapMs / 1000, 1); } },
        { title: '结果', align: 'left', cls: 'nowrap', cell: function (round) { return RESULT_LABEL[round.result] || '未结算'; } },
        { title: '开始价', align: 'num', cell: function (round) { return round.startPrice == null ? '–' : fmt.num(round.startPrice, 2); } },
        { title: '结束价', align: 'num', cell: function (round) { return round.endPrice == null ? '–' : fmt.num(round.endPrice, 2); } }
      ]
    }) : h('div', { class: 'card-body' }, ui.empty((hours ? '过去 ' + hours + ' 小时' : '这一天') + '没有录到轮次')));
    return card;
  }

  // 某一块没算出来: 写明原因, 给一个重试(整页重新要)
  // 慢的一块(定价校准、已录的轮次): 先放一张"正在算…"的卡片, 页面别的部分照常能看、能用; 到了换上画好的,
  // 没要到换成说明和只重新要这一块的"重试"。要到的记在这一页的 data 上: 页面重画(比如换了表格的看法)时不再要一遍
  function lazyBlock(data, key, title, fetch, build) {
    var holder = h('div', { class: 'stack' });
    var done = data.blocks && data.blocks[key];
    function fill(reply) { [].concat(build(reply)).forEach(function (node) { holder.appendChild(node); }); }
    if (done) { fill(done); return holder; }
    data.blocks = data.blocks || {};
    data.asking = data.asking || {};
    var waiting = ui.card(title, null);
    waiting.appendChild(h('p', { class: 'note card-body', role: 'status' }, '正在算…(要把录到的订单簿过一遍, 录得多的话要等一会儿; 上面的规律和下面的回测不用等它)'));
    holder.appendChild(waiting);
    var asking = data.asking[key] || (data.asking[key] = fetch());
    asking.then(function (reply) {
      data.blocks[key] = reply;
      if (!holder.isConnected) return;
      PB.clear(holder);
      fill(reply);
      PB.charts.flush();
    }, function (error) {
      delete data.asking[key];
      if (!holder.isConnected) return;
      PB.clear(holder).appendChild(failedCard(title, (error && error.message) || String(error), function () {
        return fetch().then(function (reply) { data.blocks[key] = reply; return build(reply); });
      }));
    });
    return holder;
  }

  // 一块没算出来: "重试"只重新要这一块, 别的块不动(以前是整页重来, 算得慢的那几块又要等一遍)。
  // fetch() 返回这一块重新画好的节点(一个或几个), 换掉这张卡片
  function failedCard(title, error, fetch) {
    var again = h('button', { class: 'btn', type: 'button' }, '重试');
    var card = ui.card(title, null), body = h('div', { class: 'card-body' }, ui.empty('这一块没算出来', error, again));
    card.appendChild(body);
    again.addEventListener('click', function () {
      again.disabled = true;
      again.textContent = '正在重试…';
      fetch().then(function (nodes) {
        if (!card.isConnected) return;
        var parent = card.parentNode;
        [].concat(nodes).forEach(function (node) { parent.insertBefore(node, card); });
        parent.removeChild(card);
        PB.charts.flush();
      }, function (failure) {
        if (!card.isConnected) return;
        again.disabled = false;
        again.textContent = '重试';
        PB.clear(body).appendChild(ui.empty('这一块没算出来', (failure && failure.message) || String(failure), again));
      });
    });
    return card;
  }

  // ---------- 单轮回放 ----------
  var replaySide = 0;          // 回放从哪一边看(0 Up / 1 Down): 不是从回测明细点进来的时候, 接着用上次选的
  function whenText(at) { return at < 0 ? '开盘前 ' + (-at) + ' 秒' : '开盘后第 ' + at + ' 秒'; }
  function ladderBox(reply, side) {
    var ladder = reply && reply.ladder, depth = 12, digits = (reply && reply.round.precision) || 2;
    if (!ladder) return h('p', { class: 'note' }, '这一秒没有录到订单簿。');
    var name = side === 1 ? 'Down' : 'Up', other = side === 1 ? 'Up' : 'Down', book = PB.calc.bookSides(ladder, side);
    var asks = book.asks.slice(0, depth), bids = book.bids.slice(0, depth);
    function shares(levels) { return PB.sum(levels, function (level) { return level[1]; }); }
    var top = Math.max(shares(asks), shares(bids), 1);
    function rows(levels, kind) {
      var total = 0;
      if (!levels.length) return [h('div', { class: 'ladder-row none' }, kind === 'ask' ? '没有卖盘' : '没有买盘')];
      return levels.map(function (level) {
        total += level[1];
        return h('div', { class: 'ladder-row ' + kind },
          h('i', { class: 'depth', style: { width: (total / top * 100).toFixed(1) + '%' } }),
          h('span', { class: 'price' }, fmt.price(level[0], digits)),
          h('span', null, fmt.num(level[1], 0)), h('span', null, fmt.num(level[0] * level[1], 0)), h('span', null, fmt.num(total, 0)));
      });
    }
    var bid = bids[0], ask = asks[0];
    // 卖盘在上(离成交价最近的在最下面), 买盘在下
    return h('div', { class: 'ladder' },
      h('div', { class: 'ladder-head' }, h('span', null, name + ' 价格'), h('span', null, '份数'), h('span', { title: '价格 × 份数' }, '金额'),
        h('span', { title: '从最优价到这一档一共多少份; 底色的长度就是它' }, '累计份数')),
      rows(asks, 'ask').reverse(),
      h('div', { class: 'ladder-mid' },
        h('span', null, '价差 ', h('b', { class: 'num' }, bid && ask ? fmt.price(ask[0] - bid[0], digits) : '–')),
        h('span', null, '买 ' + name + ' 要付 ', h('b', { class: 'num' }, ask ? fmt.price(ask[0], digits) : '–')),
        h('span', null, '买 ' + other + ' 要付(1 − ' + name + ' 买一) ', h('b', { class: 'num' }, bid ? fmt.price(1 - bid[0], digits) : '–'))),
      rows(bids, 'bid'));
  }
  function drawReplay(root, data, params) {
    var round = data.replay.round, series = data.replay.series || [], length = round.end - round.start;
    root.appendChild(h('div', { class: 'page-head' }, h('div', null,
      h('h1', null, dayTime(round.start) + ' 轮 · 订单簿回放'),
      h('div', { class: 'sub' }, '结果: ' + (RESULT_LABEL[round.result] || '未结算') +
        (round.startPrice != null && round.endPrice != null ? ' · ' + PB.marketSymbol() + ' ' + fmt.num(round.startPrice, 2) + ' → ' + fmt.num(round.endPrice, 2) : '') +
        ' · ' + (round.frames == null ? '还在录' : fmt.int(round.frames) + ' 帧'))),
      h('div', { class: 'addr-row' },
        PB.link('/strategy/' + (round.start - length), { class: 'btn', title: '回放上一轮的订单簿' }, '‹ 上一轮'),
        PB.link('/strategy/' + (round.start + length), { class: 'btn', title: '回放下一轮的订单簿' }, '下一轮 ›'),
        PB.meta.snapshot ? null : PB.link('/round/' + round.start, { class: 'btn', title: '这一轮全网谁赚谁亏' }, '看这一轮的全部地址'),
        PB.backLink('strategy', { class: 'btn ghost' }, '‹ 回到策略'))));
    if (!series.length) { root.appendChild(h('div', { class: 'card' }, ui.empty('这一轮没有录到订单簿'))); return; }
    var first = series[0].t, last = series[series.length - 1].t;
    var byT = new Map();
    series.forEach(function (item) { byT.set(item.t, item); });
    // 从回测明细点进来的: 地址里带着这一笔的进场、出场, 打开就停在进场那一秒, 从买的那一边看
    var trade = PB.calc.replayTrade(params || {}, first, last);
    var view = { side: trade ? trade.side : replaySide, at: trade ? trade.at : PB.clamp(Math.round(length / 2), first, last) };

    var chartCard = ui.card('-', '横轴是开盘后的秒数(负数是开盘前); 两条线之间就是价差 · 点图上某一秒, 下面的订单簿就跳到那一秒');
    var title = chartCard.querySelector('.card-head h2'), chartBody = h('div', { class: 'card-body' }), chartNode = null;
    chartCard.querySelector('.card-head').appendChild(ui.seg([{ value: 0, label: '看 Up' }, { value: 1, label: '看 Down' }], view.side, function (value) {
      view.side = replaySide = +value;
      drawChart();
      showLadder();
    }, '从哪一边看'));
    chartCard.appendChild(chartBody);
    function line(key) {
      return series.map(function (point) { return PB.calc.replayPoint(point, view.side); })
        .filter(function (point) { return point[key] != null; }).map(function (point) { return [point.t, point[key]]; });
    }
    function drawChart() {
      var name = view.side === 1 ? 'Down' : 'Up', marks = [];
      if (trade) {
        marks.push({ x: trade.at, label: '进场', cls: 'entry' });
        if (trade.out != null) marks.push({ x: trade.out, label: EXIT_LABEL[trade.exit] || '出场', cls: 'exit' });
      }
      title.textContent = name + ' 的买一价和卖一价';
      PB.clear(chartBody);
      chartBody.appendChild(ui.legend([{ cls: 'bg-loss', label: name + ' 卖一(买 ' + name + ' 要付的价)', line: true },
        { cls: 'bg-gain', label: name + ' 买一(卖 ' + name + ' 能拿的价)', line: true }]));
      chartNode = PB.charts.line(h('div'), {
        series: [{ name: name + ' 卖一', cls: 'loss', points: line('ask') }, { name: name + ' 买一', cls: 'gain', points: line('bid') }],
        height: 280, yDomain: [0, 1], yTicks: [0, 0.25, 0.5, 0.75, 1], xDomain: [first, last], label: name + ' 的买一价和卖一价',
        gap: 1, gapText: '这几秒没录到能用的订单簿',      // 每秒一个点: 隔了不止一秒就是中间没录到(或那一边没有挂单), 不连线
        marks: marks, cursor: function () { return view.at; }, onPick: function (x) { seek(Math.round(x)); },
        yFormat: function (value) { return fmt.price(value, 2); },
        xFormat: function (value) { return value + ' 秒'; },
        head: function (x) { return (x < 0 ? '开盘前 ' + (-x) : '开盘后第 ' + x) + ' 秒' + (x > length ? '(已收盘)' : ''); },
        extra: function (index, x) {
          var raw = byT.get(x), point = raw ? PB.calc.replayPoint(raw, view.side) : null;
          return point ? [{ label: '卖一量', value: point.askSize == null ? '–' : fmt.num(point.askSize, 0) + ' 份' },
            { label: '买一量', value: point.bidSize == null ? '–' : fmt.num(point.bidSize, 0) + ' 份' },
            { label: '0.05 内卖盘', value: fmt.num(point.askDepth, 0) + ' 份' }, { label: '0.05 内买盘', value: fmt.num(point.bidDepth, 0) + ' 份' }] : [];
        }
      });
      chartBody.appendChild(chartNode);
      PB.charts.flush();
    }
    var holes = PB.charts.pieces(line('ask'), 1).length + PB.charts.pieces(line('bid'), 1).length - 2;
    if (data.replay.staleFrames > 0 || holes > 0) {
      chartCard.appendChild(h('p', { class: 'note card-body' }, staleNote(data.replay.staleFrames) +
        '线断开的地方是那几秒没录到能用的订单簿(或者那一边没有挂单), 不是价格跳了。'));
    }
    root.appendChild(chartCard);

    var token = 0, lastReply = null;
    var slider = h('input', { type: 'range', class: 'slider', min: first, max: last, step: 1, value: view.at, 'aria-label': '看开盘后第几秒的订单簿' });
    var readout = h('b', { class: 'num' }), box = h('div', { class: 'card-body' });
    function label() { readout.textContent = whenText(view.at) + ' · ' + fmt.clockSeconds(round.start + view.at, PB.meta.utcOffset); }
    function showLadder() { if (lastReply !== null) PB.clear(box).appendChild(ladderBox(lastReply, view.side)); }
    function fetchLadder() {
      var mine = ++token;
      lab('replay', { start: round.start, at: view.at }).then(function (reply) {
        if (mine !== token || !box.isConnected) return;
        lastReply = reply;
        showLadder();
      }, function (error) {
        if (mine !== token || !box.isConnected) return;
        lastReply = /没有录到/.test(error.message) ? false : null;
        PB.clear(box).appendChild(h('p', { class: 'note' }, /没有录到/.test(error.message) ? '这一秒没有录到订单簿。' : error.message));
      });
    }
    var lazy = PB.debounce(fetchLadder, 150);
    function seek(at, reveal) {
      view.at = PB.clamp(at, first, last);
      slider.value = view.at;
      label();
      if (chartNode && chartNode.moveCursor) chartNode.moveCursor(view.at);
      lazy();
      // 从上面点的(跳到进场、点了图): 订单簿在屏幕下面看不到的话, 滚到能看见
      if (reveal && book.getBoundingClientRect().top > window.innerHeight - 120) {
        var still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
        book.scrollIntoView({ block: 'nearest', behavior: still ? 'auto' : 'smooth' });
      }
    }
    slider.addEventListener('input', function () { seek(+slider.value); });
    function step(by, text, title) {
      var button = h('button', { class: 'btn small', type: 'button', title: title }, text);
      button.addEventListener('click', function () { seek(view.at + by); });
      return button;
    }
    var book = ui.card('某一秒的完整订单簿', '拖动滑块选时间(也可以用键盘的方向键); 每边显示最靠近成交价的 12 档');
    book.appendChild(h('div', { class: 'toolbar' }, step(-1, '−1 秒', '往前 1 秒'), slider, step(1, '+1 秒', '往后 1 秒'), readout));
    if (trade) {
      var name = trade.side === 1 ? 'Down' : 'Up';
      var toEntry = h('button', { class: 'btn small', type: 'button' }, '跳到进场');
      toEntry.addEventListener('click', function () { seek(trade.at, true); });
      var toExit = null;
      if (trade.out != null) {
        toExit = h('button', { class: 'btn small', type: 'button' }, '跳到' + (EXIT_LABEL[trade.exit] || '出场'));
        toExit.addEventListener('click', function () { seek(trade.out, true); });
      }
      book.appendChild(h('div', { class: 'toolbar trade-note' }, h('span', { class: 'note' }, '这一笔: ' + whenText(trade.at) + '买入 ' + name +
        (trade.price != null ? ', 均价 ' + fmt.price(trade.price, 3) : '') +
        (trade.out != null ? ' · ' + whenText(trade.out) + (EXIT_LABEL[trade.exit] || '卖出') + (trade.exitPrice != null ? ' ' + fmt.price(trade.exitPrice, 3) : '')
          : trade.exit ? ' · ' + EXIT_LABEL[trade.exit] + '卖出(那一秒不在这次回放的范围里)' : ' · 拿到结算')), toEntry, toExit));
    }
    book.appendChild(box);
    root.appendChild(book);
    drawChart();
    label();
    // 一开始顺带要的就是这一秒(回测明细点进来的是进场那一秒, 否则是正中间那一秒)。这一轮录得不全、滑块落在了别处,
    // 就按滑块的位置再要一次; 要的那一秒确实没录到(data.missing), 才直接说没录到
    if (data.replay.ladder && data.replay.at === view.at) { lastReply = data.replay; showLadder(); }
    else if (data.missing === view.at) { lastReply = false; box.appendChild(ladderBox(null, view.side)); }
    else fetchLadder();
  }

  // ---------- 从已经拉下来的轮次里找规律(不用录订单簿) ----------
  // 一轮十等分(5 分钟一轮就是一段 30 秒): 打法的名字、"多早能看出结果"的横轴都按一轮多长写
  function mmss(seconds) {
    seconds = Math.round(seconds);
    if (seconds >= 3600) return Math.floor(seconds / 3600) + ':' + PB.pad(Math.floor((seconds % 3600) / 60)) + ':' + PB.pad(seconds % 60);
    return Math.floor(seconds / 60) + ':' + String(seconds % 60).padStart(2, '0');
  }
  function bucketName(bucket, interval) { return bucket === 0 ? '开盘前' : mmss((bucket - 1) * interval / 10) + '–' + mmss(bucket * interval / 10); }
  var GROUP_LABEL = { pre: '开盘前', open: '刚开盘', mid: '盘中', late: '收盘前' };
  // 开盘前、刚开盘的几种(表里前面有"开盘前""刚开盘"的标签, 名字里就不再写; full 为 true 时写全, 给上面的大白话用)
  var PLAY_TEXT = {
    preUp: '买 Up', preDown: '买 Down', follow: '买上一轮赢的一边', fade: '买上一轮输的一边',
    runFade: '连着 3 轮同一边以后, 买反过来的一边', runFollow: '连着 3 轮同一边以后, 接着买这一边'
  };
  // 盘中、收盘前的: 看第 look 段结束时谁领先(那一段的成交均价), 在下一段买
  function playName(play, interval, full) {
    if (PLAY_TEXT[play.key]) return (full ? GROUP_LABEL[play.group] : '') + PLAY_TEXT[play.key];
    var at = play.look * interval / 10, which = play.key.indexOf('lag') === 0 ? '落后' : '领先';
    return (play.group === 'late' ? '最后 ' + PB.spanText(interval - at) : '开盘 ' + PB.spanText(at) + '时') + '买' + which + '的一边';
  }
  function playOf(key) { return calc.PATTERN_PLAYS.filter(function (play) { return play.key === key; })[0]; }
  // 比例 rate(样本 n)离一半差了两个标准差以上: 不太像运气
  var offHalf = calc.offHalf;
  // 次数够多(30 次以上)才拿来说规律; 不够的照实写看到了什么, 注明样本少
  var ENOUGH = calc.STREAK_ENOUGH;

  // 这段时间的规律: 涨跌各几成、多早能看出结果、连续以后的下一轮、常见打法里哪个最好, 用大白话写。
  // 看到的结果和能不能当规律分开说: 次数少的照实写(样本内几次里几次), 注明样本少; 只拿到一部分轮次时, 结论旁边写明拿到了多少
  function factsCard(stats, interval, info) {
    var items = [], total = stats.rounds, decided = stats.up + stats.down;
    function item(label, text) { items.push(h('li', null, h('b', null, label), text)); }
    // 这段时间应有的轮次里只拿到一小部分(比如一天 288 轮只有 24 轮有结果): 先说这个, 下面的结论只代表这一部分
    var thinCover = info.expected > 0 && total < info.expected * 0.9;
    if (thinCover) item('覆盖', '这段时间应有 ' + fmt.int(info.expected) + ' 轮, 只拿到 ' + fmt.int(total) + ' 轮的结果(' + fmt.pct(total / info.expected, 0) + '), 下面的结论只代表这一部分' +
      (PB.meta.online && !PB.meta.snapshot ? '; 到排行榜补拉缺的天再来看更准' : '') + '。');
    var upRate = decided ? stats.up / decided : null;
    // 涨跌各几成只说方向: 样本不足时直接说明样本太少, 不下"和一半差不多"的结论; 样本够且接近一半时说明还要看价格和手续费
    item('涨跌', 'Up 赢了 ' + fmt.pct(stats.up / total, 1) + '、Down 赢了 ' + fmt.pct(stats.down / total, 1) + (stats.ties ? '(平局 ' + stats.ties + ' 轮)' : '') + '。' +
      (decided < ENOUGH ? '样本太少(仅 ' + fmt.int(decided) + ' 轮分出胜负, 不足 ' + ENOUGH + ' 轮), 看不出是否偏向哪一边。'
        : offHalf(upRate, decided) ? '偏 ' + (upRate > 0.5 ? 'Up' : 'Down') + ', 按这么多轮算不太像运气。'
        : '和一半差不多: 单看结果哪边都不占便宜; 押一边赚不赚, 还要看买的价格和手续费(见下面的打法)。'));
    // 多早能看出结果: 只拿样本够(20 轮以上)的段; 每段写上准的比例、轮数和领先一边的均价。两段以上才说趋势, 按第一段和最后一段的实际数说
    var buckets = [0, 2, 6, 9, 10].filter(function (bucket) { return stats.lead[bucket] && stats.lead[bucket].n >= 20; });
    if (buckets.length) {
      var points = buckets.map(function (bucket) { return stats.lead[bucket]; }), trend = calc.leadTrend(points);
      var text = '那一段领先的一边最后赢的比例: ' + buckets.map(function (bucket) {
        var slot = stats.lead[bucket];
        return bucketName(bucket, interval) + ' ' + fmt.pct(slot.wins / slot.n, 0) + '(' + fmt.int(slot.n) + ' 轮, 均价 ' + fmt.price(slot.price / slot.n, 2) + ')';
      }).join(' → ') + '。';
      if (trend.rate == null) text += '只有这一段的样本够(20 轮以上), 看不出越往后会怎样。';
      else {
        var names = buckets.map(function (bucket) { return bucketName(bucket, interval); }), words = calc.leadWords(trend, names);
        // 数字开头的段名(2:30–3:00)和汉字之间空一格
        var spaced = function (name) { return /^\d/.test(name) ? ' ' + name + ' ' : name; };
        text += ('从' + spaced(names[0]) + '到' + spaced(names[names.length - 1])).replace(/ $/, '') + ': 准的比例' + words.rate + '; 领先一边的价格' + words.price + '。';
      }
      var thin = buckets.filter(function (bucket) { return stats.lead[bucket].n < decided; }).length;
      if (thin) text += '(分出胜负的有 ' + fmt.int(decided) + ' 轮, 有的段只有一部分轮次有成交, 括号里是各段实际的轮数)';
      item('多早能看出结果', text);
    }
    var streakNote = calc.streakNote(stats.streaks);
    if (streakNote) item('连续以后', streakNote);
    var usable = stats.plays.filter(function (play) { return play.n >= ENOUGH; }), few = stats.plays.filter(function (play) { return play.n > 0 && play.n < ENOUGH; }).length;
    if (usable.length) {
      var best = usable.slice().sort(function (a, b) { return b.mean - a.mean; })[0];
      var earning = usable.filter(function (play) { return play.mean > 0; }), solid = earning.filter(function (play) { return !calc.isNoise(play.mean, play.err); });
      item('常见打法', '下面 ' + usable.length + ' 种里(次数够 ' + ENOUGH + ' 的)' + (few ? ', 不算次数不到 ' + ENOUGH + ' 的 ' + few + ' 种(表里标着"次数少")' : '') +
        ', 扣掉手续费以后赚钱的有 ' + earning.length + ' 种' + (earning.length ? '(不太像运气的 ' + solid.length + ' 种)' : '') + '; ' +
        '成绩最好的是"' + playName(playOf(best.key), interval, true) + '": 每 1 USDT 平均 ' + fmt.signedPct(best.mean, 1) + '(' + fmt.int(best.n) + ' 次' + (info.hours ? '' : ', 赚钱的天 ' + best.upDays + ' / ' + best.days) + ')' +
        (calc.isNoise(best.mean, best.err) ? ', 但离 0 不到两个标准误, 多半是运气。' : '。'));
    }
    if (total < 2000) item('样本', '只有 ' + fmt.int(total) + ' 轮, 上面的规律多半有运气成分; 统计范围选近 14 / 30 天更可靠。');
    var sub = fmt.int(total) + (thinCover ? ' / ' + fmt.int(info.expected) : '') + ' 轮 · ' + rangeText(rangeKey()) +
      (info.covered < info.days ? ' · 有数据的 ' + info.covered + ' / ' + info.days + ' 天' : '') + (info.pending ? ' · 还有 ' + info.pending + ' 天在算…' : '');
    return ui.card('这段时间的规律', sub, h('ul', { class: 'facts-list' }, items));
  }

  // 常见打法的成绩: 一种一行, 按开盘前 / 刚开盘 / 盘中 / 收盘前排
  // hours: 看的是滚动近几个小时, 不分天, 没有"赚钱的天"
  function playsCard(stats, interval, hours) {
    var table = ui.table({
      rows: stats.plays,
      columns: [
        { title: '打法', align: 'left', cls: 'left', cell: function (play) {
          return h('span', { class: 'play-name' }, h('span', { class: 'chip' }, GROUP_LABEL[play.group]), h('span', null, playName(playOf(play.key), interval)));
        } },
        { title: '每 1 USDT', align: 'num', tip: '扣掉吃单手续费以后, 平均每投 1 USDT 赚多少; ± 后面是标准误。离 0 不到两个标准误的写着"可能是运气"', cell: function (play) {
          if (play.mean == null) return h('span', { class: 'muted' }, '–');
          var noise = calc.isNoise(play.mean, play.err), few = play.n < ENOUGH;
          return h('span', { class: 'nowrap' }, h('span', { class: ui.tone(play.mean) }, fmt.signedPct(play.mean, 1)),
            play.err != null ? h('small', { class: 'muted' }, ' ± ' + fmt.pct(play.err, 1)) : null,
            few ? h('small', { class: 'muted', title: '不到 ' + ENOUGH + ' 次: 这是样本内的成绩, 次数太少, 不能当规律' }, ' 次数少')
              : noise ? h('small', { class: 'muted', title: '离 0 不到两个标准误' }, ' 可能是运气') : null);
        } },
        { title: '胜率', align: 'num', tip: '平局算半次', cell: function (play) { return play.n ? fmt.pct(play.wins / play.n, 1) : '–'; } },
        { title: '平均买入价', align: 'num', cell: function (play) { return fmt.price(play.price, 3); } },
        { title: '次数', align: 'num', cell: function (play) { return fmt.int(play.n); } },
        { title: '合计(每次 ' + STAKE + ' USDT)', align: 'num', cell: function (play) { return play.n ? money(play.total) : h('span', { class: 'muted' }, '–'); } },
        hours ? null : { title: '赚钱的天', align: 'num', tip: '有进场的日子里, 这一天合计是赚的有几天', cell: function (play) { return play.days ? play.upDays + ' / ' + play.days : '–'; } },
        { title: '最大回撤', align: 'num', tip: '每次 ' + STAKE + ' USDT 时, 累计盈亏从高点往下跌得最多的一段', cell: function (play) { return play.n ? fmt.num(play.drawdown, 0) : '–'; } }
      ].filter(Boolean)
    });
    return ui.card('常见打法的成绩', '每轮最多进一次, 吃单买、扣手续费、拿到结算', table,
      h('p', { class: 'note card-body' }, '开盘前的按开盘前那段时间的成交均价买; 刚开盘的要看上一轮谁赢, 开盘时才知道, 按开盘后第一段的成交均价买; 盘中、收盘前的先看上一段(' + PB.spanText(interval / 10) + ')谁领先, 再按下一段的成交均价买,' +
        ' 不拿还没发生的价格挑边(赢的时候多半比真去买的价格贵一点, 所以偏保守)。吃单手续费按 ' + fmt.pct(calc.TAKER_FEE, 0) + ' × min(价格, 1 − 价格) 扣。' +
        '这里只是按成交均价粗算: 样本是' + (hours ? '过去 ' + hours + ' 小时' : '所选日期') + '里有结果、那一段有成交的轮次, 不管当时盘口有没有那么多量; 下面"订单簿"里的回测按录到的' +
        '真实盘口逐档吃单、按每轮记的费率, 只算录过盘口的轮次 —— 两边的样本、成交价、费用都不一样, 总收益不能直接拿来比。'));
  }

  // 多早能看出结果: 每一段领先的一边最后赢了多少
  function leadCard(stats, interval) {
    var chart = h('div');
    var items = stats.lead.map(function (slot, bucket) {
      var rate = slot.n ? slot.wins / slot.n : 0;
      return {
        label: bucket === 0 ? '盘前' : mmss(bucket * interval / 10), value: rate, text: slot.n ? fmt.pct(rate, 0) : '', head: bucketName(bucket, interval),
        cls: 'fill-accent',
        rows: slot.n ? [{ label: '领先的一边最后赢了', value: fmt.pct(rate, 1) + ' (' + fmt.int(slot.wins) + ' / ' + fmt.int(slot.n) + ' 轮)' },
          { label: '领先一边的平均价格', value: fmt.price(slot.price / slot.n, 2) }] : [{ label: '这一段', value: '没有成交' }]
      };
    });
    PB.charts.bars(chart, { label: '每一段领先的一边最后赢的比例', height: 210, items: items, labels: true, labelMin: 22, xLabels: 'all', labelWidth: 30, guide: 0.5,
      yFormat: function (value) { return fmt.pct(value, 0); } });
    return ui.card('多早能看出结果', '每一段里领先的一边(那段时间 Up 的成交均价高于 0.5 就算 Up 领先)最后赢了多少 · 虚线是一半', chart);
  }

  // 连续以后的下一轮: 连着 k 轮同一边以后, 下一轮接着还是反过来
  function streakCard(stats) {
    function rate(part) { return part.n ? fmt.pct(part.same / part.n, 0) : '–'; }
    var table = ui.table({
      rows: stats.streaks,
      columns: [
        { title: '连着几轮', align: 'left', cls: 'left', cell: function (cell) { return cell.k + (cell.k === calc.STREAK_MAX ? ' 轮以上' : ' 轮'); } },
        { title: '次数', align: 'num', cell: function (cell) { return fmt.int(cell.n); } },
        { title: '下一轮接着', align: 'num', tip: '下一轮还是这一边赢; 平局不算', cell: function (cell) {
          if (!cell.n) return h('span', { class: 'muted' }, '–');
          var value = cell.same / cell.n, odd = cell.n >= 30 && offHalf(value, cell.n);
          return h('span', { class: odd ? 'streak-odd' : '', title: odd ? '离一半差了两个标准差以上, 不太像运气' : '离一半不远, 或者次数太少' }, fmt.pct(value, 0) + (odd ? ' *' : ''));
        } },
        { title: '连涨以后接着涨', align: 'num', cell: function (cell) { return h('span', { title: fmt.int(cell.up.n) + ' 次' }, rate(cell.up)); } },
        { title: '连跌以后接着跌', align: 'num', cell: function (cell) { return h('span', { title: fmt.int(cell.down.n) + ' 次' }, rate(cell.down)); } }
      ]
    });
    return ui.card('连续以后的下一轮', '紧挨着的轮次; 平局、中间缺了轮次都算断开', table,
      h('p', { class: 'note card-body' }, '带 * 的是离一半差了两个标准差以上(而且至少 30 次), 不太像运气; 其余的和抛硬币差不多。'));
  }

  // 整块: 按页面上的统计范围要各轮的概况(看板还在算的日子过一会儿再要), 算好画出来
  function patternSection() {
    var box = h('div', { class: 'stack' }), key = rangeKey();
    box.appendChild(ui.card('这段时间的规律', rangeText(key), h('p', { class: 'note card-body', role: 'status' }, '正在读各轮的数据…')));
    function load() {
      PB.data.rounds(endDay(), state.days, rolling()).then(function (reply) {
        if (!box.isConnected || rangeKey() !== key) return;
        paint(reply);
        if (reply.pending) setTimeout(function () { if (box.isConnected && rangeKey() === key) load(); }, 800);
      }, function (error) {
        if (!box.isConnected || rangeKey() !== key) return;
        var again = h('button', { class: 'btn', type: 'button' }, '重试');
        again.addEventListener('click', function () { load(); });
        PB.clear(box).appendChild(ui.card('这段时间的规律', rangeText(key), h('div', { class: 'card-body' }, ui.empty('没读出来', error.message, again))));
      });
    }
    function paint(reply) {
      // 近 24 小时的(reply.hours): days 里只有一份, 都是收盘了的轮次; 不分天
      var rounds = calc.patternRounds(reply), days = reply.days || [];
      var info = { days: days.length, covered: days.filter(function (day) { return day.settled > 0; }).length, pending: reply.pending || 0, hours: reply.hours || 0,
        errors: days.filter(function (day) { return day.error; }).length, expected: calc.expectedRounds(days, reply.hours ? null : PB.dayInfo) };
      PB.clear(box);
      // 有读不出来的日子: 说一声, "重试"只重新要这一块(回答没被记住, 再要会重新读)
      var failed = info.errors ? h('p', { class: 'note card-body' }, ui.failedDays(info.errors, load)) : null;
      if (!rounds.length) {
        box.appendChild(ui.card('这段时间的规律', rangeText(key), h('div', { class: 'card-body' }, ui.empty(info.pending ? '还在算…' : info.errors ? '没读出来' : '这段时间还没有已结算的轮次',
          info.pending ? '看板正在整理这几天的数据, 马上就好。' : info.errors ? '这几天的数据读不出来(详情见看板运行窗口)。' :
            '先到排行榜拉取这几天的数据(走势图上有"补拉缺的天"), 这里就有规律可看。')), failed));
        return;
      }
      var interval = rounds[0].interval || PB.meta.interval || 300;
      var stats = calc.patterns(rounds, { fee: calc.TAKER_FEE, stake: STAKE });
      var facts = factsCard(stats, interval, info);
      if (failed) facts.appendChild(failed);
      box.appendChild(facts);
      box.appendChild(playsCard(stats, interval, info.hours));
      box.appendChild(h('div', { class: 'cols-2' }, leadCard(stats, interval), streakCard(stats)));
      PB.charts.flush();
    }
    load();
    return box;
  }

  // ---------- 同周期跨市场同向联动 ----------
  // 和当前市场周期相同的其他市场(如 BTC 5m vs ETH 5m / SOL 5m): 统计同一时刻收盘方向是否一致
  var correlateCache = { key: null, reply: null, at: 0 };
  function correlateSection() {
    var box = h('div'), key = rangeKey();
    if (PB.meta.snapshot || (PB.meta.markets || []).length < 2) return box;
    var peers = (PB.meta.markets || []).filter(function (m) {
      return m && m.series !== PB.meta.series && m.interval === PB.meta.interval;
    });
    if (!peers.length) return box;
    var seq = 0;
    function load(force) {
      if (!force && correlateCache.key === key && correlateCache.reply && Date.now() - correlateCache.at < 15000) {
        paint(correlateCache.reply);
        return;
      }
      var my = ++seq;
      PB.clear(box).appendChild(ui.card('同周期市场联动', rangeText(key) + ' · 与其他 ' + PB.spanText(PB.meta.interval) + ' 市场对比',
        h('p', { class: 'note card-body', role: 'status' }, '正在计算同周期市场联动…')));
      PB.source.correlate(endDay(), state.days, rolling()).then(function (reply) {
        if (!box.isConnected || rangeKey() !== key || my !== seq) return;
        correlateCache = { key: key, reply: reply, at: Date.now() };
        paint(reply);
      }, function (error) {
        if (!box.isConnected || rangeKey() !== key || my !== seq) return;
        var again = h('button', { class: 'btn small', type: 'button' }, '重试');
        again.addEventListener('click', function () { again.disabled = true; load(true); });
        PB.clear(box).appendChild(ui.card('同周期市场联动', rangeText(key),
          h('p', { class: 'note card-body loss' }, '没算出来: ' + ((error && error.message) || '请求失败') + ' ', again)));
      });
    }
    function paint(reply) {
      var list = (reply && reply.markets) || [];
      var active = list.filter(function (item) { return item.overlap > 0 || item.bothTie > 0; });
      PB.clear(box);
      if (!active.length) {
        box.appendChild(ui.card('同周期市场联动', rangeText(key),
          h('p', { class: 'note card-body' }, '所选区间内暂无与 ' + PB.marketLabel() + ' 同步结算的同周期市场数据(需对应市场已拉取缓存)。')));
        return;
      }
      var table = ui.table({
        rows: active,
        columns: [
          { title: '对照市场', align: 'left', cls: 'left nowrap', cell: function (row) {
            return h('a', { class: 'link', href: PB.marketHref(row.series, '/strategy'), title: '切到 ' + row.label + ' 的策略页' }, row.label);
          } },
          // 绿和红在看板里是赚和亏: 同向率用中性的颜色, 是不是真的同向用字写
          { title: '同向率', align: 'num', tip: '同一轮两个市场同时收涨或同时收跌的比例; 两个市场互不相干时大约是 50%', cell: function (row) {
            var look = calc.sameWay(row.sameRate, row.overlap);
            if (!look) return h('span', { class: 'muted' }, '–');
            return h('span', { class: 'nowrap' }, ui.mini(row.sameRate, look.even ? 'bg-neutral' : 'bg-accent'), ' ', h(look.even ? 'span' : 'b', { class: 'num' }, fmt.pct(row.sameRate, 1)));
          } },
          { title: '怎么看', align: 'left', cls: 'left nowrap', cell: function (row) {
            var look = calc.sameWay(row.sameRate, row.overlap);
            return look && h('span', { class: look.even ? 'muted' : '', title: '比了 ' + fmt.int(row.overlap) + ' 轮: 离 50% 不到 ' + fmt.pct(look.error, 1) + ' 的都可能只是碰巧' }, look.text);
          } },
          { title: '比了几轮', align: 'num', tip: '两个市场在同一开盘时刻均已结算且均分出涨跌的轮数', cell: function (row) { return fmt.int(row.overlap); } },
          { title: '本盘涨时同涨', align: 'num', tip: PB.marketLabel() + ' 收涨时，对照市场也收涨的比例', cell: function (row) { return fmt.pct(row.upSync, 1); } },
          { title: '本盘跌时同跌', align: 'num', tip: PB.marketLabel() + ' 收跌时，对照市场也收跌的比例', cell: function (row) { return fmt.pct(row.downSync, 1); } },
          { title: '同时平局', align: 'num', tip: '同一时刻两个市场均判平局的轮数(多市场同时平局常提示价格源异常)', cell: function (row) { return row.bothTie ? h('b', { class: 'tie-num' }, fmt.int(row.bothTie)) : h('span', { class: 'muted' }, '0'); } }
        ]
      });
      var card = ui.card('同周期市场联动', PB.marketLabel() + ' 与同为 ' + PB.spanText(PB.meta.interval) + ' 周期市场的收盘方向一致性 · ' + rangeText(key),
        table,
        h('p', { class: 'note card-body' }, '开盘时间一样的两轮放在一起比。互不相干的两个市场, 同向率大约是 50%; 明显高于 50% 的经常一起涨跌, 两边押同一个方向等于加倍押注。'));
      card.classList.add('correlate-card');
      box.appendChild(card);
    }
    load(false);
    return box;
  }

  // ---------- 视图 ----------
  PB.views.strategy = {
    title: '策略',
    ownsRefresh: true,
    load: function (ctx) {
      if (/^\d{9,12}$/.test(ctx.arg)) {
        // 顺带要一秒的完整订单簿: 从回测明细点进来的要进场那一秒, 否则要正中间那一秒; 那一秒没录到就只要走势(记下是哪一秒没录到)
        var start = +ctx.arg, wanted = /^-?\d{1,5}$/.test(ctx.params.at || '') && Math.abs(+ctx.params.at) <= 3600 ? +ctx.params.at : Math.round(PB.meta.interval / 2);
        return lab('replay', { start: start, at: wanted }).then(function (reply) { return { replay: reply }; }, function (error) {
          return lab('replay', { start: start }).then(function (reply) {
            return { replay: reply, missing: /没有录到/.test(error.message) ? wanted : null };
          });
        });
      }
      // 录制状态没要到(比如离线快照里没有)也照样画页面: 上面各轮的规律不用录制。
      // 定价校准、已录的轮次不在这里等(校准要把几天的订单簿过一遍, 慢): 页面先画出来, 那两块各自去要、各自换上(见 lazyBlock)
      function soft(error) { return { error: (error && error.message) || String(error) }; }
      return lab('recorder').catch(soft).then(function (recorder) { return { recorder: recorder, end: endDay() }; });
    },
    draw: function (root, data, ctx) {
      if (data.replay) { drawReplay(root, data, ctx.params); return; }
      data.ctx = ctx;
      var head = h('div', { class: 'page-head' }, h('div', null, h('h1', null, '策略'),
        h('div', { class: 'sub' }, '从已经拉下来的轮次里找规律(不用录订单簿): 涨跌、多早能看出结果、连续以后的下一轮、常见打法的成绩; 录了订单簿还能看盘口、按规则回测')));
      root.appendChild(head);
      var patterns = patternSection(), correlate = correlateSection(), recorder = recorderCard(data.recorder, ctx), backtest = null, recorded = null;
      var stack = h('div', { class: 'stack' }, h('div', { class: 'card' }, rangeBar(ctx)), patterns);
      stack.appendChild(correlate);
      stack.appendChild(h('div', { class: 'section-head' }, h('h2', null, '订单簿: 盘口和回测'),
        h('span', { class: 'sub' }, '要先把订单簿录下来; 下面的定价、盘口和回测都按当时录到的盘口算')));
      stack.appendChild(recorder);
      var recordedStore = data.recorder.store && data.recorder.store.exists;
      if (recordedStore) {
        stack.appendChild(lazyBlock(data, 'calibration', '市场定价准不准 · 盘口有多厚', function () {
          return lab('calibration', rolling() ? { hours: rolling() } : { date: data.end, days: state.days });
        }, function (analysis) { return [calibrationCard(analysis), liquidityCard(analysis)]; }));
        stack.appendChild(backtest = backtestCard(data));
        stack.appendChild(recorded = lazyBlock(data, 'recorded', '已录的轮次', function () {
          return lab('recorded', rolling() ? { hours: rolling() } : { date: data.end, days: 1 });
        }, function (reply) { return roundsCard(reply.rounds, data.end, rolling()); }));
      }
      // 顶上三个直达: 手机上回测表单在三四屏以后, 读完上面的分析容易直接走了。还没录订单簿时, 后两个跳到"怎么录"
      head.appendChild(ui.jumpBar('跳到', [
        { label: '看规律', target: patterns, title: '涨跌、多早能看出结果、连续以后、常见打法的成绩' },
        { label: '做回测', target: backtest || recorder, title: recordedStore ? '按规则在录到的盘口上回测' : '还没录订单簿: 先看怎么录' },
        { label: '找回放', target: recorded || recorder, title: recordedStore ? '录过的轮次, 点一轮看当时的盘口回放' : '还没录订单簿: 先看怎么录' }
      ], { class: 'jump-bar strategy-jumps' }));
      root.appendChild(stack);
    }
  };
})();
