// 地址详情: 一个地址在所选日期里赚了多少、是怎么赚的、每一轮做了什么。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var FEE = 0.02;      // 估算跟单回报时用的吃单费率(平台目前是 2%)
  var state = { address: '', sort: 'start', dir: 'desc', page: 1, size: 50, filter: 'all' };

  // 把一轮均分成 5 段, 每段的名字(5 分钟市场就是"第 1 分钟"…)
  function phaseNames(interval) {
    var names = ['开盘前'], step = interval / 5;
    function clock(seconds) { return Math.floor(seconds / 60) + ':' + PB.pad(Math.round(seconds % 60)); }
    for (var i = 0; i < 5; i++) names.push(step === 60 ? '第 ' + (i + 1) + ' 分钟' : clock(step * i) + '–' + clock(step * (i + 1)));
    return names;
  }

  var PRICE_BUCKETS = [
    { label: '0.30 以下', hint: '买冷门, 赔率高', top: 0.30 },
    { label: '0.30–0.45', hint: '偏冷的一边', top: 0.45 },
    { label: '0.45–0.55', hint: '五五开, 多是刚开盘', top: 0.55 },
    { label: '0.55–0.70', hint: '偏热的一边', top: 0.70 },
    { label: '0.70–0.90', hint: '已经有明显优势', top: 0.90 },
    { label: '0.90 以上', hint: '快收盘时追确定性', top: 2 }
  ];

  // 从逐轮记录里算出画像要的东西
  function profile(rounds, interval) {
    var out = {
      cum: [], best: null, worst: null, winStreak: 0, loseStreak: 0, both: 0, sold: 0, total: 0,
      sides: [{ rounds: 0, right: 0, judged: 0, pnl: 0, buy: 0 }, { rounds: 0, right: 0, judged: 0, pnl: 0, buy: 0 }],
      flat: { rounds: 0, pnl: 0 },
      hours: [], buckets: PRICE_BUCKETS.map(function (bucket) { return { label: bucket.label, hint: bucket.hint, top: bucket.top, buy: 0, rounds: 0, right: 0, judged: 0, pnl: 0 }; }),
      follow: { sum: 0, n: 0, wins: 0 }, fade: { sum: 0, n: 0, wins: 0 }, firsts: []
    };
    for (var hour = 0; hour < 24; hour++) out.hours.push({ pnl: 0, rounds: 0, wins: 0, buy: 0 });
    var run = 0, sign = 0;
    rounds.forEach(function (item, position) {
      if (!position) out.cum.push([item.start, 0]);
      out.total += item.pnl;
      out.cum.push([item.start + interval, out.total]);
      if (!out.best || item.pnl > out.best.pnl) out.best = item;
      if (!out.worst || item.pnl < out.worst.pnl) out.worst = item;
      var now = item.pnl > 0 ? 1 : item.pnl < 0 ? -1 : 0;
      run = now !== 0 && now === sign ? run + 1 : (now === 0 ? 0 : 1);
      sign = now;
      if (now > 0) out.winStreak = Math.max(out.winStreak, run);
      if (now < 0) out.loseStreak = Math.max(out.loseStreak, run);

      if (item.buyA > 0 && item.buyB > 0) out.both++;
      if (item.sell > 0) out.sold++;
      var group = item.side == null ? out.flat : out.sides[item.side];
      group.rounds++;
      group.pnl += item.pnl;
      if (item.side != null) {
        group.buy += item.sideBuy;
        if (item.correct != null) { group.judged++; if (item.correct) group.right++; }
      }
      var local = item.start + PB.offsetAt(item.start, item.offset);     // 当地时间的第几个小时(夏令时那天也对)
      var slot = out.hours[Math.floor(((local % 86400) + 86400) % 86400 / 3600)];
      slot.pnl += item.pnl;
      slot.rounds++;
      slot.buy += item.buy;
      if (item.pnl > 0) slot.wins++;

      if (item.sidePrice != null && item.sideBuy > 0) {
        for (var i = 0; i < out.buckets.length; i++) {
          if (item.sidePrice < out.buckets[i].top) {
            var bucket = out.buckets[i];
            bucket.buy += item.sideBuy;
            bucket.rounds++;
            bucket.pnl += item.pnl;
            if (item.correct != null) { bucket.judged++; if (item.correct) bucket.right++; }
            break;
          }
        }
      }
      [[out.follow, false], [out.fade, true]].forEach(function (pair) {
        var result = calc.copyReturn(item, pair[1], FEE);
        if (result == null) return;
        pair[0].sum += result;
        pair[0].n++;
        if (result > 0) pair[0].wins++;
      });
      if (item.buy > 0) out.firsts.push(item.first);
    });
    return out;
  }

  // ---------- 备注(观察列表里的) ----------
  // 备注跟着观察列表走: 还没观察的地址, 写了备注就顺便加进观察列表。名字(备注名)另外改, 见 ui.renameDialog
  function editNote(address) {
    var item = PB.watch.get(address) || { note: '' };
    var note = h('textarea', { class: 'input', rows: 4, maxlength: 200, placeholder: '观察到的打法、为什么关注它…' });
    note.value = item.note || '';
    var save = h('button', { class: 'btn primary', type: 'button' }, PB.watch.has(address) ? '保存' : '加入观察列表');
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    cancel.addEventListener('click', ui.closeModal);
    save.addEventListener('click', function () {
      if (PB.watch.has(address)) PB.watch.update(address, { note: note.value.trim() });
      else PB.watch.add(address, '', note.value.trim());
      ui.closeModal();
    });
    ui.modal('观察备注', h('div', null,
      ui.formRow('备注(最多 200 个字)', note),
      PB.watch.has(address) ? null : h('p', { class: 'note' }, '备注存在观察列表里: 保存时会把这个地址加进观察列表。')), [cancel, save]);
  }

  // ---------- 各块内容 ----------
  function drawHead(address, range) {
    var name = PB.nameOf(address), item = PB.watch.get(address), platform = PB.names.get(address.toLowerCase());
    var copy = h('button', { class: 'btn small', type: 'button', title: '复制地址' }, '复制');
    copy.addEventListener('click', function () { PB.copy(address); });
    var rename = h('button', { class: 'btn small', type: 'button', title: '给这个地址起个名字, 显示在各处的地址旁边; 不会加入观察列表' }, PB.remarkOf(address) ? '改备注名' : '起备注名');
    rename.addEventListener('click', function () { ui.renameDialog(address); });
    var edit = h('button', { class: 'btn small', type: 'button' }, item ? '编辑备注' : '写备注并观察');
    edit.addEventListener('click', function () { editNote(address); });
    return h('div', { class: 'page-head' },
      h('div', null,
        h('h1', null, name || fmt.short(address)),
        h('div', { class: 'addr-row', style: { 'margin-top': '4px', 'flex-wrap': 'wrap' } },
          ui.star(address),
          h('span', { class: 'addr plain' }, h('span', { class: 'hex' }, address)), ui.apiTag(address, !PB.meta.snapshot || PB.flagOf(address) != null), copy,
          ui.profileLink(address, { class: 'btn small' }), rename, edit,
          platform && platform !== name ? h('span', { class: 'chip' }, '平台昵称: ' + platform) : null),
        item && item.note ? h('p', { class: 'sub', style: { 'margin-top': '6px', 'max-width': '720px' } }, '备注: ' + item.note) : null),
      h('div', { class: 'addr-row' },
        PB.meta.snapshot ? null : PB.link('/versus/' + address, { class: 'btn', title: '看它的成交都是和谁做的: 和谁成交得最多、从谁身上赚、输给了谁' }, '查看对手方'),
        PB.link('/rounds/' + address, { class: 'btn', title: '在一天的轮次地图上标出这个地址每一轮的盈亏' }, '在轮次地图上看'),
        PB.link('/board', { class: 'btn ghost' }, '← 返回排行榜')));
  }

  function drawHero(address, range, row) {
    var R = PB.R, rank = range.rankOf(address), pnl = row[R.pnl];
    function fact(label, value) { return h('span', null, label + ' ', h('b', { class: 'num' }, value)); }
    return h('section', { class: 'card' }, h('div', { class: 'hero' },
      h('div', null,
        h('div', { class: 'muted' }, range.label() + ' 净盈亏'),
        h('div', { class: 'figure num ' + ui.tone(pnl) }, fmt.signed(pnl), h('small', null, 'USDT'))),
      h('div', { class: 'facts' },
        fact('排名', '第 ' + fmt.int(rank) + ' / ' + fmt.int(range.rows.length)),
        fact('参与', fmt.int(row[R.rounds]) + ' 轮'),
        fact('胜率', fmt.pct(calc.winRate(row))),
        fact('方向胜率', fmt.pct(calc.dirRate(row))),
        fact('盈亏比', fmt.ratio(calc.profitFactor(row))),
        fact('成交额', fmt.usd(calc.volume(row))),
        range.multi ? fact('盈利天数', calc.daysWon(row) + ' / ' + calc.daysActive(row)) : null)));
  }

  function drawKpis(range, row, prof) {
    var R = PB.R;
    function when(item) { return item ? (range.multi ? fmt.dateTime(item.start, item.offset) : fmt.clock(item.start, item.offset)) + ' 那一轮' : ''; }
    var kpis = [
      ui.kpi('买入额', fmt.compact(calc.buy(row)), '卖出额 ' + fmt.compact(calc.sell(row)), { title: '买入 ' + fmt.usd(calc.buy(row)) + ' · 卖出 ' + fmt.usd(calc.sell(row)) }),
      ui.kpi('均买价', fmt.price(calc.avgBuy(row)), '每轮买入 ' + fmt.compact(calc.stake(row)), { title: '买入金额 ÷ 买入份额' }),
      ui.kpi('利润率', fmt.signedPct(calc.margin(row), 2), '净盈亏 ÷ 成交额', { tone: ui.tone(row[R.pnl]) }),
      ui.kpi('挂单占比', fmt.pct(calc.makerShare(row)), '手续费 ' + fmt.compact(row[R.fees]) + ' · 返佣 ' + fmt.compact(row[R.rebates]),
        { title: '以挂单方式成交的金额占比; 高的通常是做市地址' })
    ];
    if (prof) {
      kpis.push(ui.kpi('单轮最多赚', prof.best ? fmt.compact(prof.best.pnl, true) : '–', when(prof.best), { tone: prof.best ? ui.tone(prof.best.pnl) : '' }));
      kpis.push(ui.kpi('单轮最多亏', prof.worst ? fmt.compact(prof.worst.pnl, true) : '–', when(prof.worst), { tone: prof.worst ? ui.tone(prof.worst.pnl) : '' }));
      kpis.push(ui.kpi('最长连续', '赢 ' + prof.winStreak + ' · 亏 ' + prof.loseStreak, '连续盈利 / 连续亏损的轮数'));
    }
    return h('div', { class: 'kpis' }, kpis);
  }

  function drawCurve(range, prof, rounds) {
    var chart = h('div'), last = rounds[rounds.length - 1], offset = last ? last.offset : 0, interval = PB.meta.interval;
    PB.charts.line(chart, {
      label: '累计盈亏', height: 240, zero: true, area: true, time: { offset: offset },
      series: [{ name: '累计盈亏', cls: 'accent', points: prof.cum }],
      yFormat: PB.charts.axisMoney, valueFormat: function (value) { return fmt.signed(value) + ' USDT'; },
      head: function (x) { return fmt.dateTime(x, offset) + ' 结算后'; },
      extra: function (index) {
        var item = rounds[index - 1];
        if (!item) return [];
        return [{ label: '这一轮', value: fmt.signed(item.pnl), tone: ui.tone(item.pnl) },
          { label: '买入', value: fmt.usd(item.buy) }];
      }
    });
    var bars = h('div'), barCard;
    if (range.multi) {
      PB.charts.bars(bars, {
        label: '每天的盈亏', height: 200, yFormat: PB.charts.axisMoney, tone: 'sign',
        items: range.days.map(function (day) {
          var row = day.index.get(state.address);
          var R = PB.R;
          return {
            label: PB.dates.short(day.date), value: row ? row[R.pnl] : 0, date: day.date, head: day.date,
            rows: row ? [{ label: '净盈亏', value: fmt.signed(row[R.pnl]), tone: ui.tone(row[R.pnl]) },
              { label: '轮数', value: fmt.int(row[R.rounds]) }, { label: '胜率', value: fmt.pct(calc.winRate(row)) },
              { label: '成交额', value: fmt.usd(calc.volume(row)) }] : [{ label: '这一天', value: '没有成交' }]
          };
        }),
        onClick: function (item) { PB.setSpan({ end: item.date, days: 1 }); }
      });
      barCard = ui.card('每天的盈亏', '点一根柱子只看那一天', bars);
    } else {
      PB.charts.bars(bars, {
        label: '每一轮的盈亏', height: 200, yFormat: PB.charts.axisMoney, tone: 'sign',
        items: rounds.map(function (item) {
          return {
            label: fmt.clock(item.start, item.offset), value: item.pnl, start: item.start,
            head: fmt.clock(item.start, item.offset) + '–' + fmt.clock(item.start + interval, item.offset),
            rows: [{ label: '净盈亏', value: fmt.signed(item.pnl), tone: ui.tone(item.pnl) },
              { label: '结果', value: item.win === 0 ? 'Up' : item.win === 1 ? 'Down' : '平局' },
              { label: '净方向', value: item.side === 0 ? 'Up' : item.side === 1 ? 'Down' : '两边一样' },
              { label: '买入', value: fmt.usd(item.buy) }]
          };
        }),
        onClick: function (item) { PB.go('/round/' + item.start); }
      });
      barCard = ui.card('每一轮的盈亏', '点一根柱子看那一轮', bars);
    }
    return h('div', { class: 'cols-2' }, ui.card('累计盈亏', '每一轮结算后的累计(USDT)', chart), barCard);
  }

  function drawProfile(row, prof, rounds) {
    var R = PB.R, interval = PB.meta.interval;
    // 方向
    var up = prof.sides[0], down = prof.sides[1], buyA = row[R.buy_a], buyB = row[R.buy_b], total = buyA + buyB;
    var split = h('div', { class: 'segbar tall', role: 'img', 'aria-label': total ? 'Up ' + fmt.pct(buyA / total, 0) + ', Down ' + fmt.pct(buyB / total, 0) : '没有买入' });
    if (!total) split.appendChild(h('span', { class: 'none' }));
    else {
      if (buyA > 0) split.appendChild(h('span', { class: 'a', style: { width: (buyA / total * 100).toFixed(1) + '%' } }, buyA / total > 0.18 ? 'Up ' + fmt.pct(buyA / total, 0) : ''));
      if (buyB > 0) split.appendChild(h('span', { class: 'b', style: { width: (buyB / total * 100).toFixed(1) + '%' } }, buyB / total > 0.18 ? 'Down ' + fmt.pct(buyB / total, 0) : ''));
    }
    function sideRow(label, side, group) {
      return [h('td', { class: 'left' }, side == null ? label : ui.side(side, label)),
        h('td', { class: 'num' }, fmt.int(group.rounds)),
        h('td', { class: 'num' }, group.judged ? fmt.pct(group.right / group.judged, 0) : '–'),
        h('td', { class: 'num' }, ui.pnl(group.pnl))];
    }
    var direction = ui.card('方向', '买入金额里 Up 和 Down 各占多少',
      split,
      h('div', { style: { 'margin-top': '8px' } }, ui.legend([{ cls: 'bg-up', label: 'Up 买入 ' + fmt.usd(buyA) }, { cls: 'bg-down', label: 'Down 买入 ' + fmt.usd(buyB) }])),
      h('div', { class: 'table-wrap', style: { 'margin-top': '10px' } }, h('table', { class: 'tbl' },
        h('thead', null, h('tr', null, h('th', { class: 'left' }, '这一轮的净方向'), h('th', null, '轮数'), h('th', { title: '净方向押对的比例' }, '押对'), h('th', null, '盈亏'))),
        h('tbody', null, h('tr', null, sideRow('净买 Up', 0, up)), h('tr', null, sideRow('净买 Down', 1, down)),
          prof.flat.rounds ? h('tr', null, sideRow('两边一样多', null, { rounds: prof.flat.rounds, judged: 0, pnl: prof.flat.pnl })) : null))),
      h('p', { class: 'note', style: { 'margin-top': '8px' } }, '两边都买过的有 ' + fmt.int(prof.both) + ' 轮(' + fmt.pct(rounds.length ? prof.both / rounds.length : null, 0) + ')。两边都买多半是在做市或对冲。'));

    // 买入价格
    var priced = prof.buckets.filter(function (bucket) { return bucket.buy > 0; });
    var prices = ui.card('买在什么价位', '按每一轮在净方向上的平均买入价分档',
      priced.length ? ui.meters(prof.buckets.map(function (bucket) {
        return {
          label: bucket.label, value: bucket.buy, text: fmt.compact(bucket.buy),
          note: bucket.rounds ? (bucket.judged ? '押对 ' + fmt.pct(bucket.right / bucket.judged, 0) + ' · ' : '') + fmt.compact(bucket.pnl, true) : '',
          tone: ui.tone(bucket.pnl),
          title: bucket.hint + ' · ' + fmt.int(bucket.rounds) + ' 轮 · 买入 ' + fmt.usd(bucket.buy) + ' · 盈亏 ' + fmt.signed(bucket.pnl)
        };
      })) : h('p', { class: 'note' }, '没有带方向的买入。'),
      h('p', { class: 'note', style: { 'margin-top': '8px' } }, '条的长短是买入金额; 右边是押对的比例和这一档的盈亏。价格越高越接近"追确定性", 越低越是"搏赔率"。'));

    // 入场时间
    var phases = calc.phases(row), names = phaseNames(interval), phaseTotal = PB.sum(phases);
    var medianFirst = PB.median(prof.firsts);
    var timing = ui.card('什么时候进场', '买入金额在一轮里的时间分布',
      ui.meters(phases.map(function (value, index) {
        return { label: names[index], value: value, text: fmt.compact(value), note: phaseTotal ? fmt.pct(value / phaseTotal, 0) : '', cls: index === 0 ? 'bg-neutral' : '' };
      })),
      h('p', { class: 'note', style: { 'margin-top': '8px' } },
        medianFirst == null ? '' : '首笔成交的中位数: ' + fmt.offset(Math.round(medianFirst)) + '。',
        '最后两段占 ' + fmt.pct(calc.lateShare(row), 0) + ', 占比高说明喜欢等价格走出来再进。'));

    // 分时段
    var hourChart = h('div');
    PB.charts.bars(hourChart, {
      label: '各个小时的盈亏', height: 190, yFormat: PB.charts.axisMoney, tone: 'sign', xLabels: 'sparse',
      items: prof.hours.map(function (slot, hour) {
        return {
          label: String(hour), value: slot.pnl, head: PB.pad(hour) + ':00–' + PB.pad((hour + 1) % 24) + ':00',
          rows: [{ label: '盈亏', value: fmt.signed(slot.pnl), tone: ui.tone(slot.pnl) }, { label: '轮数', value: fmt.int(slot.rounds) },
            { label: '胜率', value: slot.rounds ? fmt.pct(slot.wins / slot.rounds, 0) : '–' }, { label: '买入', value: fmt.usd(slot.buy) }]
        };
      })
    });
    var active = prof.hours.filter(function (slot) { return slot.rounds > 0; }).length;
    var hours = ui.card('一天里什么时候活跃', '按小时合计的盈亏(' + PB.meta.timezone + ')', hourChart,
      h('p', { class: 'note' }, '24 个小时里有 ' + active + ' 个小时有成交。' + (active >= 22 ? '几乎全天在线, 多半是程序在跑。' : '')));

    // 持仓习惯
    var sellRatio = calc.buy(row) ? calc.sell(row) / calc.buy(row) : null;
    var habit = ui.card('持有还是卖出', '买了以后是拿到结算, 还是中途卖掉',
      ui.meters([
        { label: '中途卖出过', value: prof.sold, text: fmt.int(prof.sold) + ' 轮', note: fmt.pct(rounds.length ? prof.sold / rounds.length : null, 0) },
        { label: '一直拿到结算', value: rounds.length - prof.sold, text: fmt.int(rounds.length - prof.sold) + ' 轮', note: fmt.pct(rounds.length ? 1 - prof.sold / rounds.length : null, 0) }
      ]),
      h('p', { class: 'note', style: { 'margin-top': '8px' } },
        '卖出额是买入额的 ' + (sellRatio == null ? '–' : fmt.pct(sellRatio, 0)) + '。',
        sellRatio != null && sellRatio > 1.2 ? '卖得比买得还多: 它在拆分份额后两边挂卖单, 是做市的打法, 不适合照着买。' :
          sellRatio != null && sellRatio < 0.1 ? '基本不卖, 买完就等结算。' : '会根据行情中途调仓。'));

    // 跟单参考
    function copyLine(label, result) {
      var mean = result.n ? result.sum / result.n : null;
      return [h('td', { class: 'left' }, label), h('td', { class: 'num' }, fmt.int(result.n)),
        h('td', { class: 'num' }, result.n ? fmt.pct(result.wins / result.n, 0) : '–'),
        h('td', { class: 'num ' + ui.tone(result.sum) }, result.n ? (result.sum > 0 ? '+' : '') + result.sum.toFixed(2) : '–'),
        h('td', { class: 'num ' + ui.tone(mean || 0) }, mean == null ? '–' : fmt.signedPct(mean, 1))];
    }
    var copy = ui.card('跟单参考', '每一轮跟 1 USDT, 理论上会怎样',
      h('div', { class: 'table-wrap' }, h('table', { class: 'tbl' },
        h('thead', null, h('tr', null, h('th', { class: 'left' }, '做法'), h('th', null, '轮数'), h('th', null, '胜率'), h('th', { title: '每轮 1 USDT, 合计赚或亏多少 USDT' }, '合计'), h('th', null, '平均每轮'))),
        h('tbody', null, h('tr', null, copyLine('跟它的净方向', prof.follow)), h('tr', null, copyLine('反着买', prof.fade))))),
      h('p', { class: 'note', style: { 'margin-top': '8px' } },
        '假设每轮按它的平均买入价吃单买 1 USDT(吃单费率按 ' + (FEE * 100) + '% 估: 手续费 = 费率 × min(价格, 1 − 价格) × 份数, 从买到的份额里扣), 拿到结算。这是上限: 真去跟的话会比它晚、价格更差, 它挂单成交的价格你也吃不到。'));

    return [h('div', { class: 'cols-3' }, direction, prices, timing), h('div', { class: 'cols-3' }, hours, habit, copy)];
  }

  // ---------- 逐轮表 ----------
  function roundColumns(range) {
    function price(amount, shares) { return shares > 0 ? h('small', { class: 'muted' }, ' @' + fmt.price(amount / shares, 3)) : null; }
    function bought(amount, shares) { return amount ? h('span', null, fmt.usd(amount), price(amount, shares)) : h('span', { class: 'muted' }, '–'); }
    return [
      { key: 'start', title: '时间', align: 'left', cls: 'left num', sort: true, value: function (i) { return i.start; }, cell: function (i) {
        return PB.link('/round/' + i.start, { class: 'link' }, range.multi ? fmt.dateTime(i.start, i.offset) : fmt.clock(i.start, i.offset));
      } },
      { key: 'win', title: '结果', align: 'left', cls: 'left', cell: function (i) { return ui.side(i.win); } },
      { key: 'side', title: '净方向', align: 'left', cls: 'left', tip: '这一轮净买入的是哪一边', cell: function (i) { return ui.side(i.side, i.side == null ? '两边一样' : null); } },
      { key: 'correct', title: '押对', align: 'center', cls: 'center', cell: function (i) {
        return i.correct == null ? h('span', { class: 'muted' }, '–') : h('span', { class: i.correct ? 'gain' : 'loss' }, i.correct ? '✓ 对' : '✗ 错');
      } },
      { key: 'pnl', title: '净盈亏', sort: true, value: function (i) { return i.pnl; }, cell: function (i) { return ui.pnl(i.pnl); } },
      { key: 'buyA', title: '买入 Up', sort: true, tip: '金额 @ 平均价格', value: function (i) { return i.buyA; }, cell: function (i) { return bought(i.buyA, i.buySharesA); } },
      { key: 'buyB', title: '买入 Down', sort: true, tip: '金额 @ 平均价格', value: function (i) { return i.buyB; }, cell: function (i) { return bought(i.buyB, i.buySharesB); } },
      { key: 'sell', title: '卖出', sort: true, value: function (i) { return i.sell; }, cell: function (i) { return i.sell ? fmt.usd(i.sell) : h('span', { class: 'muted' }, '–'); } },
      { key: 'first', title: '首笔', sort: true, tip: '第一笔成交距开盘多久', value: function (i) { return i.first; }, cell: function (i) { return fmt.offset(i.first); } },
      { key: 'last', title: '末笔', sort: true, tip: '最后一笔成交距开盘多久', value: function (i) { return i.last; }, cell: function (i) { return fmt.offset(i.last); } },
      { key: 'fills', title: '笔数', sort: true, value: function (i) { return i.fills; }, cell: function (i) { return fmt.int(i.fills); } },
      { key: 'maker', title: '挂单占比', sort: true, value: function (i) { return i.volume ? i.makerVolume / i.volume : null; }, cell: function (i) { return fmt.pct(i.volume ? i.makerVolume / i.volume : null, 0); } },
      { key: 'phases', title: '入场时间', align: 'center', cls: 'center', cell: function (i) { return ui.phaseBars(i.phases); } }
    ];
  }

  function drawRounds(holder, range, rounds) {
    var columns = roundColumns(range);
    var rows = rounds.filter(function (item) {
      if (state.filter === 'win') return item.pnl > 0;
      if (state.filter === 'lose') return item.pnl < 0;
      if (state.filter === 'up') return item.side === 0;
      if (state.filter === 'down') return item.side === 1;
      return true;
    });
    var column = columns.filter(function (item) { return item.key === state.sort; })[0] || columns[0];
    var sign = state.dir === 'asc' ? 1 : -1;
    rows.sort(function (a, b) {
      var x = column.value(a), y = column.value(b);
      if (x == null) return y == null ? 0 : 1;
      if (y == null) return -1;
      return x === y ? b.start - a.start : (x < y ? -sign : sign);
    });
    var from = (Math.min(state.page, Math.max(1, Math.ceil(rows.length / state.size))) - 1) * state.size;
    PB.clear(holder);
    if (!rows.length) { holder.appendChild(ui.empty('没有符合条件的轮次')); return rows; }
    holder.appendChild(ui.table({
      columns: columns, rows: rows.slice(from, from + state.size), sort: { key: state.sort, dir: state.dir },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc'; else { state.sort = key; state.dir = 'desc'; }
        state.page = 1;
        drawRounds(holder, range, rounds);
      },
      onRow: function (item) { PB.go('/round/' + item.start); }
    }));
    holder.appendChild(ui.pager(rows.length, state, function () { drawRounds(holder, range, rounds); }));
    return rows;
  }

  function exportRounds(address, range, rounds) {
    var usd = function (value) { return (value / PB.MICRO).toFixed(6); };
    var side = function (value) { return value === 0 ? 'Up' : value === 1 ? 'Down' : value === 2 ? '平局' : ''; };
    PB.csv('predict-address-' + address.slice(0, 10) + '-' + range.dates[0] + '.csv',
      ['日期', '开始时间', '结果', '净方向', '押对', '净盈亏', '买入Up金额', '买入Up份额', '卖出Up金额', '买入Down金额', '买入Down份额', '卖出Down金额',
        '手续费', '返佣', '挂单成交额', '笔数', '首笔距开盘秒', '末笔距开盘秒'],
      rounds.map(function (i) {
        return [i.date, fmt.clock(i.start, i.offset), side(i.win), side(i.side), i.correct == null ? '' : (i.correct ? '对' : '错'), usd(i.pnl),
          usd(i.buyA), usd(i.buySharesA), usd(i.sellA), usd(i.buyB), usd(i.buySharesB), usd(i.sellB), usd(i.fees), usd(i.rebates), usd(i.makerVolume),
          i.fills, i.first, i.last];
      }));
  }

  PB.views.address = {
    title: '地址详情',
    usesRange: true,
    load: function (ctx) {
      return PB.data.range(ctx.end, ctx.days).then(function (range) {
        if (!PB.isAddress(ctx.arg)) return { range: range, address: null };
        PB.data.wantNames([ctx.arg]);
        return PB.data.addressRange(ctx.arg, range).then(function (detail) {
          return { range: range, address: ctx.arg, detail: detail };
        });
      });
    },
    draw: function (root, data, ctx) {
      var range = data.range;
      PB.currentRange = range;
      if (!data.address) {
        root.appendChild(h('div', { class: 'card' }, ui.empty('这不是一个地址', '地址应当是 0x 开头、后面 40 位十六进制字符。', PB.link('/board', { class: 'btn' }, '回排行榜'))));
        return;
      }
      var row = range.row(data.address), address = row ? row[0] : data.address;
      if (state.address !== address.toLowerCase()) state = { address: address.toLowerCase(), sort: 'start', dir: 'desc', page: 1, size: state.size, filter: 'all' };
      var box = h('div', { class: 'stack' });
      root.appendChild(drawHead(address, range));
      root.appendChild(box);
      if (!row) {
        box.appendChild(h('div', { class: 'card' }, ui.empty(range.label() + ' 没有它的成交',
          range.rows.length ? '这个地址在所选日期里没有已结算的成交。把日期范围放宽(比如近 7 天)再看看。' : '所选日期还没有已结算的数据。')));
        return;
      }
      box.appendChild(drawHero(address, range, row));
      var rounds = data.detail.available ? data.detail.rounds : null;
      var prof = rounds && rounds.length ? profile(rounds, PB.meta.interval) : null;
      box.appendChild(drawKpis(range, row, prof));
      if (!prof) {
        box.appendChild(h('div', { class: 'card' }, ui.noDetail()));
        return;
      }
      box.appendChild(drawCurve(range, prof, rounds));
      drawProfile(row, prof, rounds).forEach(function (node) { box.appendChild(node); });

      var holder = h('div');
      var exportButton = h('button', { class: 'btn', type: 'button' }, '导出 CSV');
      exportButton.addEventListener('click', function () { exportRounds(address, range, rounds); });
      box.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' },
          h('h2', { style: { 'font-size': '14px' } }, '每一轮的明细'),
          h('span', { class: 'muted' }, '共 ' + fmt.int(rounds.length) + ' 轮'),
          ui.seg([{ value: 'all', label: '全部' }, { value: 'win', label: '盈利' }, { value: 'lose', label: '亏损' }, { value: 'up', label: '净买 Up' }, { value: 'down', label: '净买 Down' }],
            state.filter, function (value) { state.filter = value; state.page = 1; ctx.redraw(); }, '筛选轮次'),
          h('span', { class: 'spacer' }), exportButton),
        holder));
      drawRounds(holder, range, rounds.slice());
    }
  };
})();
