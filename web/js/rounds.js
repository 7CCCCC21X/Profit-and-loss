// 轮次复盘: 一天的轮次地图(每一轮涨还是跌), 以及单独一轮里谁赚谁亏。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  function sideName(win) { return win === 0 ? 'Up' : win === 1 ? 'Down' : win === 2 ? '平局' : '未结算'; }
  function sideResult(win) { return win === 2 || win == null ? sideName(win) : sideName(win) + ' 赢'; }
  function btc(value) { return value == null ? '–' : fmt.num(value, 2); }
  function span(start, offset, interval) { return fmt.clock(start, offset) + '–' + fmt.clock(start + interval, offset); }
  function change(round) {
    var D = PB.D;
    return round[D.startPrice] != null && round[D.endPrice] != null ? round[D.endPrice] - round[D.startPrice] : null;
  }
  // 涨跌占开盘价的多少
  function moveRatio(round) { return calc.moveRatio(round[PB.D.startPrice], round[PB.D.endPrice]); }
  function changeNode(delta) {
    if (delta == null) return h('span', { class: 'muted' }, '–');
    return h('span', { class: 'num ' + ui.tone(delta) }, (delta > 0 ? '+' : '') + fmt.num(delta, 2));
  }
  // 涨跌, 微差按百分比算的时候后面跟着写占开盘价的百分之几(对得上阈值)
  function moveNode(round, tightCfg) {
    var node = changeNode(change(round)), ratio = tightCfg && tightCfg.unit === 'pct' ? moveRatio(round) : null;
    return ratio == null ? node : h('span', { class: 'nowrap' }, node, ' ', h('small', { class: 'muted num' }, fmt.tinyPct(ratio, true)));
  }
  // 价格走势的每一格: 第 0 格是开盘前, 后面把一轮均分成 10 格
  function bucketLabel(index, interval) {
    if (index === 0) return '开盘前';
    var step = interval / 10;
    function clock(seconds) {
      seconds = Math.round(seconds);
      if (seconds >= 3600) return Math.floor(seconds / 3600) + ':' + PB.pad(Math.floor((seconds % 3600) / 60)) + ':' + PB.pad(seconds % 60);
      return Math.floor(seconds / 60) + ':' + PB.pad(seconds % 60);
    }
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
  // 地图上"标出连续"的几种: 不标 / 最长的连涨和连跌 / 连续 N 轮以上的。选了哪种记在浏览器里
  var RUN_MODES = [
    { value: 'none', label: '不标', title: '不标出连续, 每一格都是原色' },
    { value: 'longest', label: '最长', title: '标出这一天最长的连涨和最长的连跌' },
    { value: '3', label: '≥3', title: '标出连续 3 轮以上的' },
    { value: '4', label: '≥4', title: '标出连续 4 轮以上的' },
    { value: '5', label: '≥5', title: '标出连续 5 轮以上的' },
    { value: '6', label: '≥6', title: '标出连续 6 轮以上的' }
  ];
  function savedRuns() {
    var saved = PB.store.get('round-runs', 'longest');
    return RUN_MODES.some(function (mode) { return mode.value === saved; }) ? saved : 'longest';
  }
  // "每小时成交额"看一天还是最近几天(每个钟点平均每天多少, 再加一张日期 × 钟点的热力图)。选了哪种记在浏览器里
  var HOUR_SPANS = [
    { value: 1, label: '当天', title: '只看所选的这一天' },
    { value: 7, label: '近 7 天', title: '最近 7 天里, 每个钟点平均每天的成交额' },
    { value: 14, label: '近 14 天', title: '最近 14 天里, 每个钟点平均每天的成交额' },
    { value: 30, label: '近 30 天', title: '最近 30 天里, 每个钟点平均每天的成交额' }
  ];
  function savedHourDays() {
    var saved = Number(PB.store.get('hour-days', 1));
    return HOUR_SPANS.some(function (option) { return option.value === saved; }) ? saved : 1;
  }
  // hour: 下面的轮次表只看哪个钟点(null 是全部); wantHour: 点热力图的一格换到别的日子时, 到了那一天只看哪个钟点
  // 一天的轮次看哪种: 走势图(BTC 每一轮一根) 或 地图(一行一个小时)。记在本机, 默认走势图
  var VIEWS = [
    { value: 'trend', label: '走势图', title: '每一轮一根: 从开盘价到收盘价, 蓝色 Up 赢、橙色 Down 赢、灰色平局' },
    { value: 'map', label: '地图', title: '一行一个小时, 一格一轮, 右边是这个小时涨、跌、平局各几轮' }
  ];
  function savedView() { return PB.store.get('round-view', 'trend') === 'map' ? 'map' : 'trend'; }
  var mapState = { selected: null, date: null, sort: 'start', dir: 'desc', page: 1, size: 50, runs: savedRuns(), view: savedView(),
    hourDays: savedHourDays(), hour: null, wantHour: null, result: 'all', hourSort: 'hour', hourDir: 'asc', hourOpen: null };
  mapState.pickMode = false;
  mapState.tightOnly = false;
  var WAIT_TEXT = { gone: '这一轮没有开出来', late: '已经结束, 还没结算或还没拉到', now: '正在进行', later: '还没开始' };
  var INTER_MAX_ROUNDS = 24;

  // 微差/窄幅轮次重点标注(|收盘价 - 开盘价| <= 阈值)。阈值按价差算, 或者按百分比算(占开盘价的百分之几), 两种各记各的:
  // 用哪一种是看盘的习惯, 各个市场一起换; 开关、阈值、算不算平局按市场分开记(关闭时不丢失阈值)
  function tightScale(day) {
    var D = PB.D, sample = null;
    if (day && Array.isArray(day.rounds)) {
      for (var i = 0; i < day.rounds.length; i++) {
        var sp = day.rounds[i][D.startPrice];
        if (sp != null && isFinite(sp) && sp > 0) { sample = sp; break; }
      }
    }
    var ser = String((PB.meta && PB.meta.series) || '').toLowerCase();
    if (ser.indexOf('btc') === 0 || (sample != null && sample >= 10000)) return { def: 5, presets: [2, 5, 10, 20, 50], step: 1 };
    if (ser.indexOf('eth') === 0 || (sample != null && sample >= 1000)) return { def: 2, presets: [0.5, 1, 2, 5, 10], step: 0.5 };
    if (ser.indexOf('bnb') === 0 || ser.indexOf('sol') === 0 || (sample != null && sample >= 100)) return { def: 0.5, presets: [0.1, 0.2, 0.5, 1, 2], step: 0.1 };
    if (sample != null && sample > 0) return { def: 0.1, presets: [0.02, 0.05, 0.1, 0.2, 0.5], step: 0.01 };
    return { def: 5, presets: [2, 5, 10, 20, 50], step: 1 };
  }
  function tightStoreKey() { return 'round-tight:' + String((PB.meta && PB.meta.series) || 'default'); }
  // 阈值按价差('abs')还是按百分比('pct')
  function tightUnit() { return PB.store.get('round-tight-unit', 'abs') === 'pct' ? 'pct' : 'abs'; }
  function positive(value) { value = Number(value); return isFinite(value) && value > 0 ? value : null; }
  // 这一天最近一轮的开盘价(价差和百分比互相换算用); 一轮都没有价格的是 null
  function lastOpen(day) {
    var rounds = (day && day.rounds) || [], at = PB.D.startPrice;
    for (var i = rounds.length - 1; i >= 0; i--) if (rounds[i][at] > 0) return rounds[i][at];
    return null;
  }
  // limit 是价差的阈值, pct 是百分比的(0.01 就是 0.01%); 现在用哪一个看 unit
  function tightKey(unit) { return unit === 'pct' ? 'pct' : 'limit'; }
  function savedTightCfg(day) {
    var raw = PB.store.get(tightStoreKey(), null);
    var out = { on: true, unit: tightUnit(), limit: tightScale(day).def, pct: calc.GAP_PCT, ties: true };
    if (raw && typeof raw === 'object') {
      out.on = raw.on !== false;
      out.limit = positive(raw.limit) || out.limit;
      out.pct = positive(raw.pct) || out.pct;
      out.ties = raw.ties !== false;
    } else if (raw !== null && raw !== undefined && raw !== '' && isFinite(Number(raw))) {
      // 兼容旧版只存单一数字(0 代表关闭)的本地配置
      out.on = Number(raw) > 0;
      out.limit = positive(raw) || out.limit;
    }
    return out;
  }
  function saveTightCfg(day, patch) {
    patch = patch || {};
    var cur = savedTightCfg(day), raw = PB.store.get(tightStoreKey(), null), own = raw && typeof raw === 'object' ? raw : { limit: raw };
    // 自己设过的门槛(旧版只存一个数); 没设过是 null —— 只开关一下时不把默认门槛写死: 设置里打开时手上没有当天的价格,
    // 默认值是按 BTC 算的 5, 写进去以后黄金、个股这些市场几乎每一轮都成了"微差"
    var next = {
      on: typeof patch.on === 'boolean' ? patch.on : cur.on,
      limit: positive(patch.limit != null ? patch.limit : own.limit),
      pct: positive(patch.pct != null ? patch.pct : own.pct),
      ties: typeof patch.ties === 'boolean' ? patch.ties : cur.ties
    };
    // 第一次换成百分比, 而价差的阈值是自己设过的: 换算过去接着用(留两位有效数字), 不然标出来的轮次一下子差很多。
    // 反过来不换算: 换回价差要还是原来看到的那个数, 没设过的就是默认的
    if (patch.unit === 'pct' && next.pct == null) {
      var same = calc.gapSwap(next.limit, 'abs', lastOpen(day));
      if (same) next.pct = Number(same.toPrecision(2));
    }
    if (patch.unit) PB.store.set('round-tight-unit', patch.unit);
    PB.store.set(tightStoreKey(), next);
    return savedTightCfg(day);
  }
  function tightLabel(limit) {
    if (!(limit > 0)) return '关闭';
    if (limit >= 1 && Math.abs(limit - Math.round(limit)) < 1e-9) return String(Math.round(limit));
    var digits = limit < 0.1 ? 3 : limit < 1 ? 2 : 1;
    return fmt.num(limit, digits).replace(/\.?0+$/, '');
  }
  function pctLabel(limit) { return (limit >= 1e-6 ? limit.toFixed(6).replace(/\.?0+$/, '') : String(limit)) + '%'; }
  // 现在用的那个阈值, 和它怎么写: 价差 "5", 百分比 "0.01%"
  function tightLimit(cfg) { return cfg[tightKey(cfg.unit)]; }
  function tightText(cfg) { return cfg.unit === 'pct' ? pctLabel(cfg.pct) : tightLabel(cfg.limit); }
  // 阈值是什么意思, 换成另一种大约是多少(按最近一轮的开盘价): 写在小框的输入框下面
  function tightRule(limit, unit, price) {
    var other = calc.gapSwap(limit, unit, price), about = other == null ? null : Number(other.toPrecision(3));
    return unit === 'pct' ? '收盘和开盘相差不超过开盘价的 ' + pctLabel(limit) + (about == null ? '' : '，约 ' + about)
      : '收盘和开盘相差不超过 ' + limit + (about == null ? '' : '，约为开盘价的 ' + pctLabel(about));
  }
  // 一轮的涨跌照阈值的算法写(好对着阈值看): 带正负的, 和不带正负的(按百分比时把差多少钱也写上)
  function moveText(round, unit) {
    var delta = change(round);
    return unit === 'pct' ? fmt.tinyPct(moveRatio(round), true) : (delta > 0 ? '+' : '') + fmt.num(delta, 2);
  }
  function gapText(round, unit) {
    var usd = fmt.num(Math.abs(change(round)), 2);
    return unit === 'pct' ? fmt.tinyPct(Math.abs(moveRatio(round))) + '（' + usd + '）' : usd;
  }
  function tightActiveLimit(cfg) { return cfg && cfg.on ? positive(tightLimit(cfg)) || 0 : 0; }
  function tightIncludeTies(cfg) { return cfg.ties !== false; }
  function isTightRound(round, cfg) {
    var D = PB.D, lim = tightActiveLimit(cfg);
    if (!(lim > 0) || !round) return false;
    if (!tightIncludeTies(cfg) && round[D.win] === 2) return false;
    return calc.gapWithin(calc.gapOf(round[D.startPrice], round[D.endPrice], cfg.unit), lim);
  }
  function tightSummary(day, cfg) {
    var D = PB.D, list = [], starts = [], nonTie = 0;
    if (tightActiveLimit(cfg) > 0 && day && Array.isArray(day.rounds)) {
      day.rounds.forEach(function (r) {
        if (!isTightRound(r, cfg)) return;
        list.push({ round: r, start: r[D.start], delta: change(r), gap: calc.gapOf(r[D.startPrice], r[D.endPrice], cfg.unit), win: r[D.win] });
        starts.push(r[D.start]);
        if (r[D.win] !== 2) nonTie++;
      });
    }
    // 差得最少的在前, 一样的先列最近的
    var tightest = list.slice().sort(function (a, b) { return a.gap - b.gap || b.start - a.start; });
    return {
      on: tightActiveLimit(cfg) > 0, unit: cfg.unit, label: tightText(cfg), ties: tightIncludeTies(cfg), list: list, starts: starts, tightest: tightest,
      tightestStarts: tightest.slice(0, INTER_MAX_ROUNDS).map(function (item) { return item.start; }), count: list.length, nonTie: nonTie,
      minText: tightest.length ? '±' + (cfg.unit === 'pct' ? fmt.tinyPct(tightest[0].gap / 100) : fmt.num(tightest[0].gap, 2)) : null
    };
  }
  // 供全站「设置」面板同步读取和一键开关当前市场的微差重点轮标注
  PB.tightRounds = {
    get: function (day) { return savedTightCfg(day); },
    save: function (patch, day) { return saveTightCfg(day, patch); },
    label: tightText
  };

  function dayStats(day) {
    var D = PB.D, out = { up: 0, down: 0, tie: 0, ties: [], maxTieRun: 0, volume: 0, accounts: 0, first: null, last: null, pre: calc.preSum(day.rounds) };
    var prevTie = null, tieRun = 0;
    day.rounds.forEach(function (round) {
      var win = round[D.win], start = round[D.start];
      if (win === 0) { out.up++; prevTie = null; tieRun = 0; }
      else if (win === 1) { out.down++; prevTie = null; tieRun = 0; }
      else {
        out.tie++;
        out.ties.push(start);
        tieRun = prevTie != null && start === prevTie + day.interval ? tieRun + 1 : 1;
        prevTie = start;
        if (tieRun > out.maxTieRun) out.maxTieRun = tieRun;
      }
      out.volume += round[D.volume] || 0;
      out.accounts += round[D.accounts] || 0;
      if (round[D.startPrice] != null && out.first == null) out.first = round[D.startPrice];
      if (round[D.endPrice] != null) out.last = round[D.endPrice];
    });
    return out;
  }

  // 一段连续的时间: 第一轮开始到最后一轮结束
  function runSpan(run, day) { return fmt.clock(run.from, day.utcOffset) + '–' + fmt.clock(run.to + day.interval, day.utcOffset); }
  // 这一轮在它那一段连续里是第几轮(一段只有 1 轮的不说)
  function runText(run, start, interval) {
    if (!run || run.length < 2) return null;
    return '连' + (run.win === 0 ? '涨' : '跌') + ' ' + run.length + ' 轮的第 ' + ((start - run.from) / interval + 1) + ' 轮';
  }
  // 一段连续的累计涨跌点数(第一轮开盘价到最后一轮收盘价)
  function runMove(run, day) {
    if (!run || !day || !day.roundIndex) return null;
    var D = PB.D, first = day.roundIndex.get(run.from), last = day.roundIndex.get(run.to);
    if (!first || !last || first[D.startPrice] == null || last[D.endPrice] == null) return null;
    return last[D.endPrice] - first[D.startPrice];
  }
  function runMoveText(delta) {
    if (delta == null || !isFinite(delta)) return null;
    var abs = Math.abs(delta);
    var digits = abs >= 100 ? 1 : 2;
    return (delta > 0 ? '+' : '') + fmt.num(delta, digits);
  }
  // 统计一天内 >=3 / >=4 / >=5 / >=6 连涨跌段数分布
  function runDist(runs) {
    var out = {};
    [3, 4, 5, 6].forEach(function (k) { out[k] = { up: 0, down: 0, total: 0 }; });
    (runs && runs.list || []).forEach(function (run) {
      [3, 4, 5, 6].forEach(function (k) {
        if (run.length >= k) {
          out[k].total++;
          if (run.win === 0) out[k].up++; else out[k].down++;
        }
      });
    });
    return out;
  }

  // "最长连续": 蓝/橙双色胶囊按钮, 点一下就在图上(走势图或地图)定位那一段
  function streakKpi(runs, onRun) {
    var clickable = false;
    function part(win) {
      var length = win === 0 ? runs.longest.up : runs.longest.down, dir = win === 0 ? 'up' : 'down';
      var arrow = win === 0 ? '▲' : '▼', word = win === 0 ? '涨' : '跌';
      if (length < 2) {
        return h('span', { class: 'streak-kpi-pill muted-pill ' + dir }, arrow + ' ' + word + ' ' + length);
      }
      clickable = true;
      var button = h('button', {
        type: 'button',
        class: 'streak-kpi-pill ' + dir,
        title: '在图上定位最长的连' + word + '(' + length + ' 轮)'
      }, h('span', { class: 'arrow', 'aria-hidden': 'true' }, arrow), ' ' + word + ' ' + length);
      button.addEventListener('click', function () { onRun(win); });
      return button;
    }
    var dist = runDist(runs);
    var noteText = dist[4].total > 0
      ? '≥4连 ' + dist[4].total + ' 段 (涨' + dist[4].up + ' · 跌' + dist[4].down + ')'
      : dist[3].total > 0
        ? '≥3连 ' + dist[3].total + ' 段 (涨' + dist[3].up + ' · 跌' + dist[3].down + ')'
        : (clickable ? '点胶囊在图上定位' : '连续同一个结果的轮数');
    var value = h('span', { class: 'streak-kpi-pair' }, part(0), part(1));
    return ui.kpi('最长连续', value, noteText, { cls: clickable ? 'kpi-streak' : null });
  }

  // "成交额合计"卡片上鼠标停着看的: 精确的数、平均每轮, 和其中开盘前成交的
  function volumeTitle(stats, count) {
    var pre = stats.pre, text = fmt.usd(stats.volume) + ' USDT, 每笔成交只算一次; 平均每轮 ' + fmt.usd(count ? stats.volume / count : null);
    if (!pre.preRounds) return text;
    return text + '。其中开盘前成交的 ' + fmt.usd(pre.pre) + ' USDT, 占 ' + fmt.pct(pre.preShare, 1) +
      (pre.preRounds < count ? '(只算了有分段成交额的 ' + fmt.int(pre.preRounds) + ' 轮)' : '') +
      ': 每一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了';
  }
  // 一轮的"其中盘前": 金额和占这一轮的多少; 没有分段成交额的是 null
  function preText(round) {
    var pre = calc.preOf(round), volume = PB.D ? round[PB.D.volume] : 0;
    return pre == null ? null : fmt.usd(pre) + (volume > 0 ? '(' + fmt.pct(pre / volume, 1) + ')' : '');
  }
  function drawDayKpis(day, stats, runs, onRun, onTie, tightInfo, onTight) {
    var count = day.rounds.length, decided = stats.up + stats.down;
    var move = stats.first != null && stats.last != null ? stats.last - stats.first : null;
    var outcomeValue;
    if (stats.tie > 0) {
      var tiePart = onTie
        ? h('button', { type: 'button', class: 'jump tie-jump', title: '只看这 ' + fmt.int(stats.tie) + ' 轮平局, 并定位到最近一轮平局' }, '平 ' + fmt.int(stats.tie))
        : h('small', null, '平 ' + fmt.int(stats.tie));
      if (onTie) tiePart.addEventListener('click', onTie);
      outcomeValue = h('span', null, stats.up + ' : ' + stats.down + ' · ', tiePart);
    } else {
      outcomeValue = stats.up + ' : ' + stats.down;
    }
    var tieNote = 'Up 占 ' + fmt.pct(decided ? stats.up / decided : null, 0) + ' · ' +
      (stats.tie ? (stats.maxTieRun >= 2 ? '平 ' + fmt.pct(count ? stats.tie / count : null, 1) + ' · 连平 ' + stats.maxTieRun
        : '平局占 ' + fmt.pct(count ? stats.tie / count : null, 1)) : '平局 0 轮');
    var tightKpi = null;
    if (tightInfo && tightInfo.on) {
      var tLbl = tightInfo.label;
      var noTieTag = tightInfo.ties === false ? '（不含平局）' : '';
      var tightVal = tightInfo.count > 0 && onTight
        ? h('button', {
          type: 'button', class: 'jump tight-jump',
          title: '筛选 |涨跌| ≤ ' + tLbl + noTieTag + ' 的这 ' + fmt.int(tightInfo.count) + ' 轮并定位到最接近平局的一轮'
        }, fmt.int(tightInfo.count) + ' 轮')
        : h('span', { class: tightInfo.count > 0 ? 'tight-num' : 'muted' }, fmt.int(tightInfo.count) + ' 轮');
      if (tightInfo.count > 0 && onTight) tightVal.addEventListener('click', onTight);
      var tightNote = tightInfo.count > 0
        ? '最小 ' + tightInfo.minText + ' · 占 ' + fmt.pct(count ? tightInfo.count / count : null, 1) + (tightInfo.ties === false ? ' · 不含平局' : '')
        : '暂无 |涨跌| ≤ ' + tLbl + ' 轮次' + noTieTag;
      tightKpi = ui.kpi('微差轮 (≤' + tLbl + ')', tightVal, tightNote, {
        cls: tightInfo.count > 0 ? 'kpi-tight' : null,
        title: '开盘价与收盘价之差绝对值 ≤ ' + (tightInfo.unit === 'pct' ? '开盘价的 ' : '') + tLbl + noTieTag + ' 的高敏感微差轮次，适合重点排查尾盘拉砸与疑似操控钱包'
      });
    }
    return h('div', { class: 'kpis' + (tightKpi ? ' kpis-7' : '') },
      ui.kpi('已结算', fmt.int(count) + ' / ' + fmt.int(day.slots), day.complete ? (day.rolling ? '近 ' + (day.hours || 24) + ' 小时收齐了' : '这一天收齐了') : '还在进行或没拉完'),
      ui.kpi('Up : Down · 平局', outcomeValue, tieNote, {
        cls: stats.tie ? 'kpi-tie' : null,
        title: 'Up 赢 ' + fmt.int(stats.up) + ' 轮 · Down 赢 ' + fmt.int(stats.down) + ' 轮 · 平局 ' + fmt.int(stats.tie) + ' 轮' +
          (stats.tie ? '(点击"平 ' + fmt.int(stats.tie) + '"筛选查看全部平局轮次)' : '')
      }),
      tightKpi,
      streakKpi(runs, onRun),
      ui.kpi(PB.marketSymbol() + (day.rolling ? ' 近 ' + (day.hours || 24) + 'H' : ' 这一天'), move == null ? '–' : (move > 0 ? '+' : '') + fmt.num(move, 2), stats.first == null ? '' : btc(stats.first) + ' → ' + btc(stats.last),
        { tone: move == null ? '' : ui.tone(move), title: '第一轮的开盘价到最后一轮的收盘价' }),
      ui.kpi('成交额合计', fmt.compact(stats.volume), stats.pre.preRounds ? '盘前 ' + fmt.compact(stats.pre.pre) + ' · 占 ' + fmt.pct(stats.pre.preShare, 1)
        : '平均每轮 ' + fmt.compact(count ? stats.volume / count : null), { title: volumeTitle(stats, count) }),
      ui.kpi('平均每轮地址数', count ? fmt.int(stats.accounts / count) : '–', '每一轮有多少个地址参与'));
  }

  function roundHint(day, round, mine, run, tightCfg) {
    var D = PB.D, delta = change(round), rows = [
      { label: '结果', value: sideName(round[D.win]) },
      { label: PB.marketSymbol(), value: btc(round[D.startPrice]) + ' → ' + btc(round[D.endPrice]) + (delta == null ? '' : ' (' + moveText(round) +
        (tightCfg && tightCfg.unit === 'pct' ? ', ' + moveText(round, 'pct') : '') + ')') },
      { label: '成交额', value: fmt.usd(round[D.volume]) },
      preText(round) ? { label: '其中盘前', value: preText(round) } : null,
      { label: '地址数', value: fmt.int(round[D.accounts]) }
    ].filter(Boolean);
    if (isTightRound(round, tightCfg)) {
      rows.splice(2, 0, {
        label: '微差提示',
        value: '|涨跌| ' + gapText(round, tightCfg.unit) + ' ≤ ' + tightText(tightCfg) + '（重点排查操控）',
        tone: 'loss'
      });
    }
    var streak = runText(run, round[D.start], day.interval);
    if (streak) rows.splice(1, 0, { label: '连续', value: streak });
    if (mine) rows.push({ label: '这个地址', value: fmt.signed(mine.pnl), tone: ui.tone(mine.pnl) });
    return { head: span(round[D.start], day.utcOffset, day.interval), rows: rows };
  }

  // 一天的轮次地图: 一行一个小时, 右边是这个小时涨、跌(有平局时连平局一起)各几轮。
  // 返回 { node, cells(开始时间 -> 格子), states(有哪几种没结果的格子), mark(mode)(标出连续, 返回标出的那几段), tick()(更新没结果的格子) }
  function drawMap(day, mine, runs, onSelect, stats, tightCfg) {
    var D = PB.D, interval = day.interval, hasTie = !!(stats && stats.tie > 0);
    var perHour = 3600 % interval === 0 ? 3600 / interval : 12, map = h('div', { class: 'daymap' + (hasTie ? ' has-tie' : ''), role: 'grid', 'aria-label': '轮次地图' });
    map.style.setProperty('--per-hour', String(perHour));
    map.appendChild(h('span'));
    for (var column = 0; column < perHour; column++) map.appendChild(h('span', { class: 'head' }, ':' + PB.pad(Math.round(column * interval / 60) % 60)));
    map.appendChild(h('span', { class: 'head sum', title: hasTie ? '这一个小时里涨、跌、平局各几轮' : '这一个小时里涨了几轮、跌了几轮' }, hasTie ? '涨 · 跌 · 平' : '涨 · 跌'));
    var cells = new Map(), missing = new Set(day.missing || []), waits = [], states = {}, row = null, labels = [];
    function waiting(start) {
      if (missing.has(start)) return 'gone';
      var now = PB.now();
      return start + interval <= now ? 'late' : start <= now ? 'now' : 'later';
    }
    function showWait(item) {
      var state = waiting(item.start);
      states[state] = true;
      if (state === 'now') item.cell.style.setProperty('--done', Math.round(PB.clamp((PB.now() - item.start) / interval, 0, 1) * 100) + '%');
      if (state === item.state) return;
      if (item.state) item.cell.classList.remove(item.state);
      item.state = state;
      item.cell.classList.add(state);
      item.cell.title = span(item.start, day.utcOffset, interval) + ' · ' + WAIT_TEXT[state];
    }
    function endRow() {
      if (!row) return;
      var decided = row.up + row.down, words = '涨 ' + row.up + ' 轮 · 跌 ' + row.down + ' 轮' + (row.tie ? ' · 平局 ' + row.tie + ' 轮' : '');
      map.appendChild(decided || row.tie ? h('span', { class: 'sum', title: fmt.clock(row.from, day.utcOffset) + ' 起的一个小时: ' + words, 'aria-label': words },
        h('i', { class: 'bg-up' }), String(row.up), h('i', { class: 'bg-down' }), String(row.down),
        hasTie ? h('i', { class: 'bg-neutral' }) : null,
        hasTie ? h('span', { class: row.tie ? 'tie-num' : 'muted' }, String(row.tie)) : null) : h('span', { class: 'sum' }));
    }
    var gridFirst = day.first, gridSlots = day.slots;
    if (day.rolling && interval > 0 && 3600 % interval === 0) {
      var mod = ((day.first + day.utcOffset) % 3600 + 3600) % 3600;
      gridFirst = day.first - mod;
      gridSlots = Math.ceil((day.end - gridFirst) / interval);
      if (gridSlots % perHour !== 0) gridSlots += perHour - (gridSlots % perHour);
    }
    for (var index = 0; index < gridSlots; index++) {
      var start = gridFirst + index * interval, round = day.roundIndex.get(start);
      if (index % perHour === 0) {
        endRow();
        row = { up: 0, down: 0, tie: 0, from: start };
        var label = h('span', { class: 'hour' }, fmt.clock(start, day.utcOffset).slice(0, 2));
        labels.push({ hour: calc.hourOf(start, day.utcOffset), node: label });
        map.appendChild(label);
      }
      var cell;
      if (day.rolling && (start < day.first || start >= day.end)) {
        cell = h('span', { class: 'cell wait gone', title: '不在滚动近 24 小时窗口内' });
      } else if (round) {
        var win = round[D.win], own = mine ? mine.get(start) : null, run = runs.of.get(start) || null;
        var tight = isTightRound(round, tightCfg);
        if (win === 0) row.up++; else if (win === 1) row.down++; else row.tie++;
        var said = runText(run, start, interval);
        var tightSaid = tight ? ', 微差 ' + moveText(round, tightCfg.unit) : '';
        cell = h('button', { type: 'button', tabindex: '-1', class: 'cell ' + (win === 0 ? 'up' : win === 1 ? 'down' : 'tie') + (tight ? ' is-tight' : ''),
          'aria-label': span(start, day.utcOffset, interval) + ' ' + sideName(win) + (said ? ', ' + said : '') + tightSaid },
          own ? h('span', { class: 'mark' + (own.pnl < 0 ? ' neg' : '') }) : null,
          tight ? h('span', { class: 'tight-dot', 'aria-hidden': 'true' }) : null);
        (function (roundRow, ownRecord, runOf, node) {
          PB.hint(node, function () { return roundHint(day, roundRow, ownRecord, runOf, tightCfg); });
          node.addEventListener('click', function () { roam(node); onSelect(roundRow[D.start]); });
          node.addEventListener('dblclick', function () { PB.go('/round/' + roundRow[D.start]); });
        })(round, own, run, cell);
      } else {
        cell = h('span', { class: 'cell wait' });
        var item = { start: start, cell: cell, state: null };
        showWait(item);
        waits.push(item);
      }
      cells.set(start, cell);
      map.appendChild(cell);
    }
    endRow();
    // 键盘: 整张地图只占一个 Tab 位(一天两三百个格子不用一个个 Tab 过去), 方向键在格子间走:
    // 左右是前一轮、后一轮, 上下是前一小时、后一小时, Home / End 到这一天的第一轮、最后一轮; 回车选中
    var slots = [];
    for (var at = 0; at < gridSlots; at++) {
      var slot = cells.get(gridFirst + at * interval);
      slots.push(slot && slot.tagName === 'BUTTON' ? slot : null);
    }
    var buttons = slots.filter(Boolean);
    function roam(node) { buttons.forEach(function (other) { other.setAttribute('tabindex', other === node ? '0' : '-1'); }); }
    if (buttons.length) roam(buttons[0]);
    map.addEventListener('keydown', function (event) {
      var index = slots.indexOf(document.activeElement), move = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -perHour, ArrowDown: perHour }[event.key];
      if (index < 0 || (move == null && event.key !== 'Home' && event.key !== 'End')) return;
      event.preventDefault();      // 方向键归这张图: 不会变成"换日期"、也不滚页面
      var next = null;
      if (event.key === 'Home') next = buttons[0];
      else if (event.key === 'End') next = buttons[buttons.length - 1];
      else {
        for (var at = index + move; at >= 0 && at < slots.length; at += move) if (slots[at]) { next = slots[at]; break; }   // 跳过还没结算的
      }
      if (!next) return;
      roam(next);
      next.focus();
    });
    var cellRun = new Map(), activeRun = null, hoverRunObj = null;
    function setRunCellsClass(run, cls, flag) {
      if (!run) return;
      for (var at = run.from; at <= run.to; at += interval) {
        var c = cells.get(at);
        if (c) c.classList.toggle(cls, flag);
      }
    }
    function mark(mode) {
      // 段太碎(见 calc.quietRuns): 格子里不写几轮、别的格子也不淡下去, 标出来的格子只描一道边
      var chosen = calc.markedRuns(runs, mode), on = new Set(), quiet = calc.quietRuns(runs, mode, chosen);
      Array.prototype.slice.call(map.querySelectorAll('.run-len')).forEach(function (node) { node.remove(); });
      cellRun.clear();
      setRunCellsClass(activeRun, 'run-active', false);
      setRunCellsClass(hoverRunObj, 'run-hover', false);
      activeRun = null;
      hoverRunObj = null;
      chosen.forEach(function (run) {
        for (var at = run.from; at <= run.to; at += interval) { on.add(at); cellRun.set(at, run); }
        var first = cells.get(run.from);
        if (first && !quiet) first.appendChild(h('span', { class: 'run-len', 'aria-hidden': 'true' }, String(run.length)));
      });
      map.classList.toggle('focus', chosen.length > 0 && !quiet);
      map.classList.toggle('quiet', quiet);
      cells.forEach(function (cell, start) { cell.classList.toggle('on', on.has(start)); });
      // 同行相连融合胶囊 + 跨小时续接标记(非 quiet 时让连涨跌呈现平滑连续条带)
      cells.forEach(function (cell, start) {
        cell.classList.remove('run-join-l', 'run-join-r', 'run-wrap-in', 'run-wrap-out', 'run-head');
        if (quiet || !on.has(start)) return;
        var run = cellRun.get(start);
        if (!run) return;
        var slotIdx = Math.round((start - gridFirst) / interval);
        var col = ((slotIdx % perHour) + perHour) % perHour;
        var hasPrev = start > run.from && on.has(start - interval);
        var hasNext = start < run.to && on.has(start + interval);
        if (start === run.from) cell.classList.add('run-head');
        if (hasPrev) cell.classList.add(col === 0 ? 'run-wrap-in' : 'run-join-l');
        if (hasNext) cell.classList.add(col === perHour - 1 ? 'run-wrap-out' : 'run-join-r');
      });
      if (chosenCellStart != null && !quiet) {
        activeRun = cellRun.get(chosenCellStart) || null;
        setRunCellsClass(activeRun, 'run-active', true);
      }
      return chosen;
    }
    // 下面的轮次表只看某个钟点时, 地图上那一行的钟点加粗
    function pickHour(hour) { labels.forEach(function (item) { item.node.classList.toggle('picked', item.hour === hour); }); }
    // 外面选中了某一轮: 那一格标出来, 同时点亮它所在的整段连涨跌条带; Tab 回到地图时停在那一格
    var chosen = null, chosenCellStart = null;
    function pick(start) {
      if (chosen) chosen.classList.remove('sel');
      setRunCellsClass(activeRun, 'run-active', false);
      chosenCellStart = start;
      var node = cells.get(start);
      chosen = node || null;
      activeRun = map.classList.contains('quiet') ? null : (cellRun.get(start) || null);
      setRunCellsClass(activeRun, 'run-active', true);
      if (!node) return;
      node.classList.add('sel');
      if (node.tagName === 'BUTTON') roam(node);
    }
    function hoverRun(run) {
      if (hoverRunObj === run) return;
      setRunCellsClass(hoverRunObj, 'run-hover', false);
      hoverRunObj = run || null;
      setRunCellsClass(hoverRunObj, 'run-hover', true);
    }
    var hoverCellNode = null;
    function hoverSlot(start) {
      var next = start != null ? (cells.get(start) || null) : null;
      if (hoverCellNode === next) return;
      if (hoverCellNode) hoverCellNode.classList.remove('is-hover');
      hoverCellNode = next;
      if (hoverCellNode) hoverCellNode.classList.add('is-hover');
    }
    // 让那一格看得见, 键盘焦点也放过去(比如点了"最长连涨"那一段)
    function reveal(start) {
      var node = cells.get(start);
      if (!node) return;
      node.scrollIntoView({ block: 'nearest' });
      node.focus({ preventScroll: true });
    }
    return { node: map, kind: 'map', cells: cells, states: states, mark: mark, pickHour: pickHour, pick: pick, hoverRun: hoverRun, hoverSlot: hoverSlot, reveal: reveal, tick: function () { waits.forEach(showWait); } };
  }

  // 走势图: BTC 每一轮一根(开盘价到收盘价), 按结果上色; 标出来的连续垫底色、写着几轮, 别的淡下去; 选中的一轮一条竖线;
  // 只看某个钟点时那一个小时垫浅底色; 标记了地址的话, 下面一条是它每一轮的盈亏。没有价格的轮次(或还没结果的)空着。
  // 整张图只占一个 Tab 位: 左右键前后一轮, 上下键前后一小时, Home / End 第一轮、最后一轮, 回车打开那一轮。
  // 和地图一样返回 { node, kind, states, pick(start), reveal(start), mark(mode), pickHour(hour), tick() }; 一轮价格都没有时 empty 为 true
  function drawTrend(day, mine, runs, onSelect, tightCfg) {
    var D = PB.D, interval = day.interval, perHour = 3600 % interval === 0 ? 3600 / interval : 12;
    var items = [], starts = [], priced = 0;
    for (var index = 0; index < day.slots; index++) {
      var start = day.first + index * interval, round = day.roundIndex.get(start);
      starts.push(round ? start : null);
      if (round && round[D.startPrice] != null && round[D.endPrice] != null) {
        items.push({
          open: round[D.startPrice], close: round[D.endPrice],
          cls: round[D.win] === 0 ? 'up' : round[D.win] === 1 ? 'down' : 'tie',
          tight: isTightRound(round, tightCfg) && round[D.win] !== 2
        });
        priced++;
      } else items.push(null);
    }
    var missing = new Set(day.missing || []);
    function slotOf(start) { return Math.round((start - day.first) / interval); }
    function nowAt() { var now = PB.now(); return now >= day.first && now < day.end ? (now - day.first) / interval : null; }
    var options = {
      slots: day.slots, first: day.first, interval: interval, offset: day.utcOffset, items: items, bands: [], shade: null, selected: null, now: nowAt(),
      height: 260, label: day.date + ' 的 ' + PB.marketSymbol() + ' 走势: 每一轮一根, 从开盘价到收盘价',
      lane: mine ? { label: '它的盈亏', values: starts.map(function (start) { var own = start != null ? mine.get(start) : null; return own ? own.pnl : null; }) } : null,
      hint: function (at) {
        var start = day.first + at * interval, round = day.roundIndex.get(start);
        if (round) return roundHint(day, round, mine ? mine.get(start) : null, runs.of.get(start) || null, tightCfg);
        var now = PB.now(), state = missing.has(start) ? 'gone' : start + interval <= now ? 'late' : start <= now ? 'now' : 'later';
        return { head: span(start, day.utcOffset, interval), rows: [{ label: WAIT_TEXT[state], value: '' }] };
      },
      onPick: function (at) { if (starts[at] != null) { onSelect(starts[at]); node.focus({ preventScroll: true }); } },
      onOpen: function (at) { if (starts[at] != null) PB.go('/round/' + starts[at]); }
    };
    var node = h('div', { class: 'trend-chart', tabindex: '0', role: 'group', 'aria-roledescription': '走势图',
      'aria-label': day.date + ' 的 ' + PB.marketSymbol() + ' 走势, 每一轮一根。左右键换一轮, 上下键换一小时, 回车打开这一轮' });
    var view = { node: node, kind: 'trend', states: {}, empty: !priced };
    if (!priced) {
      view.pick = view.reveal = view.pickHour = view.tick = view.hoverRun = view.hoverSlot = function () {};
      view.mark = function () { return []; };
      return view;
    }
    PB.charts.candles(node, options);
    function redraw() { PB.charts.redraw(node); }
    // 键盘换到哪一轮: 提示框跟过去(写着这一轮的结果、BTC、成交额)
    function showTip() {
      if (options.selected == null || !node.slotPoint) return;
      var info = options.hint(options.selected), point = node.slotPoint(options.selected);
      PB.tip.show(point.x, point.y - 8, info.head, info.rows);
    }
    var filled = starts.filter(function (start) { return start != null; });
    node.addEventListener('keydown', function (event) {
      var current = options.selected == null ? -1 : options.selected, move = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -perHour, ArrowDown: perHour }[event.key], next = null;
      if (event.key === 'Enter' && current >= 0 && starts[current] != null) { event.preventDefault(); PB.go('/round/' + starts[current]); return; }
      if (move == null && event.key !== 'Home' && event.key !== 'End') return;
      event.preventDefault();      // 方向键归这张图: 不会变成"换日期"、也不滚页面
      if (event.key === 'Home') next = filled[0];
      else if (event.key === 'End') next = filled[filled.length - 1];
      else {
        for (var at = (current < 0 ? (move > 0 ? -1 : day.slots) : current) + move; at >= 0 && at < day.slots; at += move) if (starts[at] != null) { next = starts[at]; break; }   // 跳过还没结果的
        if (next == null && Math.abs(move) > 1) {       // 往上下跳一小时出了这一天: 停在第一轮 / 最后一轮
          next = move > 0 ? filled[filled.length - 1] : filled[0];
        }
      }
      if (next == null) return;
      onSelect(next);
      showTip();
    });
    // Tab 进来时把选中那一轮的提示框打开; 用鼠标或手指点进来的不用(点的那一根马上就选中了, 提示框跟着鼠标)
    var pointerAt = 0;
    function pointed() { pointerAt = Date.now(); }
    node.addEventListener('pointerdown', pointed);
    node.addEventListener('pointerup', pointed);
    node.addEventListener('focus', function () { if (Date.now() - pointerAt > 600) showTip(); });
    node.addEventListener('blur', function () { PB.tip.hide(); });
    view.pick = function (start) {
      var at = start == null || !day.roundIndex.has(start) ? null : slotOf(start);
      if (node.selectSlot) node.selectSlot(at); else options.selected = at;      // 还没画出来: 画的时候按这个
    };
    view.hoverRun = function (run) {
      if (node.hoverBand) node.hoverBand(run ? slotOf(run.from) : null, run ? slotOf(run.to) : null);
    };
    view.hoverSlot = function (start) {
      if (node.hoverSlot) node.hoverSlot(start != null && day.roundIndex.has(start) ? slotOf(start) : null);
    };
    view.reveal = function () { node.scrollIntoView({ block: 'nearest' }); node.focus({ preventScroll: true }); };
    view.mark = function (mode) {
      // 段太碎(见 calc.quietRuns): 只垫淡淡的底色, 不写"涨 2"这样的角标, 别的轮次也不淡下去
      var chosen = calc.markedRuns(runs, mode), quiet = calc.quietRuns(runs, mode, chosen);
      options.bands = chosen.map(function (run) {
        return { from: slotOf(run.from), to: slotOf(run.to), cls: run.win === 0 ? 'up' : 'down', label: quiet ? null : (run.win === 0 ? '涨 ' : '跌 ') + run.length, faint: quiet };
      });
      redraw();
      return chosen;
    };
    view.pickHour = function (hour) {
      var segs = [];
      if (hour != null) {
        for (var at = 0; at < day.slots; at++) {
          if (calc.hourOf(day.first + at * interval, day.utcOffset) === hour) {
            if (segs.length && segs[segs.length - 1].to === at - 1) segs[segs.length - 1].to = at;
            else segs.push({ from: at, to: at });
          }
        }
      }
      options.shade = segs.length ? segs : null;
      redraw();
    };
    view.tick = function () { if (node.moveNow) node.moveNow(nowAt()); else options.now = nowAt(); };
    return view;
  }

  // 走势图/地图下方的连涨跌总览条: 彩色胶囊芯片(方向色 + 连数 + 时段 + 累计涨跌点数) + 分布快切
  function drawRunNote(node, day, runs, mode, chosen, onPick, kind, opts) {
    PB.clear(node);
    node._syncActive = null;
    if (mode === 'none') return;
    opts = opts || {};
    var chipPairs = [];
    function isLongest(run) {
      return run.length >= 2 && run.length === (run.win === 0 ? runs.longest.up : runs.longest.down);
    }
    function makeChip(run) {
      var isUp = run.win === 0, dir = isUp ? 'up' : 'down', mv = runMove(run, day), mvTxt = runMoveText(mv);
      var longest = isLongest(run);
      var btn = h('button', {
        type: 'button',
        class: 'streak-chip ' + dir + (longest ? ' is-longest' : ''),
        title: (isUp ? '连涨 ' : '连跌 ') + run.length + ' 轮 · ' + runSpan(run, day) + (mvTxt ? ' · ' + PB.marketSymbol() + ' ' + mvTxt : '') + '（点击在图上定位）'
      },
        h('span', { class: 'sc-badge num' }, (isUp ? '▲ ' : '▼ ') + run.length),
        h('span', { class: 'sc-span num' }, runSpan(run, day)),
        mvTxt ? h('span', { class: 'sc-delta num' }, mvTxt) : null
      );
      btn.addEventListener('click', function () { onPick(run); });
      if (opts.onHover) {
        btn.addEventListener('pointerenter', function () { opts.onHover(run); });
        btn.addEventListener('pointerleave', function () { opts.onHover(null); });
        btn.addEventListener('focus', function () { opts.onHover(run); });
        btn.addEventListener('blur', function () { opts.onHover(null); });
      }
      chipPairs.push({ run: run, node: btn });
      return btn;
    }
    function syncActive(start) {
      chipPairs.forEach(function (item) {
        item.node.classList.toggle('is-active', start != null && start >= item.run.from && start <= item.run.to);
      });
    }
    node._syncActive = syncActive;

    // 顶部一行: 当前标出汇总(涨/跌段数) + 全天 ≥3/≥4/≥5/≥6 分布快切胶囊
    var dist = runDist(runs);
    var upCnt = chosen.filter(function (r) { return r.win === 0; }).length;
    var downCnt = chosen.length - upCnt;
    var titleText = mode === 'longest'
      ? '最长连涨 ' + runs.longest.up + ' · 最长连跌 ' + runs.longest.down
      : '连续 ' + mode + ' 轮以上';
    var headLeft = h('div', { class: 'streak-head-left' },
      h('span', { class: 'streak-head-title' }, titleText),
      chosen.length
        ? h('span', { class: 'streak-count-pills num' },
            upCnt ? h('span', { class: 'sc-cnt up' }, '▲ 涨 ' + upCnt + ' 段') : null,
            downCnt ? h('span', { class: 'sc-cnt down' }, '▼ 跌 ' + downCnt + ' 段') : null)
        : h('span', { class: 'muted' }, '暂无符合区段')
    );
    var distBar = h('div', { class: 'streak-dist', 'aria-label': '连涨跌长度分布' });
    [3, 4, 5, 6].forEach(function (k) {
      var d = dist[k], active = String(mode) === String(k);
      var pill = h('button', {
        type: 'button',
        class: 'streak-dist-btn num' + (active ? ' is-active' : '') + (d.total === 0 ? ' is-zero' : ''),
        title: '全天连涨跌 ≥' + k + ' 轮共 ' + d.total + ' 段（涨 ' + d.up + ' · 跌 ' + d.down + '）· 点击切换标出'
      }, '≥' + k + '连 ', h('b', null, String(d.total)));
      if (opts.onMode) pill.addEventListener('click', function () { opts.onMode(String(k)); });
      distBar.appendChild(pill);
    });

    // 段太碎: 先写一共几段, 彩色胶囊区段收起来("展开"再列出来)
    if (calc.quietRuns(runs, mode, chosen)) {
      var list = h('div', { class: 'streak-chips run-list hidden' }, chosen.map(makeChip));
      var more = h('button', { type: 'button', class: 'btn small streak-more-btn', 'aria-expanded': 'false' }, '展开 ' + chosen.length + ' 段');
      more.addEventListener('click', function () {
        var open = list.classList.toggle('hidden') === false;
        more.textContent = open ? '收起' : '展开 ' + chosen.length + ' 段';
        more.setAttribute('aria-expanded', String(open));
      });
      headLeft.appendChild(more);
      headLeft.appendChild(h('span', { class: 'muted streak-quiet-hint' }, kind === 'trend' ? '段太碎, 图上仅垫淡底色' : '段太碎, 格子仅描边'));
      node.appendChild(h('div', { class: 'streak-strip' }, h('div', { class: 'streak-strip-head' }, headLeft, distBar), list));
      syncActive(opts.selected);
      return;
    }

    var bodyEl = null;
    if (chosen.length > 0 && chosen.length <= 16) {
      bodyEl = h('div', { class: 'streak-chips' }, chosen.map(makeChip));
    } else if (chosen.length > 16) {
      var shownChips = h('div', { class: 'streak-chips' }, chosen.slice(0, 12).map(makeChip));
      var restChips = h('div', { class: 'streak-chips hidden' }, chosen.slice(12).map(makeChip));
      var expandBtn = h('button', { type: 'button', class: 'btn small streak-more-btn', 'aria-expanded': 'false' }, '展开其余 ' + (chosen.length - 12) + ' 段');
      expandBtn.addEventListener('click', function () {
        var open = restChips.classList.toggle('hidden') === false;
        expandBtn.textContent = open ? '收起' : '展开其余 ' + (chosen.length - 12) + ' 段';
        expandBtn.setAttribute('aria-expanded', String(open));
      });
      headLeft.appendChild(expandBtn);
      bodyEl = h('div', { class: 'streak-chips-wrap' }, shownChips, restChips);
    }
    node.appendChild(h('div', { class: 'streak-strip' }, h('div', { class: 'streak-strip-head' }, headLeft, distBar), bodyEl));
    syncActive(opts.selected);
  }

  // 微差重点轮快捷条: 集中展示当天 |涨跌| <= 阈值 的高敏感轮次(悬停预览、单击定位、双击进单轮、一键交集查操控钱包)
  function drawTightNote(node, day, tightInfo, onPick, onAnalyze, selectedStart, onHover) {
    PB.clear(node);
    node._syncActive = null;
    if (!tightInfo || !tightInfo.on || !tightInfo.count) return;
    var chipPairs = [];
    function makeChip(item) {
      var dir = item.win === 0 ? 'up' : item.win === 1 ? 'down' : 'tie';
      var arrow = item.win === 0 ? '▲' : item.win === 1 ? '▼' : '＝';
      var dTxt = moveText(item.round, tightInfo.unit), both = moveText(item.round) + (tightInfo.unit === 'pct' ? '（' + dTxt + '）' : '');
      var clk = day.rolling ? fmt.dateTime(item.start, day.utcOffset) : fmt.clock(item.start, day.utcOffset);
      var btn = h('button', {
        type: 'button',
        class: 'tight-chip ' + dir + (item.start === selectedStart ? ' is-active' : ''),
        title: span(item.start, day.utcOffset, day.interval) + ' · ' + sideResult(item.win) + ' · 涨跌 ' + both + '（单击在图上定位，双击打开这一轮查钱包）'
      },
        h('span', { class: 'tc-clock num' }, clk),
        h('span', { class: 'tc-delta num' }, arrow + ' ' + dTxt));
      btn.addEventListener('click', function () { if (onPick) onPick(item.start); });
      btn.addEventListener('dblclick', function () { PB.go('/round/' + item.start); });
      if (onHover) {
        btn.addEventListener('pointerenter', function () { onHover(item.start); });
        btn.addEventListener('pointerleave', function () { onHover(null); });
        btn.addEventListener('focus', function () { onHover(item.start); });
        btn.addEventListener('blur', function () { onHover(null); });
      }
      chipPairs.push({ start: item.start, node: btn });
      return btn;
    }
    function syncActive(start) {
      chipPairs.forEach(function (pair) { pair.node.classList.toggle('is-active', pair.start === start); });
    }
    node._syncActive = syncActive;
    var noTieNote = tightInfo.ties === false ? ' · 不含平局' : '';
    var headLeft = h('div', { class: 'tight-head-left' },
      h('span', { class: 'tight-head-title' }, '微差重点轮（|涨跌| ≤ ' + tightInfo.label + '）'),
      h('span', { class: 'tight-count-pill num' }, fmt.int(tightInfo.count) + ' 轮'),
      h('span', { class: 'muted small' }, '最小 ' + tightInfo.minText + noTieNote + ' · 单击定位 / 双击查单轮'));
    var headRight = h('div', { class: 'tight-head-right' });
    if (tightInfo.count >= 2 && onAnalyze) {
      var capped = tightInfo.count > INTER_MAX_ROUNDS;
      var interLabel = capped ? '查最紧 ' + INTER_MAX_ROUNDS + ' 轮交集赢家 →' : '查这 ' + fmt.int(tightInfo.count) + ' 轮交集赢家 →';
      var interBtn = h('button', {
        type: 'button', class: 'btn small tight-inter-btn',
        title: capped
          ? '当天命中 ' + fmt.int(tightInfo.count) + ' 轮，自动选取 |涨跌| 最小的 ' + INTER_MAX_ROUNDS + ' 轮做交集分析，揪出微差局反复获利钱包'
          : '把当天这 ' + fmt.int(tightInfo.count) + ' 轮微差险胜轮一起做交集分析，快速揪出在微差局里反复赢钱的疑似操控钱包'
      }, interLabel);
      interBtn.addEventListener('click', onAnalyze);
      headRight.appendChild(interBtn);
    }
    var ordered = tightInfo.tightest, bodyEl;
    if (ordered.length <= 12) {
      bodyEl = h('div', { class: 'tight-chips' }, ordered.map(makeChip));
    } else {
      var topChips = h('div', { class: 'tight-chips' }, ordered.slice(0, 10).map(makeChip));
      var restChips = h('div', { class: 'tight-chips hidden' }, ordered.slice(10).map(makeChip));
      var moreBtn = h('button', { type: 'button', class: 'btn small', 'aria-expanded': 'false' }, '展开其余 ' + (ordered.length - 10) + ' 轮');
      moreBtn.addEventListener('click', function () {
        var open = restChips.classList.toggle('hidden') === false;
        moreBtn.textContent = open ? '收起' : '展开其余 ' + (ordered.length - 10) + ' 轮';
        moreBtn.setAttribute('aria-expanded', String(open));
      });
      headRight.insertBefore(moreBtn, headRight.firstChild);
      bodyEl = h('div', { class: 'tight-chips-wrap' }, topChips, restChips);
    }
    node.appendChild(h('div', { class: 'tight-strip' }, h('div', { class: 'tight-strip-head' }, headLeft, headRight), bodyEl));
    syncActive(selectedStart);
  }

  // 微差标注拆分控件(工具栏一键开关 + 阈值与选项浮层, 关闭不丢自定义阈值)。
  // 浮层里选阈值按价差还是按百分比算: 点了马上换, 图上、表里的数字跟着换; 两种阈值各记各的, 换回来还是原来那个
  function tightControl(day, getCfg, onChange) {
    var scale = tightScale(day);
    var track = h('span', { class: 'tight-sw-track', 'aria-hidden': 'true' }, h('i'));
    var swBtn = h('button', {
      type: 'button', class: 'tight-sw-btn', role: 'switch', 'aria-checked': 'true',
      title: '一键开启或关闭微差轮重点标注（关闭不会清除已设阈值）'
    }, track, h('span', { class: 'tight-sw-lbl' }, '微差'));
    var cfgTxt = h('span', { class: 'tight-btn-txt num' });
    var cfgBtn = h('button', { type: 'button', class: 'tight-cfg-btn', 'aria-label': '设置微差重点轮阈值与选项' }, cfgTxt, ' ▾');
    var split = h('span', { class: 'tight-split' });
    function syncBtn() {
      var cfg = getCfg();
      split.classList.toggle('is-on', cfg.on);
      swBtn.classList.toggle('is-on', cfg.on);
      swBtn.setAttribute('aria-checked', cfg.on ? 'true' : 'false');
      cfgBtn.classList.toggle('is-on', cfg.on);
      cfgBtn.title = '自定义微差轮 |涨跌| 阈值（按价差或按百分比）与平局选项（默认 ' +
        (cfg.unit === 'pct' ? '≤ ' + pctLabel(calc.GAP_PCT) : PB.marketSymbol() + ' ≤ ' + tightLabel(scale.def)) + '）';
      cfgTxt.textContent = '≤' + tightText(cfg);
    }
    swBtn.addEventListener('click', function () {
      var cur = getCfg();
      var next = saveTightCfg(day, { on: !cur.on });
      onChange(next);
      syncBtn();
      swBtn.focus({ preventScroll: true });
    });
    var popWrap = ui.popover(cfgBtn, function (panel, close) {
      panel.classList.add('rounds-pop', 'tight-pop');
      var cur = getCfg(), price = lastOpen(day), total = day.rounds.length, pillBtns = [];
      var swBox = h('input', { type: 'checkbox' }), tiesBox = h('input', { type: 'checkbox' });
      var unitSeg = ui.seg([
        { value: 'abs', label: '价差', title: '收盘价和开盘价差多少钱，比如 ≤5' },
        { value: 'pct', label: '百分比', title: '差的钱占开盘价的百分之几，比如 ≤0.01%。价格涨了很多、换了别的市场，都能用同一个阈值' }
      ], cur.unit, function (unit) { commitPatch({ unit: unit }, false); }, '阈值按价差还是按百分比算');
      var input = h('input', { class: 'input num rounds-in', type: 'number', inputmode: 'decimal', min: 0 });
      var sign = h('span', { class: 'rounds-sep', 'aria-hidden': 'true' }, '%');
      var rule = h('p', { class: 'rounds-hint tight-rule muted' });
      var errEl = h('p', { class: 'tight-pop-err hidden', role: 'alert' }, '');
      var countSpan = h('span', { class: 'rounds-count muted' });
      var pillHead = h('h3'), pills = h('div', { class: 'rounds-pills' });
      function showErr(msg) {
        errEl.textContent = msg || '';
        errEl.classList.toggle('hidden', !msg);
      }
      function patchOf(limit) {
        var patch = { on: true };
        patch[tightKey(cur.unit)] = limit;
        return patch;
      }
      // 输入框里的数(还没点应用)是什么意思、会命中几轮
      function preview() {
        var lim = positive(input.value);
        rule.textContent = lim ? tightRule(lim, cur.unit, price) : '';
        if (!lim) { countSpan.textContent = '请输入大于 0 的数字'; return; }
        var hit = tightSummary(day, Object.assign({ unit: cur.unit, ties: tiesBox.checked }, patchOf(lim))).count;
        countSpan.textContent = swBox.checked
          ? ('当前命中 ' + fmt.int(hit) + ' / ' + fmt.int(total) + ' 轮 · ' + fmt.part(total ? hit / total : null, 1))
          : ('当前已关闭（开启后命中 ' + fmt.int(hit) + ' 轮）');
      }
      function syncPills() {
        pillBtns.forEach(function (pair) {
          pair.btn.setAttribute('aria-pressed', cur.on && Math.abs(tightLimit(cur) - pair.val) < 1e-9 ? 'true' : 'false');
        });
      }
      // 照现在的设置写整个小框: 开关、平局、按什么算、阈值; 快捷档位只在换了算法时重画
      function show(next, redo) {
        cur = next;
        var pct = cur.unit === 'pct';
        swBox.checked = cur.on;
        tiesBox.checked = cur.ties;
        input.value = String(tightLimit(cur));
        if (redo) {
          input.step = String(pct ? 0.001 : scale.step);
          input.placeholder = '例如 ' + (pct ? calc.GAP_PCT : scale.def);
          input.setAttribute('aria-label', pct ? '自定义微差阈值，占开盘价的百分之几' : '自定义微差阈值，收盘价和开盘价差多少');
          sign.classList.toggle('hidden', !pct);
          pillHead.textContent = pct ? '快捷阈值（占开盘价）' : PB.marketSymbol() + ' 快捷阈值';
          PB.clear(pills);
          pillBtns = (pct ? calc.GAP_PCTS : scale.presets).map(function (val) {
            var btn = h('button', { type: 'button', class: 'rounds-pill' }, '≤' + (pct ? pctLabel(val) : tightLabel(val)));
            btn.addEventListener('click', function () { commitPatch(patchOf(val), true); });
            pills.appendChild(btn);
            return { val: val, btn: btn };
          });
        }
        syncPills();
        preview();
      }
      function commitPatch(patch, shouldClose) {
        showErr('');
        var next = saveTightCfg(day, patch);
        onChange(next);
        syncBtn();
        show(next, !!patch.unit);
        if (shouldClose) close(); else ui.repositionPopover();
      }
      swBox.addEventListener('change', function () {
        commitPatch({ on: swBox.checked }, false);
      });
      tiesBox.addEventListener('change', function () {
        commitPatch({ ties: tiesBox.checked }, false);
      });
      function submitInput() {
        var num = positive(input.value);
        if (!num) {
          showErr('请输入大于 0 的数字（如需关闭请点上方开关）');
          input.focus();
          return;
        }
        commitPatch(patchOf(num), true);
      }
      input.addEventListener('input', function () {
        showErr('');
        preview();
      });
      input.addEventListener('keydown', function (ev) {
        if (ev.key === 'Enter') { ev.preventDefault(); submitInput(); }
      });
      var applyBtn = h('button', { type: 'button', class: 'btn primary small' }, '应用');
      applyBtn.addEventListener('click', submitInput);
      panel.appendChild(h('label', { class: 'tight-pop-sw' }, swBox, h('span', null, '启用微差重点标注（' + PB.marketSymbol() + '）')));
      panel.appendChild(h('label', { class: 'tight-pop-opt' }, tiesBox, h('span', null, '包含平局（涨跌 = 0.00）')));
      panel.appendChild(h('div', { class: 'tight-unit-row' }, h('h3', null, '自定义阈值'), unitSeg));
      panel.appendChild(h('div', { class: 'rounds-inputs' }, input, sign, applyBtn));
      panel.appendChild(rule);
      panel.appendChild(errEl);
      panel.appendChild(pillHead);
      panel.appendChild(pills);
      panel.appendChild(h('div', { class: 'rounds-foot' }, countSpan, h('span', { class: 'spacer' }),
        h('span', { class: 'muted small' }, '按当前市场记住')));
      show(cur, true);
    });
    split.appendChild(swBtn);
    split.appendChild(popWrap);
    syncBtn();
    return { node: split, sync: syncBtn };
  }

  function drawSelected(panel, day, start, mine, runs, onSelect, tightCfg) {
    var D = PB.D, round = day.roundIndex.get(start);
    PB.clear(panel);
    if (!round) { panel.appendChild(ui.empty('点一轮看它的详情', '蓝色是 Up, 橙色是 Down, 灰色是平局。双击直接打开那一轮的全部地址。')); return; }
    var delta = change(round), own = mine ? mine.get(start) : null, chart = h('div');
    var run = runs && runs.of ? runs.of.get(start) : null;
    var tight = isTightRound(round, tightCfg);
    pathChart(chart, round[D.path], day.interval, 150);
    function who(label, address, pnl) {
      return address ? h('div', { class: 'rp-leader-row' },
        h('span', { class: 'rp-leader-lbl muted' }, label),
        h('div', { class: 'rp-leader-addr' }, ui.address(address, { star: false })),
        h('div', { class: 'rp-leader-pnl' }, ui.pnl(pnl))) : null;
    }
    var headRight = h('div', { class: 'round-head-badges' }, ui.side(round[D.win], sideResult(round[D.win])));
    if (tight) {
      headRight.insertBefore(h('span', {
        class: 'round-tight-badge num',
        title: '这一轮开收盘价差仅 ' + gapText(round, tightCfg.unit) + '，在阈值 ' + tightText(tightCfg) + ' 以内，属于高敏感微差轮，建议重点排查尾盘拉砸与同集群操控钱包'
      }, '⚡ 微差 ' + moveText(round, tightCfg.unit) + ' (≤' + tightText(tightCfg) + ')'), headRight.firstChild);
    }
    if (run && run.length >= 2) {
      var pos = Math.round((start - run.from) / day.interval) + 1;
      var mvTxt = runMoveText(runMove(run, day));
      headRight.insertBefore(h('span', {
        class: 'round-streak-badge ' + (run.win === 0 ? 'up' : 'down'),
        title: '这一轮处于 ' + runSpan(run, day) + ' 的' + (run.win === 0 ? '连涨' : '连跌') + '区段'
      }, (run.win === 0 ? '▲ 连涨 ' : '▼ 连跌 ') + run.length + ' 轮 · 第 ' + pos + '/' + run.length + (mvTxt ? ' · ' + mvTxt : '')), headRight.firstChild);
    }
    panel.classList.toggle('is-tight-panel', tight);
    panel.appendChild(h('div', { class: 'card-head' },
      h('h2', null, span(start, day.utcOffset, day.interval)), headRight));
    var info = h('div', { class: 'round-info' });
    var pathBox = h('div', { class: 'round-path' },
      h('div', { class: 'note' }, 'Up 的成交均价(开盘前 + 每 ' + PB.spanText(day.interval / 10) + '一格)'), chart);
    var body = h('div', { class: 'round-body' }, info, pathBox);
    // 所选轮次位于连涨/连跌区段内时, 展示可一键切换的连续圆点轨
    if (run && run.length >= 2) {
      var beads = h('div', { class: 'streak-beads ' + (run.win === 0 ? 'up' : 'down'), 'aria-label': '连涨跌区段内各轮快捷切换' });
      beads.appendChild(h('span', { class: 'muted small' }, '本段 ' + runSpan(run, day)));
      var dots = h('span', { class: 'streak-beads-track' });
      for (var at = run.from, step = 1; at <= run.to; at += day.interval, step++) {
        var active = at === start;
        var bBtn = h('button', {
          type: 'button',
          class: 'streak-bead' + (active ? ' is-cur' : ''),
          title: '第 ' + step + '/' + run.length + ' 轮 · ' + span(at, day.utcOffset, day.interval)
        }, String(step));
        if (onSelect && !active) {
          (function (tStart) { bBtn.addEventListener('click', function () { onSelect(tStart); }); })(at);
        }
        dots.appendChild(bBtn);
      }
      beads.appendChild(dots);
      var interBtn = h('button', {
        type: 'button',
        class: 'btn small streak-inter-btn',
        title: '统计在这连续 ' + run.length + ' 轮里连续盈利的地址，并识别拐点反买赢家'
      }, '本段交集赢家 →');
      interBtn.addEventListener('click', function () {
        var starts = [];
        for (var st = run.from; st <= run.to; st += day.interval) starts.push(st);
        var nextSt = run.to + day.interval, nextRound = day.roundIndex.get(nextSt);
        var extra = null;
        if (nextRound && nextRound[D.win] !== run.win && nextRound[D.win] !== 2) {
          extra = { reversalStart: nextSt, reversalWin: nextRound[D.win] };
        }
        openIntersectionModal(day, starts, (run.win === 0 ? '连涨 ' : '连跌 ') + run.length + ' 轮交集赢家 · ' + runSpan(run, day), extra);
      });
      beads.appendChild(interBtn);
      info.appendChild(beads);
    }
    var preVal = preText(round);
    var metrics = h('div', { class: 'rp-metrics' },
      h('div', { class: 'rp-stat' },
        h('span', { class: 'rp-lbl' }, PB.marketSymbol() + ' 涨跌'),
        h('div', { class: 'rp-val num' }, moveNode(round, tightCfg)),
        h('div', { class: 'rp-sub num' }, btc(round[D.startPrice]) + ' → ' + btc(round[D.endPrice]))),
      h('div', { class: 'rp-stat' },
        h('span', { class: 'rp-lbl' }, '成交额'),
        h('div', { class: 'rp-val num' }, fmt.usd(round[D.volume])),
        h('div', { class: 'rp-sub num' }, preVal ? '盘前 ' + preVal : '本轮总成交')),
      h('div', { class: 'rp-stat' },
        h('span', { class: 'rp-lbl' }, '地址 · 笔数'),
        h('div', { class: 'rp-val num' }, fmt.int(round[D.accounts]) + ' 人'),
        h('div', { class: 'rp-sub num' }, fmt.int(round[D.events]) + ' 笔成交')),
      h('div', { class: 'rp-stat rp-stat-lean' },
        h('span', { class: 'rp-lbl' }, '买入偏向'),
        h('div', { class: 'rp-lean' }, ui.leanBar(round[D.buyA], round[D.buyB]))));
    info.appendChild(metrics);
    if (own) {
      info.appendChild(h('div', { class: 'rp-own addr-row' },
        h('span', { class: 'muted' }, '标记的地址'), ui.pnl(own.pnl),
        h('span', { class: 'muted' }, own.side == null ? '' : '净买 ' + sideName(own.side) + (own.sidePrice ? ' @' + fmt.price(own.sidePrice) : ''))));
    }
    var best = round[D.bestPnl] > 0 ? who('最赚', round[D.best], round[D.bestPnl]) : null;
    var worst = round[D.worstPnl] < 0 ? who('最亏', round[D.worst], round[D.worstPnl]) : null;
    if (best || worst) info.appendChild(h('div', { class: 'rp-leaders' }, best, worst));
    panel.appendChild(body);
    panel.appendChild(h('div', { class: 'rp-foot' },
      PB.link('/round/' + start, { class: 'btn primary' }, '看这一轮的全部地址 →')));
    PB.data.wantNames([round[D.best], round[D.worst]].filter(Boolean));
    PB.charts.flush();
  }

  // =====================================================================
  // 多轮交集赢家雷达（连涨跌段 / 任意多轮交集）
  // =====================================================================
  var pickedRounds = new Set();
  function openIntersectionModal(day, rawStarts, title, extra) {
    var D = PB.D, offset = day.utcOffset || (PB.meta.utcOffset || 0), interval = day.interval || PB.meta.interval;
    var starts = Array.from(new Set((rawStarts || []).filter(function (s) { return day.roundIndex && day.roundIndex.has(s); })))
      .sort(function (a, b) { return a - b; });
    if (!starts.length) { PB.toast('没有可分析的已结算轮次', 'bad', 0, true); return; }
    var truncated = starts.length > INTER_MAX_ROUNDS;
    if (truncated) starts = starts.slice(starts.length - INTER_MAX_ROUNDS);
    var revStart = extra && extra.reversalStart && day.roundIndex && day.roundIndex.has(extra.reversalStart) ? extra.reversalStart : null;
    var revWin = extra && extra.reversalWin != null ? extra.reversalWin : null;

    var body = h('div', { class: 'stack inter-modal' });
    var closeBtn = h('button', { class: 'btn', type: 'button' }, '关闭');
    closeBtn.addEventListener('click', ui.closeModal);
    ui.modal(title || ('多轮交集赢家（' + starts.length + ' 轮）'), body, [closeBtn], 'table');

    var fetchStarts = starts.slice();
    if (revStart != null && fetchStarts.indexOf(revStart) < 0) fetchStarts.push(revStart);
    var loaded = new Map(), failed = new Map();
    var viewState = { filter: starts.length >= 2 ? 'multi' : 'all', minPlayed: starts.length >= 2 ? 2 : 1, sort: 'wins', dir: 'desc', query: '', page: 1, size: 50 };
    var modalPicked = new Set();

    function fetchBatch(todo) {
      var done = 0;
      function paintProgress() {
        if (!body.isConnected) return;
        PB.clear(body).appendChild(h('div', { class: 'inter-loading' },
          h('p', { class: 'note', role: 'status' }, '正在读取多轮地址明细：' + done + ' / ' + todo.length + ' 轮…')));
      }
      paintProgress();
      return PB.mapLimit(todo, 4, function (st) {
        return PB.data.round(st).then(function (detail) {
          loaded.set(st, detail);
          failed.delete(st);
          done++;
          paintProgress();
        }, function (err) {
          failed.set(st, (err && err.message) || String(err));
          done++;
          paintProgress();
        });
      }).then(function () {
        if (!body.isConnected) return;
        renderResults();
      });
    }

    var rankMeta = dayRankInfo(day);

    function aggregate() {
      var map = new Map();
      starts.forEach(function (st, rIdx) {
        var detail = loaded.get(st);
        if (!detail || !Array.isArray(detail.rows)) return;
        detail.rows.forEach(function (row) {
          var addr = row[0], key = addr.toLowerCase();
          var item = calc.join([st].concat(row.slice(1)), day);
          var rec = map.get(key);
          if (!rec) {
            var dr = rankMeta.map.get(key);
            rec = {
              address: addr, key: key, played: 0, wins: 0, losses: 0, flat: 0,
              maxStreak: 0, curStreak: 0, totalPnl: 0, totalVolume: 0, makerVolume: 0,
              buyA: 0, buyB: 0, perRound: new Array(starts.length), reversal: null,
              dayRank: dr ? dr.rank : null,
              dayPnl: dr ? dr.pnl : null,
              dayRounds: dr ? dr.rounds : null,
              dayTotal: rankMeta.total
            };
            map.set(key, rec);
          }
          rec.played++;
          if (item.pnl > 0) { rec.wins++; rec.curStreak++; if (rec.curStreak > rec.maxStreak) rec.maxStreak = rec.curStreak; }
          else {
            if (item.pnl < 0) rec.losses++; else rec.flat++;
            rec.curStreak = 0;
          }
          rec.totalPnl += item.pnl;
          rec.totalVolume += item.volume || 0;
          rec.makerVolume += item.makerVolume || 0;
          rec.buyA += item.buyA || 0;
          rec.buyB += item.buyB || 0;
          rec.perRound[rIdx] = { start: st, pnl: item.pnl, side: item.side, volume: item.volume || 0 };
        });
      });
      var revHits = 0;
      if (revStart != null && loaded.has(revStart)) {
        var revDetail = loaded.get(revStart);
        (revDetail && revDetail.rows || []).forEach(function (row) {
          var key = row[0].toLowerCase(), rec = map.get(key);
          if (!rec) return;
          var item = calc.join([revStart].concat(row.slice(1)), day);
          if (item.pnl > 0 && (revWin == null || item.side === revWin)) {
            rec.reversal = { start: revStart, pnl: item.pnl, side: item.side };
            revHits++;
          }
        });
      }
      return { list: Array.from(map.values()), revHits: revHits };
    }

    function renderResults() {
      PB.clear(body);
      var agg = aggregate(), allWallets = agg.list, revHits = agg.revHits;
      var okCount = starts.filter(function (st) { return loaded.has(st); }).length;
      if (!okCount) {
        var retryAll = h('button', { class: 'btn primary', type: 'button' }, '重试');
        retryAll.addEventListener('click', function () { fetchBatch(fetchStarts); });
        body.appendChild(ui.empty('轮次明细读取失败', failed.values().next().value || '请稍后重试', retryAll));
        return;
      }
      var multiWinCount = allWallets.filter(function (w) { return w.wins >= 2; }).length;
      var perfectCount = allWallets.filter(function (w) { return w.played >= Math.min(2, okCount) && w.wins === w.played; }).length;
      var topWinner = allWallets.slice().sort(function (a, b) { return b.totalPnl - a.totalPnl; })[0];

      // 若 ≥2 轮盈利为空, 自动放宽到全部以免默认空白
      if (viewState.filter === 'multi' && !multiWinCount) {
        viewState.filter = 'all';
        viewState.minPlayed = 1;
      }

      var facts = h('div', { class: 'inter-facts' },
        h('span', null, '分析轮数 ', h('b', { class: 'num' }, fmt.int(okCount) + ' / ' + fmt.int(starts.length)),
          '（', fmt.clock(starts[0], offset), '–', fmt.clock(starts[starts.length - 1] + interval, offset), '）'),
        h('span', null, '参与钱包 ', h('b', { class: 'num' }, fmt.int(allWallets.length))),
        h('span', null, '≥2 轮盈利 ', h('b', { class: 'num gain' }, fmt.int(multiWinCount))),
        h('span', null, '参战全胜 ', h('b', { class: 'num gain' }, fmt.int(perfectCount))),
        topWinner && topWinner.totalPnl > 0 ? h('span', null, '区间最赚 ', h('b', { class: 'num gain' }, fmt.signed(topWinner.totalPnl))) : null,
        revHits > 0 ? h('span', null, '拐点反买命中 ', h('b', { class: 'num' }, fmt.int(revHits) + ' 人')) : null,
        truncated ? h('span', { class: 'muted' }, '（已截取最近 ' + INTER_MAX_ROUNDS + ' 轮）') : null
      );
      body.appendChild(facts);

      if (failed.size > 0) {
        var retryFailed = h('button', { class: 'btn small', type: 'button' }, '重试失败轮 (' + failed.size + ')');
        retryFailed.addEventListener('click', function () { fetchBatch(Array.from(failed.keys())); });
        body.appendChild(h('div', { class: 'banner' }, '有 ' + failed.size + ' 轮明细读取失败，以下仅统计已成功读取的 ' + okCount + ' 轮。', retryFailed));
      }

      var filterOpts = [
        { value: 'all', label: '全部 (' + fmt.int(allWallets.length) + ')' },
        { value: 'multi', label: '≥2 轮盈利 (' + fmt.int(multiWinCount) + ')' },
        { value: 'perfect', label: '全胜 (' + fmt.int(perfectCount) + ')' }
      ];
      if (revHits > 0) filterOpts.push({ value: 'reversal', label: '拐点反买 (' + fmt.int(revHits) + ')' });

      var holder = h('div', { class: 'inter-table-wrap' });
      var actionBar = h('div', { class: 'inter-actions hidden' });
      var shown = [];
      var csvBtn = h('button', { class: 'btn small', type: 'button' }, '导出 CSV');
      csvBtn.addEventListener('click', function () {
        var usd = function (v) { return v == null ? '' : (v / PB.MICRO).toFixed(6); };
        var dayPnlTitle = (day && day.rolling) ? ('近 ' + (day.hours || 24) + 'H 净盈亏') : (rankMeta.isToday ? '今日净盈亏' : '当日净盈亏');
        PB.csv('predict-intersection-' + PB.fileTag() + day.date + '-' + starts.length + 'r.csv',
          ['序号', '地址', '备注名', rankMeta.title, dayPnlTitle, '盈利轮数', '参与轮数', '最长连赢', '区间净盈亏', '区间成交额', '挂单占比', '拐点反买'],
          shown.map(function (w, idx) {
            return [idx + 1, w.address, PB.remarkOf(w.address), w.dayRank == null ? '' : w.dayRank, usd(w.dayPnl),
              w.wins, w.played, w.maxStreak, usd(w.totalPnl),
              usd(w.totalVolume), w.totalVolume ? (w.makerVolume / w.totalVolume).toFixed(4) : '', w.reversal ? usd(w.reversal.pnl) : ''];
          }),
          [['分析范围', title || ('多轮交集 ' + starts.length + ' 轮')], ['轮次', starts.map(function (s) { return fmt.clock(s, offset); }).join(', ')]]);
      });

      function paintActions() {
        PB.clear(actionBar);
        var picked = allWallets.filter(function (w) { return modalPicked.has(w.key); });
        if (!picked.length) { actionBar.classList.add('hidden'); return; }
        actionBar.classList.remove('hidden');
        var watchBtn = h('button', { class: 'btn small primary', type: 'button' }, '加入观察 (' + picked.length + ')');
        watchBtn.addEventListener('click', function () {
          var res = PB.watch.merge(picked.map(function (w) { return { address: w.address, label: '', note: '' }; }));
          if (res && res.saved) res.saved.then(function (ok) { if (ok) PB.toast('已加入观察列表：新增 ' + res.added + ' 个'); });
        });
        var copyBtn = h('button', { class: 'btn small', type: 'button' }, '复制地址');
        copyBtn.addEventListener('click', function () {
          PB.copy(picked.map(function (w) { return w.address; }).join('\n'), '已复制 ' + picked.length + ' 个钱包地址');
        });
        var pairBtn = !PB.meta.snapshot ? h('button', {
          class: 'btn small', type: 'button', disabled: picked.length !== 2,
          title: picked.length === 2 ? '跳转双钱包集群对比' : '勾选恰好 2 个钱包即可集群对比'
        }, '集群对比 →') : null;
        if (pairBtn) pairBtn.addEventListener('click', function () {
          if (picked.length !== 2) return;
          ui.closeModal();
          PB.go('/versus?mode=pair&a=' + picked[0].address + '&b=' + picked[1].address);
        });
        var clearBtn = h('button', { class: 'btn small ghost', type: 'button' }, '清空勾选');
        clearBtn.addEventListener('click', function () { modalPicked.clear(); paintTable(); });
        actionBar.appendChild(h('span', { class: 'muted small' }, '已选 ' + picked.length + ' 个：'));
        actionBar.appendChild(watchBtn);
        actionBar.appendChild(copyBtn);
        if (pairBtn) actionBar.appendChild(pairBtn);
        actionBar.appendChild(clearBtn);
      }

      var cols = [
        { key: 'pick', title: '', align: 'center', cls: 'center pick-col', cell: function (w) {
          var box = h('input', { type: 'checkbox', 'aria-label': '勾选 ' + (PB.nameOf(w.address) || fmt.short(w.address)) });
          box.checked = modalPicked.has(w.key);
          box.addEventListener('click', function (ev) {
            ev.stopPropagation();
            if (box.checked) modalPicked.add(w.key); else modalPicked.delete(w.key);
            paintActions();
          });
          return h('label', { class: 'pick-hit' }, box);
        } },
        { key: 'rank', title: '#', align: 'center', cls: 'center rank', cell: function (w, idx) { return String(idx + 1); } },
        { key: 'address', title: '钱包', align: 'left', cls: 'left', cell: function (w) {
          return h('span', { class: 'inter-addr-cell' },
            ui.address(w.address),
            w.reversal ? h('span', { class: 'chip inter-rev-tag', title: '在连涨跌结束后的下一轮（' + fmt.clock(w.reversal.start, offset) + '）顺势反买盈利 ' + fmt.signed(w.reversal.pnl) }, '拐点反买') : null);
        } }
      ];
      if (rankMeta.total > 0) {
        cols.push({
          key: 'dayRank',
          title: rankMeta.title,
          align: 'right',
          cls: 'right',
          sort: true,
          tip: '该地址在' + rankMeta.dateLabel + '净盈亏排行榜中的名次与累计净盈亏（点表头可按排名排序）',
          value: function (w) { return w.dayRank; },
          cell: function (w) { return renderDayRank(w, rankMeta); }
        });
      }
      cols.push(
        { key: 'wins', title: '盈利/参与', sort: true, value: function (w) { return w.wins * 1000 + w.played; }, cell: function (w) {
          var perfect = w.played >= 2 && w.wins === w.played;
          return h('span', { class: 'num' + (perfect ? ' gain' : '') }, fmt.int(w.wins) + ' / ' + fmt.int(w.played));
        } },
        { key: 'maxStreak', title: '连赢', sort: true, value: function (w) { return w.maxStreak; }, cell: function (w) {
          return h('span', { class: 'num' + (w.maxStreak >= 3 ? ' gain' : '') }, fmt.int(w.maxStreak));
        } },
        { key: 'totalPnl', title: '区间净盈亏', sort: true, value: function (w) { return w.totalPnl; }, cell: function (w) { return ui.pnl(w.totalPnl); } },
        { key: 'totalVolume', title: '区间成交额', sort: true, value: function (w) { return w.totalVolume; }, cell: function (w) { return fmt.usd(w.totalVolume); } },
        { key: 'maker', title: '挂单占比', sort: true, value: function (w) { return w.totalVolume ? w.makerVolume / w.totalVolume : null; }, cell: function (w) { return fmt.pct(w.totalVolume ? w.makerVolume / w.totalVolume : null, 0); } },
        { key: 'dots', title: '逐轮战绩（点圆点跳单轮）', align: 'left', cls: 'left', cell: function (w) {
          var rowDots = h('span', { class: 'inter-dots' });
          starts.forEach(function (st, idx) {
            var r = w.perRound[idx];
            var rd = day.roundIndex.get(st), resLabel = rd ? sideName(rd[D.win]) : '';
            var cls = !r ? 'skip' : r.pnl > 0 ? 'win' : r.pnl < 0 ? 'loss' : 'flat';
            var dotTip = fmt.clock(st, offset) + '（' + resLabel + '）· ' + (r ? fmt.signed(r.pnl) + ' USDT' : '未参与');
            var dot = h('button', { type: 'button', class: 'inter-dot ' + cls, title: dotTip, 'aria-label': dotTip });
            dot.addEventListener('click', function (ev) {
              ev.stopPropagation();
              ui.closeModal();
              PB.go('/round/' + st);
            });
            rowDots.appendChild(dot);
          });
          return rowDots;
        } }
      );

      function paintTable() {
        var q = viewState.query.trim().toLowerCase();
        shown = allWallets.filter(function (w) {
          if (w.played < viewState.minPlayed) return false;
          if (viewState.filter === 'multi' && w.wins < 2) return false;
          if (viewState.filter === 'perfect' && !(w.played >= Math.min(2, okCount) && w.wins === w.played)) return false;
          if (viewState.filter === 'reversal' && !w.reversal) return false;
          if (q && w.key.indexOf(q) < 0 && PB.nameText(w.address).indexOf(q) < 0) return false;
          return true;
        });
        var col = cols.filter(function (c) { return c.key === viewState.sort; })[0]
          || cols.filter(function (c) { return c.key === 'wins'; })[0]
          || cols[2];
        var sign = viewState.dir === 'asc' ? 1 : -1;
        shown.sort(function (a, b) {
          var x = col.value ? col.value(a) : null, y = col.value ? col.value(b) : null;
          if (x == null) return y == null ? 0 : 1;
          if (y == null) return -1;
          return x === y ? b.totalPnl - a.totalPnl : (x < y ? -sign : sign);
        });
        var pages = Math.max(1, Math.ceil(shown.length / viewState.size));
        if (viewState.page > pages) viewState.page = pages;
        var from = (viewState.page - 1) * viewState.size;
        var slice = shown.slice(from, from + viewState.size);
        PB.data.wantNames(slice.map(function (w) { return w.address; }));
        PB.clear(holder).appendChild(shown.length ? ui.table({
          columns: cols, rows: slice, offset: from, sort: { key: viewState.sort, dir: viewState.dir }, stickyHead: true,
          onSort: function (key) {
            if (viewState.sort === key) viewState.dir = viewState.dir === 'desc' ? 'asc' : 'desc';
            else { viewState.sort = key; viewState.dir = key === 'dayRank' ? 'asc' : 'desc'; }
            viewState.page = 1;
            paintTable();
          },
          onRow: function (w) { ui.closeModal(); PB.go('/address/' + w.address); }
        }) : ui.empty('没有符合筛选条件的钱包', '放宽筛选或最低参与轮数试试。'));
        if (shown.length > viewState.size) holder.appendChild(ui.pager(shown.length, viewState, paintTable));
        paintActions();
      }

      var minSel = null;
      var filterSeg = ui.seg(filterOpts, viewState.filter, function (val) {
        viewState.filter = val;
        if (val === 'all' && viewState.minPlayed > 1) {
          viewState.minPlayed = 1;
          if (minSel) minSel.value = '1';
        }
        viewState.page = 1;
        paintTable();
      }, '筛选交集钱包');
      var minOpts = [{ value: '1', label: '参与≥1轮' }];
      if (okCount >= 2) minOpts.push({ value: '2', label: '参与≥2轮' });
      if (okCount >= 3) minOpts.push({ value: '3', label: '参与≥3轮' });
      if (okCount >= 2) minOpts.push({ value: String(okCount), label: '全勤 (' + okCount + '轮)' });
      minSel = ui.select(minOpts, String(Math.min(viewState.minPlayed, okCount)), function (v) {
        viewState.minPlayed = Math.max(1, parseInt(v, 10) || 1);
        viewState.page = 1;
        paintTable();
      }, '最低参与轮数');
      var searchIn = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '搜地址、备注名、昵称', value: viewState.query, 'aria-label': '在交集结果里搜索' });
      searchIn.addEventListener('input', PB.debounce(function () { viewState.query = searchIn.value; viewState.page = 1; paintTable(); }, 160));

      body.appendChild(h('div', { class: 'toolbar inter-toolbar' }, filterSeg, minSel, searchIn, h('span', { class: 'spacer' }), csvBtn));
      body.appendChild(actionBar);
      body.appendChild(holder);
      paintTable();
    }

    fetchBatch(fetchStarts);
  }

  // =====================================================================
  // 每小时成交额
  // =====================================================================
  var hourSpan = ui.hourSpan;
  // 柱子上、热力图右边的金额: 58.3万、1.02亿
  function shortMoney(micro) {
    var usd = micro / PB.MICRO, size = Math.abs(usd);
    if (size >= 1e8) return fmt.num(usd / 1e8, 2) + '亿';
    if (size >= 1e4) return fmt.num(usd / 1e4, 1) + '万';
    return fmt.num(usd, 0);
  }
  var HEAT_EMPTY = { pending: '还在算', error: '这一天的数据读不出来', absent: '快照里没有这一天', empty: '这一天还没有已结算的轮次' };

  // 一个钟点的提示: 看一天的是这一天的数; 看近几天的是平均每天(只算收齐了的日子), 再加上合计
  function hourRows(view, sum, multi, perHour) {
    if (!sum.seen) return [{ label: '这个钟点', value: '还没有已结算的轮次' }];
    var rows = [];
    // 其中开盘前成交的: 金额(看近几天的是平均每天)和占多少
    var pre = view.hasPre ? { label: '其中盘前', value: fmt.usd(sum.preValue) + (sum.value > 0 ? '(' + fmt.pct(sum.preValue / sum.value, 1) + ')' : '') } : null;
    if (multi) {
      rows.push({ label: '平均每天', value: fmt.usd(sum.value) + ' USDT' });
      if (pre) rows.push(pre);
      rows.push({ label: '按几天算', value: sum.days ? sum.days + ' 天' + (sum.seen > sum.days ? '(还没结算完的 ' + (sum.seen - sum.days) + ' 天不算)' : '') : '还没有结算完的, 按已结算的算' });
      rows.push({ label: '合计', value: fmt.usd(sum.volume) });
    } else {
      rows.push({ label: '成交额', value: fmt.usd(sum.volume) + ' USDT' });
      if (pre) rows.push(pre);
      if (sum.partial) rows.push({ label: '已结算', value: sum.rounds + ' / ' + perHour + ' 轮(还没结算完)' });
      else if (view.total) rows.push({ label: '占这一天', value: fmt.pct(sum.volume / view.total) });
    }
    if (view.mean && !sum.partial) rows.push({ label: '比平均', value: fmt.signedPct(sum.value / view.mean - 1, 0) });
    rows.push({ label: '平均每轮', value: fmt.usd(sum.volume / sum.rounds) });
    rows.push({ label: '平均每轮地址', value: fmt.int(sum.accounts / sum.rounds) });
    rows.push({ label: '结果', value: 'Up ' + sum.up + ' · Down ' + sum.down + ' · 平局 ' + (sum.tie || 0) });
    return rows;
  }

  // 上面一行: 最热闹的三个钟点、最冷清的一个(点钟点, 下面的表只看那个小时)、平均, 看近几天的再加上日期和合计
  function hourFacts(view, multi, dates, onPick, retry) {
    function pick(hour) {
      var button = h('button', { type: 'button', class: 'link', title: '下面的轮次表只看 ' + hourSpan(hour) }, PB.pad(hour) + ' 点');
      button.addEventListener('click', function () { onPick(hour, true); });
      return button;
    }
    var box = h('div', { class: 'trend-facts hour-facts' });
    if (multi) box.appendChild(h('span', null, dates[0] + ' ~ ' + dates[dates.length - 1] + (view.counted < dates.length ? ' · 有数据的 ' + view.counted + ' 天' : '')));
    if (view.top.length) {
      box.appendChild(h('span', null, '最热闹 ', view.top.map(function (hour, index) {
        return [index ? ' · ' : '', pick(hour), ' ', h('b', null, shortMoney(view.hours[hour].value))];
      })));
      if (view.ranked > 3) box.appendChild(h('span', null, '最冷清 ', pick(view.low), ' ', h('b', null, shortMoney(view.hours[view.low].value))));
      box.appendChild(h('span', null, multi ? '每个钟点平均每天 ' : '平均每小时 ', h('b', null, shortMoney(view.mean))));
    }
    if (multi && view.counted) box.appendChild(h('span', { title: fmt.usd(view.total) + ' USDT' }, '合计 ', h('b', null, shortMoney(view.total))));
    if (view.hasPre && view.pre > 0 && view.total > 0) {
      box.appendChild(h('span', { title: '开盘前成交的 ' + fmt.usd(view.pre) + ' USDT(柱子底下青绿色那一段): 每一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了' },
        '其中盘前 ', h('b', null, shortMoney(view.pre)), ' (' + fmt.pct(view.pre / view.total, 1) + ')'));
    }
    if (view.counted) {
      box.appendChild(h('span', { title: (multi ? '这 ' + view.counted + ' 天' : '这一天') + '收盘价与开盘价相同的平局轮数' },
        '平局 ', h('b', { class: view.tie ? 'tie-num' : null }, fmt.int(view.tie || 0)), ' 轮'));
    }
    if (view.pending) box.appendChild(h('span', null, '还有 ' + view.pending + ' 天在算, 马上就好…'));
    if (view.errors && retry) box.appendChild(ui.failedDays(view.errors, retry));
    return box;
  }

  // 柱子: 高于平均的深紫、低于平均的浅紫, 虚线是平均; 最热闹的三根标上数; 还没结算完的小时画淡一些。点柱子: 下面的表只看那个小时
  function hourChart(view, multi, perHour, onPick) {
    var chart = h('div');
    PB.charts.bars(chart, {
      label: multi ? '每个钟点平均每天的成交额' : '每小时成交额', height: 200, yFormat: PB.charts.axisMoney,
      labels: true, labelMin: 34, labelWidth: 26, guide: view.mean,
      items: view.hours.map(function (sum) {
        var picked = mapState.hour === sum.hour;
        return {
          hour: sum.hour, label: PB.pad(sum.hour), value: sum.value, marked: picked,
          cls: (view.mean != null && sum.value >= view.mean ? 'fill-vol' : 'fill-vol-soft') + (sum.partial ? ' bar-partial' : ''),
          part: view.hasPre ? sum.preValue : null, partCls: 'fill-pre' + (sum.partial ? ' bar-partial' : ''),
          text: view.top.indexOf(sum.hour) >= 0 ? shortMoney(sum.value) : null,
          head: hourSpan(sum.hour) + (picked ? ' · 下面的表正在看' : ''), rows: hourRows(view, sum, multi, perHour)
        };
      }),
      onClick: function (item) { onPick(item.hour); }
    });
    return chart;
  }
  function chartLegend(view, multi) {
    var items = [{ cls: 'bg-vol', label: '高于平均' }, { cls: 'bg-vol-soft', label: '低于平均' }];
    if (view.hasPre && view.pre > 0) items.push({ cls: 'bg-pre', label: '其中开盘前成交的(盘前)' });
    if (view.mean != null) items.push({ cls: 'guide-key', label: (multi ? '每个钟点平均每天的平均 ' : '平均每小时 ') + shortMoney(view.mean) });
    if (view.hours.some(function (sum) { return sum.partial; })) items.push({ cls: 'bg-vol faded', label: '还没结算完的小时' });
    if (mapState.hour != null) items.push({ cls: 'bg-mark', label: '下面的表正在看的小时' });
    var legend = ui.legend(items);
    legend.classList.add('trend-legend');
    return legend;
  }

  // 日期 × 钟点: 一行一天(最近的在上面), 一格一个钟点, 颜色越深成交额越多, 右边是这一天的合计。
  // 点一格: 换到那一天, 下面的表只看那个小时。整张图只占一个 Tab 位置, 方向键在格子间移动(ui.hourGrid)
  function hourHeat(view, perHour, current, onCell) {
    return ui.hourGrid({
      label: '每天每个钟点的成交额, 颜色越深越多', current: current, onCell: onCell,
      rows: view.days.slice().reverse().map(function (row) {
        var finished = row.cells.filter(function (cell) { return cell && cell.finished; });
        return {
          date: row.date, marked: row.marked, cells: row.cells, state: row.state,
          mean: finished.length ? finished.reduce(function (total, cell) { return total + cell.volume; }, 0) / finished.length : null,
          total: row.cells.length ? shortMoney(row.total) : row.state === 'pending' ? '…' : '–',
          totalTitle: row.cells.length ? fmt.usd(row.total) + ' USDT' + (row.tie ? ' · 平局 ' + fmt.int(row.tie) + ' 轮' : '') : HEAT_EMPTY[row.state] || null
        };
      }),
      cell: function (row, hour) {
        var cell = row.cells[hour] || null;
        return {
          cls: 'l' + (cell ? calc.heatLevel(cell.volume, view.scale) : 0) + (cell && !cell.finished ? ' partial' : ''),
          label: cell ? '成交额 ' + shortMoney(cell.volume) + (cell.tie ? ', 平局 ' + cell.tie + ' 轮' : '') + (cell.finished ? '' : ', 还没结算完') : HEAT_EMPTY[row.state] || '没有已结算的轮次',
          hint: function () {
            var rows = cell ? [
              { label: '成交额', value: fmt.usd(cell.volume) + ' USDT' },
              view.hasPre ? { label: '其中盘前', value: fmt.usd(cell.pre) + (cell.volume > 0 ? '(' + fmt.pct(cell.pre / cell.volume, 1) + ')' : '') } : null,
              { label: '已结算', value: cell.finished ? cell.rounds + ' 轮' : cell.rounds + ' / ' + perHour + ' 轮(还没结算完)' }
            ].filter(Boolean) : [{ label: '这个钟点', value: HEAT_EMPTY[row.state] || '没有已结算的轮次' }];
            if (cell && row.mean && cell.finished) rows.push({ label: '比这一天平均', value: fmt.signedPct(cell.volume / row.mean - 1, 0) });
            if (cell) rows.push({ label: '平均每轮地址', value: fmt.int(cell.accounts / cell.rounds) }, { label: '结果', value: 'Up ' + cell.up + ' · Down ' + cell.down + ' · 平局 ' + (cell.tie || 0) });
            return { head: row.date + ' ' + PB.dates.weekday(row.date) + ' ' + hourSpan(hour), rows: rows };
          }
        };
      }
    });
  }
  function heatLegend(view) {
    var steps = [1, 2, 3, 4, 5].map(function (level) { return h('i', { class: 'hm-cell l' + level }); });
    var range = view.scale ? ' (' + shortMoney(view.scale.low) + ' ~ ' + shortMoney(view.scale.high) + ')' : '';
    var partial = view.days.some(function (row) { return row.cells.some(function (cell) { return cell && !cell.finished; }); });
    return h('div', { class: 'legend hm-legend', 'aria-hidden': 'true' },
      h('span', { class: 'ramp' }, '少', steps, '多' + range),
      h('span', null, h('i', { class: 'hm-cell l0' }), '没有数据'),
      partial ? h('span', null, h('i', { class: 'hm-cell l2 partial' }), '还没结算完') : null,
      h('span', null, '点一格: 换到那一天, 下面的表只看那个小时'));
  }

  // 逐小时明细: 可以按成交额排, 看哪几个钟点最多(图的另一种看法, 也给读屏用)。点一行: 下面的表只看那个小时
  function hourTable(view, multi, onPick) {
    function per(sum, key) { return sum.rounds ? sum[key] / sum.rounds : null; }
    function versus(sum) { return view.mean && sum.days ? sum.value / view.mean - 1 : null; }
    var columns = [
      { key: 'hour', title: '钟点', align: 'left', cls: 'left num', sort: true, value: function (sum) { return sum.hour; }, cell: function (sum) { return hourSpan(sum.hour); } },
      { key: 'value', title: multi ? '平均每天' : '成交额', sort: true, value: function (sum) { return sum.seen ? sum.value : null; },
        cell: function (sum) { return sum.seen ? fmt.usd(sum.value) + (sum.partial ? ' (没结算完)' : '') : '–'; } },
      { key: 'versus', title: '比平均', sort: true, value: versus, cell: function (sum) { return fmt.signedPct(versus(sum), 0); } }
    ];
    if (view.hasPre) {
      columns.splice(2, 0, { key: 'pre', title: multi ? '其中盘前(平均每天)' : '其中盘前', sort: true, tip: '开盘前成交的, 后面是占多少',
        value: function (sum) { return sum.seen ? sum.preValue : null; },
        cell: function (sum) {
          return sum.seen ? h('span', { class: 'nowrap' }, fmt.usd(sum.preValue), ' ', h('span', { class: 'muted' }, fmt.pct(sum.value > 0 ? sum.preValue / sum.value : null, 1))) : '–';
        } });
    }
    if (multi) columns.push({ key: 'days', title: '按几天算', sort: true, value: function (sum) { return sum.days; }, cell: function (sum) { return sum.days ? String(sum.days) : '–'; } });
    columns.push(
      { key: 'rounds', title: multi ? '轮数(合计)' : '轮数', sort: true, value: function (sum) { return sum.rounds; }, cell: function (sum) { return fmt.int(sum.rounds); } },
      { key: 'round', title: '平均每轮', sort: true, value: function (sum) { return per(sum, 'volume'); }, cell: function (sum) { return fmt.usd(per(sum, 'volume')); } },
      { key: 'accounts', title: '平均每轮地址', sort: true, value: function (sum) { return per(sum, 'accounts'); },
        cell: function (sum) { var value = per(sum, 'accounts'); return value == null ? '–' : fmt.int(value); } },
      { key: 'result', title: 'Up : Down', cell: function (sum) { return sum.rounds ? sum.up + ' : ' + sum.down : '–'; } },
      { key: 'tie', title: '平局', sort: true, tip: '收盘价与开盘价相同的平局轮数(两边每份各兑 0.5)',
        value: function (sum) { return sum.seen ? (sum.tie || 0) : null; },
        cell: function (sum) { return sum.seen ? (sum.tie ? h('b', { class: 'num tie-num' }, fmt.int(sum.tie)) : h('span', { class: 'muted' }, '0')) : '–'; } });
    var column = columns.filter(function (item) { return item.key === mapState.hourSort; })[0] || columns[0];
    var sign = mapState.hourDir === 'asc' ? 1 : -1;
    var rows = view.hours.slice().sort(function (a, b) {
      var x = column.value(a), y = column.value(b);
      if (x == null) return y == null ? a.hour - b.hour : 1;
      if (y == null) return -1;
      return x === y ? a.hour - b.hour : (x < y ? -sign : sign);
    });
    var holder = h('div');
    var details = h('details', { class: 'help trend-table hour-table' }, h('summary', null, '逐小时明细(点一行只看那个小时; 点表头可以按成交额排)'), holder);
    holder.appendChild(ui.table({
      columns: columns, rows: rows, sort: { key: column.key, dir: mapState.hourDir },
      onSort: function (key) {
        if (mapState.hourSort === key) mapState.hourDir = mapState.hourDir === 'desc' ? 'asc' : 'desc';
        else { mapState.hourSort = key; mapState.hourDir = key === 'hour' ? 'asc' : 'desc'; }
        // 开合的 toggle 事件要稍后才到: 刚点开马上排序, 新换上的表也照现在这样开着(不然会按"没开合过"收起来)
        mapState.hourOpen = details.open;
        var again = hourTable(view, multi, onPick), at = columns.map(function (item) { return item.key; }).indexOf(key);
        var focused = details.contains(document.activeElement);
        details.replaceWith(again);
        var button = focused ? again.querySelectorAll('thead th')[at].querySelector('button') : null;
        if (button) button.focus();
      },
      onRow: function (sum) { onPick(sum.hour, true); },
      rowClass: function (sum) { return mapState.hour === sum.hour ? 'is-picked' : ''; }
    }));
    // 没开合过的: 手机上默认展开(热力图的格子太小, 从这里选小时), 别的默认收着
    details.open = mapState.hourOpen == null ? ui.narrowScreen() : mapState.hourOpen;
    details.addEventListener('toggle', function () { mapState.hourOpen = details.open; });
    return details;
  }

  // 整张卡片。看一天: 用这一天的各轮自己加; 看近几天: 问看板每天的合计(每一天带着 24 个钟点), 画到今天(看的日子比这还早就画到看的那天)。
  // onPick(hour, only): 下面的表只看这个钟点(再点一次同一个就是看全部; only 是一定只看它); onCell(date, hour): 点了热力图的一格
  var hourCard = null;     // 页面上现在的那张; 重画以后换成新的, 旧的不再更新
  function drawHours(day, onPick, onCell) {
    var perHour = day.interval > 0 ? Math.max(1, Math.floor(3600 / day.interval)) : 12;
    var body = h('div'), sub = h('span', { class: 'sub' });
    var card = ui.card('每小时成交额', null, body);
    var me = { card: card, timer: null, dates: [day.date], multi: false };
    hourCard = me;
    var head = card.querySelector('.card-head');
    head.appendChild(sub);
    head.appendChild(h('div', { class: 'map-tools' }, h('span', { class: 'muted' }, '看'),
      ui.seg(HOUR_SPANS, mapState.hourDays, function (value) {
        mapState.hourDays = Number(value);
        PB.store.set('hour-days', mapState.hourDays);
        me.show();
      }, '看几天')));
    var FOCUSABLE = 'button, summary, [tabindex]';
    function render(view, multi, dates) {
      var active = document.activeElement, spot = active && body.contains(active) ? Array.prototype.indexOf.call(body.querySelectorAll(FOCUSABLE), active) : -1;
      PB.clear(body);
      body.appendChild(hourFacts(view, multi, dates, onPick, multi ? me.show : null));
      body.appendChild(hourChart(view, multi, perHour, onPick));
      body.appendChild(chartLegend(view, multi));
      if (multi) {
        body.appendChild(hourHeat(view, perHour, mapState.hour, onCell));
        body.appendChild(heatLegend(view));
      }
      body.appendChild(hourTable(view, multi, onPick));
      PB.charts.flush();
      var again = spot >= 0 ? body.querySelectorAll(FOCUSABLE)[spot] : null;
      if (again) again.focus({ preventScroll: true });
    }
    me.show = function () {
      clearTimeout(me.timer);
      var count = mapState.hourDays;
      if (count === 1) {
        me.multi = false;
        me.dates = [day.date];
        sub.textContent = (day.rolling ? '近 ' + (day.hours || 24) + ' 小时每个钟点的成交额(USDT)' : '这一天每个小时的成交额(USDT)') + ' · 点柱子, 下面的轮次表只看那个小时';
        render(calc.hourView([{ date: day.date, state: day.complete ? 'done' : 'partial', complete: day.complete, hours: calc.dayHours(day), marked: true }],
          calc.HOUR_FIELDS, perHour), false, me.dates);
        return;
      }
      var end = PB.data.trendEnd(day.date, PB.today(), count), dates = PB.dates.list(end, count);
      me.multi = true;
      me.dates = dates;
      sub.textContent = '每个钟点平均每天的成交额(USDT) · 点热力图的一格, 换到那一天那个小时';
      if (!body.querySelector('.hourmap')) PB.clear(body).appendChild(h('p', { class: 'note trend-wait' }, '正在加载…'));
      PB.data.totals(end, count).then(function (reply) {
        if (hourCard !== me || mapState.hourDays !== count) return;
        if (day.rolling) render(calc.hourView(calc.hourDays(reply, []), reply.hourFields || calc.HOUR_FIELDS, perHour), true, dates);
        else render(calc.hourView(calc.hourDays(reply, [day.date]), reply.hourFields || calc.HOUR_FIELDS, perHour), true, dates);
        // 看板还有几天没算完: 过一会儿再要(换了页面、换了天数就不要了)
        if (reply.pending) me.timer = setTimeout(function () { if (hourCard === me && card.isConnected && mapState.hourDays === count) me.show(); }, 800);
      }, function (error) {
        if (hourCard !== me || mapState.hourDays !== count) return;
        var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
        retry.addEventListener('click', me.show);
        PB.clear(body).appendChild(h('p', { class: 'note' }, '取不到每天的合计: ' + (error && error.message ? error.message : String(error)) + ' ', retry));
      });
    };
    me.show();
    return me;
  }
  // 看近几天时, 图里别的日子有了新数据(比如看昨天时今天又结算了一轮): 只把这张卡片重新要一次。正在看的日子变了的话整页会重画
  PB.on('status', function (changed) {
    if (!hourCard || !hourCard.multi || !hourCard.card.isConnected) return;
    if (changed && changed.some(function (date) { return hourCard.dates.indexOf(date) >= 0; })) hourCard.show();
  });

  function drawRoundsTable(holder, day, mine, onReset, runs, onPickChange, tightCfg) {
    var D = PB.D, state = mapState, tightOn = tightActiveLimit(tightCfg) > 0;
    var columns = [
      { key: 'start', title: '时间', align: 'left', cls: 'left num', sort: true, value: function (r) { return r[D.start]; }, cell: function (r) {
        var label = day.rolling ? fmt.dateTime(r[D.start], day.utcOffset) + '–' + fmt.clock(r[D.start] + day.interval, day.utcOffset) : span(r[D.start], day.utcOffset, day.interval);
        return PB.link('/round/' + r[D.start], { class: 'link' }, label);
      } },
      { key: 'win', title: '结果', align: 'left', cls: 'left', sort: true, value: function (r) { return r[D.win]; }, cell: function (r) {
        var run = runs && runs.of ? runs.of.get(r[D.start]) : null;
        if (run && run.length >= 3) {
          var pos = Math.round((r[D.start] - run.from) / day.interval) + 1;
          return h('span', { class: 'round-res-cell' },
            ui.side(r[D.win]),
            h('span', {
              class: 'tbl-streak-tag num ' + (run.win === 0 ? 'up' : 'down'),
              title: runText(run, r[D.start], day.interval)
            }, '连' + run.length + ' · ' + pos + '/' + run.length));
        }
        return ui.side(r[D.win]);
      } },
      { key: 'open', title: PB.marketSymbol() + ' 开盘', cell: function (r) { return btc(r[D.startPrice]); } },
      { key: 'close', title: PB.marketSymbol() + ' 收盘', cell: function (r) { return btc(r[D.endPrice]); } },
      { key: 'change', title: '涨跌', sort: true, value: change, cell: function (r) {
        if (isTightRound(r, tightCfg)) {
          return h('span', { class: 'round-res-cell' },
            moveNode(r, tightCfg),
            h('span', {
              class: 'tbl-tight-tag',
              title: '|涨跌| = ' + gapText(r, tightCfg.unit) + ' ≤ ' + tightText(tightCfg) + '，高敏感微差轮（建议重点排查尾盘操控）'
            }, '微差'));
        }
        return moveNode(r, tightCfg);
      } },
      { key: 'volume', title: '成交额', sort: true, tip: '每笔成交只按吃单一侧算一次', value: function (r) { return r[D.volume]; }, cell: function (r) { return fmt.usd(r[D.volume]); } },
      { key: 'pre', title: '其中盘前', sort: true, tip: '开盘前成交的(每一轮的市场开盘以前就能下单), 后面是占这一轮成交额的多少',
        value: function (r) { return calc.preOf(r); }, cell: function (r) {
          var pre = calc.preOf(r);
          return pre == null ? h('span', { class: 'muted' }, '–')
            : h('span', { class: 'nowrap' }, fmt.usd(pre), ' ', h('span', { class: 'muted' }, fmt.part(r[D.volume] > 0 ? pre / r[D.volume] : null, 0)));
        } },
      { key: 'accounts', title: '地址数', sort: true, value: function (r) { return r[D.accounts]; }, cell: function (r) { return fmt.int(r[D.accounts]); } },
      { key: 'events', title: '笔数', sort: true, value: function (r) { return r[D.events]; }, cell: function (r) { return fmt.int(r[D.events]); } },
      { key: 'lean', title: '买入偏向', align: 'left', cls: 'left', sort: true, tip: '全部买入金额里 Up 和 Down 各占多少',
        value: function (r) { var total = r[D.buyA] + r[D.buyB]; return total ? r[D.buyA] / total : null; }, cell: function (r) { return ui.leanBar(r[D.buyA], r[D.buyB]); } },
      { key: 'path', title: 'Up 价格走势', align: 'center', cls: 'center', tip: '这一轮里 Up 的成交均价, 从开盘前到收盘', cell: function (r) {
        var values = (r[D.path] || []).map(function (price) { return price == null ? null : price - 0.5; });
        return PB.charts.spark(values, { width: 88, kind: 'line', cls: 'up' });
      } },
      { key: 'best', title: '最赚的地址', align: 'left', cls: 'left', sort: true, value: function (r) { return r[D.best] && r[D.bestPnl] > 0 ? r[D.bestPnl] : null; }, cell: function (r) {
        return r[D.best] && r[D.bestPnl] > 0 ? h('span', { class: 'addr-row' }, ui.address(r[D.best], { star: false }), ui.pnl(r[D.bestPnl], { compact: true })) : '–';
      } },
      { key: 'worst', title: '最亏的地址', align: 'left', cls: 'left', sort: true, value: function (r) { return r[D.worst] && r[D.worstPnl] < 0 ? -r[D.worstPnl] : null; }, cell: function (r) {
        return r[D.worst] && r[D.worstPnl] < 0 ? h('span', { class: 'addr-row' }, ui.address(r[D.worst], { star: false }), ui.pnl(r[D.worstPnl], { compact: true })) : '–';
      } }
    ];
    if (mine) {
      columns.splice(2, 0, { key: 'mine', title: '标记的地址', sort: true, tip: '标记的那个地址在这一轮的盈亏',
        value: function (r) { var own = mine.get(r[D.start]); return own ? own.pnl : null; },
        cell: function (r) { var own = mine.get(r[D.start]); return own ? ui.pnl(own.pnl) : h('span', { class: 'muted' }, '–'); } });
    }
    if (state.pickMode) {
      columns.unshift({
        key: 'pick', title: '选', align: 'center', cls: 'center pick-col',
        cell: function (r) {
          var st = r[D.start];
          var box = h('input', { type: 'checkbox', 'aria-label': '选择 ' + span(st, day.utcOffset, day.interval) + ' 用于多轮交集分析' });
          box.checked = pickedRounds.has(st);
          box.addEventListener('click', function (ev) {
            ev.stopPropagation();
            if (box.checked) {
              if (pickedRounds.size >= INTER_MAX_ROUNDS) {
                box.checked = false;
                PB.toast('一次最多勾选 ' + INTER_MAX_ROUNDS + ' 轮进行交集分析', 'bad', 0, true);
                return;
              }
              pickedRounds.add(st);
            } else {
              pickedRounds.delete(st);
            }
            if (onPickChange) onPickChange();
          });
          return h('label', { class: 'pick-hit' }, box);
        }
      });
    }
    var column = columns.filter(function (item) { return item.key === state.sort; })[0];
    if (!column || !column.value) { state.sort = 'start'; column = columns.filter(function (item) { return item.key === 'start'; })[0] || columns[0]; }
    var sign = state.dir === 'asc' ? 1 : -1, rows = day.rounds.filter(function (r) {
      return state.hour == null || calc.hourOf(r[D.start], day.utcOffset) === state.hour;
    });
    if (state.result === 'up') rows = rows.filter(function (r) { return r[D.win] === 0; });
    else if (state.result === 'down') rows = rows.filter(function (r) { return r[D.win] === 1; });
    else if (state.result === 'tie') rows = rows.filter(function (r) { return r[D.win] === 2; });
    if (state.tightOnly && tightOn) rows = rows.filter(function (r) { return isTightRound(r, tightCfg); });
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
    if (!rows.length) {
      var emptyBtn = null;
      if (onReset && (state.result !== 'all' || state.hour != null || state.tightOnly)) {
        emptyBtn = h('button', { class: 'btn small', type: 'button' }, '看全部 ' + fmt.int(day.rounds.length) + ' 轮');
        emptyBtn.addEventListener('click', onReset);
      }
      var emptyTitle = state.tightOnly && tightOn
        ? '这一范围内没有 |涨跌| ≤ ' + tightText(tightCfg) + (tightIncludeTies(tightCfg) ? '' : '（不含平局）') + ' 的微差轮次'
        : (state.result === 'tie' ? '这一范围内没有平局轮次' : '这一筛选下没有轮次');
      holder.appendChild(ui.empty(emptyTitle, '', emptyBtn));
      return;
    }
    holder.appendChild(ui.table({
      columns: columns, rows: slice, sort: { key: state.sort, dir: state.dir }, stickyHead: true,
      rowClass: function (r) { return isTightRound(r, tightCfg) ? 'is-tight-row' : ''; },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc'; else { state.sort = key; state.dir = 'desc'; }
        state.page = 1;
        drawRoundsTable(holder, day, mine, onReset, runs, onPickChange, tightCfg);
      },
      onRow: function (r) { PB.go('/round/' + r[D.start]); }
    }));
    holder.appendChild(ui.pager(rows.length, state, function () { drawRoundsTable(holder, day, mine, onReset, runs, onPickChange, tightCfg); }));
  }

  PB.views.rounds = {
    title: '轮次复盘',
    usesRange: true,
    usesRolling: true,
    singleDay: true,
    load: function (ctx) {
      var ask = ctx.rolling ? PB.data.recent(ctx.rolling) : PB.data.range(ctx.end, 1);
      return ask.then(function (range) {
        var day = range.days[0] || null, overlay = PB.isAddress(ctx.arg) ? ctx.arg : null;
        if (!day || !overlay) return { range: range, day: day, overlay: null };
        PB.data.wantNames([overlay]);
        if (range.rolling) {
          return PB.data.addressRange(overlay, range).then(function (detail) {
            return { range: range, day: day, overlay: overlay, joined: detail.available ? detail.rounds : null, overlayFailed: detail.failed || [] };
          });
        }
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
      if (data.overlay && data.joined) {
        mine = new Map();
        data.joined.forEach(function (item) { mine.set(item.start, item); mineTotal += item.pnl; });
      } else if (data.overlay && data.records) {
        mine = new Map();
        data.records.forEach(function (record) { var item = calc.join(record, day); mine.set(item.start, item); mineTotal += item.pnl; });
      }
      // 换了市场或日子: 下面的轮次表看全部; 是点热力图的一格换过来的, 只看那个小时
      var scopeTag = String((PB.meta && PB.meta.series) || '') + '|' + (range.rolling ? 'rolling-' + range.rolling : day.date);
      if (mapState.date !== scopeTag) {
        var want = mapState.wantHour;
        mapState.date = scopeTag; mapState.selected = null; mapState.page = 1;
        mapState.hour = want && want.date === day.date ? want.hour : null;
        mapState.result = 'all';
        mapState.tightOnly = false;
        mapState.wantHour = null;
        pickedRounds.clear();
      }
      if (mapState.selected == null || !day.roundIndex.has(mapState.selected)) {
        mapState.selected = day.rounds.length ? day.rounds[day.rounds.length - 1][D.start] : null;
      }

      // 选要标记哪个地址
      var options = [{ value: '', label: '不标记地址' }];
      PB.watch.items.forEach(function (item) { options.push({ value: item.address, label: '标记: ' + (PB.nameOf(item.address) || fmt.short(item.address)) }); });
      if (data.overlay && !PB.watch.has(data.overlay)) options.push({ value: data.overlay, label: '标记: ' + (PB.nameOf(data.overlay) || fmt.short(data.overlay)) });
      var picker = ui.select(options, data.overlay || '', function (value) { PB.go(value ? '/rounds/' + value : '/rounds'); }, '在图上标记一个地址');
      var tieLogBtn = !PB.meta.snapshot && PB.openTieLog
        ? h('button', { class: 'btn', type: 'button', title: '查看各市场近 2/7/30 天的平局汇总与明细' }, '平局记录')
        : null;
      if (tieLogBtn) tieLogBtn.addEventListener('click', function () { PB.openTieLog(); });
      var pageTitle = range.rolling ? '近 ' + range.rolling + ' 小时的轮次' : day.date + ' 的轮次';
      var pageSub = range.rolling && range.rollingWindow
        ? '滚动窗口 ' + fmt.dateTime(range.rollingWindow.first, day.utcOffset) + ' ~ ' + fmt.dateTime(range.rollingWindow.end, day.utcOffset) + ' · 每轮 ' + PB.spanText(day.interval) + ' · ' + PB.meta.timezone
        : '一天 ' + fmt.int(day.slots) + ' 轮, 每轮 ' + PB.spanText(day.interval) + ' · ' + PB.meta.timezone;
      root.appendChild(h('div', { class: 'page-head' },
        h('div', null, h('h1', null, pageTitle),
          h('div', { class: 'sub' }, pageSub)),
        h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } }, picker,
          tieLogBtn,
          data.overlay ? PB.link('/address/' + data.overlay, { class: 'btn' }, '看这个地址的详情') : null)));

      var box = h('div', { class: 'stack' });
      root.appendChild(box);
      if (!day.rounds.length) {
        box.appendChild(h('div', { class: 'card' }, ui.empty(range.rolling ? '近 ' + range.rolling + ' 小时还没有已结算的轮次' : '这一天还没有已结算的轮次',
          range.rolling ? '等待最新轮次结算，或切回「今天 / 昨天」手动拉取数据。' : (PB.meta.online ? '可以点右上方的"拉取数据"。' : ''))));
        return;
      }
      var stats = dayStats(day), runs = calc.runs(day);
      var tightCfg = savedTightCfg(day), tightInfo = tightSummary(day, tightCfg);
      var kpiSlot = h('div'), tightNote = h('div', { class: 'tight-note' });
      var panel = h('section', { class: 'card round-panel' }), note = h('div', { class: 'run-note' }), area = h('div', { class: 'stack' });
      var view = null;
      function select(start) {
        mapState.selected = start;
        view.pick(start);
        if (note._syncActive) note._syncActive(start);
        if (tightNote._syncActive) tightNote._syncActive(start);
        drawSelected(panel, day, start, mine, runs, select, tightCfg);
      }
      function analyzeTightRounds() {
        if (!tightInfo.tightestStarts.length) return;
        var scopeLabel = range.rolling ? ('近 ' + range.rolling + 'H') : day.date;
        var capNote = tightInfo.count > INTER_MAX_ROUNDS ? ' · 最紧 ' + INTER_MAX_ROUNDS + ' 轮' : '';
        openIntersectionModal(day, tightInfo.tightestStarts, '微差轮(|涨跌| ≤ ' + tightInfo.label + ') 交集赢家 · ' + scopeLabel + capNote);
      }
      function syncTightNote() {
        drawTightNote(tightNote, day, view && view.empty ? null : tightInfo, function (st) {
          select(st);
        }, analyzeTightRounds, mapState.selected, function (st) {
          if (view && view.hoverSlot) view.hoverSlot(st);
        });
      }
      // 选中一段连续的第一轮, 让它看得见; 键盘焦点也放过去(提示里写着是连涨/连跌几轮的第几轮)
      function pickRun(run) {
        select(run.from);
        view.reveal(run.from);
      }
      function setRuns(value) {
        mapState.runs = value;
        PB.store.set('round-runs', value);
        ui.segSet(runsSeg, value);
        noteRuns(value);
      }
      // 图下面那一块连涨跌总览条; 走势图画不出来(这一天没有价格)时不写
      function noteRuns(mode) {
        drawRunNote(note, day, runs, view.empty ? 'none' : mode, view.mark(mode), pickRun, view.kind, {
          selected: mapState.selected,
          onHover: function (run) { if (view && view.hoverRun) view.hoverRun(run); },
          onMode: function (nextMode) { setRuns(nextMode); }
        });
      }
      var runsSeg = ui.seg(RUN_MODES, mapState.runs, setRuns, '标出连续');
      var tightCtrl = tightControl(day, function () { return tightCfg; }, function (next) {
        tightCfg = next;
        tightInfo = tightSummary(day, tightCfg);
        if (!tightInfo.on) mapState.tightOnly = false;
        paintKpis();
        buildView();
        drawTableHead();
        paintPickBar();
        redrawRoundsTable();
        PB.charts.flush();
      });
      var viewSeg = ui.seg(VIEWS, mapState.view, function (value) {
        mapState.view = value;
        PB.store.set('round-view', value);
        buildView();
        var again = viewSeg.querySelector('button[data-value="' + value + '"]');
        if (again) again.focus({ preventScroll: true });
        PB.charts.flush();
      }, '看走势图还是地图');
      viewSeg.classList.add('view-seg');
      // 走势图(或地图)那一块和选中一轮的面板: 走势图占满一行、面板在下面横着放; 地图和面板左右并排
      function buildView() {
        PB.clear(area);
        var trend = mapState.view !== 'map';
        view = trend ? drawTrend(day, mine, runs, select, tightCfg) : drawMap(day, mine, runs, select, stats, tightCfg);
        if (trend && view.empty) {
          var toMap = h('button', { class: 'btn', type: 'button' }, '换成地图看');
          toMap.addEventListener('click', function () { viewSeg.querySelector('button[data-value="map"]').click(); });
          view.node = ui.empty('这一天的轮次没有 ' + PB.marketSymbol() + ' 价格', '画不出走势图。地图上照样能看每一轮的结果。', toMap);
        }
        var legend = [
          { cls: 'bg-up', label: 'Up 赢 ' + fmt.int(stats.up) },
          { cls: 'bg-down', label: 'Down 赢 ' + fmt.int(stats.down) },
          { cls: 'bg-neutral', label: '平局 ' + fmt.int(stats.tie) }
        ];
        if (tightInfo.on && tightInfo.count > 0) {
          legend.push({ cls: 'bg-tight', label: '微差 ≤' + tightInfo.label + ' (' + fmt.int(tightInfo.count) + ')' });
        }
        if (view.states.now) legend.push({ cls: 'wait-now', label: '正在进行' });
        if (view.states.late) legend.push({ cls: 'wait-late', label: '还没结算或还没拉到' });
        if (view.states.gone) legend.push({ cls: 'wait-gone', label: '没开出来' });
        var mineNote = null;
        var failSuffix = data.overlayFailed && data.overlayFailed.length ? '（另有 ' + data.overlayFailed.length + ' 天明细读取失败，标记可能不全）' : '';
        if (mine) {
          mineNote = trend
            ? h('p', { class: 'note mine-note' }, '下面一条是标记的地址每一轮的盈亏(', h('span', { class: 'gain' }, '朝上赚'), ' / ', h('span', { class: 'loss' }, '朝下亏'), '): 共 ' + mine.size + ' 轮, 净盈亏 ', ui.pnl(mineTotal), failSuffix)
            : h('p', { class: 'note mine-note' }, '圆点是标记的地址参与的轮次(', h('span', { class: 'gain' }, '● 盈利'), ' / ', h('span', { class: 'loss' }, '● 亏损'), '): 共 ' + mine.size + ' 轮, 净盈亏 ', ui.pnl(mineTotal), failSuffix);
        } else if (data.overlay) {
          mineNote = h('p', { class: 'note mine-note' }, data.records === null ? '快照里没有带这个地址的逐轮明细。' : (failSuffix ? '标记的地址明细读取失败' + failSuffix : (range.rolling ? '标记的地址近 ' + range.rolling + ' 小时没有成交。' : '标记的地址这一天没有成交。')));
        }
        var runTool = h('span', { class: 'tool' }, h('span', { class: 'muted' }, '连续'), runsSeg);
        var mapSub = !trend ? h('div', { class: 'map-subbar' },
          tightCtrl.node,
          runTool) : null;
        var card = ui.card(trend ? PB.marketSymbol() + ' 走势' : '轮次地图', trend ? '每一轮一根: 从开盘价到收盘价' : null,
          mapSub, view.node, note, view.empty ? null : tightNote,
          view.empty ? null : h('div', { class: 'map-foot' }, ui.legend(legend), h('span', { class: 'muted' }, trend ? '点一根或顶部胶囊定位, 双击打开全部地址; 选中后 ← → 换一轮' : '点一格看这一轮, 双击打开全部地址')),
          view.empty ? null : mineNote);
        card.classList.add(trend ? 'trend-card-rounds' : 'map-card');
        if (trend) {
          card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' },
            viewSeg,
            h('span', { class: 'map-tools-sep', 'aria-hidden': 'true' }),
            tightCtrl.node,
            h('span', { class: 'map-tools-sep', 'aria-hidden': 'true' }),
            runTool));
        } else {
          card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' }, viewSeg));
        }
        panel.classList.toggle('wide', trend);
        if (trend) { area.appendChild(card); area.appendChild(panel); }
        else area.appendChild(h('div', { class: 'cols-2 rounds-split' }, card, panel));
        view.pick(mapState.selected);
        view.pickHour(mapState.hour);
        noteRuns(mapState.runs);
        syncTightNote();
        drawSelected(panel, day, mapState.selected, mine, runs, select, tightCfg);
      }
      var holder = h('div'), tableHead = h('div', { class: 'toolbar' }), pickBar = h('div', { class: 'board-batch-bar hidden' });
      var tableCard = h('section', { class: 'card flush' }, tableHead, pickBar, holder);
      function paintPickBar() {
        PB.clear(pickBar);
        if (!mapState.pickMode) { pickBar.classList.add('hidden'); return; }
        pickBar.classList.remove('hidden');
        // 清理已不在当前日期的轮次
        pickedRounds.forEach(function (st) { if (!day.roundIndex.has(st)) pickedRounds.delete(st); });
        function runRecent(n) {
          var sorted = day.rounds.slice().sort(function (a, b) { return a[D.start] - b[D.start]; });
          var slice = sorted.slice(Math.max(0, sorted.length - n));
          if (!slice.length) return;
          openIntersectionModal(day, slice.map(function (r) { return r[D.start]; }), '最近 ' + slice.length + ' 轮交集赢家');
        }
        var quickBtns = [3, 5, 10].filter(function (n) { return day.rounds.length >= Math.min(2, n); }).map(function (n) {
          var count = Math.min(n, day.rounds.length);
          var btn = h('button', { class: 'btn small', type: 'button', title: '一键统计最近 ' + count + ' 轮的交集赢家' }, '最近 ' + count + ' 轮');
          btn.addEventListener('click', function () { runRecent(count); });
          return btn;
        });
        var tightQuickBtn = tightInfo.on && tightInfo.count >= 2
          ? h('button', {
            class: 'btn small tight-pick-btn', type: 'button',
            title: '一键分析当天 |涨跌| ≤ ' + tightInfo.label + ' 的微差轮交集赢家' + (tightInfo.count > INTER_MAX_ROUNDS ? '（自动取 |涨跌| 最小的 ' + INTER_MAX_ROUNDS + ' 轮）' : '')
          }, '微差轮 ≤' + tightInfo.label + ' (' + (tightInfo.count > INTER_MAX_ROUNDS ? '最紧 ' + INTER_MAX_ROUNDS + '/' + fmt.int(tightInfo.count) : fmt.int(tightInfo.count)) + ' 轮)')
          : null;
        if (tightQuickBtn) tightQuickBtn.addEventListener('click', analyzeTightRounds);
        var runPicked = h('button', {
          class: 'btn small primary', type: 'button',
          disabled: pickedRounds.size < 2,
          title: pickedRounds.size < 2 ? '请至少勾选 2 轮（最多 ' + INTER_MAX_ROUNDS + ' 轮）' : '分析已勾选的 ' + pickedRounds.size + ' 轮里的交集赢家'
        }, '分析已选 (' + pickedRounds.size + ' 轮) →');
        runPicked.addEventListener('click', function () {
          if (pickedRounds.size < 2) return;
          openIntersectionModal(day, Array.from(pickedRounds), '自选 ' + pickedRounds.size + ' 轮交集赢家');
        });
        var clearPicked = pickedRounds.size ? h('button', { class: 'btn small ghost', type: 'button' }, '清空已选') : null;
        if (clearPicked) clearPicked.addEventListener('click', function () { pickedRounds.clear(); paintPickBar(); redrawRoundsTable(); });
        var exitBtn = h('button', { class: 'btn small ghost', type: 'button' }, '退出');
        exitBtn.addEventListener('click', function () { mapState.pickMode = false; pickedRounds.clear(); drawTableHead(); paintPickBar(); redrawRoundsTable(); });
        pickBar.appendChild(h('span', { class: 'muted' }, '勾选任意轮次（≤' + INTER_MAX_ROUNDS + ' 轮）或快捷分析：'));
        quickBtns.forEach(function (b) { pickBar.appendChild(b); });
        if (tightQuickBtn) pickBar.appendChild(tightQuickBtn);
        pickBar.appendChild(h('span', { class: 'spacer' }));
        if (clearPicked) pickBar.appendChild(clearPicked);
        pickBar.appendChild(runPicked);
        pickBar.appendChild(exitBtn);
      }
      function redrawRoundsTable() {
        drawRoundsTable(holder, day, mine, resetTableFilters, runs, paintPickBar, tightCfg);
      }
      function scrollToTable() {
        if (tableCard.getBoundingClientRect().top > window.innerHeight - 80) {
          var still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
          tableCard.scrollIntoView({ block: 'start', behavior: still ? 'auto' : 'smooth' });
        }
      }
      function resetTableFilters() {
        var hadHour = mapState.hour != null;
        mapState.hour = null;
        mapState.result = 'all';
        mapState.tightOnly = false;
        mapState.page = 1;
        if (hadHour) { view.pickHour(null); hours.show(); }
        drawTableHead();
        redrawRoundsTable();
      }
      function setResult(value) {
        var keep = tableHead.contains(document.activeElement);
        mapState.result = value;
        mapState.page = 1;
        drawTableHead();
        redrawRoundsTable();
        if (keep) {
          var again = tableHead.querySelector('.result-seg button[data-value="' + value + '"]');
          if (again) again.focus({ preventScroll: true });
        }
      }
      // "最长连续"的数字: 一样长的有好几段时找最近的那一段; 现在标的里面没有它, 就改成标"最长"
      function paintKpis() {
        PB.clear(kpiSlot).appendChild(drawDayKpis(day, stats, runs, function (win) {
          var longest = calc.markedRuns(runs, 'longest').filter(function (run) { return run.win === win; }), run = longest[longest.length - 1];
          if (!run) return;
          if (calc.markedRuns(runs, mapState.runs).indexOf(run) < 0) setRuns('longest');
          pickRun(run);
        }, function () {
          if (!stats.ties.length) return;
          select(stats.ties[stats.ties.length - 1]);
          var hadHour = mapState.hour != null;
          mapState.hour = null;
          mapState.result = 'tie';
          mapState.tightOnly = false;
          mapState.page = 1;
          if (hadHour) { view.pickHour(null); hours.show(); }
          drawTableHead();
          redrawRoundsTable();
          scrollToTable();
        }, tightInfo, function () {
          if (!tightInfo.count) return;
          select(tightInfo.tightest[0].start);
          var hadHour = mapState.hour != null;
          mapState.hour = null;
          mapState.result = 'all';
          mapState.tightOnly = true;
          mapState.page = 1;
          if (hadHour) { view.pickHour(null); hours.show(); }
          drawTableHead();
          redrawRoundsTable();
          scrollToTable();
        }));
      }
      box.appendChild(kpiSlot);
      paintKpis();
      box.appendChild(area);
      buildView();
      // 还在进行、还没开始的轮次过一会儿会变(地图上的格子、走势图上"现在"那条线): 每 5 秒看一次(这一页换掉了就停)
      if (PB.now() < day.end) {
        var timer = setInterval(function () {
          if (!area.isConnected) { clearInterval(timer); return; }
          view.tick();
        }, 5000);
      }

      // 表头一行: 按结果筛选(全部 / Up / Down / 平局及各自轮数); 只看某个钟点时写明是哪个小时、几轮, 给一个"看全部"
      function drawTableHead() {
        PB.clear(tableHead).appendChild(h('h2', { style: { 'font-size': '14px' } }, '全部轮次'));
        var base = mapState.hour == null ? day.rounds : day.rounds.filter(function (round) { return calc.hourOf(round[D.start], day.utcOffset) === mapState.hour; });
        var up = 0, down = 0, tie = 0;
        base.forEach(function (round) { var win = round[D.win]; if (win === 0) up++; else if (win === 1) down++; else tie++; });
        var seg = ui.seg([
          { value: 'all', label: '全部 ' + fmt.int(base.length) },
          { value: 'up', label: 'Up ' + fmt.int(up) },
          { value: 'down', label: 'Down ' + fmt.int(down) },
          { value: 'tie', label: '平局 ' + fmt.int(tie), title: '只看收盘价与开盘价相同的平局轮次' }
        ], mapState.result, setResult, '按结果筛选轮次');
        seg.classList.add('result-seg');
        tableHead.appendChild(seg);
        if (tightInfo.on) {
          var tightScope = mapState.result === 'up' ? base.filter(function (r) { return r[D.win] === 0; })
            : mapState.result === 'down' ? base.filter(function (r) { return r[D.win] === 1; })
            : mapState.result === 'tie' ? base.filter(function (r) { return r[D.win] === 2; })
            : base;
          var tightCnt = 0;
          tightScope.forEach(function (r) { if (isTightRound(r, tightCfg)) tightCnt++; });
          var tightToggle = h('button', {
            class: 'btn small tight-toggle-btn' + (mapState.tightOnly ? ' primary' : ''),
            type: 'button',
            'aria-pressed': mapState.tightOnly ? 'true' : 'false',
            title: '只看 |涨跌| ≤ ' + tightInfo.label + (tightInfo.ties === false ? '（不含平局）' : '') + ' 的微差轮次（可与 Up/Down 及钟点筛选叠加）'
          }, '微差 ≤' + tightInfo.label + ' (' + fmt.int(tightCnt) + ')');
          tightToggle.addEventListener('click', function () {
            var keep = tableHead.contains(document.activeElement);
            mapState.tightOnly = !mapState.tightOnly;
            mapState.page = 1;
            drawTableHead();
            redrawRoundsTable();
            if (keep) {
              var again = tableHead.querySelector('.tight-toggle-btn');
              if (again) again.focus({ preventScroll: true });
            }
          });
          tableHead.appendChild(tightToggle);
        }
        if (mapState.hour == null) {
          tableHead.appendChild(h('span', { class: 'muted' }, '点一行看那一轮'));
        } else {
          var all = h('button', { class: 'btn small', type: 'button' }, '看全部 ' + fmt.int(day.rounds.length) + ' 轮');
          all.addEventListener('click', function () {
            pickHour(mapState.hour);
            var title = tableHead.querySelector('h2');
            title.setAttribute('tabindex', '-1');
            title.focus({ preventScroll: true });
          });
          tableHead.appendChild(h('span', { class: 'chip hour-pick' }, '只看 ' + hourSpan(mapState.hour) + ' · ' + base.length + ' 轮'));
          tableHead.appendChild(all);
        }
        if (day.rounds.length >= 2) {
          var interToggle = h('button', {
            class: 'btn small' + (mapState.pickMode ? ' primary' : ''),
            type: 'button',
            'aria-pressed': mapState.pickMode ? 'true' : 'false',
            title: '勾选任意多轮或一键分析最近 3/5/10 轮的交集持续盈利钱包'
          }, '多轮交集分析');
          interToggle.addEventListener('click', function () {
            mapState.pickMode = !mapState.pickMode;
            if (!mapState.pickMode) pickedRounds.clear();
            drawTableHead();
            paintPickBar();
            redrawRoundsTable();
          });
          tableHead.appendChild(h('span', { class: 'spacer' }));
          tableHead.appendChild(interToggle);
        }
      }
      // 只看某个钟点(再点一次同一个是看全部; only: 一定只看它): 表、表头、柱子的底色、地图上那一行的钟点跟着变;
      // 表在屏幕下面看不到的话, 滚过去
      function pickHour(hour, only) {
        mapState.hour = mapState.hour === hour && !only ? null : hour;
        mapState.page = 1;
        view.pickHour(mapState.hour);
        drawTableHead();
        redrawRoundsTable();
        hours.show();
        if (mapState.hour != null) scrollToTable();
      }
      // 点了热力图的一格: 非滚动且就是这一天的, 只看那个小时; 别的日子(或从滚动 24H 切回自然日), 换过去再只看那个小时
      function pickCell(date, hour) {
        if (!range.rolling && date === day.date) { pickHour(hour, true); return; }
        mapState.wantHour = { date: date, hour: hour };
        PB.setSpan({ end: date });
      }
      var hours = drawHours(day, pickHour, pickCell);
      box.appendChild(hours.card);
      box.appendChild(tableCard);
      view.pickHour(mapState.hour);
      drawTableHead();
      paintPickBar();
      redrawRoundsTable();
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
  function findDay(start, force) {
    var guess = isoDate(start + PB.offsetAt(start, PB.meta.utcOffset || 0));
    var tries = [guess, PB.dates.add(guess, -1), PB.dates.add(guess, 1)];
    function attempt(index) {
      if (index >= tries.length) return Promise.resolve(null);
      return PB.data.day(tries[index], force).then(function (day) {
        return start >= day.first && start < day.end ? day : attempt(index + 1);
      }, function () { return attempt(index + 1); });
    }
    return attempt(0);
  }

  function dayRankInfo(day) {
    var map = new Map();
    var rows = (day && Array.isArray(day.rows)) ? day.rows : [];
    var total = rows.length;
    if (total > 0 && PB.R) {
      var R = PB.R, sorted = rows;
      for (var ci = 1; ci < rows.length; ci++) {
        if (rows[ci][R.pnl] > rows[ci - 1][R.pnl]) {
          sorted = rows.slice().sort(function (a, b) { return b[R.pnl] - a[R.pnl]; });
          break;
        }
      }
      for (var i = 0; i < sorted.length; i++) {
        var r = sorted[i];
        if (!r || !r[0]) continue;
        var low = r[0].toLowerCase();
        if (!map.has(low)) map.set(low, { rank: i + 1, pnl: r[R.pnl], rounds: r[R.rounds] });
      }
    }
    var isToday = !PB.meta.snapshot && !!(day && day.date && day.date === PB.today());
    var info = {
      map: map,
      total: total,
      isToday: isToday,
      title: isToday ? '今日排名' : '当日排名',
      dateLabel: day && day.date ? (isToday ? '今日(' + day.date + ')' : day.date + ' 当日') : '当日'
    };
    if (day && day.rolling) {
      info.title = '近 ' + (day.hours || 24) + 'H 排名';
      info.dateLabel = '近 ' + (day.hours || 24) + ' 小时';
    }
    return info;
  }

  function renderDayRank(item, rankMeta) {
    if (item.dayRank == null) return h('span', { class: 'muted' }, '–');
    var r = item.dayRank, profiting = item.dayPnl > 0;
    var badgeCls = !profiting ? 'rc-rank-num'
      : r <= 3 ? 'rc-rank-badge is-top3'
      : r <= 10 ? 'rc-rank-badge is-top10'
      : r <= 50 ? 'rc-rank-badge is-top50'
      : 'rc-rank-num';
    var pnlCls = 'rc-rank-pnl num ' + (item.dayPnl > 0 ? 'gain' : item.dayPnl < 0 ? 'loss' : 'muted');
    var boardWord = profiting ? '盈利榜' : '净盈亏榜';
    var tip = ((rankMeta && rankMeta.dateLabel) || '当日') + boardWord + '第 ' + fmt.int(r) + ' / ' + fmt.int(item.dayTotal || (rankMeta && rankMeta.total) || 0)
      + ' 名 · 累计净盈亏 ' + fmt.signed(item.dayPnl) + ' USDT'
      + (item.dayRounds != null ? ' · 共 ' + fmt.int(item.dayRounds) + ' 轮' : '');
    return h('div', { class: 'rc-day-rank', title: tip },
      h('span', { class: badgeCls + ' num' }, '#' + fmt.int(r)),
      h('span', { class: pnlCls }, fmt.signed(item.dayPnl)));
  }

  function entryColumns(rankMeta) {
    function bought(amount, shares) {
      return amount ? h('span', null, fmt.usd(amount), shares > 0 ? h('small', { class: 'muted' }, ' @' + fmt.price(amount / shares, 3)) : null) : h('span', { class: 'muted' }, '–');
    }
    var cols = [];
    if (rankMeta && rankMeta.total > 0) {
      cols.push({
        key: 'dayRank',
        title: rankMeta.title,
        align: 'right',
        cls: 'right',
        sort: true,
        tip: '该地址在' + rankMeta.dateLabel + '净盈亏排行榜中的名次与累计净盈亏（点表头可按排名排序）',
        value: function (i) { return i.dayRank; },
        cell: function (i) { return renderDayRank(i, rankMeta); }
      });
    }
    return cols.concat([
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
    ]);
  }

  function pickEntries(entries, columns) {
    var state = roundState, query = state.query.trim().toLowerCase();
    columns = columns || entryColumns();
    var rows = entries.filter(function (item) {
      if (state.quick === 'watch' && !PB.watch.has(item.address)) return false;
      if (state.quick === 'win' && !(item.pnl > 0)) return false;
      if (state.quick === 'lose' && !(item.pnl < 0)) return false;
      if (state.quick === 'up' && item.side !== 0) return false;
      if (state.quick === 'down' && item.side !== 1) return false;
      if (query && item.address.toLowerCase().indexOf(query) < 0 && PB.nameText(item.address).indexOf(query) < 0) return false;
      return true;
    });
    var column = columns.filter(function (item) { return item.key === state.sort; })[0]
      || columns.filter(function (item) { return item.key === 'pnl'; })[0]
      || columns[0];
    var sign = state.dir === 'asc' ? 1 : -1;
    rows.sort(function (a, b) {
      var x = column.value(a), y = column.value(b);
      if (x == null) return y == null ? 0 : 1;
      if (y == null) return -1;
      return x === y ? b.pnl - a.pnl : (x < y ? -sign : sign);
    });
    return rows;
  }

  var ROUND_QUICK_NAMES = { watch: '只看观察列表', win: '只看盈利', lose: '只看亏损', up: '只看净买 Up', down: '只看净买 Down' };
  function exportRoundEntries(start, day, round, shown, totalCount, interval, offset, partial) {
    var usd = function (value) { return value == null ? '' : (value / PB.MICRO).toFixed(6); };
    var ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
    var sideName = function (value) { return value === 0 ? 'Up' : value === 1 ? 'Down' : '两边一样'; };
    var isToday = !PB.meta.snapshot && !!(day && day.date && day.date === PB.today());
    var rankColName = isToday ? '今日排名' : '当日排名';
    var dayPnlColName = isToday ? '今日净盈亏' : '当日净盈亏';
    var filters = [];
    if (roundState.quick !== 'all') filters.push(ROUND_QUICK_NAMES[roundState.quick] || roundState.quick);
    if (roundState.query.trim()) filters.push('搜索: ' + roundState.query.trim());
    var notes = [
      ['市场', PB.marketLabel()],
      ['轮次', (day ? day.date + ' ' : '') + span(start, offset, interval)],
      ['结果', round ? sideResult(round[PB.D.win]) : '未结算'],
      ['时区', PB.meta.timezone || ''],
      ['导出时间', fmt.dateTime(PB.now(), offset)],
      filters.length ? ['筛选条件', filters.join('; ')] : null,
      ['地址数', shown.length + ' 个' + (shown.length < totalCount ? '(本轮共 ' + totalCount + ' 个里符合条件的)' : '')],
      ['名称一栏', '有你起的备注名就写备注名(私人的), 没有就写平台昵称; 发给别人之前先看一眼']
    ].filter(Boolean);
    var header = ['序号', '地址', '名称', rankColName, dayPnlColName, '净盈亏', '净方向', '买入Up金额', '买入Up均价', '买入Down金额', '买入Down均价', '卖出金额', '成交额', '首笔(秒)', '末笔(秒)', '笔数', '挂单占比'];
    var body = shown.map(function (item, index) {
      return [index + 1, item.address, PB.nameOf(item.address), item.dayRank == null ? '' : item.dayRank, usd(item.dayPnl), usd(item.pnl), sideName(item.side),
        usd(item.buyA), ratio(item.buySharesA > 0 ? item.buyA / item.buySharesA : null),
        usd(item.buyB), ratio(item.buySharesB > 0 ? item.buyB / item.buySharesB : null),
        usd(item.sell), usd(item.volume), item.first, item.last, item.fills,
        ratio(item.volume ? item.makerVolume / item.volume : null)];
    });
    var file = 'predict-round-' + PB.fileTag() + (day ? day.date + '-' : '') + fmt.clock(start, offset).replace(':', '') + '.csv';
    PB.csv(PB.partialName(file, !!partial), header, body, notes);
  }

  function fmtSignedSec(sec) {
    if (sec == null || !isFinite(sec)) return '–';
    if (sec === 0) return '0s';
    return (sec > 0 ? '+' : '') + Math.round(sec) + 's';
  }

  function togglePicked(address) {
    var list = roundState.picked || (roundState.picked = []);
    var low = address.toLowerCase();
    var idx = -1;
    for (var i = 0; i < list.length; i++) if (list[i].toLowerCase() === low) { idx = i; break; }
    if (idx >= 0) list.splice(idx, 1);
    else {
      if (list.length >= 2) list.shift();
      list.push(address);
    }
  }
  function isPicked(address) {
    var list = roundState.picked || [];
    var low = address.toLowerCase();
    for (var i = 0; i < list.length; i++) if (list[i].toLowerCase() === low) return true;
    return false;
  }

  function drawEntries(holder, entries, onRows, onPickChange, rankMeta) {
    var state = roundState, columns = entryColumns(rankMeta);
    if (state.sort === 'dayRank' && !(rankMeta && rankMeta.total > 0)) {
      state.sort = 'pnl';
      state.dir = 'desc';
    }
    var rows = pickEntries(entries, columns);
    if (typeof onRows === 'function') onRows(rows);
    var pages = Math.max(1, Math.ceil(rows.length / state.size));
    if (state.page > pages) state.page = pages;
    var from = (state.page - 1) * state.size, slice = rows.slice(from, from + state.size);
    PB.data.wantNames(slice.map(function (item) { return item.address; }));
    var prevWrap = holder.querySelector('.table-wrap');
    var prevScrollLeft = prevWrap ? prevWrap.scrollLeft : 0;
    ui.keepFocus(holder, function () {
      PB.clear(holder);
      if (!rows.length) { holder.appendChild(ui.empty('没有符合条件的地址')); return; }
      var headCols = [];
      if (!PB.meta.snapshot) {
        headCols.push({
          key: 'pick', title: '比', align: 'center', cls: 'center rc-pick-cell',
          tip: '勾选任意 2 个钱包，点上方「对比这 2 个钱包」查看首尾下单时间与重合场次',
          cell: function (item) {
            var checked = isPicked(item.address);
            var box = h('input', {
              type: 'checkbox', class: 'rc-check', checked: checked,
              'data-keep': 'pick-' + item.address.toLowerCase(),
              'aria-label': '勾选 ' + (PB.nameOf(item.address) || fmt.short(item.address)) + ' 用于双钱包对比'
            });
            box.addEventListener('click', function (e) { e.stopPropagation(); });
            box.addEventListener('change', function (e) {
              e.stopPropagation();
              togglePicked(item.address);
              if (typeof onPickChange === 'function') onPickChange();
              drawEntries(holder, entries, onRows, onPickChange, rankMeta);
            });
            var wrap = h('label', { class: 'rc-check-wrap', title: checked ? '取消勾选' : '勾选以对比(最多选 2 个)' }, box);
            wrap.addEventListener('click', function (e) { e.stopPropagation(); });
            return wrap;
          }
        });
      }
      headCols.push(
        { key: 'rank', title: '#', align: 'center', cls: 'center rank', cell: function (item, index) { return String(index + 1); } },
        { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (item) { return ui.address(item.address); } }
      );
      holder.appendChild(ui.table({
        columns: headCols.concat(columns),
        rows: slice, offset: from, sort: { key: state.sort, dir: state.dir }, stickyHead: true,
        onSort: function (key) {
          if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc';
          else { state.sort = key; state.dir = key === 'dayRank' ? 'asc' : 'desc'; }
          state.page = 1;
          drawEntries(holder, entries, onRows, onPickChange, rankMeta);
        },
        onRow: function (item) { PB.go('/address/' + item.address); },
        rowClass: function (item) {
          var cls = [];
          if (PB.watch.has(item.address)) cls.push('is-watch');
          if (isPicked(item.address)) cls.push('is-picked');
          return cls.join(' ');
        }
      }));
      holder.appendChild(ui.pager(rows.length, state, function () { drawEntries(holder, entries, onRows, onPickChange, rankMeta); }));
      var nextWrap = holder.querySelector('.table-wrap');
      if (nextWrap && prevScrollLeft > 0) nextWrap.scrollLeft = prevScrollLeft;
    });
  }

  // 单轮疑似同集群钱包自动识别(仅在联网/本地服务模式下展示, 异步加载不阻塞主视图; 按参数缓存, 防止昵称/API 标记到达时重复请求)
  var clusterPrefs = { scope: 'win', days: 3, gap: 15, tier: 'strong' };
  var clusterCache = new Map();
  var CLUSTER_CACHE_MAX = 16;
  function roundClustersCard(start, offset) {
    if (PB.meta.snapshot) return null;
    var body = h('div', { class: 'rc-body' });
    var seq = 0, lastReply = null;
    var openKeys = new Set(), openInitKey = null;

    function clusterKey(c, idx) {
      var lead = (c.members || [])[0];
      return (lead ? lead.address.toLowerCase() : String(idx)) + '|' + c.side;
    }

    function buildControls() {
      return h('div', { class: 'rc-params' },
        ui.seg([
          { value: 'win', label: '盈利', title: '仅识别本轮盈利的定向钱包' },
          { value: 'all', label: '全部定向', title: '识别本轮全部定向钱包(含盈利与亏损)' }
        ], clusterPrefs.scope, function (v) { clusterPrefs.scope = v; load(); }, '筛选识别范围'),
        ui.seg([
          { value: '1', label: '1天', title: '仅用当天场次核验' },
          { value: '3', label: '3天', title: '用近 3 天场次核验重合度' },
          { value: '7', label: '7天', title: '用近 7 天场次核验重合度' }
        ], String(clusterPrefs.days), function (v) { clusterPrefs.days = parseInt(v, 10) || 3; load(); }, '历史场次核验范围'),
        ui.seg([
          { value: '5', label: '±5s', title: '首笔与末笔时间容差 ±5 秒' },
          { value: '15', label: '±15s', title: '首笔与末笔时间容差 ±15 秒' },
          { value: '30', label: '±30s', title: '首笔与末笔时间容差 ±30 秒' }
        ], String(clusterPrefs.gap), function (v) { clusterPrefs.gap = parseInt(v, 10) || 15; load(); }, '首笔与末笔时间容差'));
    }

    var ctrlHolder = h('div', { class: 'rc-ctrl-slot' });
    function syncControls() { PB.clear(ctrlHolder).appendChild(buildControls()); }

    function paint(reply) {
      lastReply = reply;
      PB.clear(body);
      if (!reply || !reply.available) {
        body.appendChild(h('div', { class: 'toolbar rc-toolbar' },
          h('span', { class: 'note' }, (reply && reply.reason) || '这一轮还没有已结算缓存明细，暂无法识别集群。'),
          h('span', { class: 'spacer' }), ctrlHolder));
        return;
      }
      var clusters = reply.clusters || [];
      var days = reply.days || clusterPrefs.days;
      var gap = reply.maxGap || clusterPrefs.gap;
      var scope = reply.scope || clusterPrefs.scope;
      var dates = reply.dates || [];
      var dateSpan = dates.length > 1 ? dates[0] + ' 至 ' + dates[dates.length - 1] : (dates[0] || '');

      if (!clusters.length) {
        var extra = null;
        if (scope === 'win' && (reply.winningDirectional || 0) < 2) {
          var swBtn = h('button', { class: 'btn small', type: 'button' }, '切到「全部定向钱包」识别');
          swBtn.addEventListener('click', function () { clusterPrefs.scope = 'all'; syncControls(); load(); });
          extra = [' ', swBtn];
        } else if (gap < 30) {
          var wideBtn = h('button', { class: 'btn small', type: 'button' }, '放宽到 ±30s 重试');
          wideBtn.addEventListener('click', function () { clusterPrefs.gap = 30; syncControls(); load(); });
          extra = [' ', wideBtn];
        }
        body.appendChild(h('div', { class: 'toolbar rc-toolbar' },
          h('span', { class: 'note' }, '当前条件下未发现同方向首尾同步组（已扫 ' + fmt.int(reply.analyzed || 0) + ' 个钱包 · ±' + gap + 's）', extra),
          h('span', { class: 'spacer' }), ctrlHolder));
        return;
      }

      var allAddrs = [];
      var highCnt = 0, midCnt = 0, onlyCnt = 0;
      clusters.forEach(function (c) {
        if (c.strength === 'high') highCnt++;
        else if (c.strength === 'mid') midCnt++;
        else onlyCnt++;
        (c.members || []).forEach(function (m) { allAddrs.push(m.address); });
      });
      PB.data.wantNames(allAddrs);

      var strongCnt = highCnt + midCnt;
      var activeTier = strongCnt > 0 ? clusterPrefs.tier : 'all';
      var shown = activeTier === 'strong'
        ? clusters.filter(function (c) { return c.strength === 'high' || c.strength === 'mid'; })
        : clusters;

      // 每组参数首次渲染时仅默认展开最强第 1 组, 其余折叠成清爽单行; 后续昵称/标记到达局部重绘保持用户展开状态
      var initKey = start + '|' + scope + '|' + days + '|' + gap + '|' + activeTier;
      if (openInitKey !== initKey) {
        openInitKey = initKey;
        openKeys.clear();
        if (shown.length) openKeys.add(clusterKey(shown[0], 0));
      }

      var allExpanded = shown.length > 0 && shown.every(function (c, idx) { return openKeys.has(clusterKey(c, idx)); });
      var toggleAllBtn = shown.length > 1 ? h('button', { class: 'btn small rc-toggle-all', type: 'button' }, allExpanded ? '全部收起' : '全部展开') : null;
      if (toggleAllBtn) {
        toggleAllBtn.addEventListener('click', function () {
          if (allExpanded) openKeys.clear();
          else shown.forEach(function (c, idx) { openKeys.add(clusterKey(c, idx)); });
          paint(lastReply);
        });
      }

      var tierSeg = strongCnt > 0 && onlyCnt > 0
        ? ui.seg([
          { value: 'strong', label: '高/中疑似 (' + fmt.int(strongCnt) + ')', title: '只看经过历史多轮场次核验的高/中度疑似集群，隐藏弱信号噪音' },
          { value: 'all', label: '全部 (' + fmt.int(clusters.length) + ')', title: '显示全部组（含仅本轮时间贴近的弱信号组）' }
        ], activeTier, function (v) { clusterPrefs.tier = v; paint(lastReply); }, '筛选集群可信度')
        : null;

      var statTitle = '已分析 ' + fmt.int(reply.analyzed || 0) + ' 个' + (scope === 'win' ? '本轮盈利' : '定向') + '钱包 · 历史场次核验：' + (dateSpan || ('近 ' + days + ' 天'));
      var summaryNode = h('span', { class: 'note rc-summary', title: statTitle },
        strongCnt > 0
          ? [h('b', { class: highCnt ? 'gain' : '' }, '高 ' + fmt.int(highCnt)), ' · 中 ' + fmt.int(midCnt) + ' · 仅本轮 ' + fmt.int(onlyCnt) + ' · 已扫 ' + fmt.int(reply.analyzed || 0) + ' 钱包']
          : ['仅本轮贴近 ' + fmt.int(onlyCnt) + ' 组（暂无多轮历史强疑似）· 已扫 ' + fmt.int(reply.analyzed || 0) + ' 钱包']);

      body.appendChild(h('div', { class: 'toolbar rc-toolbar' },
        tierSeg, summaryNode, h('span', { class: 'spacer' }), ctrlHolder, toggleAllBtn));

      var clock = function (sec) { return fmt.clockSeconds(start + sec, offset); };
      var endDay = dates.length ? dates[dates.length - 1] : null;
      function pairJumpLink(a, b, cls, text, title) {
        var path = '/versus?mode=pair&a=' + a + '&b=' + b;
        var href = '#' + path + (endDay ? '&end=' + endDay : '') + (days > 1 ? '&days=' + days : '');
        var node = h('a', { href: href, class: cls, title: title }, text);
        node.addEventListener('click', function (event) {
          if (event.metaKey || event.ctrlKey || event.shiftKey || event.button) return;
          event.preventDefault();
          event.stopPropagation();
          PB.go(path, endDay ? { end: endDay, days: days } : { days: days });
        });
        return node;
      }

      var list = h('div', { class: 'rc-list' });
      list.appendChild(h('div', { class: 'rc-col-head', 'aria-hidden': 'true' },
        h('span', null, '集群 / 成员预览'),
        h('span', null, '方向 · 人数'),
        h('span', null, '本轮首/末跨度'),
        h('span', null, '近' + days + '天重合 / 同向 / 双同步'),
        h('span', { class: 'right' }, '合计盈亏'),
        h('span', { class: 'right' }, '操作')));

      shown.forEach(function (c, idx) {
        var key = clusterKey(c, idx);
        var isOpen = openKeys.has(key);
        var toneCls = c.strength === 'high' ? 'is-high' : c.strength === 'mid' ? 'is-mid' : 'is-low';
        var shortLabel = c.strength === 'high' ? '高疑似' : c.strength === 'mid' ? '中疑似' : '仅本轮';
        var members = c.members || [];
        var lead = members[0];
        var second = members[1];
        var previewNames = members.slice(0, 2).map(function (m) {
          return PB.nameOf(m.address) || fmt.short(m.address);
        }).join('、') + (members.length > 2 ? ' 等' : '');

        var pairBtn = (lead && second)
          ? pairJumpLink(lead.address, second.address, 'btn small' + (c.strength === 'high' ? ' primary' : ''),
            members.length === 2 ? '对比这两个钱包 →' : '对比前 2 个钱包 →',
            '打开双钱包集群对比，逐轮核对它们在近 ' + days + ' 天的重合场次与每轮首尾秒差')
          : null;

        var histSummary;
        if (c.historyLoaded === false) {
          histSummary = h('span', { class: 'muted nowrap', title: '本轮候选钱包较多，该组暂未加载历史场次，可点右侧直接双钱包对比核验' }, '待对比核验');
        } else if (c.maxOverlap >= 2 && c.avgJaccard != null) {
          histSummary = h('span', {
            class: 'rc-hist-line num nowrap',
            title: '共同场次 ' + fmt.int(c.commonRounds) + ' 轮 · 两两平均重合度 ' + fmt.pct(c.avgJaccard, 0) + ' · 同向 ' + (c.avgSameRate != null ? fmt.pct(c.avgSameRate, 0) : '–') + ' · 首尾双同步 ' + (c.avgBothSyncRate != null ? fmt.pct(c.avgBothSyncRate, 0) : '–')
          },
            '重合 ', h('b', { class: c.avgJaccard >= 0.65 ? 'gain' : '' }, fmt.pct(c.avgJaccard, 0)),
            h('span', { class: 'muted' }, ' · '),
            '同向 ', h('b', null, c.avgSameRate != null ? fmt.pct(c.avgSameRate, 0) : '–'),
            h('span', { class: 'muted' }, ' · '),
            '双同步 ', h('b', { class: c.avgBothSyncRate != null && c.avgBothSyncRate >= 0.65 ? 'gain' : '' }, c.avgBothSyncRate != null ? fmt.pct(c.avgBothSyncRate, 0) : '–'));
        } else {
          histSummary = h('span', { class: 'muted nowrap' }, '仅本轮 (1 轮)');
        }

        var rowBtn = h('button', {
          type: 'button',
          class: 'rc-row-btn',
          'aria-expanded': isOpen ? 'true' : 'false',
          title: isOpen ? '点击收起成员明细' : '点击展开查看组内全部 ' + fmt.int(members.length) + ' 个钱包'
        },
          h('span', { class: 'rc-cell-name' },
            h('span', { class: 'rc-chev', 'aria-hidden': 'true' }, isOpen ? '▾' : '▸'),
            h('b', { class: 'rc-idx num' }, '#' + (idx + 1)),
            h('span', { class: 'chip rc-badge ' + toneCls, title: c.strengthLabel }, shortLabel),
            h('span', { class: 'rc-preview muted' }, previewNames)),
          h('span', { class: 'rc-cell-side nowrap' },
            ui.side(c.side, c.side === 0 ? 'Up' : 'Down'),
            h('span', { class: 'muted' }, '·'),
            h('span', { class: 'muted num' }, fmt.int(c.memberCount) + ' 人')),
          h('span', {
            class: 'rc-cell-span num nowrap',
            title: '首笔 ' + fmt.offset(c.minFirst) + '–' + fmt.offset(c.maxFirst) + ' · 末笔 ' + fmt.offset(c.minLast) + '–' + fmt.offset(c.maxLast)
          }, '首 ', h('b', null, fmt.int(c.firstSpan) + 's'), h('span', { class: 'muted' }, ' · '), '末 ', h('b', null, fmt.int(c.lastSpan) + 's')),
          h('span', { class: 'rc-cell-hist' }, histSummary),
          h('span', { class: 'rc-cell-pnl right num nowrap' }, ui.pnl(c.totalPnl)));

        rowBtn.addEventListener('click', function () {
          if (openKeys.has(key)) openKeys.delete(key);
          else openKeys.add(key);
          paint(lastReply);
        });

        var drawer = null;
        if (isOpen) {
          var noteParts = [
            '首笔 ' + fmt.offset(c.minFirst) + '–' + fmt.offset(c.maxFirst),
            '末笔 ' + fmt.offset(c.minLast) + '–' + fmt.offset(c.maxLast)
          ];
          if (c.historyLoaded === false) noteParts.push('候选钱包较多，该组暂未加载历史场次');
          else if (c.maxOverlap >= 2) noteParts.push('全员共同场次 ' + fmt.int(c.commonRounds) + ' 轮');
          if (c.totalMembers > c.memberCount) noteParts.push('同时间窗共 ' + fmt.int(c.totalMembers) + ' 个钱包，按历史相关度拆出本核心组');

          var tbl = ui.table({
            rows: members,
            columns: [
              { key: 'addr', title: '钱包', align: 'left', cls: 'left', cell: function (m) {
                return h('span', { class: 'rc-member-addr' },
                  ui.address(m.address),
                  m.isLead ? h('span', { class: 'chip rc-lead-tag' }, '领头') : null);
              } },
              { key: 'span', title: '首笔→末笔', align: 'left', cls: 'left', cell: function (m) {
                return h('span', { class: 'nowrap num', title: fmt.openSpan(m.tFirst, m.tLast, clock) + ' · ' + fmt.int(m.fills) + ' 笔' },
                  fmt.openSpan(m.tFirst, m.tLast));
              } },
              { key: 'gap', title: '距领头 (首/末)', cell: function (m) {
                if (m.isLead) return h('span', { class: 'muted' }, '基准');
                var tight = Math.abs(m.firstGapFromLead) <= 5 && Math.abs(m.lastGapFromLead) <= 5;
                return h('span', { class: 'nowrap num ' + (tight ? 'gain' : '') },
                  fmtSignedSec(m.firstGapFromLead) + ' / ' + fmtSignedSec(m.lastGapFromLead));
              } },
              { key: 'buy', title: '本轮买入', cell: function (m) { return fmt.usd(m.buy); } },
              { key: 'pnl', title: '本轮盈亏', cell: function (m) { return ui.pnl(m.pnl); } },
              { key: 'overlap', title: '近' + days + '天重合', tip: '近 ' + days + ' 天与领头钱包的重合度(Jaccard)、重合/总轮数，悬停看双同步轮数', cell: function (m) {
                if (m.isLead) return h('span', { class: 'muted num nowrap' }, m.histRounds != null ? fmt.int(m.histRounds) + ' 轮 · 基准' : '基准');
                if (c.historyLoaded === false) return h('span', { class: 'muted nowrap' }, '未加载');
                var totalTxt = m.histRounds != null ? '/' + fmt.int(m.histRounds) + '轮' : '轮';
                if (m.overlapWithLead < 2) return h('span', { class: 'muted num nowrap' }, '仅本轮' + (m.histRounds != null ? ' (共' + fmt.int(m.histRounds) + '轮)' : ''));
                var tip = '近 ' + days + ' 天共参与 ' + (m.histRounds != null ? fmt.int(m.histRounds) : '–') + ' 轮，与领头重合 ' + fmt.int(m.overlapWithLead) + ' 轮' +
                  (m.bothSyncWithLead >= 2 ? '，首尾双同步 ' + fmt.int(m.bothSyncWithLead) + ' 轮' : '');
                return h('span', { class: 'nowrap num', title: tip },
                  m.jaccardWithLead != null ? [h('b', { class: m.jaccardWithLead >= 0.65 ? 'gain' : '' }, fmt.pct(m.jaccardWithLead, 0)), ' '] : null,
                  h('small', { class: 'muted' }, fmt.int(m.overlapWithLead) + totalTxt));
              } },
              { key: 'act', title: '', align: 'right', cell: function (m) {
                if (m.isLead || !lead) return null;
                return pairJumpLink(lead.address, m.address, 'btn small', '比对',
                  '与领头钱包做近 ' + days + ' 天双钱包集群对比');
              } }
            ],
            onRow: function (m) { PB.go('/address/' + m.address); }
          });

          drawer = h('div', { class: 'rc-drawer' },
            h('div', { class: 'rc-drawer-note' }, noteParts.join(' · ')),
            h('div', { class: 'watch-table rc-table' }, tbl));
        }

        list.appendChild(h('div', { class: 'rc-group ' + toneCls + (isOpen ? ' is-open' : '') },
          h('div', { class: 'rc-row' },
            rowBtn,
            h('div', { class: 'rc-row-act' }, pairBtn)),
          drawer));
      });
      body.appendChild(list);
    }

    function load(force) {
      var my = ++seq;
      var cKey = start + '|' + clusterPrefs.days + '|' + clusterPrefs.scope + '|' + clusterPrefs.gap;
      if (!force && clusterCache.has(cKey)) {
        paint(clusterCache.get(cKey));
        return;
      }
      PB.clear(body).appendChild(h('div', { class: 'toolbar rc-toolbar' },
        h('span', { class: 'note', role: 'status' },
          '正在识别本轮' + (clusterPrefs.scope === 'win' ? '盈利' : '定向') + '集群并核验近 ' + clusterPrefs.days + ' 天场次重合度…'),
        h('span', { class: 'spacer' }), ctrlHolder));
      PB.source.roundClusters(start, clusterPrefs.days, clusterPrefs.scope, clusterPrefs.gap).then(function (reply) {
        if (reply && reply.available) {
          clusterCache.delete(cKey);
          clusterCache.set(cKey, reply);
          if (clusterCache.size > CLUSTER_CACHE_MAX) clusterCache.delete(clusterCache.keys().next().value);
        }
        if (!body.isConnected || my !== seq) return;
        paint(reply);
      }, function (error) {
        if (!body.isConnected || my !== seq) return;
        var again = h('button', { class: 'btn small', type: 'button' }, '重试');
        again.addEventListener('click', function () { again.disabled = true; load(true); });
        PB.clear(body).appendChild(h('div', { class: 'toolbar rc-toolbar' },
          h('span', { class: 'note loss' }, '识别失败: ' + ((error && error.message) || '请求失败') + ' ', again),
          h('span', { class: 'spacer' }), ctrlHolder));
      });
    }

    syncControls();
    load(false);
    var node = ui.card('本轮疑似同集群钱包',
      '按同方向首尾时间贴近与近期重合场次识别，点击任意集群展开成员',
      body);
    return {
      node: node,
      refresh: function () {
        if (body.isConnected && lastReply) ui.keepFocus(body, function () { paint(lastReply); });
      }
    };
  }

  var roundSlot = null;
  PB.views.round = {
    title: '单轮复盘',
    // 查到昵称、备注名改了、查到 API 标记时只局部重画观察表、集群表和全部地址表(复用集群缓存, 不整页重画也不重发 /api/roundclusters)
    repaint: function () {
      if (!roundSlot || !roundSlot.node.isConnected) return false;
      roundSlot.refresh();
      return true;
    },
    load: function (ctx) {
      var start = parseInt(ctx.arg, 10);
      if (!(start > 0)) return Promise.resolve({ start: null });
      return findDay(start).then(function (day) {
        return PB.data.round(start).then(function (detail) {
          if (!PB.meta.snapshot && detail && (!day || !day.roundIndex || !day.roundIndex.has(start))) {
            return findDay(start, true).then(function (fresh) {
              return { start: start, day: fresh || day, detail: detail };
            }, function () {
              return { start: start, day: day, detail: detail };
            });
          }
          return { start: start, day: day, detail: detail };
        }, function (error) {
          return { start: start, day: day, detail: null, error: error.message || String(error) };
        });
      });
    },
    draw: function (root, data, ctx) {
      var D = PB.D, start = data.start;
      roundSlot = null;
      if (!start) {
        root.appendChild(h('div', { class: 'card' }, ui.empty('没有这一轮', '', PB.link('/rounds', { class: 'btn' }, '回轮次地图'))));
        return;
      }
      var day = data.day, interval = day ? day.interval : PB.meta.interval, offset = day ? day.utcOffset : (PB.meta.utcOffset || 0);
      var round = day ? day.roundIndex.get(start) : null;
      if (roundState.start !== start) roundState = { start: start, sort: 'pnl', dir: 'desc', page: 1, size: roundState.size, quick: 'all', query: '', picked: [] };
      if (!Array.isArray(roundState.picked)) roundState.picked = [];

      var roundTightCfg = savedTightCfg(day), roundTightText = tightText(roundTightCfg);
      var roundTight = !!(round && isTightRound(round, roundTightCfg));
      var roundDelta = round ? change(round) : null;
      var subItems = round ? ['结果: ', ui.side(round[D.win], sideResult(round[D.win]))] : ['还没有结算'];
      if (roundTight) {
        subItems.push(' ', h('span', {
          class: 'round-tight-badge num',
          title: '本轮开收盘价差绝对值仅 ' + gapText(round, roundTightCfg.unit) + '，在阈值 ' + roundTightText + ' 以内，属于高敏感微差轮，建议重点排查尾盘拉砸与同集群钱包'
        }, '⚡ 微差 ' + moveText(round, roundTightCfg.unit) + ' (≤' + roundTightText + ')'));
      }
      var back = h('button', { class: 'btn', type: 'button' }, '这一天的轮次地图');
      back.addEventListener('click', function () { PB.go('/rounds', day ? { end: day.date } : null); });
      root.appendChild(h('div', { class: 'page-head' },
        h('div', null,
          h('h1', null, (day ? day.date + ' ' : '') + span(start, offset, interval) + ' 这一轮'),
          h('div', { class: 'sub' }, subItems)),
        h('div', { class: 'addr-row' },
          PB.link('/round/' + (start - interval), { class: 'btn', title: '上一轮 (←)' }, '‹ 上一轮'),
          PB.link('/round/' + (start + interval), { class: 'btn', title: '下一轮 (→)' }, '下一轮 ›'),
          // 订单簿是录制器录的(策略页): 开着录制才有; 快照里没有
          PB.meta.snapshot ? null : PB.link('/strategy/' + start, { class: 'btn', title: '看这一轮逐秒的买一卖一和完整订单簿(看板开着录制才有)' }, '回放订单簿'),
          back)));

      var box = h('div', { class: 'stack' });
      root.appendChild(box);
      var chartsRow = null;
      if (round) {
        var delta = roundDelta, sharesA = round[D.sharesA], sharesB = round[D.sharesB];
        if (roundTight) {
          var muteTightBtn = h('button', {
            type: 'button', class: 'btn small ghost tight-mute-btn',
            title: '关闭当前市场的微差重点标注（保留已设阈值 ≤' + roundTightText + '，可随时在轮次复盘或设置里重新打开）'
          }, '关闭标注');
          muteTightBtn.addEventListener('click', function () {
            saveTightCfg(day, { on: false });
            PB.toast('已关闭 ' + PB.marketSymbol() + ' 微差标注（阈值 ≤' + roundTightText + ' 已保留，可随时重新开启）');
            if (ctx && ctx.redraw) ctx.redraw();
          });
          box.appendChild(h('div', { class: 'banner tight-banner' },
            h('span', null,
              h('b', null, '⚡ 高敏感微差轮：'),
              PB.marketSymbol() + ' 开收盘仅相差 ', h('b', { class: 'num' }, gapText(round, roundTightCfg.unit)),
              '，在阈值 ' + roundTightText + ' 以内。建议重点检查下方高盈利地址的尾盘成交时间、同向重仓以及「本轮疑似同集群钱包」。'),
            muteTightBtn));
        }
        box.appendChild(h('div', { class: 'kpis' },
          ui.kpi(PB.marketSymbol() + ' 涨跌', delta == null ? '–' : roundTightCfg.unit === 'pct' ? moveNode(round, roundTightCfg) : moveText(round),
            btc(round[D.startPrice]) + ' → ' + btc(round[D.endPrice]),
            {
              tone: delta == null ? '' : ui.tone(delta),
              cls: roundTight ? 'kpi-tight' : null,
              title: roundTight ? '微差轮: |涨跌| = ' + gapText(round, roundTightCfg.unit) + ' ≤ ' + roundTightText : null
            }),
          ui.kpi('成交额', fmt.compact(round[D.volume]), calc.preOf(round) == null ? '每笔成交只算一次' : '盘前 ' + fmt.compact(calc.preOf(round)) +
            (round[D.volume] > 0 ? ' · 占 ' + fmt.pct(calc.preOf(round) / round[D.volume], 1) : ''), {
            title: fmt.usd(round[D.volume]) + ' USDT, 每笔成交只算一次' + (calc.preOf(round) == null ? '' : '。其中开盘前成交的 ' + fmt.usd(calc.preOf(round)) + ' USDT')
          }),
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
            var off = Math.round(interval / 10 * (index - 1));
            var barLabel = index === 0 ? '盘前' : interval >= 3600
              ? (off === 0 ? '0' : off >= 3600 && off % 3600 ? Math.floor(off / 3600) + 'h' + Math.floor((off % 3600) / 60) + 'm' : PB.shortSpan(off))
              : off + 's';
            // 开盘前那一根用青绿色(和别处"其中盘前"那一段一样)
            return { label: barLabel, value: value || 0, head: bucketLabel(index, interval),
              cls: index === 0 ? 'fill-pre' : null };
          })
        });
        chartsRow = h('div', { class: 'cols-2' },
          ui.card('Up 的价格走势', '每一格里的成交均价; 1 减去它就是 Down 的价格', path),
          ui.card('成交额分布', '钱是什么时候进来的(USDT, 吃单一侧)', flow));
      }

      if (!data.detail) {
        box.appendChild(h('div', { class: 'card' }, ui.empty('这一轮的地址明细取不到', data.error || '')));
        if (chartsRow) box.appendChild(chartsRow);
        return;
      }
      var record = function (row) { return [start].concat(row.slice(1)); };
      var joinDay = day || { roundIndex: new Map(), date: '', utcOffset: offset };
      var rankMeta = dayRankInfo(day);
      var entries = data.detail.rows.map(function (row) {
        var item = calc.join(record(row), joinDay);
        item.address = row[0];
        var dr = rankMeta.map.get(row[0].toLowerCase());
        item.dayRank = dr ? dr.rank : null;
        item.dayPnl = dr ? dr.pnl : null;
        item.dayRounds = dr ? dr.rounds : null;
        item.dayTotal = rankMeta.total;
        return item;
      });

      // 1) 优先级最高: "这一轮的全部地址" 紧跟 KPI 首屏直达, 打开即看盈亏排名、筛选与勾选对比
      var holder = h('div'), shownRows = entries;
      var pickBar = h('span', { class: 'rc-pick-bar' });
      var exportBtn = h('button', { class: 'btn', type: 'button', title: '导出这一轮当前筛选和排序后的地址明细(所有页)' }, '导出 CSV');
      exportBtn.addEventListener('click', function () {
        if (shownRows.length) exportRoundEntries(start, day, round, shownRows, entries.length, interval, offset, data.detail && data.detail.partial);
      });
      function syncExport(rows) {
        shownRows = rows;
        exportBtn.disabled = !rows.length;
        exportBtn.textContent = rows.length < entries.length ? '导出筛选结果(' + fmt.int(rows.length) + ')' : '导出 CSV';
      }
      function redrawEntries() {
        drawEntries(holder, entries, syncExport, syncPickBar, rankMeta);
      }
      function syncPickBar() {
        PB.clear(pickBar);
        if (PB.meta.snapshot) return;
        var list = roundState.picked || [];
        if (!list.length) {
          pickBar.appendChild(h('span', { class: 'muted rc-pick-hint' }, '勾选 2 个可对比'));
          return;
        }
        var clearBtn = h('button', { class: 'btn small', type: 'button' }, '清空');
        clearBtn.addEventListener('click', function () {
          roundState.picked = [];
          syncPickBar();
          redrawEntries();
        });
        if (list.length === 1) {
          pickBar.appendChild(h('span', { class: 'chip' }, '已选 1/2: ' + (PB.nameOf(list[0]) || fmt.short(list[0]))));
          pickBar.appendChild(clearBtn);
          return;
        }
        var cmpBtn = h('button', { class: 'btn small primary', type: 'button', title: '打开双钱包集群对比，查看这两个钱包的首尾下单时间与重合场次' },
          '对比这 2 个钱包 →');
        cmpBtn.addEventListener('click', function () {
          var patch = day && day.date ? { end: day.date, days: clusterPrefs.days } : { days: clusterPrefs.days };
          PB.go('/versus?mode=pair&a=' + list[0] + '&b=' + list[1], patch);
        });
        pickBar.appendChild(cmpBtn);
        pickBar.appendChild(clearBtn);
      }
      var search = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '搜地址、昵称或备注名', value: roundState.query, 'aria-label': '搜索地址' });
      search.addEventListener('input', PB.debounce(function () { roundState.query = search.value; roundState.page = 1; redrawEntries(); }, 180));
      box.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' },
          h('h2', { style: { 'font-size': '14px' } }, '这一轮的全部地址'), h('span', { class: 'muted' }, '共 ' + fmt.int(entries.length) + ' 个'),
          search,
          ui.seg([{ value: 'all', label: '全部' }, { value: 'watch', label: '只看观察' }, { value: 'win', label: '盈利' }, { value: 'lose', label: '亏损' },
            { value: 'up', label: '净买 Up' }, { value: 'down', label: '净买 Down' }],
            roundState.quick, function (value) { roundState.quick = value; roundState.page = 1; redrawEntries(); }, '筛选地址'),
          h('span', { class: 'spacer' }), pickBar, exportBtn),
        holder));
      syncPickBar();
      redrawEntries();

      // 2) 谁赚谁亏 & 观察列表里的地址
      var groups = [{ label: '净买 Up', side: 0, count: 0, pnl: 0, buy: 0, winners: 0 }, { label: '净买 Down', side: 1, count: 0, pnl: 0, buy: 0, winners: 0 },
        { label: '两边一样多', side: null, count: 0, pnl: 0, buy: 0, winners: 0 }];
      entries.forEach(function (item) {
        var group = groups[item.side == null ? 2 : item.side];
        group.count++;
        group.pnl += item.pnl;
        group.buy += item.buy;
        if (item.pnl > 0) group.winners++;
      });
      var watchedHost = h('div');
      function paintWatched() {
        var watched = entries.filter(function (item) { return PB.watch.has(item.address); });
        var watchCols = [
          { key: 'address', title: '地址', align: 'left', cls: 'left', cell: function (item) { return ui.address(item.address); } }
        ];
        if (rankMeta.total > 0) {
          watchCols.push({ key: 'dayRank', title: rankMeta.title, align: 'right', cls: 'right', cell: function (item) { return renderDayRank(item, rankMeta); } });
        }
        watchCols.push(
          { key: 'side', title: '净方向', align: 'left', cls: 'left', cell: function (item) { return ui.side(item.side, item.side == null ? '两边一样' : null); } },
          { key: 'price', title: '均买价', cell: function (item) { return fmt.price(item.sidePrice); } },
          { key: 'buy', title: '买入额', cell: function (item) { return fmt.usd(item.buy); } },
          { key: 'pnl', title: '净盈亏', cell: function (item) { return ui.pnl(item.pnl); } }
        );
        ui.keepFocus(watchedHost, function () {
          PB.clear(watchedHost).appendChild(ui.card('观察列表里的地址', watched.length ? '这一轮有 ' + watched.length + ' 个在场' : '', watched.length ? ui.table({
            columns: watchCols,
            rows: watched.sort(function (a, b) { return b.pnl - a.pnl; }),
            onRow: function (item) { PB.go('/address/' + item.address); }
          }) : ui.empty('观察列表里的地址这一轮都没有参与')));
        });
      }
      paintWatched();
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
        watchedHost));

      // 3) 本轮疑似同集群钱包(精简折叠概览版)
      var clusterCtrl = roundClustersCard(start, offset);
      if (clusterCtrl) box.appendChild(clusterCtrl.node);

      // 4) 价格走势与成交额分布图
      if (chartsRow) box.appendChild(chartsRow);

      roundSlot = {
        node: box,
        refresh: function () {
          paintWatched();
          if (clusterCtrl) clusterCtrl.refresh();
          syncPickBar();
          redrawEntries();
        }
      };
    }
  };
})();
