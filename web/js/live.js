// 实时监控: 正在进行的这一轮 —— 价格、订单簿、钱往哪边走、观察的地址和"聪明钱"在做什么。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var parts = null;          // 页面上各块的容器; 视图换掉以后就不再更新
  var latest = null;         // 最近一次拿到的数据
  var timer = null;
  // who: "观察的地址和聪明钱"那张卡片看哪一页(这一轮的持仓 now / 上一轮 prev / 聪明钱名单 smart)
  var state = { fills: 'all', who: 'now', chartKey: '', smartKey: '', nudged: 0, fillsRound: 0, fillsTop: null };
  // 订单簿: 看哪一轮、从哪个方向看、显示几档、估算吃单用多少钱; 这几项记在浏览器里
  var book = Object.assign({ next: false, side: 0, rows: 10, spend: 500 }, PB.store.get('book', {}));
  var bookData = null, bookTimer = null, bookBusy = false, bookFailed = false, bookKey = '';
  var bookLook = PB.calc.bookWatch();   // 这份盘口还能不能当实时的看(它记着两边的钟差, 所以整个页面只建一个)
  var BOOK_NEAR = 0.05;       // "盘口附近": 中间价上下这么多以内

  function moment(seconds) { return fmt.sinceOpen(seconds); }    // 距开盘的秒数 -> "2:31" / "开盘前 2.4 秒"
  function groupChip(group, big) {
    if (group === 'watch') return h('span', { class: 'chip ok', title: '在观察列表里' }, '观察');
    if (group === 'smart') return h('span', { class: 'chip busy', title: '昨天和今天合计盈利最多的地址之一' }, '聪明钱');
    return big ? h('span', { class: 'chip', title: '单笔 ' + fmt.int(PB.meta.bigFill) + ' USDT 以上' }, '大单') : null;
  }
  // 细的两色条(钱往哪边走那几行): 条里不写字, 读屏念的是两边各占多少
  function slimBar(a, b, nameA, nameB) {
    var total = a + b, bar = h('div', { class: 'segbar', role: 'img', 'aria-label': nameA + ' ' + fmt.pct(total ? a / total : 0, 0) + ', ' + nameB + ' ' + fmt.pct(total ? b / total : 0, 0) });
    if (!(total > 0)) { bar.appendChild(h('span', { class: 'none' })); return bar; }
    if (a > 0) bar.appendChild(h('span', { class: 'a', style: { width: (a / total * 100).toFixed(1) + '%' } }));
    if (b > 0) bar.appendChild(h('span', { class: 'b', style: { width: (b / total * 100).toFixed(1) + '%' } }));
    return bar;
  }

  // ---------- 倒计时(每秒走一下, 不用等数据) ----------
  function countdownText(left) {
    var total = Math.max(0, Math.floor(left));
    if (total >= 3600) {
      var hours = Math.floor(total / 3600), mins = Math.floor((total % 3600) / 60), secs = total % 60;
      return hours + ':' + PB.pad(mins) + ':' + PB.pad(secs);
    }
    return Math.floor(total / 60) + ':' + PB.pad(total % 60);
  }
  function roundLabel(start, end, offset, interval) {
    if (interval >= 86400) return fmt.dateTime(start, offset) + '–' + fmt.dateTime(end, offset);
    return fmt.clock(start, offset) + '–' + fmt.clock(end, offset);
  }
  function tick(initial) {
    if (!parts || (!initial && !parts.box.isConnected)) { clearInterval(timer); timer = null; return; }
    var round = latest && latest.round;
    if (!round) return;
    var left = round.end - PB.now(), interval = latest.interval || PB.meta.interval;
    if (left > 0) {
      parts.clock.textContent = countdownText(left);
      parts.bar.style.width = PB.clamp((1 - left / interval) * 100, 0, 100).toFixed(1) + '%';
    } else {
      parts.clock.textContent = '已收盘';
      parts.bar.style.width = '100%';
      if (!initial && !document.hidden && left >= -60 && Date.now() - state.nudged > 2500) { state.nudged = Date.now(); PB.pollLiveNow(); }   // 换轮的时候多问一次, 不干等
    }
    var stamp = PB.calc.liveStamp(latest, PB.now());
    parts.stamp.textContent = stamp.text;
    parts.stamp.title = stamp.title;
    if (parts.priceAge) parts.priceAge.textContent = round.priceAt ? ' · ' + fmt.ago(PB.now() - round.priceAt) : '';
    if (!initial) checkCloseAlert(round, left);
  }

  // ---------- 各块 ----------
  // 顶上一行: 这一轮(和走了多少的细条)、距收盘、Up 的最新成交价、几个数。一眼看清现在是什么情况, 别的都在下面
  function drawHero(data) {
    var round = data.round, offset = PB.meta.utcOffset || 0, interval = data.interval || PB.meta.interval, hero = PB.clear(parts.hero);
    var price = round.price, has = price != null;
    parts.clock = h('b', { class: 'num live-big' }, '');
    parts.bar = h('i');
    parts.priceAge = h('span', null, '');
    function fact(label, value) { return h('span', null, label + ' ', h('b', { class: 'num' }, value)); }
    hero.appendChild(h('div', { class: 'live-status' },
      h('div', { class: 'live-round' },
        h('h2', null, roundLabel(round.start, round.end, offset, interval) + ' 这一轮'),
        h('div', { class: 'sub' }, round.title || ''),
        h('div', { class: 'countdown', title: '这一轮已经过去了多少' }, parts.bar)),
      h('div', { class: 'live-stat' }, h('div', { class: 'label' }, '距收盘'), parts.clock),
      h('div', { class: 'live-stat', title: '成交每隔几秒拉一次, 接口给出成交也要一两秒, 所以这个价格比右边的订单簿慢几秒。行情走得快的时候, 以订单簿的买一、卖一为准。' },
        h('div', { class: 'label' }, 'Up 的最新成交价', parts.priceAge),
        h('div', { class: 'live-price' }, h('b', { class: 'num live-big' }, has ? price.toFixed(3) : '–'),
          h('span', { class: 'muted' }, has ? '≈ ' + fmt.pct(price, 0) + ' 收涨 · Down ' + (1 - price).toFixed(3) : '还没有成交'))),
      h('div', { class: 'live-facts' },
        fact(PB.marketSymbol() + ' 开盘价', round.startPrice == null ? '–' : fmt.num(round.startPrice, 2)),
        fact('成交额', fmt.compact(round.volume || 0) + ' USDT'),
        // 其中开盘前成交的(看板给了才有; 还没开盘的下一轮全是开盘前的, 不另写)
        round.pre != null && round.volume > 0 && round.pre < round.volume ? fact('其中盘前', fmt.compact(round.pre) + ' USDT') : null,
        fact('地址', fmt.int(round.accounts)),
        fact('笔数', fmt.int(round.events)))));
  }

  function drawChart(round, interval) {
    var key = round.start + ':' + JSON.stringify(round.path || []);
    if (key === state.chartKey && parts.chart.firstChild) return;
    state.chartKey = key;
    var node = h('div'), points = round.path || [];
    PB.clear(parts.chart).appendChild(node);
    if (!points.length) { node.appendChild(ui.empty('这一轮还没有成交', '开盘后有成交了这里会画出价格走势。')); return; }
    PB.charts.line(node, {
      label: 'Up 的价格走势', height: 240, series: [{ name: 'Up 价格', cls: 'up', points: points }],
      xDomain: [0, interval], yDomain: [0, 1], yTicks: [0, 0.25, 0.5, 0.75, 1],
      yFormat: function (value) { return value.toFixed(2); }, valueFormat: function (value) { return value.toFixed(3); },
      xFormat: moment, head: function (x) { return '开盘后 ' + moment(x); },
      extra: function (index) { return [{ label: 'Down 价格', value: (1 - points[index][1]).toFixed(3) }]; }
    });
  }

  // 钱往哪边走: 一行一项(全场主动成交、聪明钱、观察列表), 细条 + 右边的数
  function drawFlows(round, data) {
    var box = PB.clear(parts.flows), taker = round.taker || [0, 0, 0, 0], flow = round.flow || {};
    var upPush = taker[0] + taker[3], downPush = taker[1] + taker[2];
    function row(title, hint, a, b, figure) {
      return h('div', { class: 'flow-row', title: hint }, h('span', { class: 'what' }, title), slimBar(a, b, 'Up', 'Down'), h('span', { class: 'figure' }, figure));
    }
    var rows = [row('全场主动成交', '吃单的人在推哪一边: 主动买 Up 或主动卖 Down 算看涨, 反过来算看跌', upPush, downPush,
      upPush + downPush ? [h('b', { class: 'num' }, '看涨 ' + fmt.pct(upPush / (upPush + downPush), 0)), ' · ' + fmt.compact(upPush) + ' / ' + fmt.compact(downPush)] : '还没有成交')];
    [['smart', '聪明钱买入', '昨天和今天合计盈利最多的 ' + (data.smart || []).length + ' 个地址'], ['watch', '观察列表买入', '你关注的地址']].forEach(function (group) {
      var amounts = flow[group[0]] || [0, 0, 0, 0];
      var members = (round.positions || []).filter(function (position) { return position.group === group[0]; });
      var inRound = members.length, upCnt = 0, downCnt = 0;
      members.forEach(function (p) {
        var net = p.sharesA - p.sharesB;
        if (net >= PB.MICRO) upCnt++;
        else if (net <= -PB.MICRO) downCnt++;
      });
      var consensus = null;
      if (upCnt + downCnt >= 2) {
        if (downCnt === 0 || upCnt >= downCnt * 2) {
          consensus = h('span', { class: 'chip flow-consensus up', title: '在场净持仓地址多数偏向 Up(' + upCnt + ' 涨 / ' + downCnt + ' 跌)' }, '多头一致');
        } else if (upCnt === 0 || downCnt >= upCnt * 2) {
          consensus = h('span', { class: 'chip flow-consensus down', title: '在场净持仓地址多数偏向 Down(' + upCnt + ' 涨 / ' + downCnt + ' 跌)' }, '空头一致');
        } else {
          consensus = h('span', { class: 'chip flow-consensus split', title: '在场净持仓地址方向分歧(' + upCnt + ' 涨 / ' + downCnt + ' 跌)' }, '多空分歧');
        }
      }
      var countPart = inRound + ' 个在场' + (upCnt + downCnt > 0 ? '(' + upCnt + ' 涨/' + downCnt + ' 跌)' : '');
      rows.push(row(group[1], group[2], amounts[0], amounts[1], inRound
        ? [consensus, consensus ? ' ' : null, h('b', { class: 'num' }, 'Up ' + fmt.compact(amounts[0]) + ' · Down ' + fmt.compact(amounts[1])), ' · ' + countPart + (amounts[2] + amounts[3] ? ' · 卖出 ' + fmt.compact(amounts[2] + amounts[3]) : '')]
        : '这一轮还没出手'));
    });
    box.appendChild(h('div', { class: 'flow-rows' }, rows));
    box.appendChild(ui.legend([{ cls: 'bg-up', label: 'Up / 看涨' }, { cls: 'bg-down', label: 'Down / 看跌' }]));
  }

  // which: 这张表是这一轮('now')还是上一轮('prev'): 每行后面的"对手方"看的是那一轮
  function positionColumns(win, which) {
    function bought(amount, shares) {
      return amount ? h('span', null, fmt.usd(amount), shares > 0 ? h('small', { class: 'muted' }, ' @' + fmt.price(amount / shares, 3)) : null) : h('span', { class: 'muted' }, '–');
    }
    var list = [
      { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (p) { return h('span', { class: 'addr-row' }, ui.address(p.address), groupChip(p.group)); } },
      { key: 'net', title: '净持仓', align: 'left', cls: 'left', tip: '手里 Up 和 Down 的份额相抵以后', cell: function (p) {
        var net = p.sharesA - p.sharesB;
        return Math.abs(net) < PB.MICRO ? h('span', { class: 'muted' }, '两边持平') : ui.side(net > 0 ? 0 : 1, (net > 0 ? 'Up ' : 'Down ') + fmt.usd(Math.abs(net), 0) + ' 份');
      } },
      { key: 'buy', title: '买入', tip: '各买了多少(金额 @ 平均价格)', cell: function (p) {
        var lines = [];
        if (p.buyA) lines.push(h('div', null, 'Up ', bought(p.buyA, p.buySharesA)));
        if (p.buyB) lines.push(h('div', null, 'Down ', bought(p.buyB, p.buySharesB)));
        return lines.length ? h('div', { class: 'buy-lines' }, lines) : h('span', { class: 'muted' }, '–');
      } },
      { key: 'sell', title: '卖出', cell: function (p) { return p.sellA + p.sellB ? fmt.usd(p.sellA + p.sellB) : h('span', { class: 'muted' }, '–'); } }
    ];
    if (win == null) {
      list.push({ key: 'ifUp', title: '若 Up 赢', tip: '按现在的持仓, 如果这一轮收涨, 这一轮的盈亏', cell: function (p) { return ui.pnl(p.cash + p.sharesA); } });
      list.push({ key: 'ifDown', title: '若 Down 赢', tip: '按现在的持仓, 如果这一轮收跌, 这一轮的盈亏', cell: function (p) { return ui.pnl(p.cash + p.sharesB); } });
    } else {
      list.push({ key: 'pnl', title: '这一轮盈亏', cell: function (p) {
        return ui.pnl(p.cash + (win === 0 ? p.sharesA : win === 1 ? p.sharesB : (p.sharesA + p.sharesB) / 2));
      } });
    }
    list.push({ key: 'last', title: '最近一笔', tip: '最后一笔成交在开盘后多久; 一共几笔写在提示里', cell: function (p) { return h('span', { title: fmt.int(p.fills) + ' 笔' }, moment(p.last)); } });
    list.push({ key: 'peers', title: '', align: 'right', cell: function (p) {
      var button = h('button', { class: 'btn small', type: 'button', title: '它' + (which === 'prev' ? '上一轮' : '这一轮') + '和谁成交了、和每个对手各做了多少、谁赢谁输' }, '对手方');
      button.addEventListener('click', function () { openPeers(p.address, which); });
      return button;
    } });
    return list;
  }

  function drawPositions(round) {
    var box = PB.clear(parts.positions), positions = round.positions || [];
    PB.data.wantNames(positions.map(function (position) { return position.address; }));
    if (!positions.length) {
      box.appendChild(ui.empty('观察的地址和聪明钱这一轮都还没出手', PB.watch.items.length || PB.watch.pending ? '' : '观察列表还是空的: 到排行榜里点地址前面的 ☆ 加几个进来。'));
      return;
    }
    box.appendChild(ui.table({ columns: positionColumns(round.win, 'now'), rows: positions, onRow: function (position) { PB.go('/address/' + position.address); } }));
  }

  // 成交动态每几秒重画一次。往下翻着看的时候不把人拽回顶部: 记住最上面露出来的是哪一笔、在哪, 重画后放回原处;
  // 上面又来了新成交, 给一个"有 N 笔新成交 · 回到顶部"。reset: 换了筛选, 从头看
  function drawFills(round, reset) {
    var box = parts.fills, old = box.querySelector('.fills'), anchor = null, oldTop = old ? old.scrollTop : 0;
    var same = !reset && state.fillsRound === round.start;
    if (old && same && oldTop > 4) {
      var top = old.getBoundingClientRect().top;
      Array.prototype.some.call(old.children, function (row) {
        var rect = row.getBoundingClientRect();
        if (rect.bottom <= top + 1) return false;
        anchor = { seq: row.getAttribute('data-seq'), offset: rect.top - top };
        return true;
      });
    }
    if (!same) state.fillsTop = null;
    state.fillsRound = round.start;
    PB.clear(box);
    var big = PB.meta.bigFill * PB.MICRO;
    var fills = (round.fills || []).filter(function (fill) {
      if (state.fills === 'watch') return fill.group === 'watch';
      if (state.fills === 'smart') return fill.group === 'smart';
      if (state.fills === 'big') return fill.usd >= big;
      return true;
    });
    if (!fills.length) { box.appendChild(ui.empty('还没有成交', '这里只列观察的地址、聪明钱, 以及单笔 ' + fmt.int(PB.meta.bigFill) + ' USDT 以上的大单。')); return; }
    fills = fills.slice(0, 80);
    // 要查昵称的: 成交的双方(大单的那一方不一定在观察列表或聪明钱里, 以前只查了对手)
    var peers = [];
    fills.forEach(function (fill) {
      [fill.address, fill.peer].forEach(function (address) {
        if (address && peers.length < 60 && peers.indexOf(address) < 0) peers.push(address);
      });
    });
    PB.data.wantNames(peers);
    var list = h('div', { class: 'fills' });
    fills.forEach(function (fill) {
      var name = PB.nameOf(fill.address) || fmt.short(fill.address);
      list.appendChild(h('div', { class: 'fill-row', 'data-seq': String(fill.seq) },
        // 开盘前的成交(这一轮的市场开盘以前就能下单): 分两行写"开盘前 / 2.4 秒", 鼠标停上去看几点几分几秒
        fill.t < 0 ? h('span', { class: 'num muted early', title: moment(fill.t) + '(' + fmt.clockSeconds(round.start + fill.t, PB.meta.utcOffset || 0) + ')' },
          h('span', null, '开盘前'), h('span', null, fmt.beforeOpen(-fill.t))) : h('span', { class: 'num muted' }, moment(fill.t)),
        h('div', { class: 'body' },
          h('div', { class: 'what' },
            groupChip(fill.group, fill.usd >= big), ' ',
            PB.link('/address/' + fill.address, { class: 'link', title: fill.address }, name), ui.apiTag(fill.address), ' ',
            h('span', { class: fill.buy ? '' : 'muted' }, fill.buy ? '买入 ' : '卖出 '), ui.side(fill.side), ' ',
            h('span', { class: 'num' }, fmt.usd(fill.shares, 0) + ' 份 @' + fmt.price(fill.price, 3))),
          peerLine(fill)),
        h('b', { class: 'num' }, fmt.usd(fill.usd))));
    });
    var newest = fills[0].seq, pill = h('button', { class: 'fills-new hidden', type: 'button' });
    function atTop() { state.fillsTop = newest; pill.classList.add('hidden'); }
    pill.addEventListener('click', function () { list.scrollTop = 0; atTop(); });
    list.addEventListener('scroll', function () { if (list.scrollTop <= 4) atTop(); }, { passive: true });
    box.appendChild(pill);
    box.appendChild(list);
    var again = anchor ? list.querySelector('[data-seq="' + anchor.seq + '"]') : null;
    if (again) list.scrollTop = again.getBoundingClientRect().top - list.getBoundingClientRect().top - anchor.offset;
    else if (same && oldTop > 4) list.scrollTop = oldTop;       // 看着的那一笔已经挤出去了: 至少停在原来的高度
    if (list.scrollTop <= 4 || state.fillsTop == null) { atTop(); return; }
    var count = fills.filter(function (fill) { return fill.seq > state.fillsTop; }).length;
    if (count) {
      pill.textContent = '上面有 ' + count + ' 笔新成交 · 回到顶部';
      pill.classList.remove('hidden');
    }
  }
  // 第二行: 挂单还是吃单, 和谁成交的
  function peerLine(fill) {
    var how = h('span', { title: fill.maker ? '它挂的单被别人吃掉了' : '它主动吃掉了别人挂的单' }, fill.maker ? '挂单' : '吃单');
    if (!fill.peer) return h('div', { class: 'peer' }, how);
    var same = fill.peer.toLowerCase() === fill.address.toLowerCase();
    var more = fill.peers > 1 ? h('span', { title: '这一笔吃单同时吃到了 ' + fill.peers + ' 个地址的挂单, 这里写的是其中最大的一个' }, '等 ' + fill.peers + ' 个') : null;
    var all = h('button', { class: 'link', type: 'button', title: '它这一轮和谁成交了、和每个对手各做了多少、若涨若跌谁赢谁输' }, '全部对手');
    all.addEventListener('click', function () { openPeers(fill.address, 'now'); });
    return h('div', { class: 'peer' }, how, ' · 对手 ',
      same ? h('span', { title: '吃到了自己挂的单' }, '它自己(自成交)')
        : PB.link('/address/' + fill.peer, { class: 'link', title: fill.peer }, PB.nameOf(fill.peer) || fmt.short(fill.peer)),
      same ? null : ui.apiTag(fill.peer), more, ' · ', all);
  }

  // ---------- 一个地址这一轮的对手方 ----------
  // 它这一轮(或上一轮)和谁成交了、和每个对手各做了多少、Up 赢 / Down 赢的话对每个对手是赚是赔; 结算了就是实际的输赢。
  // 用看板已经拉下来的实时成交算(不另外去问 predict.fun), 弹窗开着时每几秒更新一次
  var PEERS_EVERY = 3000, PEERS_SHOWN = 200;
  var peersMode = 'table';      // 对手方弹窗看表格、流向图还是时间线(记着, 下次打开还是它)
  function openPeers(address, which) {
    // sort: 表格按哪一列排(默认份额从多到少), 每 3 秒更新时照旧
    var view = { address: address || '', round: which === 'prev' ? 'prev' : 'now', start: null, serial: 0, timer: null, followed: false, sort: { key: 'shares', dir: 'desc' } };
    // 也认备注名和昵称(下拉里有候选)
    var picker = ui.addressInput({ value: view.address, placeholder: '地址, 或者备注名、昵称', 'aria-label': '看哪个地址的对手方(也认备注名、昵称)' }), input = picker.input;
    var find = h('button', { class: 'btn', type: 'button' }, '查');
    var tabs = h('div'), modes = h('div'), head = h('div', { class: 'addr-row live-peers-head' }), holder = h('div', { class: 'round-peers', role: 'status' });
    var flowView = null, lastReply = null;     // 流向图: 同一个地址、同一轮一直用这一张(每几秒更新数字, 缩放、选中的都留着)
    var lineView = null;                       // 时间线: 每次更新照新的数重画
    var copy = h('button', { class: 'btn', type: 'button', disabled: true, title: '把全部对手的地址复制下来(和表格现在的顺序一样), 一行一个' }, '复制对手地址');
    var open = h('button', { class: 'btn', type: 'button', disabled: !PB.isAddress(view.address), title: '打开这个地址的页面' }, '打开地址页');
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    var peers = [];
    close.addEventListener('click', ui.closeModal);
    open.addEventListener('click', function () { if (PB.isAddress(view.address)) { ui.closeModal(); PB.go('/address/' + view.address); } });
    copy.addEventListener('click', function () {
      if (peers.length) PB.copy(peers.join('\n'), '已复制 ' + fmt.int(peers.length) + ' 个对手的地址, 一行一个');
    });
    function choose() {
      var got = picker.resolve();
      if (got.error) { PB.clear(holder).appendChild(h('p', { class: 'note loss' }, got.error)); input.focus(); return; }
      input.value = got.address;
      view.address = got.address;
      view.start = null;
      view.followed = false;
      open.disabled = false;
      ask(true);
    }
    find.addEventListener('click', choose);
    input.addEventListener('keydown', function (event) { if (event.key === 'Enter') choose(); });
    function drawTabs() {
      PB.clear(tabs).appendChild(ui.seg([{ value: 'now', label: '这一轮' }, { value: 'prev', label: '上一轮' }], view.round, function (value) {
        view.round = value;
        view.start = null;
        view.followed = false;
        drawTabs();
        ask(true);
      }, '看哪一轮'));
    }
    drawTabs();
    modes.appendChild(ui.seg([{ value: 'table', label: '表格' }, { value: 'flow', label: '流向图', title: '它和对手之间钱往哪边走; 点对手旁边的 + 再看那个对手这一轮的对手方' },
      { value: 'timeline', label: '时间线', title: '每个对手一行, 从开盘前到收盘, 看谁先谁后和它成交' }], peersMode, function (value) {
      peersMode = value;
      if (lastReply) paint(lastReply);
    }, '看表格还是流向图'));
    ui.modal('对手方(实时)', h('div', null,
      h('div', { class: 'addr-row peer-find' }, input, picker.list, find, tabs, modes),
      head, holder), [copy, open, close], 'table');
    // fresh: 换了地址或者换了哪一轮, 马上重问(之前问着的回答不要了)
    function ask(fresh) {
      clearTimeout(view.timer);
      if (!holder.isConnected) return;
      if (!PB.isAddress(view.address)) {
        PB.clear(holder).appendChild(h('p', { class: 'note' }, '粘贴一个地址, 点"查": 看它这一轮和谁成交了、对每个对手是赚是赔。'));
        return;
      }
      var serial = ++view.serial;
      if (fresh) PB.clear(holder).appendChild(h('p', { class: 'note' }, '正在读取…'));
      PB.source.livePeers(view.address, view.round).then(function (reply) {
        if (!holder.isConnected || serial !== view.serial) return;
        // 看着的这一轮收盘了、新的一轮开始了: 接着看刚才那一轮(它现在是"上一轮")
        if (view.round === 'now' && view.start != null && reply.round && reply.round.start !== view.start) {
          view.round = 'prev';
          view.followed = true;
          drawTabs();
          ask(false);
          return;
        }
        paint(reply);
        // 结算以前一直跟着更新(还没有上一轮的, 等它出来); 没联网的不用再问
        var again = reply.enabled !== false && !(reply.round && reply.win != null);
        if (again) view.timer = setTimeout(function () { ask(false); }, PEERS_EVERY);
      }, function (error) {
        if (!holder.isConnected || serial !== view.serial) return;
        PB.clear(holder).appendChild(h('p', { class: 'note loss' }, '没能读出来: ' + ((error && error.message) || error) + '。过几秒再试。'));
        view.timer = setTimeout(function () { ask(false); }, PEERS_EVERY * 2);
      });
    }
    function paint(reply) {
      lastReply = reply;
      PB.clear(head);
      PB.clear(holder);
      peers = [];
      copy.disabled = true;
      if (reply.enabled === false) { holder.appendChild(ui.empty('没有实时数据', '看板没有联网(没有 API Key 或者用了 --offline)。')); return; }
      var round = reply.round;
      if (!round) {
        holder.appendChild(ui.empty(view.round === 'prev' ? '还没有上一轮' : '正在连接实时数据…',
          view.round === 'prev' ? '实时监控开着的时候, 收盘的那一轮才会留在这里。' : '稍等几秒。'));
        return;
      }
      view.start = round.start;
      var offset = PB.meta.utcOffset || 0, win = reply.win, left = round.end - PB.now();
      var status = win != null ? ui.side(win, win === 2 ? '平局' : (win === 0 ? 'Up' : 'Down') + ' 赢')
        : left > 0 ? h('span', { class: 'chip ok' }, '进行中 · 还剩 ' + moment(left)) : h('span', { class: 'chip busy' }, '已收盘, 等结算');
      head.appendChild(ui.address(reply.address, { star: false }));
      head.appendChild(h('span', { class: 'muted' }, (view.round === 'prev' ? '上一轮 ' : '这一轮 ') + fmt.clock(round.start, offset) + '–' + fmt.clock(round.end, offset)));
      head.appendChild(status);
      if (view.followed) head.appendChild(h('span', { class: 'note' }, '刚才那一轮收盘了, 接着看它(点"这一轮"看新开的一轮)'));
      var at = {};
      (reply.fields || []).forEach(function (name, index) { at[name] = index; });
      var me = String(reply.address || '').toLowerCase();
      var smart = new Set(((latest && latest.smart) || []).map(function (item) { return String(item.address).toLowerCase(); }));
      var rows = (reply.rows || []).map(function (line) {
        var row = { address: line[at.address], fills: line[at.fills], taker: line[at.taker_usd], maker: line[at.maker_usd], buy: line[at.buy_usd], sell: line[at.sell_usd],
          shares: line[at.shares], ifA: line[at.if_a], ifB: line[at.if_b], first: line[at.t_first], last: line[at.t_last] };
        row.usd = row.taker + row.maker;
        row.self = row.address.toLowerCase() === me;
        row.edge = win === 0 ? row.ifA : win === 1 ? row.ifB : win === 2 ? (row.ifA + row.ifB) / 2 : null;
        row.group = PB.watch.has(row.address) ? 'watch' : smart.has(row.address.toLowerCase()) ? 'smart' : null;
        return row;
      });
      var p = reply.position;
      if (p) {
        holder.appendChild(h('p', { class: 'note' }, '它的持仓: Up ' + fmt.usd(p.sharesA, 0) + ' 份 · Down ' + fmt.usd(p.sharesB, 0) + ' 份 · ',
          win == null ? ['若 Up 赢这一轮盈亏 ', ui.pnl(p.cash + p.sharesA), ' · 若 Down 赢 ', ui.pnl(p.cash + p.sharesB)]
            : ['这一轮盈亏 ', ui.pnl(p.cash + (win === 0 ? p.sharesA : win === 1 ? p.sharesB : (p.sharesA + p.sharesB) / 2))],
          '(含手续费)'));
      }
      if (!rows.length) {
        holder.appendChild(ui.empty('它' + (view.round === 'prev' ? '上一轮' : '这一轮') + '还没有成交', '有成交以后, 这里每几秒更新一次。'));
        return;
      }
      var others = rows.filter(function (row) { return !row.self; }).length;
      copy.disabled = !others;
      var total = PB.sum(rows, function (row) { return row.usd; });
      var summary = [fmt.int(others) + ' 个对手 · 成交额 ' + fmt.usd(total) + ' · '];
      if (win == null) {
        summary.push('对各个对手的输赢合计: 若 Up 赢 ', ui.pnl(PB.sum(rows, function (row) { return row.ifA; })), ' · 若 Down 赢 ', ui.pnl(PB.sum(rows, function (row) { return row.ifB; })));
      } else {
        var won = rows.filter(function (row) { return !row.self && row.edge > 0; }).length, lost = rows.filter(function (row) { return !row.self && row.edge < 0; }).length;
        summary.push('它赢了 ' + won + ' 个、输给 ' + lost + ' 个 · 对各个对手的输赢合计 ', ui.pnl(PB.sum(rows, function (row) { return row.edge; })));
      }
      summary.push('(按结算价算, 不含手续费和返佣; 对手那边正好相反)');
      holder.appendChild(h('p', { class: 'note' }, summary));
      if (peersMode === 'timeline') {
        peers = rows.filter(function (row) { return !row.self; }).map(function (row) { return row.address; });
        var lineRows = PB.calc.flowLiveRows(reply);
        var lineOptions = { rows: lineRows, focus: reply.address, start: round.start, interval: round.end - round.start, live: win == null,
          clock: function (seconds) { return fmt.clockSeconds(seconds, offset); } };
        // 换了地址、换了哪一轮: 横轴(这一轮的开盘、收盘)跟着换, 重新建一张
        var lineKey = String(reply.address).toLowerCase() + '|' + round.start;
        if (!lineView || lineView.key !== lineKey) { lineView = PB.flow.timeline(lineOptions); lineView.key = lineKey; } else lineView.update(lineRows);
        holder.appendChild(lineView.root);
        holder.appendChild(h('p', { class: 'note' }, win == null ? '用看板已经拉下来的实时成交算, 每 ' + PEERS_EVERY / 1000 + ' 秒更新一次; 还没结算的条是灰的。' : '这一轮已经结算。'));
        copy.disabled = !peers.length;
        return;
      }
      if (peersMode === 'flow') {
        peers = rows.filter(function (row) { return !row.self; }).map(function (row) { return row.address; });
        var flowKey = String(reply.address).toLowerCase() + '|' + round.start, flowRows = PB.calc.flowLiveRows(reply);
        if (!flowView || flowView.key !== flowKey) {
          var whichRound = view.round;
          flowView = PB.flow.create({
            focus: reply.address,
            rows: flowRows,
            live: win == null,
            zone: PB.flow.zone(round.start),
            when: function (first, last) {
              if (first == null || last == null || first === last) return fmt.clockSeconds(first == null ? last : first, offset);
              return fmt.clockSeconds(first, offset) + '–' + fmt.clockSeconds(last, offset);
            },
            // 别的地址这一轮的对手方: 也是看板已经拉下来的实时成交算的(不另外去问 predict.fun)
            expand: function (other) { return PB.source.livePeers(other, whichRound).then(function (theirs) { return PB.calc.flowLiveRows(theirs); }); },
            open: function (other) { ui.closeModal(); PB.go('/address/' + other); },
            title: '资金流向图(' + fmt.clock(round.start, offset) + ' 那一轮, 实时)',
            file: 'predict-flow-' + PB.fileTag() + String(reply.address).slice(0, 10) + '-' + fmt.clock(round.start, offset).replace(':', '')
          });
          flowView.key = flowKey;
        } else {
          flowView.update(flowRows);
        }
        holder.appendChild(flowView.root);
        holder.appendChild(h('p', { class: 'note' }, win == null ? '用看板已经拉下来的实时成交算, 每 ' + PEERS_EVERY / 1000 + ' 秒更新一次; 还没结算的线是灰的, 鼠标停上去看若涨 / 若跌的输赢。' : '这一轮已经结算。'));
        copy.disabled = !peers.length;
        return;
      }
      var columns = [
        { key: 'address', title: '对手', align: 'left', cls: 'left', cell: function (row) {
          return h('span', { class: 'addr-row' }, ui.address(row.address, { star: false }), groupChip(row.group), row.self ? h('span', { class: 'chip', title: '吃到了自己挂的单' }, '自成交') : null);
        } },
        { key: 'shares', title: '份额', sort: true, tip: '它和这个对手成交了多少份(每份结算时值 1 USDT 或 0)', cell: function (row) { return fmt.usd(row.shares, 0); } }
      ];
      if (win == null) {
        columns.push({ key: 'ifA', title: '若 Up 赢', sort: true, tip: '如果这一轮收涨, 它和这个对手的这些成交赚多少(不含手续费和返佣); 对手正好相反', cell: function (row) { return ui.pnl(row.ifA); } });
        columns.push({ key: 'ifB', title: '若 Down 赢', sort: true, tip: '如果这一轮收跌, 它和这个对手的这些成交赚多少(不含手续费和返佣); 对手正好相反', cell: function (row) { return ui.pnl(row.ifB); } });
      } else {
        columns.push({ key: 'edge', title: '它的输赢', sort: true, tip: '按结算价算, 它和这个对手在这一轮的成交赚了还是亏了(不含手续费和返佣); 对手正好相反', cell: function (row) { return ui.pnl(row.edge); } });
      }
      columns.push(
        { key: 'usd', title: '成交额', sort: true, cell: function (row) { return fmt.usd(row.usd); } },
        { key: 'fills', title: '笔数', sort: true, cell: function (row) { return fmt.int(row.fills); } },
        { key: 'taker', title: '它吃单占比', sort: true, tip: '它主动去吃对方挂的单的那部分(其余是对方来吃它挂的单)', cell: function (row) { return fmt.pct(row.usd ? row.taker / row.usd : null, 0); } },
        { key: 'buy', title: '它买入', sort: true, cell: function (row) { return row.buy ? fmt.usd(row.buy) : h('span', { class: 'muted' }, '–'); } },
        { key: 'sell', title: '它卖出', sort: true, cell: function (row) { return row.sell ? fmt.usd(row.sell) : h('span', { class: 'muted' }, '–'); } },
        { key: 'time', title: '成交时间', sort: true, align: 'left', cls: 'left nowrap', tip: '它俩第一笔到最后一笔成交, 距这一轮开盘多久("开盘前 N 秒"是这一轮开盘以前就成交了的, 也算这一轮; 鼠标停上去看几点几分几秒)', cell: function (row) {
          return h('span', { title: fmt.openSpan(row.first, row.last, clock) }, fmt.openSpan(row.first, row.last));
        } });
      function clock(seconds) { return fmt.clockSeconds(round.start + seconds, offset); }
      var tableBox = h('div'), more = h('p', { class: 'note' });
      holder.appendChild(tableBox);
      holder.appendChild(more);
      // "开盘前"的成交也是这一轮的: 这一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了
      if (rows.some(function (row) { return row.first < 0; })) {
        holder.appendChild(h('p', { class: 'note' }, '成交时间按这一轮开盘(' + fmt.clock(round.start, offset) + ')算; 写着"开盘前"的, 是这一轮的市场开盘以前就成交了的(早早挂着的单被吃了), 也算在这一轮里。'));
      }
      holder.appendChild(h('p', { class: 'note' }, win == null ? '用看板已经拉下来的实时成交算, 每 ' + PEERS_EVERY / 1000 + ' 秒更新一次。' : '这一轮已经结算。'));
      // 排序: 默认份额从多到少, 点表头换一列、再点倒过来; 结算前后"若涨 / 若跌"和"它的输赢"互相换着用
      function drawTable() {
        var key = view.sort.key;
        if (win != null && (key === 'ifA' || key === 'ifB')) key = 'edge';
        if (win == null && key === 'edge') key = 'ifA';
        var sorted = PB.calc.sortPeers(rows, key, view.sort.dir);
        peers = sorted.filter(function (row) { return !row.self; }).map(function (row) { return row.address; });
        PB.data.wantNames(sorted.slice(0, 60).map(function (row) { return row.address; }));
        PB.clear(tableBox).appendChild(ui.table({ columns: columns, rows: sorted.slice(0, PEERS_SHOWN), sort: { key: key, dir: view.sort.dir },
          onSort: function (picked) { view.sort = PB.calc.nextPeerSort({ key: key, dir: view.sort.dir }, picked); drawTable(); } }));
        more.textContent = rows.length > PEERS_SHOWN ? '只列出排在前面的 ' + PEERS_SHOWN + ' 个对手; "复制对手地址"复制的是全部 ' + fmt.int(peers.length) + ' 个(和表格的顺序一样)。' : '';
      }
      drawTable();
    }
    ask(true);
  }

  // ---------- 订单簿 ----------
  var BOOK_PRESETS = [100, 500, 1000, 5000];
  function syncBookPresets() {
    if (!parts || !parts.bookPresets) return;
    parts.bookPresets.forEach(function (item) {
      var on = book.spend === item.amount;
      item.node.classList.toggle('active', on);
      item.node.setAttribute('aria-pressed', on ? 'true' : 'false');
    });
  }
  function setBookSpend(amount) {
    var value = Math.max(1, Math.min(1e7, Math.round(Number(amount) || 0)));
    book.spend = value;
    if (parts && parts.bookSpend) parts.bookSpend.value = value;
    syncBookPresets();
    saveBook();
    drawBook(true);
  }
  function bookStat(label, value, note, title) {
    return h('div', { title: title || null }, h('div', { class: 'label' }, label), h('div', { class: 'value' }, value, note ? h('small', null, note) : null));
  }
  function ladderRows(levels, kind, count, top, digits, onPick) {
    var rows = [], total = 0, totalUsd = 0;
    for (var i = 0; i < count; i++) {
      var level = levels[i];
      if (!level) { rows.push(h('div', { class: 'ladder-row none' }, i === 0 ? (kind === 'ask' ? '没有卖盘' : '没有买盘') : '')); continue; }
      var price = level[0], size = level[1], usd = price * size;
      total += size;
      totalUsd += usd;
      var clickable = kind === 'ask' && typeof onPick === 'function' && totalUsd > 0;
      var need = clickable ? Math.max(1, Math.floor(totalUsd + 1e-6)) : 0;
      var attrs = clickable ? {
        class: 'ladder-row ' + kind + ' clickable',
        role: 'button',
        tabindex: 0,
        title: '点这一档: 把试算金额设为 ' + fmt.num(need, 0) + ' USDT(吃到 ' + price.toFixed(digits) + ', 共 ' + (i + 1) + ' 档)'
      } : { class: 'ladder-row ' + kind };
      var row = h('div', attrs,
        h('i', { class: 'depth', style: { width: (top > 0 ? total / top * 100 : 0).toFixed(1) + '%' } }),
        h('span', { class: 'price' }, price.toFixed(digits)),
        h('span', null, fmt.num(size, 0)),
        h('span', null, fmt.num(usd, 0)),
        h('span', null, fmt.num(total, 0)));
      if (clickable) {
        (function (pickAmount) {
          function pick() { onPick(pickAmount); }
          row.addEventListener('click', pick);
          row.addEventListener('keydown', function (event) {
            if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); pick(); }
          });
        })(need);
      }
      rows.push(row);
    }
    return rows;
  }
  function drawBook(force) {
    if (!parts || !parts.book) return;
    var data = bookData, offset = PB.meta.utcOffset || 0, sideName = book.side === 0 ? 'Up' : 'Down';
    var raw = data && data.book;
    // 顶上的小字: 哪一轮、多久前更新的, 这份盘口还能不能当实时的看(不能就标红)
    var when = data && data.start ? fmt.clock(data.start, offset) + '–' + fmt.clock(data.end, offset) + (book.next ? ' 下一轮' : ' 这一轮') : '';
    var look = bookLook(when, data, PB.now(), bookFailed, book.next), doubtful = look.doubtful;
    parts.bookStamp.textContent = look.text;
    parts.bookStamp.className = 'sub' + (doubtful ? ' loss' : '');
    var key = JSON.stringify([book.next, book.side, book.rows, book.spend, data && data.start, raw && raw.bids, raw && raw.asks, data && data.error, !!(raw && doubtful)]);
    if (!force && key === bookKey && parts.book.firstChild) return;
    bookKey = key;
    var box = PB.clear(parts.book);
    if (!raw) {
      parts.bookSide.textContent = 'USDT 市价买入 ' + sideName + ':';
      parts.bookHit.textContent = '–';
      if (parts.bookEdge) { parts.bookEdge.textContent = ''; parts.bookEdge.className = 'book-edge num'; }
      box.appendChild(ui.empty(data && data.error ? '暂时拿不到盘口' : '正在获取盘口…',
        data && data.error ? data.error + (book.next ? '。下一轮的市场一般在开盘前几分钟才建出来。' : '') : ''));
      return;
    }
    var sides = PB.calc.bookSides(raw, book.side), bids = sides.bids, asks = sides.asks;
    var bid = bids.length ? bids[0][0] : null, ask = asks.length ? asks[0][0] : null;
    var mid = bid != null && ask != null ? (bid + ask) / 2 : null, spread = bid != null && ask != null ? ask - bid : null;
    var digits = bids.concat(asks).some(function (level) { return Math.abs(level[0] * 100 - Math.round(level[0] * 100)) > 1e-6; }) ? 3 : 2;
    box.appendChild(h('div', { class: 'book-stats' },
      bookStat('买一', bid == null ? '–' : bid.toFixed(digits), bid == null ? '' : fmt.num(bids[0][1], 0) + ' 份', '想买 ' + sideName + ' 的挂单里出价最高的'),
      bookStat('卖一', ask == null ? '–' : ask.toFixed(digits), ask == null ? '' : fmt.num(asks[0][1], 0) + ' 份', '想卖 ' + sideName + ' 的挂单里要价最低的'),
      bookStat('价差', spread == null ? '–' : spread.toFixed(digits), spread == null || !mid ? '' : fmt.pct(spread / mid, 1), '卖一 − 买一; 百分比是相对中间价'),
      bookStat('中间价', mid == null ? '–' : mid.toFixed(3), '', '(买一 + 卖一) ÷ 2')));

    // 双边盘口合价: Up 卖一 + Down 卖一 = 1 + 价差(双边同时吃单的成本, > 1.06 流动性偏薄, < 1.00 盘口倒挂)
    var upSide = PB.calc.bookSides(raw, 0), downSide = PB.calc.bookSides(raw, 1);
    var upAsk = upSide.asks.length ? upSide.asks[0][0] : null, downAsk = downSide.asks.length ? downSide.asks[0][0] : null;
    var upBid = upSide.bids.length ? upSide.bids[0][0] : null, downBid = downSide.bids.length ? downSide.bids[0][0] : null;
    var askSum = upAsk != null && downAsk != null ? upAsk + downAsk : null;
    var bidSum = upBid != null && downBid != null ? upBid + downBid : null;
    if (askSum != null || bidSum != null) {
      var dualBadge = null;
      if (askSum != null) {
        if (askSum < 1 - 1e-6) {
          dualBadge = h('span', { class: 'chip ok', title: 'Up 卖一 + Down 卖一 小于 1.00, 存在盘口倒挂' }, '倒挂 +' + fmt.pct(1 - askSum, 1));
        } else if (askSum >= 1.06 - 1e-6) {
          dualBadge = h('span', { class: 'chip bad', title: '双边卖一合价偏高(价差 ≥ 0.06), 此时市价吃单摩擦较大' }, '流动性偏薄');
        } else {
          dualBadge = h('span', { class: 'chip', title: '双边卖一合价正常(1.00 ~ 1.06)' }, '价差正常');
        }
      }
      box.appendChild(h('div', { class: 'book-dual', title: '在二元共享盘口中, Up 卖一 + Down 卖一 = 1 + 买卖价差, 反映双边吃单摩擦与做市流动性' },
        h('span', { class: 'dual-item' }, '双边吃单合价 ', h('b', { class: 'num' }, askSum == null ? '–' : askSum.toFixed(digits)),
          askSum == null ? null : h('small', { class: 'muted' }, ' (' + upAsk.toFixed(digits) + '+' + downAsk.toFixed(digits) + ')')),
        dualBadge,
        bidSum == null ? null : h('span', { class: 'dual-item muted' }, '挂单合价 ', h('b', { class: 'num' }, bidSum.toFixed(digits)))));
    }

    // 盘口附近两边的挂单量
    var center = mid != null ? mid : (bid != null ? bid : ask);
    var nearBid = PB.sum(bids, function (level) { return center != null && level[0] >= center - BOOK_NEAR - 1e-9 ? level[1] : 0; });
    var nearAsk = PB.sum(asks, function (level) { return center != null && level[0] <= center + BOOK_NEAR + 1e-9 ? level[1] : 0; });
    var near = nearBid + nearAsk, bar = h('div', { class: 'segbar thick', role: 'img', 'aria-label': '买盘 ' + fmt.pct(near ? nearBid / near : 0, 0) + ', 卖盘 ' + fmt.pct(near ? nearAsk / near : 0, 0) });
    if (!(near > 0)) bar.appendChild(h('span', { class: 'none' }));
    else {
      if (nearBid > 0) bar.appendChild(h('span', { class: 'bid', style: { width: (nearBid / near * 100).toFixed(1) + '%' } }));
      if (nearAsk > 0) bar.appendChild(h('span', { class: 'ask', style: { width: (nearAsk / near * 100).toFixed(1) + '%' } }));
    }
    box.appendChild(h('div', { style: { 'margin-bottom': '12px' }, title: '中间价上下 ' + Math.round(BOOK_NEAR * 100) + ' 分钱以内, 两边各挂了多少份。买盘厚说明有人在下面接, 卖盘厚说明上面有人在压' },
      h('div', { class: 'card-head', style: { 'margin-bottom': '6px' } },
        h('span', null, '盘口附近的挂单'),
        h('span', { class: 'sub num' }, near > 0 ? '买盘 ' + fmt.num(nearBid, 0) + ' 份(' + fmt.pct(nearBid / near, 0) + ') · 卖盘 ' + fmt.num(nearAsk, 0) + ' 份' : '附近没有挂单')),
      bar));

    // 试算: 现在拿这么多钱去吃卖盘, 能买到什么价
    var hit = PB.calc.sweep(asks, book.spend);
    parts.bookSide.textContent = 'USDT 市价买入 ' + sideName + ':';
    parts.bookHit.textContent = PB.calc.sweepText(hit, ask, digits, doubtful);
    if (parts.bookEdge) {
      if (hit.shares > 0 && hit.spent > 0) {
        var winProfit = hit.shares - hit.spent, winRoi = winProfit / hit.spent;
        parts.bookEdge.textContent = '若 ' + sideName + ' 赢: 兑付 ' + fmt.num(hit.shares, 0) + ' USDT · 净赚 ' +
          (winProfit >= 0 ? '+' : '') + fmt.num(winProfit, 0) + ' USDT (' + (winRoi >= 0 ? '+' : '') + fmt.pct(winRoi, 1) +
          ') · 若输亏 ' + fmt.num(hit.spent, 0) + ' USDT';
        parts.bookEdge.className = 'book-edge num ' + (winProfit > 0 ? 'gain' : winProfit < 0 ? 'loss' : 'muted');
      } else {
        parts.bookEdge.textContent = '';
        parts.bookEdge.className = 'book-edge num';
      }
    }
    syncBookPresets();

    // 档位: 卖盘在上(离成交价最近的在最下面), 买盘在下; 实际挂单不足 count 档时不塞空行, 免得上方留一大片空白把买盘挤出首屏
    var count = book.rows, shown = function (levels) { return PB.sum(levels.slice(0, count), function (level) { return level[1]; }); };
    var top = Math.max(shown(bids), shown(asks));
    var askRows = Math.min(count, Math.max(asks.length, 1)), bidRows = Math.min(count, Math.max(bids.length, 1));
    var ladder = h('div', { class: 'ladder' },
      h('div', { class: 'ladder-head' }, h('span', null, sideName + ' 价格'), h('span', null, '份数'), h('span', { title: '价格 × 份数(USDT)' }, '金额(USDT)'), h('span', { title: '从最优价到这一档一共多少份; 底色的长度就是它' }, '累计份数')),
      ladderRows(asks, 'ask', askRows, top, digits, setBookSpend).reverse(),
      h('div', { class: 'ladder-mid' },
        h('span', null, '中间价 ', h('b', { class: 'num' }, mid == null ? '–' : mid.toFixed(3))),
        h('span', null, '价差 ', h('b', { class: 'num' }, spread == null ? '–' : spread.toFixed(digits))),
        h('span', null, '市场给 ' + sideName + ' 的概率 ≈ ', h('b', { class: 'num' }, mid == null ? '–' : fmt.pct(mid, 0)))),
      ladderRows(bids, 'bid', bidRows, top, digits));
    box.appendChild(ladder);
    var more = h('button', { class: 'link', type: 'button' }, count > 10 ? '只显示 10 档' : '显示 20 档');
    more.addEventListener('click', function () { book.rows = count > 10 ? 10 : 20; saveBook(); drawBook(true); });
    box.appendChild(h('div', { class: 'pager', style: { padding: '6px 0 0', 'border-top': '0' } },
      ui.legend([{ cls: 'bg-loss', label: '卖盘: 想卖 ' + sideName + ' 的挂单' }, { cls: 'bg-gain', label: '买盘: 想买 ' + sideName + ' 的挂单' }]),
      h('span', { class: 'spacer' }), more));
    box.appendChild(h('p', { class: 'note', style: { 'margin-top': '4px' }, title: '接口只给每个价位的总量, 看不到是谁挂的' },
      '全部挂单: 买盘 ' + fmt.num(PB.sum(bids, function (level) { return level[1]; }), 0) + ' 份 / ' + bids.length + ' 档 · 卖盘 ' +
      fmt.num(PB.sum(asks, function (level) { return level[1]; }), 0) + ' 份 / ' + asks.length + ' 档 · 只有各价位的总量, 看不到是谁挂的'));
  }
  function saveBook() { PB.store.set('book', { side: book.side, rows: book.rows, spend: book.spend }); }
  // 下一次问订单簿: 只留一个定时器(先清掉之前排的), 免得同时有两串在问
  function scheduleBook(delay) {
    clearTimeout(bookTimer);
    bookTimer = setTimeout(pollBook, delay);
  }
  var bookVis = false;
  function pollBook() {
    clearTimeout(bookTimer);
    bookTimer = null;
    if (!parts || !parts.book || !parts.box.isConnected) return;      // 页面换掉了, 不再问
    if (bookBusy) return;                                              // 正在问: 回来以后会排下一次
    if (document.hidden) return;
    bookBusy = true;
    var asked = book.next;
    PB.source.book(asked).then(function (data) {
      bookFailed = false;
      if (asked === book.next) bookData = data;
    }, function () { bookFailed = true; }).then(function () {
      bookBusy = false;
      if (!parts || !parts.book || !parts.box.isConnected) return;
      drawBook();
      if (document.hidden) return;
      // 问的时候换成了另一轮: 这一份不是要的, 马上按新的再问一次
      scheduleBook(asked === book.next ? 1000 : 0);
    });
  }
  if (!bookVis && typeof document !== 'undefined' && document.addEventListener) {
    bookVis = true;
    document.addEventListener('visibilitychange', function () {
      if (!document.hidden && parts && parts.book && parts.box.isConnected) scheduleBook(0);
    });
  }
  function bookCard() {
    var controls = h('div', { class: 'addr-row' }), spend = h('input', { class: 'input num', type: 'number', min: 1, step: 100, value: book.spend, 'aria-label': '试算用多少 USDT', style: { width: '84px', height: '26px' } });
    controls.appendChild(ui.seg([{ value: 'now', label: '本轮' }, { value: 'next', label: '下一轮', title: '下一轮开盘前就已经可以挂单和成交了' }],
      book.next ? 'next' : 'now', function (value) {
        book.next = value === 'next'; bookData = null; drawBook(true);
        scheduleBook(0);
      }, '看哪一轮的订单簿'));
    controls.appendChild(ui.seg([{ value: 0, label: 'Up' }, { value: 1, label: 'Down' }], book.side, function (value) {
      book.side = +value; saveBook(); drawBook(true);
    }, '从哪个方向看'));
    // 打字时停一下就按新的数算(以前要回车或点别处才算); 离开输入框时写不对的改回 500
    spend.addEventListener('input', PB.debounce(function () {
      var value = Math.round(Number(spend.value));
      if (!(value >= 1 && value <= 1e7) || value === book.spend) return;
      book.spend = value;
      syncBookPresets();
      saveBook();
      drawBook(true);
    }, 300));
    spend.addEventListener('change', function () {
      var value = Math.round(Number(spend.value));
      book.spend = value >= 1 && value <= 1e7 ? value : 500;
      spend.value = book.spend;
      syncBookPresets();
      saveBook();
      drawBook(true);
    });
    parts.bookSpend = spend;
    parts.bookPresets = BOOK_PRESETS.map(function (amount) {
      var text = amount >= 1000 ? (amount / 1000) + 'K' : String(amount);
      var btn = h('button', { class: 'btn small book-preset' + (book.spend === amount ? ' active' : ''), type: 'button',
        'aria-pressed': book.spend === amount ? 'true' : 'false', title: '把试算金额设为 ' + fmt.int(amount) + ' USDT' }, text);
      btn.addEventListener('click', function () { setBookSpend(amount); });
      return { amount: amount, node: btn };
    });
    parts.bookStamp = h('span', { class: 'sub' }, '');
    parts.bookHit = h('span', null, '');
    parts.bookSide = h('span', null, 'USDT 市价买入');
    parts.bookEdge = h('div', { class: 'book-edge num' }, '');
    var card = h('section', { class: 'card' },
      h('div', { class: 'card-head', style: { 'margin-bottom': '4px' } }, h('h2', null, '订单簿'), controls),
      h('div', { class: 'card-head' }, parts.bookStamp),
      parts.book,
      h('div', { class: 'book-try-tools' },
        h('span', { class: 'muted' }, '快捷金额:'),
        h('span', { class: 'book-presets', role: 'group', 'aria-label': '快捷试算金额' }, parts.bookPresets.map(function (item) { return item.node; })),
        h('span', { class: 'muted book-try-hint' }, '点卖盘档位可直接试算吃到该价')),
      h('label', { class: 'book-try', title: '按现在的卖盘, 从最便宜的一档开始一档档往上吃, 算出来的结果(没算手续费)' },
        h('span', null, '试算: 用'), spend, parts.bookSide, parts.bookHit, h('small', { class: 'muted' }, ' · 未含手续费')));
    card.appendChild(parts.bookEdge);
    return card;
  }

  function drawPrev(data) {
    var box = PB.clear(parts.prev), prev = data.prev, offset = PB.meta.utcOffset || 0;
    if (!prev) {
      var before = data.round ? data.round.start - (data.interval || PB.meta.interval) : null;
      box.appendChild(h('p', { class: 'note' }, '这个页面开着的时候, 上一轮里观察的地址和聪明钱的结果会列在这里。',
        before ? PB.link('/round/' + before, { class: 'link' }, '去看 ' + fmt.clock(before, offset) + ' 那一轮(结算后约一分钟可看)→') : null));
      return;
    }
    var title = roundLabel(prev.start, prev.end, offset, data.interval || PB.meta.interval);
    box.appendChild(h('div', { class: 'card-head' },
      h('span', null, title + ' ', prev.win == null ? h('span', { class: 'muted' }, '等待结算') : ui.side(prev.win, (prev.win === 0 ? 'Up' : prev.win === 1 ? 'Down' : '平局') + (prev.win === 2 ? '' : ' 赢'))),
      PB.link('/round/' + prev.start, { class: 'link' }, '看这一轮的全部地址 →')));
    var positions = prev.positions || [];
    if (!positions.length) { box.appendChild(h('p', { class: 'note' }, '观察的地址和聪明钱上一轮没有参与。')); return; }
    box.appendChild(ui.table({ columns: positionColumns(prev.win == null ? null : prev.win, 'prev'), rows: positions, onRow: function (position) { PB.go('/address/' + position.address); } }));
  }

  function drawSmart(data) {
    var smart = data.smart || [], key = smart.map(function (item) { return item.address + item.pnl; }).join('|');
    if (key === state.smartKey && parts.smart.firstChild) return;
    state.smartKey = key;
    var box = PB.clear(parts.smart);
    if (!smart.length) { box.appendChild(h('p', { class: 'note' }, '昨天和今天还没有足够的已结算数据, 暂时选不出聪明钱。')); return; }
    PB.data.wantNames(smart.map(function (item) { return item.address; }));
    box.appendChild(ui.table({
      columns: [
        { key: 'rank', title: '#', align: 'center', cls: 'center rank', cell: function (item, index) { return String(index + 1); } },
        { key: 'address', title: '地址', align: 'left', cls: 'left', cell: function (item) { return ui.address(item.address); } },
        { key: 'pnl', title: '两天合计盈利', cell: function (item) { return ui.pnl(item.pnl); } },
        { key: 'rounds', title: '轮数', cell: function (item) { return fmt.int(item.rounds); } }
      ],
      rows: smart, onRow: function (item) { PB.go('/address/' + item.address); }
    }));
  }

  function fill(data, initial) {
    latest = data;
    var chip = parts.chip;
    if (!data) { chip.className = 'chip bad'; parts.stamp.textContent = '连不上看板服务, 正在重试…'; return; }
    chip.className = 'chip ' + (data.error ? 'bad' : 'ok');
    var stamp = PB.calc.liveStamp(data, PB.now());
    parts.stamp.textContent = data.round ? stamp.text : data.error || '正在更新';
    parts.stamp.title = stamp.title;
    var round = data.round;
    if (!round || !round.primed) {
      if (!parts.hero.firstChild || !round) PB.clear(parts.hero).appendChild(ui.empty('正在连接实时数据…', data.error || '第一次要把这一轮已有的成交都拉下来, 稍等几秒。'));
      if (!round) return;
    }
    var interval = data.interval || PB.meta.interval;
    if (round.primed) drawHero(data);
    drawChart(round, interval);
    drawFlows(round, data);
    drawPositions(round);
    drawFills(round);
    drawPrev(data);
    drawSmart(data);
    PB.charts.flush();
    tick(initial);
    evaluateLocalAlerts(data, !!initial);
  }

  // ---------- 本地声音 / 桌面通知 / 自定义规则提醒（仅浏览器端，不发 TG） ----------
  var LOCAL_ALERT_DEFAULTS = {
    enabled: false, sound: true, desktop: false,
    watchMinUsd: 100, smartMinConsensus: 3, bigFillMinUsd: 1000, closeWarnSec: 30
  };
  var localAlerts = Object.assign({}, LOCAL_ALERT_DEFAULTS, PB.store.get('live-alerts', {}));
  var alertMem = { round: 0, maxSeq: 0, consensusKey: '', closeWarned: false, lastSoundAt: 0 };
  var alertLogs = [];
  var audioCtx = null;

  function saveLocalAlerts() { PB.store.set('live-alerts', localAlerts); }
  function playAlertTone(kind) {
    if (!localAlerts.sound && kind !== 'test') return;
    var now = Date.now();
    if (kind !== 'test' && now - alertMem.lastSoundAt < 1200) return;
    alertMem.lastSoundAt = now;
    try {
      var Ctx = window.AudioContext || window.webkitAudioContext;
      if (!Ctx) return;
      if (!audioCtx) audioCtx = new Ctx();
      if (audioCtx.state === 'suspended' && audioCtx.resume) audioCtx.resume();
      var notes = kind === 'smart' ? [587.3, 880, 1174.7]
        : kind === 'big' ? [523.3, 784]
        : kind === 'close' ? [659.3, 523.3]
        : [659.3, 880];
      var base = audioCtx.currentTime;
      notes.forEach(function (freq, idx) {
        var osc = audioCtx.createOscillator(), gain = audioCtx.createGain();
        osc.type = kind === 'close' ? 'triangle' : 'sine';
        osc.frequency.setValueAtTime(freq, base + idx * 0.11);
        gain.gain.setValueAtTime(0.0001, base + idx * 0.11);
        gain.gain.exponentialRampToValueAtTime(0.12, base + idx * 0.11 + 0.015);
        gain.gain.exponentialRampToValueAtTime(0.0001, base + idx * 0.11 + 0.22);
        osc.connect(gain);
        gain.connect(audioCtx.destination);
        osc.start(base + idx * 0.11);
        osc.stop(base + idx * 0.11 + 0.24);
      });
    } catch (e) { /* 无音频设备或浏览器拦截自动播放时静默跳过 */ }
  }
  function pushDesktopNotice(title, body, tag) {
    if (!localAlerts.desktop) return;
    try {
      if ('Notification' in window && Notification.permission === 'granted') {
        new Notification(title, { body: body, tag: tag || 'predict-live-local' });
      }
    } catch (e) { /* 忽略通知异常 */ }
  }
  function fireLocalAlert(kind, tagLabel, summary) {
    var clock = fmt.clockSeconds(PB.now(), PB.meta.utcOffset || 0);
    alertLogs.unshift({ at: clock, kind: kind, label: tagLabel, text: summary });
    if (alertLogs.length > 12) alertLogs.length = 12;
    playAlertTone(kind);
    pushDesktopNotice('[' + PB.marketLabel() + '] ' + tagLabel, summary, 'live-' + kind + '-' + alertMem.round);
    PB.toast(tagLabel + ' · ' + summary, '', 4500);
    syncLocalAlertBtn();
    if (activeLogPainter) activeLogPainter();
  }
  function evaluateLocalAlerts(data, initial) {
    var round = data && data.round;
    if (!round || !round.start) return;
    var fills = round.fills || [];
    var topSeq = 0;
    for (var i = 0; i < fills.length; i++) if (fills[i].seq > topSeq) topSeq = fills[i].seq;
    if (round.start !== alertMem.round) {
      alertMem.round = round.start;
      alertMem.maxSeq = topSeq;
      alertMem.consensusKey = '';
      alertMem.closeWarned = false;
      return;
    }
    if (!localAlerts.enabled || initial) {
      if (topSeq > alertMem.maxSeq) alertMem.maxSeq = topSeq;
      return;
    }
    var fresh = fills.filter(function (f) { return f.seq > alertMem.maxSeq; }).sort(function (a, b) { return a.seq - b.seq; });
    if (topSeq > alertMem.maxSeq) alertMem.maxSeq = topSeq;
    var watchMin = Number(localAlerts.watchMinUsd) || 0;
    var bigMin = Number(localAlerts.bigFillMinUsd) || 0;
    fresh.forEach(function (f) {
      var usd = (f.usd || 0) / PB.MICRO;
      var who = PB.nameOf(f.address) || fmt.short(f.address);
      var sideWord = f.side === 0 ? 'Up' : 'Down';
      var actWord = f.buy ? '买入 ' : '卖出 ';
      if (watchMin > 0 && f.group === 'watch' && usd >= watchMin) {
        fireLocalAlert('watch', '观察钱包成交', who + ' ' + actWord + sideWord + ' ' + fmt.usd(f.usd) + ' @' + fmt.price(f.price, 3));
      } else if (bigMin > 0 && usd >= bigMin) {
        fireLocalAlert('big', '大单成交', who + ' ' + actWord + sideWord + ' ' + fmt.usd(f.usd) + ' @' + fmt.price(f.price, 3));
      }
    });
    var minCons = Number(localAlerts.smartMinConsensus) || 0;
    if (minCons > 0) {
      var upCnt = 0, downCnt = 0;
      (round.positions || []).forEach(function (p) {
        if (p.group !== 'smart') return;
        var net = p.sharesA - p.sharesB;
        if (net >= PB.MICRO) upCnt++;
        else if (net <= -PB.MICRO) downCnt++;
      });
      var key = '';
      if (upCnt >= minCons && (downCnt === 0 || upCnt >= downCnt * 2)) key = 'up';
      else if (downCnt >= minCons && (upCnt === 0 || downCnt >= upCnt * 2)) key = 'down';
      if (key && key !== alertMem.consensusKey) {
        alertMem.consensusKey = key;
        fireLocalAlert('smart', '聪明钱方向一致', (key === 'up' ? '多头一致(Up) ' : '空头一致(Down) ') + upCnt + ' 涨 / ' + downCnt + ' 跌');
      }
    }
  }
  function checkCloseAlert(round, left) {
    if (!localAlerts.enabled || !round || !round.start) return;
    if (round.start !== alertMem.round) return;
    var sec = Number(localAlerts.closeWarnSec) || 0;
    if (!(sec > 0) || alertMem.closeWarned) return;
    if (left > 0 && left <= sec && left >= 1) {
      alertMem.closeWarned = true;
      fireLocalAlert('close', '收盘倒计时', '当前轮次距收盘仅剩 ' + Math.ceil(left) + ' 秒');
    }
  }
  function activeLocalRuleCount() {
    var n = 0;
    if (Number(localAlerts.watchMinUsd) > 0) n++;
    if (Number(localAlerts.smartMinConsensus) > 0) n++;
    if (Number(localAlerts.bigFillMinUsd) > 0) n++;
    if (Number(localAlerts.closeWarnSec) > 0) n++;
    return n;
  }
  function syncLocalAlertBtn() {
    if (!parts || !parts.localAlertBtn || !parts.localAlertBtn.isConnected) return;
    var on = !!localAlerts.enabled;
    parts.localAlertBtn.classList.toggle('active', on);
    parts.localAlertBtn.setAttribute('aria-pressed', on ? 'true' : 'false');
    PB.clear(parts.localAlertBtn);
    if (on) parts.localAlertBtn.appendChild(h('span', { class: 'live-alert-dot', 'aria-hidden': 'true' }));
    parts.localAlertBtn.appendChild(document.createTextNode(on ? '本地提醒 · 开(' + activeLocalRuleCount() + ') ▾' : '本地提醒 ▾'));
  }
  var activeLogPainter = null;
  function buildLocalAlertPanel(panel) {
    panel.classList.add('live-alerts-pop');
    var box = h('div', { class: 'stack' });
    var enCheck = h('input', { type: 'checkbox' });
    enCheck.checked = !!localAlerts.enabled;
    enCheck.addEventListener('change', function () {
      localAlerts.enabled = enCheck.checked;
      saveLocalAlerts();
      syncLocalAlertBtn();
    });
    var sndCheck = h('input', { type: 'checkbox' });
    sndCheck.checked = !!localAlerts.sound;
    sndCheck.addEventListener('change', function () { localAlerts.sound = sndCheck.checked; saveLocalAlerts(); });
    var testBtn = h('button', { class: 'btn small', type: 'button' }, '试听提示音');
    testBtn.addEventListener('click', function () {
      playAlertTone('test');
      PB.toast('本地提示音测试完成（仅本浏览器播放，不发 TG）');
    });
    var deskCheck = h('input', { type: 'checkbox' });
    deskCheck.checked = !!localAlerts.desktop;
    var permNote = h('span', { class: 'muted small' });
    var reqPermBtn = h('button', { class: 'btn small', type: 'button' }, '申请桌面通知权限');
    function syncPerm() {
      if (!('Notification' in window)) {
        permNote.textContent = '当前浏览器不支持桌面通知';
        deskCheck.disabled = true;
        reqPermBtn.classList.add('hidden');
        return;
      }
      var p = Notification.permission;
      if (p === 'granted') {
        permNote.textContent = '已授权';
        reqPermBtn.classList.add('hidden');
      } else if (p === 'denied') {
        permNote.textContent = '已在浏览器中禁止';
        reqPermBtn.classList.add('hidden');
      } else {
        permNote.textContent = '未授权';
        reqPermBtn.classList.remove('hidden');
      }
    }
    reqPermBtn.addEventListener('click', function () {
      if (!('Notification' in window) || !Notification.requestPermission) return;
      Notification.requestPermission().then(function (res) {
        if (res === 'granted') { localAlerts.desktop = true; deskCheck.checked = true; saveLocalAlerts(); PB.toast('浏览器桌面通知已开启'); }
        syncPerm();
      });
    });
    deskCheck.addEventListener('change', function () {
      if (deskCheck.checked && 'Notification' in window && Notification.permission === 'default' && Notification.requestPermission) {
        Notification.requestPermission().then(function (res) {
          localAlerts.desktop = res === 'granted';
          deskCheck.checked = localAlerts.desktop;
          saveLocalAlerts();
          syncPerm();
        });
      } else {
        localAlerts.desktop = deskCheck.checked;
        saveLocalAlerts();
      }
    });
    syncPerm();

    function numRow(label, field, unit, tip, maxVal) {
      var input = h('input', {
        class: 'input live-rule-input num', type: 'number', min: 0, max: maxVal, step: 'any',
        value: localAlerts[field] != null ? String(localAlerts[field]) : '0', 'aria-label': label
      });
      input.addEventListener('change', function () {
        var v = Math.max(0, Math.min(maxVal, Number(input.value) || 0));
        localAlerts[field] = v;
        input.value = String(v);
        saveLocalAlerts();
        syncLocalAlertBtn();
      });
      return h('label', { class: 'live-rule-row', title: tip },
        h('span', null, label),
        h('span', { class: 'live-rule-ctrl' }, input, h('span', { class: 'muted small' }, unit)));
    }

    var logList = h('div', { class: 'live-alert-logs' });
    function paintLogs(force) {
      if (!force && !logList.isConnected) { activeLogPainter = null; return; }
      PB.clear(logList);
      if (!alertLogs.length) {
        logList.appendChild(h('p', { class: 'muted small', style: { margin: '4px 0 0' } }, '暂无触发记录（仅在页面打开期间实时监测，绝不发 TG 私信）'));
        return;
      }
      alertLogs.slice(0, 6).forEach(function (item) {
        logList.appendChild(h('div', { class: 'live-alert-log-row' },
          h('span', { class: 'num muted' }, item.at),
          h('span', { class: 'chip' }, item.label),
          h('span', { class: 'live-alert-log-txt' }, item.text)));
      });
    }
    var clearLogsBtn = h('button', { class: 'btn small ghost', type: 'button' }, '清空记录');
    clearLogsBtn.addEventListener('click', function () { alertLogs = []; paintLogs(true); });

    box.appendChild(h('div', { class: 'live-alert-head' },
      h('label', { class: 'check' }, enCheck, h('strong', null, '启用本地声音 / 规则提醒')),
      testBtn));
    box.appendChild(h('div', { class: 'live-alert-channels' },
      h('label', { class: 'check' }, sndCheck, '声音提示'),
      h('label', { class: 'check' }, deskCheck, '桌面通知 ', permNote),
      reqPermBtn));
    box.appendChild(h('div', { class: 'live-rule-grid' },
      numRow('观察钱包单笔 ≥', 'watchMinUsd', 'USDT', '观察列表地址单笔成交达到该金额触发（填 0 关闭）', 1e7),
      numRow('聪明钱同向 ≥', 'smartMinConsensus', '人', '聪明钱净持仓多数同向达到该人数触发（填 0 关闭）', 50),
      numRow('全场大单 ≥', 'bigFillMinUsd', 'USDT', '任意地址单笔大单达到该金额触发（填 0 关闭）', 1e7),
      numRow('收盘前倒计时 ≤', 'closeWarnSec', '秒', '每轮距收盘剩余该秒数时提醒一次（填 0 关闭）', 3600)));
    box.appendChild(h('div', { class: 'live-alert-log-box' },
      h('div', { class: 'live-alert-log-head' }, h('span', { class: 'muted small' }, '最近触发记录'), clearLogsBtn),
      logList));
    panel.appendChild(box);
    activeLogPainter = paintLogs;
    paintLogs(true);
  }
  function localAlertControl() {
    var btn = h('button', { class: 'btn small live-alert-btn', type: 'button', title: '配置本地声音提示、桌面通知与触发条件（仅本浏览器生效，不发送 TG）' });
    parts.localAlertBtn = btn;
    syncLocalAlertBtn();
    return ui.popover(btn, buildLocalAlertPanel);
  }

  PB.on('live', function (data) {
    if (!parts || !parts.box.isConnected) return;
    if (document.querySelector('.popover, .modal-back')) {
      latest = data || latest;
      if (data) evaluateLocalAlerts(data, false);
      return;
    }    // 开着浮层时先不重画
    fill(data);
  });
  function refill() {
    if (!parts || !parts.box.isConnected || !latest || document.querySelector('.popover, .modal-back')) return;
    state.smartKey = '';
    fill(latest);
  }
  // 页头上的"下单提醒"开关: 和右上角"设置"里的是同一个, 哪边改了两边都跟着变
  function alertToggle() {
    var box = h('input', { type: 'checkbox' });
    box.checked = !!PB.settings.alerts;
    box.addEventListener('change', function () { PB.setAlerts(box.checked); });
    parts.alerts = box;
    return h('label', { class: 'note check', title: '需要这个页面开着; 允许浏览器通知的话, 切到别的窗口也能看到' + (PB.alertScope() ? '。' + PB.alertScope() : '') }, box,
      '观察的地址下单时提示我' + (PB.alertScope() ? '(' + PB.marketLabel() + ')' : ''));
  }
  PB.on('settings', function () { if (parts && parts.alerts && parts.alerts.isConnected) parts.alerts.checked = !!PB.settings.alerts; });
  PB.on('names', refill);
  PB.on('overlay', refill);       // 弹窗、浮层关了: 开着时攒下的最新数据马上画出来, 不用等下一次更新
  PB.on('flags', PB.throttle(refill, 1500));

  // 观察的地址和聪明钱: 这一轮的持仓 / 上一轮 / 聪明钱名单, 一张卡片换着看(三块各自照常更新, 只露出选的那一块)
  var WHO_TABS = [
    { value: 'now', label: '这一轮的持仓', sub: '"若 Up 赢 / 若 Down 赢"是按现在的持仓算的这一轮盈亏 · 点一行看这个地址 · 点"对手方"看它这一轮在和谁对打' },
    { value: 'prev', label: '上一轮', sub: '上一轮结束时它们的持仓和结果 · 点一行看这个地址 · 点"对手方"看它上一轮和谁对打、谁赢谁输' },
    { value: 'smart', label: '聪明钱名单', sub: '昨天和今天合计盈利最多的地址(至少参与 3 轮), 每结算一轮自动更新; 只是最近赚得多, 不代表之后还会赚' }
  ];
  function whoCard() {
    var tabs = h('div'), sub = h('p', { class: 'note who-sub' });
    var panes = { now: parts.positions, prev: parts.prev, smart: parts.smart };
    function sync() {
      WHO_TABS.forEach(function (tab) {
        panes[tab.value].classList.toggle('hidden', tab.value !== state.who);
        if (tab.value === state.who) sub.textContent = tab.sub;
      });
    }
    tabs.appendChild(ui.seg(WHO_TABS.map(function (tab) { return { value: tab.value, label: tab.label }; }), state.who, function (value) { state.who = value; sync(); }, '看哪一块'));
    sync();
    var find = h('button', { class: 'btn small', type: 'button', title: '粘贴任意一个地址, 看它这一轮和谁成交了' }, '查对手方…');
    find.addEventListener('click', function () { openPeers('', state.who === 'prev' ? 'prev' : 'now'); });
    return h('section', { class: 'card' }, h('div', { class: 'card-head' }, h('h2', null, '观察的地址和聪明钱'), h('div', { class: 'addr-row' }, tabs, find)), sub, parts.positions, parts.prev, parts.smart);
  }

  PB.views.live = {
    title: '实时监控',
    wantsLive: true,
    ownsRefresh: true,
    load: function () {
      if (!PB.meta.online) return Promise.resolve(null);
      return PB.source.live().then(function (data) { PB.liveData = data; return data; });
    },
    draw: function (root, data) {
      if (!PB.meta.online || !data || data.enabled === false) {
        parts = null;
        root.appendChild(h('div', { class: 'card' }, ui.empty('这里没有实时监控',
          PB.meta.snapshot ? '快照是离线文件。要盯正在进行的轮次, 请在电脑上运行 predict web。' : '需要 API Key 才能盯正在进行的轮次: 设置 PREDICT_API_KEY 后重新启动看板。')));
        return;
      }
      state.chartKey = '';
      state.smartKey = '';
      parts = {
        box: h('div', { class: 'stack' }),
        chip: h('span', { class: 'chip ok' }), stamp: h('span', null, '正在更新'),
        hero: h('section', { class: 'card live-head' }), chart: h('div'), flows: h('div'), positions: h('div'), fills: h('div'), prev: h('div'), smart: h('div'),
        book: h('div'), bookStamp: h('span'), bookHit: h('span'), bookSide: h('span'), clock: h('b'), bar: h('i')
      };
      parts.chip.appendChild(h('span', { class: 'pulse' }));
      parts.chip.appendChild(parts.stamp);
      root.appendChild(h('div', { class: 'page-head' },
        h('div', null, h('h1', null, '实时监控'),
          h('div', { class: 'sub' }, '盯着正在进行的这一轮: 成交每几秒更新一次, 订单簿每秒更新一次 · 观察列表里的地址和聪明钱会单独列出来')),
        h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } }, parts.chip, localAlertControl(), alertToggle())));
      root.appendChild(parts.box);
      // 顶上一行是现在的情况; 下面左边宽的一栏是价格、钱往哪边走、观察的地址, 右边窄的一栏是盘口和逐笔成交
      parts.box.appendChild(parts.hero);
      var tabs = h('div');
      tabs.appendChild(ui.seg([{ value: 'all', label: '全部' }, { value: 'watch', label: '观察' }, { value: 'smart', label: '聪明钱' }, { value: 'big', label: '大单' }],
        state.fills, function (value) { state.fills = value; if (latest && latest.round) drawFills(latest.round, true); }, '筛选成交'));
      // 两栏各自往下排(不互相撑高); 手机上合成一栏, 按 走势 → 订单簿 → 钱往哪边走 → 观察的地址 → 成交动态 排(见 .live-cols)
      var chartInterval = (data && data.interval) || PB.meta.interval || 300;
      var chartSub = chartInterval >= 3600 ? '按时间段统计的成交均价; 可以当成"市场认为收涨的概率"' : '每 5 秒一个点, 是这段时间里的成交均价; 可以当成"市场认为收涨的概率"';
      var chartCard = ui.card('Up 的价格走势', chartSub, parts.chart);
      var flowsCard = ui.card('钱往哪边走', '这一轮到现在为止(USDT)', parts.flows);
      var who = whoCard(), bookBox = bookCard();
      var fillsCard = h('section', { class: 'card' }, h('div', { class: 'card-head' }, h('h2', { title: '每一笔下面写着它是和谁成交的' }, '成交动态'), tabs), parts.fills);
      [[chartCard, 'live-chart'], [flowsCard, 'live-flows'], [who, 'live-who'], [bookBox, 'live-book'], [fillsCard, 'live-fills']].forEach(function (pair) { pair[0].classList.add(pair[1]); });
      parts.box.appendChild(h('div', { class: 'cols-main live-cols' },
        h('div', { class: 'stack' }, chartCard, flowsCard, who),
        h('div', { class: 'stack' }, bookBox, fillsCard)));
      fill(data, true);
      if (!timer) timer = setInterval(tick, 1000);
      bookKey = '';
      drawBook(true);
      scheduleBook(0);
    }
  };
})();
