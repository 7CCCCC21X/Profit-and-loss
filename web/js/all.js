// 全部市场(汇总): 看板管的所有市场合起来 —— 所选日期(或者过去 24 小时)里每个地址赚了多少、玩过哪几个市场; 输入一个地址看它在各个市场的盈亏。
// 数据是 /api/overall(看板把各个市场每天的排行榜按地址加起来; 近 24 小时的, 每个市场和它自己的近 24H 榜是同一批轮次); 看板还在整理的市场过一会儿再要。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  // 榜单怎么排、翻到第几页、搜什么、只看玩了几个市场以上的、只看某个市场的; 换日期时留着(换了页又回来也一样)
  // 各个市场那张表: 按什么排(默认成交额从大到小)、是不是全列出来(默认先列成交额最大的几个)
  // minVolume: 榜单只排成交额至少这么多(USDT)的地址; autoVolume: 这个门槛是按 ROI 排时自动加的(换回别的排法就撤掉)
  var state = { sort: { key: 'pnl', dir: 'desc' }, pager: { page: 1, size: 50 }, query: '', scope: 'all', market: '', quiet: false,
    marketSort: { key: 'volume', dir: 'desc' }, marketsAll: false, minVolume: 0, autoVolume: false };
  state.minRounds = 0;
  state.maxRounds = 0;
  var marketFilter = { interval: '', group: '' };
  var MARKETS_SHOWN = 8;
  var VOLUME_STEPS = [0, 100, 1000, 10000, 100000];
  // 按 ROI 排的时候, 成交额至少这么多才排(和每个市场的"ROI 榜"一个门槛): 不然只买了几块钱、碰对一次的排在最前面
  var ROI_MIN_VOLUME = 1000;
  function roiOf(item) { return calc.roiOf(item.pnl, item.invested); }
  function roiCell(item, digits) { return ui.roi(item.pnl, { invested: item.invested }, digits); }
  var POLL_MS = 1000, POLL_TRIES = 90;        // 看板还在整理的市场: 每秒再要一次, 最多一分半
  var HOLD_TRIES = 10;                        // 手上有上一份齐的: 先画着它等新的, 最多等十次
  var SPAN_SHORT = { 300: '5m', 900: '15m', 3600: '1h', 86400: '日' };
  var INTERVAL_OPTS = [
    { value: '', label: '全部周期' }, { value: '300', label: '5m' }, { value: '900', label: '15m' },
    { value: '3600', label: '1h' }, { value: '86400', label: '日盘' }
  ];
  var GROUP_OPTS = [
    { value: '', label: '全部大类' }, { value: 'crypto', label: '加密' }, { value: 'commodity', label: '黄金 · 原油' },
    { value: 'asia', label: '亚洲个股' }, { value: 'us', label: '美股 · ETF' }, { value: 'other', label: '其他' }
  ];
  var CHIPS_SHOWN = 3;                        // 榜单里每行列出盈亏最多(绝对值)的几个市场, 多的写"等 N 个"

  function marketGroupOf(item) {
    if (item && item.group) return item.group;
    var meta = (PB.meta && PB.meta.markets) || [];
    for (var i = 0; i < meta.length; i++) {
      if (meta[i].series === item.series) return meta[i].group || 'other';
    }
    return 'other';
  }
  function intervalLabel(val) {
    var hit = INTERVAL_OPTS.filter(function (o) { return o.value === val; })[0];
    return hit ? hit.label : val;
  }
  function groupLabel(val) {
    var hit = GROUP_OPTS.filter(function (o) { return o.value === val; })[0];
    return hit ? hit.label : val;
  }
  // 按周期/资产大类重算市场列表和每个地址的跨市场汇总。手上只有前几名的时候, 是哪几个地址、先后、全体的合计看板已经照这个范围给了
  function applyMarketScope(rawReply, rawRows) {
    var allMarkets = rawReply.markets || [];
    if (!marketFilter.interval && !marketFilter.group) return { reply: rawReply, rows: rawRows, active: false };
    var wantIv = marketFilter.interval ? +marketFilter.interval : 0;
    var wantGrp = marketFilter.group || '';
    var remap = Object.create(null), keptMarkets = [];
    allMarkets.forEach(function (item, idx) {
      if (wantIv && item.interval !== wantIv) return;
      if (wantGrp && marketGroupOf(item) !== wantGrp) return;
      remap[idx] = keptMarkets.length;
      keptMarkets.push(item);
    });
    var nextRows = [];
    rawRows.forEach(function (row) {
      var list = [];
      var pnl = 0, volume = 0, rounds = 0, wins = 0, losses = 0, fees = 0, rebates = 0, fills = 0, invested = 0, last = 0;
      (row.markets || []).forEach(function (m) {
        if (remap[m.index] === undefined) return;
        list.push(Object.assign({}, m, { index: remap[m.index] }));
        pnl += m.pnl || 0;
        volume += m.volume || 0;
        rounds += m.rounds || 0;
        wins += m.wins || 0;
        losses += m.losses || 0;
        fees += m.fees || 0;
        rebates += m.rebates || 0;
        fills += m.fills || 0;
        invested += m.invested || 0;
        if (m.last > last) last = m.last;
      });
      if (!list.length) return;
      list.sort(function (a, b) { return Math.abs(b.pnl) - Math.abs(a.pnl) || b.volume - a.volume; });
      nextRows.push({
        address: row.address, pnl: pnl, volume: volume, rounds: rounds, wins: wins, losses: losses,
        fees: fees, rebates: rebates, fills: fills, invested: invested, last: last || null, markets: list
      });
    });
    nextRows.sort(function (a, b) { return b.pnl - a.pnl || b.volume - a.volume || (a.address < b.address ? -1 : 1); });
    return { reply: Object.assign({}, rawReply, { markets: keptMarkets }), rows: nextRows, active: true };
  }
  // 换了周期 / 大类: 手上是整份的当场重算; 只有前几名的, 照新的范围重新要一小份
  function rescope(reply, ctx) {
    state.market = '';
    state.pager.page = 1;
    if (reply.brief) ctx.reload(); else ctx.redraw();
  }
  function scopeFilterBar(rawReply, ctx) {
    var allMarkets = rawReply.markets || [];
    var hasIv = Object.create(null), hasGrp = Object.create(null);
    allMarkets.forEach(function (m) {
      if (m.interval) hasIv[String(m.interval)] = true;
      hasGrp[marketGroupOf(m)] = true;
    });
    var ivOpts = INTERVAL_OPTS.filter(function (o) { return !o.value || hasIv[o.value]; });
    var grpOpts = GROUP_OPTS.filter(function (o) { return !o.value || hasGrp[o.value]; });
    if (marketFilter.interval && !hasIv[marketFilter.interval]) marketFilter.interval = '';
    if (marketFilter.group && !hasGrp[marketFilter.group]) marketFilter.group = '';
    if (ivOpts.length <= 2 && grpOpts.length <= 2) return null;
    var parts = [];
    if (ivOpts.length > 2) {
      parts.push(h('div', { class: 'all-filter-group' },
        h('span', { class: 'muted' }, '周期'),
        ui.seg(ivOpts, marketFilter.interval, function (val) {
          marketFilter.interval = val; rescope(rawReply, ctx);
        }, '按市场周期筛选')));
    }
    if (grpOpts.length > 2) {
      parts.push(h('div', { class: 'all-filter-group' },
        h('span', { class: 'muted' }, '大类'),
        ui.seg(grpOpts, marketFilter.group, function (val) {
          marketFilter.group = val; rescope(rawReply, ctx);
        }, '按资产大类筛选')));
    }
    if (marketFilter.interval || marketFilter.group) {
      var reset = h('button', { class: 'btn small ghost', type: 'button' }, '重置范围');
      reset.addEventListener('click', function () {
        marketFilter.interval = ''; marketFilter.group = ''; rescope(rawReply, ctx);
      });
      parts.push(reset);
    }
    return h('div', { class: 'all-filters' }, parts);
  }

  // 市场的短名字: "BTC 5m"、"黄金 15m"、"BTC 日"(榜单里一行要写好几个)
  function shortName(item) {
    return item.name + ' ' + (SPAN_SHORT[item.interval] || (item.interval ? Math.round(item.interval / 60) + 'm' : ''));
  }
  function winRate(item) { return item.rounds ? item.wins / item.rounds : null; }
  // 现在看的这一段的汇总, 只要这一个地址的(带着每一天的)
  function ask(ctx, address) { return PB.source.overall(ctx.end, ctx.days, address || null, ctx.rolling); }

  // ---------- 先只要前几名 ----------
  // 整份有一万多个地址、压缩后 2 MB 左右, 每结算一轮都要换新的; 而打开先看到的只是榜单的头一页。所以先要前 TOP_ROWS 名和全体的合计
  // (回答里带着 brief), 几十 KB 就能画。选周期 / 大类、换那三种排法、加成交额门槛、往后翻几页, 看板都能直接给;
  // 搜索、只看哪一类地址、只看某个市场、轮数范围、按别的列排、导出, 要从全部地址里挑, 才取整份。
  // 电脑上画完就在后台取好(点了不用等), 以后只要变了的; 手机上用到才取, 省流量
  var TOP_ROWS = 100, TOP_MOST = 800, TOP_SORTS = ['pnl', 'volume', 'roi'];
  // 现在这样看要哪一小份(见 data.overallTop); enough: 前几名就够画, 不用整份
  function wanted(ctx) {
    var need = state.pager.page * state.pager.size, top = TOP_ROWS;
    var enough = !state.query && state.scope === 'all' && state.market === '' && !state.minRounds && !state.maxRounds &&
      TOP_SORTS.indexOf(state.sort.key) >= 0 && need <= TOP_MOST;
    while (enough && top < need) top *= 2;
    return {
      enough: enough, top: top, sort: enough ? state.sort.key : 'pnl', dir: enough ? state.sort.dir : 'desc', least: enough ? state.minVolume : 0,
      interval: marketFilter.interval, group: marketFilter.group, address: PB.isAddress(ctx.arg) ? ctx.arg.toLowerCase() : ''
    };
  }
  // 手上的这一份够不够画: 整份都够; 一小份的(want 是当时照什么要的)要对得上现在的选择
  function covers(reply, want) {
    var has = reply.want;
    if (!reply.brief) return true;
    return want.enough && (has.top >= want.top || reply.rows.length >= reply.brief.ranked) &&
      ['sort', 'dir', 'least', 'interval', 'group', 'address'].every(function (name) { return has[name] === want[name]; });
  }
  // 要最新的: 手上有整份的只要变了的(手机上前几名就够画的时候, 要前几名更省), 没有整份的先要前几名
  function latest(ctx) {
    var want = wanted(ctx), lean = want.enough && ui.phoneScreen();
    return PB.data.overallHeld(ctx) && !lean ? PB.data.overallWhole(ctx, want) : PB.data.overallTop(ctx, want);
  }
  // 正显示着的这一页手上只有前几名、对不上现在的选择(换了范围或排法, 新的还没到): 先不整页重画, 新的到了一起换
  var drawn = null;
  function stale() { return !!drawn && drawn.node.isConnected && !covers(drawn.data.reply, wanted(drawn.ctx)); }
  // 榜单最上面写一句(正在取、没取到), 原来的行淡着留在下面(高度不跳); 不写 content 就是把上次写的拿掉
  function waitNote(box, content) {
    var before = box.querySelector('.list-wait'), note = content ? h('p', { class: 'note list-wait', role: 'status' }, content) : null;
    if (before) before.remove();
    if (note) box.insertBefore(note, box.firstChild);
    box.classList.add('is-waiting');
    return note;
  }
  // 没取到: 写明原因, 给一个重试
  function failNote(box, text, again) {
    var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
    retry.addEventListener('click', again);
    waitNote(box, [h('span', { class: 'loss' }, text + ' '), retry]);
  }
  function pendingMarkets(reply) { return (reply.markets || []).filter(function (item) { return item.pending > 0; }).length; }
  // 一共几个地址、几个赚几个亏、几个玩了不止一个市场: 手上只有前几名的用看板给的(brief), 整份的自己数
  function tallyOf(rows, brief) {
    if (brief) return { accounts: brief.accounts, won: brief.winners, lost: brief.losers, several: brief.several };
    function count(test) { return rows.filter(test).length; }
    return {
      accounts: rows.length, won: count(function (row) { return row.pnl > 0; }), lost: count(function (row) { return row.pnl < 0; }),
      several: count(function (row) { return row.markets.length > 1; })
    };
  }
  // 一个地址的一行, 在全部地址里按总盈亏、按成交额各排第几(只算选中的市场; rows 是挑好市场、按总盈亏排好的)。
  // 手上只有前几名的时候, 它不一定在里面: 看板另外给了(brief.asked)
  function standing(address, rawReply, rows) {
    var asked = rawReply.brief ? rawReply.brief.asked || {} : null, key = address.toLowerCase(), found = { person: null, place: 0, volumePlace: 0 };
    if (asked) {
      if (asked.row) found.person = applyMarketScope(rawReply, calc.overallRows(Object.assign({}, rawReply, { rows: [asked.row] }))).rows[0] || null;
      if (found.person) { found.place = asked.rank; found.volumePlace = asked.volumeRank; }
      return found;
    }
    rows.some(function (row, index) {
      if (row.address.toLowerCase() !== key) return false;
      found.person = row; found.place = index + 1;
      return true;
    });
    var me = found.person;
    if (me) {
      found.volumePlace = 1 + rows.filter(function (other) {
        return other.volume > me.volume || (other.volume === me.volume && (other.pnl > me.pnl || (other.pnl === me.pnl && other.address < me.address)));
      }).length;
    }
    return found;
  }
  // 上一次画的、算全了的那一份 { span, reply, at }: 刚收盘的几轮看板还没算完的时候先用着它(页面上写明是几点的),
  // 不然合计先少掉几个市场, 过一两秒又涨回来。太久以前的(隔了 LATELY_MS 才回来看)就不用了
  var shown = null, LATELY_MS = 1800000;
  function remember(ctx, data) { if (!pendingMarkets(data.reply)) shown = { span: PB.data.overallKey(ctx), reply: data.reply, at: data.at }; }
  function lately(ctx) {
    return shown && shown.span === PB.data.overallKey(ctx) && Date.now() - shown.at < LATELY_MS && covers(shown.reply, wanted(ctx)) ? shown : null;
  }

  // 日期参数: 看的是今天就不写(跨过零点跟着走), 别的日子写上; 不止一天写几天; 近 24 小时带着走
  function spanQuery(ctx) {
    if (ctx.rolling) return '?span=' + ctx.rolling + 'h';
    var query = [];
    if (ctx.end && ctx.end !== PB.today()) query.push('end=' + ctx.end);
    if (ctx.days !== 1) query.push('days=' + ctx.days);
    return query.length ? '?' + query.join('&') : '';
  }
  // 回答是滚动近几个小时的(带着 hours), 就没有 dates / end / days
  function rangeText(reply) {
    if (reply.hours) return '过去 ' + reply.hours + ' 小时';
    var dates = reply.dates || [];
    if (!dates.length) return '';
    var last = dates[dates.length - 1], one = dates.length === 1;
    return one ? last + (last === PB.today() ? '(今天)' : '') : dates[0] + ' ~ ' + last + '(' + dates.length + ' 天)';
  }
  // "所选日期"还是"过去 24 小时": 各处的说明照看的是哪一段写
  function when(reply) { return reply.hours ? rangeText(reply) : '所选日期'; }
  // "最后交易"要不要带上日期: 不止一天的、近 24 小时的(跨着零点)都要; 只看一天的, 不在那一天的才带
  function datesOf(reply) {
    var dates = reply.dates || [], several = !!reply.hours || dates.length > 1;
    return { withDate: several, expectedDay: !several && dates.length === 1 ? dates[0] : null };
  }
  // 在另一个市场里看这个地址 / 这个市场的排行榜(要重新载入页面)
  function addressHref(series, address, ctx) { return PB.marketHref(series, '/address/' + address + spanQuery(ctx)); }
  function boardHref(series, ctx) { return PB.marketHref(series, '/board' + spanQuery(ctx)); }

  // 一个市场的小标签: 短名字 + 盈亏(赚的绿、亏的红)
  function chip(item) {
    return h('span', { class: 'chip market-chip', title: item.label + ': 盈亏 ' + fmt.signed(item.pnl) + ' · 成交额 ' + fmt.usd(item.volume) + ' · ' + fmt.int(item.rounds) + ' 轮' },
      shortName(item), h('b', { class: ui.tone(item.pnl) }, fmt.signed(item.pnl)));
  }

  // ---------- 一个地址在各个市场的盈亏 ----------
  function personCard(person, address, place, count, reply, ctx, volumePlace) {
    var close = PB.link('/all' + spanQuery(ctx), { class: 'btn small' }, '收起');
    var head = h('div', { class: 'person-head' }, ui.address(person ? person.address : address, { link: false, full: !ui.narrowScreen() }), h('span', { class: 'spacer' }), close);
    if (!person) {
      var noMatch = (marketFilter.interval || marketFilter.group) && !(reply.markets || []).length;
      return ui.card('这个地址在各个市场的盈亏', rangeText(reply), head,
        ui.empty(noMatch ? '当前周期 / 大类筛选下没有匹配的市场' : when(reply) + '里它在这 ' + (reply.markets || []).length + ' 个市场都没有已结算的成交',
          noMatch ? '点上方的"重置范围"恢复查看全部市场。' : (reply.hours ? '换成近 7 天' : '换个日期(比如近 7 天)') + '再看看; 还没收盘、还没拉下来的轮次不算。'));
    }
    var total = h('div', { class: 'person-total' },
      ui.kpi('总盈亏', ui.pnl(person.pnl), place ? '全部 ' + fmt.int(count) + ' 个地址里排第 ' + fmt.int(place) : null),
      ui.kpi('ROI', fmt.signedPct(roiOf(person), 2), person.invested > 0 ? '净盈亏 ÷ 投入 ' + fmt.usd(person.invested, 0) : '没有买入, 算不了',
        { tone: person.invested > 0 ? ui.tone(person.pnl) : '', title: 'ROI = 净盈亏 ÷ 投入: 投进去的钱赚(亏)了百分之几。投入是买入花掉的钱(卖出的份额比买入多的, 铸造的本金也算), 各个市场加起来' }),
      ui.kpi('成交额(USDT)', fmt.usd(person.volume, 0), (volumePlace ? '成交额排第 ' + fmt.int(volumePlace) + ' · ' : '') + fmt.int(person.rounds) + ' 轮 · ' + fmt.int(person.fills) + ' 笔'),
      ui.kpi('玩过的市场', fmt.int(person.markets.length) + ' 个', person.markets.filter(function (item) { return item.pnl > 0; }).length + ' 个赚、' +
        person.markets.filter(function (item) { return item.pnl < 0; }).length + ' 个亏'),
      ui.kpi('净手续费', fmt.usd(person.fees - person.rebates), '手续费 − 返佣 · 胜率 ' + fmt.pct(winRate(person), 0),
        { title: '付出的手续费 − 拿到的挂单返佣; 负数是返佣比手续费多' }));
    var top = Math.max.apply(null, person.markets.map(function (item) { return Math.abs(item.pnl); }).concat([1]));
    var withDate = datesOf(reply).withDate, expectedDay = datesOf(reply).expectedDay;
    var table = ui.table({
      columns: [
        { key: 'market', title: '市场', align: 'left', cls: 'left', cell: function (item) {
          return h('a', { class: 'link', href: addressHref(item.series, person.address, ctx), title: '在' + item.label + '里看它的地址页(逐轮明细、对手方、价位)' }, item.label);
        } },
        { key: 'pnl', title: '盈亏', cell: function (item) {
          return h('span', { class: 'nowrap' }, ui.mini(Math.abs(item.pnl) / top, item.pnl >= 0 ? 'bg-gain' : 'bg-loss'), ' ', ui.pnl(item.pnl));
        } },
        { key: 'roi', title: 'ROI', tip: '这个市场的净盈亏 ÷ 投入(买入花掉的钱)', cell: function (item) { return roiCell(item); } },
        { key: 'volume', title: '成交额', cell: function (item) { return fmt.usd(item.volume); } },
        { key: 'rounds', title: '轮数', cell: function (item) { return fmt.int(item.rounds); } },
        { key: 'last', title: '最后交易', tip: when(reply) + '内在这个市场最后一次成交的时间(精确到秒), 悬停看完整时间与距今多久', cell: function (item) {
          var info = fmt.lastTrade(item.last, PB.meta.utcOffset || 0, withDate, expectedDay);
          return h('span', { class: 'nowrap num' + (item.last > 0 ? '' : ' muted'), title: info.title || null }, info.text);
        } },
        { key: 'rate', title: '胜率', tip: '赚钱的轮次占它参与的轮次', cell: function (item) { return fmt.pct(winRate(item), 0); } },
        { key: 'fees', title: '净手续费', tip: '付出的手续费 − 拿到的挂单返佣; 负数是返佣比手续费多', cell: function (item) { return fmt.usd(item.fees - item.rebates); } },
        { key: 'fills', title: '笔数', cell: function (item) { return fmt.int(item.fills); } },
        { key: 'open', title: '', align: 'right', cell: function (item) {
          return h('a', { class: 'btn small', href: addressHref(item.series, person.address, ctx) }, '看明细');
        } }
      ],
      rows: person.markets
    });
    return ui.card('这个地址在各个市场的盈亏', rangeText(reply) + ' · 盈亏多的(绝对值)在前', head, total, table,
      h('p', { class: 'note' }, '点市场名或"看明细"打开它在那个市场的地址页。金额不含还没结算的轮次。'), dailySection(person.address, ctx));
  }

  // 这个地址每一天在所有市场的成交额: 看几天时一张柱子(点一根只看那一天)和每天一行的表(那天在哪几个市场、各多少);
  // 只看一天时给"近 7 天 / 近 30 天"。要的是只要这一个地址的回答(带着每一天的)
  function dailySection(address, ctx) {
    var scopeTag = [];
    if (marketFilter.interval) scopeTag.push(intervalLabel(marketFilter.interval));
    if (marketFilter.group) scopeTag.push(groupLabel(marketFilter.group));
    var dailyTitle = scopeTag.length ? '每天的成交额(' + scopeTag.join(' · ') + ')' : '每天的成交额(所有市场)';
    var box = h('div', { class: 'daily-box' });
    box.appendChild(h('h3', null, dailyTitle));
    if (ctx.days === 1) {
      var spans = [7, 30].map(function (count) {
        var button = h('button', { class: 'btn small', type: 'button' }, '近 ' + count + ' 天');
        button.addEventListener('click', function () { PB.setSpan({ days: count }); });
        return button;
      });
      box.appendChild(h('p', { class: 'note' }, '看它每天的成交额, 把日期换成 ', spans[0], ' ', spans[1], '。'));
      return box;
    }
    var holder = h('div', null, h('p', { class: 'note', role: 'status' }, '正在读它每一天的…'));
    box.appendChild(holder);
    var tries = 0;
    function filterOne(one) {
      if (!marketFilter.interval && !marketFilter.group) return one;
      var wantIv = marketFilter.interval ? +marketFilter.interval : 0;
      var wantGrp = marketFilter.group || '';
      var remap = Object.create(null), kept = [];
      (one.markets || []).forEach(function (m, idx) {
        if (wantIv && m.interval !== wantIv) return;
        if (wantGrp && marketGroupOf(m) !== wantGrp) return;
        remap[idx] = kept.length;
        kept.push(m);
      });
      var at = {}, own = {};
      (one.dailyFields || []).forEach(function (name, idx) { at[name] = idx; });
      (one.marketFields || []).forEach(function (name, idx) { own[name] = idx; });
      var SUM_KEYS = ['pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills'];
      var daily = (one.daily || []).map(function (line) {
        var next = line.slice();
        var sums = Object.create(null);
        SUM_KEYS.forEach(function (k) { sums[k] = 0; });
        var hasInv = own.invested != null && at.invested != null, invSum = 0, invSeen = false;
        var mList = [];
        (at.markets != null ? (line[at.markets] || []) : []).forEach(function (cells) {
          var origIdx = cells[own.market];
          if (remap[origIdx] === undefined) return;
          var copy = cells.slice();
          copy[own.market] = remap[origIdx];
          mList.push(copy);
          SUM_KEYS.forEach(function (k) { if (own[k] != null) sums[k] += cells[own[k]] || 0; });
          if (hasInv && cells[own.invested] != null) { invSum += cells[own.invested]; invSeen = true; }
        });
        SUM_KEYS.forEach(function (k) { if (at[k] != null) next[at[k]] = sums[k]; });
        if (hasInv) next[at.invested] = invSeen ? invSum : null;
        if (at.markets != null) next[at.markets] = mList;
        return next;
      });
      return Object.assign({}, one, { markets: kept, daily: daily });
    }
    function read() {
      ask(ctx, address).then(function (one) {
        if (!holder.isConnected) return;
        var scopedOne = filterOne(one);
        paint(calc.overallDaily(scopedOne), scopedOne);
        if (one.pending && tries++ < POLL_TRIES) setTimeout(function () { if (holder.isConnected) read(); }, POLL_MS);
      }, function (error) {
        if (!holder.isConnected) return;
        var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
        retry.addEventListener('click', function () { tries = 0; PB.clear(holder).appendChild(h('p', { class: 'note', role: 'status' }, '正在读它每一天的…')); read(); });
        PB.clear(holder).appendChild(h('p', { class: 'note loss', role: 'status' }, '没读出来: ' + ((error && error.message) || '请求失败') + ' ', retry));
      });
    }
    function paint(days, one) {
      PB.clear(holder);
      var sum = calc.dailySummary(days), top = Math.max.apply(null, days.map(function (day) { return day.volume; }).concat([1]));
      holder.appendChild(h('p', { class: 'note' }, '合计 ' + fmt.usd(sum.total, 0) + ' USDT · 有成交 ' + sum.active + ' / ' + sum.days + ' 天' +
        (sum.active ? ' · 平均每天 ' + fmt.usd(sum.mean, 0) : '') + (sum.top ? ' · 最多 ' + PB.dates.short(sum.top.date) + ' ' + fmt.usd(sum.top.volume, 0) : '') +
        (one.pending ? ' · 还有市场在整理…' : '')));
      var chart = h('div', { class: 'daily-chart' });
      holder.appendChild(chart);
      PB.charts.bars(chart, {
        label: dailyTitle, height: 180, yFormat: PB.charts.axisMoney, tone: 'fill-vol',
        items: days.map(function (day) {
          return {
            label: PB.dates.short(day.date), value: day.volume, date: day.date, head: day.date + ' ' + PB.dates.weekday(day.date),
            rows: day.volume ? [{ label: '成交额', value: fmt.usd(day.volume) }, { label: '净盈亏', value: fmt.signed(day.pnl), tone: ui.tone(day.pnl) },
              { label: '轮数', value: fmt.int(day.rounds) }, { label: '市场', value: day.markets.slice(0, 3).map(function (item) { return shortName(item) + ' ' + fmt.usd(item.volume, 0); }).join('、') +
                (day.markets.length > 3 ? ' 等 ' + day.markets.length + ' 个' : '') }] : [{ label: '这一天', value: '没有成交' }]
          };
        }),
        onClick: function (item) { PB.setSpan({ end: item.date, days: 1 }); }
      });
      holder.appendChild(h('div', { class: 'days-table' }, ui.table({
        columns: [
          { key: 'date', title: '日期', align: 'left', cls: 'left num', cell: function (day) { return day.date.slice(5) + ' ' + PB.dates.weekday(day.date); } },
          { key: 'volume', title: '成交额', cell: function (day) {
            return day.volume ? h('span', { class: 'nowrap' }, ui.mini(day.volume / top, 'bg-vol'), ' ', fmt.usd(day.volume, 0)) : h('span', { class: 'muted' }, '没有成交');
          } },
          { key: 'pnl', title: '盈亏', cell: function (day) { return day.volume ? ui.pnl(day.pnl) : h('span', { class: 'muted' }, '–'); } },
          { key: 'rounds', title: '轮数', cell: function (day) { return day.volume ? fmt.int(day.rounds) : h('span', { class: 'muted' }, '–'); } },
          { key: 'markets', title: '那天在哪些市场(成交额)', align: 'left', cls: 'left', cell: function (day) {
            return h('span', { class: 'chips' }, day.markets.map(function (item) {
              return h('span', { class: 'chip market-chip', title: item.label + ': 成交额 ' + fmt.usd(item.volume) + ' · 盈亏 ' + fmt.signed(item.pnl) }, shortName(item), h('b', null, fmt.usd(item.volume, 0)));
            }));
          } }
        ],
        rows: days.slice().reverse(),             // 最近的在上面
        onRow: function (day) { PB.setSpan({ end: day.date, days: 1 }); }
      })));
      PB.charts.flush();
    }
    read();
    return box;
  }

  // 查一个地址: 也认备注名、昵称
  function finder(ctx, address) {
    var picker = ui.addressInput({ placeholder: '地址, 或者备注名、昵称', value: address || '', 'aria-label': '看哪个地址在各个市场的盈亏(也认备注名、昵称)' });
    var button = h('button', { class: 'btn primary', type: 'button' }, '看它各市场的盈亏');
    function submit() {
      var got = picker.resolve();
      if (got.error) { PB.toast(got.error, 'bad', 0, true); picker.input.focus(); return; }
      PB.go('/all/' + got.address + spanQuery(ctx));
    }
    button.addEventListener('click', submit);
    picker.input.addEventListener('keydown', function (event) { if (event.key === 'Enter') submit(); });
    picker.input.style.width = '280px';
    picker.input.style.maxWidth = '100%';
    return h('div', { class: 'toolbar finder' }, picker.input, picker.list, button);
  }

  // ---------- 各个市场的概况 ----------
  // 一个市场的成交额: 市场成交额(每笔成交只算吃单一侧, 和排行榜的"市场成交额"一样); 看板没给(旧版)时退回各地址的成交额加起来
  function marketVolume(item) { return item.market != null ? item.market : item.volume; }
  // 平台净收手续费: 所有地址的净盈亏加起来取负(和排行榜的"平台净收手续费"同口径, 按结算价值计); 旧版没给 pnl 时退回手续费 − 返佣
  function marketNet(item) { return item.pnl != null ? 0 - item.pnl : item.fees - item.rebates; }
  // 其中开盘前成交的占多少(只算有分段成交额的轮次); 看板没给的是 null
  function preShare(item) { return item.pre != null && item.preBase > 0 ? item.pre / item.preBase : null; }
  // 一轮的三种结果: 涨(Up 赢)、跌(Down 赢)、平局。各个市场的表和上面的合计都照这个先后; 看板没给(旧版)时都不写
  var RESULTS = [
    { key: 'up', title: '涨', tip: '涨了几轮: 收盘价比开盘价高, Up 赢' },
    { key: 'down', title: '跌', tip: '跌了几轮: 收盘价比开盘价低, Down 赢' },
    { key: 'tie', title: '平', tip: '平局几轮: 收盘价和开盘价一样, 两边每份各兑 0.5' }
  ];
  function hasResults(item) { return item.up != null; }
  // 各个市场的排法: 成交额、盘前成交额、涨 / 跌 / 平的轮数、地址数、平台净收; 一样的按成交额、再按看板里的先后
  var MARKET_SORTERS = {
    volume: marketVolume, pre: function (item) { return item.pre || 0; },
    up: function (item) { return item.up || 0; }, down: function (item) { return item.down || 0; }, tie: function (item) { return item.tie || 0; },
    addresses: function (item) { return item.addresses; }, net: marketNet
  };
  function marketsCard(reply, ctx) {
    var markets = (reply.markets || []).map(function (item, index) { return Object.assign({ index: index }, item); });
    var busy = markets.filter(function (item) { return item.addresses > 0 || item.settled > 0; });
    var quiet = markets.filter(function (item) { return !(item.addresses > 0 || item.settled > 0); });
    var top = Math.max.apply(null, busy.map(marketVolume).concat([1]));
    var total = PB.sum(busy, marketVolume), hasPre = busy.some(function (item) { return item.pre != null; }), withResults = busy.some(hasResults);
    var body = h('div'), tableBox = h('div', { class: 'markets-table' });
    function sorted() {
      var pick = MARKET_SORTERS[state.marketSort.key] || MARKET_SORTERS.volume, sign = state.marketSort.dir === 'asc' ? 1 : -1;
      return busy.slice().sort(function (a, b) { return sign * (pick(a) - pick(b)) || marketVolume(b) - marketVolume(a) || a.index - b.index; });
    }
    // 其中盘前: 金额和占这个市场成交额的多少(手机上占比写在下面一小行)
    function preCell(item, small) {
      if (item.pre == null) return h('span', { class: 'muted' }, '–');
      var share = fmt.pct(preShare(item), 1);
      return small ? h('div', null, h('span', { class: 'nowrap' }, fmt.usd(item.pre, 0)), h('div', { class: 'note' }, '占 ' + share))
        : h('span', { class: 'nowrap' }, fmt.usd(item.pre, 0), ' ', h('span', { class: 'muted' }, share));
    }
    function shareText(item) { return fmt.pct(total ? marketVolume(item) / total : null, 1); }
    // 涨 / 跌 / 平各几轮: 平局有的标出来(和轮次复盘的逐日明细一样), 停上去写占多少
    function resultCount(item, one) {
      var count = item[one.key] || 0;
      return h('span', { class: !count ? 'muted' : one.key === 'tie' ? 'tie-num' : '', title: '占已结算的 ' + fmt.pct(item.settled ? count / item.settled : null, 1) }, fmt.int(count));
    }
    function sortBy(key) {
      if (state.marketSort.key === key) state.marketSort.dir = state.marketSort.dir === 'desc' ? 'asc' : 'desc';
      else state.marketSort = { key: key, dir: 'desc' };
      paintTable();
    }
    // 手机上三个次数写在市场名下面一小行(多三列要横着滑), 表头也照着摆: 点"涨 / 跌 / 平"按它排, 再点一次倒过来
    function resultLine(item) {
      return h('div', { class: 'note result-line' }, RESULTS.map(function (one) { return h('span', null, one.title, resultCount(item, one)); }));
    }
    function labelHead() {
      return h('div', null, '市场', h('div', { class: 'result-line' }, RESULTS.map(function (one) {
        var active = state.marketSort.key === one.key, down = state.marketSort.dir !== 'asc';
        var button = h('button', { type: 'button', class: active ? 'active' : '', title: one.tip + '; 点一下从多到少排, 再点一次从少到多', 'data-keep': 'sort-' + one.key,
          'aria-label': '按' + one.title + '的轮数排' + (active ? (down ? ', 现在从多到少' : ', 现在从少到多') : '') }, one.title, h('span', { class: 'arrow' }, active ? (down ? '▼' : '▲') : ''));
        button.addEventListener('click', function () { ui.keepFocus(tableBox, function () { sortBy(one.key); }); });
        return button;
      })));
    }
    // 看板里这个市场最新一轮收盘的时间(和选的日期无关), 停更了、换到读不了的新协议上了的标出来; 没有后台同步(离线)时没有
    var health = {};
    ((PB.status.health && PB.status.health.markets) || []).forEach(function (market) { health[market.series] = market; });
    var hasHealth = Object.keys(health).length > 0;
    function trouble(item) {
      var market = health[item.series], now = PB.now();
      if (!market) return null;
      if (PB.calc.stopped(market)) return h('span', { class: 'chip bad', title: market.trouble.reason }, '停更');
      if (market.switch && market.switch.at <= now) {
        return h('span', { class: 'chip', title: '从 ' + PB.calc.stamp(market.switch.at, PB.meta.utcOffset || 0, now) + ' 开盘的一轮起换到 Predict 新协议上成交了, 这一版看板读不了' }, '换新协议了');
      }
      return null;
    }
    function latestCell(item) {
      var market = health[item.series], bad = trouble(item);
      if (!market) return h('span', { class: 'muted' }, '–');
      return h('span', { class: 'nowrap' }, market.latest ? PB.calc.stamp(market.latest, PB.meta.utcOffset || 0, PB.now()) : '还没有', bad ? ' ' : null, bad);
    }
    function paintTable() {
      var list = sorted(), shown = state.marketsAll ? list : list.slice(0, MARKETS_SHOWN);
      // 手机上只留 名次 / 市场(下面一小行写涨 / 跌 / 平各几轮) / 成交额(下面一小行写占所有市场的多少) / 其中盘前, 不用横着滑; 都能点表头升降序。
      // 看板没给盘前的(旧版)照原来的: 名次 / 市场 / 成交额 / 占比
      var narrow = ui.narrowScreen(), compact = narrow && hasPre;
      PB.clear(tableBox).appendChild(ui.table({
        columns: [
          { key: 'place', title: '#', tip: '按现在的排法排第几', cell: function (item) { return fmt.int(list.indexOf(item) + 1); } },
          { key: 'label', title: narrow && withResults ? labelHead() : '市场', align: 'left', cls: 'left', cell: function (item) {
            var link = h('a', { class: 'link', href: boardHref(item.series, ctx), title: '打开' + item.label + '的排行榜' }, item.label), bad = narrow ? trouble(item) : null;
            return narrow ? h('div', null, link, hasResults(item) ? resultLine(item) : null, bad ? h('div', { class: 'note' }, bad) : null) : link;
          } },
          { key: 'volume', title: '成交额', sort: true, tip: '市场成交额: 每笔成交只算一次(吃单一侧), 和排行榜的"市场成交额"一样; 点表头升降序', cell: function (item) {
            // 手机上不画小横条(放不下), 占所有市场的多少写在下面一小行
            if (compact) return h('div', null, h('span', { class: 'nowrap' }, fmt.usd(marketVolume(item), 0)), h('div', { class: 'note' }, '占全部 ' + shareText(item)));
            return h('span', { class: 'nowrap' }, ui.mini(marketVolume(item) / top, 'bg-vol'), ' ', fmt.usd(marketVolume(item), 0));
          } },
          hasPre ? { key: 'pre', title: '其中盘前', sort: true, tip: '开盘前成交的(每一轮的市场开盘以前就能下单), 后面是占这个市场成交额的多少; 点表头按它从多到少排, 再点一次从少到多',
            cell: function (item) { return preCell(item, compact); } } : null,
          compact ? null : { key: 'share', title: '占比', tip: '占所有市场成交额的多少', cell: shareText }
        ].concat(narrow || !withResults ? [] : RESULTS.map(function (one) {
          return { key: one.key, title: one.title, sort: true, tip: one.tip + '(只数已结算的); 点表头升降序', cell: function (item) { return hasResults(item) ? resultCount(item, one) : '–'; } };
        }), [
          narrow ? null : { key: 'addresses', title: '地址', sort: true, tip: '有成交的地址', cell: function (item) { return fmt.int(item.addresses); } },
          narrow ? null : { key: 'net', title: '平台净收', sort: true, tip: '全体地址净盈亏取负(按结算价值计, 已扣返佣, 与排行榜同口径)', cell: function (item) { return fmt.usd(marketNet(item)); } },
          narrow ? null : { key: 'rounds', title: '已结算 / 已收盘', tip: '已经结算(拉下来)的轮次 / 实际开盘并已收盘的轮次(不含休市未开盘的)', cell: function (item) {
            var expected = Math.max(item.settled, item.ended - (item.missing || 0));
            var behind = expected - item.settled;
            return h('span', { class: behind > 0 ? 'muted' : '' }, fmt.int(item.settled) + ' / ' + fmt.int(expected));
          } },
          narrow || !hasHealth ? null : { key: 'latest', title: '更新到', tip: '看板里这个市场最新一轮的收盘时间(和上面选的日期无关); 停更了的标出来, 原因见悬停说明', cell: latestCell },
          narrow ? null : { key: 'state', title: '', align: 'left', cls: 'left', cell: function (item) {
            if (item.pending) return h('span', { class: 'chip busy' }, '正在整理…');
            if (item.failed) return h('span', { class: 'chip bad', title: '详情见看板运行窗口' }, reply.hours ? '读不出来' : '有 ' + item.failed + ' 天读不出来');
            var behind = item.ended - item.settled - item.missing;
            return behind > 0 ? h('span', { class: 'muted', title: '看板后台还在拉; 常用的三个市场优先' }, '还有 ' + fmt.int(behind) + ' 轮没拉') : null;
          } }
        ]).filter(Boolean),
        rows: shown,
        sort: state.marketSort,
        onSort: sortBy
      }));
      if (list.length > MARKETS_SHOWN) {
        var more = h('button', { class: 'btn small', type: 'button', 'aria-expanded': state.marketsAll ? 'true' : 'false' },
          state.marketsAll ? '只看前 ' + MARKETS_SHOWN + ' 个' : '展开全部 ' + list.length + ' 个');
        more.addEventListener('click', function () { state.marketsAll = !state.marketsAll; ui.keepFocus(tableBox, paintTable); });
        tableBox.appendChild(h('p', { class: 'note' }, more));
      }
    }
    if (busy.length) {
      body.appendChild(tableBox);
      paintTable();
    } else if ((marketFilter.interval || marketFilter.group) && !(reply.markets || []).length) {
      var resetBtn = h('button', { class: 'btn small', type: 'button' }, '重置范围');
      resetBtn.addEventListener('click', function () { marketFilter.interval = ''; marketFilter.group = ''; rescope(reply, ctx); });
      body.appendChild(ui.empty('当前筛选条件下没有匹配的市场', '该周期与资产大类组合下没有配置的市场。', resetBtn));
    } else {
      body.appendChild(ui.empty(when(reply) + '还没有成交', '看板刚加上的市场要先在后台把轮次拉下来(常用的三个优先), 过一会儿再看。'));
    }
    if (quiet.length) {
      var toggle = h('button', { class: 'btn small', type: 'button', 'aria-expanded': state.quiet ? 'true' : 'false' }, state.quiet ? '收起' : '列出来');
      var names = h('p', { class: 'note quiet-markets' + (state.quiet ? '' : ' hidden') }, quiet.map(function (item) {
        return item.pending ? item.label + '(正在整理)' : item.label;
      }).join('、'));
      toggle.addEventListener('click', function () {
        state.quiet = !state.quiet;
        names.classList.toggle('hidden', !state.quiet);
        toggle.textContent = state.quiet ? '收起' : '列出来';
        toggle.setAttribute('aria-expanded', state.quiet ? 'true' : 'false');
      });
      body.appendChild(h('p', { class: 'note' }, '还有 ' + quiet.length + ' 个市场' + when(reply) + '没有成交(美股、亚洲个股只在开市时有轮次; 刚加上的市场后台还在拉) ', toggle));
      body.appendChild(names);
    }
    return ui.card('各个市场的成交额', '每笔成交只算一次(吃单一侧) · 默认成交额大的在前, 点表头换排法 · 点市场名打开它的排行榜', body);
  }

  // ---------- 全部市场的榜单 ----------
  // data: 这一页的数据(load 给的那个); tally: 全体的合计。返回的卡片上挂着 takeWhole(在后台把整份取好)
  function boardCard(rows, reply, ctx, data, tally) {
    var markets = reply.markets || [], partial = data.reply.brief ? data.reply : null;         // partial: 手上只有前几名
    var search = h('input', { class: 'input', type: 'search', placeholder: '搜地址、备注名、昵称', value: state.query, 'aria-label': '在榜单里搜地址、备注名、昵称' });
    var scopeOpts = [{ value: 'all', label: '全部地址' }, { value: 'multi', label: '玩了 2 个市场以上' }, { value: 'watch', label: '观察列表' }, { value: 'remark', label: '已备注', title: '只看起过备注名或写过观察备注的地址' }];
    if (!PB.meta.snapshot) scopeOpts.push({ value: 'anomaly', label: '异动', title: '只看全站异常盈利监控已触发或永久关注的钱包' });
    var scope = ui.seg(scopeOpts, state.scope, function (value) {
      state.scope = value; state.pager.page = 1; paint();
    }, '只看哪一类地址');
    var options = [{ value: '', label: '所有市场' }].concat(markets.map(function (item, index) {
      return { value: String(index), label: item.label + (item.addresses ? '(' + item.addresses + ')' : '') };
    }).filter(function (option, index) { return markets[index].addresses > 0; }));
    // 换日期后原来选的市场如果当天没有成交, 自动切回"所有市场", 避免看起来选着所有市场却锁死空表
    if (state.market !== '' && !options.some(function (option) { return option.value === state.market; })) state.market = '';
    var only = ui.select(options, state.market, function (value) { state.market = value; state.pager.page = 1; paint(); }, '只看玩过某个市场的地址');
    // 一下换成按成交额、按 ROI 排(点表头也行; 再点一次倒过来)
    var order = ui.seg([{ value: 'pnl', label: '按总盈亏' }, { value: 'volume', label: '按成交额' },
      { value: 'roi', label: '按 ROI', title: '按 ROI(净盈亏 ÷ 投入)从高到低; 顺带只排成交额 ' + fmt.int(ROI_MIN_VOLUME) + ' 以上的(小额碰对一两次的不算), 门槛可以在右边改' }], state.sort.key, function (value) {
      if (state.sort.key === value && state.sort.dir === 'desc') return;
      setSort(value, 'desc');
    }, '按什么排', true);
    // 成交额的门槛: 不到的不排(名次也不算它们)
    var least = ui.select(VOLUME_STEPS.map(function (amount) {
      return { value: amount, label: amount ? '成交额 ≥ ' + (amount >= 10000 ? amount / 10000 + ' 万' : fmt.int(amount)) : '成交额不限' };
    }), state.minVolume, function (value) { state.minVolume = +value; state.autoVolume = false; state.pager.page = 1; paint(); }, '成交额至少多少才排进来');
    var roundsPick = ui.roundsFilter({
      min: state.minRounds, max: state.maxRounds, label: '轮数范围筛选',
      countText: function () {
        var count = matches();
        return count == null ? '正在取全部 ' + fmt.int(tally.accounts) + ' 个地址…' : '符合 ' + fmt.int(count) + ' / ' + fmt.int(tally.accounts) + ' 个地址';
      },
      onChange: function (min, max) { state.minRounds = min; state.maxRounds = max; state.pager.page = 1; paint(); }
    });
    // 换排法: 从别的排法换成按 ROI 排、而且门槛不到 1,000 的, 自动加上门槛(右边的下拉框跟着变); 再换成别的排法就撤掉自动加的。
    // 已经在按 ROI 排的时候(换升降序、再点一次"按 ROI")不动门槛: 人自己改成"不限"的就一直是不限
    function setSort(key, dir) {
      var entering = key === 'roi' && state.sort.key !== 'roi', leaving = key !== 'roi' && state.sort.key === 'roi';
      state.sort = { key: key, dir: dir };
      if (entering && state.minVolume < ROI_MIN_VOLUME) { state.minVolume = ROI_MIN_VOLUME; state.autoVolume = true; }
      else if (leaving && state.autoVolume) { state.minVolume = 0; state.autoVolume = false; }
      least.value = String(state.minVolume);
      state.pager.page = 1;
      paint();
    }
    var box = h('div', { class: 'all-board' }), card = null;
    var lastList = [], lastRanks = Object.create(null);
    var exportBtn = h('button', { class: 'btn', type: 'button', title: '导出当前筛选和排序后的跨市场地址榜(所有页)' }, '导出 CSV');
    function scopeSuffix() {
      var parts = [];
      if (marketFilter.interval) parts.push(intervalLabel(marketFilter.interval));
      if (marketFilter.group) parts.push(groupLabel(marketFilter.group));
      return parts.length ? parts.join(' · ') : '全部市场';
    }
    function exportAllCsv() {
      arrange(chosen());
      if (!lastList.length) return;
      var usd = function (value) { return value == null ? '' : (value / PB.MICRO).toFixed(6); };
      var ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
      var dates = reply.dates || [], hours = reply.hours;
      var filters = [];
      if (marketFilter.interval) filters.push('周期: ' + intervalLabel(marketFilter.interval));
      if (marketFilter.group) filters.push('大类: ' + groupLabel(marketFilter.group));
      if (state.scope === 'multi') filters.push('只看玩了 2 个市场以上');
      else if (state.scope === 'watch') filters.push('只看观察列表');
      else if (state.scope === 'remark') filters.push('只看已备注');
      else if (state.scope === 'anomaly') filters.push('只看异常异动');
      if (state.market !== '') {
        var pickedMarket = markets[+state.market];
        if (pickedMarket) filters.push('市场: ' + pickedMarket.label);
      }
      if (state.minRounds > 0) filters.push('至少 ' + state.minRounds + ' 轮');
      if (state.maxRounds > 0) filters.push('最多 ' + state.maxRounds + ' 轮');
      if (state.minVolume > 0) filters.push('成交额 ≥ ' + fmt.int(state.minVolume) + ' USDT');
      if (state.query) filters.push('搜索: ' + state.query);
      var pending = markets.filter(function (m) { return m.pending > 0; }).length;
      var failed = markets.filter(function (m) { return m.failed > 0; }).length;
      var notes = [
        ['统计范围', scopeSuffix() + ' · ' + (hours ? '滚动近 ' + hours + ' 小时(每个市场各算到最近收盘的一轮, 和它自己的近 24H 榜一样)' : rangeText(reply))],
        ['时区', PB.meta.timezone || ''],
        ['导出时间', fmt.dateTime(PB.now(), PB.meta.utcOffset || 0)],
        ['排序', boardTitle(state.sort) + ' · ' + (state.sort.dir === 'asc' ? '从小到大' : '从大到小')],
        filters.length ? ['筛选条件', filters.join('; ')] : null,
        ['地址数', lastList.length + ' 个' + (lastList.length < rows.length ? '(全部 ' + rows.length + ' 个里符合条件的)' : '')],
        pending || failed ? ['说明', (pending ? pending + ' 个市场还在整理中' : '') + (pending && failed ? '; ' : '') + (failed ? failed + ' 个市场读不出来' : '')] : null,
        ['名称一栏', '有你起的备注名就写备注名(私人的), 没有就写平台昵称; 发给别人之前先看一眼']
      ].filter(Boolean);
      var header = ['排名', '地址', '名称', '总盈亏', '投入', 'ROI', '成交额', '轮数', '盈利轮数', '胜率', '手续费', '返佣', '市场数', '各市场盈亏', '最后交易'];
      var body = lastList.map(function (row) {
        var breakdown = row.markets.map(function (item) { return shortName(item) + ' ' + fmt.signed(item.pnl); }).join(' / ');
        return [lastRanks[row.address.toLowerCase()] || '', row.address, PB.nameOf(row.address), usd(row.pnl), usd(row.invested), ratio(roiOf(row)),
          usd(row.volume), row.rounds, row.wins, ratio(winRate(row)), usd(row.fees), usd(row.rebates), row.markets.length, breakdown,
          row.last > 0 ? fmt.dateTimeSeconds(row.last, PB.meta.utcOffset || 0) : ''];
      });
      var tag = hours ? PB.today() + '-' + hours + 'h' : dates.length ? dates[0] + (dates.length > 1 ? '_' + dates[dates.length - 1] : '') : PB.today();
      PB.csv(PB.partialName('predict-all-' + tag + '.csv', pending > 0 || failed > 0), header, body, notes);
    }
    exportBtn.addEventListener('click', function () {
      if (!partial) { exportAllCsv(); return; }
      PB.toast('正在取全部地址, 到了就下载…');
      exportBtn.disabled = true;
      takeWhole(true).then(exportAllCsv).catch(function (error) {
        PB.toast('没导出成: ' + ((error && error.message) || String(error)), 'bad');
      }).then(function () { exportBtn.disabled = !matches(); });
    });
    search.addEventListener('input', PB.debounce(function () { state.query = search.value.trim(); state.pager.page = 1; paint(); }, 200));
    // 碰到这几样多半就要从全部地址里挑了: 先取着, 真点下去少等一会儿(没取到的不用说, 用到的时候会再取)
    function soon() { if (partial && box.isConnected) takeWhole().catch(function () {}); }
    search.addEventListener('focus', soon);
    [scope, only, roundsPick.node].forEach(function (node) { node.addEventListener('pointerdown', soon); });
    function filtered() {
      var text = state.query.toLowerCase(), market = state.market === '' ? null : +state.market;
      return rows.filter(function (row) {
        if (state.scope === 'multi' && row.markets.length < 2) return false;
        if (state.scope === 'watch' && !PB.watch.has(row.address)) return false;
        if (state.scope === 'remark' && !PB.hasRemark(row.address)) return false;
        if (state.scope === 'anomaly' && !(PB.anomalyBadges && PB.anomalyBadges[row.address.toLowerCase()])) return false;
        if (state.minRounds && row.rounds < state.minRounds) return false;
        if (state.maxRounds && row.rounds > state.maxRounds) return false;
        if (market != null && !row.markets.some(function (item) { return item.index === market; })) return false;
        if (!text) return true;
        // 备注名和平台昵称都参与搜索, 不因起了备注名就搜不到原昵称
        var names = PB.nameText ? PB.nameText(row.address) : (PB.nameOf(row.address) || '');
        return row.address.toLowerCase().indexOf(text) >= 0 || names.toLowerCase().indexOf(text) >= 0;
      });
    }
    // 现在的条件挑得出几个; 整份还没到、数不出来时是 null
    function matches() { return !partial ? lastList.length : wanted(ctx).enough ? partial.brief.ranked : null; }
    // 取整份, 到了就换上。还有市场没算完的时候看板只给前几名, 过一会儿再要(最多一分半)。
    // anyway: 这张卡片已经不在页面上了也取到底(导出等着要; 等的时候页面可能正好重画了一遍)
    function takeWhole(anyway) {
      var tries = 0;
      function next() {
        return PB.data.overallWhole(ctx, wanted(ctx), partial && partial.version).then(function (whole) {
          if (!whole.brief) return whole;
          if (!(anyway || box.isConnected) || ++tries >= POLL_TRIES) throw new Error('还有 ' + pendingMarkets(whole) + ' 个市场没整理好');
          return new Promise(function (resolve) { setTimeout(resolve, POLL_MS); }).then(next);
        });
      }
      return next().then(useWhole);
    }
    function useWhole(whole) {
      if (!partial) return;
      var placed = box.isConnected, before = partial.version, kept = calc.overallRows(whole), scoped = applyMarketScope(whole, kept);
      if (placed) { data.reply = whole; data.rows = kept; data.at = Date.now(); data.behind = 0; remember(ctx, data); }
      partial = null;
      reply = scoped.reply;
      markets = reply.markets || [];
      rows = scoped.rows;
      tally = tallyOf(rows, null);
      if (!placed) return;
      // 取的这一会儿又结算了一轮: 上面的合计、市场表也要跟着换。正在打字、开着小框或弹窗的先只换榜单, 别把它们关了
      if (whole.version !== before && !ui.typingIn(card) && !document.querySelector('.popover, .modal-back')) { ctx.redraw(); return; }
      if (box.classList.contains('is-waiting')) paint();          // 没在等的话, 眼前这几行整份里也是一样的, 不重画
      roundsPick.recount();
    }
    function waitWhole() {
      var note = waitNote(box, '正在取全部 ' + fmt.int(tally.accounts) + ' 个地址, 到了就按现在的条件排…');
      takeWhole().catch(function (error) {
        if (note.isConnected) failNote(box, '没取到全部地址: ' + ((error && error.message) || String(error)), waitWhole);
      });
    }
    var sortCache = { source: null, floor: null, key: null, dir: null, ranked: null, ranks: null };
    // 照什么画: 现在选的排法、门槛、第几页
    function chosen() { return { sort: state.sort, least: state.minVolume, pager: state.pager, held: false }; }
    // 手上这几名来的时候的样子: 新的还没到, 先这样画着
    function asBefore() {
      var has = partial.want, pages = Math.max(1, Math.ceil(rows.length / state.pager.size));
      return { sort: { key: has.sort, dir: has.dir }, least: has.least, pager: { page: Math.min(state.pager.page, pages), size: state.pager.size }, held: true };
    }
    // 照 how 的排法排好、照现在的条件挑好(手上只有前几名的, 排的就是这几名): lastList 是挑出来的, lastRanks 是名次
    function arrange(how) {
      // 名次照这个排法、在全部地址(成交额够门槛的)里排第几; 搜索、筛选只是挑出几行, 名次不变
      var floor = how.least * PB.MICRO;
      if (sortCache.source !== rows || sortCache.floor !== floor || sortCache.key !== how.sort.key || sortCache.dir !== how.sort.dir) {
        var pool = floor ? rows.filter(function (row) { return row.volume >= floor; }) : rows;
        sortCache.source = rows;
        sortCache.floor = floor;
        sortCache.key = how.sort.key;
        sortCache.dir = how.sort.dir;
        sortCache.ranked = calc.sortOverall(pool, how.sort.key, how.sort.dir);
        var nextRanks = Object.create(null);
        sortCache.ranked.forEach(function (row, index) { nextRanks[row.address.toLowerCase()] = index + 1; });
        sortCache.ranks = nextRanks;
      }
      var keep = new Set(how.held ? rows : filtered());
      lastList = sortCache.ranked.filter(function (row) { return keep.has(row); });
      lastRanks = sortCache.ranks;
    }
    function paint() {
      var want = wanted(ctx);
      ui.segSet(order, state.sort.key);
      if (!partial || covers(partial, want)) { fill(chosen()); return; }
      // 看板能直接给的(换了排法、翻到了后面)重新要一小份, 整页换; 要从全部地址里挑的取整份。没到之前原来的行淡着, 标题也还是原来的
      if (!box.firstChild) fill(asBefore());
      if (!want.enough) { waitWhole(); return; }
      waitNote(box);
      setTimeout(function () { if (box.isConnected) ctx.reload(); }, 0);
    }
    function fill(how) {
      var pager = how.pager;
      card.querySelector('.card-head h2').textContent = boardTitle(how.sort);
      arrange(how);
      var list = lastList, ranks = lastRanks, floor = how.least * PB.MICRO, count = how.held ? partial.brief.ranked : matches();
      box.classList.remove('is-waiting');
      exportBtn.disabled = !count;
      exportBtn.textContent = count < tally.accounts ? '导出筛选结果(' + fmt.int(count) + ')' : '导出 CSV';
      var pages = Math.max(1, Math.ceil(count / pager.size));
      if (pager.page > pages) pager.page = pages;
      var page = list.slice((pager.page - 1) * pager.size, pager.page * pager.size);
      PB.data.wantNames(page.map(function (row) { return row.address; }));
      PB.clear(box);
      if (!list.length) {
        var noMarketMatch = (marketFilter.interval || marketFilter.group) && !markets.length;
        box.appendChild(ui.empty(
          noMarketMatch ? '当前周期 / 大类筛选下没有匹配的市场' : (tally.accounts ? '没有对得上的地址' : when(reply) + '还没有成交'),
          noMarketMatch ? '点上方的"重置范围"恢复查看全部市场。' : (tally.accounts ? '换个搜索词, 或者把上面的筛选' + (floor || state.minRounds || state.maxRounds ? '、轮数或成交额门槛' : '') + '放宽。' : '看板还在拉各个市场的轮次, 过一会儿再看。')));
        return;
      }
      var top = Math.max.apply(null, page.map(function (row) { return Math.abs(row.pnl); }).concat([1]));
      var narrow = ui.narrowScreen();       // 手机上只留 名次 / 地址 / 总盈亏(下面一小行写几个市场), 一行不用横着滑
      var withDate = datesOf(reply).withDate, expectedDay = datesOf(reply).expectedDay;
      box.appendChild(ui.table({
        columns: [
          { key: 'rank', title: '#', tip: '按现在的排法在全部地址里排第几(设了成交额门槛时, 不到门槛的不排)', cell: function (row) { return fmt.int(ranks[row.address.toLowerCase()]); } },
          { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: !narrow, cell: function (row) {
            return ui.address(row.address, narrow ? { link: false, star: false, tag: false } : { link: false });
          } },
          { key: 'pnl', title: '总盈亏', sort: true, tip: '所有市场加起来(含手续费和返佣)', cell: function (row) {
            if (narrow) {
              // 手机上: 盈亏下面一小行写玩了几个市场、最后交易时间、盈亏最多的那一个
              var first = row.markets[0], roi = roiOf(row);
              var lastInfo = row.last > 0 ? fmt.lastTrade(row.last, PB.meta.utcOffset || 0, withDate, expectedDay) : null;
              return h('span', { class: 'pnl-stack' }, ui.pnl(row.pnl), h('small', { class: 'muted' }, (roi == null ? '' : 'ROI ' + fmt.signedPct(roi, 1) + ' · ') + row.markets.length + ' 个市场' + (lastInfo ? ' · ' + lastInfo.text : '')),
                first && row.markets.length > 1 ? h('small', { class: 'muted' }, shortName(first) + ' ' + fmt.signed(first.pnl)) : null);
            }
            return h('span', { class: 'nowrap' }, ui.mini(Math.abs(row.pnl) / top, row.pnl >= 0 ? 'bg-gain' : 'bg-loss'), ' ', ui.pnl(row.pnl));
          } },
          narrow ? null : { key: 'roi', title: 'ROI', sort: true, tip: '净盈亏 ÷ 投入: 投进去的钱赚(亏)了百分之几。投入是买入花掉的钱(卖出的份额比买入多的, 铸造的本金也算), 各个市场加起来', cell: function (row) { return roiCell(row); } },
          narrow ? null : { key: 'volume', title: '成交额', sort: true, cell: function (row) { return fmt.usd(row.volume, 0); } },
          narrow ? null : { key: 'rounds', title: '轮数', sort: true, cell: function (row) { return fmt.int(row.rounds); } },
          narrow ? null : { key: 'last', title: '最后交易', sort: true, tip: when(reply) + '内各市场最后一次成交的时间(精确到秒), 悬停看完整时间与距今多久', cell: function (row) {
            var info = fmt.lastTrade(row.last, PB.meta.utcOffset || 0, withDate, expectedDay);
            return h('span', { class: 'nowrap num' + (row.last > 0 ? '' : ' muted'), title: info.title || null }, info.text);
          } },
          narrow ? null : { key: 'rate', title: '胜率', sort: true, tip: '赚钱的轮次占它参与的轮次(各市场合起来)', cell: function (row) { return fmt.pct(winRate(row), 0); } },
          narrow ? null : { key: 'markets', title: '市场', sort: true, tip: '玩过几个市场; 后面列出盈亏最多(绝对值)的几个', align: 'left', cls: 'left', cell: function (row) {
            var shown = row.markets.slice(0, CHIPS_SHOWN), rest = row.markets.length - shown.length;
            return h('span', { class: 'chips' }, h('b', { class: 'market-count', title: '玩过 ' + row.markets.length + ' 个市场' }, row.markets.length), shown.map(chip),
              rest > 0 ? h('span', { class: 'muted', title: '还有 ' + rest + ' 个市场, 点这一行看全部' }, '+' + rest) : null);
          } }
        ].filter(Boolean),
        rows: page,
        sort: how.sort,
        onSort: function (key) { setSort(key, state.sort.key === key && state.sort.dir === 'desc' ? 'asc' : 'desc'); },
        onRow: function (row) { PB.go('/all/' + row.address + spanQuery(ctx)); }
      }));
      if (count > pager.size || pager.page > 1) box.appendChild(ui.pager(count, pager, paint));
    }
    // 标题跟着排法: 按总盈亏是"谁在赚钱"(倒过来是"谁亏得最多"), 按成交额是"谁的成交额最大"
    function boardTitle(sort) {
      var key = sort.key, up = sort.dir === 'asc', tag = '(' + scopeSuffix() + ')';
      if (key === 'pnl') return (up ? '谁亏得最多' : '谁在赚钱') + tag;
      if (key === 'volume') return (up ? '成交额最小的' : '谁的成交额最大') + tag;
      if (key === 'roi') return (up ? 'ROI 最低的' : '谁的 ROI 最高') + tag;
      if (key === 'last') return (up ? '最早活跃的' : '最近刚交易的') + tag;
      return '地址排行' + tag;
    }
    var topNBtn = h('button', {
      class: 'btn small', type: 'button',
      title: '按指定市场/标的与自定义日期批量提取每天前 N 名，支持导出多日 Top N CSV 或导入观察列表'
    }, '按日 Top N 提取…');
    topNBtn.addEventListener('click', function () {
      if (!PB.openTopExtractor) return;
      var dates = reply.dates || [];
      var end = dates.length ? dates[dates.length - 1] : PB.today();
      var days = dates.length > 1 ? dates.length : 10;
      var pickedScope = 'all';
      if (state.market !== '' && markets[+state.market]) pickedScope = markets[+state.market].series;
      else if (marketFilter.group) pickedScope = 'group:' + marketFilter.group;
      PB.openTopExtractor({ scope: pickedScope, end: end, days: days, minRounds: state.minRounds, maxRounds: state.maxRounds });
    });
    exportBtn.classList.add('small');
    card = ui.card(boardTitle(state.sort), fmt.int(tally.accounts) + ' 个地址 · ' + fmt.int(tally.several) + ' 个玩了不止一个市场 · 点一行看它在各个市场的盈亏',
      h('div', { class: 'toolbar all-board-bar' }, order, search, scope, only, roundsPick.node, least), box);
    card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' }, topNBtn, exportBtn));
    card.takeWhole = soon;
    paint();
    return card;
  }

  // 整页
  function summary(tally, reply) {
    var markets = reply.markets || [];
    var volume = PB.sum(markets, marketVolume), net = PB.sum(markets, marketNet);
    var active = markets.filter(function (item) { return item.addresses > 0; }).length;
    // 其中开盘前成交的(看板给了才有): 占多少只算有分段成交额的轮次
    var withPre = markets.filter(function (item) { return item.pre != null; });
    var pre = PB.sum(withPre, function (item) { return item.pre; }), preBase = PB.sum(withPre, function (item) { return item.preBase || 0; });
    var preShareAll = preBase > 0 ? pre / preBase : null, busy = active + ' / ' + markets.length + ' 个市场有成交';
    var withResults = markets.some(hasResults);
    return h('div', { class: 'kpis' + (withResults ? ' kpis-all' : '') },
      ui.kpi('有成交的地址', fmt.int(tally.accounts), tally.won + ' 个赚 · ' + tally.lost + ' 个亏'),
      // 下面一行写其中开盘前成交的(和排行榜的"市场成交额"一样); 几个市场有成交挪到鼠标停上去看(下面各个市场的表里也有)
      ui.kpi('总成交额(USDT)', fmt.usd(volume, 0), withPre.length ? '盘前 ' + fmt.compact(pre) + ' · 占 ' + fmt.pct(preShareAll, 1) : busy, {
        title: '所有市场的市场成交额加起来: 每笔成交只算一次(吃单一侧), 和排行榜的"市场成交额"一样; ' + busy +
          (withPre.length ? '。其中开盘前成交的 ' + fmt.usd(pre) + ' USDT, 占 ' + fmt.pct(preShareAll, 1) + ': 每一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了' : '')
      }),
      ui.kpi('平台净收(USDT)', fmt.usd(net), volume > 0 ? '约占总成交额 ' + fmt.pct(net / volume, 2) + ' · 所有市场合计' : '全体净盈亏取负, 所有市场合计', {
        title: '所有市场全体地址净盈亏加起来再取负(按结算价值计, 已扣返佣), 与排行榜的"平台净收手续费"同口径'
      }),
      ui.kpi('玩了不止一个市场', fmt.int(tally.several) + ' 个地址', '在下面的榜单里可以只看它们'),
      withResults ? resultsKpi(markets, reply) : null);
  }
  // 所有市场(跟着上面选的周期 / 大类)已结算的各轮: 涨、跌、平各几轮, 各占多少。平局的能点开看是哪几轮:
  // 平局记录是到今天为止的几天, 从正在看的第一天算起; 30 天以前的那里看不到, 就不给点。看近 24 小时的, 打开的也是近 24 小时
  function resultsKpi(markets, reply) {
    var counts = RESULTS.map(function (one) { return PB.sum(markets, function (item) { return item[one.key] || 0; }); }), rounds = PB.sum(counts);
    var dates = reply.dates || [], back = dates.length ? calc.daysBetween(dates[0], PB.today()) + 1 : 0;
    var span = reply.hours ? reply.hours + 'h' : back >= 1 && back <= 30 ? back : null;
    var value = h('span', { class: 'result-sum' }, RESULTS.map(function (one, index) {
      var count = fmt.int(counts[index]), jump = null;
      if (one.key === 'tie' && counts[index] && span) {
        jump = h('button', { type: 'button', class: 'jump tie-jump', title: '打开平局记录, 看是哪几轮平局' }, count);
        jump.addEventListener('click', function () { PB.openTieLog(span, 'all'); });
      }
      return h('span', { class: 'nowrap' }, h('small', null, one.title), jump || count);
    }));
    return ui.kpi('已结算的 ' + fmt.int(rounds) + ' 轮', value, rounds ? RESULTS.map(function (one, index) { return one.title + ' ' + fmt.pct(counts[index] / rounds, 1); }).join(' · ') : when(reply) + '还没有结算的轮次', {
      cls: 'kpi-results', title: '所有市场已结算的轮次加起来: 涨是收盘价比开盘价高(Up 赢), 跌是比开盘价低(Down 赢), 平是一样(平局, 两边每份各兑 0.5)。下面各个市场的表里有每个市场的'
    });
  }

  PB.views.all = {
    title: '全部市场',
    usesRange: true,
    usesRolling: true,
    allMarkets: true,          // 日期条右边不放"已结算几轮"(那是正在看的一个市场的), 各市场的进度在页面里
    // { reply 要画的这一份, rows 换成对象的各行(画的时候算), at 什么时候要到的, tries 又问过几次,
    //   behind 看板还在算新的, 先画着上一份: 还有几个市场没算完 }
    load: function (ctx) {
      return latest(ctx).then(function (reply) {
        var late = pendingMarkets(reply), old = late ? lately(ctx) : null;
        return old ? { reply: old.reply, at: old.at, tries: 0, behind: late } : { reply: reply, at: Date.now(), tries: 0, behind: 0 };
      }, function (error) {
        if (!stale()) throw error;
        // 页面最上面会出来一条横幅; 换排法、翻页的人正看着榜单(手机上看不到横幅), 榜单上也写一句
        var text = '刚选的范围或排法没取到(' + ((error && error.message) || String(error)) + '), 先留着换之前的', box = drawn.node.querySelector('.all-board.is-waiting');
        if (box && wanted(ctx).enough) failNote(box, text, function () { waitNote(box); ctx.reload(); });
        throw new Error(text);
      });
    },
    // 名字、标记到了: 正等着换成刚选的范围、排法就不用重画(手上还是换之前的几名), 新的到了带着名字一起画
    repaint: function () { return stale(); },
    draw: function (root, data, ctx) {
      var rawReply = data.reply, rawRows = data.rows || (data.rows = calc.overallRows(rawReply)), brief = rawReply.brief || null;
      var filterBar = scopeFilterBar(rawReply, ctx);
      var scoped = applyMarketScope(rawReply, rawRows), reply = scoped.reply, rows = scoped.rows, tally = tallyOf(rows, brief);
      var address = PB.isAddress(ctx.arg) ? ctx.arg : null;
      var waiting = data.behind || pendingMarkets(rawReply);
      remember(ctx, data);
      var scopeNote = scoped.active
        ? '已筛选: ' + [marketFilter.interval ? intervalLabel(marketFilter.interval) : '', marketFilter.group ? groupLabel(marketFilter.group) : ''].filter(Boolean).join(' · ') +
          '(' + (reply.markets || []).length + ' / ' + (rawReply.markets || []).length + ' 个市场) · '
        : '看板管的 ' + (rawReply.markets || []).length + ' 个市场合起来: ';
      var daily = (reply.markets || []).some(function (item) { return item.interval === 86400; });     // 一天一轮的: 过去 24 小时里收盘的正好一轮
      root.appendChild(h('div', { class: 'page-head' }, h('div', null, h('h1', null, '全部市场'),
        h('div', { class: 'sub' }, scopeNote + rangeText(rawReply) + (rawReply.hours ? '里收盘的轮次' + (daily ? '(日盘算最近收盘的一轮)' : '') + ',' : '') + ' 每个地址赚了多少、玩过哪几个市场'))));
      var stack = h('div', { class: 'stack' });
      root.appendChild(stack);
      drawn = { data: data, ctx: ctx, node: stack };
      var topRow = h('div', { class: 'all-top-row' }, filterBar, finder(ctx, address));
      stack.appendChild(h('div', { class: 'card all-top-card' }, topRow,
        waiting ? h('p', { class: 'note', role: 'status' }, data.behind
          ? '刚收盘的几轮看板正在整理(还有 ' + waiting + ' 个市场), 好了自动换上; 下面先是 ' + calc.keptAt(data.at, PB.meta.utcOffset || 0, PB.now()) + ' 的数…'
          : '还有 ' + waiting + ' 个市场的数据看板正在整理, 好了自动补上…') : null));
      if (address) {
        PB.data.wantNames([address]);
        var own = standing(address, rawReply, rows);
        stack.appendChild(personCard(own.person, address, own.place, tally.accounts, reply, ctx, own.volumePlace));
      }
      stack.appendChild(summary(tally, reply));
      // 各个市场的成交额放在地址榜单上面: 一眼看出今天哪个市场最热
      stack.appendChild(marketsCard(reply, ctx));
      var board = boardCard(rows, reply, ctx, data, tally);
      stack.appendChild(board);
      if (brief && !waiting && !ui.phoneScreen()) setTimeout(board.takeWhole, 0);        // 等这一页放上去、画出来以后
      // 还在整理的市场: 过一会儿再要, 有了就整页重画(正在打字的话等一等, 不打断)。看 stack 在不在页面上:
      // root 只是个临时的盒子, 画好以后里面的东西才挪进页面, 它自己一直不在页面上
      if (waiting && data.tries < POLL_TRIES) {
        var again = function () {
          if (!stack.isConnected) return;
          var focused = document.activeElement;
          if (focused && stack.contains(focused) && /^(INPUT|SELECT|TEXTAREA)$/.test(focused.tagName)) { setTimeout(again, POLL_MS); return; }
          latest(ctx).then(function (next) {
            if (!stack.isConnected) return;
            data.tries++;
            if (!covers(next, wanted(ctx))) { setTimeout(again, POLL_MS); return; }        // 等的时候换了排法: 这一份对不上了, 照新选的再要
            // 先画着上一份的, 等齐了再换; 等了 HOLD_TRIES 次还不齐, 就先用没齐的
            if (data.behind && pendingMarkets(next) && data.tries < HOLD_TRIES) { setTimeout(again, POLL_MS); return; }
            data.reply = next; data.rows = null; data.at = Date.now(); data.behind = 0;
            ctx.redraw();
          }, function () { if (stack.isConnected) { data.tries++; setTimeout(again, POLL_MS * 3); } });
        };
        setTimeout(again, POLL_MS);
      }
    }
  };
})();
