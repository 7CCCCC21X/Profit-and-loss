// 对手方: 输入一个地址, 看它的成交都是和谁做的 —— 和谁成交得最多、从谁身上赚、输给了谁。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var state = Object.assign({ sort: 'usd', dir: 'desc', filter: 'all', kind: 'all', query: '', page: 1, size: 25 }, PB.store.get('versus', {}));
  var job = null;            // 正在查 / 刚查完的那一次
  var painter = null;        // 当前页面上负责把 job 画出来的函数
  var calc = PB.calc;
  var UNKNOWN = 'unknown';   // 排行榜里找不到这个对手(判断不了类型)
  var RANK_SHOWN = 8;        // "它从谁身上赚得最多" / "它输给谁最多" 各列前几个

  function persist() { PB.store.set('versus', { size: state.size }); }
  function pause(ms) { return new Promise(function (resolve) { setTimeout(resolve, ms); }); }
  function fieldIndex(fields) {
    var map = {};
    (fields || []).forEach(function (name, position) { map[name] = position; });
    return map;
  }
  function recent() { return PB.store.get('versus-recent', []).filter(PB.isAddress); }
  function remember(address) {
    var list = recent().filter(function (item) { return item.toLowerCase() !== address.toLowerCase(); });
    list.unshift(address);
    PB.store.set('versus-recent', list.slice(0, 8));
  }
  function label(address) { return PB.nameOf(address) || fmt.short(address); }

  // ---------- 取数: 一天一天地问, 每天问到拉完为止; 拉完一天就先按拉完的这几天把结果画出来 ----------
  function stopped(current) { return current.dead || current.paused || (current.host && !current.host.isConnected); }
  function announce(current, part) { if (current === job && painter) painter(part); }
  function fetchDay(current, date, run) {
    if (stopped(current) || current.runId !== run) return Promise.resolve();
    return PB.source.versus(date, current.address, { brief: true, window: current.window }).then(function (reply) {
      if (stopped(current) || current.runId !== run) return null;
      current.progress[date] = reply;
      if (reply.pending > 0) {            // 服务端还在拉这一天的成交: 过一会儿接着问(页面藏到后台时放慢频率)
        announce(current, 'progress');
        return pause(document.hidden ? 1500 : 250).then(function () { return fetchDay(current, date, run); });
      }
      current.replies[date] = reply;
      announce(current, 'progress');
      return null;
    });
  }
  // 依次拉 dates 里的这几天。哪一天出了错只记下这一天, 接着拉后面的; 拉完的那几天照样算, 之后"重试"只拉没拉下来的
  function pull(current, dates) {
    current.paused = false;
    current.running = true;
    var run = ++current.runId;
    return dates.reduce(function (chain, date) {
      return chain.then(function () {
        if (stopped(current) || current.runId !== run) return null;
        return fetchDay(current, date, run).then(function () {
          if (stopped(current) || current.runId !== run) return;
          current.merged = merge(current);
          announce(current, 'day');
        }, function (error) {
          if (stopped(current) || current.runId !== run) return;
          current.failed[date] = (error && error.message) || String(error);
          announce(current, 'progress');
        });
      });
    }, Promise.resolve()).then(function () {
      if (current.runId !== run) return;
      current.running = false;
      if (current.dead) return;
      current.merged = merge(current);
      announce(current, 'all');
    });
  }
  function missingDays(current) { return current.dates.filter(function (date) { return !current.replies[date]; }); }
  function retryMissing(current) {
    if (current.running || current.dead) return;
    current.paused = false;
    var dates = missingDays(current);
    dates.forEach(function (date) { delete current.progress[date]; delete current.failed[date]; });
    pull(current, dates);
    announce(current, 'progress');
  }
  // 有几轮暂时没拉下来(看板回了 200, 那几天带着 failed): 只重新问这几天(拉过的轮次看板存着, 很快),
  // 别的日子不动; 问的时候这几天先接着显示现在的结果
  function retryFailedRounds(current) {
    if (current.running || current.dead) return;
    current.paused = false;
    var dates = current.dates.filter(function (date) { var reply = current.replies[date]; return reply && reply.failed > 0; });
    if (!dates.length) return;
    dates.forEach(function (date) {
      current.earlier[date] = current.replies[date];
      delete current.replies[date];
      delete current.progress[date];
    });
    pull(current, dates);
    announce(current, 'progress');
  }
  // 这一天用哪一份: 这次拉到的; 还没拉到(或这次没拉下来)就先用上一次查到的
  function replyFor(current, date) { return current.replies[date] || current.earlier[date] || null; }
  function merge(current) {
    var index = new Map(), rows = [], errors = [], hourly = new Map(), hourlyDays = 0;
    var total = { rounds: 0, done: 0, failed: 0, mismatch: 0, volume: 0, pnl: 0, fees: 0, rebates: 0, online: true, days: 0, stale: 0 };
    current.dates.forEach(function (date) {
      var reply = replyFor(current, date);
      if (!reply) return;
      total.days += 1;
      if (!current.replies[date]) total.stale += 1;
      total.rounds += reply.rounds;
      total.done += reply.done;
      total.failed += reply.failed;
      total.mismatch += reply.mismatch;
      ['volume', 'pnl', 'fees', 'rebates'].forEach(function (name) { total[name] += reply.covered[name]; });
      if (reply.error && errors.indexOf(reply.error) < 0) errors.push(reply.error);
      if (reply.online === false) total.online = false;
      // 对手 × 钟点: 每天各是成交额最大的那些对手, 按钟点加起来(旧版本的看板没有)
      if (reply.hourly) {
        hourlyDays += 1;
        var hat = fieldIndex(reply.hourlyFields);
        reply.hourly.forEach(function (entry) {
          var key = String(entry[0]).toLowerCase(), peer = hourly.get(key);
          if (!peer) { peer = { address: entry[0], cells: new Array(24).fill(null) }; hourly.set(key, peer); }
          (entry[1] || []).forEach(function (cell) {
            var hour = cell[hat.hour], sum = peer.cells[hour] || (peer.cells[hour] = { usd: 0, edge: 0, rounds: 0 });
            sum.usd += cell[hat.usd];
            sum.edge += cell[hat.edge];
            sum.rounds += cell[hat.rounds];
          });
        });
      }
      var at = fieldIndex(reply.fields);
      (reply.rows || []).forEach(function (row) {
        var key = row[at.address].toLowerCase(), item = index.get(key);
        if (!item) {
          item = { address: row[at.address], rounds: 0, fills: 0, taker: 0, maker: 0, buy: 0, shares: 0, edge: 0, last: 0, first: null, won: null, lost: null, dates: [] };
          index.set(key, item);
          rows.push(item);
        }
        if (item.dates.indexOf(date) < 0) item.dates.push(date);     // 哪几天碰到过(看逐轮往来时只问这几天)
        item.rounds += row[at.rounds];
        item.fills += row[at.fills];
        item.taker += row[at.taker_usd];
        item.maker += row[at.maker_usd];
        item.buy += row[at.buy_usd];
        item.shares += row[at.shares];
        item.edge += row[at.edge];
        if (row[at.last] > item.last) item.last = row[at.last];
        // 最早一笔成交的时间(资金流向图的时间轴用)、它对这个对手赢了几轮输了几轮(值得注意的往来用): 旧版本的看板没有这几列
        var first = at.first == null ? null : row[at.first];
        if (first != null && (item.first == null || first < item.first)) item.first = first;
        if (at.won != null && row[at.won] != null) { item.won = (item.won || 0) + row[at.won]; item.lost = (item.lost || 0) + row[at.lost]; }
      });
    });
    var me = current.address.toLowerCase(), sums = { usd: 0, taker: 0, edge: 0, fills: 0, self: 0, won: 0, lost: 0, peers: 0 };
    rows.forEach(function (item) {
      item.usd = item.taker + item.maker;
      item.sell = item.usd - item.buy;
      item.self = item.address.toLowerCase() === me;
      item.kind = kindOf(current.range, item.address);
      sums.usd += item.usd;
      sums.taker += item.taker;
      sums.edge += item.edge;
      sums.fills += item.fills;
      if (item.self) { sums.self += item.usd; return; }
      sums.peers += 1;
      if (item.edge > 0) sums.won += 1; else if (item.edge < 0) sums.lost += 1;
    });
    rows.sort(function (a, b) { return b.usd - a.usd || (a.address < b.address ? -1 : 1); });
    rows.forEach(function (item, position) { item.rank = position + 1; });
    return { rows: rows, index: index, total: total, errors: errors, sums: sums, hourly: hourly, hourlyDays: hourlyDays };
  }
  function startJob(address, range) {
    var dates = (range.rolling && range.rollingDates && range.rollingDates.length ? range.rollingDates : range.dates).slice(), previous = job;
    // 近 24 小时跨着零点: 还是一天一天地问, 每一天只算、只拉落在这 24 小时里的轮次
    var win = (range.rolling && range.rollingWindow) || null;
    var same = previous && previous.address.toLowerCase() === address.toLowerCase() && previous.dates.join() === dates.join() && !previous.window === !win;
    if (previous) previous.dead = true;
    var current = job = {
      key: address.toLowerCase() + '|' + range.key, address: address, dates: dates, window: win, range: range,
      progress: {}, replies: {}, failed: {}, running: true, dead: false, paused: false, runId: 0,
      // 同一个地址、同样的日期重新查时(比如今天又结算了几轮), 还没重新拉到的那几天先接着用上一次查到的
      earlier: same ? Object.assign({}, previous.earlier, previous.replies) : {},
      merged: null
    };
    if (same) current.merged = merge(current);
    pull(current, dates);
    return current;
  }
  // 对手在这几天的排行榜里像哪类交易者(和排行榜的"类型"列是同一个判断); 排行榜里没有它就是 UNKNOWN
  function kindOf(range, address) {
    var row = range.row(address);
    return row ? range.styleOf(row).verdict.kind : UNKNOWN;
  }
  function kindName(kind) { return kind === UNKNOWN ? '没判断出来' : calc.STYLE_NAMES[kind]; }

  // ---------- 输入地址 ----------
  function lookupCard(range, address) {
    // 也认备注名和昵称(下拉里有候选), 不用每次去复制 42 位的地址
    var picker = ui.addressInput({ placeholder: '地址, 或者备注名、昵称', value: address || '', 'aria-label': '要查对手方的地址(也认备注名、昵称)' }), input = picker.input;
    var button = h('button', { class: 'btn primary', type: 'button' }, '查看对手方');
    function submit() {
      var got = picker.resolve();
      if (got.error) { PB.toast(got.error, 'bad', 0, true); input.focus(); return; }
      PB.go('/versus/' + got.address);
    }
    button.addEventListener('click', submit);
    input.addEventListener('keydown', function (event) { if (event.key === 'Enter') submit(); });
    var shortcuts = h('div', { class: 'picks', style: { 'margin-top': '10px' } });
    // 下面这几排快捷地址: 查到了昵称、改了备注名时只重画这几排(上面正在填的输入框不动)
    function paintPicks() {
      var groups = [], seen = {};
      function pick(title, list) {
        list = list.filter(function (item) {
          var key = item.toLowerCase();
          if (seen[key] || (address && key === address.toLowerCase())) return false;
          seen[key] = true;
          return true;
        }).slice(0, 6);
        if (!list.length) return;
        PB.data.wantNames(list);
        groups.push(h('span', { class: 'picks' }, h('span', { class: 'muted' }, title),
          list.map(function (item) { return PB.link('/versus/' + item, { class: 'link', title: item }, label(item)); })));
      }
      pick('最近查过', recent());
      pick('观察列表', PB.watch.items.map(function (item) { return item.address; }));
      pick(range.rolling ? '近 ' + range.rolling + 'H 盈利最多' : range.multi ? '这几天盈利最多' : '当天盈利最多', range.rows.slice(0, 3).map(function (row) { return row[0]; }));
      PB.clear(shortcuts);
      groups.forEach(function (group) { shortcuts.appendChild(group); });
      shortcuts.classList.toggle('hidden', !groups.length);
    }
    paintPicks();
    var card = h('section', { class: 'card' },
      h('div', { class: 'lookup' }, input, picker.list, button,
        h('span', { class: 'note' }, '查的是上面所选日期里已经结算的轮次; 数字都是站在这个地址的角度说的')),
      shortcuts);
    card.refresh = function () { ui.keepFocus(shortcuts, paintPicks); };
    return card;
  }

  // ---------- 进度和提示 ----------
  function paintProgress(holder, current, ctx) {
    PB.clear(holder);
    // 进度条按天算: 拉完的天算一整份, 正在拉的那天按它自己的进度算一部分, 还没开始的算 0。
    // 以前是"已完成轮数 / 已知的总轮数", 拉到下一天时总轮数一下子变多, 进度条会往回退
    var done = 0, rounds = 0, working = null, share = 0;
    current.dates.forEach(function (date) {
      var reply = current.progress[date];
      if (!reply) { if (!working) working = date; return; }
      done += reply.done;
      rounds += reply.rounds;
      if (reply.pending > 0) working = date;
      share += reply.pending > 0 && reply.rounds > 0 ? Math.min(1, reply.done / reply.rounds) : reply.pending > 0 ? 0 : 1;
    });
    var fraction = current.dates.length ? share / current.dates.length : 0;
    var merged = current.merged, failedDays = Object.keys(current.failed).sort();
    if (current.running) {
      var position = working ? current.dates.indexOf(working) + 1 : current.dates.length;
      var fresh = current.dates.filter(function (date) { return current.replies[date]; }).length;
      // 多天的: 拉完一天, 下面的结果就先按拉完的这几天更新一次
      var partial = merged && merged.rows.length && current.dates.length > 1
        ? (merged.total.stale ? '下面先显示上一次查到的, 每拉完一天换上新的' : '下面先按拉完的 ' + fresh + ' 天算, 每拉完一天更新一次')
        : null;
      var cancel = h('button', { class: 'btn small', type: 'button', title: '停止继续拉取, 保留已经拉完的日子' }, '停止');
      cancel.addEventListener('click', function () {
        current.paused = true;
        current.running = false;
        current.runId += 1;
        current.merged = merge(current);
        announce(current, 'all');
      });
      holder.appendChild(h('section', { class: 'card' }, h('div', { class: 'progress', role: 'status' },
        h('div', { class: 'addr-row' }, h('b', null, merged ? '正在更新…' : '正在拉取它的成交…'),
          h('span', { class: 'muted' }, (working ? PB.dates.short(working) + ' · ' : '') + '已完成 ' + fmt.int(done) + ' / ' + fmt.int(rounds) + ' 轮' +
            (current.dates.length > 1 ? ' · 第 ' + position + ' / ' + current.dates.length + ' 天' : '')),
          h('span', { class: 'spacer' }), cancel),
        h('div', { class: 'track' }, h('i', { style: { width: Math.max(3, fraction * 100).toFixed(1) + '%' } })),
        partial ? h('div', { class: 'note', 'data-part': 'partial' }, partial) : null,
        h('div', { class: 'note' }, '第一次查一个地址要把它参与过的轮次逐个拉一遍(成交多的地址一天要十几秒到半分钟), 查过的会存下来, 下次直接看。'))));
      return;
    }
    function retryButton(text, cls) {
      var button = h('button', { class: cls, type: 'button' }, text);
      button.addEventListener('click', function () { retryMissing(current); });
      return button;
    }
    var unpulled = missingDays(current).filter(function (date) { return !current.failed[date]; });
    if (!merged || !merged.total.days) {        // 一天也没拉下来
      var halted = current.paused && !failedDays.length;
      holder.appendChild(h('section', { class: 'card' }, ui.empty(halted ? '已停止拉取' : '没能查出来',
        failedDays.length ? current.failed[failedDays[0]] : (halted ? '还没有拉完任何一天, 点下面可以继续拉取。' : ''),
        retryButton(halted ? '继续拉取' : '重试', 'btn'))));
      return;
    }
    var total = merged.total, notes = [];
    if (failedDays.length) {
      var stale = failedDays.filter(function (date) { return current.earlier[date]; });
      notes.push(h('div', { class: 'banner', 'data-part': 'failed-days' }, h('strong', { class: 'loss' }, '有 ' + failedDays.length + ' 天没拉下来'),
        failedDays.map(PB.dates.short).join('、') + '(' + current.failed[failedDays[0]] + ')。' +
          (stale.length === failedDays.length ? '下面这几天用的是上一次查到的。' : stale.length ? '下面的数字不含其中 ' + (failedDays.length - stale.length) + ' 天, 其余的用的是上一次查到的。' : '下面的数字不含这几天, 其余 ' + total.days + ' 天的照常算。'),
        retryButton('重试这 ' + failedDays.length + ' 天', 'btn small')));
    }
    if (unpulled.length) {
      notes.push(h('div', { class: 'banner', 'data-part': 'paused-days' }, h('strong', null, '拉取未完成 · 还有 ' + unpulled.length + ' 天没拉'),
        '下面的数字只包含已拉完的 ' + total.days + ' 天。',
        retryButton('继续拉取这 ' + unpulled.length + ' 天', 'btn small')));
    }
    if (total.failed > 0) {
      var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
      // 有几轮没拉下来: 只重新查有这种轮次的那几天(拉过的轮次服务端存着, 很快), 查的时候先接着显示现在的结果
      retry.addEventListener('click', function () { retry.disabled = true; retry.textContent = '正在重试…'; retryFailedRounds(current); });
      notes.push(h('div', { class: 'banner' }, h('strong', { class: total.online ? 'loss' : '' }, total.online ? '有 ' + fmt.int(total.failed) + ' 轮暂时没拉下来' : '只读模式'),
        total.online
          ? '下面的数字不包含这几轮' + (merged.errors.length ? '(' + merged.errors[0] + ')' : '') + '。'
          : '没有 API Key 或用了 --offline: 只能看以前查过的轮次, 它参与的 ' + fmt.int(total.rounds) + ' 轮里已有 ' + fmt.int(total.done) + ' 轮。',
        total.online ? retry : null));
    }
    if (total.mismatch > 0) {
      notes.push(h('div', { class: 'banner' }, h('strong', null, '有 ' + fmt.int(total.mismatch) + ' 轮可能不完整'),
        '这几轮里接口返回的成交和排行榜的记录对不上(一般是接口漏了几笔), 对手方的数字可能略有出入。'));
    }
    notes.forEach(function (node) { holder.appendChild(node); });
  }

  // ---------- 结果 ----------
  function drawKpis(merged, range) {
    var sums = merged.sums, total = merged.total, rows = merged.rows;
    var others = rows.filter(function (item) { return !item.self; });
    var otherUsd = PB.sum(others, function (item) { return item.usd; });
    var top = others[0], top5 = PB.sum(others.slice(0, 5), function (item) { return item.usd; }), top20 = PB.sum(others.slice(0, 20), function (item) { return item.usd; });
    var api = 0, apiCount = 0, known = 0, knownCount = 0;
    others.forEach(function (item) {
      var flag = PB.flagOf(item.address);
      if (flag == null) return;
      known += item.usd;
      knownCount += 1;
      if (flag === 1) { api += item.usd; apiCount += 1; }
    });
    var kpis = [
      ui.kpi('对手方', fmt.int(sums.peers), '个地址 · 相遇 ' + fmt.int(total.done) + ' 轮 · ' + fmt.int(sums.fills) + ' 笔',
        { title: '和它成交过的不同地址有多少个。吃单的一笔如果同时吃到几笔挂单, 每笔挂单各算一笔。' }),
      ui.kpi('成交额', fmt.compact(sums.usd), '吃单 ' + fmt.pct(sums.usd ? sums.taker / sums.usd : null, 0) + ' · 挂单 ' + fmt.pct(sums.usd ? 1 - sums.taker / sums.usd : null, 0),
        { title: '它在这些轮次里的成交额 ' + fmt.usd(sums.usd) + ' USDT。吃单 = 它主动去成交别人挂的单; 挂单 = 它挂的单被别人吃掉。' }),
      ui.kpi('最大的对手', top ? fmt.pct(otherUsd ? top.usd / otherUsd : null, 1) : '–', top ? label(top.address) + ' · ' + fmt.compact(top.usd) : '',
        { title: '和它成交最多的那个外部对手地址, 占对所有对手(不含自成交)成交额的比例' }),
      ui.kpi('前 5 大对手', fmt.pct(otherUsd ? top5 / otherUsd : null, 1), '前 20 大占 ' + fmt.pct(otherUsd ? top20 / otherUsd : null, 0),
        { title: '对外部对手的成交额集中在少数几个对手身上, 还是分散在很多人身上(不含自成交)' }),
      ui.kpi('对所有对手的输赢', fmt.compact(sums.edge, true), '赢了 ' + fmt.int(sums.won) + ' 个 · 输给 ' + fmt.int(sums.lost) + ' 个',
        { tone: ui.tone(sums.edge), title: '按结算价算, 它和每个对手的成交各赚了还是亏了, 加在一起 ' + fmt.signed(sums.edge) + ' USDT。不含手续费和返佣; 同期它的净盈亏是 ' + fmt.signed(total.pnl) + ' USDT。' }),
      ui.kpi('API 用户对手', knownCount ? fmt.pct(otherUsd ? api / otherUsd : null, 0) : '–',
        knownCount ? '成交额占比 · 已查 ' + fmt.int(knownCount) + ' 个里有 ' + fmt.int(apiCount) + ' 个' : (PB.flagInfo.state === 'ok' || PB.flagInfo.browser === 'running' ? '正在查…' : '还没有查到标记, 见"设置"'),
        { title: '它与外部对手(不含自成交)的成交额里有多少是和 API 用户做的。目前查明的对手覆盖了 ' + fmt.pct(otherUsd ? known / otherUsd : null, 0) + '。' })
    ];
    return h('div', { class: 'kpis' }, kpis);
  }

  // 地址一行一个复制下来(粘到观察列表、查询窗口里都认)
  function copyAddresses(items, what) {
    if (!items.length) return;
    PB.copy(items.map(function (item) { return item.address; }).join('\n'), '已复制 ' + fmt.int(items.length) + ' 个' + what + '的地址, 一行一个');
  }
  // all: 这一边的全部对手(按输赢的金额排好), 卡片上默认列前几个并支持勾选复制与展开更多; 标题行保留复制全部
  function rankCard(title, sub, all, cls, emptyText, what, store, onRedraw, scopeKey) {
    store = store || { picked: new Set(), limit: RANK_SHOWN, lastAddr: null };
    scopeKey = scopeKey || 'rk';
    var valid = new Set(all.map(function (item) { return item.address.toLowerCase(); }));
    store.picked.forEach(function (key) { if (!valid.has(key)) store.picked.delete(key); });

    var limit = Math.max(RANK_SHOWN, store.limit || RANK_SHOWN);
    var items = all.slice(0, limit), top = items.length ? Math.abs(items[0].edge) : 0;
    // 勾选只留这里列出来的: 逐天读到数据后榜单会重排, 勾过的对手可能排到列出的范围外面去了, "复制已选"不能复制看不见的
    var shownKeys = new Set(items.map(function (item) { return item.address.toLowerCase(); }));
    store.picked.forEach(function (key) { if (!shownKeys.has(key)) store.picked.delete(key); });
    var rowRefs = [];
    var allCb = null, copyPicked = null;

    function pickedItems() {
      return all.filter(function (item) { return store.picked.has(item.address.toLowerCase()); });
    }
    function syncSelection() {
      var shownPicked = 0;
      rowRefs.forEach(function (ref) {
        var on = store.picked.has(ref.key);
        ref.cb.checked = on;
        ref.row.classList.toggle('is-picked', on);
        if (on) shownPicked++;
      });
      var totalPicked = store.picked.size;
      if (allCb) {
        allCb.checked = items.length > 0 && shownPicked === items.length;
        allCb.indeterminate = (shownPicked > 0 && shownPicked < items.length) || (totalPicked > 0 && shownPicked < items.length);
      }
      if (copyPicked) {
        copyPicked.classList.toggle('hidden', totalPicked === 0);
        copyPicked.textContent = '复制已选 ' + fmt.int(totalPicked) + ' 个';
      }
    }
    function applyToggle(idx, nextOn, shift) {
      var anchorIdx = -1;
      if (shift && store.lastAddr) {
        for (var j = 0; j < items.length; j++) {
          if (items[j].address.toLowerCase() === store.lastAddr) { anchorIdx = j; break; }
        }
      }
      if (shift && anchorIdx >= 0) {
        var lo = Math.min(anchorIdx, idx), hi = Math.max(anchorIdx, idx);
        for (var k = lo; k <= hi; k++) {
          var rk = items[k].address.toLowerCase();
          if (nextOn) store.picked.add(rk); else store.picked.delete(rk);
        }
      } else {
        var key = items[idx].address.toLowerCase();
        if (nextOn) store.picked.add(key); else store.picked.delete(key);
      }
      store.lastAddr = items[idx].address.toLowerCase();
      syncSelection();
    }

    var body = null;
    if (items.length) {
      var list = h('div', { class: 'rank-list' }, items.map(function (item, idx) {
        var key = item.address.toLowerCase();
        var cb = h('input', {
          class: 'rank-pick-cb',
          type: 'checkbox',
          'data-keep': scopeKey + '-cb-' + key,
          'aria-label': '勾选 ' + (PB.nameOf(item.address) || fmt.short(item.address))
        });
        cb.checked = store.picked.has(key);
        cb.addEventListener('click', function (ev) {
          applyToggle(idx, cb.checked, ev.shiftKey);
        });
        var track = h('span', { class: 'track', title: '成交额 ' + fmt.usd(item.usd) + ' USDT · ' + fmt.int(item.fills) + ' 笔（点击可勾选）' },
          h('i', { class: cls, style: { width: (top ? Math.abs(item.edge) / top * 100 : 0).toFixed(1) + '%' } }));
        var figure = h('span', { class: 'figure', title: '点击可勾选或取消勾选此地址' }, ui.pnl(item.edge));
        var onQuickToggle = function (ev) {
          if (ev.shiftKey && window.getSelection) {
            try { window.getSelection().removeAllRanges(); } catch (_) {}
          }
          applyToggle(idx, !store.picked.has(key), ev.shiftKey);
        };
        track.addEventListener('click', onQuickToggle);
        figure.addEventListener('click', onQuickToggle);
        var row = h('div', { class: 'rank-row' + (cb.checked ? ' is-picked' : '') },
          cb,
          ui.address(item.address, { star: false }),
          track,
          figure);
        rowRefs.push({ key: key, cb: cb, row: row });
        return row;
      }));

      var footer = null;
      if (all.length > RANK_SHOWN && onRedraw) {
        var btns = [];
        if (limit < all.length && limit < 50) {
          var nextLimit = Math.min(all.length, limit < 20 ? 20 : 50);
          var moreBtn = h('button', { class: 'btn small ghost', type: 'button', 'data-keep': scopeKey + '-more' },
            '展开看前 ' + fmt.int(nextLimit) + '（共 ' + fmt.int(all.length) + '）');
          moreBtn.addEventListener('click', function () {
            store.limit = nextLimit;
            PB.data.wantNames(all.slice(0, nextLimit).map(function (it) { return it.address; }));
            onRedraw();
          });
          btns.push(moreBtn);
        }
        if (limit > RANK_SHOWN) {
          var foldBtn = h('button', { class: 'btn small ghost', type: 'button', 'data-keep': scopeKey + '-fold' }, '收起前 ' + RANK_SHOWN);
          foldBtn.addEventListener('click', function () {
            store.limit = RANK_SHOWN;
            // 收起后只保留仍可见的前 N 项的勾选，避免隐藏项残留导致“复制已选”默默复制折叠掉的地址
            var kept = new Set(all.slice(0, RANK_SHOWN).map(function (it) { return it.address.toLowerCase(); }));
            store.picked.forEach(function (k) { if (!kept.has(k)) store.picked.delete(k); });
            store.lastAddr = null;
            onRedraw();
          });
          btns.push(foldBtn);
        }
        if (btns.length) footer = h('div', { class: 'rank-more' }, btns);
      }
      body = footer ? h('div', null, list, footer) : list;
    } else {
      body = h('p', { class: 'note' }, emptyText);
    }

    var card = ui.card(title, sub, body);
    if (all.length) {
      allCb = h('input', { class: 'rank-pick-cb', type: 'checkbox', 'data-keep': scopeKey + '-all', 'aria-label': '全选本栏已列出的地址' });
      allCb.addEventListener('change', function () {
        if (allCb.checked) {
          items.forEach(function (it) { store.picked.add(it.address.toLowerCase()); });
        } else {
          store.picked.clear();
        }
        store.lastAddr = null;
        syncSelection();
      });
      var allLabel = h('label', { class: 'rank-pick-all', title: '全选或取消全选本栏当前列出的 ' + fmt.int(items.length) + ' 个地址（支持 Shift 连选）' }, allCb, '全选');
      copyPicked = h('button', { class: 'btn small primary rank-copy-picked hidden', type: 'button', title: '复制当前勾选的地址，按金额从大到小，一行一个' }, '复制已选 0 个');
      copyPicked.addEventListener('click', function () {
        var picked = pickedItems();
        if (picked.length) copyAddresses(picked, '已选的' + what);
      });
      var copy = h('button', { class: 'btn small', type: 'button', title: '把' + what + '的全部 ' + fmt.int(all.length) + ' 个地址复制下来(不只是这里列出的), 按金额从大到小, 一行一个' },
        (all.length > items.length ? '复制全部 ' : '复制这 ') + fmt.int(all.length) + ' 个地址');
      copy.addEventListener('click', function () { copyAddresses(all, what); });
      card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' }, allLabel, copyPicked, copy));
      syncSelection();
    }
    return card;
  }

  function columns(merged, range) {
    var total = merged.sums.usd, biggest = merged.rows.length ? merged.rows[0].usd : 0;
    function when(item) { return range.multi || range.rolling ? fmt.dateTime(item.last, range.offsetFor(item.last)) : fmt.clockSeconds(item.last, range.offsetFor(item.last)); }
    return [
      { key: 'address', title: '对手方', align: 'left', cls: 'left', sticky: true, cell: function (item) {
        return h('span', { class: 'addr-row' }, ui.address(item.address), item.self ? h('span', { class: 'chip', title: '吃到了自己挂的单; 两条腿各算一次成交额' }, '自成交') : null);
      } },
      { key: 'kind', title: '类型', sort: true, align: 'left', cls: 'left', tip: '这个对手像哪类交易者: 和排行榜的"类型"列是同一个判断(按它在所选日期里的成交行为推断)', cell: function (item) {
        var row = range.row(item.address);
        return row ? ui.kindTag(range, row) : h('span', { class: 'muted', title: '所选日期的排行榜里没有它, 判断不了' }, '–');
      } },
      { key: 'usd', title: '成交额', sort: true, tip: '它和这个对手之间成交的金额(USDT)', cell: function (item) { return fmt.usd(item.usd); } },
      { key: 'share', title: '占比', sort: true, align: 'left', cls: 'left num', tip: '占它全部成交额的比例; 条的长度是和最大的那个对手比', cell: function (item) {
        return h('span', { class: 'addr-row' }, ui.mini(biggest ? item.usd / biggest : 0), fmt.pct(total ? item.usd / total : null, 1));
      } },
      { key: 'shares', title: '份额', sort: true, tip: '它和这个对手之间成交了多少份(每份结算时值 1 USDT 或 0)', cell: function (item) { return fmt.usd(item.shares, 0); } },
      { key: 'fills', title: '笔数', sort: true, cell: function (item) { return fmt.int(item.fills); } },
      { key: 'rounds', title: '相遇轮数', sort: true, tip: '有多少轮里它俩成交过', cell: function (item) { return fmt.int(item.rounds); } },
      { key: 'taker', title: '它吃单占比', sort: true, tip: '它俩的成交里, 有多少是它主动去吃对方挂的单(其余是对方来吃它挂的单)', cell: function (item) { return fmt.part(item.usd ? item.taker / item.usd : null, 0); } },
      { key: 'buy', title: '它买入', sort: true, tip: '和这个对手成交时它买入的金额', cell: function (item) { return item.buy ? fmt.usd(item.buy) : h('span', { class: 'muted' }, '–'); } },
      { key: 'sell', title: '它卖出', sort: true, tip: '和这个对手成交时它卖出的金额', cell: function (item) { return item.sell ? fmt.usd(item.sell) : h('span', { class: 'muted' }, '–'); } },
      { key: 'edge', title: '它对这个对手的输赢', sort: true, tip: '按结算价算, 它和这个对手的成交赚了还是亏了(不含手续费和返佣)。对方对它的输赢正好相反。', cell: function (item) { return ui.pnl(item.edge); } },
      { key: 'last', title: '最近成交', sort: true, cell: when }
    ];
  }
  function kindRank(kind) { var at = calc.STYLE_KINDS.indexOf(kind); return at < 0 ? null : at; }
  function listRows(merged) {
    var query = state.query.trim().toLowerCase(), total = merged.sums.usd;
    var rows = merged.rows.filter(function (item) {
      if (state.filter === 'api' && PB.flagOf(item.address) !== 1) return false;
      if (state.filter === 'human' && PB.flagOf(item.address) !== 0) return false;
      if (state.filter === 'watch' && !PB.watch.has(item.address)) return false;
      if (state.filter === 'won' && !(item.edge > 0)) return false;
      if (state.filter === 'lost' && !(item.edge < 0)) return false;
      if (state.kind !== 'all' && item.kind !== state.kind) return false;
      if (!query) return true;
      return item.address.toLowerCase().indexOf(query) >= 0 || PB.nameText(item.address).indexOf(query) >= 0;
    });
    function value(item) {
      if (state.sort === 'share') return item.usd;
      if (state.sort === 'taker') return item.usd ? item.taker / item.usd : null;
      if (state.sort === 'kind') return kindRank(item.kind);
      return item[state.sort] == null ? null : item[state.sort];
    }
    var sign = state.dir === 'asc' ? 1 : -1;
    rows.sort(function (a, b) {
      var x = value(a), y = value(b);
      if (x == null || y == null) return x == null && y == null ? b.usd - a.usd : x == null ? 1 : -1;
      return (x - y) * sign || b.usd - a.usd;
    });
    return rows;
  }
  function exportCsv(current, merged, rows, range) {
    var total = merged.sums.usd;
    function money(micro) { return (micro / PB.MICRO).toFixed(2); }
    function flag(address) { var value = PB.flagOf(address); return value === 1 ? '是' : value === 0 ? '否' : value === 2 ? '未找到' : '未知'; }
    // 文件里写明: 哪个地址、哪几天、对手方哪几天没拉下来、有几轮暂时没拉下来(这些都不在这份数里)
    var failedDays = Object.keys(current.failed).sort(), lostRounds = (merged.total && merged.total.failed) || 0;
    var info = PB.rangeNotes(range, [
      ['地址', current.address],
      failedDays.length ? ['对手方没拉下来的日子(不在这份数里)', failedDays.map(function (date) { return date + '(' + current.failed[date] + ')'; }).join('; ')] : null,
      lostRounds ? ['暂时没拉下来的轮次', lostRounds + ' 轮(不在这份数里)'] : null,
      ['对手数', rows.length + ' 个'],
      ['昵称或备注名一栏', '有你起的备注名就写备注名(私人的), 没有就写平台昵称']
    ]);
    var spanTag = range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '');
    PB.csv(PB.partialName('对手方-' + PB.fileTag() + current.address.slice(0, 10) + '-' + spanTag + '.csv',
      info.partial || failedDays.length > 0 || lostRounds > 0),
      ['对手方地址', '昵称或备注名', 'API用户', '类型', '成交额', '占比', '笔数', '相遇轮数', '它吃单金额', '它挂单金额', '它买入金额', '它卖出金额', '份额', '它对这个对手的输赢', '最近成交(Unix秒)'],
      rows.map(function (item) {
        return [item.address, PB.nameOf(item.address) || '', flag(item.address), item.kind === UNKNOWN ? '' : calc.STYLE_NAMES[item.kind], money(item.usd), total ? (item.usd / total * 100).toFixed(2) + '%' : '',
          item.fills, item.rounds, money(item.taker), money(item.maker), money(item.buy), money(item.sell), money(item.shares), money(item.edge), item.last];
      }), info.notes);
  }
  function drawTable(holder, current, merged, range, ctx) {
    var rows = listRows(merged), from = (Math.min(state.page, Math.max(1, Math.ceil(rows.length / state.size))) - 1) * state.size;
    var slice = rows.slice(from, from + state.size);
    PB.data.wantNames(slice.map(function (item) { return item.address; }));
    PB.clear(holder);
    if (!rows.length) {
      var byFlag = state.filter === 'api' || state.filter === 'human', guide = null;
      if (byFlag) {
        guide = h('button', { class: 'btn', type: 'button' }, '怎么查 API 用户?');
        guide.addEventListener('click', function () { PB.openFlagGuide(); });
      }
      holder.appendChild(ui.empty('没有符合条件的对手', byFlag ? '这个筛选只认已经查明标记的地址。标记自动查不了的时候, 可以照引导自己查了再导入。' : '换个筛选条件、类型或清空搜索再试试。', guide));
      return;
    }
    holder.appendChild(ui.table({
      columns: [{ key: 'rank', title: '#', align: 'center', cls: 'center rank', tip: '按成交额排的名次', cell: function (item) { return String(item.rank); } }].concat(columns(merged, range), [{
        // 点整行也能打开; 这个按钮让只用键盘的人也打得开
        key: 'detail', title: '', align: 'left', cls: 'left nowrap', cell: function (item) {
          var button = h('button', { class: 'btn small', type: 'button', title: '看它俩每一轮的成交' }, '明细');
          button.addEventListener('click', function () { openPeer(item, current, range); });
          return button;
        }
      }]),
      rows: slice, offset: from, stickyHead: true,
      sort: { key: state.sort, dir: state.dir },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc';
        else { state.sort = key; state.dir = 'desc'; }
        state.page = 1;
        drawTable(holder, current, merged, range, ctx);
      },
      onRow: function (item) { openPeer(item, current, range); },
      rowClass: function (item) { return PB.watch.has(item.address) ? 'is-watch' : ''; }
    }));
    holder.appendChild(ui.pager(rows.length, state, function (sizeChanged) {
      if (sizeChanged) persist();
      drawTable(holder, current, merged, range, ctx);
    }));
  }

  // 按对手的交易类型合计: 它和每一类对手成交了多少、输赢多少。点一行, 下面的表只看这一类(再点一次看全部)
  function kindCard(merged, onPick) {
    var groups = calc.peerKinds(merged.rows), total = PB.sum(groups, function (group) { return group.usd; });
    var body = ui.table({
      columns: [
        { key: 'kind', title: '对手的类型', align: 'left', cls: 'left', cell: function (group) {
          var name = kindName(group.kind);
          return h('span', { title: state.kind === group.kind ? '下面的表正在只看' + name + ', 再点一次看全部' : '点一下, 下面的表只看' + name }, name);
        } },
        { key: 'peers', title: '对手', cell: function (group) { return fmt.int(group.peers); } },
        { key: 'usd', title: '成交额', align: 'left', cls: 'left num', tip: '它和这一类对手成交的金额, 占它和别人(不含自成交)全部成交额的比例', cell: function (group) {
          return h('span', { class: 'addr-row' }, ui.mini(total ? group.usd / total : 0), fmt.compact(group.usd) + ' · ' + fmt.pct(total ? group.usd / total : null, 0));
        } },
        { key: 'edge', title: '它的输赢', tip: '按结算价算, 它和这一类对手的成交合计赚了还是亏了(不含手续费和返佣)', cell: function (group) { return ui.pnl(group.edge); } },
        { key: 'split', title: '赢 / 输', tip: '这一类对手里, 它赢了几个、输给几个', cell: function (group) { return fmt.int(group.won) + ' / ' + fmt.int(group.lost); } }
      ],
      rows: groups,
      onRow: function (group) { onPick(group.kind); },
      rowClass: function (group) { return state.kind === group.kind ? 'is-picked' : ''; }
    });
    return ui.card('对各类交易者的输赢', '对手像哪类交易者, 和排行榜的"类型"列是同一个判断 · 点一行, 下面的表只看这一类', body);
  }

  // ---------- 结果区 ----------
  // 架子(工具栏、搜索框、筛选)每次查询只搭一次: 多天的逐天出结果、查到昵称和标记时只重画里面的数, 正在打的字、焦点、筛选都不动
  var frame = null;
  function paintResult(holder, current, range, ctx) {
    var merged = current.merged;
    if (!merged || !merged.rows.length) {
      frame = null;
      PB.clear(holder);
      if (!merged || current.running) return;
      holder.appendChild(h('section', { class: 'card' }, ui.empty(range.label() + ' 没有它的对手方数据',
        merged.total.rounds ? '它参与过的轮次还没有拉下来。' : (range.rows.length ? '这个地址在所选日期里没有已结算的成交。把日期范围放宽(比如近 7 天)再看看。' : '所选日期还没有已结算的数据, 先到排行榜拉取数据。'))));
      return;
    }
    if (!frame || frame.current !== current || frame.holder !== holder) frame = buildFrame(holder, current, range, ctx);
    ui.keepFocus(holder, function () { frame.update(merged); });
  }
  function buildFrame(holder, current, range, ctx) {
    PB.clear(holder);
    var self = { current: current, holder: holder, merged: null };
    var kpis = h('div'), flowBox = h('div'), notable = h('div'), hoursBox = h('div'), ranks = h('div'), kinds = h('div'), table = h('div', { class: 'versus-list' }), count = h('span', { class: 'muted' });
    // 不看表格挂没挂到页面上: 按返回键回来时数据是现成的, 表格是在页面挂上去之前画的(以前这里一跳过, 就只剩"共 N 个"、表格空着)
    function redrawTable() { if (self.merged) { drawTable(table, current, self.merged, range, ctx); syncFlow(); } }
    var later = PB.debounce(redrawTable, 180);
    var search = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '筛选地址、昵称或备注名', value: state.query, 'aria-label': '筛选对手方', 'data-keep': 'search' });
    search.addEventListener('input', function () { state.query = search.value; state.page = 1; later(); });
    var kindSelect = ui.select([{ value: 'all', label: '全部类型' }].concat(calc.STYLE_KINDS.concat([UNKNOWN]).map(function (kind) { return { value: kind, label: kindName(kind) }; })),
      state.kind, function (value) { pickKind(value); }, '按对手的交易类型筛选');
    kindSelect.setAttribute('data-keep', 'kind');
    function paintKinds() { if (self.merged) PB.clear(kinds).appendChild(kindCard(self.merged, function (kind) { pickKind(state.kind === kind ? 'all' : kind, true); })); }
    // 换了只看哪一类: 只重画下面的表和"对各类交易者的输赢"上标出来的那一行; 从那张表上点的, 表在下面看不到的话滚过去
    function pickKind(kind, fromCard) {
      state.kind = kind;
      state.page = 1;
      kindSelect.value = kind;
      redrawTable();
      ui.keepFocus(kinds, paintKinds);
      var list = table.closest('section');
      if (fromCard && kind !== 'all' && list && list.getBoundingClientRect().top > window.innerHeight - 80) {
        var still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
        list.scrollIntoView({ block: 'start', behavior: still ? 'auto' : 'smooth' });
      }
    }
    var exportButton = h('button', { class: 'btn', type: 'button', title: '把当前筛选出来的全部对手导出成 CSV', 'data-keep': 'export' }, '导出 CSV');
    exportButton.addEventListener('click', function () { if (self.merged) exportCsv(current, self.merged, listRows(self.merged), range); });
    // 复制地址: 当前筛选出来的全部对手(所有页, 按表格现在的排序), 自成交那一行(它自己)不算
    var copyButton = h('button', { class: 'btn', type: 'button', title: '把当前筛选出来的全部对手的地址复制下来(所有页, 按表格现在的排序), 一行一个', 'data-keep': 'copy' }, '复制地址');
    copyButton.addEventListener('click', function () {
      if (!self.merged) return;
      var rows = listRows(self.merged).filter(function (item) { return !item.self; });
      if (rows.length) copyAddresses(rows, '对手');
      else PB.toast('没有可复制的地址', 'bad', 0, true);
    });
    var filters = ui.seg([{ value: 'all', label: '全部' }, { value: 'api', label: 'API 用户', title: '只列已经查明是 API 用户的' }, { value: 'human', label: '非 API', title: '只列已经查明不是 API 用户的' },
      { value: 'watch', label: '观察列表' }, { value: 'won', label: '它赢的' }, { value: 'lost', label: '它输的' }],
      state.filter, function (value) { state.filter = value; state.page = 1; redrawTable(); }, '筛选对手方');  // 筛选影响下面的表格和上面的资金流向图
    holder.appendChild(kpis);
    holder.appendChild(flowBox);
    holder.appendChild(notable);
    holder.appendChild(hoursBox);
    holder.appendChild(ranks);
    holder.appendChild(kinds);
    holder.appendChild(h('section', { class: 'card flush' },
      h('div', { class: 'toolbar' }, h('h2', { style: { 'font-size': '14px' } }, '全部对手方'), count, filters, kindSelect, search, h('span', { class: 'spacer' }), copyButton, exportButton),
      table));
    holder.appendChild(ui.help('这些数字是怎么算的', [
      ['对手方', '每一笔成交都正好有两方: 吃单的一方, 和被它吃到的某一笔挂单。它吃单时, 对手是被吃到的每一笔挂单; 它挂单时, 对手是来吃单的那个地址。'],
      ['成交额', '它和这个对手之间成交的金额。全部对手加起来就是它自己的成交额(买入 + 卖出)。'],
      ['输赢', '按这一轮的结算结果算: 买入的那部分 = 份数 × 兑付 − 花的钱, 卖出的那部分 = 收的钱 − 份数 × 兑付。两方之间是零和的, 它赚的就是对方亏的。'],
      ['和净盈亏的关系', '对所有对手的输赢加起来, 再扣掉它付的手续费、加上它拿的返佣, 就是它在这些轮次里的净盈亏。以份额收付的手续费和返佣在这里要按结算价折算, 所以用排行榜里的"手续费""返佣"两列(按成交价折算)去加减, 会差一点。'],
      ['类型', '对手像哪类交易者(做市商、散户……), 和排行榜的"类型"列是同一个判断: 按这个对手自己在所选日期里的成交行为推断, 不是平台标的身份。所选日期的排行榜里没有它的, 算"没判断出来"。'],
      ['API 用户', '在 Predict 开通了程序化下单的账户, 多半是机器人或做市程序。这个标记来自 predict.fun 网站, 查不到的时候显示为未知; 右上角"设置"里有一步一步自己查的引导。'],
      ['范围', '只包含已经结算的轮次。正在进行的这一轮, 可以在"实时监控"的成交动态里看每一笔的对手。多天的一天一天地拉, 拉完一天先按拉完的这几天算。选"近 24H"的只算过去 24 小时里开始的轮次, 跨着零点也不会多算。']
    ]));
    // 资金流向图: 宽屏上默认展开、手机上默认收起(两种屏幕各记各的); 收着的时候不画
    var flowCard = null, flowView = null;
    function flowOpen() {
      var saved = PB.store.get('versus-flow', {}), which = PB.narrow() ? 'phone' : 'wide';
      return saved[which] == null ? !PB.narrow() : !!saved[which];
    }
    function paintFlow(merged) {
      if (!flowCard) {
        var toggle = h('button', { class: 'btn small', type: 'button' }), body = h('div', { class: 'flow-body' });
        flowCard = ui.card('资金流向图', '它和对手之间钱往哪边走: 左边的付钱给它(它卖给对方), 右边的收了它的钱(它从对方买) · 线越粗成交额越大, 颜色是它赢还是输', body);
        flowCard.classList.add('flow-card');
        flowCard.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' }, toggle));
        var sync = function () {
          var open = flowOpen();
          toggle.textContent = open ? '收起' : '展开';
          toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
          body.classList.toggle('hidden', !open);
          if (open && !flowView && self.merged) {
            flowView = makeFlow(current, self, range, ctx, flowPick(self.merged), flowNote());
            flowKey = [state.filter, state.kind, state.query.trim()].join('|');
            body.appendChild(flowView.root);
          }
        };
        toggle.addEventListener('click', function () {
          var saved = PB.store.get('versus-flow', {});
          saved[PB.narrow() ? 'phone' : 'wide'] = !flowOpen();
          PB.store.set('versus-flow', saved);
          sync();
        });
        flowBox.appendChild(flowCard);
        flowCard.sync = sync;
      }
      if (flowView) flowView.update(flowRows(flowPick(merged)), flowNote());
      else flowCard.sync();
    }
    // 图跟着下面表格的筛选走(API 用户、观察列表、它赢的 / 输的、类型、搜索): 筛了的话只画筛出来的, 上面那句写明
    var FILTER_NAMES = { api: 'API 用户', human: '非 API', watch: '观察列表里的', won: '它赢的', lost: '它输的' };
    function filtering() { return state.filter !== 'all' || state.kind !== 'all' || !!state.query.trim(); }
    function flowPick(merged) { return filtering() ? listRows(merged) : merged.rows; }
    function flowNote() {
      if (!filtering()) return null;
      var parts = [];
      if (state.filter !== 'all') parts.push(FILTER_NAMES[state.filter] || state.filter);
      if (state.kind !== 'all') parts.push(kindName(state.kind));
      if (state.query.trim()) parts.push('搜"' + state.query.trim() + '"');
      return '只画了下面表格筛出来的对手(' + parts.join(' · ') + ')';
    }
    var flowKey = '';
    function syncFlow(force) {
      if (!flowView || !self.merged) return;
      var key = [state.filter, state.kind, state.query.trim()].join('|');
      if (!force && key === flowKey) return;
      flowKey = key;
      flowView.update(flowRows(flowPick(self.merged)), flowNote());
    }
    var rankState = {
      winners: { picked: new Set(), limit: RANK_SHOWN, lastAddr: null },
      losers: { picked: new Set(), limit: RANK_SHOWN, lastAddr: null }
    };
    function paintRanks(merged) {
      var others = merged.rows.filter(function (item) { return !item.self; });
      var winners = others.filter(function (item) { return item.edge > 0; }).sort(function (a, b) { return b.edge - a.edge; });
      var losers = others.filter(function (item) { return item.edge < 0; }).sort(function (a, b) { return a.edge - b.edge; });
      var onRedraw = function () { if (self.merged) paintRanks(self.merged); };
      ui.keepFocus(ranks, function () {
        PB.clear(ranks).appendChild(h('div', { class: 'cols-2' },
          rankCard('它从谁身上赚得最多', '按结算价算, 不含手续费和返佣', winners, 'bg-gain', '没有赚到钱的对手。', '它赢了的对手', rankState.winners, onRedraw, 'win'),
          rankCard('它输给谁最多', '同上; 条的长度是输赢的金额', losers, 'bg-loss', '没有输过钱的对手。', '它输给的对手', rankState.losers, onRedraw, 'lose')));
      });
      return winners.slice(0, rankState.winners.limit).concat(losers.slice(0, rankState.losers.limit)).map(function (item) { return item.address; });
    }
    function paintSidePanels(merged) {
      PB.clear(notable).appendChild(notableCard(merged, current, range));
      return paintRanks(merged);
    }
    self.update = function (merged) {
      self.merged = merged;
      var others = merged.rows.filter(function (item) { return !item.self; });
      PB.data.wantFlags(others.slice(0, 80).map(function (item) { return item.address; }));     // 成交额靠前的对手都查一下是不是 API 用户
      PB.data.wantNames(paintSidePanels(merged));
      PB.clear(kpis).appendChild(drawKpis(merged, range));
      paintFlow(merged);
      var hoursCard = peerHoursCard(merged, current, range);
      PB.clear(hoursBox);
      if (hoursCard) hoursBox.appendChild(hoursCard);
      paintKinds();
      count.textContent = '共 ' + fmt.int(merged.rows.length) + ' 个 · 点一行看逐轮的往来';
      redrawTable();
    };
    self.refreshFlags = function () {
      if (!self.merged) return;
      PB.clear(kpis).appendChild(drawKpis(self.merged, range));
      paintSidePanels(self.merged);
      redrawTable();
      if (flowView && (state.filter === 'api' || state.filter === 'human')) syncFlow(true);
    };
    return self;
  }

  // ---------- 值得注意的往来: 按几条规则从全部对手里挑出来的提示(规则见 data.js 的 calc.notablePeers) ----------
  // 每一组先列前几个, 点"看全部 N 个"在原来的地方展开(以前每组列 5 个、一组一组往下排, 手机上光这一张卡片就有四屏半)
  var NOTABLE_MOST = 50, notableOpen = new Set();       // 展开了最多列几个; 展开着的组(地址 + 组名): 数据更新、重画时照样展开
  function notableCard(merged, current, range) {
    var rounds = merged.total.done, found = calc.notablePeers(merged.rows, rounds), rule = calc.NOTABLE;
    var first = PB.narrow() ? 2 : 3;       // 每一组先列几个
    var groups = [
      { key: 'regular', title: '几乎每轮都碰到', tip: '它参与的轮次里 ' + fmt.pct(rule.regularShare, 0) + ' 以上(至少 ' + rule.regularRounds + ' 轮)都和这个对手成交: 多半是它主要的对家, 比如常驻的做市商',
        text: function (row) { return fmt.int(row.rounds) + ' 轮(占 ' + fmt.pct(row.rounds / rounds, 0) + ') · 成交额 ' + fmt.compact(row.usd) + ' · 它的输赢 '; } },
      { key: 'beats', title: '它几乎总是赢的', tip: '相遇至少 ' + rule.sidedRounds + ' 轮、' + fmt.pct(rule.sidedShare, 0) + ' 以上是它赢, 赢的钱也不少: 它从这些对手身上稳定地赚钱',
        text: function (row) { return '相遇 ' + fmt.int(row.won + row.lost) + ' 轮赢了 ' + fmt.int(row.won) + ' 轮 · 成交额 ' + fmt.compact(row.usd) + ' · 它赢了 '; } },
      { key: 'beaten', title: '它几乎总是输给的', tip: '相遇至少 ' + rule.sidedRounds + ' 轮、' + fmt.pct(rule.sidedShare, 0) + ' 以上是它输, 输的钱也不少: 这些对手稳定地从它身上赚钱',
        text: function (row) { return '相遇 ' + fmt.int(row.won + row.lost) + ' 轮输了 ' + fmt.int(row.lost) + ' 轮 · 成交额 ' + fmt.compact(row.usd) + ' · 它输了 '; } },
      { key: 'wash', title: '来回对做、几乎不输不赢', tip: '又买又卖(买、卖各占 ' + fmt.pct(rule.washSide, 0) + ' 以上), 输赢不到成交额的 ' + fmt.pct(rule.washEdge, 0) + ': 可能是对倒刷量, 也可能只是两个做市程序互相成交, 要看逐轮的往来',
        text: function (row) { return '买 ' + fmt.compact(row.buy) + ' / 卖 ' + fmt.compact(row.sell) + ' · ' + fmt.int(row.rounds) + ' 轮 · 它的输赢 '; } },
      { key: 'big', title: '成交额集中在一个对手身上', tip: '它和别人的成交额里 ' + fmt.pct(rule.bigShare, 0) + ' 以上是和这一个对手做的',
        text: function (row) { return '占 ' + fmt.pct(found.total ? row.usd / found.total : null, 0) + ' · 成交额 ' + fmt.compact(row.usd) + ' · 它的输赢 '; } }
    ];
    var body = h('div', { class: 'notable' }), any = false;
    function line(group, row) {
      var detail = h('button', { class: 'btn small', type: 'button', title: '它俩每一轮的成交' }, '逐轮往来');
      detail.addEventListener('click', function () { openPeer(row, current, range); });
      return h('div', { class: 'notable-row' }, ui.address(row.address, { star: false }), h('span', { class: 'notable-text' }, group.text(row), ui.pnl(row.edge)), detail);
    }
    function groupBox(group, list) {
      var id = current.address.toLowerCase() + ' ' + group.key, rows = h('div');
      function paint() {
        var open = notableOpen.has(id), few = calc.firstFew(list, first), shown = open ? list.slice(0, NOTABLE_MOST) : few;
        PB.data.wantNames(shown.map(function (row) { return row.address; }));
        PB.clear(rows);
        shown.forEach(function (row) { rows.appendChild(line(group, row)); });
        if (few.length === list.length) return;
        if (open && list.length > NOTABLE_MOST) rows.appendChild(h('p', { class: 'note' }, '只列前 ' + NOTABLE_MOST + ' 个, 其余的在下面的表里按相遇轮数、输赢排着看'));
        var more = h('button', { class: 'link small', type: 'button', 'data-keep': 'more', 'aria-expanded': String(open) }, open ? '收起 ▴' : '看全部 ' + fmt.int(list.length) + ' 个 ▾');
        more.addEventListener('click', function () {
          if (open) notableOpen.delete(id); else notableOpen.add(id);
          ui.keepFocus(rows, paint);
        });
        rows.appendChild(h('p', { class: 'notable-more' }, more));
      }
      paint();
      // 这一组合起来它赢了还是输了多少; 整组的地址可以一下复制走(粘到观察列表、查 API 用户的窗口里都认)
      var groupEdge = list.reduce(function (sum, row) { return sum + row.edge; }, 0);
      var copy = h('button', { class: 'btn small', type: 'button', title: '把这一组全部 ' + fmt.int(list.length) + ' 个对手的地址复制下来(不只是列出来的), 一行一个' }, '复制地址');
      copy.addEventListener('click', function () { copyAddresses(list, '"' + group.title + '"里的对手'); });
      return h('div', { class: 'notable-group', 'data-group': group.key },
        h('div', { class: 'notable-head' }, h('h3', null, group.title, h('span', { class: 'muted' }, ' · ' + fmt.int(list.length) + ' 个 · ', h('span', { class: 'wide-only' }, '它的输赢'), '合计 '), ui.pnl(groupEdge)), copy),
        h('p', { class: 'note' }, group.tip), rows);
    }
    groups.forEach(function (group) {
      var list = found[group.key];
      if (!list.length) return;
      any = true;
      body.appendChild(groupBox(group, list));
    });
    if (found.self) {
      any = true;
      body.appendChild(h('div', { class: 'notable-group', 'data-group': 'self' }, h('h3', null, '吃到了自己挂的单(自成交)'),
        h('p', { class: 'note' }, '它和自己成交了 ' + fmt.int(found.self.fills) + ' 笔、' + fmt.int(found.self.rounds) + ' 轮, 成交额 ' + fmt.compact(found.self.usd) +
          '(两条腿各算一次)。偶尔有是正常的(挂单和吃单碰上了); 很多的话, 可能是在刷成交量。')));
    }
    if (!any) {
      body.appendChild(h('p', { class: 'note' }, '没发现特别值得注意的对手: 没有几乎每轮都碰到的、总是赢或总是输的、来回对做输赢接近 0 的、成交额集中在一个对手身上的, 也没有自成交。'));
    } else if (found.beats.length + found.beaten.length === 0 && merged.rows.some(function (row) { return !row.self && row.won == null; })) {
      body.appendChild(h('p', { class: 'note' }, '这个看板版本较早, 没有每个对手赢 / 输了几轮的数, "总是赢 / 总是输"这两条没法挑。'));
    }
    return ui.card('值得注意的往来', h('span', null, '按几条规则挑出来的提示, 不是定论', h('span', { class: 'wide-only' }, ' · 点"逐轮往来"看它俩每一轮的成交')), body);
  }

  // ---------- 对手 × 钟点: 成交额最大的几个对手, 一天里每个钟点和它成交了多少、它赢还是输 ----------
  var HOUR_PEERS = 15, hourMetric = 'usd';       // 列几个对手; 格子的颜色看成交额还是它的输赢(记着, 换一个地址还是它)
  function peerHoursCard(merged, current, range) {
    var peers = merged.rows.filter(function (row) { return !row.self && merged.hourly.has(row.address.toLowerCase()); }).map(function (row) {
      return { address: row.address, usd: row.usd, item: row, cells: merged.hourly.get(row.address.toLowerCase()).cells };
    });
    var grid = calc.peerHours(peers, PB.narrow() ? 10 : HOUR_PEERS);
    if (!grid.rows.length) return null;
    var items = new Map(peers.map(function (peer) { return [peer.address.toLowerCase(), peer.item]; }));
    var box = h('div', { class: 'peer-hours' });
    function paint() {
      PB.clear(box);
      box.appendChild(ui.hourGrid({
        label: '每个对手每个钟点和它的' + (hourMetric === 'usd' ? '成交额' : '输赢') + ', 颜色越深越多',
        rows: grid.rows.map(function (row) {
          var total = hourMetric === 'usd' ? fmt.compact(row.usd) : h('span', { class: ui.tone(row.edge) }, fmt.compact(row.edge, true));
          return { key: row.address, head: fitName(row.address), headTitle: row.address + (PB.nameOf(row.address) ? '(' + PB.nameOf(row.address) + ')' : ''), cells: row.cells, total: total,
            totalTitle: '成交额 ' + fmt.usd(row.usd) + ' · 它的输赢 ' + fmt.signed(row.edge) + ' · 相遇 ' + fmt.int(row.rounds) + ' 轮' };
        }),
        cell: function (row, hour) {
          var cell = row.cells[hour];
          return {
            cls: !cell ? 'l0' : hourMetric === 'usd' ? 'l' + calc.heatLevel(cell.usd, grid.scale) : calc.pnlLevel(cell.edge, grid.peak),
            label: cell ? '成交额 ' + fmt.usd(cell.usd) + ', 它的输赢 ' + fmt.signed(cell.edge) + ', ' + cell.rounds + ' 轮' : '没有成交',
            hint: function () {
              return { head: label(row.key) + ' · ' + ui.hourSpan(hour), rows: cell ? [
                { label: '成交额', value: fmt.usd(cell.usd) }, { label: '它的输赢', value: fmt.signed(cell.edge), tone: ui.tone(cell.edge) },
                { label: '相遇', value: fmt.int(cell.rounds) + ' 轮' }, { label: '', value: '点一下看它俩逐轮的往来' }] : [{ label: '', value: '这个钟点没有成交' }] };
            }
          };
        },
        onCell: function (address) { var item = items.get(String(address).toLowerCase()); if (item) openPeer(item, current, range); }
      }));
      box.appendChild(hourMetric === 'usd'
        ? h('div', { class: 'legend hm-legend', 'aria-hidden': 'true' }, h('span', { class: 'ramp' }, '少', [1, 2, 3, 4, 5].map(function (level) { return h('i', { class: 'hm-cell l' + level }); }), '多'),
          h('span', null, h('i', { class: 'hm-cell l0' }), '没有成交'))
        : h('div', { class: 'legend hm-legend', 'aria-hidden': 'true' },
          h('span', { class: 'ramp' }, '它输得多', [4, 3, 2, 1].map(function (level) { return h('i', { class: 'hm-cell n' + level }); }), h('i', { class: 'hm-cell z' }),
            [1, 2, 3, 4].map(function (level) { return h('i', { class: 'hm-cell g' + level }); }), '它赢得多'),
          h('span', null, h('i', { class: 'hm-cell l0' }), '没有成交')));
    }
    var seg = ui.seg([{ value: 'usd', label: '成交额' }, { value: 'edge', label: '它的输赢' }], hourMetric, function (value) { hourMetric = value; paint(); }, '格子的颜色看什么');
    paint();
    // 近 24 小时跨着零点时也是两天合起来的
    var note = range.multi || merged.hourlyDays > 1
      ? (range.rolling ? '近 24 小时跨着两天, ' : '看几天时') + '按钟点合起来(每天各取成交额最大的 30 个对手; 某个对手哪天不在前 30, 那天的不在这里)。' : '';
    return ui.card('什么时候和谁成交', '成交额最大的 ' + grid.rows.length + ' 个对手, 一天里每个钟点和它的成交 · 钟点按看板的时区 · 点一格看它俩逐轮的往来',
      h('div', { class: 'toolbar' }, seg), box, note ? h('p', { class: 'note' }, note) : null);
  }
  function fitName(address) {
    var name = PB.nameOf(address);
    if (!name) return fmt.short(address);
    return Array.from(name).length > 12 ? Array.from(name).slice(0, 11).join('') + '…' : name;
  }

  // ---------- 资金流向图 ----------
  function flowRows(rows) {
    return rows.map(function (item) {
      return { address: item.address, buy: item.buy, sell: item.sell, shares: item.shares, fills: item.fills, taker: item.taker, maker: item.maker,
        rounds: item.rounds, edge: item.edge, first: item.first, last: item.last || null };
    });
  }
  var FLOW_HEAVY = 300;      // 展开一个对手要拉的轮数超过这么多: 先说一声要多久, 再点一次才拉
  function makeFlow(current, frame, range, ctx, rows, note) {
    var multi = !!(range.multi || range.rolling), end = range.dates[range.dates.length - 1];
    function one(seconds) { var offset = range.offsetFor(seconds); return multi ? fmt.dateTime(seconds, offset) : fmt.clockSeconds(seconds, offset); }
    function query() {
      var parts = [];
      if (ctx.rolling) parts.push('rolling=' + ctx.rolling);
      else {
        if (ctx.end && ctx.end !== PB.today()) parts.push('end=' + ctx.end);
        if (ctx.days !== 1) parts.push('days=' + ctx.days);
      }
      return parts.length ? '?' + parts.join('&') : '';
    }
    var view = PB.flow.create({
      focus: current.address,
      rows: flowRows(rows),
      note: note,
      zone: PB.flow.zone(PB.now()),
      when: function (first, last) {
        if (first == null || last == null || first === last) return one(first == null ? last : first);
        var sameDay = fmt.monthDay(first, range.offsetFor(first)) === fmt.monthDay(last, range.offsetFor(last));
        return one(first) + ' – ' + (multi && sameDay ? fmt.clock(last, range.offsetFor(last)) : one(last));
      },
      kindOf: function (address) { var kind = kindOf(range, address); return kind === UNKNOWN ? null : calc.STYLE_NAMES[kind]; },
      expand: function (address, progress) { return loadPeers(address, current, progress, function () { return view.root.isConnected; }); },
      heavy: function (address) {
        var row = range.row(address), rounds = row ? row[PB.R.rounds] : 0;
        if (rounds <= FLOW_HEAVY) return null;
        return '它在所选日期参与了 ' + fmt.int(rounds) + ' 轮, 第一次展开要把这些轮次里它的成交都拉一遍, 大约 ' + Math.max(1, Math.round(rounds * 0.1 / 60)) +
          ' 分钟(拉过的看板会存下来, 以后很快)。';
      },
      peer: function (address) {
        var item = frame.merged && frame.merged.index.get(address.toLowerCase());
        if (item) openPeer(item, current, range);
      },
      center: function (address) { PB.go('/versus/' + address + query()); },
      open: function (address) { PB.go('/address/' + address); },
      names: false,          // 名字变了: 页面自己重画(连这张图)
      title: '资金流向图(' + range.label() + ')',
      file: 'predict-flow-' + PB.fileTag() + current.address.slice(0, 10) + '-' + (range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + end : ''))
    });
    return view;
  }
  // 展开流向图上的一个对手: 所选的这几天一天一天问它的对手方(看板还在拉的过一会儿再问; 同时问 2 天), 合起来。
  // 有几天没读出来、有几轮暂时拉不了的, 照样用读出来的画, 说一声; 一天也没读出来才算失败。图不在页面上了就不再问
  function loadPeers(address, current, progress, wanted) {
    var replies = {}, failed = [], tries = {}, dates = current.dates, win = current.window;
    function report() {
      var done = 0, rounds = 0;
      dates.forEach(function (date) { var reply = replies[date]; if (reply) { done += reply.done; rounds += reply.rounds; } });
      progress('正在拉它的成交 ' + fmt.int(done) + ' / ' + fmt.int(rounds) + ' 轮');
    }
    function day(date) {
      if (!wanted()) return Promise.resolve();
      return PB.source.versus(date, address, { brief: true, window: win }).then(function (reply) {
        replies[date] = reply;
        report();
        tries[date] = (tries[date] || 0) + 1;
        if (reply.pending > 0 && tries[date] < 400) return pause(400).then(function () { return day(date); });
        // 等不到拉完(或者 brief 时没带行): 要一次带着行的, 拉完了多少用多少
        if (!reply.rows) return PB.source.versus(date, address, { window: win }).then(function (full) { replies[date] = full; });
        return null;
      });
    }
    return PB.mapLimit(dates, 3, function (date) {
      return day(date).then(null, function (error) { failed.push(date); replies[date] = replies[date] || null; return error; });
    }).then(function () {
      if (!wanted()) return null;
      var index = new Map(), rows = [], lost = 0, offline = false;
      dates.forEach(function (date) {
        var reply = replies[date];
        if (!reply || !reply.rows) return;
        lost += reply.failed || 0;
        if (reply.online === false) offline = true;
        var at = fieldIndex(reply.fields);
        reply.rows.forEach(function (row) {
          var key = row[at.address].toLowerCase(), item = index.get(key);
          if (!item) {
            item = { address: row[at.address], buy: 0, sell: 0, shares: 0, fills: 0, taker: 0, maker: 0, rounds: 0, edge: 0, first: null, last: null };
            index.set(key, item);
            rows.push(item);
          }
          var taker = row[at.taker_usd], maker = row[at.maker_usd], buy = row[at.buy_usd];
          item.buy += buy;
          item.sell += taker + maker - buy;
          item.taker += taker;
          item.maker += maker;
          item.shares += row[at.shares];
          item.fills += row[at.fills];
          item.rounds += row[at.rounds];
          item.edge += row[at.edge];
          if (row[at.last] && (item.last == null || row[at.last] > item.last)) item.last = row[at.last];
          var first = at.first == null ? null : row[at.first];
          if (first != null && (item.first == null || first < item.first)) item.first = first;
        });
      });
      if (failed.length === dates.length) throw new Error(dates.length > 1 ? '这几天都没读出来' : '没读出来');
      // 一个对手也没拿到, 又有没拉下来的轮次: 说清楚为什么(不然看着像"它没有别的对手")
      if (!rows.length && (lost || failed.length)) {
        throw new Error(offline ? '看板没有联网(离线运行), 以前也没查过它这' + (dates.length > 1 ? '几天' : '一天') + '的成交' : '它的成交暂时拉不下来, 过一会儿再试');
      }
      if (failed.length || lost) {
        PB.toast(label(address) + ': ' + (failed.length ? '有 ' + failed.length + ' 天没读出来' : '') + (failed.length && lost ? ', ' : '') +
          (lost ? (offline ? '看板没联网, 有 ' + fmt.int(lost) + ' 轮以前没查过' : '有 ' + fmt.int(lost) + ' 轮暂时拉不了') : '') + ', 图上不含这些', 'bad', 0, true);
      }
      return rows;
    });
  }

  // ---------- 和某一个对手逐轮的往来 ----------
  function openPeer(item, current, range) {
    var holder = h('div', { style: { 'margin-top': '12px' } }, h('p', { class: 'note' }, '正在读取逐轮的往来…'));
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    close.addEventListener('click', ui.closeModal);
    var compareBtn = item.self ? null : h('button', { class: 'btn small', type: 'button', title: '逐轮对比这两个钱包的成交时间、方向、作息与集群相似度' }, '比对成交时间');
    if (compareBtn) {
      compareBtn.addEventListener('click', function () {
        ui.closeModal();
        PB.go('/versus?mode=pair&a=' + current.address + '&b=' + item.address);
      });
    }
    ui.modal(item.self ? '它和自己的成交(自成交)' : '它和这个对手的往来', h('div', null,
      h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } },
        ui.address(item.address, { full: true }), ui.apiTag(item.address, true),
        compareBtn,
        item.self ? null : PB.link('/versus/' + item.address, { class: 'btn small', title: '换成看这个对手的对手方' }, '看它的对手方')),
      h('p', { class: 'note', style: { 'margin-top': '8px' } },
        '成交额 ' + fmt.usd(item.usd) + ' USDT · ' + fmt.int(item.fills) + ' 笔 · 相遇 ' + fmt.int(item.rounds) + ' 轮 · ' + label(current.address) + ' 对它的输赢 ', ui.pnl(item.edge)),
      holder), [close], true);
    // 只问它俩碰到过的那几天, 同时问 3 天。每天各记各的: 读出来的留着; 哪天没读出来只是那天缺着(写明, "重试"只重新要那几天);
    // 看板还在拉的(pending)过一会儿自动再要那几天; 暂时拉不了的轮次(failed)说一声。弹窗关了就不再问
    var dates = item.dates && item.dates.length ? item.dates : current.dates;
    var days = {}, pager = { page: 1, size: 50 }, polls = 0;
    function ask(list) {
      return PB.mapLimit(list, 3, function (date) {
        if (!holder.isConnected) return null;
        return PB.source.versus(date, current.address, { peer: item.address, window: current.window }).then(function (reply) {
          var at = fieldIndex(reply.fields), rows = [];
          (reply.rows || []).forEach(function (row) {
            rows.push({ start: row[at.start], fills: row[at.fills], taker: row[at.taker_usd], maker: row[at.maker_usd], buy: row[at.buy_usd],
              shares: row[at.shares], edge: row[at.edge], first: row[at.t_first], last: row[at.t_last] });
          });
          days[date] = { rows: rows, pending: reply.pending || 0, failed: reply.failed || 0, reason: reply.error || '' };
        }, function (error) {
          days[date] = { rows: (days[date] && days[date].rows) || [], error: (error && error.message) || String(error) };
        });
      }).then(function () {
        if (!holder.isConnected) return;
        paint();
        // 看板还在拉这几天的对手方: 过一会儿只再要这几天(最多等一分多钟)
        var waiting = dates.filter(function (date) { return days[date] && !days[date].error && days[date].pending; });
        if (waiting.length && ++polls <= 40) setTimeout(function () { if (holder.isConnected) ask(waiting); }, document.hidden ? 4500 : 1500);
      });
    }
    function paint() {
      var meetings = [], broken = [], pending = 0, failed = 0, reason = '';
      dates.forEach(function (date) {
        var day = days[date];
        if (!day) return;
        day.rows.forEach(function (row) { meetings.push(row); });
        if (day.error) broken.push(date);
        pending += day.pending || 0;
        failed += day.failed || 0;
        if (day.failed && day.reason && !reason) reason = day.reason;
      });
      PB.clear(holder);
      var notes = [];
      if (broken.length) {
        var again = h('button', { class: 'btn small', type: 'button' }, '重试这 ' + broken.length + ' 天');
        again.addEventListener('click', function () { again.disabled = true; again.textContent = '正在重试…'; polls = 0; ask(broken); });
        notes.push(h('p', { class: 'note loss', role: 'status' }, '有 ' + broken.length + ' 天没读出来(' + broken.map(PB.dates.short).join('、') + ': ' +
          days[broken[0]].error + '), 下面不含这几天 ', again));
      }
      if (pending) notes.push(h('p', { class: 'note', role: 'status' }, '看板还在拉 ' + fmt.int(pending) + ' 轮的对手方, 拉到了自动补上…'));
      if (failed) notes.push(h('p', { class: 'note loss' }, fmt.int(failed) + ' 轮的对手方暂时拉不了' + (reason ? '(' + reason + ')' : '') + ', 下面不含这几轮; 过一会儿再打开试试。'));
      notes.forEach(function (node) { holder.appendChild(node); });
      if (!meetings.length) {
        holder.appendChild(h('p', { class: 'note' }, broken.length || pending ? '已经读出来的日子里没有它俩的成交。' : '没有找到它俩的成交。'));
        return;
      }
      meetings.sort(function (a, b) { return b.start - a.start; });
      var shown = meetings.slice((pager.page - 1) * pager.size, pager.page * pager.size);
      if (shown.length === 0 && pager.page > 1) { pager.page = 1; shown = meetings.slice(0, pager.size); }
      holder.appendChild(ui.table({
        columns: [
          { key: 'start', title: '轮次', align: 'left', cls: 'left num', cell: function (m) {
            var offset = range.offsetFor(m.start);
            return PB.link('/round/' + m.start, { class: 'link', title: '打开这一轮' }, (range.multi || range.rolling ? fmt.monthDay(m.start, offset) + ' ' : '') + fmt.clock(m.start, offset));
          } },
          { key: 'win', title: '结果', align: 'left', cls: 'left', cell: function (m) {
            var day = range.dayFor(m.start), round = day && day.roundIndex.get(m.start);
            return ui.side(round ? round[PB.D.win] : null);
          } },
          { key: 'fills', title: '笔数', cell: function (m) { return fmt.int(m.fills); } },
          { key: 'usd', title: '成交额', cell: function (m) { return fmt.usd(m.taker + m.maker); } },
          { key: 'taker', title: '它吃单占比', cell: function (m) { return fmt.part(m.taker + m.maker ? m.taker / (m.taker + m.maker) : null, 0); } },
          { key: 'buy', title: '它买入', cell: function (m) { return m.buy ? fmt.usd(m.buy) : h('span', { class: 'muted' }, '–'); } },
          { key: 'sell', title: '它卖出', cell: function (m) { var sell = m.taker + m.maker - m.buy; return sell ? fmt.usd(sell) : h('span', { class: 'muted' }, '–'); } },
          { key: 'edge', title: '输赢', cell: function (m) { return ui.pnl(m.edge); } },
          { key: 'time', title: '成交时间', tip: '第一笔到最后一笔, 距这一轮开盘多久("开盘前 N 秒"是开盘以前就成交了的; 鼠标停上去看几点几分几秒)', cell: function (m) {
            var offset = range.offsetFor(m.start);
            return h('span', { title: fmt.openSpan(m.first, m.last, function (seconds) { return fmt.clockSeconds(m.start + seconds, offset); }) }, fmt.openSpan(m.first, m.last));
          } }
        ],
        rows: shown
      }));
      // 一页放不下就分页: 多少轮都翻得到(以前只列最近的 300 轮)
      if (meetings.length > pager.size || pager.page > 1) holder.appendChild(ui.pager(meetings.length, pager, paint));
    }
    ask(dates);
  }

  // ---------- 同步下单地址(疑似关联 / 同路) ----------
  // 扫描本地已缓存轮次中, 与目标地址在同一轮押同一净方向、且首笔下单时间高度接近的地址(不依赖慢速对手方拉取)。
  // cohortSort: 按哪一列排, 点表头换(见 calc.sortCohorts)。记在内存里: 换日期、换地址、页面自己刷新都照选的排, 重开页面回到默认
  var cohortSort = { key: 'close15s', dir: 'desc' };
  function cohortsSection(address, range) {
    var box = h('div');
    if (!address || PB.meta.snapshot) return { node: box, refresh: function () {} };
    var key = address.toLowerCase() + '|' + range.key;
    var seq = 0, redraw = null;             // redraw: 只重画表格那一块(还没扫完、没扫到的时候没有表)
    function load() {
      var my = ++seq;
      redraw = null;
      PB.clear(box).appendChild(ui.card('同步下单地址（疑似关联 / 同路）', range.label() + ' · 同轮同方向且首笔时间接近',
        h('p', { class: 'note card-body', role: 'status' }, '正在扫描同向同步下单地址…')));
      PB.source.cohorts(address, range.end, range.dates.length, range.rollingWindow).then(function (reply) {
        if (!box.isConnected || my !== seq) return;
        paint(reply);
      }, function (error) {
        if (!box.isConnected || my !== seq) return;
        var again = h('button', { class: 'btn small', type: 'button' }, '重试');
        again.addEventListener('click', function () { again.disabled = true; load(); });
        PB.clear(box).appendChild(ui.card('同步下单地址（疑似关联 / 同路）', range.label(),
          h('p', { class: 'note card-body loss' }, '扫描失败: ' + ((error && error.message) || '请求失败') + ' ', again)));
      });
    }
    function paint(reply) {
      PB.clear(box);
      var rows = (reply && reply.rows) || [];
      var scanned = (reply && reply.scannedRounds) || 0, totalDir = (reply && reply.targetRounds) || scanned;
      var scanText = totalDir > scanned ? '扫描最近 ' + fmt.int(scanned) + ' / 共 ' + fmt.int(totalDir) + ' 轮定向交易' : '扫描 ' + fmt.int(scanned) + ' 轮定向交易';
      if (!rows.length) {
        box.appendChild(ui.card('同步下单地址（疑似关联 / 同路）',
          range.label() + ' · ' + scanText,
          h('p', { class: 'note card-body' }, '所选区间内未发现与它高频同向同步下单的关联地址（需至少重合 3 轮、同向率 ≥ 70% 且首笔或末笔在 15 秒内频繁同步）。')));
        return;
      }
      PB.data.wantNames(rows.map(function (r) { return r.address; }));
      var columns = [
        { key: 'address', title: '同路地址', align: 'left', cls: 'left', sticky: true, cell: function (r) { return ui.address(r.address); } },
        { key: 'overlap', title: '重合场次', sort: true, tip: '两个地址在同一轮都有净方向敞口的轮数；下方百分比为双方参与场次重合度 (Jaccard = 重合 / 并集)，越高说明两人几乎只打同一批场次', cell: function (r) {
          var sub = r.jaccard != null
            ? '重合度 ' + fmt.pct(r.jaccard, 0) + (r.peerRounds != null ? ' (对方 ' + fmt.int(r.peerRounds) + ' 轮)' : '')
            : '';
          return h('span', { class: 'nowrap', title: sub || ('占目标扫描轮次 ' + fmt.pct(r.overlapRate, 0)) },
            fmt.int(r.overlap) + ' 轮',
            r.jaccard != null ? [' ', h('small', { class: r.jaccard >= 0.65 ? 'gain' : 'muted' }, fmt.pct(r.jaccard, 0))] : null);
        } },
        { key: 'sameRate', title: '同向率', sort: true, tip: '重合轮次里净敞口方向完全一致的比例', cell: function (r) {
          return h('b', { class: 'num ' + (r.sameRate >= 0.85 ? 'gain' : '') }, fmt.pct(r.sameRate, 0));
        } },
        { key: 'close15s', title: '首 / 末笔同步 (≤15s)', sort: true, tip: '同向且首笔/末笔成交时间差 ≤ 15 秒的轮数；标出"双同步"代表建仓和收手时刻都贴近。默认按这一列排: 首尾双同步多、场次重合度高的在前', cell: function (r) {
          var both = r.closeBoth15s || 0;
          var last = r.closeLast15s || 0;
          return h('span', { class: 'nowrap', title: '首笔 ≤15s: ' + fmt.int(r.close15s) + ' 轮 (' + fmt.pct(r.closeRate, 0) + ') · 末笔 ≤15s: ' + fmt.int(last) + ' 轮 (' + fmt.pct(r.closeLastRate || 0, 0) + ') · 首尾双 ≤15s: ' + fmt.int(both) + ' 轮' },
            '首 ' + fmt.int(r.close15s) + ' · 末 ' + fmt.int(last),
            both >= 2 ? [' ', h('span', { class: 'chip pair-same-up' }, '双 ' + fmt.int(both))] : null);
        } },
        { key: 'avgGap', title: '平均时差 (首 / 末)', sort: true, tip: '对方时间 − 目标地址时间(秒): 负数代表对方更早, 正数代表对方更晚(疑似跟单)。点表头按首笔时差排, 不分早晚, 最接近的在前', cell: function (r) {
          if (r.avgGap == null) return h('span', { class: 'muted' }, '–');
          var fTxt = (r.avgGap > 0 ? '+' : '') + fmt.num(r.avgGap, 1) + 's';
          var lTxt = r.avgGapLast != null ? (r.avgGapLast > 0 ? '+' : '') + fmt.num(r.avgGapLast, 1) + 's' : null;
          return h('span', { class: 'nowrap num ' + (Math.abs(r.avgGap) <= 5 ? 'gain' : '') },
            fTxt, lTxt ? h('small', { class: 'muted' }, ' / ' + lTxt) : null);
        } },
        { key: 'peerPnl', title: '对方重合盈亏', sort: true, tip: '对方在重合轮次中的合计净盈亏。点表头从高到低排, 再点一次从低到高', cell: function (r) { return ui.pnl(r.peerPnl); } },
        { key: 'act', title: '', align: 'right', cell: function (r) {
          return h('span', { class: 'pair-row-acts' },
            PB.link('/versus?mode=pair&a=' + address + '&b=' + r.address, { class: 'btn small', title: '逐轮对比这两个钱包的成交时间、方向与集群特征' }, '比对时间'),
            PB.link('/versus/' + r.address, { class: 'btn small', title: '切换到看这个地址的对手方' }, '查对手'));
        } }
      ];
      var holder = h('div'), drawn = null;                  // drawn: 上一次画的时候按哪一列排
      function drawTable() {
        // 点了表头、查到了昵称都只重画表格, 横着滑到哪还停在哪。手机上和排行榜一样: 正在排的那一列挪到地址旁边
        // (决定先后的数不用横着滑才看得到), 换了一列就回到最左
        var narrow = ui.narrowScreen(), moved = narrow && drawn !== cohortSort.key, shown = columns.slice();
        var before = holder.firstElementChild, left = before && !moved ? before.scrollLeft : 0;
        if (narrow) shown.splice(1, 0, shown.splice(columns.map(function (c) { return c.key; }).indexOf(cohortSort.key), 1)[0]);
        drawn = cohortSort.key;
        var table = ui.table({
          columns: shown, rows: calc.sortCohorts(rows, cohortSort), sort: cohortSort,
          onSort: function (picked) { cohortSort = calc.nextCohortSort(cohortSort, picked); drawTable(); },
          onRow: function (r) { PB.go('/address/' + r.address); }
        });
        PB.clear(holder).appendChild(table);
        if (left) table.scrollLeft = left;
      }
      drawTable();
      redraw = drawTable;
      // 服务端只给同步最强的前几个: 一共有多少个符合条件的也写明, 免得以为就这么多
      var found = Math.max(reply.found || 0, rows.length), cut = found > rows.length;
      var card = ui.card('同步下单地址（疑似关联 / 同路）',
        scanText + ' · ' + (cut ? '符合条件的 ' + fmt.int(found) + ' 个，列出同步最强的 ' + fmt.int(rows.length) + ' 个' : '发现 ' + fmt.int(rows.length) + ' 个高频同向地址')
          + (rows.length > 1 ? ' · 点表头排序' : ''),
        holder,
        h('p', { class: 'note card-body' }, '提示: 同时满足高场次重合度（几乎只打同一批场次）和首尾双同步（建仓与收手都在 15 秒内）的地址，极可能是同一集群分仓或同源脚本。平均时差为负说明对方先动手，为正说明对方晚于当前地址。'
          + (cut ? '符合条件指至少重合 3 轮、同向率 ≥ 70%，且首笔或末笔常在 15 秒内；没列出来的同步更弱，参考价值低。' : '')));
      card.classList.add('cohorts-card');
      card.dataset.cohortsKey = key;
      box.appendChild(card);
    }
    load();
    return {
      node: box,
      refresh: function () {
        if (box.isConnected && redraw) ui.keepFocus(box, redraw);
      }
    };
  }

  // ---------- 双钱包集群对比 (A vs B) ----------
  var PAIR_HISTORY_KEY = 'versus-pairs';
  var pairState = { filter: 'auto', bucket: null, sort: 'start', dir: 'desc', pager: { page: 1, size: 50 }, lastKey: '' };
  function recentPairs() {
    var raw = PB.store.get(PAIR_HISTORY_KEY, []);
    if (!Array.isArray(raw)) return [];
    return raw.filter(function (p) { return p && PB.isAddress(p.a) && PB.isAddress(p.b) && p.a.toLowerCase() !== p.b.toLowerCase(); }).slice(0, 6);
  }
  function rememberPair(a, b) {
    if (!PB.isAddress(a) || !PB.isAddress(b) || a.toLowerCase() === b.toLowerCase()) return;
    var ka = a.toLowerCase(), kb = b.toLowerCase();
    var list = [{ a: a, b: b }].concat(recentPairs().filter(function (p) {
      var pa = p.a.toLowerCase(), pb = p.b.toLowerCase();
      return !((pa === ka && pb === kb) || (pa === kb && pb === ka));
    })).slice(0, 6);
    PB.store.set(PAIR_HISTORY_KEY, list);
  }
  function pairFmtGap(gap) {
    if (gap == null || !isFinite(gap)) return '–';
    if (gap === 0) return '0s 同秒';
    var n = Math.abs(gap - Math.round(gap)) < 1e-6 ? String(Math.round(gap)) : fmt.num(gap, 1);
    return (gap > 0 ? '+' : '') + n + 's';
  }
  function pairSideName(side) { return side === 0 ? 'Up' : side === 1 ? 'Down' : '对冲'; }
  function pairWinText(win) {
    if (win === 0) return h('span', { class: 'up' }, 'Up');
    if (win === 1) return h('span', { class: 'down' }, 'Down');
    if (win === 2) return h('span', { class: 'tie-tag' }, '平');
    return h('span', { class: 'muted' }, '–');
  }
  function pairKindBadge(r) {
    if (r.kind === 'same') {
      var s = r.a && r.a.side === 0 ? 'Up' : 'Down';
      return h('span', { class: 'chip ' + (s === 'Up' ? 'pair-same-up' : 'pair-same-down') }, '同向 ' + s);
    }
    if (r.kind === 'opp') return h('span', { class: 'chip pair-opp' }, '反向对冲');
    if (r.kind === 'hedged') return h('span', { class: 'chip' }, '含对冲');
    if (r.kind === 'only_a') return h('span', { class: 'chip pair-only-a' }, '仅 A');
    if (r.kind === 'only_b') return h('span', { class: 'chip pair-only-b' }, '仅 B');
    return h('span', { class: 'muted' }, '–');
  }
  // 轮内双轨时间轴: 蓝轨为 A 的 [首笔..末笔], 橙轨为 B 的 [首笔..末笔], 直观看出两者是否贴合
  function pairTimelineBar(r, interval, offset) {
    var iv = Math.max(60, interval || 300);
    var prePad = 0.12;        // 左侧预留 12% 给开盘前成交, 0:00 对应 12%, 收盘对应 100%
    function pos(sec) {
      if (sec < 0) return Math.max(0, prePad + Math.max(-1, sec / (iv * 0.25)) * prePad);
      return prePad + Math.min(1, sec / iv) * (1 - prePad);
    }
    function seg(rec, cls) {
      if (!rec) return null;
      var p1 = pos(rec.tFirst) * 100, p2 = pos(rec.tLast) * 100;
      var left = Math.min(p1, p2), width = Math.max(0, Math.abs(p2 - p1));
      return h('span', {
        class: 'pair-tl-seg ' + cls,
        style: { left: left.toFixed(1) + '%', width: (width < 2.5 ? 2.5 : width).toFixed(1) + '%' }
      });
    }
    var tipParts = [];
    if (r.a) tipParts.push('A: ' + fmt.openSpan(r.a.tFirst, r.a.tLast) + ' (' + fmt.clockSeconds(r.start + r.a.tFirst, offset) + ')');
    if (r.b) tipParts.push('B: ' + fmt.openSpan(r.b.tFirst, r.b.tLast) + ' (' + fmt.clockSeconds(r.start + r.b.tFirst, offset) + ')');
    if (r.gapFirst != null) tipParts.push('首笔时差 B−A: ' + pairFmtGap(r.gapFirst));
    return h('div', { class: 'pair-tl', title: tipParts.join(' · ') },
      h('span', { class: 'pair-tl-zero', style: { left: (prePad * 100) + '%' } }),
      h('div', { class: 'pair-tl-track' }, seg(r.a, 'is-a')),
      h('div', { class: 'pair-tl-track' }, seg(r.b, 'is-b')));
  }

  function pairCompareView(box, range, ctx) {
    var params = (ctx && ctx.params) || {};
    var addrA = PB.isAddress(params.a) ? params.a : (PB.isAddress(ctx.arg) ? ctx.arg : '');
    var addrB = PB.isAddress(params.b) ? params.b : '';

    var pickA = ui.addressInput({ placeholder: '钱包 A: 地址、备注名或昵称', value: addrA, 'aria-label': '钱包 A(地址、备注名或昵称)' });
    var pickB = ui.addressInput({ placeholder: '钱包 B: 地址、备注名或昵称', value: addrB, 'aria-label': '钱包 B(地址、备注名或昵称)' });
    var swapBtn = h('button', { class: 'btn pair-swap', type: 'button', title: '互换钱包 A 与钱包 B（翻转时差正负号）', 'aria-label': '互换钱包 A 和 B' }, '⇄');
    var goBtn = h('button', { class: 'btn primary', type: 'button' }, '开始对比');

    function submit() {
      var ga = pickA.resolve(), gb = pickB.resolve();
      if (ga.error) { PB.toast('钱包 A: ' + ga.error, 'bad', 0, true); pickA.input.focus(); return; }
      if (gb.error) { PB.toast('钱包 B: ' + gb.error, 'bad', 0, true); pickB.input.focus(); return; }
      if (ga.address.toLowerCase() === gb.address.toLowerCase()) {
        PB.toast('钱包 A 和钱包 B 不能是同一个地址', 'bad', 0, true);
        pickB.input.focus();
        return;
      }
      PB.go('/versus?mode=pair&a=' + ga.address + '&b=' + gb.address);
    }
    goBtn.addEventListener('click', submit);
    [pickA.input, pickB.input].forEach(function (inp) {
      inp.addEventListener('keydown', function (event) { if (event.key === 'Enter') submit(); });
    });
    swapBtn.addEventListener('click', function () {
      var va = pickA.input.value, vb = pickB.input.value;
      pickA.input.value = vb;
      pickB.input.value = va;
      if (PB.isAddress(va.trim()) && PB.isAddress(vb.trim()) && va.trim().toLowerCase() !== vb.trim().toLowerCase()) {
        PB.go('/versus?mode=pair&a=' + vb.trim() + '&b=' + va.trim());
      }
    });

    var quickBox = h('div', { class: 'picks', style: { 'margin-top': '10px' } });
    function fillSlot(address) {
      var curA = pickA.input.value.trim(), curB = pickB.input.value.trim();
      var low = address.toLowerCase();
      if (curA.toLowerCase() === low || curB.toLowerCase() === low) {
        PB.toast('这个地址已经在对比框里了', '', 0, true);
        return;
      }
      if (!curA) {
        pickA.input.value = address;
        pickB.input.focus();
      } else {
        pickB.input.value = address;
        if (PB.isAddress(curA)) PB.go('/versus?mode=pair&a=' + curA + '&b=' + address);
      }
    }
    function paintQuick() {
      var groups = [], seen = {};
      var pairs = recentPairs();
      if (pairs.length) {
        PB.data.wantNames(pairs.reduce(function (acc, p) { acc.push(p.a, p.b); return acc; }, []));
        groups.push(h('span', { class: 'picks' }, h('span', { class: 'muted' }, '最近对比'),
          pairs.map(function (p) {
            return PB.link('/versus?mode=pair&a=' + p.a + '&b=' + p.b, { class: 'link', title: p.a + ' vs ' + p.b }, label(p.a) + ' ⇄ ' + label(p.b));
          })));
      }
      function addGroup(title, list) {
        list = list.filter(function (item) {
          var k = item.toLowerCase();
          if (seen[k]) return false;
          seen[k] = true;
          return true;
        }).slice(0, 6);
        if (!list.length) return;
        PB.data.wantNames(list);
        groups.push(h('span', { class: 'picks' }, h('span', { class: 'muted' }, title),
          list.map(function (item) {
            var btn = h('button', { class: 'link', type: 'button', title: '点一下填入空位: ' + item }, label(item));
            btn.addEventListener('click', function () { fillSlot(item); });
            return btn;
          })));
      }
      addGroup('观察列表', PB.watch.items.map(function (i) { return i.address; }));
      if (PB.remarkEntries) addGroup('已备注', PB.remarkEntries().map(function (e) { return e.address; }));
      addGroup(range.rolling ? '近 ' + range.rolling + 'H 盈利最多' : range.multi ? '区间盈利最多' : '当天盈利最多', range.rows.slice(0, 4).map(function (r) { return r[0]; }));
      PB.clear(quickBox);
      groups.forEach(function (g) { quickBox.appendChild(g); });
      quickBox.classList.toggle('hidden', !groups.length);
    }
    paintQuick();

    var pickerCard = h('section', { class: 'card' },
      h('div', { class: 'pair-lookup' },
        h('div', { class: 'pair-slot' }, h('span', { class: 'pair-dot is-a' }), pickA.input, pickA.list),
        swapBtn,
        h('div', { class: 'pair-slot' }, h('span', { class: 'pair-dot is-b' }), pickB.input, pickB.list),
        goBtn),
      h('p', { class: 'note', style: { 'margin-top': '8px' } },
        '纯本地缓存毫秒级计算（零额外上游请求）：对比所选日期区间内两者的重合轮次、首笔/末笔秒级时差、方向关系、24 小时作息指纹、轮内入场节拍与仓位倍数。'),
      quickBox);
    box.appendChild(pickerCard);

    var resultHost = h('div', { class: 'stack' });
    box.appendChild(resultHost);

    var seq = 0, lastReply = null;
    function renderResult(reply) {
      PB.clear(resultHost);
      var s = reply.summary || {}, v = reply.verdict || {}, iv = reply.interval || PB.meta.interval || 300;
      var aAddr = reply.a || addrA, bAddr = reply.b || addrB;
      var nameA = label(aAddr), nameB = label(bAddr);

      // 1) 客观研判横幅
      var toneCls = v.tone === 'high' ? 'is-high' : v.tone === 'warn' ? 'is-warn' : v.tone === 'mid' ? 'is-mid' : 'is-muted';
      var reasonsList = (v.reasons || []).length
        ? h('ul', { class: 'pair-reasons' }, v.reasons.map(function (line) { return h('li', null, line); }))
        : null;
      var directNote = s.directPairs && s.directPairs.rounds > 0
        ? h('span', { class: 'chip pair-opp', title: '本地已缓存对手方记录中，这两个钱包在重合轮次里曾直接互相成交' },
            '直接互成交 ' + fmt.int(s.directPairs.rounds) + ' 轮 · ' + fmt.usd(s.directPairs.usd) + ' USDT')
        : null;

      resultHost.appendChild(h('section', { class: 'card pair-verdict ' + toneCls },
        h('div', { class: 'pair-verdict-head' },
          h('div', { class: 'pair-verdict-left' },
            h('span', { class: 'chip pair-badge ' + toneCls }, v.label || '分析完成'),
            directNote),
          h('div', { class: 'pair-id-row' },
            h('span', { class: 'pair-tag' }, h('span', { class: 'pair-dot is-a' }), h('b', null, 'A'), ui.address(aAddr)),
            h('span', { class: 'muted' }, 'vs'),
            h('span', { class: 'pair-tag' }, h('span', { class: 'pair-dot is-b' }), h('b', null, 'B'), ui.address(bAddr)))),
        reasonsList,
        h('p', { class: 'note', style: { 'margin-top': '6px' } },
          '口径说明：时间精度为本地缓存每轮的首笔秒与末笔秒（开盘前为负，开盘后为正），不发额外上游 API。',
          reply.totalTimelineRounds > reply.returnedRounds ? ' 下方逐轮表展示最近 ' + fmt.int(reply.returnedRounds) + ' / 共 ' + fmt.int(reply.totalTimelineRounds) + ' 轮，上方汇总指标覆盖全部轮次。' : '')));

      // 2) 6 项核心法证 KPI
      var sync5Pct = s.overlapRounds ? s.sync5s / s.overlapRounds : null;
      var syncLast5 = s.syncLast5s || 0;
      var syncLast15 = s.syncLast15s || 0;
      var syncBoth15 = s.syncBoth15s || 0;
      var oppDominant = s.oppSide > s.sameSide && s.oppRate != null;
      var dirTitle = oppDominant ? '方向关系' : '方向一致率';
      var dirText = oppDominant ? '反向 ' + fmt.pct(s.oppRate, 0) : (s.sameRate != null ? '同向 ' + fmt.pct(s.sameRate, 0) : '–');
      var dirSub = s.overlapDirectional
        ? '同向 ' + fmt.int(s.sameSide) + ' · 反向 ' + fmt.int(s.oppSide) + (s.hedgedOverlap ? ' · 对冲 ' + fmt.int(s.hedgedOverlap) : '')
        : (s.hedgedOverlap ? '重合均含对冲 (' + fmt.int(s.hedgedOverlap) + ' 轮)' : '无重合定向轮');
      var gapLead = s.overlapRounds
        ? 'A先 ' + fmt.int(s.aFirstCount) + ' · B先 ' + fmt.int(s.bFirstCount)
        : '无重合轮次';
      var sizeMain = s.medianSizeRatio != null ? fmt.num(s.medianSizeRatio, 2) + '×' : '–';
      var sizeSub = '挂单 A ' + (s.makerShareA != null ? fmt.pct(s.makerShareA, 0) : '–') + ' / B ' + (s.makerShareB != null ? fmt.pct(s.makerShareB, 0) : '–') +
        (s.iqrSizeRatio != null ? ' · 倍数IQR ' + fmt.num(s.iqrSizeRatio, 2) : '');
      var schedMain = s.hourCosine != null ? fmt.pct(s.hourCosine, 0) : '–';
      var schedSub = '入场6段 ' + (s.phaseCosine != null ? fmt.pct(s.phaseCosine, 0) : '–') +
        (s.medianEntryA != null && s.medianEntryB != null ? ' · 中位 ' + fmt.sinceOpen(Math.round(s.medianEntryA)) + ' / ' + fmt.sinceOpen(Math.round(s.medianEntryB)) : '');
      var overlapSub = 'A ' + fmt.int(s.roundsA) + ' · B ' + fmt.int(s.roundsB) +
        (s.jaccard != null ? ' · 场次重合 ' + fmt.pct(s.jaccard, 0) : (s.overlapRateMin != null ? ' · 占小样本 ' + fmt.pct(s.overlapRateMin, 0) : ''));
      var overlapTip = '共同参与 ' + fmt.int(s.overlapRounds) + ' 轮 / 并集 ' + fmt.int(s.unionRounds || 0) + ' 轮' +
        (s.jaccard != null ? ' · 双方场次重合度(Jaccard) ' + fmt.pct(s.jaccard, 1) : '') +
        (s.overlapRateMin != null ? ' · 占较小样本 ' + fmt.pct(s.overlapRateMin, 1) : '');
      var syncSub = '首 ≤15s ' + fmt.int(s.sync15s) + ' · 末 ≤5s ' + fmt.int(syncLast5) + ' / ≤15s ' + fmt.int(syncLast15) + ' · 双≤15s ' + fmt.int(syncBoth15);
      var gapSub = (s.medianGapLast != null ? '末中位 ' + pairFmtGap(s.medianGapLast) + ' · ' : '') +
        (s.iqrGap != null ? 'IQR ' + fmt.num(s.iqrGap, 1) + 's · ' : '') + gapLead;

      resultHost.appendChild(h('div', { class: 'kpis pair-kpis' },
        ui.kpi('场次重合', fmt.int(s.overlapRounds) + ' 轮', overlapSub, { title: overlapTip, tone: s.jaccard != null && s.jaccard >= 0.65 && s.overlapRounds >= 3 ? 'gain' : '' }),
        ui.kpi(dirTitle, dirText, dirSub, { tone: s.sameRate != null && s.sameRate >= 0.7 ? 'gain' : s.oppRate != null && s.oppRate >= 0.7 ? 'loss' : '' }),
        ui.kpi('首尾同步 (首≤5s)', sync5Pct != null ? fmt.pct(sync5Pct, 0) : '–', syncSub),
        ui.kpi('首 / 末时差 (B−A)', s.medianGap != null ? '首中位 ' + pairFmtGap(s.medianGap) : '–', gapSub),
        ui.kpi('24H 作息相似度', schedMain, schedSub),
        ui.kpi('仓位倍数 (B/A)', sizeMain, sizeSub)));

      // 先同步当前 pairKey 的默认筛选状态, 方便直方图与下方表格双向联动
      var allRounds = reply.rounds || [];
      var pairKey = aAddr + '|' + bAddr + '|' + range.key;
      if (pairState.lastKey !== pairKey) {
        pairState.lastKey = pairKey;
        pairState.filter = s.overlapRounds > 0 ? 'overlap' : 'all';
        pairState.bucket = null;
        pairState.pager.page = 1;
      }

      // 3) 并排视觉诊断卡片: 有重合轮次时画可点击的首笔时差直方图; 0 重合时画入场时刻分布对比(服务轮换分号排查)
      var hist = reply.histogram || [];
      var histHost = h('div');
      var histCard;
      function paintHistogram() {
        PB.clear(histHost);
        var maxBin = 1;
        for (var hi = 0; hi < hist.length; hi++) if (hist[hi].total > maxBin) maxBin = hist[hi].total;
        histHost.appendChild(h('div', { class: 'pair-hist' }, hist.map(function (bin, idx) {
          var center = idx >= 3 && idx <= 5;
          var active = pairState.bucket === idx;
          var wSame = (bin.same / maxBin * 100).toFixed(1) + '%';
          var wOpp = (bin.opp / maxBin * 100).toFixed(1) + '%';
          var other = Math.max(0, bin.total - bin.same - bin.opp);
          var wOther = (other / maxBin * 100).toFixed(1) + '%';
          var tag = bin.total > 0 ? 'button' : 'div';
          var attrs = {
            class: 'pair-hist-row' + (center ? ' is-center' : '') + (bin.total > 0 ? ' is-clickable' : '') + (active ? ' is-active' : ''),
            title: bin.label + ': 共 ' + bin.total + ' 轮 (同向 ' + bin.same + ' · 反向 ' + bin.opp + (other ? ' · 对冲 ' + other : '') + ')' + (bin.total > 0 ? ' · 点一下只看这一档的轮次' : '')
          };
          if (tag === 'button') {
            attrs.type = 'button';
            attrs['aria-pressed'] = String(active);
          }
          var rowEl = h(tag, attrs,
            h('span', { class: 'pair-hist-lbl num' }, bin.label),
            h('div', { class: 'pair-hist-bar' },
              bin.same ? h('span', { class: 'seg-same', style: { width: wSame } }) : null,
              bin.opp ? h('span', { class: 'seg-opp', style: { width: wOpp } }) : null,
              other ? h('span', { class: 'seg-other', style: { width: wOther } }) : null),
            h('span', { class: 'pair-hist-cnt num' }, bin.total ? fmt.int(bin.total) : ''));
          if (tag === 'button') {
            rowEl.addEventListener('click', function () {
              pairState.bucket = pairState.bucket === idx ? null : idx;
              pairState.pager.page = 1;
              paintHistogram();
              paintBucketChip();
              paintTable();
            });
          }
          return rowEl;
        })));
      }
      if (s.overlapRounds) {
        paintHistogram();
        histCard = ui.card('首笔时差分布（B − A 秒）',
          '点任意柱条可筛选下表 · 负值=B先，0s=同秒，正值=B晚于A · 蓝=同向 橙=反向',
          histHost,
          h('p', { class: 'note', style: { 'margin-top': '8px' } },
            '同秒 ' + fmt.int(s.sync0s) + ' 轮 · ≤3s ' + fmt.int(s.sync3s) + ' 轮 · ≤5s ' + fmt.int(s.sync5s) + ' 轮 · ≤15s ' + fmt.int(s.sync15s) + ' 轮 · 末笔 ≤15s ' + fmt.int(s.syncLast15s) + ' 轮'));
      } else {
        var eb = reply.entryBuckets || [];
        var maxEb = 1;
        for (var ei = 0; ei < eb.length; ei++) {
          if ((eb[ei].a || 0) > maxEb) maxEb = eb[ei].a;
          if ((eb[ei].b || 0) > maxEb) maxEb = eb[ei].b;
        }
        var ebBody = eb.length ? h('div', { class: 'pair-hist' }, eb.map(function (b) {
          var wa = (b.a / maxEb * 100).toFixed(1) + '%', wb = (b.b / maxEb * 100).toFixed(1) + '%';
          return h('div', { class: 'pair-hist-row', title: b.label + ' 首笔入场: A ' + b.a + ' 轮 / B ' + b.b + ' 轮' },
            h('span', { class: 'pair-hist-lbl num' }, b.label),
            h('div', { class: 'pair-eb-bars' },
              h('div', { class: 'pair-eb-track' }, b.a ? h('span', { class: 'seg-same', style: { width: wa } }) : null),
              h('div', { class: 'pair-eb-track' }, b.b ? h('span', { class: 'seg-opp', style: { width: wb } }) : null)),
            h('span', { class: 'pair-hist-cnt num' }, (b.a || b.b) ? (b.a + '/' + b.b) : ''));
        })) : h('p', { class: 'note' }, '所选区间内没有共同参与的重合轮次。');
        histCard = ui.card('入场时刻分布对比（0 重合轮换分析）',
          '同轮无重合 · 对比 A(蓝) 与 B(橙) 各自习惯在开盘后第几秒进场',
          ebBody,
          h('p', { class: 'note', style: { 'margin-top': '8px' } },
            s.adjacentExclusivePairs
              ? '相邻轮次间交替切换 ' + fmt.int(s.adjacentSwitches) + ' / ' + fmt.int(s.adjacentExclusivePairs) + ' 次（' + fmt.pct(s.adjacentSwitches / s.adjacentExclusivePairs, 0) + '）· 下表已自动切到「全部时间轴」'
              : '两者未在相邻轮次连续交替，可切到下方「全部时间轴」核对各自出场节奏。'));
      }

      var hoursA = (reply.hours && reply.hours.a) || [], hoursB = (reply.hours && reply.hours.b) || [];
      var maxHr = 1;
      for (var hr = 0; hr < 24; hr++) {
        if ((hoursA[hr] || 0) > maxHr) maxHr = hoursA[hr];
        if ((hoursB[hr] || 0) > maxHr) maxHr = hoursB[hr];
      }
      var hourCols = [];
      for (var hh = 0; hh < 24; hh++) {
        var ca = hoursA[hh] || 0, cb = hoursB[hh] || 0;
        var ha = ca ? Math.max(8, Math.round(ca / maxHr * 100)) : 0;
        var hb = cb ? Math.max(8, Math.round(cb / maxHr * 100)) : 0;
        hourCols.push(h('div', { class: 'pair-hr-col', title: PB.pad(hh) + ':00 · A ' + ca + ' 轮 / B ' + cb + ' 轮' },
          h('div', { class: 'pair-hr-bars' },
            h('span', { class: 'pair-hr-bar is-a', style: { height: ha + '%' } }),
            h('span', { class: 'pair-hr-bar is-b', style: { height: hb + '%' } })),
          h('span', { class: 'pair-hr-lbl num' }, hh % 3 === 0 ? PB.pad(hh) : '')));
      }
      var phaseLabels = ['开盘前', '前1/5', '2/5', '3/5', '4/5', '尾1/5'];
      var pA = (reply.phases && reply.phases.a) || [], pB = (reply.phases && reply.phases.b) || [];
      var phaseGrid = h('div', { class: 'pair-phases' }, phaseLabels.map(function (pl, idx) {
        var va = pA[idx] || 0, vb = pB[idx] || 0;
        return h('div', { class: 'pair-ph-item', title: pl + ' 买入占比: A ' + fmt.pct(va, 0) + ' / B ' + fmt.pct(vb, 0) },
          h('span', { class: 'pair-ph-lbl' }, pl),
          h('div', { class: 'pair-ph-bars' },
            h('span', { class: 'pair-ph-line is-a', style: { width: Math.round(va * 100) + '%' } }),
            h('span', { class: 'pair-ph-line is-b', style: { width: Math.round(vb * 100) + '%' } })),
          h('span', { class: 'pair-ph-pct num muted' }, Math.round(va * 100) + '/' + Math.round(vb * 100) + '%'));
      }));

      var schedCard = ui.card('24 小时作息 & 轮内入场节拍',
        '蓝=' + nameA + ' · 橙=' + nameB + (s.adjacentSwitches ? ' · 相邻轮交替切换 ' + fmt.int(s.adjacentSwitches) + ' 次' : ''),
        h('div', { class: 'pair-hr-grid' }, hourCols),
        h('div', { class: 'pair-subhead' }, '轮内 6 段买入节奏对比（相似度 ' + (s.phaseCosine != null ? fmt.pct(s.phaseCosine, 0) : '–') + '）'),
        phaseGrid);

      resultHost.appendChild(h('div', { class: 'pair-visuals' }, histCard, schedCard));

      // 点某一行打开该轮全部参与地址的快速法证弹窗: A/B 置顶, 其余按距 A 首笔秒差从小到大排(顺手抓出第 3/4 个隐藏同集群地址!)
      function openPairRoundModal(r) {
        var off = range.offsetFor(r.start);
        var titleText = fmt.dateTime(r.start, off) + ' 本轮全部参与地址';
        var body = h('div', { class: 'stack' }, h('p', { class: 'note', role: 'status' }, '正在读取本轮缓存明细…'));
        var openRound = h('button', { class: 'btn', type: 'button' }, '打开整轮复盘 →');
        openRound.addEventListener('click', function () { ui.closeModal(); PB.go('/round/' + r.start); });
        var openReplay = h('button', { class: 'btn', type: 'button', title: '看这一轮逐秒的录制订单簿(开着录制才有)' }, '回放订单簿');
        openReplay.addEventListener('click', function () { ui.closeModal(); PB.go('/strategy/' + r.start); });
        var closeBtn = h('button', { class: 'btn', type: 'button' }, '关闭');
        closeBtn.addEventListener('click', ui.closeModal);
        ui.modal(titleText, body, [openRound, openReplay, closeBtn], 'table');

        PB.data.round(r.start).then(function (detail) {
          if (!body.isConnected) return;
          var joinDay = { roundIndex: new Map(), date: '', utcOffset: off };
          var items = ((detail && detail.rows) || []).map(function (row) {
            var entry = calc.join([r.start].concat(row.slice(1)), joinDay);
            entry.address = row[0];
            entry.low = row[0].toLowerCase();
            return entry;
          });
          var lowA = aAddr.toLowerCase(), lowB = bAddr.toLowerCase();
          var refFirst = r.a ? r.a.tFirst : (r.b ? r.b.tFirst : null);
          var refName = r.a ? 'A' : 'B';
          items.sort(function (x, y) {
            var px = x.low === lowA ? 0 : x.low === lowB ? 1 : 2;
            var py = y.low === lowA ? 0 : y.low === lowB ? 1 : 2;
            if (px !== py) return px - py;
            if (refFirst != null) {
              var gx = Math.abs(x.first - refFirst), gy = Math.abs(y.first - refFirst);
              if (gx !== gy) return gx - gy;
            }
            return y.buy - x.buy;
          });
          PB.data.wantNames(items.slice(0, 60).map(function (x) { return x.address; }));
          var clock = function (sec) { return fmt.clockSeconds(r.start + sec, off); };
          var nearOthers = refFirst != null ? items.filter(function (x) { return x.low !== lowA && x.low !== lowB && Math.abs(x.first - refFirst) <= 5; }).length : 0;
          PB.clear(body).appendChild(h('p', { class: 'note' },
            '本轮共 ' + fmt.int(items.length) + ' 个地址成交 · 结果 ', pairWinText(r.win),
            refFirst != null ? ' · 其余地址已按距 ' + refName + ' 首笔秒差从小到大排序' + (nearOthers ? '（另有 ' + nearOthers + ' 个地址在 ±5 秒内出手，可直接点右侧与 ' + refName + ' 比对）' : '') : ''));
          body.appendChild(ui.table({
            rows: items.slice(0, 80),
            columns: [
              { key: 'who', title: '角色', align: 'center', cls: 'center', cell: function (x) {
                if (x.low === lowA) return h('span', { class: 'pair-tag' }, h('span', { class: 'pair-dot is-a' }), h('b', null, 'A'));
                if (x.low === lowB) return h('span', { class: 'pair-tag' }, h('span', { class: 'pair-dot is-b' }), h('b', null, 'B'));
                return h('span', { class: 'muted' }, '–');
              } },
              { key: 'addr', title: '地址', align: 'left', cls: 'left', cell: function (x) { return ui.address(x.address); } },
              { key: 'side', title: '净方向', align: 'center', cls: 'center', cell: function (x) { return pairSideName(x.side); } },
              { key: 'span', title: '首笔→末笔', align: 'left', cls: 'left', cell: function (x) {
                return h('span', { class: 'nowrap num', title: fmt.openSpan(x.first, x.last, clock) }, fmt.openSpan(x.first, x.last));
              } },
              { key: 'gap', title: '距 ' + refName + ' 首笔差', cell: function (x) {
                if (refFirst == null || (r.a && x.low === lowA) || (!r.a && x.low === lowB)) return h('span', { class: 'muted' }, '基准');
                var g = x.first - refFirst, ag = Math.abs(g);
                var cls = ag === 0 ? 'pair-gap is-exact' : ag <= 5 ? 'pair-gap is-tight' : ag <= 15 ? 'pair-gap is-near' : 'num';
                return h('span', { class: cls + ' nowrap' }, pairFmtGap(g));
              } },
              { key: 'buy', title: '买入额', cell: function (x) { return fmt.usd(x.buy); } },
              { key: 'pnl', title: '盈亏', cell: function (x) { return ui.pnl(x.pnl); } },
              { key: 'act', title: '', align: 'right', cell: function (x) {
                if (x.low === lowA || x.low === lowB) return null;
                var baseAddr = r.a ? aAddr : bAddr;
                var cmp = h('button', { class: 'btn small', type: 'button', title: '把这个地址与 ' + refName + ' 做全区间双钱包集群对比' }, '与' + refName + '比对');
                cmp.addEventListener('click', function () {
                  ui.closeModal();
                  PB.go('/versus?mode=pair&a=' + baseAddr + '&b=' + x.address);
                });
                return cmp;
              } }
            ]
          }));
          if (items.length > 80) body.appendChild(h('p', { class: 'note' }, '仅展示最接近的前 80 个地址，点下方「打开整轮复盘」可看全部 ' + fmt.int(items.length) + ' 个。'));
        }, function (error) {
          if (!body.isConnected) return;
          PB.clear(body).appendChild(ui.empty('本轮地址明细读取失败', (error && error.message) || String(error)));
        });
      }

      // 4) 逐轮成交时间对照表
      var cOverlap = allRounds.filter(function (r) { return r.a && r.b; }).length;
      var cSync5 = allRounds.filter(function (r) { return r.gapFirst != null && Math.abs(r.gapFirst) <= 5; }).length;
      var cSync15 = allRounds.filter(function (r) { return r.gapFirst != null && Math.abs(r.gapFirst) <= 15; }).length;
      var cBoth15 = allRounds.filter(function (r) { return r.gapFirst != null && r.gapLast != null && Math.abs(r.gapFirst) <= 15 && Math.abs(r.gapLast) <= 15; }).length;
      var cOpp = allRounds.filter(function (r) { return r.kind === 'opp' || r.kind === 'hedged'; }).length;

      var tableHolder = h('div', { class: 'watch-table' }), bucketChipSlot = h('span'), shownRounds = [];
      var cols = [
        { key: 'start', title: '轮次', align: 'left', cls: 'left', sort: true, sticky: true, value: function (r) { return r.start; }, cell: function (r) {
          var off = range.offsetFor(r.start);
          return h('span', { class: 'nowrap num' }, (range.multi || range.rolling ? fmt.dateTime(r.start, off) : fmt.clock(r.start, off)));
        } },
        { key: 'win', title: '结果', align: 'center', cls: 'center', cell: function (r) { return pairWinText(r.win); } },
        { key: 'kind', title: '关系', align: 'left', cls: 'left', cell: function (r) {
          var badge = pairKindBadge(r);
          if (r.directUsd > 0) {
            return h('span', { class: 'nowrap' }, badge, ' ', h('span', { class: 'chip pair-opp', title: '本地对手方缓存显示本轮直接互成交 ' + fmt.usd(r.directUsd) + ' USDT (' + r.directFills + ' 笔)' }, '互成交'));
          }
          return badge;
        } },
        { key: 'aTime', title: 'A 首笔→末笔', align: 'left', cls: 'left', tip: nameA + ' 相对开盘的首笔与末笔成交时刻(悬停看具体时分秒)', cell: function (r) {
          if (!r.a) return h('span', { class: 'muted' }, '–');
          var off = range.offsetFor(r.start);
          var clock = function (sec) { return fmt.clockSeconds(r.start + sec, off); };
          return h('span', { class: 'nowrap num', title: 'A (' + pairSideName(r.a.side) + '): ' + fmt.openSpan(r.a.tFirst, r.a.tLast, clock) + ' · ' + fmt.int(r.a.fills) + ' 笔' },
            fmt.openSpan(r.a.tFirst, r.a.tLast), ' ', h('small', { class: 'muted' }, pairSideName(r.a.side)));
        } },
        { key: 'bTime', title: 'B 首笔→末笔', align: 'left', cls: 'left', tip: nameB + ' 相对开盘的首笔与末笔成交时刻(悬停看具体时分秒)', cell: function (r) {
          if (!r.b) return h('span', { class: 'muted' }, '–');
          var off = range.offsetFor(r.start);
          var clock = function (sec) { return fmt.clockSeconds(r.start + sec, off); };
          return h('span', { class: 'nowrap num', title: 'B (' + pairSideName(r.b.side) + '): ' + fmt.openSpan(r.b.tFirst, r.b.tLast, clock) + ' · ' + fmt.int(r.b.fills) + ' 笔' },
            fmt.openSpan(r.b.tFirst, r.b.tLast), ' ', h('small', { class: 'muted' }, pairSideName(r.b.side)));
        } },
        { key: 'absGap', title: '首笔差 (B−A)', sort: true, tip: 'B 首笔秒 − A 首笔秒(点表头按绝对时差从小到大排，最贴近的轮次排在最前)',
          value: function (r) { return r.gapFirst == null ? null : Math.abs(r.gapFirst); },
          cell: function (r) {
            if (r.gapFirst == null) return h('span', { class: 'muted' }, '–');
            var ag = Math.abs(r.gapFirst);
            var cls = ag === 0 ? 'pair-gap is-exact' : ag <= 5 ? 'pair-gap is-tight' : ag <= 15 ? 'pair-gap is-near' : 'num';
            var lastTip = r.gapLast != null ? '末笔差 (B−A): ' + pairFmtGap(r.gapLast) : '';
            return h('span', { class: cls + ' nowrap', title: lastTip }, pairFmtGap(r.gapFirst));
          } },
        { key: 'absGapLast', title: '末笔差 (B−A)', sort: true, tip: 'B 末笔秒 − A 末笔秒(看两个钱包是否连收手时间也高度同步)',
          value: function (r) { return r.gapLast == null ? null : Math.abs(r.gapLast); },
          cell: function (r) {
            if (r.gapLast == null) return h('span', { class: 'muted' }, '–');
            var ag = Math.abs(r.gapLast);
            var cls = ag === 0 ? 'pair-gap is-exact' : ag <= 5 ? 'pair-gap is-tight' : ag <= 15 ? 'pair-gap is-near' : 'num';
            return h('span', { class: cls + ' nowrap' }, pairFmtGap(r.gapLast));
          } },
        { key: 'timeline', title: '轮内时间轴', align: 'center', cls: 'center', tip: '上轨蓝=A，下轨橙=B，竖虚线=开盘 0:00，一眼看两者是否重叠', cell: function (r) {
          return pairTimelineBar(r, iv, range.offsetFor(r.start));
        } },
        { key: 'buy', title: '买入 (A / B)', sort: true, tip: '本轮 A 与 B 的买入金额(USDT)及 B/A 仓位倍数',
          value: function (r) { return (r.a ? r.a.buy : 0) + (r.b ? r.b.buy : 0); },
          cell: function (r) {
            var aTxt = r.a ? fmt.compact(r.a.buy) : '–', bTxt = r.b ? fmt.compact(r.b.buy) : '–';
            var ratio = r.sizeRatio != null ? ' (' + fmt.num(r.sizeRatio, 2) + '×)' : '';
            return h('span', { class: 'nowrap num' }, aTxt + ' / ' + bTxt, ratio ? h('small', { class: 'muted' }, ratio) : null);
          } },
        { key: 'pnl', title: '盈亏 (A / B)', cell: function (r) {
          return h('span', { class: 'nowrap num' },
            r.a ? ui.pnl(r.a.pnl) : h('span', { class: 'muted' }, '–'),
            h('span', { class: 'muted' }, ' / '),
            r.b ? ui.pnl(r.b.pnl) : h('span', { class: 'muted' }, '–'));
        } }
      ];
      // 手机窄屏优先把最核心的"首笔差"与"关系"挪到轮次后面, 不用横滑就看得到秒差
      if (PB.narrow()) cols.splice(1, 0, cols.splice(5, 1)[0]);

      function paintBucketChip() {
        PB.clear(bucketChipSlot);
        if (pairState.bucket == null || !hist[pairState.bucket]) return;
        var chip = h('button', { class: 'filter-chip', type: 'button', title: '取消时差档位筛选' },
          '时差桶: ' + hist[pairState.bucket].label, h('span', { class: 'x', 'aria-hidden': 'true' }, '×'));
        chip.addEventListener('click', function () {
          pairState.bucket = null;
          pairState.pager.page = 1;
          if (s.overlapRounds) paintHistogram();
          paintBucketChip();
          paintTable();
        });
        bucketChipSlot.appendChild(chip);
      }

      function paintTable() {
        shownRounds = allRounds.filter(function (r) {
          if (pairState.bucket != null) return r.bucket === pairState.bucket;
          if (pairState.filter === 'overlap') return !!(r.a && r.b);
          if (pairState.filter === 'sync5') return r.gapFirst != null && Math.abs(r.gapFirst) <= 5;
          if (pairState.filter === 'sync15') return r.gapFirst != null && Math.abs(r.gapFirst) <= 15;
          if (pairState.filter === 'both15') return r.gapFirst != null && r.gapLast != null && Math.abs(r.gapFirst) <= 15 && Math.abs(r.gapLast) <= 15;
          if (pairState.filter === 'opp') return r.kind === 'opp' || r.kind === 'hedged';
          return true;
        });
        var col = cols.filter(function (c) { return c.key === pairState.sort; })[0] || cols[0];
        var sign = pairState.dir === 'asc' ? 1 : -1;
        shownRounds.sort(function (x, y) {
          var vx = col.value(x), vy = col.value(y);
          if (vx == null) return vy == null ? y.start - x.start : 1;
          if (vy == null) return -1;
          return vx === vy ? y.start - x.start : (vx < vy ? -sign : sign);
        });
        var pages = Math.max(1, Math.ceil(shownRounds.length / pairState.pager.size));
        if (pairState.pager.page > pages) pairState.pager.page = pages;
        var from = (pairState.pager.page - 1) * pairState.pager.size;
        var slice = shownRounds.slice(from, from + pairState.pager.size);
        PB.clear(tableHolder).appendChild(slice.length ? ui.table({
          columns: cols, rows: slice, sort: { key: pairState.sort, dir: pairState.dir }, stickyHead: true,
          onSort: function (key) {
            if (pairState.sort === key) pairState.dir = pairState.dir === 'desc' ? 'asc' : 'desc';
            else { pairState.sort = key; pairState.dir = (key === 'absGap' || key === 'absGapLast') ? 'asc' : 'desc'; }
            pairState.pager.page = 1;
            paintTable();
          },
          onRow: openPairRoundModal
        }) : ui.empty('当前筛选条件下没有轮次', pairState.filter !== 'all' || pairState.bucket != null ? '切换到「全部时间轴」或取消时差桶筛选，可查看全部参与轮次。' : '这两个钱包在所选日期区间内均没有已结算成交。'));
        if (shownRounds.length > pairState.pager.size) tableHolder.appendChild(ui.pager(shownRounds.length, pairState.pager, paintTable));
      }

      var filterSeg = ui.seg([
        { value: 'overlap', label: '重合轮次 (' + fmt.int(cOverlap) + ')' },
        { value: 'sync5', label: '首≤5s (' + fmt.int(cSync5) + ')' },
        { value: 'sync15', label: '首≤15s (' + fmt.int(cSync15) + ')' },
        { value: 'both15', label: '首尾双≤15s (' + fmt.int(cBoth15) + ')' },
        { value: 'opp', label: '反向/对冲 (' + fmt.int(cOpp) + ')' },
        { value: 'all', label: '全部时间轴 (' + fmt.int(allRounds.length) + ')' }
      ], pairState.filter, function (val) {
        pairState.filter = val;
        pairState.bucket = null;
        pairState.pager.page = 1;
        if (s.overlapRounds) paintHistogram();
        paintBucketChip();
        paintTable();
      }, '筛选对比轮次', true);

      var csvBtn = h('button', { class: 'btn', type: 'button', title: '把当前筛选出的逐轮时间对照表导出成 CSV' }, '导出对照 CSV');
      csvBtn.addEventListener('click', function () {
        var usd = function (val) { return val == null ? '' : (val / PB.MICRO).toFixed(6); };
        var filterDesc = pairState.bucket != null && hist[pairState.bucket]
          ? '时差桶 ' + hist[pairState.bucket].label
          : pairState.filter;
        var info = PB.rangeNotes(range, [
          ['对比钱包 A', aAddr + (PB.nameOf(aAddr) ? ' (' + PB.nameOf(aAddr) + ')' : '')],
          ['对比钱包 B', bAddr + (PB.nameOf(bAddr) ? ' (' + PB.nameOf(bAddr) + ')' : '')],
          ['集群研判', (v.label || '') + (v.reasons && v.reasons.length ? ' · ' + v.reasons.join('; ') : '')],
          ['当前筛选', filterDesc + ' (' + shownRounds.length + ' 轮)']
        ]);
        var tag = range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '');
        var shortTag = function (addr) { return addr.slice(0, 6) + '_' + addr.slice(-4); };
        PB.csv(PB.partialName('predict-pair-' + PB.fileTag() + shortTag(aAddr) + '-' + shortTag(bAddr) + '-' + tag + '.csv', info.partial),
          ['轮次时间', '结果', '关系', 'A方向', 'A首笔秒', 'A末笔秒', 'A买入', 'A盈亏', 'B方向', 'B首笔秒', 'B末笔秒', 'B买入', 'B盈亏', '首笔时差(B-A秒)', '末笔时差(B-A秒)', '仓位倍数(B/A)'],
          shownRounds.map(function (r) {
            var off = range.offsetFor(r.start);
            return [
              fmt.dateTime(r.start, off),
              r.win === 0 ? 'Up' : r.win === 1 ? 'Down' : r.win === 2 ? '平' : '',
              r.kind,
              r.a ? pairSideName(r.a.side) : '', r.a ? r.a.tFirst : '', r.a ? r.a.tLast : '', r.a ? usd(r.a.buy) : '', r.a ? usd(r.a.pnl) : '',
              r.b ? pairSideName(r.b.side) : '', r.b ? r.b.tFirst : '', r.b ? r.b.tLast : '', r.b ? usd(r.b.buy) : '', r.b ? usd(r.b.pnl) : '',
              r.gapFirst == null ? '' : r.gapFirst, r.gapLast == null ? '' : r.gapLast,
              r.sizeRatio == null ? '' : r.sizeRatio.toFixed(4)
            ];
          }), info.notes);
      });

      paintBucketChip();
      paintTable();
      resultHost.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' },
          h('h2', { style: { 'font-size': '14px' } }, '逐轮成交时间对照'),
          filterSeg, bucketChipSlot,
          h('span', { class: 'note' }, '点任意一行看本轮全部参与者(抓隐藏第 3 号)'),
          h('span', { class: 'spacer' }), csvBtn),
        tableHolder));
    }

    function runCompare() {
      if (!addrA || !addrB) {
        PB.clear(resultHost).appendChild(h('section', { class: 'card' }, ui.empty(
          addrA ? '再填入第二个钱包 B 即可对比' : '输入两个钱包 A 和 B，一键鉴定是否同集群',
          '支持直接粘贴 0x 地址，或搜索备注名 / 平台昵称；也可以直接点上方「观察列表 / 已备注 / 最近对比」快速填入。')));
        return;
      }
      if (addrA.toLowerCase() === addrB.toLowerCase()) {
        PB.clear(resultHost).appendChild(h('section', { class: 'card' }, ui.empty('钱包 A 和钱包 B 是同一个地址', '请更换其中一个地址后再对比。')));
        return;
      }
      rememberPair(addrA, addrB);
      PB.data.wantNames([addrA, addrB]);
      var my = ++seq;
      PB.clear(resultHost).appendChild(h('section', { class: 'card' }, h('p', { class: 'note', role: 'status' }, '正在计算两个钱包的逐轮成交时间与集群特征…')));
      PB.source.pair(addrA, addrB, range.end, range.dates.length, range.rollingWindow).then(function (reply) {
        if (!resultHost.isConnected || my !== seq) return;
        lastReply = reply;
        renderResult(reply);
      }, function (error) {
        if (!resultHost.isConnected || my !== seq) return;
        var again = h('button', { class: 'btn primary', type: 'button' }, '重试');
        again.addEventListener('click', function () { again.disabled = true; runCompare(); });
        PB.clear(resultHost).appendChild(h('section', { class: 'card' },
          ui.empty('双钱包对比加载失败', (error && error.message) || String(error), again)));
      });
    }

    runCompare();
    return {
      refresh: function () {
        if (quickBox.isConnected) ui.keepFocus(quickBox, paintQuick);
        if (resultHost.isConnected && lastReply) ui.keepFocus(resultHost, function () { renderResult(lastReply); });
      }
    };
  }

  var page = null;            // 现在页面上的: { box, refresh() } —— 名字、标记变了时只重画用到名字的那几块
  PB.views.versus = {
    title: '对手方',
    usesRange: true,
    usesRolling: true,
    load: function (ctx) { return PB.data.spanRange(ctx); },
    // 查到了昵称、备注名改了、查到了"API"标记: 页头的地址、快捷地址和结果区重画, 输入框、筛选、焦点都不动
    repaint: function (what) {
      if (!page || !page.box.isConnected) return false;
      page.refresh(what);
      return true;
    },
    draw: function (root, range, ctx) {
      PB.currentRange = range;
      var params = (ctx && ctx.params) || {};
      var pairMode = params.mode === 'pair' || (PB.isAddress(params.a) && PB.isAddress(params.b));
      var address = PB.isAddress(ctx.arg) ? ctx.arg : (PB.isAddress(params.a) ? params.a : '');
      painter = null;

      var modeSeg = PB.meta.snapshot ? null : ui.seg([
        { value: 'versus', label: '查对手方', title: '查一个地址和谁成交最多、从谁赚、输给谁' },
        { value: 'pair', label: '双钱包集群对比', title: '指定两个钱包 A vs B，逐轮比对成交时间、方向、作息与集群相似度' }
      ], pairMode ? 'pair' : 'versus', function (next) {
        if (next === 'pair') {
          if (pairMode) return;
          PB.go('/versus?mode=pair' + (address ? '&a=' + address : ''));
        } else {
          if (!pairMode) return;
          PB.go(address ? '/versus/' + address : '/versus');
        }
      }, '切换对手方与双钱包集群对比');

      var who = h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } });
      function paintWho() {
        if (!address || pairMode) return;
        ui.keepFocus(who, function () {
          PB.clear(who);
          [ui.address(address, { full: true, tag: false }), ui.apiTag(address, true),
            PB.link('/address/' + address, { class: 'btn', title: '看这个地址自己的盈亏和每一轮的明细' }, '打开地址页')].forEach(function (node) { if (node) who.appendChild(node); });
        });
      }
      paintWho();
      root.appendChild(h('div', { class: 'page-head' },
        h('div', null,
          h('div', { class: 'watch-head-row' }, h('h1', null, pairMode ? '双钱包集群对比' : '对手方'), modeSeg),
          h('div', { class: 'sub' }, pairMode
            ? '对比两个钱包的逐轮首笔/末笔成交时间、方向一致率、24 小时作息与仓位倍数，快速判断是否同集群或跟单关系'
            : '输入一个地址, 看它的成交都是和谁做的: 和谁成交得最多、从谁身上赚、输给了谁')),
        !pairMode && address ? who : null));
      var box = h('div', { class: 'stack' });
      root.appendChild(box);
      page = null;
      if (PB.meta.snapshot) {
        box.appendChild(h('section', { class: 'card' }, ui.empty('快照里没有对手方数据', '快照是离线文件。要查对手方, 请在电脑上运行 predict web。')));
        return;
      }
      if (pairMode) {
        var pairCtrl = pairCompareView(box, range, ctx);
        page = { box: box, refresh: function () { pairCtrl.refresh(); } };
        return;
      }
      var lookup = lookupCard(range, address);
      box.appendChild(lookup);
      var cohorts = null;
      page = {
        box: box,
        refresh: function (what) {
          paintWho();
          lookup.refresh();
          if (frame && frame.holder.isConnected && frame.merged) {
            ui.keepFocus(frame.holder, function () {
              if (what === 'flags' && frame.refreshFlags) frame.refreshFlags();
              else frame.update(frame.merged);
            });
          }
          if (cohorts) cohorts.refresh();
        }
      };
      if (!address) {
        box.appendChild(h('section', { class: 'card' }, ui.empty(ctx.arg ? '这不是一个完整的地址' : '先输入一个地址',
          '可以粘贴任意一个参与过 ' + PB.marketLabel() + ' 市场的地址; 在排行榜或地址页里点"查看对手方"也会跳到这里。')));
        return;
      }
      remember(address);
      PB.data.wantNames([address]);
      var current = job && job.key === address.toLowerCase() + '|' + range.key ? job : startJob(address, range);
      current.host = box;
      if (!current.running && !current.paused && !current.dead) {
        var left = missingDays(current).filter(function (date) { return !current.failed[date]; });
        if (left.length) pull(current, missingDays(current));
      }
      var progress = h('div', { class: 'stack' }), result = h('div', { class: 'stack' });
      box.appendChild(progress);
      box.appendChild(result);
      cohorts = cohortsSection(address, range);
      box.appendChild(cohorts.node);
      painter = function (part) {
        if (job !== current || !box.isConnected) return;
        paintProgress(progress, current, ctx);
        if (part === 'all' || part === 'day') paintResult(result, current, range, ctx);      // 'day': 多天的拉完了一天, 先按拉完的算
      };
      paintProgress(progress, current, ctx);
      paintResult(result, current, range, ctx);
    }
  };
})();
