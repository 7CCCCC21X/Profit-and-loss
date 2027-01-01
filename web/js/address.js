// 地址详情: 一个地址在所选日期里赚了多少、是怎么赚的、每一轮做了什么。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var FEE = 0.02;      // 估算跟单回报时用的吃单费率(平台目前是 2%)
  var COPY_BUDGET = 100;         // 跟单实测: 每轮跟多少 USDT
  var LEVEL_TRIES = 80;          // 拉逐笔成交时最多问几次(一次最多等两三秒), 还没拉完就停下, 写明还差几轮
  var state = fresh('', 50);
  // 换了地址: 都回到默认(每页几行留着)。hour / hourDate: 下面的明细只看哪个钟点(哪一天的; null 是每一天的);
  // hourDay: 只看哪个星期几的这个钟点(0 = 周一 … 6 = 周日; null 是不分星期几, "账号与活跃"的格子图里点的);
  // hourSort / hourDir / hourOpen: 逐小时明细按什么排、展开了没有; dates: 这些是哪几天的(换了日期, 只看的钟点不再要);
  // hourScope: 逐小时明细按哪几天算('all' 全部日期 / 'date:2026-12-05' 那一天 / 'day:0' 每个周一, 看几天时才有);
  // hourAll: 手机上逐小时明细是不是 24 个小时都列出来(默认只列盈亏最大的 8 个)
  function fresh(address, size) {
    return { address: address, sort: 'start', dir: 'desc', page: 1, size: size, filter: 'all', hour: null, hourDate: null, hourDay: null,
      hourSort: 'hour', hourDir: 'asc', hourOpen: null, hourScope: 'all', hourAll: false, dates: '' };
  }
  // 逐小时明细的"按哪几天算": { kind: 'all' | 'date' | 'day', date, day, dates(算进来的那几天), test(这一轮算不算) }
  function hourScopeOf(value, dates) {
    var match = /^(date|day):(.+)$/.exec(value || '');
    if (match && match[1] === 'date' && dates.indexOf(match[2]) >= 0) {
      var date = match[2];
      return { kind: 'date', date: date, day: null, dates: [date], test: function (item) { return item.date === date; } };
    }
    if (match && match[1] === 'day' && /^[0-6]$/.test(match[2])) {
      var day = +match[2], days = dates.filter(function (one) { return calc.weekdayIndex(one) === day; });
      if (days.length) return { kind: 'day', date: null, day: day, dates: days, test: function (item) { return calc.weekdayIndex(item.date) === day; } };
    }
    return { kind: 'all', date: null, day: null, dates: dates, test: null };
  }
  var TOP_HOURS = 8;       // 手机上逐小时明细先列盈亏(绝对值)最大的几个小时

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
      buckets: PRICE_BUCKETS.map(function (bucket) { return { label: bucket.label, hint: bucket.hint, top: bucket.top, buy: 0, rounds: 0, right: 0, judged: 0, pnl: 0 }; }),
      follow: calc.copySum(rounds.map(function (item) { return calc.copyRound(item, false, FEE); })),
      fade: calc.copySum(rounds.map(function (item) { return calc.copyRound(item, true, FEE); })), firsts: []
    };
    out.drawdown = calc.drawdown(rounds);
    var run = 0, sign = 0;
    rounds.forEach(function (item, position) {
      if (!position) out.cum.push([item.start, 0]);
      out.total += item.pnl;
      out.cum.push([item.start + interval, out.total]);
      if (item.pnl > 0 && (!out.best || item.pnl > out.best.pnl)) out.best = item;
      if (item.pnl < 0 && (!out.worst || item.pnl < out.worst.pnl)) out.worst = item;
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
      if (item.buy > 0) out.firsts.push(item.first);
    });
    return out;
  }

  // ---------- 备注名和观察备注: 一个对话框 ----------
  // 以前地址页上"改备注名""写备注并观察"是两个按钮、两个对话框, 分不清有什么区别。现在一起改:
  // 备注名显示在各处的地址旁边(只存在这个看板里, 不会加进观察列表); 观察备注跟着观察列表走 —— 已经在观察的直接改,
  // 还没观察的勾上"同时加入观察列表"才写得了(不勾就只起备注名)
  function notesDialog(address) {
    var watched = PB.watch.has(address), item = PB.watch.get(address) || { note: '' }, current = PB.remarkOf(address);
    var name = h('input', { class: 'input', maxlength: 40, value: current, placeholder: '比如: 做市商 A、尾盘狙击手', spellcheck: 'false' });
    var note = h('textarea', { class: 'input', rows: 4, maxlength: 200, placeholder: '观察到的打法、为什么关注它…' });
    note.value = item.note || '';
    var join = watched ? null : h('input', { type: 'checkbox' });
    var noteRow = ui.formRow('观察备注(最多 200 个字)', note);
    if (join) {
      noteRow.classList.add('hidden');
      join.addEventListener('change', function () { noteRow.classList.toggle('hidden', !join.checked); if (join.checked) note.focus(); });
    }
    var save = h('button', { class: 'btn primary', type: 'button' }, '保存');
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    cancel.addEventListener('click', ui.closeModal);
    function finish() {
      var named = PB.data.tidyName(name.value), text = note.value.trim();
      ui.closeModal();
      if (named !== current) PB.rename(address, name.value).then(function (saved) { if (saved) PB.toast(named ? '备注名已保存' : '备注名已清除'); });
      if (watched) {
        if (text !== (item.note || '')) {
          PB.watch.update(address, { note: text }).then(function (ok) {
            if (ok && named === current) PB.toast(text ? '观察备注已保存' : '观察备注已清除');
          });
        }
      }
      else if (join.checked) {
        PB.watch.add(address, '', text).then(function (ok) {
          if (ok && named === current) PB.toast('已加入观察列表' + (text ? '并保存备注' : ''));
        });
      }
    }
    save.addEventListener('click', finish);
    name.addEventListener('keydown', function (event) { if (event.key === 'Enter') { event.preventDefault(); finish(); } });
    var nick = PB.names.get(address.toLowerCase()) || '';
    ui.modal('备注: ' + (current || nick ? (current || nick) + ' · ' : '') + fmt.short(address), h('div', { class: 'rename' },
      ui.formRow('备注名(显示在各处的地址旁边, 最多 40 个字; 留空就是不要了)', name),
      nick ? h('p', { class: 'note' }, 'Predict 上的昵称: ' + nick) : null,
      join ? h('label', { class: 'check' }, join, '同时加入观察列表, 写观察备注') : null,
      noteRow,
      h('p', { class: 'note' }, watched ? '备注名和观察备注都只存在这个看板里。从观察列表移除: 点地址前面的 ★, 再点"移除"(备注名留着)。'
        : '只起备注名不会把地址加进观察列表; 观察备注存在观察列表里。都只存在这个看板里。')), [cancel, save]);
    name.select();
  }

  // ---------- 各块内容 ----------
  function drawHead(address, range) {
    var name = PB.nameOf(address), item = PB.watch.get(address), platform = PB.names.get(address.toLowerCase());
    var copy = h('button', { class: 'btn small', type: 'button', title: '复制地址' }, '复制');
    copy.addEventListener('click', function () { PB.copy(address); });
    // 备注名和观察备注一个按钮、一个对话框(以前"改备注名""写备注并观察"两个)
    var notes = h('button', { class: 'btn small', type: 'button', title: '备注名(显示在各处的地址旁边)和观察备注, 一起改' }, '备注…');
    notes.addEventListener('click', function () { notesDialog(address); });
    return h('div', { class: 'page-head' },
      h('div', null,
        h('h1', null, name || fmt.short(address)),
        h('div', { class: 'addr-row', style: { 'margin-top': '4px', 'flex-wrap': 'wrap' } },
          ui.star(address),
          h('span', { class: 'addr plain' }, h('span', { class: 'hex' }, address)), ui.apiTag(address, !PB.meta.snapshot || PB.flagOf(address) != null), copy,
          ui.profileLink(address, { class: 'btn small' }), notes,
          platform && platform !== name ? h('span', { class: 'chip' }, '平台昵称: ' + platform) : null),
        item && item.note ? h('p', { class: 'sub', style: { 'margin-top': '6px', 'max-width': '720px' } }, '备注: ' + item.note) : null),
      h('div', { class: 'addr-row' },
        PB.meta.snapshot ? null : PB.link('/anomalies/' + address, { class: 'btn', title: '跨全站所有短周期市场的 10 窗口指标、异常预警判定与 15 维因果策略分析' }, '异常策略诊断'),
        PB.meta.snapshot ? null : PB.link('/versus/' + address, { class: 'btn', title: '看它的成交都是和谁做的: 和谁成交得最多、从谁身上赚、输给了谁' }, '查看对手方'),
        PB.meta.snapshot ? null : PB.link('/versus?mode=pair&a=' + address, { class: 'btn', title: '选另一个钱包逐轮对比成交时间、方向、作息与集群特征' }, '集群对比'),
        PB.link('/rounds/' + address, { class: 'btn', title: '在一天的轮次地图上标出这个地址每一轮的盈亏' }, '在轮次地图上看'),
        PB.backLink('board', { class: 'btn ghost' }, '← 返回排行榜')));
  }

  var bannerOff = null;        // 地址页异动横幅对 'anomalybadges' 的监听(取消用)
  function drawAnomalyBanner(address) {
    var slot = h('div', { class: 'anom-diag-slot' });
    if (PB.meta && PB.meta.snapshot) return slot;
    var key = address.toLowerCase();
    function paint() {
      PB.clear(slot);
      var info = PB.anomalyBadges && PB.anomalyBadges[key];
      if (!info) return;
      var lvl = info.level || 0;
      var icon = lvl >= 3 ? '高优先异动' : lvl === 2 ? '持续异动' : lvl === 1 ? '异动关注' : '★ 重点追踪';
      var cls = 'anom-banner ' + (lvl >= 3 ? 'lvl-3' : lvl === 2 ? 'lvl-2' : lvl === 1 ? 'lvl-1' : 'lvl-pin');
      var ruleAlias = { '一级预警': '1h 持续盈利', '二级预警': '6h 持续盈利', '三级预警': '24h 持续盈利' };
      var rules = (info.rules || []).slice(0, 4).map(function (r) { return h('span', { class: 'chip' }, ruleAlias[r] || r); });
      slot.appendChild(h('section', { class: 'card ' + cls },
        h('div', { class: 'anom-banner-row' },
          h('div', { class: 'anom-banner-main' },
            h('strong', null, icon),
            info.strategy ? h('span', { class: 'chip ok' }, '疑似策略: ' + info.strategy) : null,
            rules),
          PB.link('/anomalies/' + address, { class: 'btn small primary' }, '查看 15 维策略分析 →'))));
    }
    paint();
    // 只留最新画的那一块的监听: 先摘掉上一次画的(地址页每次重画都会再画一块); 这一块不在页面上了也自己摘掉
    if (bannerOff) bannerOff();
    var off = bannerOff = PB.on('anomalybadges', function () {
      if (!slot.isConnected) {
        off();
        if (bannerOff === off) bannerOff = null;
        return;
      }
      paint();
    });
    if (PB.data && PB.data.refreshAnomalyBadges) PB.data.refreshAnomalyBadges();
    return slot;
  }

  function drawHero(address, range, row) {
    var R = PB.R, standing = range.standing(address), pnl = row[R.pnl];
    function fact(label, value) { return h('span', null, label + ' ', h('b', { class: 'num' }, value)); }
    return h('section', { class: 'card' }, h('div', { class: 'hero' },
      h('div', null,
        h('div', { class: 'muted' }, range.label() + ' 净盈亏'),
        h('div', { class: 'figure num ' + ui.tone(pnl) }, fmt.signed(pnl), h('small', null, 'USDT'))),
      h('div', { class: 'facts' },
        standing ? h('span', { title: ui.standingTitle(standing) }, '排名 ', h('b', { class: 'num' }, ui.standingText(standing)), ' · 共 ' + fmt.int(standing.total) + ' 个') : null,
        fact('参与', fmt.int(row[R.rounds]) + ' 轮'),
        fact('胜率', fmt.pct(calc.winRate(row))),
        fact('方向胜率', fmt.pct(calc.dirRate(row))),
        fact('盈亏比', fmt.ratio(calc.profitFactor(row))),
        fact('成交额', fmt.usd(calc.volume(row))),
        range.multi ? fact('盈利天数', calc.daysWon(row) + ' / ' + calc.daysActive(row)) : null)));
  }

  // 挂单 / 主动吃单: 成交额里挂单(等别人来吃)和主动吃单(主动去买、去卖)各占多少
  function makerKpi(row) {
    var R = PB.R, volume = calc.volume(row), taker = calc.takerVolume(row), maker = volume - taker;
    var share = volume ? maker / volume : null;
    return ui.kpi('挂单 / 主动吃单', share == null ? '–' : fmt.part(share, 0) + ' / ' + fmt.part(1 - share, 0),
      (taker ? '主动吃单 ' + fmt.compact(taker) : '一笔主动吃单都没有') + ' · 手续费 ' + fmt.compact(row[R.fees]) + ' · 返佣 ' + fmt.compact(row[R.rebates]),
      { title: '挂单: 挂着的单被别人吃到的成交(拿返佣); 主动吃单: 主动去吃别人挂的单(主动买、主动卖, 付手续费)。挂单 ' + fmt.usd(maker) + ' USDT · 主动吃单 ' + fmt.usd(taker) + ' USDT' });
  }

  // ROI: 净盈亏 ÷ 投入(和排行榜的 ROI 一列一样算); 下面写着投入多少, 以及按成交额算的利润率
  function roiKpi(range, row) {
    var R = PB.R, stake = range.stakeOf(row), roi = calc.roiOf(row[R.pnl], stake.invested);
    return ui.kpi('ROI', fmt.signedPct(roi, 2), roi == null ? '没有买入, 算不了' : '投入 ' + fmt.compact(stake.invested) + (stake.minted > 0 ? '(含铸造本金)' : '') + ' · 利润率 ' + fmt.signedPct(calc.margin(row), 2),
      { tone: roi == null ? '' : ui.tone(row[R.pnl]),
        title: 'ROI = 净盈亏 ÷ 投入: 投进去的钱赚(亏)了百分之几。投入 ' + fmt.usd(stake.invested) + ' USDT' +
          (stake.minted > 0 ? '(买入 ' + fmt.usd(stake.buy) + ' + 铸造后卖出的本金约 ' + fmt.usd(stake.minted) + ': 它卖出的份额比买入的多)' : '(买入花掉的钱)') +
          '。利润率 = 净盈亏 ÷ 成交额(买入额 + 卖出额)' });
  }

  function drawKpis(range, row, prof) {
    var R = PB.R;
    function when(item) { return item ? (range.multi || range.rolling ? fmt.dateTime(item.start, item.offset) : fmt.clock(item.start, item.offset)) + ' 那一轮' : ''; }
    var kpis = [
      ui.kpi('买入额', fmt.compact(calc.buy(row)), '卖出额 ' + fmt.compact(calc.sell(row)), { title: '买入 ' + fmt.usd(calc.buy(row)) + ' · 卖出 ' + fmt.usd(calc.sell(row)) }),
      ui.kpi('均买价', fmt.price(calc.avgBuy(row)), '每轮买入 ' + fmt.compact(calc.stake(row)), { title: '买入金额 ÷ 买入份额' }),
      roiKpi(range, row),
      makerKpi(row)
    ];
    if (prof) {
      kpis.push(ui.kpi('单轮最多赚', prof.best ? fmt.compact(prof.best.pnl, true) : '–', when(prof.best), { tone: prof.best ? ui.tone(prof.best.pnl) : '' }));
      kpis.push(ui.kpi('单轮最多亏', prof.worst ? fmt.compact(prof.worst.pnl, true) : '–', when(prof.worst), { tone: prof.worst ? ui.tone(prof.worst.pnl) : '' }));
      kpis.push(ui.kpi('最长连续', '赢 ' + prof.winStreak + ' · 亏 ' + prof.loseStreak, '连续盈利 / 连续亏损的轮数'));
      kpis.push(drawdownKpi(prof.drawdown, when));
    }
    return h('div', { class: 'kpis' + (kpis.length === 8 ? ' kpis-8' : '') }, kpis);
  }

  // 最大回撤: 累计盈亏从之前的最高点往下跌得最多的那一段(图上也标出来)
  function drawdownKpi(down, when) {
    if (!down.amount) return ui.kpi('最大回撤', '0', '累计盈亏没有从高点回落过', { title: '累计盈亏一路没有从之前的最高点往下跌过' });
    var from = down.peak ? when(down.peak) + '结算后' : '一开始', to = when(down.trough) + '结算后';
    return ui.kpi('最大回撤', fmt.compact(-down.amount, true), '经过 ' + fmt.int(down.rounds) + ' 轮 · ' + (down.recovered ? '已涨回' : '还没涨回'), {
      tone: 'loss',
      title: '累计盈亏从之前的最高点往下跌得最多的一段: 从' + from + '的 ' + fmt.signed(down.peakValue) + ' 跌到' + to + '的 ' + fmt.signed(down.troughValue) +
        ' USDT, 回撤 ' + fmt.usd(down.amount) + '。' + (down.recovered ? '后来在' + when(down.recovered) + '涨回了那个高点。' : '之后还没有涨回那个高点。') + '图上标着这一段的高点和最低点。'
    });
  }

  // 资金效率与盈利质量: 估算本金、日均资金效率、资金周转、超额胜率 Edge、盈利集中度(去极值)与收益回撤比
  function drawQualityCard(range, row, prof, rounds, failedDays) {
    var R = PB.R, stake = range.stakeOf(row);
    var opts = {
      effectiveDays: range.rolling ? Math.max(1, range.rolling / 24) : null,
      partial: !!(failedDays && failedDays.length)
    };
    var q = calc.qualityStats(row, rounds, prof.drawdown, stake.invested, opts);
    var capSub = [];
    if (q.dailyCapEff != null) capSub.push((range.rolling ? '24H ' : '日均 ') + fmt.signedPct(q.dailyCapEff, 1));
    if (q.turnover != null) capSub.push('周转 ' + fmt.num(q.turnover, 1) + '×');
    var edge = q.edge, luck = edge ? '±' + fmt.pct(calc.EDGE.sigma * edge.error, 1) : '';
    var edgeSub = !edge ? '没有买入过'
      : { few: '样本还少(' + fmt.int(edge.rounds) + ' 轮), 先别当真', luck: '在误差 ' + luck + ' 以内, 看不出优势',
        good: '超出误差 ' + luck + ', 拿回来的比成交价多', bad: '超出误差 ' + luck + ', 拿回来的比成交价少' }[edge.level];
    var topVal = q.top3Share == null ? '–' : q.winRounds <= 3 ? '仅 ' + fmt.int(q.winRounds) + ' 轮盈利' : 'Top3 占 ' + fmt.pct(q.top3Share, 0);
    var topSub = q.trimmedPnl != null
      ? h('span', null, '剔除最赚 3 轮后 ', ui.pnl(q.trimmedPnl, { compact: true }))
      : '盈利 ' + fmt.int(q.winRounds) + ' / ' + fmt.int(q.roundsCount) + ' 轮';
    var calmarVal = q.calmar == null ? '–'
      : !isFinite(q.calmar) ? '∞'
        : q.calmar >= 100 ? '>100×'
          : q.calmar <= -100 ? '<-100×'
            : fmt.num(q.calmar, 2) + '×';
    var calmarTone = q.calmar == null ? '' : !isFinite(q.calmar) ? 'gain' : ui.tone(q.calmar);
    var calmarSub = prof.drawdown && prof.drawdown.amount > 0
      ? '净盈亏 ÷ 最大回撤 ' + fmt.compact(prof.drawdown.amount)
      : (q.pnl > 0 ? (rounds.length < 5 ? '区间零回撤(样本 < 5 轮)' : '区间零回撤') : '无有效回撤比');
    var kpis = h('div', { class: 'kpis quality-kpis' },
      ui.kpi('估算本金 / 效率', q.estCapital > 0 ? fmt.compact(q.estCapital) : '–', capSub.join(' · ') || '单轮最大仓位 + 最大回撤', {
        title: '估算所需本金 = 单轮最大下注额(' + fmt.usd(q.maxStake) + ') + 最大回撤(' + fmt.usd(prof.drawdown ? prof.drawdown.amount : 0) + ') ≈ ' +
          fmt.usd(q.estCapital) + ' USDT(90 分位单轮下注 ' + fmt.usd(q.p90Stake) + ')。区间总资金效率 ' +
          (q.totalCapEff == null ? '–' : fmt.signedPct(q.totalCapEff, 1)) + ', ' + (range.rolling ? '按近 ' + range.rolling + 'H 折算' : '活跃 ' + q.daysActive + ' 天') + '。'
      }),
      ui.kpi('超额胜率 Edge', !edge ? '–' : fmt.signedPct(edge.mean, 1), edgeSub, {
        tone: edge && (edge.level === 'good' || edge.level === 'bad') ? ui.tone(edge.mean) : '',
        title: !edge ? '一份都没买过, 算不了' : '没扣手续费的合计盈亏 ' + fmt.signed(edge.gross) + ' USDT ÷ 一共买了 ' + fmt.usd(edge.shares, 0) +
          ' 份: 平均每买 1 份, 比成交价' + (edge.mean < 0 ? '少' : '多') + '拿回 ' + fmt.price(Math.abs(edge.mean), 3) + ' USDT。一直拿到结算的, 就是按份数算的"押中几成 − 均买价"。价格公平时, 光凭运气也会差 ' + luck + ', 超过它才不像运气。'
      }),
      ui.kpi('盈利稳定性', topVal, topSub, {
        title: '盈利最多的 3 轮合计 ' + fmt.signed(q.top3Sum) + ' USDT, 占全部盈利轮次总盈利的 ' + fmt.pct(q.top3Share, 1) +
          (q.trimmedPnl != null ? '。去掉这 3 轮后净盈亏为 ' + fmt.signed(q.trimmedPnl) + ' USDT, 用来辨别是稳健复利还是偶发运气。' : '。')
      }),
      ui.kpi('收益 / 回撤比', calmarVal, calmarSub, {
        tone: calmarTone,
        title: 'Calmar 收益回撤比 = 区间净盈亏 ÷ 最大回撤。越大说明单位回撤换取的收益越高。'
      }));
    var verifyParts = ['已核对 ' + fmt.int(rounds.length) + ' 轮已结算成交'];
    if (stake.minted > 0) verifyParts.push('含铸造后卖出本金约 ' + fmt.usd(stake.minted) + ' USDT(*)');
    if (failedDays && failedDays.length) verifyParts.push('另有 ' + failedDays.length + ' 天明细读取失败未计入(上表按已加载轮次同口径算)');
    else verifyParts.push('所选区间数据完整');
    var verify = h('p', { class: 'note quality-verify' }, '账目口径: ' + verifyParts.join(' · ') + '（仅统计已结算轮次，不含未平仓持仓与链上余额）。');
    var card = ui.card('资金效率与盈利质量', '按真实单轮峰值仓位、回撤与去极值盈亏评估可复制性', kpis, verify);
    card.classList.add('quality-card');
    return card;
  }

  function drawCurve(range, prof, rounds) {
    var chart = h('div'), last = rounds[rounds.length - 1], offset = last ? last.offset : 0, interval = PB.meta.interval, down = prof.drawdown;
    PB.charts.line(chart, {
      label: '累计盈亏', height: 240, zero: true, area: true, time: { offset: offset },
      series: [{ name: '累计盈亏', cls: 'accent', points: prof.cum }],
      marks: down && down.amount ? [{ x: down.peak ? down.peak.start + interval : rounds[0].start, label: '回撤前高点', cls: 'drawdown' },
        { x: down.trough.start + interval, label: '最低点', cls: 'drawdown exit' }] : null,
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
      barCard = drawDays(range);
    } else {
      PB.charts.bars(bars, {
        label: '每一轮的盈亏', height: 200, yFormat: PB.charts.axisMoney, tone: 'sign',
        items: rounds.map(function (item) {
          return {
            label: range.rolling ? fmt.dateTime(item.start, item.offset) : fmt.clock(item.start, item.offset), value: item.pnl, start: item.start,
            head: (range.rolling ? fmt.dateTime(item.start, item.offset) : fmt.clock(item.start, item.offset)) + '–' + fmt.clock(item.start + interval, item.offset),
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

  // 看几天时右边那张卡: 每天的盈亏 / 每天的成交额(柱子, 点一根只看那一天) / 每天一行的表(成交额、盈亏、轮数、胜率、笔数), 换着看;
  // 看的是哪一种记着。上面一句写几天合计的成交额、有成交的几天、平均每天、最多的那一天
  var DAY_VIEWS = [{ value: 'pnl', label: '盈亏' }, { value: 'volume', label: '成交额' }, { value: 'table', label: '每天一行' }];
  var dayView = 'pnl';
  function drawDays(range) {
    var R = PB.R, body = h('div'), card = ui.card('每天', '', body);
    card.classList.add('days-card');
    var days = range.days.map(function (day) {
      var row = day.index.get(state.address);
      return { date: day.date, row: row, pnl: row ? row[R.pnl] : 0, volume: row ? calc.volume(row) : 0, rounds: row ? row[R.rounds] : 0,
        rate: row ? calc.winRate(row) : null, fills: row ? row[R.fills] : 0 };
    });
    var sum = calc.dailySummary(days);
    function paint() {
      PB.clear(body);
      card.querySelector('.card-head h2').textContent = dayView === 'volume' ? '每天的成交额' : dayView === 'table' ? '每一天' : '每天的盈亏';
      body.appendChild(h('div', { class: 'toolbar days-tools' }, ui.seg(DAY_VIEWS, dayView, function (value) { dayView = value; paint(); PB.charts.flush(); }, '每天看什么'),
        h('span', { class: 'note' }, '成交额合计 ' + fmt.usd(sum.total, 0) + ' · 有成交 ' + sum.active + ' / ' + sum.days + ' 天' +
          (sum.active ? ' · 平均每天 ' + fmt.usd(sum.mean, 0) : '') + (sum.top ? ' · 最多 ' + PB.dates.short(sum.top.date) + ' ' + fmt.usd(sum.top.volume, 0) : ''))));
      if (dayView === 'table') {
        var top = Math.max.apply(null, days.map(function (day) { return day.volume; }).concat([1]));
        body.appendChild(h('div', { class: 'days-table' }, ui.table({
          columns: [
            { key: 'date', title: '日期', align: 'left', cls: 'left num', cell: function (day) { return day.date.slice(5) + ' ' + PB.dates.weekday(day.date); } },
            { key: 'volume', title: '成交额', cell: function (day) {
              return day.row ? h('span', { class: 'nowrap' }, ui.mini(day.volume / top, 'bg-vol'), ' ', fmt.usd(day.volume, 0)) : h('span', { class: 'muted' }, '没有成交');
            } },
            { key: 'pnl', title: '盈亏', cell: function (day) { return day.row ? ui.pnl(day.pnl) : h('span', { class: 'muted' }, '–'); } },
            { key: 'rounds', title: '轮数', cell: function (day) { return day.row ? fmt.int(day.rounds) : h('span', { class: 'muted' }, '–'); } },
            { key: 'rate', title: '胜率', cell: function (day) { return day.row ? fmt.pct(day.rate, 0) : h('span', { class: 'muted' }, '–'); } }
          ],
          rows: days.slice().reverse(),            // 最近的在上面
          onRow: function (day) { PB.setSpan({ end: day.date, days: 1 }); }
        })));
        return;
      }
      var chart = h('div'), volume = dayView === 'volume';
      body.appendChild(chart);
      PB.charts.bars(chart, {
        label: volume ? '每天的成交额' : '每天的盈亏', height: 200, yFormat: PB.charts.axisMoney, tone: volume ? 'fill-vol' : 'sign',
        items: days.map(function (day) {
          return {
            label: PB.dates.short(day.date), value: volume ? day.volume : day.pnl, date: day.date, head: day.date + ' ' + PB.dates.weekday(day.date),
            rows: day.row ? [{ label: '成交额', value: fmt.usd(day.volume) }, { label: '净盈亏', value: fmt.signed(day.pnl), tone: ui.tone(day.pnl) },
              { label: '轮数', value: fmt.int(day.rounds) }, { label: '胜率', value: fmt.pct(day.rate) }] : [{ label: '这一天', value: '没有成交' }]
          };
        }),
        onClick: function (item) { PB.setSpan({ end: item.date, days: 1 }); }
      });
      body.appendChild(h('p', { class: 'note' }, '点一根柱子只看那一天; 只算' + PB.marketLabel() + (PB.meta.markets && PB.meta.markets.length > 1 ? '(所有市场合起来的在"全部市场"页)' : '') + '。'));
    }
    paint();
    return card;
  }

  function drawProfile(row, prof, rounds, address, range) {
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
      return [h('td', { class: 'left' }, label), h('td', { class: 'num' }, fmt.int(result.n)),
        h('td', { class: 'num' }, result.n ? fmt.pct(result.wins / result.n, 0) : '–'),
        h('td', { class: 'num ' + ui.tone(result.profit), title: result.n ? '一共投入 ' + fmt.usd(result.spent) + ' USDT' : null }, result.n ? fmt.compact(result.profit, true) : '–'),
        copyRate(result.roi, result.error, result.n)];
    }
    var copy = ui.card('跟单参考', '它买多少你也买多少, 理论上会怎样',
      h('div', { class: 'table-wrap' }, h('table', { class: 'tbl' },
        h('thead', null, h('tr', null, h('th', { class: 'left' }, '做法'), h('th', null, '轮数'), h('th', null, '胜率'),
          h('th', { title: '份数和它一样时, 合计赚或亏多少 USDT' }, '合计盈亏'), h('th', { title: '合计盈亏 ÷ 合计投入。按同一个比例缩小了跟, 收益率不变。± 是误差: 光凭运气也会差这么多' }, '收益率'))),
        h('tbody', null, h('tr', null, copyLine('照着它做', prof.follow)), h('tr', null, copyLine('全程反着做', prof.fade))))),
      h('p', { class: 'note', style: { 'margin-top': '8px' } },
        '假设份数、价格、进出都和它一样(它中途卖了、反手了也照做), 剩下的拿到结算; 每一笔都按吃单扣手续费(费率按 ' + (FEE * 100) + '% 估: 费率 × min(价格, 1 − 价格) × 份数)。按同一个比例缩小了跟, 收益率不变。这是上限: 真去跟的话会比它晚、价格更差, 它挂单成交的价格你也吃不到。± 是误差: 光凭运气也会差这么多; 没超出它的、不到 30 轮的看不出好坏, 不上颜色。'),
      PB.meta.snapshot ? null : copyCheckBox(address, range));

    return [h('div', { class: 'cols-3' }, direction, prices, timing), h('div', { class: 'cols-2' }, habit, copy)];
  }

  // 跟单收益率的一格: 后面写着误差(手机上写在下面), 看得出好坏的才上颜色
  function copyRate(roi, error, rounds) {
    if (roi == null) return h('td', { class: 'num' }, '–');
    var margin = calc.EDGE.sigma * error;
    return h('td', { class: 'num copy-rate ' + (calc.beyondLuck(roi, error, rounds) ? ui.tone(roi) : '') }, fmt.signedPct(roi, 1),
      error > 0 ? h('small', { class: 'muted' }, ' ±' + fmt.pct(margin, margin < 0.0995 ? 1 : 0)) : null);
  }

  // ---------- 跟单实测 ----------
  // 按录下来的盘口, 隔 0 / 2 / 5 / 10 秒照着它进出会怎样。它卖过、两边都买过的轮次要有逐笔成交才算得了: 缺着就先不给结论, 点一下去拉
  function copyCheckBox(address, range) {
    var wrap = h('div', { class: 'copycheck-box' }), tries = 0;
    var days = range.rolling ? (range.rollingDates ? range.rollingDates.length : 2) : range.dates.length;
    function show() {
      PB.clear(wrap).appendChild(h('div', { class: 'copycheck-head' }, h('b', null, '按录下来的盘口实测'),
        h('span', { class: 'note' }, '每轮固定 ' + COPY_BUDGET + ' USDT, 它第一笔成交后隔几秒市价跟满; 它减仓、反手也照跟')));
      Array.prototype.forEach.call(arguments, function (node) { if (node) wrap.appendChild(node); });
    }
    // 没录过订单簿、看板也没在录: 不用问, 直接说怎么开
    if (PB.meta.lab && PB.meta.lab.hasBook === false && !PB.meta.lab.managed) {
      show(h('p', { class: 'note' }, calc.copyCheckLook(null).text));
      return wrap;
    }
    function ask(fetch) {
      PB.source.copycheck(address, range.end, days, COPY_BUDGET, range.rolling ? range.rollingWindow : null, fetch).then(function (reply) {
        if (!wrap.isConnected) return;
        var waiting = fetch && reply.pending > 0 && tries++ < LEVEL_TRIES;
        paint(reply, waiting);
        if (waiting) setTimeout(function () { if (wrap.isConnected) ask(true); }, document.hidden ? 2000 : 500);
      }, function (error) {
        if (!wrap.isConnected) return;
        var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
        retry.addEventListener('click', function () { ask(fetch); });
        show(h('p', { class: 'note' }, '没读出来: ' + ((error && error.message) || '请求失败') + ' ', retry));
      });
    }
    function paint(reply, waiting) {
      var look = calc.copyCheckLook(reply), line = h('p', { class: 'note', role: 'status' }, look.text);
      if (look.kind !== 'table') {
        if (look.kind === 'need') {
          if (waiting) line.appendChild(document.createTextNode(' 正在拉, 还差 ' + fmt.int(reply.missing) + ' 轮…'));
          else if (!reply.online) line.appendChild(document.createTextNode(' 看板没联网, 拉不了。'));
          else {
            if (reply.error) line.appendChild(document.createTextNode(' 没拉成: ' + reply.error + ' '));
            var go = h('button', { class: 'btn small', type: 'button', title: '和"按成交价位的盈亏"、对手方页是同一次拉的, 拉过的以后直接用' }, '拉取这 ' + fmt.int(reply.missing) + ' 轮');
            go.addEventListener('click', function () { tries = 0; paint(reply, true); ask(true); });
            line.appendChild(document.createTextNode(' '));
            line.appendChild(go);
          }
        }
        show(line);
        return;
      }
      var table = h('div', { class: 'table-wrap' }, h('table', { class: 'tbl' },
        h('thead', null, h('tr', null,
          h('th', { class: 'left', title: '它成交以后隔多少秒才跟' }, '隔几秒'),
          h('th', { title: '跟得进去的轮数: 它成交时离收盘太近的跟不上' }, '轮数'),
          h('th', null, '胜率'),
          h('th', { title: '跟单的买入均价 − 它自己建仓的均价: 每份多付多少 USDT' }, '买贵了'),
          h('th', { title: '合计盈亏 ÷ 一共买入多少(已扣吃单手续费)。± 是误差: 光凭运气也会差这么多, 没超出它的看不出好坏' }, '跟单收益率'),
          h('th', { title: '同样的时刻全程反着做: 它买 Up 就买 Down, 它卖也跟着卖' }, '反着做'))),
        h('tbody', null, reply.delays.map(function (row) {
          var follow = row.follow, slip = follow.avgSlippage;
          return h('tr', null,
            h('td', { class: 'left num' }, '+' + row.delay + ' 秒'),
            h('td', { class: 'num' }, fmt.int(follow.filled)),
            h('td', { class: 'num' }, follow.winRate == null ? '–' : fmt.pct(follow.winRate, 0)),
            h('td', { class: 'num ' + (slip > 0.01 ? 'loss' : slip < -0.005 ? 'gain' : '') }, slip == null ? '–' : (slip > 0 ? '+' : '') + slip.toFixed(3)),
            copyRate(follow.roi, follow.roiError, follow.filled), copyRate(row.fade.roi, row.fade.roiError, row.fade.filled));
        }))));
      function own(value) { return value == null ? '–' : h('b', { class: ui.tone(value) }, fmt.signedPct(value, 1)); }
      show(line, table, h('p', { class: 'note copycheck-own' }, '对照它自己的收益率(净盈亏 ÷ 投入): 这 ' + fmt.int(reply.own.rounds) + ' 轮 ', own(reply.own.roi),
        ', 所选日期全部 ' + fmt.int(reply.ownAll.rounds) + ' 轮 ', own(reply.ownAll.roi), '。'));
    }
    show(h('p', { class: 'note', role: 'status' }, '正在对照录下来的盘口…'));
    // 先只看拉过的: 打开页面不占接口额度
    Promise.resolve().then(function () { if (wrap.isConnected) ask(false); });
    return wrap;
  }

  // ---------- 每小时盈亏 ----------
  var hourSpan = ui.hourSpan;
  // 下面的明细只看这个钟点、而且是每一天的(没限定哪一天、哪个星期几): 每小时盈亏的柱子和逐小时明细上标出来
  function wholeHour(hour) { return state.hour === hour && !state.hourDate && state.hourDay == null; }
  // 柱子上、格子图右边标的盈亏: 尽量短(+3.5、-128、+1.2万)
  function shortPnl(micro) {
    var usd = micro / PB.MICRO, size = Math.abs(usd), text;
    if (size >= 1e8) text = fmt.num(usd / 1e8, 2) + '亿';
    else if (size >= 1e4) text = fmt.num(usd / 1e4, 1) + '万';
    else text = fmt.num(usd, size < 100 ? 1 : 0);
    return usd > 0 && /[1-9]/.test(text) ? '+' + text : text;
  }
  // 一个钟点(或一天里的一个钟点)的提示
  function hourRows(sum, multi) {
    if (!sum || !sum.rounds) return [{ label: '这个钟点', value: '没有成交' }];
    var rows = [
      { label: '净盈亏', value: fmt.signed(sum.pnl) + ' USDT', tone: ui.tone(sum.pnl) },
      { label: '轮数', value: fmt.int(sum.rounds) + ' 轮(赚 ' + sum.wins + ' · 亏 ' + sum.losses + ')' },
      { label: '平均每轮', value: fmt.signed(sum.pnl / sum.rounds), tone: ui.tone(sum.pnl) },
      { label: '买入额', value: fmt.usd(sum.buy) },
      { label: '成交额', value: fmt.usd(sum.volume) }
    ];
    if (multi) rows.splice(2, 0, { label: '有成交的天数', value: sum.days + ' 天' });
    if (sum.partial) rows.push({ label: '注意', value: '这个小时还没结算完, 数还会变' });
    return rows;
  }
  // 上面一行: 赚得最多、亏得最多的钟点(点了只看那个小时), 有成交的钟点有几个, 还没过完的提一句
  function hourFacts(view, live, onPick) {
    function pick(hour) {
      var button = h('button', { type: 'button', class: 'link', title: '下面的明细只看 ' + hourSpan(hour) }, PB.pad(hour) + ' 点');
      button.addEventListener('click', function () { onPick(hour, true); });
      return button;
    }
    var box = h('div', { class: 'trend-facts hour-facts' });
    if (view.best && view.best.pnl > 0) box.appendChild(h('span', null, '赚得最多 ', pick(view.best.hour), ' ', h('b', { class: 'gain' }, fmt.signed(view.best.pnl))));
    if (view.worst && view.worst.pnl < 0) box.appendChild(h('span', null, '亏得最多 ', pick(view.worst.hour), ' ', h('b', { class: 'loss' }, fmt.signed(view.worst.pnl))));
    box.appendChild(h('span', null, '有成交 ', h('b', null, view.active + ' / 24'), ' 个小时',
      view.active ? '(赚 ' + view.up + ' 个 · 亏 ' + view.down + ' 个' + (view.active > view.up + view.down ? ' · 不赚不亏 ' + (view.active - view.up - view.down) + ' 个' : '') + ')' : ''));
    if (view.active >= 22) box.appendChild(h('span', null, '几乎全天都在, 多半是程序在跑'));
    if (live) box.appendChild(h('span', null, live));
    return box;
  }
  // 24 根柱子: 赚的绿、亏的红(设置里可以换成红盈绿亏), 赚得最多、亏得最多的标上数; 看一天时还没结算完的小时画淡。点柱子: 下面的明细只看那个小时
  function hourChart(view, multi, onPick) {
    var chart = h('div');
    PB.charts.bars(chart, {
      label: multi ? '各个钟点这几天合计的盈亏' : '每小时的盈亏', height: 210, yFormat: PB.charts.axisMoney, tone: 'sign',
      labels: true, labelMin: 30, labelWidth: 26,
      items: view.hours.map(function (sum) {
        var picked = wholeHour(sum.hour);
        return {
          hour: sum.hour, label: PB.pad(sum.hour), value: sum.pnl, marked: picked,
          cls: (sum.pnl >= 0 ? 'fill-gain' : 'fill-loss') + (sum.partial && !multi ? ' bar-partial' : ''),
          text: sum === view.best || sum === view.worst ? shortPnl(sum.pnl) : null,
          head: hourSpan(sum.hour) + (picked ? ' · 下面的明细正在看' : ''), rows: hourRows(sum, multi)
        };
      }),
      onClick: function (item) { onPick(item.hour); }
    });
    return chart;
  }
  function chartLegend(view, multi) {
    var items = [{ cls: 'bg-gain', label: '赚' }, { cls: 'bg-loss', label: '亏' }];
    if (!multi && view.hours.some(function (sum) { return sum.partial; })) items.push({ cls: 'bg-gain faded', label: '还没结算完的小时' });
    if (state.hour != null && wholeHour(state.hour)) items.push({ cls: 'bg-mark', label: '下面的明细正在看的小时' });
    var legend = ui.legend(items);
    legend.classList.add('trend-legend');
    return legend;
  }
  // 日期 × 钟点(看近几天时): 一行一天(最近的在上面), 赚的绿、亏的红, 越深盈亏越大; 右边是这一天的合计。点一格: 下面的明细只看那一天的那个小时
  function hourHeat(view, onCell) {
    return ui.hourGrid({
      label: '每天每个钟点的盈亏, 颜色越深盈亏越大', current: state.hour, onCell: onCell,
      rows: view.days.slice().reverse().map(function (row) {
        return {
          date: row.date, marked: state.hour != null && state.hourDate === row.date, cells: row.cells,
          total: row.rounds ? h('span', { class: ui.tone(row.pnl) }, shortPnl(row.pnl)) : '–',
          totalTitle: row.rounds ? fmt.signed(row.pnl) + ' USDT · ' + fmt.int(row.rounds) + ' 轮' : '这一天没有成交'
        };
      }),
      cell: function (row, hour) {
        var cell = row.cells[hour];
        return {
          cls: cell ? calc.pnlLevel(cell.pnl, view.peak) + (cell.partial ? ' partial' : '') : 'l0',
          label: cell ? '净盈亏 ' + fmt.signed(cell.pnl) + ', ' + cell.rounds + ' 轮' + (cell.partial ? ', 还没结算完' : '') : '没有成交',
          hint: function () { return { head: row.date + ' ' + PB.dates.weekday(row.date) + ' ' + hourSpan(hour), rows: hourRows(cell, false) }; }
        };
      }
    });
  }
  function heatLegend(view) {
    function ramp(prefix) { return [1, 2, 3, 4].map(function (level) { return h('i', { class: 'hm-cell ' + prefix + level }); }); }
    var partial = view.days.some(function (row) { return row.cells.some(function (cell) { return cell && cell.partial; }); });
    return h('div', { class: 'legend hm-legend', 'aria-hidden': 'true' },
      h('span', { class: 'ramp' }, '亏多', ramp('n').reverse(), h('i', { class: 'hm-cell z' }), ramp('g'), '赚多' + (view.peak ? '(最深的一格 ±' + shortPnl(view.peak).replace('+', '') + ')' : '')),
      h('span', null, h('i', { class: 'hm-cell l0' }), '没有成交'),
      partial ? h('span', null, h('i', { class: 'hm-cell g2 partial' }), '还没结算完') : null,
      h('span', null, '点一格: 下面的明细只看那一天的那个小时'));
  }
  // 逐小时明细: 可以按盈亏排, 看哪几个钟点赚、哪几个亏(图的另一种看法, 也给读屏用)。点一行: 下面的明细只看那个小时
  // source: { rounds, dates, done } 按"指定日期 / 指定星期"重新合计时用。手机上只留 钟点 / 盈亏 / 轮数 / 天数 四列(以前七列, 第四列被切掉一半),
  // 先列盈亏最大的 8 个小时, 下面一个"展开全部 24 小时"
  function hourTable(view, multi, onPick, source) {
    function per(sum) { return sum.rounds ? sum.pnl / sum.rounds : null; }
    var phone = ui.narrowScreen(), scope = multi && source ? hourScopeOf(state.hourScope, source.dates) : hourScopeOf('all', []);
    var allView = view;
    if (scope.kind !== 'all') view = calc.addressHours(source.rounds.filter(scope.test), scope.dates, source.done);
    function again() { return hourTable(allView, multi, onPick, source); }
    var columns = [
      { key: 'hour', title: '钟点', align: 'left', cls: 'left num', sort: true, value: function (sum) { return sum.hour; }, cell: function (sum) { return hourSpan(sum.hour); } },
      { key: 'pnl', title: phone ? '盈亏' : multi && scope.kind !== 'date' ? '净盈亏(合计)' : '净盈亏', sort: true, value: function (sum) { return sum.rounds ? sum.pnl : null; },
        cell: function (sum) { return sum.rounds ? ui.pnl(sum.pnl) : '–'; } },
      { key: 'rounds', title: '轮数', sort: true, value: function (sum) { return sum.rounds || null; }, cell: function (sum) { return sum.rounds ? fmt.int(sum.rounds) : '–'; } },
      { key: 'wins', title: '赚 : 亏', tip: '赚了的轮数 : 亏了的轮数', cell: function (sum) { return sum.rounds ? sum.wins + ' : ' + sum.losses : '–'; } },
      { key: 'rate', title: '胜率', sort: true, value: function (sum) { return sum.rounds ? sum.wins / sum.rounds : null; }, cell: function (sum) { return fmt.pct(sum.rounds ? sum.wins / sum.rounds : null, 0); } },
      { key: 'round', title: '平均每轮', sort: true, value: per, cell: function (sum) { return sum.rounds ? ui.pnl(per(sum)) : '–'; } },
      { key: 'buy', title: '买入额', sort: true, value: function (sum) { return sum.rounds ? sum.buy : null; }, cell: function (sum) { return sum.rounds ? fmt.usd(sum.buy) : '–'; } }
    ];
    // 有成交的天数: 看几天、而且不是只看某一天时才有
    if (multi && scope.kind !== 'date') columns.splice(3, 0, { key: 'days', title: phone ? '天数' : '有成交的天数', tip: '这个钟点有成交的天数', sort: true,
      value: function (sum) { return sum.days || null; }, cell: function (sum) { return sum.days ? String(sum.days) : '–'; } });
    if (phone) columns = columns.filter(function (item) { return ['hour', 'pnl', 'rounds', 'days'].indexOf(item.key) >= 0; });
    var column = columns.filter(function (item) { return item.key === state.hourSort; })[0] || columns[0];
    var sign = state.hourDir === 'asc' ? 1 : -1;
    var rows = view.hours.slice().sort(function (a, b) {
      var x = column.value(a), y = column.value(b);
      if (x == null) return y == null ? a.hour - b.hour : 1;
      if (y == null) return -1;
      return x === y ? a.hour - b.hour : (x < y ? -sign : sign);
    });
    // 手机上先列盈亏(绝对值)最大的几个小时(排序照选的来), 点"展开全部 24 小时"再全列
    var trimmed = phone && !state.hourAll;
    if (trimmed) {
      var top = new Set(rows.filter(function (sum) { return sum.rounds; }).sort(function (a, b) { return Math.abs(b.pnl) - Math.abs(a.pnl) || a.hour - b.hour; })
        .slice(0, TOP_HOURS).map(function (sum) { return sum.hour; }));
      rows = rows.filter(function (sum) { return top.has(sum.hour); });
    }
    var holder = h('div');
    var details = h('details', { class: 'help trend-table hour-table' }, h('summary', null, trimmed ? '逐小时明细: 盈亏最大的 ' + TOP_HOURS + ' 个小时(点一行只看那个小时)' :
      '逐小时明细(点一行只看那个小时; 点表头可以按盈亏排)'), holder);
    // 换掉整张(换了排序、按哪几天算、展开全部): 开合的 toggle 事件要稍后才到, 刚点开马上换, 新换上的表也照现在这样开着
    function swap(focusOf) {
      state.hourOpen = details.open;
      var focused = details.contains(document.activeElement), next = again();
      details.replaceWith(next);
      var target = focused ? focusOf(next) : null;
      if (target) target.focus();
    }
    // 看几天时: 全部日期 / 指定日期 / 指定星期(手机上热力图的小格子不好点, 在这里选好再点一行)
    if (multi && source) {
      var pick = h('select', { class: 'input hour-scope', 'aria-label': '逐小时明细按哪几天算' });
      pick.appendChild(h('option', { value: 'all' }, '全部日期(' + source.dates.length + ' 天)'));
      var byDate = h('optgroup', { label: '指定日期' }), byDay = h('optgroup', { label: '指定星期' });
      source.dates.slice().reverse().forEach(function (date) { byDate.appendChild(h('option', { value: 'date:' + date }, PB.dates.short(date) + ' ' + PB.dates.weekday(date))); });
      calc.WEEKDAYS.forEach(function (name, day) {
        var count = source.dates.filter(function (date) { return calc.weekdayIndex(date) === day; }).length;
        if (count) byDay.appendChild(h('option', { value: 'day:' + day }, '每个' + name + '(' + count + ' 天)'));
      });
      pick.appendChild(byDate);
      pick.appendChild(byDay);
      pick.value = scope.kind === 'date' ? 'date:' + scope.date : scope.kind === 'day' ? 'day:' + scope.day : 'all';
      pick.addEventListener('change', function () {
        state.hourScope = pick.value;
        swap(function (next) { return next.querySelector('.hour-scope'); });
      });
      holder.appendChild(h('div', { class: 'toolbar hour-scope-bar' }, h('span', { class: 'muted' }, '按哪几天算'), pick,
        scope.kind === 'all' ? null : h('span', { class: 'muted' }, '点一行只看' + (scope.kind === 'date' ? ' ' + PB.dates.short(scope.date) + ' 的' : '每个' + calc.WEEKDAYS[scope.day] + '的') + '那个小时')));
    }
    var pickedHere = function (sum) {
      return state.hour === sum.hour && (state.hourDate || null) === scope.date && (state.hourDay == null ? null : state.hourDay) === scope.day;
    };
    holder.appendChild(ui.table({
      columns: columns, rows: rows, sort: { key: column.key, dir: state.hourDir },
      onSort: function (key) {
        if (state.hourSort === key) state.hourDir = state.hourDir === 'desc' ? 'asc' : 'desc';
        else { state.hourSort = key; state.hourDir = key === 'hour' ? 'asc' : 'desc'; }
        var at = columns.map(function (item) { return item.key; }).indexOf(key);
        swap(function (next) { var th = next.querySelectorAll('thead th')[at]; return th ? th.querySelector('button') : null; });
      },
      onRow: function (sum) { onPick(sum.hour, true, scope.date, scope.day); },
      rowClass: function (sum) { return pickedHere(sum) ? 'is-picked' : ''; }
    }));
    if (phone) {
      var more = h('button', { class: 'btn small hour-all', type: 'button' }, trimmed ? '展开全部 24 小时' : '只看盈亏最大的 ' + TOP_HOURS + ' 个小时');
      more.addEventListener('click', function () {
        state.hourAll = !state.hourAll;
        swap(function (next) { return next.querySelector('.hour-all'); });
      });
      holder.appendChild(h('div', { class: 'hour-more' }, more));
    }
    // 没开合过的: 手机上默认展开(热力图的格子太小, 从这里选小时), 别的默认收着
    details.open = state.hourOpen == null ? ui.narrowScreen() : state.hourOpen;
    details.addEventListener('toggle', function () { state.hourOpen = details.open; });
    return details;
  }
  // 整张卡片。onPick(hour, only): 下面的明细只看这个钟点(再点一次同一个是看全部; only 是一定只看它); onCell(date, hour): 点了格子图的一格。
  // 返回 { card, show() }: 只看的钟点变了, show() 重画这张卡片(焦点留在原来那个按钮上)
  function drawHourly(range, rounds, onPick, onCell) {
    var multi = range.multi, body = h('div');
    var sub = multi ? '各个钟点这 ' + range.dates.length + ' 天的合计(按每一轮开始的时刻, ' + PB.meta.timezone + ') · 点柱子或格子, 下面的明细只看那个小时' :
      '按每一轮开始的时刻合计(' + PB.meta.timezone + ') · 点柱子, 下面的明细只看那个小时';
    var card = ui.card('每小时盈亏', sub, body);
    var done = calc.doneHours(range.days, PB.meta.interval), view = calc.addressHours(rounds, range.dates, done);
    var source = { rounds: rounds, dates: range.dates, done: done };
    var open = range.days.filter(function (day) { return !day.complete; }), live = null;
    if (!multi && open.length) live = open[0].date === PB.today() ? '今天还没过完, 后面的钟点还会变' : '这一天还有轮次没结算或没拉到, 数还会变';
    var FOCUSABLE = 'button, summary, [tabindex]';
    function show() {
      var active = document.activeElement, spot = active && body.contains(active) ? Array.prototype.indexOf.call(body.querySelectorAll(FOCUSABLE), active) : -1;
      PB.clear(body);
      body.appendChild(hourFacts(view, live, onPick));
      body.appendChild(hourChart(view, multi, onPick));
      body.appendChild(chartLegend(view, multi));
      if (multi) {
        body.appendChild(hourHeat(view, onCell));
        body.appendChild(heatLegend(view));
      }
      body.appendChild(hourTable(view, multi, onPick, source));
      PB.charts.flush();
      var again = spot >= 0 ? body.querySelectorAll(FOCUSABLE)[spot] : null;
      if (again) again.focus({ preventScroll: true });
    }
    show();
    return { card: card, show: show };
  }

  // ---------- 按成交价位的盈亏 ----------
  // 它在 0.49、0.48、0.45 这些价位各买(卖)了多少、拿到结算是赚是亏(盘前预挂的地址就是在几个价位上挂着等人来吃)。
  // 用的是它在每一轮里的逐笔成交(和对手方同一份): 看板拉过的直接用; 没拉过的要人点"拉取"才去拉(一轮一次请求, 和对手方页一样)。
  // 不分方向 / 分 Up、Down 和排序记着(换了地址、日期照旧)
  var levelView = { merge: true, sort: 'price', dir: 'desc' };
  function levelSorted(rows) {
    var key = levelView.sort, sign = levelView.dir === 'asc' ? 1 : -1;
    var value = function (row) {
      if (key === 'rate') return row.usd ? row.edge / row.usd : null;
      return row[key];
    };
    return rows.slice().sort(function (a, b) {
      var x = value(a), y = value(b);
      if (x == null) return y == null ? 0 : 1;
      if (y == null) return -1;
      return x === y ? b.price - a.price : (x < y ? -sign : sign);
    });
  }
  function levelTable(rows, merge, onSort) {
    var top = rows.reduce(function (most, row) { return Math.max(most, Math.abs(row.edge)); }, 0);
    var columns = [
      { key: 'price', title: '价位', sort: !!onSort, align: 'left', cls: 'left num', tip: '它这一笔成交的价格(吃单时按吃到的那笔挂单折成它自己这一边的价格)', cell: function (row) { return calc.levelPrice(row.price); } }
    ];
    if (!merge) columns.push({ key: 'side', title: '方向', align: 'left', cls: 'left', cell: function (row) { return ui.side(row.side); } });
    columns.push(
      { key: 'buy', title: '买卖', align: 'left', cls: 'left', cell: function (row) { return row.buy ? '买入' : h('span', { class: 'muted' }, '卖出'); } },
      { key: 'shares', title: '份数', sort: !!onSort, cell: function (row) {
        return merge && row.up && row.down ? h('span', { title: 'Up ' + fmt.usd(row.up, 0) + ' 份 · Down ' + fmt.usd(row.down, 0) + ' 份' }, fmt.usd(row.shares, 0)) : fmt.usd(row.shares, 0);
      } },
      { key: 'usd', title: '金额', sort: !!onSort, tip: '买入花了 / 卖出收了多少 USDT', cell: function (row) { return fmt.usd(row.usd); } },
      { key: 'worth', title: '结算时值', tip: '这些份额结算时值多少: 押对的一份 1 USDT, 押错的 0', cell: function (row) { return fmt.usd(row.worth); } },
      { key: 'edge', title: '盈亏', sort: !!onSort, tip: '拿到结算的输赢: 买入的 = 结算时值 − 花了多少, 卖出的 = 收了多少 − 结算时值; 不含手续费和返佣', cell: function (row) {
        return h('span', { class: 'nowrap' }, ui.mini(top ? Math.abs(row.edge) / top : 0, row.edge >= 0 ? 'bg-gain' : 'bg-loss'), ' ', ui.pnl(row.edge));
      } },
      { key: 'rate', title: '收益率', sort: !!onSort, tip: '盈亏 ÷ 金额', cell: function (row) { return fmt.pct(row.usd ? row.edge / row.usd : null, 1); } },
      { key: 'won', title: '押对的份额', tip: '买入的这些份额里结算时值钱的占多少(卖出的不算)', cell: function (row) {
        return row.buy ? fmt.pct(row.shares ? row.worth / row.shares : null, 0) : h('span', { class: 'muted' }, '–');
      } },
      { key: 'rounds', title: '轮数', sort: !!onSort, tip: merge ? '在几轮里在这个价位成交过(同一轮 Up、Down 都有的算一轮)' : '在几轮里在这个价位、这个方向成交过', cell: function (row) { return fmt.int(row.rounds); } },
      { key: 'maker', title: '挂单占比', tip: '这些份额里是它挂着的单被人吃到的占多少(其余是它主动吃单)', cell: function (row) { return fmt.pct(row.shares ? 1 - row.taker / row.shares : null, 0); } }
    );
    return ui.table({ columns: columns, rows: rows, sort: onSort ? { key: levelView.sort, dir: levelView.dir } : null, onSort: onSort || null });
  }
  // ---------- 预期对实际(只算买入的): 开盘前买的按五五开, 和 huice 的"预挂按价格档位"一样算; 开盘后买的按成交价算 ----------
  // 全部买入还是只算挂单被吃到的、按哪一列排(记着: 换日期、重画都照旧)
  var evView = { scope: 'all', sort: 'price', dir: 'desc' };
  var EV_SORT = {
    price: function (row) { return row.price; }, rounds: function (row) { return row.rounds; }, shares: function (row) { return row.shares; },
    per: function (row) { return row.perPnl; }, ev: function (row) { return row.ev; }, pnl: function (row) { return row.pnl; },
    diff: function (row) { return row.diff; }, both: function (row) { return row.both ? row.hedged : null; }, one: function (row) { return row.winRate; }
  };
  function evColumns(merge) {
    var columns = [
      { key: 'price', title: '档位', sort: true, align: 'left', cls: 'left num', tip: '成交的价钱 × 平均每次(一轮一个方向)成交多少份', cell: function (row) {
        return h('span', { class: 'nowrap' }, calc.levelPrice(row.price), row.size ? h('span', { class: 'muted' }, ' × ' + fmt.usd(row.size, 0)) : null);
      } }
    ];
    if (!merge) columns.push({ key: 'side', title: '方向', align: 'left', cls: 'left', cell: function (row) { return ui.side(row.side); } });
    columns.push(
      { key: 'rounds', title: '有成交', sort: true, tip: '在几轮里在这个档位成交过', cell: function (row) { return fmt.int(row.rounds) + ' 轮'; } },
      { key: 'shares', title: '份数', sort: true, cell: function (row) { return fmt.usd(row.shares, 0); } },
      { key: 'per', title: '每份: 预期 → 实际', sort: true, tip: '预期: 开盘前买的一份按五五开值 0.5 − 均价, 开盘后买的按成交价算是 0; 实际 = 盈亏 ÷ 份数(按实际排)', cell: function (row) {
        return h('span', { class: 'nowrap' }, calc.cents(row.perEv) + ' → ' + calc.cents(row.perPnl));
      } },
      { key: 'ev', title: '预期', sort: true, tip: '开盘前买的按五五开: 份数 × (0.5 − 均价); 开盘后买的按成交价算, 平均下来不赚不亏, 是 0', cell: function (row) { return ui.pnl(row.ev); } },
      { key: 'pnl', title: '实际', sort: true, tip: '结算时值多少 − 花了多少(不含手续费和返佣)', cell: function (row) { return ui.pnl(row.pnl); } },
      { key: 'diff', title: '实际 − 预期(偏离)', sort: true, tip: '偏离几个 σ(光凭运气正常会晃多大): 一轮算一次, 看多出来押方向的那部分有多少、当时的胜率是多少; ±2σ 以内算运气', cell: function (row) {
        return h('span', { class: 'nowrap' }, ui.pnl(row.diff), h('span', { class: 'muted' }, ' (' + calc.sigmaText(row.z) + ')'));
      } }
    );
    if (merge) {
      columns.push({ key: 'both', title: '两边都成交', sort: true, tip: '这一轮 Up、Down 都在这个档位成交的轮数, 和配成对那部分的盈亏(不管结果每对拿 1)', cell: function (row) {
        return row.both ? h('span', { class: 'nowrap' }, fmt.int(row.both) + ' 轮 ', ui.pnl(row.hedged)) : h('span', { class: 'muted' }, '–');
      } });
    }
    columns.push({ key: 'one', title: '只成交一边: 那边赢', sort: true, tip: '只成交一边(含两边不等时多出的)的轮数里, 成交的那边赢了几轮; 按均价买, 赢的要超过均价那么多才赚(0.45 买要赢 45%)。按赢的比例排',
      cell: function (row) {
        return row.one ? h('span', { class: 'nowrap' }, fmt.int(row.won) + '/' + fmt.int(row.one), h('span', { class: 'muted' }, '(' + fmt.pct(row.winRate, 0) + ', 保本 ' + fmt.pct(row.avg, 0) + ')'))
          : h('span', { class: 'muted' }, '–');
      } });
    return columns;
  }
  // list: 几天的回答; merge: 不分方向; repaint: 换了算哪些、排法以后重画整张卡片。看板没给(旧版)的返回 null
  function evBlock(list, merge, repaint) {
    var data = calc.levelEv(list, evView.scope, merge);
    if (!data.found) return null;
    var box = h('div', { class: 'level-ev' });
    var scope = ui.seg([
      { value: 'all', label: '全部买入' },
      { value: 'maker', label: '只算挂单成交的', title: '只算它挂着的单被人吃到的(挂单成交), 不算它主动吃单买的: 看它"挂的档位"' }
    ], evView.scope, function (value) { evView.scope = value; repaint(); }, '算哪些买入');
    box.appendChild(h('div', { class: 'ev-head' }, h('h3', null, '预期对实际'), scope));
    var t = data.total;
    if (!t.rounds) {
      box.appendChild(h('p', { class: 'note' }, evView.scope === 'maker' ? '这几轮里它没有挂着的买单被人吃到(买入都是它主动吃单的)。' : '这几轮里它没有买入。'));
      return box;
    }
    var verdict = calc.evVerdict(t);
    // 这几轮它自己的手续费、返佣(全部成交的, 含卖出): 上面的盈亏都没算进来, 写出来免得把手续费前的当成到手的
    var covered = list.map(function (reply) { return reply.levelsCovered; }).filter(Boolean);
    var fees = PB.sum(covered, function (sum) { return sum.fees; }), rebates = PB.sum(covered, function (sum) { return sum.rebates; });
    box.appendChild(h('dl', { class: 'ev-facts' },
      h('dt', null, '预期怎么算'),
      h('dd', null, calc.evBasis(t)),
      h('dt', null, '预期对实际'),
      h('dd', null, '预期 ', ui.pnl(t.ev), ', 实际 ', ui.pnl(t.pnl), ', 差 ', ui.pnl(t.diff), t.z != null ? ' (偏离 ' + calc.sigmaText(t.z) + ')' : ''),
      h('dt', null, '差在哪'),
      h('dd', null, '两边都成交 ' + fmt.int(t.both) + ' 轮(配成对的部分) ', ui.pnl(t.hedged),
        ' · 只成交一边(含两边不等时多出的) ' + fmt.int(t.one) + ' 轮, 那边赢 ' + fmt.int(t.won) + ' 轮(' + fmt.pct(t.winRate, 0) + ') ', ui.pnl(t.excess)),
      fees || rebates ? h('dt', null, '没算进来的') : null,
      fees || rebates ? h('dd', null, '这几轮全部成交的手续费 ' + fmt.usd(fees) + (rebates ? ', 返佣 ' + fmt.usd(rebates) : '')) : null,
      verdict ? h('dt', null, '怎么看') : null,
      verdict ? h('dd', { class: verdict.kind === 'low' ? 'loss' : verdict.kind === 'high' ? 'gain' : null }, verdict.text) : null));
    var rows = calc.sortBy(data.rows, EV_SORT[evView.sort] || EV_SORT.price, evView.dir, function (row) { return row.price; });
    box.appendChild(ui.table({
      columns: evColumns(merge), rows: rows, sort: { key: evView.sort, dir: evView.dir },
      onSort: function (key) {
        if (evView.sort === key) evView.dir = evView.dir === 'desc' ? 'asc' : 'desc';
        else { evView.sort = key; evView.dir = 'desc'; }
        repaint();
      }
    }));
    box.appendChild(h('p', { class: 'note' }, '一轮算一次。开盘前(买入的钱九成五以上在开盘前花的)谁也不知道往哪边走, 按五五开: 0.45 买的一份值 +5¢; 同一轮两边都买的配成对, 不管结果每对拿 1, 没有风险' +
      '(和 huice 的"预挂按价格档位"一样算)。开盘后买的按成交价算: 0.9 买的本来就该赢九成, 赢得比九成多才算好。只算买入的, 不含手续费和返佣; 卖出的见下面的明细。'));
    return box;
  }

  // 一句话: 哪些价位接的(买入的)赚、哪些亏, 各写盈亏(大的在前, 各列前几个; 手机上少列几个)
  var VERDICT_SHOWN = { wide: 6, narrow: 3 };
  function levelVerdict(buys, sells) {
    var shown = ui.narrowScreen() ? VERDICT_SHOWN.narrow : VERDICT_SHOWN.wide;
    var won = buys.filter(function (row) { return row.edge > 0; }).sort(function (a, b) { return b.edge - a.edge; });
    var lost = buys.filter(function (row) { return row.edge < 0; }).sort(function (a, b) { return a.edge - b.edge; });
    function list(items) {     // 价位和盈亏不拆到两行
      var parts = [];
      items.slice(0, shown).forEach(function (row, index) {
        if (index) parts.push('、');
        parts.push(h('span', { class: 'nowrap' }, calc.levelPrice(row.price) + ' ' + fmt.signed(row.edge)));
      });
      if (items.length > shown) parts.push(' 等 ' + items.length + ' 个');
      return parts;
    }
    return h('p', { class: 'level-verdict' },
      h('b', null, '接了赚钱的价位: '), won.length ? h('span', { class: 'gain' }, list(won)) : h('span', { class: 'muted' }, '没有'), h('span', { class: 'muted' }, ' · '),
      h('b', null, '接了亏钱的价位: '), lost.length ? h('span', { class: 'loss' }, list(lost)) : h('span', { class: 'muted' }, '没有'),
      sells.length ? h('span', { class: 'muted' }, ' · 卖出的 ' + sells.length + ' 个价位另算(见下表), 合计 ', ui.pnl(PB.sum(sells, function (row) { return row.edge; }))) : null);
  }
  // 按价位的盈亏分布: 每个价位一根(价从低到高), 赚的朝上、亏的朝下; 只算买入的(Up、Down 合在一起)
  function levelChart(buys) {
    var chart = h('div', { class: 'level-chart' });
    PB.charts.bars(chart, {
      label: '各价位接的(买入的)盈亏, 价从低到高', height: 210, yFormat: PB.charts.axisMoney, tone: 'sign', labelWidth: 38,
      items: buys.slice().sort(function (a, b) { return a.price - b.price; }).map(function (row) {
        return {
          label: calc.levelPrice(row.price), value: row.edge, cls: row.edge >= 0 ? 'fill-gain' : 'fill-loss',
          head: calc.levelPrice(row.price) + ' 接的(买入)',
          rows: [
            { label: '份数', value: fmt.usd(row.shares, 0) + (row.up && row.down ? '(Up ' + fmt.usd(row.up, 0) + ' · Down ' + fmt.usd(row.down, 0) + ')' : '') },
            { label: '花了', value: fmt.usd(row.usd) + ' USDT' },
            { label: '盈亏', value: fmt.signed(row.edge) + ' USDT', tone: ui.tone(row.edge) },
            { label: '押对的份额', value: fmt.pct(row.shares ? row.worth / row.shares : null, 0) },
            { label: '轮数', value: fmt.int(row.rounds) }
          ]
        };
      })
    });
    return chart;
  }
  function drawLevels(address, range) {
    var body = h('div', { class: 'levels-body' }, h('p', { class: 'note', role: 'status' }, '正在看看拉过多少…'));
    var card = ui.card('按成交价位的盈亏', (range.rolling ? '只算过去 ' + range.rolling + ' 小时里开始的轮次 · ' : '') + '它挂单、吃单分别接了哪些价格, 哪些价位赚、哪些亏', body);
    card.classList.add('levels-card');
    var addrKey = address.toLowerCase();
    // 近 24 小时跨着零点: 还是一天一天地问, 每一天只算、只拉落在这 24 小时里的轮次(和对手方页一样)
    var win = (range.rolling && range.rollingWindow) || null;
    var levelDates = range.rolling && range.rollingDates && range.rollingDates.length
      ? range.rollingDates
      : range.days.filter(function (day) { return !day.index || day.index.has(addrKey); }).map(function (day) { return day.date; });
    var replies = {}, pulling = false, tries = 0;
    function missing(reply) { return reply && !reply.failedRequest ? Math.max(0, (reply.rounds || 0) - (reply.levelsDone || 0)) : 0; }
    // peek: 只看缓存里有的(打开页面时); 不然去拉还没有的(点了"拉取"以后, 拉全了的日子不再问)
    function ask(peek) {
      if (!levelDates.length) return Promise.resolve();
      return PB.mapLimit(levelDates, 3, function (date) {
        if (!card.isConnected) return Promise.resolve();
        var known = replies[date];
        if (!peek && known && !known.failedRequest && !missing(known)) return Promise.resolve(known);
        return PB.source.versus(date, address, { levels: 'only', brief: true, peek: peek, window: win }).then(function (reply) { replies[date] = reply; }, function (error) {
          replies[date] = { failedRequest: true, error: (error && error.message) || String(error) };
        });
      });
    }
    function pull(resume) {
      if (!card.isConnected || (!resume && pulling)) return;
      pulling = true;
      paint();
      ask(false).then(function () {
        if (!card.isConnected) return;
        var waiting = levelDates.some(function (date) { return replies[date] && replies[date].pending > 0; });
        if (waiting && tries++ < LEVEL_TRIES) { paint(); setTimeout(function () { if (card.isConnected) pull(true); }, document.hidden ? 2000 : 500); return; }
        pulling = false;
        paint();
      });
    }
    function paint() {
      if (!card.isConnected) return;
      var list = levelDates.map(function (date) { return replies[date]; }).filter(Boolean);
      var rounds = PB.sum(list, function (reply) { return reply.rounds || 0; }), done = PB.sum(list, function (reply) { return reply.levelsDone || 0; });
      var left = PB.sum(list, missing), online = list.some(function (reply) { return reply.online; });
      var broken = list.filter(function (reply) { return reply.failedRequest; });
      var problem = list.map(function (reply) { return reply.error; }).filter(Boolean)[0];
      var rows = levelSorted(calc.mergeLevels(list.map(calc.levelRows), levelView.merge, list.map(calc.levelRounds)));
      var edges = PB.sum(rows, function (row) { return row.edge; });
      var pnl = PB.sum(list, function (reply) { return reply.levelsCovered ? reply.levelsCovered.pnl : 0; });
      PB.clear(body);
      // 进度: 按几轮算的、还差几轮; 能拉的给"拉取"
      var status = h('p', { class: 'note', role: 'status' });
      if (!rounds) status.textContent = broken.length ? '没读出来: ' + problem : '所选日期里它没有已结算的成交。';
      else {
        status.appendChild(document.createTextNode('按 ' + fmt.int(done) + ' / ' + fmt.int(rounds) + ' 轮算' + (left ? '; 还有 ' + fmt.int(left) + ' 轮没拉(要拉它在这几轮里的每一笔成交, 一轮一次请求)' : '') +
          (pulling ? ' · 正在拉…' : '') + (problem && left && !pulling ? ' · ' + problem : '') + (left && !online && !pulling ? ' · 看板没联网, 拉不了' : '')));
        if (left && online && !pulling) {
          var go = h('button', { class: 'btn small', type: 'button', title: '去拉它在这 ' + left + ' 轮里的每一笔成交(和对手方页同一份, 拉过的以后直接用)' }, '拉取这 ' + fmt.int(left) + ' 轮');
          go.addEventListener('click', function () { tries = 0; pull(); });
          status.appendChild(document.createTextNode(' '));
          status.appendChild(go);
        }
      }
      body.appendChild(status);
      if (!rows.length) {
        if (rounds && !left) body.appendChild(ui.empty('没有按价位的账', '这几轮的成交里认不出两个方向。'));
        else if (rounds) body.appendChild(ui.empty('还没有算出来的价位', '点上面的"拉取"; 对手方页、逐轮明细里看过对手方的轮次会直接算进来。'));
        return;
      }
      // 先给结论: 哪些价位接的赚、哪些亏, 再是一张按价位的盈亏分布图(只算买入的, Up、Down 合在一起)
      var merged = calc.mergeLevels(list.map(calc.levelRows), true, list.map(calc.levelRounds));
      var buys = merged.filter(function (row) { return row.buy; });
      if (buys.length) {
        body.appendChild(levelVerdict(buys, merged.filter(function (row) { return !row.buy; })));
        body.appendChild(levelChart(buys));
        body.appendChild(ui.legend([{ cls: 'bg-gain', label: '接了赚' }, { cls: 'bg-loss', label: '接了亏' }]));
      }
      var mode = ui.seg([{ value: 'merge', label: '不分方向' }, { value: 'split', label: '分 Up / Down' }], levelView.merge ? 'merge' : 'split', function (value) {
        levelView.merge = value === 'merge';
        paint();
      }, '方向分不分开');
      body.appendChild(h('div', { class: 'toolbar' }, mode, h('span', { class: 'spacer' }),
        h('span', { class: 'note' }, '价位是它成交的价格; 买入的盈亏 = 结算时值 − 花了多少')));
      // 预期对实际: 每个档位接的单比该有的好还是差(下面两张表都跟着上面分不分方向)
      var ev = evBlock(list, levelView.merge, function () { ui.keepFocus(body, paint); });
      if (ev) {
        body.appendChild(ev);
        body.appendChild(h('h3', { class: 'level-detail-head' }, '每个价位的明细(含卖出)'));
      }
      body.appendChild(levelTable(rows, levelView.merge, function (key) {
        if (levelView.sort === key) levelView.dir = levelView.dir === 'desc' ? 'asc' : 'desc';
        else { levelView.sort = key; levelView.dir = 'desc'; }
        ui.keepFocus(body, paint);
      }));
      // 对账: 各价位的输赢加起来, 和这几轮的净盈亏差的是手续费和返佣
      body.appendChild(h('p', { class: 'note' }, '各价位的输赢合计 ', ui.pnl(edges), ' · 这 ' + fmt.int(done) + ' 轮的净盈亏 ', ui.pnl(pnl),
        ' · 差的 ', ui.pnl(pnl - edges), ' 是手续费和返佣(有的手续费按份额收, 按结算时的价值算)。'));
      PB.charts.flush();
    }
    Promise.resolve().then(function () { if (card.isConnected) ask(true).then(paint); });
    return card;
  }

  // ---------- 各市场盈亏 ----------
  // 看板管着几个市场时: 这个地址所选日期(或者近 24 小时)在各个市场各赚亏多少(看板合起来算, 一个请求); 点市场名换到那个市场看它。
  // 在正在看的市场里没有成交时也放: 一眼看出它在别的市场有没有成交
  var MARKET_TRIES = 60;
  var marketReqCache = new Map();
  function severalMarkets() { return !PB.meta.snapshot && (PB.meta.markets || []).length > 1; }
  function fetchAddressOverall(address, end, days, hours) {
    var sig = (PB.currentRange && PB.currentRange.key) || '';
    var key = address.toLowerCase() + '|' + end + '|' + (hours ? hours + 'h' : days) + '|' + sig;
    var cached = marketReqCache.get(key), now = Date.now();
    if (cached && cached.promise) return cached.promise;
    if (cached && cached.reply && !cached.reply.pending && now - cached.at < 5000) return Promise.resolve(cached.reply);
    var entry = { at: now, reply: null, promise: null };
    entry.promise = PB.source.overall(end, days, address, hours).then(function (reply) {
      entry.promise = null;
      entry.at = Date.now();
      entry.reply = reply;
      return reply;
    }, function (error) {
      if (marketReqCache.get(key) === entry) marketReqCache.delete(key);
      throw error;
    });
    if (marketReqCache.size > 24) marketReqCache.clear();
    marketReqCache.set(key, entry);
    return entry.promise;
  }
  function drawMarkets(address, range) {
    var markets = PB.meta.markets || [];
    var end = range.dates[range.dates.length - 1];
    // 近 24 小时: 每个市场算哪几轮, 和那个市场自己的近 24H 榜一样。写"收盘"不写"开始": 一天一轮的市场, 过去 24 小时里收盘的那一轮是更早开始的
    var hours = range.rolling || 0;
    var subText = (hours ? '只算过去 ' + hours + ' 小时里收盘的轮次' : range.label()) + ' · 看板管的 ' + markets.length + ' 个市场';
    var body = h('div', { class: 'markets-body' }, h('p', { class: 'note', role: 'status' }, '正在看它在别的市场…'));
    var card = ui.card('各市场盈亏', subText, body);
    card.classList.add('markets-card');
    var tries = 0;
    function query() {
      if (hours) return '?span=' + hours + 'h';
      var parts = [];
      if (end !== PB.today()) parts.push('end=' + end);
      if (range.dates.length !== 1) parts.push('days=' + range.dates.length);
      return parts.length ? '?' + parts.join('&') : '';
    }
    function ask() {
      fetchAddressOverall(address, end, range.dates.length, hours).then(function (reply) {
        if (!card.isConnected) return;
        paint(reply);
        if (reply.pending && tries++ < MARKET_TRIES) {
          setTimeout(function retry() {
            if (!card.isConnected) return;
            if (document.hidden) { setTimeout(retry, 2000); return; }
            ask();
          }, 1000);
        }
      }, function (error) {
        if (card.isConnected) PB.clear(body).appendChild(h('p', { class: 'note' }, '没读出来: ' + error.message));
      });
    }
    function paint(reply) {
      var person = calc.overallRows(reply)[0], waiting = (reply.markets || []).filter(function (item) { return item.pending > 0; }).length;
      PB.clear(body);
      // 汇总页按自然日算, 没有近 24 小时: 从近 24H 点过去看到的是今天, 写明白
      var more = hours ? PB.link('/all/' + address, { class: 'btn small', title: '汇总页按自然日算, 没有近 ' + hours + ' 小时的' }, '在汇总页看今天')
        : PB.link('/all/' + address + query(), { class: 'btn small' }, '在汇总页看');
      if (!person) {
        body.appendChild(h('p', { class: 'note' }, (hours ? '过去 ' + hours + ' 小时' : '所选日期') + '它在这 ' + markets.length + ' 个市场都没有已结算的成交' + (waiting ? '(还有 ' + waiting + ' 个市场在整理…)' : '') + '。'));
        return;
      }
      var roiAll = calc.roiOf(person.pnl, person.invested);
      body.appendChild(h('p', { class: 'note markets-line' }, '合计 ', ui.pnl(person.pnl), roiAll == null ? '' : ' · ROI ' + fmt.signedPct(roiAll, 1),
        ' · 在 ' + person.markets.length + ' 个市场有成交 · 成交额 ' + fmt.usd(person.volume, 0) +
        (reply.rank ? ' · 全部 ' + fmt.int(reply.count) + ' 个地址里总盈亏排第 ' + fmt.int(reply.rank) + (reply.volumeRank ? '、成交额排第 ' + fmt.int(reply.volumeRank) : '') : '') +
        (waiting ? ' · 还有 ' + waiting + ' 个市场在整理…' : '') + ' ', more));
      // 跨市场活跃速览胶囊条: 1 秒看清它在哪些市场赚亏，点任意市场直接切换过去看该市场画像
      var strip = h('div', { class: 'markets-strip', role: 'list', 'aria-label': '各市场盈亏快捷切换' });
      person.markets.forEach(function (item) {
        var cur = item.series === PB.meta.series;
        var tone = item.pnl > 0 ? 'gain' : item.pnl < 0 ? 'loss' : 'muted';
        var pillContent = [
          h('span', { class: 'mp-name' }, item.label),
          h('span', { class: 'mp-pnl num ' + tone }, fmt.compact(item.pnl, true)),
          h('span', { class: 'mp-meta muted num' }, fmt.int(item.rounds) + '轮')
        ];
        if (cur) {
          pillContent.push(h('span', { class: 'mp-cur' }, '当前'));
          strip.appendChild(h('span', {
            class: 'market-pill is-cur ' + tone, role: 'listitem',
            title: item.label + '（正在查看）· 净盈亏 ' + fmt.signed(item.pnl) + ' USDT · ' + fmt.int(item.rounds) + ' 轮'
          }, pillContent));
        } else {
          strip.appendChild(h('a', {
            class: 'market-pill ' + tone, role: 'listitem',
            href: PB.marketHref(item.series, '/address/' + address + query()),
            title: '切换到 ' + item.label + ' 查看该地址明细 · 净盈亏 ' + fmt.signed(item.pnl) + ' USDT · ' + fmt.int(item.rounds) + ' 轮'
          }, pillContent));
        }
      });
      body.appendChild(strip);
      var top = Math.max.apply(null, person.markets.map(function (item) { return Math.abs(item.pnl); }).concat([1]));
      body.appendChild(ui.table({
        columns: [
          { key: 'market', title: '市场', align: 'left', cls: 'left', cell: function (item) {
            if (item.series === PB.meta.series) return h('span', null, item.label, ' ', h('span', { class: 'chip ok' }, '正在看'));
            return h('a', { class: 'link', href: PB.marketHref(item.series, '/address/' + address + query()), title: '换到' + item.label + '看它' }, item.label);
          } },
          { key: 'pnl', title: '盈亏', cell: function (item) {
            return h('span', { class: 'nowrap' }, ui.mini(Math.abs(item.pnl) / top, item.pnl >= 0 ? 'bg-gain' : 'bg-loss'), ' ', ui.pnl(item.pnl));
          } },
          { key: 'roi', title: 'ROI', tip: '这个市场的净盈亏 ÷ 投入(买入花掉的钱)', cell: function (item) { return ui.roi(item.pnl, { invested: item.invested }); } },
          { key: 'volume', title: '成交额', cell: function (item) { return fmt.usd(item.volume, 0); } },
          { key: 'rounds', title: '轮数', cell: function (item) { return fmt.int(item.rounds); } },
          { key: 'rate', title: '胜率', tip: '赚钱的轮次占它参与的轮次', cell: function (item) { return fmt.pct(item.rounds ? item.wins / item.rounds : null, 0); } }
        ],
        rows: person.markets
      }));
    }
    ask();
    return card;
  }

  // ---------- 账号与活跃 ----------
  // 首次交易: Predict 的接口不给注册日期, 用它在 Predict 上(所有市场)的第一笔成交当"注册了多久"的近似;
  // 看板服务没查过的当场去查(十几个很小的请求, 一般几秒), 查到的存着。正在查、同时查的太多时, 过一两秒再问
  var ACCOUNT_AGAIN = { pending: 2000, busy: 4000 };
  // 正在查 / 太忙时最多再问几次(一分多钟): 还没好就不转圈了, 说明一下, 让人自己点"再查一次"
  var ACCOUNT_TRIES = 30;
  var ACCOUNT_NOTES = {
    none: 'Predict 上查不到它的成交',
    offline: '离线运行(只读缓存), 查不了',
    snapshot: '离线快照里查不了, 请在看板里看'
  };
  // 手机上没有鼠标停留的提示: 这句直接写在格子里
  var ACCOUNT_BASIS = '按第一笔成交算, 不是注册日期';
  function accountTile(address, onAccount) {
    var value = h('div', { class: 'value num' }, '…'), note = h('div', { class: 'note' }, '正在查它在 Predict 上的第一笔成交…');
    var tile = h('div', { class: 'kpi account-tile', title: 'Predict 的接口不给注册日期, 这里是它在 Predict 上(所有市场)的第一笔成交' },
      h('div', { class: 'label' }, '首次交易'), value, note);
    var tries = 0, ticking = null;
    function stopTicking() { if (ticking) { window.clearInterval(ticking); ticking = null; } }
    // "再查一次": 看板服务说了还要等几秒的, 倒数完了才能点
    function againButton(wait) {
      var again = h('button', { type: 'button', class: 'link account-again' }, '再查一次');
      again.addEventListener('click', function () { tries = 0; show({ state: 'pending' }); ask(); });
      var left = Math.ceil(+wait || 0);
      function tick() {
        if (!again.isConnected && ticking) { stopTicking(); return; }
        again.disabled = left > 0;
        again.textContent = left > 0 ? left + ' 秒后可以再查' : '再查一次';
        if (left <= 0) stopTicking();
        left--;
      }
      if (left > 0) { tick(); ticking = window.setInterval(tick, 1000); }
      return again;
    }
    function show(answer) {
      var kind = (answer && answer.state) || 'failed';
      stopTicking();
      PB.clear(value);
      PB.clear(note);
      note.removeAttribute('title');
      if (kind === 'done') {
        var date = calc.localDate(answer.firstTrade), age = calc.daysBetween(date, PB.today());
        value.appendChild(document.createTextNode(date));
        note.appendChild(document.createTextNode((age > 0 ? '距今 ' + fmt.int(age) + ' 天' + (age >= 60 ? '(约 ' + fmt.num(age / 30.44, 1) + ' 个月)' : '') : '今天刚开始交易') +
          ' · ' + ACCOUNT_BASIS + (answer.rough ? ' · 以前查的, 可能晚了不到 1 小时, 下次打开会核实' : '')));
        tile.title = '它在 Predict 上(所有市场)的第一笔成交: ' + date + ' ' + fmt.clock(answer.firstTrade, PB.meta.utcOffset) + '(' + PB.meta.timezone +
          ')。Predict 的接口不给注册日期, 拿第一笔成交当"注册了多久"的近似';
        if (onAccount) onAccount({ state: 'done', firstDate: answer.rough ? null : date, rough: !!answer.rough });
      } else if (kind === 'slow') {
        value.appendChild(document.createTextNode('没查完'));
        note.appendChild(againButton(0));
        note.appendChild(document.createTextNode(' · 等了一分多钟还没查完(看板服务那边可能同时在查很多地址, 或者接口慢)'));
      } else if (ACCOUNT_AGAIN[kind]) {
        value.appendChild(document.createTextNode('…'));
        note.appendChild(document.createTextNode(kind === 'busy' ? '同时在查的地址多, 稍等…' : '正在查它在 Predict 上的第一笔成交…'));
      } else if (ACCOUNT_NOTES[kind]) {
        value.appendChild(document.createTextNode('–'));
        note.appendChild(document.createTextNode(ACCOUNT_NOTES[kind] + (kind === 'none' ? '(一天以后会再查)' : '')));
        if (onAccount) onAccount({ state: kind, firstDate: null, rough: false });
      } else {
        var reason = (answer && answer.error) || '查询失败';
        value.appendChild(document.createTextNode('没查到'));
        note.appendChild(againButton(answer && answer.retry));
        note.appendChild(document.createTextNode(' · ' + reason));
        note.title = reason;
      }
    }
    function ask() {
      PB.data.account(address).then(function (answer) {
        if (!tile.isConnected) return;     // 已经换到别的页面了
        var wait = answer && ACCOUNT_AGAIN[answer.state];
        if (wait && ++tries > ACCOUNT_TRIES) { show({ state: 'slow' }); return; }
        show(answer);
        if (wait) window.setTimeout(function () { if (tile.isConnected) ask(); }, document.hidden ? Math.max(wait, 4000) : wait);
      }, function (error) {
        if (tile.isConnected) show({ state: 'failed', error: error.message || String(error) });
      });
    }
    ask();
    return tile;
  }
  // 连着几个钟点: 21:00–24:00、23:00–02:00
  function windowSpan(slot) { return PB.pad(slot.from) + ':00–' + (slot.to === 0 ? '24' : PB.pad(slot.to)) + ':00'; }

  // 真实活跃天数(两个格子, 都不受顶部日期筛选"今天/近几天"的限制):
  // 1) Predict 全平台活跃天数(近 30 天 / 自首次交易起 / 可展开查近 90 天)
  // 2) 当前市场本地已缓存的全部天数里它有成交的天数
  var ACTIVITY_DEFAULT_DAYS = 30;
  var ACTIVITY_EXPAND_DAYS = 90;
  function activityHistoryTiles(address, view, span) {
    var platLabel = h('div', { class: 'label' }, '近 ' + ACTIVITY_DEFAULT_DAYS + ' 天活跃');
    var platValue = h('div', { class: 'value num' }, '…');
    var platNote = h('div', { class: 'note' }, '正在查 Predict 全平台活跃天数…');
    var platTile = h('div', { class: 'kpi account-tile', title: '它在 Predict 全平台(所有市场)最近一段时间的真实活跃天数, 不受顶部日期范围限制' },
      platLabel, platValue, platNote);

    var mktLabel = h('div', { class: 'label' }, PB.marketLabel() + ' 活跃');
    var mktValue = h('div', { class: 'value num' }, '…');
    var mktNote = h('div', { class: 'note' }, '正在统计本地已缓存的全部天数…');
    var mktTile = h('div', { class: 'kpi account-tile', title: '当前市场(' + PB.marketLabel() + ')本地已缓存的全部天数里, 它有成交的天数(不受顶部日期范围限制)' },
      mktLabel, mktValue, mktNote);

    var days = ACTIVITY_DEFAULT_DAYS, seq = 0, tries = 0, ticking = null, poll = null;
    var latest = null, firstDate = null, accountState = null;

    function stopTimers() {
      if (ticking) { window.clearInterval(ticking); ticking = null; }
      if (poll) { window.clearTimeout(poll); poll = null; }
    }
    function retryButton(wait) {
      var btn = h('button', { type: 'button', class: 'link account-again' }, '再查一次');
      btn.addEventListener('click', function () { load(days, true); });
      var left = Math.ceil(+wait || 0);
      function tick() {
        if (!btn.isConnected && ticking) { window.clearInterval(ticking); ticking = null; return; }
        btn.disabled = left > 0;
        btn.textContent = left > 0 ? left + ' 秒后可以再查' : '再查一次';
        if (left <= 0 && ticking) { window.clearInterval(ticking); ticking = null; }
        left--;
      }
      if (left > 0) { tick(); ticking = window.setInterval(tick, 1000); }
      return btn;
    }
    function spanButton(target, text) {
      var btn = h('button', { type: 'button', class: 'link account-again' }, text);
      btn.addEventListener('click', function () { load(target, false); });
      return btn;
    }

    function paintPlatform(answer) {
      if (ticking) { window.clearInterval(ticking); ticking = null; }
      PB.clear(platValue);
      PB.clear(platNote);
      platNote.removeAttribute('title');
      var platform = answer && answer.platform;
      var info = calc.platformActivity(platform, firstDate, (answer && answer.today) || PB.today());
      var kind = info.state;
      var exactAllTime = !!(info.allTime && info.firstDate);
      platLabel.textContent = kind === 'done' && exactAllTime ? '累计活跃天数' : '近 ' + info.days + ' 天活跃';
      if (kind === 'done') {
        platValue.appendChild(document.createTextNode(fmt.int(info.active) + ' / ' + fmt.int(info.covered) + ' 天'));
        var parts = [exactAllTime ? 'Predict 全平台(自 ' + PB.dates.short(info.since) + ' 首笔起)' : 'Predict 全平台'];
        if (!info.active) parts.push('这 ' + info.covered + ' 天没有成交');
        else {
          parts.push('活跃率 ' + fmt.pct(info.rate, 0));
          if (!exactAllTime && info.days >= 30 && info.days < 90) parts.push('近 7 天 ' + info.recent7 + '/' + info.recent7Base + ' 天');
          else if (!exactAllTime && info.days >= 90) parts.push('近 30 天 ' + info.recent30 + '/30 天');
          if (info.streak > 1) parts.push('最长连着 ' + info.streak + ' 天');
        }
        platNote.appendChild(document.createTextNode(parts.join(' · ')));
        if (info.canExpand && accountState !== 'none') {
          platNote.appendChild(document.createTextNode(' · '));
          platNote.appendChild(spanButton(ACTIVITY_EXPAND_DAYS, '查近 ' + ACTIVITY_EXPAND_DAYS + ' 天'));
        } else if (info.days > ACTIVITY_DEFAULT_DAYS) {
          platNote.appendChild(document.createTextNode(' · '));
          platNote.appendChild(spanButton(ACTIVITY_DEFAULT_DAYS, '切回 ' + ACTIVITY_DEFAULT_DAYS + ' 天'));
        }
        platTile.title = '它在 Predict 全平台(所有市场) ' + info.since + ' ~ ' + info.until + ' 共 ' + info.covered + ' 天里, 有 ' + info.active + ' 天发生过成交(' + PB.meta.timezone + ')' +
          (info.last ? ', 最近成交日 ' + info.last : '') + '。不受顶部日期筛选限制。';
      } else if (kind === 'slow') {
        platValue.appendChild(document.createTextNode(info.covered > 0 ? fmt.int(info.active) + ' / ' + fmt.int(info.covered) + ' 天' : '没查完'));
        platNote.appendChild(retryButton(0));
        platNote.appendChild(document.createTextNode(' · 等了一分多钟还没查完'));
      } else if (ACCOUNT_AGAIN[kind]) {
        platValue.appendChild(document.createTextNode(info.covered > 0 ? fmt.int(info.active) + ' / ' + fmt.int(info.covered) + ' 天' : '…'));
        platNote.appendChild(document.createTextNode(kind === 'busy' ? '同时在查的地址多, 稍等…' : '正在查 Predict 全平台近 ' + info.days + ' 天活跃天数…'));
      } else if (kind === 'snapshot') {
        platValue.appendChild(document.createTextNode('–'));
        platNote.appendChild(document.createTextNode('离线快照里查不了 Predict 全平台, 请在看板里看'));
      } else if (kind === 'offline') {
        if (info.covered > 0) {
          platValue.appendChild(document.createTextNode(fmt.int(info.active) + ' / ' + fmt.int(info.covered) + ' 天'));
          platNote.appendChild(document.createTextNode('离线读缓存(已核对 ' + info.covered + ' / ' + info.total + ' 天 · 活跃率 ' + fmt.pct(info.rate, 0) + ')'));
        } else {
          platValue.appendChild(document.createTextNode('–'));
          platNote.appendChild(document.createTextNode('离线运行(只读缓存), 查不了 Predict 全平台'));
        }
      } else {
        var reason = info.error || '查询失败';
        platValue.appendChild(document.createTextNode(info.covered > 0 ? fmt.int(info.active) + ' / ' + fmt.int(info.covered) + ' 天' : '没查到'));
        platNote.appendChild(retryButton(info.retry));
        platNote.appendChild(document.createTextNode(' · ' + (info.covered > 0 ? '已核对 ' + info.covered + '/' + info.total + ' 天 · ' : '') + reason));
        platNote.title = reason;
      }
    }

    function paintLocal(answer, timedOut) {
      PB.clear(mktValue);
      PB.clear(mktNote);
      var loc = calc.localActivity(answer && answer.local);
      if (!loc) {
        // 退回所选区间(如老版服务端或请求报错), 明确标明只算所选天数
        mktValue.appendChild(document.createTextNode(view.covered ? fmt.int(view.active) + ' / ' + fmt.int(view.covered) + ' 天' : '–'));
        mktNote.appendChild(document.createTextNode(view.covered ? '仅统计所选 ' + span + ' 天(活跃率 ' + fmt.pct(view.active / view.covered, 0) + ')' : '所选日期还没有数据'));
        if (answer && answer.local === null && PB.meta.online && !PB.meta.snapshot) {
          var retryLocal = h('button', { type: 'button', class: 'link account-again' }, '重试');
          retryLocal.addEventListener('click', function () { load(days, true); });
          mktNote.appendChild(document.createTextNode(' · '));
          mktNote.appendChild(retryLocal);
        }
        return;
      }
      if (!loc.covered) {
        mktValue.appendChild(document.createTextNode(loc.pending > 0 && !timedOut ? '…' : '–'));
        mktNote.appendChild(document.createTextNode(loc.pending > 0
          ? (timedOut ? '整理超时(仍有 ' + loc.pending + ' 天未统计完)' : '正在统计本地已缓存的 ' + loc.pending + ' 天…')
          : '本地还没有 ' + PB.marketLabel() + ' 的已结算缓存'));
        if (timedOut && loc.pending > 0) {
          var retryHead = h('button', { type: 'button', class: 'link account-again' }, '重试');
          retryHead.addEventListener('click', function () { load(days, true); });
          mktNote.appendChild(document.createTextNode(' · '));
          mktNote.appendChild(retryHead);
        }
        return;
      }
      mktValue.appendChild(document.createTextNode(fmt.int(loc.active) + ' / ' + fmt.int(loc.covered) + ' 天'));
      if (loc.covered === 1 && !loc.pending) {
        mktNote.appendChild(document.createTextNode((PB.meta.snapshot ? '快照仅含 1 天(' : '本地仅缓存 1 天(') + PB.dates.short(loc.from) + '), 补拉历史日期后自动累计'));
      } else {
        var parts = [(PB.meta.snapshot ? '快照内 ' : '本地缓存 ') + PB.dates.short(loc.from) + ' ~ ' + PB.dates.short(loc.to)];
        parts.push('活跃率 ' + fmt.pct(loc.rate, 0));
        if (loc.streak > 1) parts.push('最长连着 ' + loc.streak + ' 天');
        if (loc.pending > 0) parts.push(timedOut ? '另有 ' + loc.pending + ' 天整理超时' : '另有 ' + loc.pending + ' 天整理中…');
        else if (span > 1 && view.covered > 0 && view.covered !== loc.covered) parts.push('所选 ' + span + ' 天里 ' + view.active + '/' + view.covered + ' 天');
        mktNote.appendChild(document.createTextNode(parts.join(' · ')));
        if (timedOut && loc.pending > 0) {
          var retryPart = h('button', { type: 'button', class: 'link account-again' }, '重试');
          retryPart.addEventListener('click', function () { load(days, true); });
          mktNote.appendChild(document.createTextNode(' · '));
          mktNote.appendChild(retryPart);
        }
      }
      mktTile.title = PB.marketLabel() + (PB.meta.snapshot ? ' 快照内共 ' : ' 本地已缓存全部 ') + loc.covered + ' 天(' + loc.from + ' ~ ' + loc.to + ')里有 ' + loc.active + ' 天有成交' +
        (loc.first ? ', 最早 ' + loc.first + '、最近 ' + loc.last : '') + '。不受顶部所选日期限制。';
    }

    function load(targetDays, force) {
      stopTimers();
      days = targetDays;
      tries = 0;
      var run = ++seq;
      platLabel.textContent = '近 ' + days + ' 天活跃';
      PB.clear(platValue).appendChild(document.createTextNode('…'));
      PB.clear(platNote).appendChild(document.createTextNode('正在查 Predict 全平台近 ' + days + ' 天活跃天数…'));
      function ask(isForce) {
        PB.data.activity(address, days, isForce).then(function (answer) {
          if (!platTile.isConnected || run !== seq) return;
          latest = answer;
          var platState = answer && answer.platform && answer.platform.state;
          var waitPlat = ACCOUNT_AGAIN[platState];
          var waitLocal = answer && answer.local && answer.local.pending > 0 ? 1000 : 0;
          var wait = waitPlat || waitLocal;
          if (wait && ++tries > ACCOUNT_TRIES) {
            paintLocal(answer, waitLocal > 0);
            if (waitPlat) paintPlatform(Object.assign({}, answer, { platform: Object.assign({}, answer.platform, { state: 'slow' }) }));
            else paintPlatform(answer);
            return;
          }
          paintLocal(answer, false);
          paintPlatform(answer);
          if (wait) poll = window.setTimeout(function () { if (platTile.isConnected && run === seq) ask(false); }, document.hidden ? Math.max(wait, 4000) : wait);
        }, function (error) {
          if (!platTile.isConnected || run !== seq) return;
          var msg = (error && error.message) || String(error);
          latest = { platform: { state: 'failed', days: days, error: msg }, local: null };
          paintPlatform(latest);
          paintLocal(latest, false);
        });
      }
      ask(force);
    }

    load(ACTIVITY_DEFAULT_DAYS, false);
    return {
      tiles: [platTile, mktTile],
      onAccount: function (info) {
        if (!info) return;
        accountState = info.state || accountState;
        firstDate = info.firstDate || null;
        if (latest && platTile.isConnected) paintPlatform(latest);
      }
    };
  }

  function hoursTile(view, span, range, rounds) {
    var busy = view.busiest == null ? null : view.days[view.busiest], weekly = span >= 7;
    var label = range.rolling ? '近 ' + range.rolling + 'H 最活跃时段'
      : span === 1 ? (range.dates[0] === PB.today() ? '今日最活跃时段' : '当天最活跃时段') : '最活跃的时段';
    var scope = range.rolling ? '滚动近 ' + range.rolling + 'H'
      : span === 1 ? (range.dates[0] === PB.today() ? '今日所选' : '所选当天') : '所选 ' + span + ' 天';
    var note = !rounds ? '快照里没带逐轮明细' : !view.window ? scope + '没有成交' :
      scope + (weekly && busy ? ' · 最活跃 ' + busy.name + '(均 ' + fmt.num(busy.mean, busy.mean < 10 ? 1 : 0) + ' 轮)' : '') +
      (view.activeHours >= 22 ? ' · 几乎全天(' + view.activeHours + ' 个钟点)' : ' · 占 ' + fmt.pct(view.window.share, 0) + ' 轮次(' + view.activeHours + ' 个钟点)');
    return ui.kpi(label, view.window ? windowSpan(view.window) : '–', note, {
      cls: 'account-tile',
      title: '按所选日期里 ' + PB.marketLabel() + ' 每一轮开始的时刻(' + PB.meta.timezone + ')统计: 连着 ' + calc.WINDOW + ' 个钟点里轮次最多的一段'
    });
  }
  // 按星期几一行(周一在上): 来了几天、几轮、平均每天几轮(带比例条)、成交额、净盈亏、胜率; 最活跃的那一天标出来
  function weekdayTable(view) {
    var top = Math.max.apply(null, view.days.map(function (sum) { return sum.mean || 0; }));
    function has(sum) { return sum.covered > 0; }
    var columns = [
      { key: 'day', title: '星期', align: 'left', cls: 'left', cell: function (sum) {
        return h('span', null, sum.name, sum.day === view.busiest ? h('span', { class: 'chip top-day' }, '最活跃') : null);
      } },
      { key: 'active', title: '来了几天', tip: '它有成交的天数 / 所选日期里这个星期几有数据的天数',
        cell: function (sum) { return has(sum) ? sum.active + ' / ' + sum.covered : '–'; } },
      { key: 'rounds', title: '轮数', cell: function (sum) { return has(sum) ? fmt.int(sum.rounds) : '–'; } },
      { key: 'mean', title: '平均每天', tip: '平均每个这一天(有数据的, 来没来都算)几轮', cell: function (sum) {
        if (!has(sum)) return '–';
        return h('span', { class: 'mean-cell' }, ui.mini(top > 0 ? sum.mean / top : 0, 'bg-vol'), fmt.num(sum.mean, sum.mean > 0 && sum.mean < 10 ? 1 : 0) + ' 轮');
      } },
      { key: 'volume', title: '成交额', cell: function (sum) { return sum.active ? fmt.usd(sum.volume) : '–'; } },
      { key: 'pnl', title: '净盈亏', cell: function (sum) { return sum.active ? ui.pnl(sum.pnl) : '–'; } },
      { key: 'rate', title: '胜率', tip: '赚了的轮数 ÷ 轮数', cell: function (sum) { return sum.rounds ? fmt.pct(sum.wins / sum.rounds, 0) : '–'; } }
    ];
    return ui.table({ columns: columns, rows: view.days, rowClass: function (sum) { return has(sum) ? '' : 'muted'; } });
  }
  // 星期几 × 钟点(周一在上): 颜色越深轮次越多, 右边是这个星期几的轮数。点一格: 下面的明细只看那个星期几的那个小时
  function weekdayHeat(view, onCell) {
    var scale = { low: 1, high: view.peak };
    return ui.hourGrid({
      label: '星期几 × 钟点的轮数, 颜色越深越多', current: state.hour, onCell: onCell,
      rows: view.days.map(function (sum) {
        var count = view.cells[sum.day].reduce(function (total, cell) { return total + (cell ? cell.rounds : 0); }, 0);
        return {
          head: sum.name, key: sum.day, marked: state.hour != null && state.hourDay === sum.day,
          headTitle: sum.name + ' · 来了 ' + sum.active + ' / ' + sum.covered + ' 天',
          total: count ? fmt.int(count) : '–', totalTitle: count ? fmt.int(count) + ' 轮' : '这个星期几没有成交'
        };
      }),
      cell: function (row, hour) {
        var cell = view.cells[row.key][hour], sum = view.days[row.key];
        return {
          cls: 'l' + (cell ? calc.heatLevel(cell.rounds, scale) : 0),
          label: cell ? cell.rounds + ' 轮, 净盈亏 ' + fmt.signed(cell.pnl) : '没有成交',
          hint: function () {
            var rows = cell ? [
              { label: '轮数', value: fmt.int(cell.rounds) + ' 轮' },
              { label: '有成交的天数', value: cell.days + ' / ' + sum.covered + ' 个' + sum.name },
              { label: '净盈亏', value: fmt.signed(cell.pnl) + ' USDT', tone: ui.tone(cell.pnl) },
              { label: '成交额', value: fmt.usd(cell.volume) }
            ] : [{ label: '这个钟点', value: '没有成交' }];
            return { head: sum.name + ' ' + hourSpan(hour), rows: rows };
          }
        };
      }
    });
  }
  function weekdayLegend(view) {
    var steps = [1, 2, 3, 4, 5].map(function (level) { return h('i', { class: 'hm-cell l' + level }); });
    return h('div', { class: 'legend hm-legend', 'aria-hidden': 'true' },
      h('span', { class: 'ramp' }, '少', steps, '多(最多的一格 ' + fmt.int(view.peak) + ' 轮)'),
      h('span', null, h('i', { class: 'hm-cell l0' }), '没有成交'),
      h('span', null, '点一格: 下面的明细只看那个星期几的那个小时'));
  }
  // 整张卡片。rounds: 逐轮明细(快照里没带时是 null); onCell(day, hour): 点了星期几 × 钟点的一格。
  // 返回 { card, show() }: 只看的钟点变了, show() 重画下半部分(焦点留在原来那个按钮上); 上面 4 个指标格不重画
  function drawActivity(address, range, rounds, onCell) {
    var view = calc.activity(address.toLowerCase(), range.days, rounds);
    var span = range.dates.length, weekly = span >= 7, detail = h('div');
    var sub = '首次交易与全平台活跃按 Predict 全部市场算; 本市场活跃按本地全部缓存算(' + PB.meta.timezone + ')' +
      (weekly && view.cells && view.window ? ' · 点格子, 下面的明细只看那个星期几的那个小时' : '');
    var history = activityHistoryTiles(address, view, span);
    var tiles = [accountTile(address, history.onAccount)].concat(history.tiles, [hoursTile(view, span, range, rounds)]);
    var card = ui.card('账号与活跃', sub, h('div', { class: 'kpis' }, tiles), detail);
    var FOCUSABLE = 'button, summary, [tabindex]';
    function show() {
      var active = document.activeElement, spot = active && detail.contains(active) ? Array.prototype.indexOf.call(detail.querySelectorAll(FOCUSABLE), active) : -1;
      PB.clear(detail);
      if (!weekly) {
        var wider = PB.meta.snapshot ? null : h('button', { type: 'button', class: 'btn small' }, '看近 30 天');
        if (wider) wider.addEventListener('click', function () { PB.setSpan({ days: 30 }); });
        detail.appendChild(h('div', { class: 'trend-facts activity-facts' }, h('span', null, '要看它星期几最活跃和星期 × 钟点分布, 日期范围选 7 天以上'), wider));
      } else if (view.active) {
        var facts = h('div', { class: 'trend-facts activity-facts' },
          h('span', null, '所选 ' + span + ' 天(' + PB.marketLabel() + ')活跃 ', h('b', null, view.active + ' / ' + view.covered + ' 天'),
            ' · 区间内最早 ', h('b', null, PB.dates.short(view.first)), ' · 最近 ', h('b', null, PB.dates.short(view.last))));
        if (view.quiet.length) facts.appendChild(h('span', null, '一次都没来: ', h('b', null, view.quiet.map(function (day) { return calc.WEEKDAYS[day]; }).join('、'))));
        detail.appendChild(facts);
        detail.appendChild(weekdayTable(view));
        if (view.cells && view.window) {
          detail.appendChild(weekdayHeat(view, onCell));
          detail.appendChild(weekdayLegend(view));
        }
      }
      var again = spot >= 0 ? detail.querySelectorAll(FOCUSABLE)[spot] : null;
      if (again) again.focus({ preventScroll: true });
    }
    show();
    return { card: card, show: show };
  }

  // ---------- 交易类型 ----------
  // 十类怎么分(rule)、是什么意思(text); 名字和先后在 PB.calc(排行榜也用)。text 里说的都是判断时已经对上了的事; 怎么判断见 PB.calc.style
  function pct0(value) { return fmt.pct(value, 0); }
  var KIND_ORDER = calc.STYLE_KINDS;
  var KINDS = {
    pre: {
      rule: function (S) { return '买入额里开盘前成交的 ≥ ' + pct0(S.pre) + ', 而且一笔主动吃单都没有(全是挂单成交)'; },
      text: function (m) {
        return '买入额里 ' + pct0(m.early) + ' 是开盘前成交的, 而且全是开盘前挂好的单被人吃到, 一笔主动吃单都没有: 只接开盘前的单, 开盘以后基本不再买。'
          + '开盘前还看不出这一轮会涨还是跌, 它的均买价 ' + (m.avg == null ? '–' : fmt.price(m.avg)) + ', 赚亏主要看挂的价格够不够便宜。';
      } },
    maker: {
      rule: function (S) { return '挂单占比 ≥ ' + pct0(S.maker) + ', 而且两边都有成交的轮次 ≥ ' + pct0(S.both); },
      text: function () { return '挂单为主, 多数轮次 Up、Down 两边都有成交: 在两边挂单等别人来吃, 赚买卖差价和挂单返佣, 不是在押方向。照着它买没有意义。'; } },
    sniper: {
      rule: function (S) { return '最后两段的买入 ≥ ' + pct0(S.late) + ', 而且均买价 ≥ ' + fmt.price(S.high, 2); },
      text: function () { return '买入多在最后两段、均价很高: 临近收盘才买已经领先的一边。押对的多, 每次赚得少; 被反转一次, 要亏掉很多次的利润。'; } },
    limit: {
      rule: function (S) { return '挂单占比 ≥ ' + pct0(S.maker) + ', 但两边都有成交的轮次不到 ' + pct0(S.both); },
      text: function () { return '挂单为主, 但基本只押一边: 用挂单等更好的价格押方向, 不是做市。'; } },
    arb: {
      rule: function (S) { return '两边都有成交的轮次 ≥ ' + pct0(S.both) + ', 两边都买的轮次里过半两边均价合计不到 ' + fmt.price(S.pair, 2); },
      text: function (m, S) {
        return '同一轮里两边都买, 其中 ' + pct0(m.pair) + ' 的轮次两边均价加起来不到 ' + fmt.price(S.pair, 2) + ': 两边份数一样的那部分, 不管涨跌都能兑回 1, 是在锁利润。';
      } },
    hedge: {
      rule: function (S) { return '两边都有成交的轮次 ≥ ' + pct0(S.both) + ', 两边均价合计不到 ' + fmt.price(S.pair, 2) + ' 的轮次没有过半'; },
      text: function (m, S) {
        return (m.pairs ? '同一轮里两边都买, 但两边均价加起来不到 ' + fmt.price(S.pair, 2) + ' 的只有 ' + pct0(m.pair) + ' 的轮次, 没有过半' : '同一轮里两边都有成交')
          + ': 不是稳赚的套利, 更像对冲, 或者中途改了主意。';
      } },
    flip: {
      rule: function (S) { return '中途卖出过的轮次 ≥ ' + pct0(S.sold) + ', 而且卖出额 ≥ 买入额的 ' + pct0(S.resell); },
      text: function () { return '常在结算前把买到的卖掉: 做一轮里的价格波动, 不拿到结算。'; } },
    bot: {
      rule: function (S) { return '至少 ' + S.botRounds + ' 轮, 参与 ≥ ' + pct0(S.busy) + ' 的轮次, 或者 ≥ ' + pct0(S.allDay) + ' 的小时里有成交'; },
      text: function () { return '一直在下单(参与的轮次多, 或者几乎每个小时都有成交), 押一边: 多半是程序在押方向。准不准看方向胜率。'; } },
    whale: {
      rule: function (S) { return '每轮买入 ≥ ' + S.big + ' USDT'; },
      text: function (m) { return '每轮买入 ' + fmt.usd(m.stake, 0) + ' USDT, 押一边: 押方向的大户。'; } },
    retail: {
      rule: function () { return '上面几类都对不上'; },
      text: function () { return '上面几类都对不上: 押一边、不追尾盘、不常倒手, 看不出一直在下单, 金额也不大 —— 普通的个人玩家。'; } }
  };
  // 依据表里, 哪几行决定了它是这一类(行的第一条检查)
  var DECIDING = { pre: ['pre', 'pure'], maker: ['maker', 'both'], sniper: ['late'], limit: ['maker', 'both'], arb: ['both', 'pair'], hedge: ['both', 'pair'],
    flip: ['sold'], bot: ['busy'], whale: ['big'], retail: [] };
  // 离门槛很近的那条检查, 说成"挂单占比 57%, 门槛 60%"
  var EDGES = {
    pre: function (m, S) { return '开盘前的买入 ' + fmt.pct(m.early) + ', 门槛 ' + pct0(S.pre); },
    pure: function (m) {
      return '主动吃单 ' + fmt.usd(m.taker) + ' USDT(' + fmt.part(m.takerShare) + (m.takerRounds != null ? ', ' + fmt.int(m.takerRounds) + ' 轮里有' : '') + '), 盘前预挂要一笔都没有';
    },
    maker: function (m, S) { return '挂单占比 ' + fmt.pct(m.maker) + ', 门槛 ' + pct0(S.maker); },
    both: function (m, S) { return '两边都有成交的轮次 ' + fmt.pct(m.both) + ', 门槛 ' + pct0(S.both); },
    late: function (m, S) { return '最后两段的买入 ' + fmt.pct(m.late) + ', 门槛 ' + pct0(S.late); },
    high: function (m, S) { return '均买价 ' + fmt.price(m.avg) + ', 门槛 ' + fmt.price(S.high, 2); },
    pair: function (m, S) { return '两边均价合计不到 ' + fmt.price(S.pair, 2) + ' 的轮次 ' + fmt.pct(m.pair) + ', 门槛过半'; },
    sold: function (m, S) { return '中途卖出过的轮次 ' + fmt.pct(m.sold) + ', 门槛 ' + pct0(S.sold); },
    resell: function (m, S) { return '卖出 ÷ 买入 ' + fmt.pct(m.resell) + ', 门槛 ' + pct0(S.resell); },
    busy: function (m, S) { return '参与的轮次 ' + fmt.pct(m.part) + ', 门槛 ' + pct0(S.busy); },
    allDay: function (m, S) { return '有成交的小时 ' + fmt.pct(m.allDay) + ', 门槛 ' + pct0(S.allDay); },
    big: function (m, S) { return '每轮买入 ' + fmt.usd(m.stake) + ' USDT, 门槛 ' + S.big; }
  };

  // 依据表的每一行: 看什么、它的数、怎么算。keys 是这一行对应的检查; all: 几条都够才算对上(不写是有一条够就算); only: 那条检查够了才列出来
  function styleRows(m, S) {
    var resell = m.resell === Infinity ? '只卖没买' : fmt.pct(m.resell);
    return [
      { keys: ['pre', 'pure'], all: true, label: '开盘前的买入 · 主动吃单', value: fmt.pct(m.early) + ' · ' + (m.taker ? fmt.usd(m.taker) + ' USDT' : '没有'),
        rule: '开盘前 ≥ ' + pct0(S.pre) + ', 而且一笔主动吃单都没有, 算盘前预挂(只挂单、只接开盘前的单)' },
      { keys: ['maker'], label: '挂单 · 主动吃单', value: fmt.part(m.maker) + ' · ' + fmt.part(m.takerShare), rule: '挂单 ≥ ' + pct0(S.maker) + ' 算挂单为主' },
      { keys: ['both'], label: '两边都有成交的轮次', value: fmt.pct(m.both), rule: '≥ ' + pct0(S.both) + ' 算两边都做' },
      { keys: ['late', 'high'], all: true, label: '最后两段的买入 · 均买价', value: fmt.pct(m.late) + ' · ' + fmt.price(m.avg),
        rule: '≥ ' + pct0(S.late) + ', 而且均价 ≥ ' + fmt.price(S.high, 2) + ', 算尾盘扫货' },
      { keys: ['pair'], only: 'both', label: '两边均价合计不到 ' + fmt.price(S.pair, 2) + ' 的轮次', value: m.pairs ? fmt.pct(m.pair) + '(' + m.pairLow + ' / ' + m.pairs + ' 轮)' : '–',
        rule: '两边都买的轮次里过半算在锁利润' },
      { keys: ['sold', 'resell'], all: true, label: '中途卖出过的轮次 · 卖出 ÷ 买入', value: fmt.pct(m.sold) + ' · ' + resell,
        rule: '都 ≥ ' + pct0(S.sold) + ' 算短线倒手' },
      { keys: ['busy', 'allDay'], label: '参与的轮次 · 有成交的小时', value: fmt.pct(m.part) + ' · ' + m.hours + ' / ' + m.openHours,
        rule: '至少 ' + S.botRounds + ' 轮, 参与 ≥ ' + pct0(S.busy) + ' 或者 ≥ ' + pct0(S.allDay) + ' 的小时有成交, 算一直在下单' },
      { keys: ['big'], label: '每轮买入', value: fmt.usd(m.stake) + ' USDT', rule: '≥ ' + S.big + ' USDT 算大资金' }
    ];
  }

  function styleTags(address, m, verdict) {
    var tags = [];
    if (verdict.tags.indexOf('allDay') >= 0) {
      tags.push(h('span', { class: 'chip', title: '参与了 ' + pct0(m.part) + ' 的轮次, ' + m.openHours + ' 个小时里有 ' + m.hours + ' 个有成交: 多半是程序在跑' }, '全天在线'));
    }
    if (verdict.tags.indexOf('big') >= 0) tags.push(h('span', { class: 'chip', title: '每轮买入 ' + fmt.usd(m.stake) + ' USDT' }, '大资金'));
    if (verdict.tags.indexOf('early') >= 0) tags.push(h('span', { class: 'chip', title: '买入额里 ' + pct0(m.early) + ' 是开盘前买的' }, '开盘前下单'));
    if (PB.flagOf(address) === 1) tags.push(h('span', { class: 'chip', title: '这个账户在 Predict 开通了程序化下单' }, 'API 用户'));
    return tags;
  }

  // 它像哪类交易者: 结论、像到什么程度、标签, 离门槛近的话也可能是哪一类, 以及每一条依据
  // "交易类型"卡片的判断依据表默认收着(一共八九行, 以前一直展开着, 把指标和曲线挤出第一屏); 点开了就记着, 页面重画时照旧开着
  var styleOpen = false;
  function drawStyle(address, row, range) {
    var S = calc.STYLE, judged = range.styleOf(row), m = judged.m, verdict = judged.verdict, kind = KINDS[verdict.kind], name = calc.STYLE_NAMES[verdict.kind];
    var level = verdict.level === 'strong' ? '很像' : verdict.level === 'fair' ? '比较像' : '只有 ' + m.rounds + ' 轮, 仅供参考';
    var levelTip = verdict.level === 'strong' ? '轮数够, 每一条都离门槛有段距离'
      : verdict.level === 'fair' ? (verdict.also.length ? '有的数离门槛很近, 换一天可能就是另一类' : '不到 ' + S.enough + ' 轮, 多看几天更准')
      : '不到 ' + S.few + ' 轮, 只能粗看';
    var also = verdict.also.length ? h('p', { class: 'note style-also' }, '离门槛很近, 也可能是: ',
      verdict.also.map(function (item, position) {
        return [position ? '; ' : '', h('b', null, calc.STYLE_NAMES[item.kind]),
          '(' + item.checks.map(function (key) { return EDGES[key](m, S); }).join(', ') + ')'];
      })) : null;
    var deciding = DECIDING[verdict.kind];
    var rows = styleRows(m, S).filter(function (item) { return !item.only || verdict.checks[item.only].pass; });
    // 决定这一类的那几条里对上了的: 收起来的表外面也看得到
    var keys = rows.filter(function (item) {
      if (deciding.indexOf(item.keys[0]) < 0) return false;
      var states = item.keys.map(function (key) { return verdict.checks[key]; });
      return item.all ? states.every(function (state) { return state.pass; }) : states.some(function (state) { return state.pass; });
    });
    var table = h('table', { class: 'tbl' },
      h('thead', null, h('tr', null, h('th', { class: 'left' }, '看什么'), h('th', null, '它的数'), h('th', { class: 'left' }, '怎么算'))),
      h('tbody', null, rows.map(function (item) {
        var states = item.keys.map(function (key) { return verdict.checks[key]; });
        var hit = item.all ? states.every(function (state) { return state.pass; }) : states.some(function (state) { return state.pass; });
        var near = states.some(function (state) { return state.near; });
        return h('tr', { class: (hit ? 'hit' : '') + (deciding.indexOf(item.keys[0]) >= 0 ? ' decide' : '') },
          h('td', { class: 'left' }, h('span', { class: 'mark', 'aria-hidden': 'true' }, hit ? '✓' : '·'), item.label,
            h('span', { class: 'sr-only' }, hit ? '(对上了)' : '(没对上)'),
            near ? h('span', { class: 'tag near', title: '离门槛很近, 换一天可能就到另一边了' }, '接近门槛') : null),
          h('td', { class: 'num' }, item.value),
          h('td', { class: 'left rule' }, item.rule));
      })));
    var sub = '按 ' + fmt.int(m.rounds) + ' 轮的成交推断' + (m.days > 1 ? ', 它有成交的 ' + m.days + ' 天' : '');
    var checks = h('details', { class: 'help style-details' }, h('summary', null, '查看全部 ' + rows.length + ' 项判断依据'),
      h('div', { class: 'table-wrap style-checks' }, table));
    checks.open = styleOpen;
    checks.addEventListener('toggle', function () { styleOpen = checks.open; });
    return ui.card('交易类型', sub,
      h('div', { class: 'style-head' },
        h('span', { class: 'style-name' }, name),
        h('span', { class: 'style-level ' + verdict.level, title: levelTip }, level),
        styleTags(address, m, verdict)),
      h('p', { class: 'style-text' }, kind.text(m, S)),
      keys.length ? h('p', { class: 'style-keys' }, h('span', { class: 'muted' }, '对上的关键几条: '),
        keys.map(function (item) { return h('span', { class: 'key' }, item.label + ' ', h('b', null, item.value)); })) : null,
      also,
      checks,
      h('div', { class: 'style-foot' },
        ui.help('十类是怎么分的(从上往下, 第一条对上的就是)', KIND_ORDER.map(function (key) { return [calc.STYLE_NAMES[key], KINDS[key].rule(S)]; })),
        h('p', { class: 'note' }, '按成交行为推断, 不是平台标的身份。门槛是照着真实数据里各类地址的分布定的; 轮数越多越准, 看多天的更稳。')));
  }

  // ---------- 逐轮表 ----------
  function roundColumns(range) {
    function price(amount, shares) { return shares > 0 ? h('small', { class: 'muted' }, ' @' + fmt.price(amount / shares, 3)) : null; }
    function bought(amount, shares) { return amount ? h('span', null, fmt.usd(amount), price(amount, shares)) : h('span', { class: 'muted' }, '–'); }
    return [
      { key: 'start', title: '时间', align: 'left', cls: 'left num', sort: true, value: function (i) { return i.start; }, cell: function (i) {
        return PB.link('/round/' + i.start, { class: 'link' }, range.multi || range.rolling ? fmt.dateTime(i.start, i.offset) : fmt.clock(i.start, i.offset));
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
    ].concat(PB.meta.snapshot ? [] : [{
      // 点整行是打开这一轮; 这个按钮看这一轮它和谁成交、对每个对手是赢是输(离线快照里没有对手方数据, 不给)
      key: 'peers', title: '', align: 'left', cls: 'left nowrap', cell: function (i) {
        var button = h('button', { class: 'btn small', type: 'button', title: '看这一轮它和谁成交、对每个对手是赢是输' }, '对手方');
        button.addEventListener('click', function () { openRoundPeers(state.address, i, range); });
        return button;
      }
    }]);
  }

  // ---------- 这一轮的对手方 ----------
  // 逐轮明细里点"对手方": 这一轮它和每个对手成交了多少、是赢是输(按结算价算, 不含手续费和返佣), 赢得多的在前。
  // 第一次查要把这一轮它自己的成交拉下来(一般几秒钟), 拉好的存在看板里, 以后直接读; 弹窗关了就不再往下问
  var ROUND_PEER_TRIES = 40;
  var roundPart = 'peers';       // 一轮的对手方弹窗里看的是"按对手""按价位""流向图"还是"时间线"(记着, 下一轮打开还是它)
  function openRoundPeers(address, item, range) {
    var interval = PB.meta.interval || 300, offset = item.offset;
    var when = (range.multi || range.rolling ? item.date + ' ' : '') + fmt.clock(item.start, offset) + '–' + fmt.clock(item.start + interval, offset);
    var holder = h('div', { class: 'round-peers' }, h('p', { class: 'note', role: 'status' }, '正在读取这一轮的对手…'));
    var copy = h('button', { class: 'btn', type: 'button', disabled: true, title: '把这一轮全部对手的地址复制下来(和表格现在的顺序一样), 一行一个' }, '复制对手地址');
    var day = PB.link('/versus/' + address + '?end=' + item.date + '&days=1', { class: 'btn', title: '它这一天和每个对手的往来' }, '看这一天的全部对手方');
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    close.addEventListener('click', ui.closeModal);
    var peers = [];
    copy.addEventListener('click', function () {
      if (peers.length) PB.copy(peers.join('\n'), '已复制这一轮 ' + fmt.int(peers.length) + ' 个对手的地址, 一行一个');
    });
    ui.modal('这一轮的对手方', h('div', null,
      h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } },
        ui.address(address, { star: false }), h('span', { class: 'muted' }, when), h('span', null, '结果 ', ui.side(item.win, item.win == null ? '未结算' : null)),
        h('span', null, '它这一轮净盈亏 ', ui.pnl(item.pnl)),
        PB.link('/round/' + item.start, { class: 'link', title: '这一轮全部地址的盈亏' }, '打开这一轮 →')),
      holder), [copy, day, close], 'table');
    var tries = 0;
    function ask() {
      if (!holder.isConnected) return;
      PB.source.versusRound(item.start, address).then(function (reply) {
        if (!holder.isConnected) return;
        if (reply.pending > 0 && tries++ < ROUND_PEER_TRIES) {
          PB.clear(holder).appendChild(h('p', { class: 'note', role: 'status' }, '正在拉这一轮它自己的成交(第一次查要几秒钟)…'));
          setTimeout(ask, 700);
          return;
        }
        paint(reply);
      }, function (error) {
        if (holder.isConnected) PB.clear(holder).appendChild(h('p', { class: 'note loss' }, '没能读出来: ' + ((error && error.message) || error)));
      });
    }
    function paint(reply) {
      var at = {};
      (reply.fields || []).forEach(function (name, index) { at[name] = index; });
      var rows = (reply.rows || []).map(function (line) {
        var taker = line[at.taker_usd], maker = line[at.maker_usd];
        return { address: line[at.address], fills: line[at.fills], taker: taker, maker: maker, usd: taker + maker, buy: line[at.buy_usd], sell: taker + maker - line[at.buy_usd],
          shares: line[at.shares], edge: line[at.edge], first: line[at.t_first], last: line[at.t_last], self: line[at.address].toLowerCase() === address.toLowerCase() };
      });
      PB.clear(holder);
      if (!rows.length) {
        var why = !reply.rounds ? '它这一轮没有成交记录, 或者这一轮还没结算。'
          : reply.error ? '这一轮它的成交暂时拉不下来: ' + reply.error
            : reply.online === false ? '看板没有联网(离线运行), 以前也没查过这一轮, 查不了。' : '这一轮它的成交还没拉下来, 过一会儿再点一次。';
        holder.appendChild(ui.empty('没有这一轮的对手', why));
        return;
      }
      var others = rows.filter(function (row) { return !row.self; }).length;
      copy.disabled = !others;
      PB.data.wantNames(rows.map(function (row) { return row.address; }));
      var won = rows.filter(function (row) { return !row.self && row.edge > 0; }).length, lost = rows.filter(function (row) { return !row.self && row.edge < 0; }).length;
      var edges = PB.sum(rows, function (row) { return row.edge; });
      holder.appendChild(h('p', { class: 'note' }, fmt.int(others) + ' 个对手: 它赢了 ' + won + ' 个、输给 ' + lost + ' 个 · 对各个对手的输赢合计 ', ui.pnl(edges),
        '(按结算价算, 不含手续费和返佣; 再扣掉手续费、加上返佣, 就是这一轮的净盈亏 ', ui.pnl(item.pnl), ')'));
      if (reply.mismatch > 0) holder.appendChild(h('p', { class: 'note loss' }, '拉回来的成交和排行榜里这一轮的记录对不上(多半是后来又有成交补进来了), 下面的数仅供参考。'));
      // 按对手 / 按价位换着看: 按价位是它这一轮在哪几个价位买卖了多少、拿到结算的输赢(加起来和对各个对手的输赢合计一样)
      var levels = calc.mergeLevels([calc.levelRows(reply)], false), levelBox = h('div', { class: 'round-levels' });
      if (levels.length) {
        levelBox.appendChild(h('p', { class: 'note' }, '它这一轮在 ' + levels.length + ' 个价位上成交; 各价位的输赢合计 ', ui.pnl(PB.sum(levels, function (row) { return row.edge; })),
          '(和上面对各个对手的输赢合计一样, 不含手续费和返佣)。'));
        levelBox.appendChild(levelTable(levels, false, null));
      } else {
        levelBox.appendChild(h('p', { class: 'note' }, reply.online === false ? '看板没联网, 以前拉的对手方数据里没有按价位的账。' : '这一轮按价位的账还没拉下来, 过一会儿再点一次。'));
      }
      // "开盘前"的成交也是这一轮的: 这一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了
      if (rows.some(function (row) { return row.first < 0; })) {
        holder.appendChild(h('p', { class: 'note' }, '成交时间按这一轮开盘(' + fmt.clock(item.start, offset) + ')算; 写着"开盘前"的, 是这一轮的市场开盘以前就成交了的(早早挂着的单被吃了), 也算在这一轮里。'));
      }
      // 默认按份额从多到少; 点表头换一列排, 再点一次倒过来
      var sort = { key: 'shares', dir: 'desc' }, tableBox = h('div');
      // 流向图、时间线: 第一次切过去才画
      var flowBox = h('div', { class: 'round-flow' }), flowView = null, lineBox = h('div', { class: 'round-timeline' }), lineView = null;
      function showPart() {
        tableBox.classList.toggle('hidden', roundPart !== 'peers');
        levelBox.classList.toggle('hidden', roundPart !== 'levels');
        flowBox.classList.toggle('hidden', roundPart !== 'flow');
        lineBox.classList.toggle('hidden', roundPart !== 'timeline');
        if (roundPart === 'flow' && !flowView) {
          flowView = roundFlow(address, item, range, reply);
          flowBox.appendChild(flowView.root);
        }
        if (roundPart === 'timeline' && !lineView) {
          lineView = PB.flow.timeline({ rows: calc.flowRoundRows(reply), focus: address, start: item.start, interval: PB.meta.interval || 300,
            clock: function (seconds) { return fmt.clockSeconds(seconds, range.offsetFor(seconds)); } });
          lineBox.appendChild(lineView.root);
        }
      }
      holder.appendChild(h('div', { class: 'toolbar round-part' }, ui.seg([{ value: 'peers', label: '按对手' }, { value: 'levels', label: '按价位' },
        { value: 'flow', label: '流向图', title: '它和对手之间钱往哪边走、什么时候成交的; 点对手旁边的 + 再展开它这一轮的对手方' },
        { value: 'timeline', label: '时间线', title: '每个对手一行, 从开盘前到收盘, 看谁先谁后和它成交' }], roundPart, function (value) {
        roundPart = value;
        showPart();
      }, '按对手、按价位、流向图还是时间线')));
      holder.appendChild(tableBox);
      holder.appendChild(levelBox);
      holder.appendChild(flowBox);
      holder.appendChild(lineBox);
      showPart();
      function clock(seconds) { return fmt.clockSeconds(item.start + seconds, offset); }
      function drawTable() {
        var sorted = calc.sortPeers(rows, sort.key, sort.dir);
        peers = sorted.filter(function (row) { return !row.self; }).map(function (row) { return row.address; });
        PB.clear(tableBox).appendChild(ui.table({
          columns: [
            { key: 'address', title: '对手', align: 'left', cls: 'left', cell: function (row) {
              return h('span', { class: 'addr-row' }, ui.address(row.address, { star: false }), row.self ? h('span', { class: 'chip', title: '吃到了自己挂的单' }, '自成交') : null);
            } },
            { key: 'kind', title: '类型', align: 'left', cls: 'left', cell: function (row) {
              var line = range.row(row.address), coming = range.brief && !range.whole;
              return line ? ui.kindTag(range, line) : h('span', { class: 'muted', title: coming ? '正在取全部地址, 到了就补上' : '所选日期的排行榜里没有它, 判断不了' }, coming ? '…' : '–');
            } },
            { key: 'shares', title: '份额', sort: true, tip: '它和这个对手在这一轮成交了多少份(每份结算时值 1 USDT 或 0)', cell: function (row) { return fmt.usd(row.shares, 0); } },
            { key: 'edge', title: '它的输赢', sort: true, tip: '按结算价算, 它和这个对手在这一轮的成交赚了还是亏了(不含手续费和返佣); 对方的输赢正好相反', cell: function (row) { return ui.pnl(row.edge); } },
            { key: 'usd', title: '成交额', sort: true, cell: function (row) { return fmt.usd(row.usd); } },
            { key: 'fills', title: '笔数', sort: true, cell: function (row) { return fmt.int(row.fills); } },
            { key: 'taker', title: '它吃单占比', sort: true, tip: '它主动去吃对方挂的单的那部分(其余是对方来吃它挂的单)', cell: function (row) { return fmt.pct(row.usd ? row.taker / row.usd : null, 0); } },
            { key: 'buy', title: '它买入', sort: true, cell: function (row) { return row.buy ? fmt.usd(row.buy) : h('span', { class: 'muted' }, '–'); } },
            { key: 'sell', title: '它卖出', sort: true, cell: function (row) { return row.sell ? fmt.usd(row.sell) : h('span', { class: 'muted' }, '–'); } },
            { key: 'time', title: '成交时间', sort: true, align: 'left', cls: 'left nowrap', tip: '它俩第一笔到最后一笔成交, 距这一轮开盘多久(鼠标停上去看几点几分几秒)', cell: function (row) {
              return h('span', { title: fmt.openSpan(row.first, row.last, clock) }, fmt.openSpan(row.first, row.last, fmt.offset));
            } }
          ],
          rows: sorted,
          sort: sort,
          onSort: function (key) { sort = calc.nextPeerSort(sort, key); drawTable(); }
        }));
      }
      drawTable();
      // 对手像哪类交易者, 要从全部地址里查: 手上只有前几百名时去取整份, 到了补上
      if (range.brief && !range.whole) PB.data.wholeOf(range).then(function () {
        if (!tableBox.isConnected) return;
        drawTable();
        if (flowView) flowView.refresh();
      }, function () { /* 没取到就先不写类型 */ });
    }
    ask();
  }

  // 这一轮的资金流向图: 它在中间, 付钱给它的在左、收它钱的在右; 点对手旁边的 + 拉那个对手这一轮的对手方(往外多一层)
  function roundFlow(address, item, range, reply) {
    var offset = item.offset;
    function clock(seconds) { return fmt.clockSeconds(seconds, range.offsetFor(seconds)); }
    return PB.flow.create({
      focus: address,
      rows: calc.flowRoundRows(reply),
      zone: PB.flow.zone(item.start),
      when: function (first, last) {
        if (first == null || last == null || first === last) return clock(first == null ? last : first);
        return clock(first) + '–' + clock(last);
      },
      kindOf: function (other) { var row = range.row(other); return row ? calc.STYLE_NAMES[range.styleOf(row).verdict.kind] : null; },
      expand: function (other, progress) { return roundPeersOf(item.start, other, progress); },
      title: '资金流向图(' + item.date + ' ' + fmt.clock(item.start, offset) + ' 那一轮)',
      file: 'predict-flow-' + PB.fileTag() + address.slice(0, 10) + '-' + item.date + '-' + fmt.clock(item.start, offset).replace(':', '')
    });
  }
  // 某个地址这一轮的对手方, 换成流向图的行: 看板第一次查要拉几秒(过一会儿再问); 拉不了的算失败
  function roundPeersOf(start, address, progress) {
    var tries = 0;
    return new Promise(function (resolve, reject) {
      function ask() {
        PB.source.versusRound(start, address).then(function (reply) {
          if (reply.pending > 0 && tries++ < ROUND_PEER_TRIES) {
            progress('正在拉它这一轮的成交…');
            setTimeout(ask, 700);
            return;
          }
          if (!(reply.rows && reply.rows.length) && reply.rounds && (reply.error || reply.online === false || reply.pending > 0)) {
            reject(new Error(reply.error || (reply.online === false ? '看板没有联网, 以前也没查过它这一轮' : '还没拉下来, 过一会儿再试')));
            return;
          }
          resolve(calc.flowRoundRows(reply));
        }, reject);
      }
      ask();
    });
  }

  // 只看某个钟点(上面"每小时盈亏"里点的): 那个钟点开始的轮次; hourDate 不是 null 时只看那一天的, hourDay 不是 null 时只看那个星期几的
  function inHour(item) {
    if (state.hour == null) return true;
    if (state.hourDate && item.date !== state.hourDate) return false;
    if (state.hourDay != null && calc.weekdayIndex(item.date) !== state.hourDay) return false;
    return calc.hourOf(item.start, item.offset) === state.hour;
  }
  // 明细表上有没有筛(只看某个钟点, 或者只看盈利 / 亏损 / 净买哪边)
  function filtering() { return state.hour != null || state.filter !== 'all'; }
  // 明细表现在筛出来、排好序的全部轮次(不分页): 表格和"导出筛选结果"用的是同一份
  function pickRounds(range, rounds, columns) {
    columns = columns || roundColumns(range);
    var rows = rounds.filter(function (item) {
      if (!inHour(item)) return false;
      if (state.filter === 'win') return item.pnl > 0;
      if (state.filter === 'lose') return item.pnl < 0;
      if (state.filter === 'up') return item.side === 0;
      if (state.filter === 'down') return item.side === 1;
      if (state.filter === 'tie') return item.win === 2;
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
    return rows;
  }
  function drawRounds(holder, range, rounds) {
    var columns = roundColumns(range), rows = pickRounds(range, rounds, columns);
    var from = (Math.min(state.page, Math.max(1, Math.ceil(rows.length / state.size))) - 1) * state.size;
    PB.clear(holder);
    if (!rows.length) { holder.appendChild(ui.empty('没有符合条件的轮次')); return rows; }
    holder.appendChild(ui.table({
      columns: columns, rows: rows.slice(from, from + state.size), sort: { key: state.sort, dir: state.dir }, stickyHead: true,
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

  // 文件名写上整段日期; 只是筛出来的一部分的话末尾加 -filtered
  function exportName(address, range, filtered) {
    var spanTag = range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '');
    return 'predict-address-' + PB.fileTag() + address.slice(0, 10) + '-' + spanTag +
      (filtered ? '-filtered' : '') + '.csv';
  }
  var FILTER_NAMES = { win: '只看盈利的轮次', lose: '只看亏损的轮次', up: '只看净买 Up 的', down: '只看净买 Down 的', tie: '只看平局的轮次' };
  // missing: 这几天的逐轮明细没读出来(见 missingDays), 文件里写明、文件名标 -partial
  function exportRounds(address, range, rounds, filtered, missing) {
    var usd = function (value) { return (value / PB.MICRO).toFixed(6); };
    var side = function (value) { return value === 0 ? 'Up' : value === 1 ? 'Down' : value === 2 ? '平局' : ''; };
    var picked = [];
    if (filtered && state.filter !== 'all') picked.push(FILTER_NAMES[state.filter] || state.filter);
    if (filtered && state.hour != null) {
      picked.push('只看' + (state.hourDate ? ' ' + state.hourDate + ' 的' : state.hourDay != null ? '每个' + calc.WEEKDAYS[state.hourDay] + '的' : '每天的') + ' ' + hourSpan(state.hour));
    }
    missing = missing || [];
    var info = PB.rangeNotes(range, [
      ['地址', address],
      missing.length ? ['逐轮明细没读出来的日子(不在这份数里)', missing.map(function (item) { return item.date + '(' + item.error + ')'; }).join('; ')] : null,
      picked.length ? ['筛选', picked.join('; ') + '(顺序和页面上的表一样)'] : null,
      ['轮数', rounds.length + ' 轮']
    ]);
    PB.csv(PB.partialName(exportName(address, range, filtered), info.partial || missing.length > 0),
      ['日期', '开始时间', '结果', '净方向', '押对', '净盈亏', '买入Up金额', '买入Up份额', '卖出Up金额', '买入Down金额', '买入Down份额', '卖出Down金额',
        '手续费', '返佣', '挂单成交额', '笔数', '首笔距开盘秒', '末笔距开盘秒'],
      rounds.map(function (i) {
        return [i.date, fmt.clock(i.start, i.offset), side(i.win), side(i.side), i.correct == null ? '' : (i.correct ? '对' : '错'), usd(i.pnl),
          usd(i.buyA), usd(i.buySharesA), usd(i.sellA), usd(i.buyB), usd(i.buySharesB), usd(i.sellB), usd(i.fees), usd(i.rebates), usd(i.makerVolume),
          i.fills, i.first, i.last];
      }), info.notes);
  }

  // 明细等多久(毫秒)还没到就先画上面那部分
  var DETAIL_WAIT = 400;
  // 有几天的逐轮明细没读出来: 哪几天、为什么; "重试"只重新要明细, 到了整页补上
  function missingDays(failed, retry) {
    var again = h('button', { class: 'btn small', type: 'button' }, '重试');
    again.addEventListener('click', function () {
      again.disabled = true;
      again.textContent = '正在重试…';
      retry().catch(function (error) {
        PB.toast('还是没读出来: ' + ((error && error.message) || String(error)), 'bad');
        if (again.isConnected) { again.disabled = false; again.textContent = '重试'; }
      });
    });
    var dates = failed.map(function (item) { return PB.dates.short(item.date); }).join('、');
    return h('div', { class: 'card' }, h('p', { class: 'note card-body loss', role: 'status' },
      '有 ' + failed.length + ' 天的逐轮明细没读出来(' + dates + ': ' + failed[0].error + '), 下面的曲线、每小时盈亏和明细不含这几天 ', again));
  }

  var headSlot = null;          // 地址页顶栏容器: 改备注名、观察备注、查到昵称/API 标记时只局部重画页头, 不冲掉下面正在拉的价位卡片
  PB.views.address = {
    title: '地址详情',
    usesRange: true,
    usesRolling: true,
    repaint: function () {
      if (!headSlot || !headSlot.node.isConnected) return false;
      ui.keepFocus(headSlot.node, function () {
        PB.clear(headSlot.node).appendChild(drawHead(headSlot.address, headSlot.range));
      });
      return true;
    },
    load: function (ctx) {
      return PB.data.spanBrief(ctx, PB.isAddress(ctx.arg) ? ctx.arg : null).then(function (range) {
        if (!PB.isAddress(ctx.arg)) return { range: range, address: null };
        PB.data.wantNames([ctx.arg]);
        var data = { range: range, address: ctx.arg, detail: null };
        if (!range.row(ctx.arg)) return data;            // 所选日期里没有它的成交: 用不着明细
        data.asking = PB.data.addressRange(ctx.arg, range).then(function (detail) { data.detail = detail; });
        // 明细一般很快就到(看板有现成的), 就等它一起画(后退回来还能滚回原处); 慢的话不等:
        // 先画排行榜那一行就能算出来的(总盈亏、类型、指标), 明细到了再补上
        return Promise.race([data.asking, new Promise(function (resolve) { setTimeout(resolve, DETAIL_WAIT); })]).then(function () { return data; });
      });
    },
    draw: function (root, data, ctx) {
      var range = data.range;
      PB.currentRange = range;
      headSlot = null;
      if (!data.address) {
        root.appendChild(h('div', { class: 'card' }, ui.empty('这不是一个地址', '地址应当是 0x 开头、后面 40 位十六进制字符。', PB.link('/board', { class: 'btn' }, '回排行榜'))));
        return;
      }
      var row = range.row(data.address), address = row ? row[0] : data.address;
      if (state.address !== address.toLowerCase()) state = fresh(address.toLowerCase(), state.size);
      if (state.dates !== range.dates.join(',')) Object.assign(state, { dates: range.dates.join(','), hour: null, hourDate: null, hourDay: null, hourScope: 'all', page: 1 });
      if (state.rolling !== (range.rolling || 0)) Object.assign(state, { rolling: range.rolling || 0, hour: null, hourDate: null, hourDay: null, hourScope: 'all', page: 1 });
      var box = h('div', { class: 'stack' });
      var headWrap = h('div', null, drawHead(address, range));
      headSlot = { node: headWrap, address: address, range: range };
      root.appendChild(headWrap);
      root.appendChild(box);
      if (!row) {
        box.appendChild(drawAnomalyBanner(address));
        box.appendChild(h('div', { class: 'card' }, ui.empty(range.label() + ' 没有它的成交',
          range.rows.length ? '这个地址在' + PB.marketLabel() + '所选日期里没有已结算的成交。把日期范围放宽(比如近 7 天)再看看' +
            (severalMarkets() ? ', 或者看下面它在别的市场的。' : '。') : '所选日期还没有已结算的数据。')));
        if (severalMarkets()) box.appendChild(drawMarkets(address, range));
        box.appendChild(drawActivity(address, range, null, function () {}).card);     // 它在 Predict 上的第一笔成交照样查得到
        return;
      }
      box.appendChild(drawHero(address, range, row));
      box.appendChild(drawAnomalyBanner(address));
      if (severalMarkets()) box.appendChild(drawMarkets(address, range));
      // 页内定位条: 类型 · 质量 · 活跃 · 曲线 · 每小时 · 价位 · 画像 · 逐轮明细(整页有四五屏高, 一点直达); 画完才知道有哪几块
      var jumps = h('div'), targets = {};
      box.appendChild(jumps);
      function placeJumps() {
        PB.clear(jumps).appendChild(ui.jumpBar('跳到这一页的', [
          { label: '类型', target: targets.style }, { label: '质量', target: targets.quality }, { label: '活跃', target: targets.activity }, { label: '曲线', target: targets.curve },
          { label: '每小时', target: targets.hourly }, { label: '价位', target: targets.levels }, { label: '画像', target: targets.profile }, { label: '逐轮明细', target: targets.rounds }
        ], { class: 'jump-bar page-jumps' }));
      }
      var kpisSlot = h('div'), qualitySlot = h('div'), detailSlot = h('div', { class: 'stack' });
      box.appendChild(targets.style = drawStyle(address, row, range));      // 按排行榜那一行判断, 没有逐轮明细(快照里没带)也能看
      box.appendChild(kpisSlot);
      box.appendChild(qualitySlot);
      box.appendChild(detailSlot);

      function paintDetail(detail) {
        var box = detailSlot;
        var rounds = detail && detail.available ? detail.rounds : null;
        var prof = rounds && rounds.length ? profile(rounds, PB.meta.interval) : null;
        PB.clear(kpisSlot).appendChild(drawKpis(range, row, prof));
        PB.clear(qualitySlot);
        targets.quality = targets.activity = targets.curve = targets.hourly = targets.levels = targets.profile = targets.rounds = null;
        if (prof) qualitySlot.appendChild(targets.quality = drawQualityCard(range, row, prof, rounds, detail && detail.failed));
        PB.clear(box);
        if (!detail) {
          // 明细还在路上: 先把上面这些给人看, 到了局部补上(不销毁上面的「各市场盈亏」也不重发请求)
          box.appendChild(h('div', { class: 'card' }, h('p', { class: 'note card-body', role: 'status' },
            '正在读每一轮的明细…(读到了就补上累计盈亏、每小时盈亏、账号与活跃和逐轮明细)')));
          placeJumps();
          return;
        }
        // 有几天的明细没读出来: 只是那几天缺着, 写明是哪几天, "重试"只重新要明细
        if (detail.failed && detail.failed.length) box.appendChild(missingDays(detail.failed, function () {
          return PB.data.addressRange(data.address, range).then(function (again) { data.detail = again; if (detailSlot.isConnected) paintDetail(again); });
        }));
        var activity = drawActivity(address, range, rounds, pickSlot);
        box.appendChild(targets.activity = activity.card);
        if (!prof) {
          box.appendChild(h('div', { class: 'card' }, ui.noDetail()));
          placeJumps();
          return;
        }
        box.appendChild(targets.curve = drawCurve(range, prof, rounds));
        var hourly = drawHourly(range, rounds, pickHour, pickCell);
        box.appendChild(targets.hourly = hourly.card);
        // 离线快照里没有逐笔成交, 不放
      if (!PB.meta.snapshot) box.appendChild(targets.levels = drawLevels(address, range));
        drawProfile(row, prof, rounds, address, range).forEach(function (node, index) {
          box.appendChild(node);
          if (!index) targets.profile = node;
        });

        var holder = h('div'), title = h('h2', { style: { 'font-size': '14px' } }, '每一轮的明细');
        // 表头一行: 标题、几轮(只看某个钟点时写明是哪个小时、哪一天的, 给一个"看全部")、筛选、导出。
        // 换筛选只重画会变的那几块, 筛选按钮(和上面的焦点)原样留着
        var info = h('span', { class: 'bits' }), exports = h('span', { class: 'bits' });
        var tieCount = rounds.filter(function (item) { return item.win === 2; }).length;
        var filter = ui.seg([
          { value: 'all', label: '全部' }, { value: 'win', label: '盈利' }, { value: 'lose', label: '亏损' },
          { value: 'up', label: '净买 Up' }, { value: 'down', label: '净买 Down' },
          { value: 'tie', label: tieCount ? '平局(' + fmt.int(tieCount) + ')' : '平局', title: '只看收盘价与开盘价相同的平局轮次' }
        ],
          state.filter, function (value) {
            state.filter = value;
            state.page = 1;
            drawTableHead();
            drawRounds(holder, range, rounds.slice());
          }, '筛选轮次');
        var tableHead = h('div', { class: 'toolbar' }, title, info, filter, h('span', { class: 'spacer' }), exports);
        var tableCard = h('section', { class: 'card flush' }, tableHead, holder);
        function drawTableHead() {
          PB.clear(info);
          if (state.hour == null) info.appendChild(h('span', { class: 'muted' }, '共 ' + fmt.int(rounds.length) + ' 轮'));
          else {
            var count = rounds.filter(inHour).length;
            var all = h('button', { class: 'btn small', type: 'button' }, '看全部 ' + fmt.int(rounds.length) + ' 轮');
            all.addEventListener('click', function () {
              pickHour(state.hour, false, state.hourDate, state.hourDay);
              title.setAttribute('tabindex', '-1');
              title.focus({ preventScroll: true });
            });
            var where = state.hourDate ? PB.dates.short(state.hourDate) + ' ' : state.hourDay != null ? '每个' + calc.WEEKDAYS[state.hourDay] + ' ' : '';
            info.appendChild(h('span', { class: 'chip hour-pick' }, '只看 ' + where + hourSpan(state.hour) + ' · ' + fmt.int(count) + ' 轮'));
            info.appendChild(all);
          }
          // 导出: 没筛就是全部; 筛了的话导出的是表里现在这些(按表的排序, 不分页), 另给一个"导出全部"
          PB.clear(exports);
          var picked = filtering() ? pickRounds(range, rounds) : null;
          var main = h('button', { class: 'btn', type: 'button', title: picked ? '导出表里现在筛出来的轮次(所有页), 顺序和表格一样' : '导出所选日期里的每一轮' },
            picked ? '导出筛选结果(' + fmt.int(picked.length) + ' 轮)' : '导出 CSV');
          main.disabled = !!picked && !picked.length;
          main.addEventListener('click', function () {
            picked = filtering() ? pickRounds(range, rounds) : null;
            if (picked) exportRounds(address, range, picked, true, detail.failed);
            else exportRounds(address, range, rounds, false, detail.failed);
          });
          exports.appendChild(main);
          if (picked) {
            var whole = h('button', { class: 'btn ghost', type: 'button', title: '不管筛选, 导出所选日期里的每一轮' }, '导出全部');
            whole.addEventListener('click', function () { exportRounds(address, range, rounds, false, detail.failed); });
            exports.appendChild(whole);
          }
        }
        // 只看某个钟点(date: 只看那一天的; day: 只看那个星期几的; 再点一次同一个是看全部, only 是一定只看它):
        // 上面的卡片、表头、表跟着变; 表在屏幕下面看不到的话, 滚过去
        function pickHour(hour, only, date, day) {
          date = date || null;
          day = day == null ? null : day;
          if (state.hour === hour && state.hourDate === date && state.hourDay === day && !only) { state.hour = null; state.hourDate = null; state.hourDay = null; }
          else { state.hour = hour; state.hourDate = date; state.hourDay = day; }
          state.page = 1;
          hourly.show();
          activity.show();
          drawTableHead();
          drawRounds(holder, range, rounds.slice());
          if (state.hour != null && tableCard.getBoundingClientRect().top > window.innerHeight - 80) {
            var still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
            tableCard.scrollIntoView({ block: 'start', behavior: still ? 'auto' : 'smooth' });
          }
        }
        function pickCell(date, hour) { pickHour(hour, false, date); }
        function pickSlot(day, hour) { pickHour(hour, false, null, day); }
        box.appendChild(targets.rounds = tableCard);
        placeJumps();
        drawTableHead();
        drawRounds(holder, range, rounds.slice());
      }

      paintDetail(data.detail);
      if (!data.detail && data.asking) {
        data.asking.then(function () { if (detailSlot.isConnected) paintDetail(data.detail); });
      }
    }
  };
})();
