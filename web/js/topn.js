// 榜单 Top N 批量提取、导入观察列表与按日导出(支持单市场/按标的/全市场、自定义起止日期、每天前 N 名或区间总榜)
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;

  var activeWatchRefresh = null;
  PB.on('watch', function () { if (activeWatchRefresh) activeWatchRefresh(); });

  var WATCH_LIMIT = 300;
  var METRIC_LABELS = {
    pnl: '盈利前 N (净盈亏)',
    loss: '亏损前 N (净盈亏)',
    roi: 'ROI 前 N',
    volume: '成交额前 N',
    winRate: '胜率前 N'
  };
  var API_LABELS = {
    all: 'API 标记不限',
    no_api: '排除已查明 API',
    human: '仅已查明非 API',
    api: '仅 API 用户'
  };
  var ROLE_LABELS = {
    all: '吃/挂不限',
    taker: '主动吃单为主',
    maker: '被动挂单为主',
    pure: '纯挂单'
  };
  var GROUP_LABELS = {
    crypto: '加密货币',
    commodity: '大宗商品(黄金/原油)',
    asia: '亚洲个股',
    us: '美股 / ETF',
    other: '其他市场'
  };

  function daysBetween(start, end) {
    if (!PB.dates.valid(start) || !PB.dates.valid(end) || start > end) return 0;
    var a = Date.parse(start + 'T00:00:00Z'), b = Date.parse(end + 'T00:00:00Z');
    return Math.round((b - a) / 86400000) + 1;
  }

  function flagText(flag) {
    if (flag === 1) return 'API';
    if (flag === 0) return '非API';
    if (flag === 2) return '查不到';
    return '待查';
  }

  function buildScopeSelect(currentValue, onChange) {
    var sel = h('select', { class: 'input topn-scope', 'aria-label': '选择提取的市场范围' });
    var markets = (PB.meta && PB.meta.markets && PB.meta.markets.length)
      ? PB.meta.markets
      : (PB.meta && PB.meta.market ? [PB.meta.market] : []);
    var snapshot = !!(PB.meta && PB.meta.snapshot);

    if (snapshot) {
      var cur = markets[0] || { series: (PB.meta && PB.meta.series) || '', label: PB.marketLabel() };
      sel.appendChild(h('option', { value: cur.series }, cur.label + ' (当前快照)'));
      sel.value = cur.series;
      sel.disabled = true;
      return sel;
    }

    // 聚合范围(仅当管理多个市场时展示)
    if (markets.length > 1) {
      var aggGroup = h('optgroup', { label: '跨市场聚合' });
      aggGroup.appendChild(h('option', { value: 'all' }, '全部市场 (' + markets.length + ' 个)'));
      // 按标的(如 BTC、ETH)聚合
      var byAsset = Object.create(null), assetOrder = [];
      markets.forEach(function (m) {
        var sym = (m.symbol || '').toUpperCase();
        if (!sym) return;
        if (!byAsset[sym]) { byAsset[sym] = { sym: sym, name: m.name || sym, count: 0 }; assetOrder.push(sym); }
        byAsset[sym].count++;
      });
      assetOrder.forEach(function (sym) {
        if (byAsset[sym].count > 1) {
          aggGroup.appendChild(h('option', { value: 'asset:' + sym }, '全部 ' + byAsset[sym].name + ' 市场 (' + byAsset[sym].count + ' 个周期)'));
        }
      });
      // 按大类(crypto/us/commodity/asia)聚合
      var byGrp = Object.create(null), grpOrder = [];
      markets.forEach(function (m) {
        var g = m.group || 'other';
        if (!byGrp[g]) { byGrp[g] = 0; grpOrder.push(g); }
        byGrp[g]++;
      });
      grpOrder.forEach(function (g) {
        if (byGrp[g] > 1 && byGrp[g] < markets.length) {
          aggGroup.appendChild(h('option', { value: 'group:' + g }, '全部' + (GROUP_LABELS[g] || g) + ' (' + byGrp[g] + ' 个)'));
        }
      });
      sel.appendChild(aggGroup);
    }

    // 单个市场(按大类分组)
    var groups = Object.create(null), order = [];
    markets.forEach(function (m) {
      var g = m.group || 'other';
      if (!groups[g]) { groups[g] = []; order.push(g); }
      groups[g].push(m);
    });
    if (order.length <= 1) {
      var singleGroup = h('optgroup', { label: '单个市场' });
      markets.forEach(function (m) {
        singleGroup.appendChild(h('option', { value: m.series }, m.label));
      });
      sel.appendChild(singleGroup);
    } else {
      order.forEach(function (g) {
        var og = h('optgroup', { label: GROUP_LABELS[g] || g });
        groups[g].forEach(function (m) { og.appendChild(h('option', { value: m.series }, m.label)); });
        sel.appendChild(og);
      });
    }

    var found = false;
    Array.prototype.forEach.call(sel.options, function (opt) { if (opt.value === currentValue) found = true; });
    if (found) sel.value = currentValue;
    else if (sel.options.length) sel.selectedIndex = 0;
    sel.addEventListener('change', function () { onChange(sel.value); });
    return sel;
  }

  function findBtcSeries() {
    var markets = (PB.meta && PB.meta.markets) || [];
    for (var i = 0; i < markets.length; i++) {
      if (markets[i].series === 'btc-updown-5m') return 'btc-updown-5m';
    }
    for (var j = 0; j < markets.length; j++) {
      if ((markets[j].symbol || '').toUpperCase() === 'BTC') return markets[j].series;
    }
    return '';
  }

  function countBtcMarkets() {
    return ((PB.meta && PB.meta.markets) || []).filter(function (m) {
      return (m.symbol || '').toUpperCase() === 'BTC';
    }).length;
  }

  function defaultNoteTag(meta) {
    if (!meta) return '';
    var metricShort = meta.metric === 'loss' ? '亏损' : meta.metric === 'roi' ? 'ROI' : meta.metric === 'volume' ? '成交额' : meta.metric === 'winRate' ? '胜率' : '盈利';
    var modeShort = meta.mode === 'daily' && meta.days > 1 ? '每日Top' + meta.top : 'Top' + meta.top;
    var span = meta.days === 1 ? meta.end : (meta.days + '日');
    return (meta.scopeLabel || '') + ' ' + span + ' ' + metricShort + modeShort;
  }

  function safeSlug(text) {
    return String(text || 'market').replace(/[^a-zA-Z0-9_-]+/g, '-').replace(/^-+|-+$/g, '') || 'market';
  }

  function exportDailyCsv(data) {
    var meta = data.meta || {}, rows = data.daily || [];
    if (!rows.length) { PB.toast('没有可导出的逐日明细', 'bad'); return; }
    var usd = function (v) { return v == null ? '' : (v / PB.MICRO).toFixed(6); };
    var ratio = function (v) { return v == null || !isFinite(v) ? '' : v.toFixed(6); };
    var offset = meta.utcOffset || 0;
    var header = [
      '日期', '市场范围', '当日排名', '汇总排名', '地址', '名称', '当日净盈亏', '当日投入', '当日ROI',
      '当日成交额', '当日轮数', '当日盈利轮数', '当日亏损轮数', '当日胜率', '当日方向胜率', '当日挂单占比',
      '当日手续费', '当日返佣', '区间上榜天数', '区间总盈亏', 'API标记', '当日最后交易'
    ];
    var body = rows.map(function (r) {
      var name = PB.nameOf(r.address) || r.name || '';
      return [
        r.date, meta.scopeLabel || meta.scope, r.rank, r.overallRank || '', r.address, name,
        usd(r.pnl), usd(r.invested), ratio(r.roi), usd(r.volume), r.rounds, r.wins, r.losses,
        ratio(r.winRate), ratio(r.dirRate), ratio(r.makerShare), usd(r.fees), usd(r.rebates),
        r.appearances, usd(r.totalRangePnl), flagText(r.apiFlag),
        r.lastTrade > 0 ? fmt.dateTimeSeconds(r.lastTrade, offset) : ''
      ];
    });
    var partial = (meta.emptyDays && meta.emptyDays.length > 0) || (meta.incompleteDays && meta.incompleteDays.length > 0) || (meta.failedDays && meta.failedDays.length > 0);
    var notes = [
      ['提取范围', (meta.scopeLabel || meta.scope) + ' (' + meta.start + ' ~ ' + meta.end + ', 共 ' + meta.days + ' 天)'],
      ['提取模式', (meta.mode === 'daily' ? '每天各取前 ' + meta.top + ' 名' : '区间合并总榜前 ' + meta.top + ' 名') + ' · ' + (METRIC_LABELS[meta.metric] || meta.metric)],
      ['有效天数', meta.countedDays + ' / ' + meta.days + ' 天'],
      meta.emptyDays && meta.emptyDays.length ? ['无数据日期', meta.emptyDays.join(', ')] : null,
      meta.incompleteDays && meta.incompleteDays.length ? ['未收齐日期', meta.incompleteDays.join(', ')] : null,
      meta.failedDays && meta.failedDays.length ? ['读取失败日期', meta.failedDays.map(function (x) { return x.date; }).join(', ')] : null,
      ['筛选条件', [
        meta.onlyProfit ? (meta.metric === 'loss' ? '仅含亏损<0' : '仅含盈利>0') : '不限盈亏正负',
        meta.minRounds > 0 ? '轮数≥' + meta.minRounds : null,
        meta.maxRounds > 0 ? '轮数≤' + meta.maxRounds : null,
        meta.minVolume > 0 ? '成交额≥' + fmt.usd(meta.minVolume, 0) : null,
        meta.api !== 'all' ? API_LABELS[meta.api] : null,
        meta.role !== 'all' ? ROLE_LABELS[meta.role] : null
      ].filter(Boolean).join('; ')],
      ['导出记录', rows.length + ' 条逐日记录 · 覆盖 ' + (meta.uniqueCount || 0) + ' 个去重地址'],
      ['时区', meta.timezone || (PB.meta && PB.meta.timezone) || ''],
      ['导出时间', fmt.dateTime(PB.now(), offset)]
    ].filter(Boolean);
    var fname = 'predict-top' + meta.top + '-' + safeSlug(meta.scope) + '-' + meta.start + '_' + meta.end + '-daily.csv';
    PB.csv(PB.partialName(fname, partial), header, body, notes);
    PB.toast('已导出逐日明细 CSV（' + fmt.int(rows.length) + ' 条）');
  }

  function exportSummaryCsv(data, list, extraFilterText) {
    var meta = data.meta || {};
    if (!list.length) { PB.toast('没有可导出的去重汇总', 'bad'); return; }
    var usd = function (v) { return v == null ? '' : (v / PB.MICRO).toFixed(6); };
    var ratio = function (v) { return v == null || !isFinite(v) ? '' : v.toFixed(6); };
    var offset = meta.utcOffset || 0;
    var header = [
      '序号', '地址', '名称', '上榜天数', '活跃天数', '最佳名次', '平均名次', '区间总盈亏', '上榜日盈亏合计', '未上榜日盈亏', '剔除最赚3轮后盈亏',
      '区间投入', '区间ROI', '区间成交额', '区间轮数', '盈利轮数', '胜率', '方向胜率', '挂单占比',
      'API标记', '已在观察列表', '最后交易', '上榜日期与名次'
    ];
    var body = list.map(function (r, idx) {
      var name = PB.nameOf(r.address) || r.name || '';
      var trace = (r.dates || []).map(function (d) { return d.date + '(# ' + d.rank + ' ' + fmt.signed(d.pnl, 0) + ')'; }).join(' ; ');
      var nonTop = r.nonTopDaysPnl != null ? r.nonTopDaysPnl : (meta.mode === 'daily' ? (r.totalRangePnl - r.topDaysPnl) : null);
      return [
        idx + 1, r.address, name, r.appearances, r.activeDays, r.bestRank || '', r.avgRank != null ? r.avgRank : '',
        usd(r.totalRangePnl), usd(r.topDaysPnl), nonTop != null ? usd(nonTop) : '', r.exTop3RoundsPnl != null ? usd(r.exTop3RoundsPnl) : '',
        usd(r.invested), ratio(r.roi), usd(r.volume),
        r.rounds, r.wins, ratio(r.winRate), ratio(r.dirRate), ratio(r.makerShare),
        flagText(r.apiFlag), PB.watch.has(r.address) ? '是' : '否',
        r.lastTrade > 0 ? fmt.dateTimeSeconds(r.lastTrade, offset) : '', trace
      ];
    });
    var partial = (meta.emptyDays && meta.emptyDays.length > 0) || (meta.incompleteDays && meta.incompleteDays.length > 0) || (meta.failedDays && meta.failedDays.length > 0);
    var baseFilters = [
      meta.minRounds > 0 ? '轮数≥' + meta.minRounds : null,
      meta.maxRounds > 0 ? '轮数≤' + meta.maxRounds : null,
      meta.minVolume > 0 ? '成交额≥' + fmt.usd(meta.minVolume, 0) : null
    ].filter(Boolean).join('; ');
    var notes = [
      ['提取范围', (meta.scopeLabel || meta.scope) + ' (' + meta.start + ' ~ ' + meta.end + ', 共 ' + meta.days + ' 天)'],
      ['提取模式', (meta.mode === 'daily' ? '每天各取前 ' + meta.top + ' 名 (去重高频汇总)' : '区间合并总榜前 ' + meta.top + ' 名') + ' · ' + (METRIC_LABELS[meta.metric] || meta.metric)],
      ['有效天数', meta.countedDays + ' / ' + meta.days + ' 天'],
      meta.emptyDays && meta.emptyDays.length ? ['无数据日期', meta.emptyDays.join(', ')] : null,
      meta.incompleteDays && meta.incompleteDays.length ? ['未收齐日期', meta.incompleteDays.join(', ')] : null,
      baseFilters ? ['基础筛选', baseFilters] : null,
      extraFilterText ? ['二次筛选', extraFilterText] : null,
      ['地址数', list.length + ' 个去重地址'],
      ['时区', meta.timezone || (PB.meta && PB.meta.timezone) || ''],
      ['导出时间', fmt.dateTime(PB.now(), offset)]
    ].filter(Boolean);
    var fname = 'predict-top' + meta.top + '-' + safeSlug(meta.scope) + '-' + meta.start + '_' + meta.end + '-summary.csv';
    PB.csv(PB.partialName(fname, partial), header, body, notes);
    PB.toast('已导出高频去重 CSV（' + fmt.int(list.length) + ' 个地址）');
  }

  // ---------- 主弹窗入口 ----------
  PB.openTopExtractor = function (opts) {
    opts = opts || {};
    var today = PB.today();
    var defaultEnd = PB.dates.valid(opts.end) ? opts.end : today;
    var defaultDays = opts.days && opts.days >= 1 && opts.days <= 60 ? opts.days : 10;
    var defaultStart = PB.dates.valid(opts.start) ? opts.start : PB.dates.add(defaultEnd, -(defaultDays - 1));
    var currentSeries = (PB.meta && PB.meta.series) || '';
    var snapshot = !!(PB.meta && PB.meta.snapshot);
    var btcSeries = findBtcSeries();

    var cfg = {
      scope: snapshot ? currentSeries : (opts.scope || currentSeries || btcSeries || 'all'),
      start: defaultStart,
      end: defaultEnd,
      mode: opts.mode === 'range' ? 'range' : 'daily',
      metric: opts.metric || 'pnl',
      top: opts.top || 10,
      onlyProfit: opts.onlyProfit != null ? !!opts.onlyProfit : true,
      minRounds: opts.minRounds || 0,
      maxRounds: opts.maxRounds || 0,
      minVolume: opts.minVolume || 0,
      api: opts.api || 'all',
      role: opts.role || 'all'
    };

    var view = {
      tab: opts.tab === 'daily' ? 'daily' : 'summary',
      minAppear: opts.minAppear || 1,
      onlyPosRange: !!opts.onlyPosRange,
      onlyPosExTop3: !!opts.onlyPosExTop3,
      hideWatched: false,
      dayFilter: '',
      sumSort: { key: 'appearances', dir: 'desc' },
      selected: new Set(),
      appendStats: true,
      keepExistingNote: true,
      customTag: '',
      tagEdited: false
    };

    var reqSeq = 0;
    var latest = null;
    var dialog = null;

    // 控件
    var presetRow = h('div', { class: 'topn-presets' });
    var scopeSel = buildScopeSelect(cfg.scope, function (v) { cfg.scope = v; });
    var modeSeg = ui.seg([
      { value: 'daily', label: '每天各取前 N 名', title: '区间内每一天分别取前 N 名，例如 10 天 × 10 名 = 100 条' },
      { value: 'range', label: '区间合并总榜', title: '把整个时间段的盈亏合并后再取前 N 名' }
    ], cfg.mode, function (v) { cfg.mode = v; runQuery(); }, '提取模式');

    var metricSel = ui.select([
      { value: 'pnl', label: '盈利前 N (PnL)' },
      { value: 'loss', label: '亏损前 N' },
      { value: 'roi', label: 'ROI 前 N' },
      { value: 'volume', label: '成交额前 N' },
      { value: 'winRate', label: '胜率前 N' }
    ], cfg.metric, function (v) {
      cfg.metric = v;
      if (v === 'pnl' || v === 'loss') { cfg.onlyProfit = true; onlyProfitBox.checked = true; }
      updateProfitLabel();
    }, '排行指标');

    var topInput = h('input', { class: 'input num topn-top-in', type: 'number', min: 1, max: 200, value: cfg.top, 'aria-label': '前 N 名数量' });
    topInput.addEventListener('change', function () {
      cfg.top = PB.clamp(parseInt(topInput.value, 10) || 10, 1, 200);
      topInput.value = cfg.top;
    });
    topInput.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') runQuery(true); });

    var topQuick = h('span', { class: 'topn-mini-pills' }, [5, 10, 20, 50].map(function (n) {
      var b = h('button', { class: 'btn small ghost', type: 'button', 'data-top': n }, String(n));
      b.addEventListener('click', function () { cfg.top = n; topInput.value = n; runQuery(); });
      return b;
    }));

    var startIn = h('input', { class: 'input topn-date', type: 'date', value: cfg.start, max: today, 'aria-label': '开始日期' });
    var endIn = h('input', { class: 'input topn-date', type: 'date', value: cfg.end, max: today, 'aria-label': '结束日期' });
    var dayCountLbl = h('span', { class: 'muted topn-days-badge' });
    function maxDaysForScope() {
      return (cfg.scope === 'all' || cfg.scope.indexOf('group:') === 0) ? 30 : 60;
    }
    function syncDateBadge() {
      var d = daysBetween(startIn.value, endIn.value), lim = maxDaysForScope();
      dayCountLbl.textContent = d > 0 ? ('共 ' + d + ' 天' + (d > lim ? ' (上限' + lim + '天)' : '')) : '日期无效';
      dayCountLbl.classList.toggle('loss', d <= 0 || d > lim);
    }
    startIn.addEventListener('change', function () {
      cfg.start = startIn.value;
      if (cfg.start > cfg.end) { cfg.end = cfg.start; endIn.value = cfg.end; }
      syncDateBadge();
    });
    endIn.addEventListener('change', function () {
      cfg.end = endIn.value;
      if (cfg.end < cfg.start) { cfg.start = cfg.end; startIn.value = cfg.start; }
      syncDateBadge();
    });
    scopeSel.addEventListener('change', syncDateBadge);
    syncDateBadge();

    var dayQuick = h('span', { class: 'topn-mini-pills' }, [1, 3, 7, 10, 14, 30].map(function (d) {
      var b = h('button', { class: 'btn small ghost', type: 'button', 'data-days': d }, d === 1 ? '单日' : d + '天');
      b.addEventListener('click', function () {
        var end = PB.dates.valid(endIn.value) ? endIn.value : today;
        cfg.end = end;
        cfg.start = PB.dates.add(end, -(d - 1));
        startIn.value = cfg.start;
        endIn.value = cfg.end;
        syncDateBadge();
        runQuery();
      });
      return b;
    }));

    var apiSel = ui.select([
      { value: 'all', label: 'API 不限' },
      { value: 'no_api', label: '排除 API' },
      { value: 'human', label: '仅非 API' },
      { value: 'api', label: '仅 API' }
    ], cfg.api, function (v) { cfg.api = v; }, 'API 用户筛选');

    var roleSel = ui.select([
      { value: 'all', label: '吃/挂不限' },
      { value: 'taker', label: '主动吃单为主' },
      { value: 'maker', label: '被动挂单为主' },
      { value: 'pure', label: '纯挂单' }
    ], cfg.role, function (v) { cfg.role = v; }, '成交方式筛选');

    function parseRoundsIn(el) {
      var n = parseInt((el.value || '').trim(), 10);
      return isFinite(n) && n > 0 ? Math.min(n, 100000) : 0;
    }
    var minRoundsIn = h('input', {
      class: 'input num topn-rounds-in', type: 'number', min: 0, max: 100000, step: 1, inputmode: 'numeric',
      placeholder: '最少', value: cfg.minRounds || '', 'aria-label': '最少轮数(留空不限)', title: '最少参与轮数，留空表示不限'
    });
    var maxRoundsIn = h('input', {
      class: 'input num topn-rounds-in', type: 'number', min: 0, max: 100000, step: 1, inputmode: 'numeric',
      placeholder: '最多/以下', value: cfg.maxRounds || '', 'aria-label': '最多轮数(留空不限)', title: '最多参与轮数（含该轮数），留空表示不限'
    });
    function syncRoundsFromInputs() {
      cfg.minRounds = parseRoundsIn(minRoundsIn);
      cfg.maxRounds = parseRoundsIn(maxRoundsIn);
      if (cfg.minRounds > 0 && cfg.maxRounds > 0 && cfg.minRounds > cfg.maxRounds) {
        var t = cfg.minRounds; cfg.minRounds = cfg.maxRounds; cfg.maxRounds = t;
      }
      minRoundsIn.value = cfg.minRounds || '';
      maxRoundsIn.value = cfg.maxRounds || '';
    }
    minRoundsIn.addEventListener('change', syncRoundsFromInputs);
    maxRoundsIn.addEventListener('change', syncRoundsFromInputs);
    minRoundsIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { syncRoundsFromInputs(); runQuery(true); } });
    maxRoundsIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { syncRoundsFromInputs(); runQuery(true); } });
    var roundsBox = h('span', { class: 'topn-rounds-box' },
      h('span', { class: 'topn-lbl' }, '轮数'), minRoundsIn, h('span', { class: 'muted' }, '–'), maxRoundsIn);

    var volSel = ui.select([0, 500, 1000, 5000, 10000].map(function (n) {
      return { value: n, label: n ? '成交额 ≥ ' + fmt.int(n) : '成交额不限' };
    }), cfg.minVolume, function (v) { cfg.minVolume = +v; }, '最低成交额');

    var onlyProfitBox = h('input', { type: 'checkbox' });
    onlyProfitBox.checked = cfg.onlyProfit;
    onlyProfitBox.addEventListener('change', function () { cfg.onlyProfit = onlyProfitBox.checked; });
    var onlyProfitTxt = h('span', null, '');
    function updateProfitLabel() {
      onlyProfitTxt.textContent = cfg.metric === 'loss' ? '仅含亏损 < 0' : '仅含盈利 > 0';
    }
    updateProfitLabel();
    var onlyProfitLbl = h('label', { class: 'topn-check' }, onlyProfitBox, onlyProfitTxt);

    var fetchBtn = h('button', { class: 'btn primary', type: 'button' }, '提取预览');
    fetchBtn.addEventListener('click', function () { runQuery(true); });

    // 预设按钮
    function addPreset(label, tip, applyFn) {
      var btn = h('button', { class: 'btn small topn-preset-btn', type: 'button', title: tip }, label);
      btn.addEventListener('click', function () {
        applyFn();
        syncInputsFromState();
        runQuery(true);
      });
      presetRow.appendChild(btn);
    }

    if (btcSeries && !snapshot) {
      addPreset('BTC 5m 今日盈利前 10', '一键拉取 BTC 5 分钟今天净盈亏前 10 名', function () {
        cfg.scope = btcSeries; cfg.end = today; cfg.start = today; cfg.mode = 'daily'; cfg.metric = 'pnl'; cfg.top = 10; cfg.onlyProfit = true;
        view.minAppear = 1; view.onlyPosRange = false;
      });
      addPreset('BTC 5m 近 10 天每日各前 10', '导出 10 天每天各 10 名(最多 100 条)并自动去重统计上榜天数', function () {
        cfg.scope = btcSeries; cfg.end = today; cfg.start = PB.dates.add(today, -9); cfg.mode = 'daily'; cfg.metric = 'pnl'; cfg.top = 10; cfg.onlyProfit = true;
        view.minAppear = 1; view.onlyPosRange = false;
      });
      if (countBtcMarkets() > 1) {
        addPreset('全部 BTC 市场 · 10 天每日各前 10', '合并 BTC 5m / 15m / 1h / 日盘，每天各取盈利前 10', function () {
          cfg.scope = 'asset:BTC'; cfg.end = today; cfg.start = PB.dates.add(today, -9); cfg.mode = 'daily'; cfg.metric = 'pnl'; cfg.top = 10; cfg.onlyProfit = true;
          view.minAppear = 1; view.onlyPosRange = false;
        });
      }
    }
    if (!btcSeries || currentSeries !== btcSeries || snapshot) {
      addPreset(PB.marketLabel() + ' 今日盈利前 10', '提取当前市场今日净盈亏前 10 名', function () {
        cfg.scope = currentSeries; cfg.end = today; cfg.start = today; cfg.mode = 'daily'; cfg.metric = 'pnl'; cfg.top = 10; cfg.onlyProfit = true;
        view.minAppear = 1; view.onlyPosRange = false;
      });
      addPreset(PB.marketLabel() + ' 近 10 天每日各前 10', '提取当前市场近 10 天每天前 10 名', function () {
        cfg.scope = currentSeries; cfg.end = today; cfg.start = PB.dates.add(today, -9); cfg.mode = 'daily'; cfg.metric = 'pnl'; cfg.top = 10; cfg.onlyProfit = true;
        view.minAppear = 1; view.onlyPosRange = false;
      });
    }
    addPreset('10 天高频稳定赢家 (≥3天上榜)', '筛出 10 天内至少 3 天进每日 Top 10 且区间总盈利为正的稳定高手', function () {
      cfg.scope = snapshot ? currentSeries : (btcSeries || currentSeries || 'all');
      cfg.end = today; cfg.start = PB.dates.add(today, -9); cfg.mode = 'daily'; cfg.metric = 'pnl'; cfg.top = 10; cfg.onlyProfit = true;
      view.minAppear = 3; view.onlyPosRange = true; view.tab = 'summary';
    });
    if (!snapshot && PB.meta && PB.meta.markets && PB.meta.markets.length > 1) {
      addPreset('全站近 7 天合并盈利前 20', '跨全部市场合并近 7 天总盈亏取前 20 名', function () {
        cfg.scope = 'all'; cfg.end = today; cfg.start = PB.dates.add(today, -6); cfg.mode = 'range'; cfg.metric = 'pnl'; cfg.top = 20; cfg.onlyProfit = true;
        view.minAppear = 1; view.onlyPosRange = false;
      });
    }

    function syncInputsFromState() {
      Array.prototype.forEach.call(scopeSel.options, function (opt) { if (opt.value === cfg.scope) scopeSel.value = cfg.scope; });
      metricSel.value = cfg.metric;
      topInput.value = cfg.top;
      startIn.value = cfg.start;
      endIn.value = cfg.end;
      apiSel.value = cfg.api;
      roleSel.value = cfg.role;
      minRoundsIn.value = cfg.minRounds || '';
      maxRoundsIn.value = cfg.maxRounds || '';
      volSel.value = String(cfg.minVolume);
      onlyProfitBox.checked = cfg.onlyProfit;
      updateProfitLabel();
      syncDateBadge();
      Array.prototype.forEach.call(modeSeg.querySelectorAll('button'), function (b) {
        b.setAttribute('aria-pressed', b.getAttribute('data-value') === cfg.mode ? 'true' : 'false');
      });
    }

    // 状态与预览区域
    var busy = false, ranKey = '';          // 正在提取; 表里的结果是按哪些条件提取的
    var staleNote = h('p', { class: 'note topn-stale hidden', role: 'status' }, '条件改过了, 下面还是改之前的结果: 点"提取预览"更新');
    var statusSlot = h('div', { class: 'topn-status' });
    var tabSlot = h('div', { class: 'topn-subbar' });
    var tableSlot = h('div', { class: 'topn-table-slot' });
    var importBar = h('div', { class: 'topn-import-bar' });

    // 底部按钮
    var closeBtn = h('button', { class: 'btn', type: 'button' }, '关闭');
    closeBtn.addEventListener('click', ui.closeModal);
    var copyBtn = h('button', { class: 'btn', type: 'button', disabled: true, title: '复制当前勾选的钱包地址(每行一个)' }, '复制地址');
    var exportSumBtn = h('button', { class: 'btn', type: 'button', disabled: true, title: '导出高频去重汇总 CSV(含上榜天数、区间总盈亏、上榜轨迹)' }, '导出汇总 CSV');
    var exportDailyBtn = h('button', { class: 'btn', type: 'button', disabled: true, title: '导出逐日 Top N 明细 CSV(如 10 天 × 10 名 = 100 行)' }, '导出逐日 CSV');
    var compareBtn = h('button', { class: 'btn', type: 'button', disabled: true, title: '将勾选的 2~4 个地址加入观察列表并立即打开盈亏对比曲线' }, '导入并对比');
    var importBtn = h('button', { class: 'btn primary', type: 'button', disabled: true }, '导入观察列表');

    var controls = h('div', { class: 'topn-controls' },
      h('div', { class: 'topn-ctrl-row' },
        h('span', { class: 'topn-lbl' }, '市场'), scopeSel,
        modeSeg,
        h('span', { class: 'topn-pair' }, h('span', { class: 'topn-lbl' }, '指标'), metricSel),
        h('span', { class: 'topn-pair' }, h('span', { class: 'topn-lbl' }, '前 N 名'), topInput, topQuick)
      ),
      h('div', { class: 'topn-ctrl-row' },
        h('span', { class: 'topn-lbl' }, '日期'), startIn, h('span', { class: 'muted' }, '至'), endIn, dayCountLbl, dayQuick
      ),
      h('div', { class: 'topn-ctrl-row topn-ctrl-sub' },
        apiSel, roleSel, roundsBox, volSel, onlyProfitLbl, h('span', { class: 'spacer' }), fetchBtn
      )
    );

    // 手机上条件先收成一行(打开时已经按它提取好了, 先看结果), 点"改条件"再展开; 电脑上一直开着
    var condText = h('span', { class: 'topn-cond-text' });
    var condBtn = h('button', { class: 'btn small', type: 'button' });
    condBtn.addEventListener('click', function () { foldConditions(!controls.classList.contains('folded')); });
    var condLine = h('div', { class: 'topn-cond phone-only' }, condText, condBtn);
    function foldConditions(folded) {
      controls.classList.toggle('folded', folded);
      condBtn.textContent = folded ? '改条件 ▾' : '收起 ▴';
      condBtn.setAttribute('aria-expanded', String(!folded));
      paintConditions();
    }
    function conditionWords() {
      var scope = scopeSel.options[scopeSel.selectedIndex], rounds = [cfg.minRounds > 0 ? '≥ ' + cfg.minRounds : null, cfg.maxRounds > 0 ? '≤ ' + cfg.maxRounds : null].filter(Boolean).join('、');
      var chosen = function (select, none) { return select.value === none ? null : select.options[select.selectedIndex].textContent; };
      return [
        scope ? scope.textContent : null,
        cfg.start === cfg.end ? cfg.start.slice(5) + ' 一天' : cfg.start.slice(5) + ' 至 ' + cfg.end.slice(5),
        (cfg.mode === 'daily' && cfg.start !== cfg.end ? '每天' : '') + metricSel.options[metricSel.selectedIndex].textContent.replace(/ ?N.*$/, ' ') + cfg.top + ' 名',
        chosen(apiSel, 'all'), chosen(roleSel, 'all'), rounds ? '轮数 ' + rounds : null, chosen(volSel, '0'), cfg.onlyProfit ? null : '盈亏不限'
      ].filter(Boolean).join(' · ');
    }
    // 改了条件还没提取: 表里还是上一次的结果, 写明白(以前看不出来)
    function conditionKey() { return [cfg.scope, cfg.start, cfg.end, cfg.mode, cfg.metric, cfg.top, cfg.api, cfg.role, cfg.minRounds, cfg.maxRounds, cfg.minVolume, cfg.onlyProfit].join('|'); }
    function paintConditions() {
      var changed = !!(ranKey && !busy && ranKey !== conditionKey());
      condText.textContent = conditionWords() + (busy ? ' · 提取中…' : '');
      staleNote.classList.toggle('hidden', !changed);
    }
    controls.addEventListener('change', paintConditions);       // 各个框自己先记下改了什么, 冒泡到这里再比

    var body = h('div', { class: 'topn-modal-body' },
      h('div', { class: 'topn-preset-wrap' }, h('span', { class: 'muted topn-lbl wide-only' }, '快捷模板'), presetRow),
      condLine,
      controls,
      staleNote,
      statusSlot,
      tabSlot,
      tableSlot,
      importBar
    );

    // 这一次的结果里有没有"剔除最赚 3 轮"(钱包太多、天数太长时看板不算): 没有的话那个勾选不出来, 也不按它筛
    // (以前勾着的还会把整张表筛空, 又找不到地方取消)
    function hasExTop3() { return !!(latest && (latest.summary || []).some(function (r) { return r.exTop3RoundsPnl != null; })); }
    function visibleSummary() {
      if (!latest || !latest.summary) return [];
      var exTop3 = view.onlyPosExTop3 && hasExTop3();
      var list = latest.summary.filter(function (r) {
        if (view.minAppear > 1 && r.appearances < view.minAppear) return false;
        if (view.onlyPosRange && !(r.totalRangePnl > 0)) return false;
        if (exTop3 && !(r.exTop3RoundsPnl != null && r.exTop3RoundsPnl > 0)) return false;
        if (view.hideWatched && PB.watch.has(r.address)) return false;
        return true;
      });
      var key = view.sumSort.key, sign = view.sumSort.dir === 'asc' ? 1 : -1;
      function val(r) {
        if (key === 'appearances') return r.appearances;
        if (key === 'bestRank') return r.bestRank || 999999;
        if (key === 'totalRangePnl') return r.totalRangePnl;
        if (key === 'topDaysPnl') return r.topDaysPnl;
        if (key === 'nonTopDaysPnl') return r.nonTopDaysPnl != null ? r.nonTopDaysPnl : (r.totalRangePnl - r.topDaysPnl);
        if (key === 'exTop3RoundsPnl') return r.exTop3RoundsPnl == null ? -1e18 : r.exTop3RoundsPnl;
        if (key === 'roi') return r.roi == null ? -1e18 : r.roi;
        if (key === 'winRate') return r.winRate == null ? -1 : r.winRate;
        if (key === 'volume') return r.volume;
        return r.overallRank;
      }
      return list.slice().sort(function (a, b) {
        var x = val(a), y = val(b);
        if (x === y) return a.overallRank - b.overallRank;
        return x < y ? -sign : sign;
      });
    }

    function visibleDaily() {
      if (!latest || !latest.daily) return [];
      if (!view.dayFilter) return latest.daily;
      return latest.daily.filter(function (r) { return r.date === view.dayFilter; });
    }

    function selectedRows() {
      return visibleSummary().filter(function (r) { return view.selected.has(r.address.toLowerCase()); });
    }

    function buildWatchEntries(rows) {
      var meta = (latest && latest.meta) || {};
      var tag = (view.customTag || '').trim();
      return rows.map(function (r) {
        var key = r.address.toLowerCase();
        var existing = PB.watch.get(key);
        var parts = [];
        if (tag) parts.push(tag);
        if (view.appendStats) {
          var stat = meta.mode === 'daily' && meta.days > 1
            ? '上榜' + r.appearances + '/' + (meta.countedDays || meta.days) + '天(最佳#' + r.bestRank + ')'
            : '排名#' + r.overallRank;
          parts.push(stat + ' · 净盈亏 ' + fmt.signed(r.totalRangePnl, 0));
        }
        var generated = parts.join(' · ').slice(0, 200);
        var note = existing && view.keepExistingNote && existing.note ? '' : generated;
        return { address: r.address, label: '', note: note };
      });
    }

    function importSelected(thenCompare) {
      var rows = selectedRows();
      if (!rows.length) { PB.toast('请先勾选至少一个地址', 'bad'); return; }
      if (PB.watch.pending) { PB.toast('正在读取观察列表，请稍候再试', 'bad'); return; }
      if (PB.watch.failed) { PB.toast('观察列表未读出，为避免覆盖已有数据暂不能导入', 'bad'); return; }
      var newCount = rows.filter(function (r) { return !PB.watch.has(r.address); }).length;
      if (PB.watch.items.length + newCount > WATCH_LIMIT) {
        var left = Math.max(0, WATCH_LIMIT - PB.watch.items.length);
        PB.toast('超出观察列表 300 个上限：当前已有 ' + PB.watch.items.length + ' 个，最多还能新增 ' + left + ' 个', 'bad');
        return;
      }
      var entries = buildWatchEntries(rows);
      var res = PB.watch.merge(entries);
      if (!res) return;
      importBtn.disabled = true;
      compareBtn.disabled = true;
      res.saved.then(function (ok) {
        if (!ok && (res.added || res.updated)) {
          updateActionButtons();
          return;
        }
        var msg = res.added
          ? '已导入 ' + res.added + ' 个新地址到观察列表' + (res.updated ? '，更新了 ' + res.updated + ' 个备注' : '')
          : (res.updated ? '已更新 ' + res.updated + ' 个已观察地址的备注' : '勾选的 ' + rows.length + ' 个地址都已在观察列表中');
        PB.toast(msg);
        if (thenCompare && PB.watchCompare) {
          var addrs = rows.slice(0, 4).map(function (r) { return r.address; });
          ui.closeModal();
          PB.watchCompare(addrs);
        } else {
          paintResults();
        }
      }, function (err) {
        PB.toast('导入失败: ' + ((err && err.message) || String(err)), 'bad');
        updateActionButtons();
      });
    }

    function updateActionButtons() {
      var hasData = !busy && !!(latest && latest.meta), lead = PB.narrow() ? '' : '导出';
      var sumList = visibleSummary();
      var dailyList = (latest && latest.daily) || [];
      var picked = selectedRows();
      var newCount = picked.filter(function (r) { return !PB.watch.has(r.address); }).length;
      var overLimit = !PB.watch.pending && !PB.watch.failed && (PB.watch.items.length + newCount > WATCH_LIMIT);

      copyBtn.disabled = busy || !picked.length;
      copyBtn.textContent = picked.length ? '复制地址 (' + picked.length + ')' : '复制地址';
      exportSumBtn.disabled = !hasData || !sumList.length;
      exportSumBtn.textContent = lead + (sumList.length ? '汇总 CSV (' + sumList.length + ')' : '汇总 CSV');
      exportDailyBtn.disabled = !hasData || !dailyList.length;
      exportDailyBtn.textContent = lead + (dailyList.length ? '逐日 CSV (' + dailyList.length + '条)' : '逐日 CSV');

      importBtn.disabled = busy || !picked.length || PB.watch.pending || !!PB.watch.failed || overLimit;
      importBtn.textContent = !picked.length
        ? '导入观察列表'
        : (newCount ? '导入观察列表 (+' + newCount + '新/' + picked.length + '选)' : '更新已选备注 (' + picked.length + ')');

      var canCompare = !busy && picked.length >= 2 && picked.length <= 4 && !PB.watch.pending && !PB.watch.failed && !overLimit && !!PB.watchCompare;
      compareBtn.disabled = !canCompare;
      compareBtn.classList.toggle('hidden', !(picked.length >= 2 && picked.length <= 4));
    }

    function paintImportBar() {
      PB.clear(importBar);
      if (!latest || !latest.summary || !latest.summary.length) return;
      var picked = selectedRows();
      var newCount = picked.filter(function (r) { return !PB.watch.has(r.address); }).length;
      var existCount = picked.length - newCount;
      var leftSlots = Math.max(0, WATCH_LIMIT - PB.watch.items.length);
      var overLimit = !PB.watch.pending && !PB.watch.failed && newCount > leftSlots;

      var tagIn = h('input', {
        class: 'input topn-tag-in',
        type: 'text',
        maxlength: 80,
        placeholder: '批量观察备注标签(可留空)',
        value: view.customTag,
        'aria-label': '批量观察备注标签'
      });
      tagIn.addEventListener('input', function () { view.customTag = tagIn.value; view.tagEdited = true; });

      var statBox = h('input', { type: 'checkbox' });
      statBox.checked = view.appendStats;
      statBox.addEventListener('change', function () { view.appendStats = statBox.checked; });

      var keepBox = h('input', { type: 'checkbox' });
      keepBox.checked = view.keepExistingNote;
      keepBox.addEventListener('change', function () { view.keepExistingNote = keepBox.checked; });

      var quotaNode = null;
      if (PB.watch.pending) {
        quotaNode = h('span', { class: 'note' }, '正在读取观察列表，读取后可导入…');
      } else if (PB.watch.failed) {
        quotaNode = h('span', { class: 'note loss' }, '观察列表未能读取，暂禁止导入以防覆盖');
      } else if (overLimit) {
        var trimBtn = h('button', { class: 'link', type: 'button' }, '只勾选前 ' + leftSlots + ' 个新地址');
        trimBtn.addEventListener('click', function () {
          var vis = visibleSummary(), next = new Set(), added = 0;
          vis.forEach(function (r) {
            if (!PB.watch.has(r.address) && added < leftSlots) { next.add(r.address.toLowerCase()); added++; }
          });
          view.selected = next;
          paintResults();
        });
        quotaNode = h('span', { class: 'note loss' },
          '新增 ' + newCount + ' 个将超过观察列表上限(300)，当前剩余 ' + leftSlots + ' 个名额 · ', trimBtn);
      } else {
        quotaNode = h('span', { class: 'note' }, PB.narrow() ? '已勾选 ' + picked.length + ' 个(新增 ' + newCount + ') · 列表 ' + PB.watch.items.length + '/' + WATCH_LIMIT :
          '已勾选 ' + picked.length + ' 个（新增 ' + newCount + ' 个' + (existCount ? '，已在列表 ' + existCount + ' 个' : '') +
          ' · 列表配额 ' + PB.watch.items.length + '/' + WATCH_LIMIT + '）');
      }

      var notesBtn = h('button', { class: 'link small phone-only', type: 'button', 'aria-expanded': String(!!view.notesOpen) }, view.notesOpen ? '备注选项 ▴' : '备注选项 ▾');
      notesBtn.addEventListener('click', function () { view.notesOpen = !view.notesOpen; paintImportBar(); });
      importBar.classList.toggle('notes-open', !!view.notesOpen);
      importBar.appendChild(h('div', { class: 'topn-import-row' },
        h('span', { class: 'topn-lbl' }, '导入备注'), tagIn,
        h('label', { class: 'topn-check' }, statBox, '附加统计(上榜天数/盈亏)'),
        h('label', { class: 'topn-check' }, keepBox, '保留已有地址原备注')
      ));
      importBar.appendChild(h('div', { class: 'topn-quota-row' }, quotaNode, notesBtn));
    }

    function paintStatus() {
      PB.clear(statusSlot);
      if (!latest || !latest.meta) return;
      var m = latest.meta;
      var multiAppear = (latest.summary || []).filter(function (r) { return r.appearances >= 2; }).length;
      var watchedIn = (latest.summary || []).filter(function (r) { return PB.watch.has(r.address); }).length;

      var chips = h('div', { class: 'topn-chips' },
        h('span', { class: 'chip ok wide-only' }, (m.scopeLabel || m.scope) + ' · ' + m.start + ' ~ ' + m.end + ' (' + m.days + '天)'),
        h('span', { class: 'chip' }, '有效天数 ' + m.countedDays + ' / ' + m.days),
        h('span', { class: 'chip wide-only' }, '逐日记录 ' + fmt.int(m.dailyRowCount) + ' 条'),       // 手机上不摆: 下面的页签、"已勾选"那一行里有
        h('span', { class: 'chip' }, '去重地址 ' + fmt.int(m.uniqueCount) + ' 个' + (m.days > 1 && m.mode === 'daily' ? ' · 多次上榜 ' + fmt.int(multiAppear) + ' 个' : '')),
        watchedIn ? h('span', { class: 'chip wide-only' }, '已在观察 ' + fmt.int(watchedIn) + ' 个') : null
      );
      statusSlot.appendChild(chips);

      var warns = [];
      if (m.emptyDays && m.emptyDays.length) {
        warns.push('本地尚无结算数据的日期 (' + m.emptyDays.length + '天): ' + m.emptyDays.slice(0, 8).join(', ') + (m.emptyDays.length > 8 ? ' 等' : ''));
      }
      if (m.incompleteDays && m.incompleteDays.length) {
        warns.push('尚未收齐的日期 (' + m.incompleteDays.length + '天): ' + m.incompleteDays.slice(0, 8).join(', ') + (m.incompleteDays.length > 8 ? ' 等' : ''));
      }
      if (m.failedDays && m.failedDays.length) {
        warns.push('读取失败的日期 (' + m.failedDays.length + '天): ' + m.failedDays.map(function (x) { return x.date; }).join(', '));
      }
      if (warns.length) {
        var warnBox = h('div', { class: 'topn-warn', role: 'status' }, h('span', null, warns.join(' ｜ ')));
        if (!snapshot && PB.meta && PB.meta.online && m.scopeKind === 'market' && m.emptyDays && m.emptyDays.length) {
          var syncBtn = h('button', { class: 'btn small', type: 'button' }, '后台补拉缺失的 ' + m.emptyDays.length + ' 天');
          syncBtn.addEventListener('click', function () {
            syncBtn.disabled = true;
            syncBtn.textContent = '排队补拉中…';
            Promise.all(m.emptyDays.map(function (d) {
              return PB.source.sync(d, m.scope).catch(function () { return null; });
            })).then(function () {
              PB.toast('已提交 ' + m.emptyDays.length + ' 天补拉任务，稍后点「提取预览」刷新');
              if (syncBtn.isConnected) syncBtn.textContent = '已加入补拉队列';
            });
          });
          warnBox.appendChild(syncBtn);
        }
        statusSlot.appendChild(warnBox);
      }
    }

    function paintResults() {
      paintStatus();
      PB.clear(tabSlot);
      PB.clear(tableSlot);
      if (!latest || !latest.meta) {
        updateActionButtons();
        return;
      }
      var m = latest.meta;
      var sumList = visibleSummary();
      var dailyList = visibleDaily();
      var offset = m.utcOffset || 0;

      var narrow = PB.narrow();       // 手机上名字短一点, 和"上榜天数"摆在一行里
      var tabSeg = ui.seg([
        { value: 'summary', label: (m.mode === 'daily' && m.days > 1 ? (narrow ? '去重榜' : '去重高频榜') : (narrow ? '结果' : '提取结果')) + ' (' + fmt.int(sumList.length) + ')' },
        { value: 'daily', label: (narrow ? '逐日 (' : '逐日明细 (') + fmt.int((latest.daily || []).length) + '条)' }
      ], view.tab, function (v) { view.tab = v; paintResults(); }, '结果视图');

      var views = h('span', { class: 'topn-views' }, tabSeg), checks = h('span', { class: 'topn-checks' });
      tabSlot.appendChild(views);

      if (view.tab === 'summary') {
        tabSlot.appendChild(checks);
        if (m.mode === 'daily' && m.days > 1) {
          var appearOpts = [1, 2, 3, 5].filter(function (k) { return k <= Math.max(2, m.countedDays); }).map(function (k) {
            return { value: k, label: k === 1 ? '上榜天数不限' : '上榜 ≥ ' + k + ' 天' };
          });
          if (!appearOpts.some(function (o) { return o.value === view.minAppear; })) view.minAppear = 1;
          var appearSel = ui.select(appearOpts, view.minAppear, function (v) {
            view.minAppear = +v;
            paintResults();
          }, '最少上榜天数');
          views.appendChild(appearSel);

          var posBox = h('input', { type: 'checkbox' });
          posBox.checked = view.onlyPosRange;
          posBox.addEventListener('change', function () { view.onlyPosRange = posBox.checked; paintResults(); });
          checks.appendChild(h('label', { class: 'topn-check', title: '排除单日偶然暴利但整个区间总盈亏为负的钱包' }, posBox, '仅区间总盈利 > 0'));
        }

        if (hasExTop3()) {
          var ex3Box = h('input', { type: 'checkbox' });
          ex3Box.checked = view.onlyPosExTop3;
          ex3Box.addEventListener('change', function () { view.onlyPosExTop3 = ex3Box.checked; paintResults(); });
          checks.appendChild(h('label', { class: 'topn-check', title: '剔除该区间最赚钱的 3 轮后，剩余总盈亏仍为正(排除纯靠 1~3 轮大额碰运气的账号)' }, ex3Box, '剔除最赚3轮仍盈利'));
        }

        var hideBox = h('input', { type: 'checkbox' });
        hideBox.checked = view.hideWatched;
        hideBox.addEventListener('change', function () { view.hideWatched = hideBox.checked; paintResults(); });
        checks.appendChild(h('label', { class: 'topn-check' }, hideBox, '隐藏已观察'));

        var selAll = h('button', { class: 'btn small ghost', type: 'button' }, '全选');
        selAll.addEventListener('click', function () {
          sumList.forEach(function (r) { view.selected.add(r.address.toLowerCase()); });
          paintResults();
        });
        var selNew = h('button', { class: 'btn small ghost', type: 'button' }, '仅选未观察');
        selNew.addEventListener('click', function () {
          view.selected = new Set();
          sumList.forEach(function (r) { if (!PB.watch.has(r.address)) view.selected.add(r.address.toLowerCase()); });
          paintResults();
        });
        var selTop10 = h('button', { class: 'btn small ghost', type: 'button' }, '仅选前 10');
        selTop10.addEventListener('click', function () {
          view.selected = new Set();
          sumList.slice(0, 10).forEach(function (r) { view.selected.add(r.address.toLowerCase()); });
          paintResults();
        });
        var selNone = h('button', { class: 'btn small ghost', type: 'button' }, '清空');
        selNone.addEventListener('click', function () { view.selected = new Set(); paintResults(); });
        tabSlot.appendChild(h('span', { class: 'spacer' }));
        tabSlot.appendChild(h('span', { class: 'topn-sel-ops' }, selAll, selNew, selTop10, selNone));

        if (!sumList.length) {
          tableSlot.appendChild(ui.empty('当前条件下没有匹配的地址',
            latest.summary && latest.summary.length
              ? '可以放宽上方的二次筛选(如最少上榜天数、仅区间总盈利或剔除最赚3轮仍盈利)。'
              : '所选日期内暂无符合门槛的已结算成交记录。'));
        } else {
          var allChecked = sumList.length > 0 && sumList.every(function (r) { return view.selected.has(r.address.toLowerCase()); });
          var headCheck = h('input', { type: 'checkbox', 'aria-label': '全选当前列表' });
          headCheck.checked = allChecked;
          headCheck.addEventListener('change', function () {
            sumList.forEach(function (r) {
              var k = r.address.toLowerCase();
              if (headCheck.checked) view.selected.add(k); else view.selected.delete(k);
            });
            paintResults();
          });

          var cols = [
            { key: 'pick', title: headCheck, align: 'center', cls: 'center', cell: function (r) {
              var k = r.address.toLowerCase();
              var cb = h('input', { type: 'checkbox', 'aria-label': '勾选 ' + r.address });
              cb.checked = view.selected.has(k);
              cb.addEventListener('click', function (ev) { ev.stopPropagation(); });
              cb.addEventListener('change', function () {
                if (cb.checked) view.selected.add(k); else view.selected.delete(k);
                paintImportBar();
                updateActionButtons();
              });
              return cb;
            } },
            { key: 'rank', title: '#', align: 'center', cls: 'center rank', cell: function (r, i) { return String(i + 1); } },
            { key: 'address', title: '钱包地址', align: 'left', cls: 'left', sticky: true, cell: function (r) {
              var watched = PB.watch.has(r.address);
              var name = PB.nameOf(r.address) || r.name || '';
              var addrNode = ui.address(r.address, { star: false, name: name || undefined });
              addrNode.addEventListener('click', function () { ui.closeModal(); });
              return h('span', { class: 'addr-row' }, addrNode, watched ? h('span', { class: 'tag topn-watched-tag' }, '已观察') : null);
            } },
            m.days > 1 ? { key: 'appearances', title: m.mode === 'daily' ? '上榜天数' : '活跃天数', sort: true,
              tip: m.mode === 'daily' ? '在该时间段内进入每日 Top ' + m.top + ' 的天数(括号内为总活跃天数)' : '区间内有成交的天数',
              cell: function (r) {
                var cls = 'chip ' + (r.appearances >= 3 ? 'ok' : '');
                var tip = (r.dates || []).map(function (d) { return d.date + ' #' + d.rank + ' (' + fmt.signed(d.pnl, 0) + ')'; }).join('\n');
                return h('span', { class: cls, title: tip }, r.appearances + '/' + (m.countedDays || m.days) + '天');
              } } : null,
            m.days > 1 ? { key: 'bestRank', title: '最佳/均名次', sort: true, tip: '各上榜日里的最高排名与平均排名', cell: function (r) {
              return h('span', { class: 'num nowrap' }, '#' + (r.bestRank || '–'), r.avgRank != null ? h('small', { class: 'muted' }, ' / ' + r.avgRank.toFixed(1)) : null);
            } } : null,
            { key: 'totalRangePnl', title: m.days > 1 ? '区间总盈亏' : '净盈亏', sort: true,
              tip: '整个选定时间段内的实际总净盈亏(含未上榜日的盈亏，避免把单日暴利但区间大亏的钱包当高手)',
              cell: function (r) { return ui.pnl(r.totalRangePnl); } },
            (m.mode === 'daily' && m.days > 1) ? { key: 'topDaysPnl', title: '上榜日盈亏', sort: true,
              tip: '仅统计其进入每日 Top ' + m.top + ' 那几天的净盈亏之和',
              cell: function (r) { return ui.pnl(r.topDaysPnl); } } : null,
            (m.mode === 'daily' && m.days > 1) ? { key: 'nonTopDaysPnl', title: '未上榜日盈亏', sort: true,
              tip: '区间总盈亏 − 上榜日盈亏：衡量没进前 ' + m.top + ' 的日子里是稳健小赚还是大亏回吐',
              cell: function (r) {
                var v = r.nonTopDaysPnl != null ? r.nonTopDaysPnl : (r.totalRangePnl - r.topDaysPnl);
                return ui.pnl(v);
              } } : null,
            hasExTop3() ? { key: 'exTop3RoundsPnl', title: '剔除最赚3轮', sort: true,
              tip: '剔除该区间最赚钱的 3 轮后剩余总盈亏：验证盈利是否分散稳健，而非靠 1~3 轮碰运气',
              cell: function (r) {
                if (r.exTop3RoundsPnl == null) return h('span', { class: 'muted' }, '–');
                return ui.pnl(r.exTop3RoundsPnl);
              } } : null,
            { key: 'roi', title: 'ROI', sort: true, cell: function (r) {
              return h('span', { class: 'num ' + (r.roi != null ? ui.tone(r.roi) : 'muted') }, r.roi != null ? fmt.signedPct(r.roi, 1) : '–');
            } },
            { key: 'winRate', title: '胜率', sort: true, cell: function (r) {
              return h('span', { class: 'num nowrap' }, r.winRate != null ? fmt.pct(r.winRate, 1) : '–',
                h('small', { class: 'muted' }, ' ' + fmt.int(r.wins) + '/' + fmt.int(r.rounds)));
            } },
            { key: 'volume', title: '成交额', sort: true, cell: function (r) { return fmt.usd(r.volume, 0); } },
            (m.mode === 'daily' && m.days > 1) ? { key: 'dates', title: '上榜轨迹', align: 'left', cls: 'left nowrap', cell: function (r) {
              var ds = r.dates || [];
              if (!ds.length) return '–';
              var shown = ds.slice(0, 2);
              var tip = ds.map(function (d) { return d.date + ' #' + d.rank + ' (' + fmt.signed(d.pnl, 0) + ')'; }).join('\n');
              return h('span', { class: 'topn-trace', title: tip },
                shown.map(function (d) { return h('span', { class: 'chip topn-trace-chip' }, d.date.slice(5) + ' #' + d.rank); }),
                ds.length > 2 ? h('span', { class: 'muted' }, '+' + (ds.length - 2)) : null);
            } } : null
          ].filter(Boolean);
          if (narrow) {
            var total = cols.filter(function (c) { return c.key === 'totalRangePnl'; })[0];
            cols.splice(cols.indexOf(total), 1);
            cols.splice(3, 0, total);       // 勾选、名次、地址之后
          }

          var tbl = ui.table({
            columns: cols,
            rows: sumList,
            sort: view.sumSort,
            onSort: function (k) {
              if (view.sumSort.key === k) view.sumSort.dir = view.sumSort.dir === 'desc' ? 'asc' : 'desc';
              else { view.sumSort.key = k; view.sumSort.dir = k === 'bestRank' ? 'asc' : 'desc'; }
              paintResults();
            },
            onRow: function (r) {
              var k = r.address.toLowerCase();
              if (view.selected.has(k)) view.selected.delete(k); else view.selected.add(k);
              paintResults();
            }
          });
          tableSlot.appendChild(tbl);
        }
      } else {
        // 逐日明细视图
        var uniqueDates = [];
        var seenD = Object.create(null);
        (latest.daily || []).forEach(function (r) {
          if (!seenD[r.date]) { seenD[r.date] = true; uniqueDates.push(r.date); }
        });
        var dayOpts = [{ value: '', label: '全部日期 (' + uniqueDates.length + '天 · ' + (latest.daily || []).length + '条)' }].concat(
          uniqueDates.map(function (d) { return { value: d, label: d + ' (' + PB.dates.weekday(d) + ')' }; })
        );
        if (view.dayFilter && !seenD[view.dayFilter]) view.dayFilter = '';
        var daySel = ui.select(dayOpts, view.dayFilter, function (v) { view.dayFilter = v; paintResults(); }, '筛选某一天');
        views.appendChild(daySel);
        tabSlot.appendChild(h('span', { class: 'note' }, '导出逐日 CSV 会包含全部 ' + fmt.int((latest.daily || []).length) + ' 条记录'));

        if (!dailyList.length) {
          tableSlot.appendChild(ui.empty('暂无逐日明细', '所选日期内暂无符合条件的成交。'));
        } else {
          var dCols = [
            { key: 'date', title: '日期', align: 'left', cls: 'nowrap', cell: function (r) {
              return (narrow ? r.date.slice(5) : r.date) + ' ' + PB.dates.weekday(r.date);
            } },
            { key: 'rank', title: narrow ? '名次' : '当日名次', align: 'center', cls: 'center rank', cell: function (r) { return '#' + r.rank; } },
            { key: 'address', title: '钱包地址', align: 'left', cls: 'left', sticky: true, cell: function (r) {
              var name = PB.nameOf(r.address) || r.name || '';
              var node = ui.address(r.address, { star: false, name: name || undefined });
              node.addEventListener('click', function () { ui.closeModal(); });
              return node;
            } },
            { key: 'pnl', title: '当日净盈亏', cell: function (r) { return ui.pnl(r.pnl); } },
            { key: 'roi', title: '当日 ROI', cell: function (r) {
              return h('span', { class: 'num ' + (r.roi != null ? ui.tone(r.roi) : 'muted') }, r.roi != null ? fmt.signedPct(r.roi, 1) : '–');
            } },
            { key: 'winRate', title: '当日胜率', cell: function (r) {
              return h('span', { class: 'num nowrap' }, r.winRate != null ? fmt.pct(r.winRate, 1) : '–',
                h('small', { class: 'muted' }, ' ' + fmt.int(r.wins) + '/' + fmt.int(r.rounds)));
            } },
            { key: 'volume', title: '当日成交额', cell: function (r) { return fmt.usd(r.volume, 0); } },
            { key: 'maker', title: '挂单%', cell: function (r) { return r.makerShare != null ? fmt.pct(r.makerShare, 0) : '–'; } },
            { key: 'appear', title: '上榜天数', cell: function (r) { return h('span', { class: 'chip ' + (r.appearances >= 3 ? 'ok' : '') }, r.appearances + '天'); } },
            { key: 'total', title: '区间总盈亏', cell: function (r) { return ui.pnl(r.totalRangePnl); } },
            { key: 'last', title: '最后交易', cell: function (r) {
              var info = fmt.lastTrade(r.lastTrade, offset, false, r.date);
              return h('span', { class: 'num nowrap' + (r.lastTrade > 0 ? '' : ' muted'), title: info.title || null }, info.text);
            } }
          ];
          tableSlot.appendChild(ui.table({ columns: dCols, rows: dailyList }));
        }
      }

      paintImportBar();
      updateActionButtons();
    }

    // fold: 提取好以后手机上把条件收起来(点"提取预览"、快捷模板、在框里按回车); 点"7天""前 20"这些不收, 多半还要接着改别的
    function runQuery(fold) {
      cfg.start = startIn.value;
      cfg.end = endIn.value;
      cfg.top = PB.clamp(parseInt(topInput.value, 10) || 10, 1, 200);
      topInput.value = cfg.top;
      syncRoundsFromInputs();
      if (!PB.dates.valid(cfg.start) || !PB.dates.valid(cfg.end)) {
        PB.toast('请选择有效的开始和结束日期', 'bad');
        return;
      }
      if (cfg.start > cfg.end) {
        PB.toast('开始日期不能晚于结束日期', 'bad');
        return;
      }
      var token = ++reqSeq, key = conditionKey();
      busy = true;
      fetchBtn.disabled = true;
      fetchBtn.textContent = '提取中…';
      if (latest) tableSlot.classList.add('is-loading');       // 上一次的表先留着、变淡, 弹窗不会一缩一伸; 这会儿底下的按钮都点不了
      else {
        PB.clear(tableSlot);
        tableSlot.appendChild(h('p', { class: 'note topn-loading', role: 'status' }, '正在从本地缓存提取榜单数据…'));
      }
      updateActionButtons();
      paintConditions();

      PB.source.dailyTop({
        scope: cfg.scope,
        start: cfg.start,
        end: cfg.end,
        mode: cfg.mode,
        metric: cfg.metric,
        top: cfg.top,
        onlyProfit: cfg.onlyProfit ? 1 : 0,
        minRounds: cfg.minRounds,
        maxRounds: cfg.maxRounds,
        minVolume: cfg.minVolume,
        api: cfg.api,
        role: cfg.role
      }).then(function (data) {
        if (token !== reqSeq || (dialog && !dialog.isConnected)) return;
        doneLoading();
        latest = data;
        ranKey = key;
        // 顺手把新拿到的平台昵称并入前端缓存
        (data.summary || []).forEach(function (r) {
          if (r.name && PB.names && !PB.names.has(r.address.toLowerCase())) {
            PB.names.set(r.address.toLowerCase(), r.name);
          }
        });
        view.dayFilter = '';
        var sortKey = data.meta && data.meta.mode === 'daily' && data.meta.days > 1 ? 'appearances' : 'totalRangePnl';
        view.sumSort = { key: sortKey, dir: (sortKey === 'totalRangePnl' && cfg.metric === 'loss') ? 'asc' : 'desc' };
        if (!view.tagEdited) view.customTag = defaultNoteTag(data.meta);
        // 默认自动勾选符合当前二次筛选的前 10 个(或者全部≤20个)地址, 方便一键导入
        var vis = visibleSummary();
        view.selected = new Set();
        var autoCap = Math.min(vis.length, cfg.top <= 20 ? vis.length : 20);
        for (var i = 0; i < autoCap; i++) view.selected.add(vis[i].address.toLowerCase());
        paintResults();
        tableSlot.scrollTop = 0;
        if (fold && vis.length) { foldConditions(true); body.scrollTop = 0; } else paintConditions();
      }, function (err) {
        if (token !== reqSeq || (dialog && !dialog.isConnected)) return;
        doneLoading();
        latest = null;
        ranKey = '';
        foldConditions(false);
        PB.clear(statusSlot);
        PB.clear(tabSlot);
        PB.clear(importBar);
        PB.clear(tableSlot);
        tableSlot.appendChild(ui.empty('提取失败', (err && err.message) || String(err)));
        updateActionButtons();
      });
    }

    function doneLoading() {
      busy = false;
      fetchBtn.disabled = false;
      fetchBtn.textContent = '提取预览';
      tableSlot.classList.remove('is-loading');
    }

    copyBtn.addEventListener('click', function () {
      var picked = selectedRows();
      if (!picked.length) return;
      PB.copy(picked.map(function (r) { return r.address; }).join('\n'), '已复制 ' + picked.length + ' 个钱包地址');
    });
    exportDailyBtn.addEventListener('click', function () {
      if (latest) exportDailyCsv(latest);
    });
    exportSumBtn.addEventListener('click', function () {
      if (!latest) return;
      var extras = [];
      if (view.minAppear > 1) extras.push('上榜 ≥ ' + view.minAppear + ' 天');
      if (view.onlyPosRange) extras.push('仅区间总盈利 > 0');
      if (view.onlyPosExTop3 && hasExTop3()) extras.push('剔除最赚3轮仍盈利');
      if (view.hideWatched) extras.push('隐藏已在观察列表');
      exportSummaryCsv(latest, visibleSummary(), extras.join('; '));
    });
    importBtn.addEventListener('click', function () { importSelected(false); });
    compareBtn.addEventListener('click', function () { importSelected(true); });

    dialog = ui.modal('榜单 Top N 批量提取 · 导入与按日导出', body,
      [copyBtn, exportSumBtn, exportDailyBtn, compareBtn, closeBtn, importBtn], 'table');
    // 标题和底下的按钮一直看得见, 只有中间的表滚(手机上这个弹窗占满整屏, 中间一起滚); 以前弹窗比屏幕高, 按钮要先往下滑才看得到
    dialog.classList.add('topn-modal');
    dialog.parentNode.classList.add('topn-back');
    foldConditions(true);

    activeWatchRefresh = function () {
      if (!dialog || !dialog.isConnected) { activeWatchRefresh = null; return; }
      if (latest) paintResults();
    };

    runQuery();
    return dialog;
  };
})();
