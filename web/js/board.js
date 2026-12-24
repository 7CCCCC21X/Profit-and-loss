// 排行榜: 所选日期里每个地址的盈亏排名, 可以搜索、筛选、换榜单、导出。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var saved = PB.store.get('board', {});
  // 默认不显示的列。加了 ROI(净盈亏 ÷ 投入, 排在净盈亏后面)以后, "利润率"(净盈亏 ÷ 成交额, 没卖出过的地址两个数一样)默认收起来;
  // 以前存过"显示哪些列"的浏览器也照这样挪一次(saved.roi 记着挪过了), 想看的在"显示列"里勾回来;
  // v3 默认放开"最后交易"(last), 老浏览器自动显示一次, 若用户之后在"显示列"手动关掉则保持隐藏
  var hiddenColumns = saved.hidden ? saved.hidden.slice() : ['margin', 'fees', 'rebates', 'stake', 'perRound'];
  if (saved.hidden && !saved.roi && hiddenColumns.indexOf('margin') < 0) hiddenColumns = hiddenColumns.concat(['margin']);
  if (!PB.store.get('board-cols-v2', false) && hiddenColumns.indexOf('capReturn') < 0) hiddenColumns = hiddenColumns.concat(['capReturn']);
  if (!PB.store.get('board-cols-v3', false)) hiddenColumns = hiddenColumns.filter(function (key) { return key !== 'last'; });
  var state = {
    preset: 'profit', sort: 'pnl', dir: 'desc', page: 1, size: saved.size || 50,
    quick: 'all', query: '', minRounds: 0, maxRounds: 0, minDir: 0, minVolume: 0, maxVolume: 0,
    minPnl: null, maxPnl: null, minAvgBuy: null, maxAvgBuy: null, minMaker: null, maxMaker: null,
    role: 'all', kind: 'all', band: -1, api: 'all', sure: false, who: 'kind',
    hidden: hiddenColumns
  };
  var SAVED_VIEWS_MAX = 12;
  var savedViews = (function () {
    var raw = PB.store.get('board-views', []);
    return Array.isArray(raw) ? raw.filter(function (v) { return v && typeof v.name === 'string' && v.name.trim() && v.cfg && typeof v.cfg === 'object'; }).slice(0, SAVED_VIEWS_MAX) : [];
  })();
  function persistViews() { PB.store.set('board-views', savedViews.slice(0, SAVED_VIEWS_MAX)); }
  var activeViewName = '';
  // "市场概况"展开着没有, 记在本机。默认收起: 打开就先看到榜单(展开着的时候榜单在三张图下面, 电脑上要往下滚一屏多)。两种屏幕各记各的。
  // 以前宽屏默认展开, 而且没点过也会记成"展开着"(saved.overview), 分不清是不是自己点的: 不认它, 从收起重新记
  function phoneScreen() { return !!(window.matchMedia && window.matchMedia('(max-width: 760px)').matches); }
  var overviewWide = saved.overviewWide === true, overviewPhone = saved.overviewPhone === true;
  var overviewOpen = phoneScreen() ? overviewPhone : overviewWide;
  var trendMetric = calc.TREND_METRICS.indexOf(saved.trend) >= 0 ? saved.trend : 'net';     // 30 天走势看哪一项(记在本机)
  // "谁在赚钱"那张表按哪一列排(点表头选的, 记在本机; 没选过就是本来的顺序)
  var whoSort = saved.whoSort && calc.GROUP_SORTS.indexOf(saved.whoSort.key) >= 0 && (saved.whoSort.dir === 'asc' || saved.whoSort.dir === 'desc')
    ? { key: saved.whoSort.key, dir: saved.whoSort.dir } : null;
  function persist() {
    PB.store.set('board-cols-v2', true);
    PB.store.set('board-cols-v3', true);
    PB.store.set('board', { size: state.size, hidden: state.hidden, roi: true, overviewWide: overviewWide, overviewPhone: overviewPhone, trend: trendMetric, whoSort: whoSort });
  }

  var PRESETS = [
    { key: 'profit', label: '盈利榜', sort: 'pnl', dir: 'desc', minRounds: 0, minVolume: 0, tip: '按净盈亏从高到低' },
    { key: 'loss', label: '亏损榜', sort: 'pnl', dir: 'asc', minRounds: 0, minVolume: 0, tip: '按净盈亏从低到高' },
    { key: 'winrate', label: '胜率榜', sort: 'winRate', dir: 'desc', minRounds: 30, minVolume: 0, tip: '至少参与 30 轮, 按胜率排' },
    // 门槛按"有效方向"(押了一边: 买得多的那边)的次数算, 不按参与轮数: 参与 36 轮、只有 1 轮押了方向的, 不该拿 100% 排在前面
    { key: 'direction', label: '方向榜', sort: 'dirRate', dir: 'desc', minRounds: 0, minDir: 30, minVolume: 0, tip: '至少 30 轮押了方向(买得多的一边), 按方向胜率排: 找方向判断准的地址' },
    { key: 'roi', label: 'ROI 榜', sort: 'roi', dir: 'desc', minRounds: 10, minVolume: 1000, tip: '至少 10 轮、成交额 1000 以上, 按 ROI(净盈亏 ÷ 投入)从高到低排: 找本金用得最有效的地址' },
    { key: 'volume', label: '成交额榜', sort: 'volume', dir: 'desc', minRounds: 0, minVolume: 0, tip: '按成交额从高到低' },
    { key: 'steady', label: '稳定榜', sort: 'days', dir: 'desc', minRounds: 30, minVolume: 0, multi: true, tip: '看多天时才有: 按盈利的天数排, 找天天都赚的地址(至少 30 轮)' }
  ];

  // 以前的"利润率榜"(list=margin 的旧链接)现在是 ROI 榜
  function presetOf(key) {
    if (key === 'margin') key = 'roi';
    return PRESETS.filter(function (preset) { return preset.key === key; })[0] || null;
  }
  var NO_PRESET = {
    sort: 'pnl', dir: 'desc', minRounds: 0, maxRounds: 0, minDir: 0, minVolume: 0, maxVolume: 0,
    minPnl: null, maxPnl: null, minAvgBuy: null, maxAvgBuy: null, minMaker: null, maxMaker: null
  };
  var QUICKS = ['all', 'watch', 'win', 'lose'], ROLES = ['all', 'taker', 'mixed', 'maker', 'pure'];
  var QUICK_ALL = ['all', 'watch', 'remark', 'anomaly', 'win', 'lose'];
  var ROUNDS = [0, 5, 10, 30, 50, 100, 200], MAX_ROUNDS = [0, 5, 10, 20, 50, 100], VOLUMES = [0, 100, 1000, 10000, 100000], DIRS = [0, 10, 30, 50, 100];
  var QUICK_NAMES = { watch: '只看观察列表', remark: '只看已备注', anomaly: '只看异常异动', win: '只看盈利的', lose: '只看亏损的' };
  var ROLE_NAMES = { taker: '吃单为主', mixed: '两种都有', maker: '挂单为主(也主动吃过单)', pure: '只挂单(一笔主动吃单都没有)' };
  var API_NAMES = { api: '只看 API 用户', human: '只看非 API 用户' }, API_PARAMS = { api: 'yes', human: 'no' };
  function bandOf(key) { for (var i = 0; i < calc.BUCKETS.length; i++) if (calc.BUCKETS[i].key === key) return i; return -1; }
  // 备注里是不是已经有这段话了。填的是一个 #标签 时整个标签对上才算(有 #低频狙击 不等于有 #低频; 不分大小写);
  // 填的是一句话的照旧看包含不包含
  function hasNoteTag(note, text) {
    text = String(text);
    if (!/^#[\u4e00-\u9fa5A-Za-z0-9_-]{1,20}$/.test(text)) return String(note || '').indexOf(text) >= 0;
    var want = text.slice(1).toLowerCase(), re = /#([\u4e00-\u9fa5A-Za-z0-9_-]{1,20})/g, m;
    while ((m = re.exec(String(note || '')))) if (m[1].toLowerCase() === want) return true;
    return false;
  }
  // "只看明显超出误差的"(见 calc.clearEdge): 以前导出的快照里没有算误差的那几列, 就没有这个开关
  function canTell() { return PB.R.oversold != null; }
  function parseOptNum(raw, min, max) {
    if (raw == null || raw === '') return null;
    var text = String(raw).trim();
    // 数字输入框给的可能是 .35、5.、1e3 这样的写法, 都算数(以前只认 0.35 这种, 别的当成没填, 筛选悄悄没了)
    if (!text) return null;
    var num = Number(text);
    if (!isFinite(num)) return null;
    if (min != null && num < min) num = min;
    if (max != null && num > max) num = max;
    return num;
  }
  function parsePosVol(raw) {
    var n = parseOptNum(raw, 0, 1e9);
    return n != null && n > 0 ? Math.round(n) : 0;
  }
  function hasAdvRanges() {
    return state.maxVolume > 0 || state.minPnl != null || state.maxPnl != null ||
      state.minAvgBuy != null || state.maxAvgBuy != null || state.minMaker != null || state.maxMaker != null ||
      (state.minVolume > 0 && VOLUMES.indexOf(state.minVolume) < 0);
  }
  function advCount() {
    return [
      state.minPnl != null || state.maxPnl != null,
      state.minAvgBuy != null || state.maxAvgBuy != null,
      state.maxVolume > 0 || (state.minVolume > 0 && VOLUMES.indexOf(state.minVolume) < 0),
      state.minMaker != null || state.maxMaker != null
    ].filter(Boolean).length;
  }

  // ---------- 榜单和筛选写进网址 ----------
  // 刷新页面不丢, 链接发给别人打开是同一张榜; 看完一个地址后退回来还是原来的那一页。
  // 只写和默认不一样的: list 榜单(自己点表头排过序、改过条件的写 -), sort / dir 排序和 rounds 至少几轮、maxrounds 最多几轮、vol 最低成交额
  // (和榜单本身的不一样时才写), show 快速筛选, kind 交易类型, role 成交方式, pnl 盈亏分布的哪一档, api 是不是 API 用户(yes / no),
  // sure=1 只看明显超出误差的, page 第几页。搜的字只留在这个页面里, 不写进网址
  function boardParams() {
    var base = presetOf(state.preset) || NO_PRESET, out = {};
    if (state.preset !== 'profit') out.list = state.preset || '-';
    if (state.sort !== base.sort || state.dir !== base.dir) { out.sort = state.sort; out.dir = state.dir; }
    if (state.minRounds !== base.minRounds) out.rounds = state.minRounds;
    if (state.maxRounds) out.maxrounds = state.maxRounds;
    if (state.minDir !== (base.minDir || 0)) out.dirs = state.minDir;
    if (state.minVolume !== base.minVolume) out.vol = state.minVolume;
    if (state.maxVolume) out.maxvol = state.maxVolume;
    if (state.minPnl != null) out.minpnl = state.minPnl;
    if (state.maxPnl != null) out.maxpnl = state.maxPnl;
    if (state.minAvgBuy != null) out.minbuy = state.minAvgBuy;
    if (state.maxAvgBuy != null) out.maxbuy = state.maxAvgBuy;
    if (state.minMaker != null) out.minmk = state.minMaker;
    if (state.maxMaker != null) out.maxmk = state.maxMaker;
    if (state.quick !== 'all') out.show = state.quick;
    if (state.kind !== 'all') out.kind = state.kind;
    if (state.role !== 'all') out.role = state.role;
    if (state.band >= 0) out.pnl = calc.BUCKETS[state.band].key;
    if (state.api !== 'all') out.api = API_PARAMS[state.api];
    if (state.sure) out.sure = 1;
    if (state.page > 1) out.page = state.page;
    return out;
  }
  function paramsKey(params) { return Object.keys(params).sort().map(function (key) { return key + '=' + params[key]; }).join('&'); }
  // 网址里的(认不得的值不管, 当没写), 写进 state, 返回它
  function readParams(params, state) {
    var preset = params.list === '-' ? null : presetOf(params.list || 'profit') || presetOf('profit'), base = preset || NO_PRESET;
    Object.assign(state, {
      preset: preset ? preset.key : '', sort: base.sort, dir: base.dir, minRounds: base.minRounds, maxRounds: 0, minDir: base.minDir || 0, minVolume: base.minVolume, maxVolume: 0,
      minPnl: null, maxPnl: null, minAvgBuy: null, maxAvgBuy: null, minMaker: null, maxMaker: null,
      quick: 'all', kind: 'all', role: 'all', band: -1, api: 'all', sure: params.sure === '1' && canTell(), page: 1
    });
    if (/^[a-zA-Z]{1,12}$/.test(params.sort || '')) { state.sort = params.sort; state.dir = params.dir === 'asc' ? 'asc' : 'desc'; }
    if (params.rounds != null && /^\d{1,5}$/.test(String(params.rounds))) state.minRounds = +params.rounds;
    if (params.maxrounds != null && /^[1-9]\d{0,4}$/.test(String(params.maxrounds))) state.maxRounds = +params.maxrounds;
    if (state.minRounds > 0 && state.maxRounds > 0 && state.minRounds > state.maxRounds) {
      var swap = state.minRounds; state.minRounds = state.maxRounds; state.maxRounds = swap;
    }
    if (params.dirs != null && DIRS.indexOf(+params.dirs) >= 0) state.minDir = +params.dirs;
    if (params.vol != null && /^\d{1,9}$/.test(String(params.vol))) state.minVolume = +params.vol;
    if (params.maxvol != null && /^[1-9]\d{0,8}$/.test(String(params.maxvol))) state.maxVolume = +params.maxvol;
    if (state.minVolume > 0 && state.maxVolume > 0 && state.minVolume > state.maxVolume) {
      var sv = state.minVolume; state.minVolume = state.maxVolume; state.maxVolume = sv;
    }
    state.minPnl = parseOptNum(params.minpnl, -1e8, 1e8);
    state.maxPnl = parseOptNum(params.maxpnl, -1e8, 1e8);
    if (state.minPnl != null && state.maxPnl != null && state.minPnl > state.maxPnl) {
      var sp = state.minPnl; state.minPnl = state.maxPnl; state.maxPnl = sp;
    }
    state.minAvgBuy = parseOptNum(params.minbuy, 0, 1);
    state.maxAvgBuy = parseOptNum(params.maxbuy, 0, 1);
    if (state.minAvgBuy != null && state.maxAvgBuy != null && state.minAvgBuy > state.maxAvgBuy) {
      var sb = state.minAvgBuy; state.minAvgBuy = state.maxAvgBuy; state.maxAvgBuy = sb;
    }
    state.minMaker = parseOptNum(params.minmk, 0, 100);
    state.maxMaker = parseOptNum(params.maxmk, 0, 100);
    if (state.minMaker != null && state.maxMaker != null && state.minMaker > state.maxMaker) {
      var sm = state.minMaker; state.minMaker = state.maxMaker; state.maxMaker = sm;
    }
    if (QUICK_ALL.indexOf(params.show) >= 0) state.quick = params.show;
    if (calc.STYLE_KINDS.indexOf(params.kind) >= 0) state.kind = params.kind;
    if (ROLES.indexOf(params.role) >= 0) state.role = params.role;
    state.band = bandOf(params.pnl);
    if (params.api === 'yes') state.api = 'api'; else if (params.api === 'no') state.api = 'human';
    if (/^[1-9]\d{0,4}$/.test(params.page || '')) state.page = +params.page;
    return state;
  }
  var written = null;          // 网址里现在写着的(上一次写进去的, 或者从网址读进来的)
  function writeParams() {
    var params = boardParams(), key = paramsKey(params);
    if (key === written) return;
    written = key;
    PB.setParams(params);
  }

  var kindTag = ui.kindTag;    // 交易类型的小标签(对手方页也用)
  function kindOf(range, row) { return range.styleOf(row).verdict.kind; }

  function columns(range) {
    var R = PB.R;
    var list = [
      { key: 'kind', title: '类型', align: 'left', cls: 'left', tip: '按成交行为推断像哪类交易者(做市商、散户……), 不是平台标的身份; 淡的是轮数太少、仅供参考。点地址进去看依据',
        value: function (r) { return calc.STYLE_KINDS.indexOf(kindOf(range, r)); }, cell: function (r) { return kindTag(range, r); } },
      { key: 'pnl', title: '净盈亏', tip: '所选日期内已结算轮次的盈亏合计, 手续费和返佣都算在内', value: function (r) { return r[R.pnl]; }, cell: function (r) { return ui.pnl(r[R.pnl]); } },
      { key: 'roi', title: 'ROI', tip: '净盈亏 ÷ 投入: 投进去的钱赚(亏)了百分之几。投入就是买入花掉的钱; 卖出的份额比买入多的(先铸造再卖的做市地址, 带 * 的)把铸造的本金也算进投入。没有买入的写 –',
        value: function (r) { return range.roi(r); }, cell: function (r) { return ui.roi(r[R.pnl], range.stakeOf(r)); } },
      { key: 'rounds', title: '轮数', tip: '参与并已结算的轮数', value: function (r) { return r[R.rounds]; }, cell: function (r) { return fmt.int(r[R.rounds]); } },
      { key: 'last', title: '最后交易', tip: '所选日期内最后一次成交的时间(精确到秒), 悬停看完整时间与距今多久, 点表头可按最近交易排序', value: function (r) { return r[R.last] || null; }, cell: function (r) {
        var ts = r[R.last], expectedDay = !range.multi && !range.rolling && range.dates.length === 1 ? range.dates[0] : null;
        var info = fmt.lastTrade(ts, range.offsetFor(ts), range.multi || range.rolling, expectedDay);
        return h('span', { class: 'nowrap num' + (ts > 0 ? '' : ' muted'), title: info.title || null }, info.text);
      } },
      { key: 'winRate', title: '胜率', tip: '盈利的轮数 ÷ 参与的轮数', value: calc.winRate, cell: function (r) { return fmt.pct(calc.winRate(r)); } },
      { key: 'dirRate', title: '方向胜率', tip: '净方向押对的轮数 ÷ 有净方向的轮数, 后面写着押中几次 / 有效几次(样本少的别太当真)。只看方向判断准不准, 不管仓位大小', value: calc.dirRate, cell: function (r) {
        var rate = calc.dirRate(r);
        return rate == null ? '–' : h('span', null, fmt.pct(rate), h('small', { class: 'muted dir-count' }, ' ' + fmt.int(r[R.dir_wins]) + '/' + fmt.int(r[R.dir_rounds])));
      } },
      { key: 'edge', title: '超额胜率', tip: '合计毛利(未扣手续费) ÷ 一共买了多少份: 平均每买 1 份, 比成交价多拿回多少。一直拿到结算的, 就是按份数算的"押中几成 − 均买价"。后面的 ± 是误差, 光凭运气也会差这么多; 没超过误差、样本少(不到 ' + calc.EDGE.rounds + ' 轮)的不上颜色。从大到小排: 先是超出误差的(按超出多少), 再是看不出来的, 样本少的放在最后', value: calc.edgeRank, cell: function (r) {
        var e = calc.edgeOf(r);
        return e == null ? h('span', { class: 'muted' }, '–') : h('span', { class: 'nowrap ' + (e.level === 'good' ? 'gain' : e.level === 'bad' ? 'loss' : '') },
          fmt.signedPct(e.mean, 1), h('small', { class: 'muted dir-count' }, ' ±' + fmt.pct(calc.EDGE.sigma * e.error, 1)));
      } },
      { key: 'pf', title: '盈亏比', tip: '盈利轮次的总盈利 ÷ 亏损轮次的总亏损, 大于 1 才是赚的', value: calc.profitFactor, cell: function (r) { return fmt.ratio(calc.profitFactor(r)); } },
      { key: 'volume', title: '成交额', tip: '买入额 + 卖出额', value: calc.volume, cell: function (r) { return fmt.usd(calc.volume(r)); } },
      { key: 'buy', title: '买入额', tip: '买入花掉的 USDT', value: calc.buy, cell: function (r) { return fmt.usd(calc.buy(r)); } },
      { key: 'sell', title: '卖出额', tip: '卖出的成交金额(未扣手续费)', value: calc.sell, cell: function (r) { return fmt.usd(calc.sell(r)); } },
      { key: 'preBuy', title: '盘前买入', tip: '开盘前买入的金额(这一轮的市场开盘以前就能下单: 早早挂着的单在开盘前被吃了, 或者开盘前主动买的), 后面是占它全部买入的多少。'
          + '开盘前卖出的很少, 没算在内。点表头按它从多到少排, 再点一次从少到多; 开盘前一笔都没买的写 –, 两种排法都在最后',
        value: function (r) { return r[R.buy_pre] > 0 ? r[R.buy_pre] : null; }, cell: function (r) {
          var pre = r[R.buy_pre], buy = calc.buy(r);
          return pre > 0 ? h('span', { class: 'nowrap' }, fmt.usd(pre), ' ', h('span', { class: 'muted' }, fmt.part(buy > 0 ? pre / buy : null, 0))) : h('span', { class: 'muted' }, '–');
        } },
      { key: 'avgBuy', title: '均买价', tip: '买入金额 ÷ 买入份额。接近 0.5 多是开盘就进, 接近 1 多是临收盘追确定性', value: calc.avgBuy, cell: function (r) { return fmt.price(calc.avgBuy(r)); } },
      { key: 'margin', title: '利润率', tip: '净盈亏 ÷ 成交额(买入额 + 卖出额)。没卖出过的地址和 ROI 一样; 买了又卖的, 成交额把本金算了两遍, 这个数比 ROI 小', value: calc.margin, cell: function (r) { return fmt.pct(calc.margin(r)); } },
      { key: 'maker', title: '挂单占比', tip: '挂单(maker)成交额 ÷ 成交额; 剩下的是主动吃单(主动买、主动卖)。100% 是一笔主动吃单都没有; 高的多是做市地址',
        value: calc.makerShare, cell: function (r) { return calc.takerVolume(r) === 0 ? h('span', { title: '全是挂单成交, 一笔主动吃单都没有' }, fmt.pct(1)) : fmt.part(calc.makerShare(r)); } },
      { key: 'fees', title: '手续费', tip: '付出的手续费', value: function (r) { return r[R.fees]; }, cell: function (r) { return fmt.usd(r[R.fees]); } },
      { key: 'rebates', title: '返佣', tip: '挂单拿到的返佣', value: function (r) { return r[R.rebates]; }, cell: function (r) { return fmt.usd(r[R.rebates]); } },
      { key: 'stake', title: '每轮买入', tip: '买入额 ÷ 轮数', value: calc.stake, cell: function (r) { return fmt.usd(calc.stake(r)); } },
      { key: 'capReturn', title: '仓位回报', tip: '净盈亏 ÷ 每轮平均买入额: 衡量单轮平均本金撬动了多少倍净盈亏(可在"显示列"中开关)', value: calc.capReturn, cell: function (r) {
        var v = calc.capReturn(r);
        if (v == null) return h('span', { class: 'muted' }, '–');
        var text = fmt.num(Math.abs(v), 2);
        var zero = Number(text.replace(/,/g, '')) === 0;
        return h('span', { class: zero ? '' : ui.tone(v) }, (zero ? '' : v > 0 ? '+' : '-') + text + '×');
      } },
      { key: 'perRound', title: '每轮盈亏', tip: '净盈亏 ÷ 轮数', value: calc.perRound, cell: function (r) { var v = calc.perRound(r); return v == null ? '–' : ui.pnl(v); } },
      { key: 'lean', title: '方向偏好', align: 'left', cls: 'left', tip: '买入金额里 Up 和 Down 各占多少; 按 Up 的占比排序', value: calc.upShare, cell: function (r) { return ui.leanBar(r[R.buy_a], r[R.buy_b]); } },
      { key: 'phases', title: '入场时间', align: 'center', cls: 'center', tip: '买入金额在一轮里的时间分布: 灰色是开盘前, 后面每根是一段(一轮 ' + PB.roundSpan() + ', 每段 ' + PB.spanText((PB.meta.interval || 300) / 5) + '); 按最后两段的占比排序', value: calc.lateShare, cell: function (r) { return ui.phaseBars(calc.phases(r)); } }
    ];
    if (range.multi) {
      list.push({ key: 'days', title: '盈利天数', tip: '盈利的天数 / 有成交的天数', value: calc.daysWon, cell: function (r) { return calc.daysWon(r) + ' / ' + calc.daysActive(r); } });
      list.push({ key: 'trend', title: '每日盈亏', align: 'center', cls: 'center', tip: '所选日期里每天的盈亏', fixed: true, cell: function (r) {
        return PB.charts.spark(range.daily(r[0]), { width: Math.max(40, Math.min(120, range.days.length * 10)) });
      } });
    }
    // 手机上横着放不下几列: 先看净盈亏、ROI 和轮数, "类型"挪到它们后面
    if (PB.narrow()) list.splice(3, 0, list.shift());
    return list;
  }

  // ---------- 筛选与排序 ----------
  // 筛过、排过的结果记着, 条件没变就不再算。搜的字也对着名字搜, 所以名字变了(查到了昵称、改了备注名)要重算;
  // 只看观察列表时, 列表变了要重算(换了一个地址, 个数不变, 光看个数看不出来)
  // 按"是不是 API 用户"筛的时候, 标记是陆续查到的, 查到了新的也要重算
  var listCache = { key: null, rows: null }, namesSeen = 0, watchSeen = 0, flagsSeen = 0, anomSeen = 0;
  PB.on('names', function () { namesSeen++; });
  PB.on('watch', function () { watchSeen++; });
  PB.on('flags', function () { flagsSeen++; });
  PB.on('anomalybadges', function () {
    anomSeen++;
    if (live() && state.quick === 'anomaly') { drawTable(); drawChips(); }
  });
  // 有没有在筛: 没有的话榜单就是全部地址
  function filtering(s) {
    return s.quick !== 'all' || !!s.query.trim() || !!s.minRounds || !!s.maxRounds || !!s.minDir || !!s.minVolume || !!s.maxVolume ||
      s.minPnl != null || s.maxPnl != null || s.minAvgBuy != null || s.maxAvgBuy != null || s.minMaker != null || s.maxMaker != null ||
      s.role !== 'all' || s.kind !== 'all' || s.band >= 0 || s.api !== 'all' || s.sure;
  }
  function listRows(range, cols) {
    var key = [range.key, state.sort, state.dir, state.quick, state.query, state.minRounds, state.minDir, state.minVolume, state.role, state.kind, state.band, state.api,
      state.query.trim() ? namesSeen + '/' + watchSeen : '', state.quick === 'watch' ? watchSeen : '', state.api !== 'all' ? flagsSeen : ''].join('~');
    if (state.quick === 'remark') key += '~r:' + namesSeen + '/' + watchSeen;
    if (state.quick === 'anomaly') key += '~a:' + anomSeen;
    if (state.maxRounds) key += '~mx:' + state.maxRounds;
    if (state.sure) key += '~sure';
    var advOn = state.maxVolume > 0 || state.minPnl != null || state.maxPnl != null ||
      state.minAvgBuy != null || state.maxAvgBuy != null || state.minMaker != null || state.maxMaker != null;
    if (advOn) key += '~adv:' + [state.maxVolume, state.minPnl, state.maxPnl, state.minAvgBuy, state.maxAvgBuy, state.minMaker, state.maxMaker].join(',');
    if (listCache.key === key) return listCache.rows;
    var R = PB.R, rows = range.rows, query = state.query.trim().toLowerCase();
    var minVolume = state.minVolume * PB.MICRO, maxVolume = state.maxVolume * PB.MICRO;
    var minPnlMicro = state.minPnl != null ? Math.round(state.minPnl * PB.MICRO) : null;
    var maxPnlMicro = state.maxPnl != null ? Math.round(state.maxPnl * PB.MICRO) : null;
    if (filtering(state)) {
      rows = rows.filter(function (row) {
        if (state.quick === 'watch' && !PB.watch.has(row[0])) return false;
        if (state.quick === 'remark' && !PB.hasRemark(row[0])) return false;
        if (state.quick === 'anomaly' && !(PB.anomalyBadges && PB.anomalyBadges[row[0].toLowerCase()])) return false;
        if (state.quick === 'win' && !(row[R.pnl] > 0)) return false;
        if (state.quick === 'lose' && !(row[R.pnl] < 0)) return false;
        if (state.minRounds && row[R.rounds] < state.minRounds) return false;
        if (state.maxRounds && row[R.rounds] > state.maxRounds) return false;
        if (state.minDir && !(row[R.dir_rounds] >= state.minDir)) return false;
        if (state.kind !== 'all' && kindOf(range, row) !== state.kind) return false;
        if (state.band >= 0 && calc.bucketOf(row[R.pnl]) !== state.band) return false;
        if (state.api === 'api' && PB.flagOf(row[0]) !== 1) return false;          // 只认已经查明的标记
        if (state.api === 'human' && PB.flagOf(row[0]) !== 0) return false;
        if (minVolume && calc.volume(row) < minVolume) return false;
        if (maxVolume && calc.volume(row) > maxVolume) return false;
        if (minPnlMicro != null && row[R.pnl] < minPnlMicro) return false;
        if (maxPnlMicro != null && row[R.pnl] > maxPnlMicro) return false;
        if (state.minAvgBuy != null || state.maxAvgBuy != null) {
          var ab = calc.avgBuy(row);
          if (ab == null || !isFinite(ab)) return false;
          if (state.minAvgBuy != null && ab < state.minAvgBuy - 1e-9) return false;
          if (state.maxAvgBuy != null && ab > state.maxAvgBuy + 1e-9) return false;
        }
        if (state.minMaker != null || state.maxMaker != null) {
          var mk = calc.makerShare(row);
          if (mk == null || !isFinite(mk)) return false;
          var mkPct = mk * 100;
          if (state.minMaker != null && mkPct < state.minMaker - 1e-6) return false;
          if (state.maxMaker != null && mkPct > state.maxMaker + 1e-6) return false;
        }
        if (state.role !== 'all' && calc.roleOf(row) !== state.role) return false;     // 和"谁在赚钱"按成交方式分的组一样
        if (state.sure && !calc.clearEdge(row)) return false;
        if (query) {
          var lower = row[0].toLowerCase();
          if (lower.indexOf(query) < 0 && PB.nameText(row[0]).indexOf(query) < 0) return false;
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

  // 导出文件里写的"哪张榜、按什么排"
  function listName(range) {
    var preset = presetOf(state.preset), column = columns(range).filter(function (item) { return item.key === state.sort; })[0];
    return (preset ? preset.label : '自定义') + ' · 按' + (column ? column.title : state.sort) + (state.dir === 'asc' ? '从小到大' : '从大到小') + '排';
  }
  function exportCsv(range, rows) {
    var R = PB.R, usd = function (value) { return value == null ? '' : (value / PB.MICRO).toFixed(6); };
    var ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
    var header = ['序号', '地址', '名称', '净盈亏', '轮数', '盈利轮数', '亏损轮数', '胜率', '方向胜率', '有方向的轮数', '方向押中的轮数', '盈亏比', '成交额', '买入额', '卖出额',
      '均买价', '利润率', '挂单占比', '手续费', '返佣', '买入Up金额', '买入Down金额', '最近活跃', '交易类型', '投入', 'ROI', '盘前买入'];
    header.push('超额胜率', '仓位回报', '超额胜率误差(±)');
    var body = rows.map(function (row, index) {
      var line = [index + 1, row[0], PB.nameOf(row[0]), usd(row[R.pnl]), row[R.rounds], row[R.wins], row[R.losses], ratio(calc.winRate(row)),
        ratio(calc.dirRate(row)), row[R.dir_rounds], row[R.dir_wins], ratio(calc.profitFactor(row)), usd(calc.volume(row)), usd(calc.buy(row)), usd(calc.sell(row)),
        ratio(calc.avgBuy(row)), ratio(calc.margin(row)), ratio(calc.makerShare(row)), usd(row[R.fees]), usd(row[R.rebates]),
        usd(row[R.buy_a]), usd(row[R.buy_b]), fmt.dateTimeSeconds(row[R.last], range.offsetFor(row[R.last])),
        calc.STYLE_NAMES[kindOf(range, row)] + (range.styleOf(row).verdict.level === 'weak' ? '(仅供参考)' : ''),
        usd(range.stakeOf(row).invested), ratio(range.roi(row)), usd(row[R.buy_pre])];
      var edge = calc.edgeOf(row);
      line.push(ratio(calc.edge(row)), ratio(calc.capReturn(row)), ratio(edge ? calc.EDGE.sigma * edge.error : null));
      return line;
    });
    var filters = activeFilters().map(function (item) { return item.text; });
    var info = PB.rangeNotes(range, [
      ['榜单', listName(range)],
      filters.length ? ['筛选条件', filters.join('; ')] : null,
      ['地址数', rows.length + ' 个' + (rows.length < range.rows.length ? '(全部 ' + range.rows.length + ' 个里符合条件的)' : '')],
      ['名称一栏', '有你起的备注名就写备注名(私人的), 没有就写平台昵称; 发给别人之前先看一眼']
    ]);
    var spanTag = range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '');
    PB.csv(PB.partialName('predict-rank-' + PB.fileTag() + spanTag + '.csv', info.partial), header, body, info.notes);
  }

  // ---------- 上半部分: 一行指标卡; 盈亏分布、谁在赚钱、平台每天的手续费收在"市场概况"里(可以收起) ----------
  // "市场成交额"卡片: 下面一行写其中开盘前成交了多少、占多少; 鼠标停上去看精确的数和怎么算的
  function marketNote(sum) {
    return sum.preRounds ? '盘前 ' + fmt.compact(sum.pre) + ' · 占 ' + fmt.pct(sum.preShare, 1) : '每笔成交只算一次(吃单一侧)';
  }
  function marketTitle(sum, rounds) {
    var text = fmt.usd(sum.marketVolume) + ' USDT, 每笔成交只算一次(吃单一侧)';
    if (!sum.preRounds) return text;
    return text + '。其中开盘前成交的 ' + fmt.usd(sum.pre) + ' USDT, 占 ' + fmt.pct(sum.preShare, 1) +
      (sum.preRounds < rounds ? '(只算了有分段成交额的 ' + fmt.int(sum.preRounds) + ' 轮)' : '') +
      ': 每一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了';
  }
  function drawKpis(range, sum) {
    var platform = 0 - sum.net;
    var kpis = h('div', { class: 'kpis' },
      ui.kpi('参与地址', fmt.int(sum.accounts), '盈利 ' + fmt.int(sum.winners) + ' · 亏损 ' + fmt.int(sum.losers),
        { title: '在已结算的轮次里有过成交的地址数' }),
      ui.kpi('盈利地址占比', fmt.pct(sum.accounts ? sum.winners / sum.accounts : null), '赚钱的地址占多少'),
      ui.kpi('市场成交额', fmt.compact(sum.marketVolume), marketNote(sum), { title: marketTitle(sum, range.rounds.length) }),
      ui.kpi('手续费合计', fmt.compact(sum.fees), '其中返佣给挂单方 ' + fmt.compact(sum.rebates), { title: fmt.usd(sum.fees) + ' USDT' }),
      ui.kpi('平台净收手续费', fmt.compact(platform), sum.marketVolume > 0 ? '约占市场成交额 ' + fmt.pct(platform / sum.marketVolume, 2) : '已经扣掉返佣', {
        title: fmt.usd(platform) + ' USDT。所有地址的盈亏加起来是 ' + fmt.signed(sum.net) + ' USDT: 大家互相输赢会抵消, 剩下亏掉的就是平台收走的手续费(已经扣掉返佣)。'
          + '有的手续费是按份额收的, "手续费合计"里按成交价折成 USDT, 平台实际收到多少要看结算时这些份额值多少, 所以和"手续费合计 − 返佣"会差一点'
      }),
      ui.kpi('已结算轮次', fmt.int(range.settled) + (range.total ? ' / ' + fmt.int(range.total) : ''),
        'Up ' + sum.up + ' · Down ' + sum.down + (sum.tie ? ' · 平 ' + sum.tie : '')));
    return kpis;
  }
  var whoCard = null;          // "市场概况"展开着时的那张"谁在赚钱"
  var distCard = null;         // 和"盈亏分布"
  // 市场概况的两张卡片并排(屏幕宽于 1100px, 见 app.css 的 .cols-main)
  function wideOverview() { return !!(window.matchMedia && window.matchMedia('(min-width: 1101px)').matches); }
  // 盈亏分布: 点一根柱子, 下面的榜单只看这一档(再点一次看全部); 正在看的那一档垫一块底色
  function drawDistribution(range) {
    // 宽屏上和"谁在赚钱"并排: 高度与右侧表格齐平, 避免把排行榜压到第二屏。图是进了页面才画的: 先把高度占住, 画出来时下面的内容不跳
    var tall = wideOverview() ? 220 : 175;
    var hist = calc.histogram(range.rows), chart = h('div', { style: { 'min-height': tall + 'px' } });
    var card = ui.card('盈亏分布', '按净盈亏(USDT)分档的地址数' + (hist.flat ? ' · 另有 ' + fmt.int(hist.flat) + ' 个不赚不亏' : '') + ' · 点柱子, 榜单只看这一档', chart);
    function show() {
      ui.keepFocus(chart, function () {
        PB.clear(chart);
        PB.charts.bars(chart, {
          height: tall, labels: true, xLabels: 'all', left: 0, label: '盈亏分布',
          items: hist.buckets.map(function (bucket, index) {
            return {
              label: bucket.label.replace(/ /g, ''), short: bucket.short, keep: 'band-' + bucket.key, band: index, marked: state.band === index,
              value: bucket.count, text: fmt.int(bucket.count), cls: bucket.sign < 0 ? 'fill-loss' : 'fill-gain', head: bucket.label + ' USDT',
              rows: [{ label: '地址数', value: fmt.int(bucket.count) }, { label: '合计盈亏', value: fmt.signed(bucket.pnl), tone: ui.tone(bucket.pnl) },
                { label: '点一下', value: state.band === index ? '榜单看全部' : '榜单只看这一档' }]
            };
          }),
          onClick: function (item) { pickBand(item.band); }
        });
        PB.charts.flush();
      });
    }
    show();
    card.refresh = show;         // 换了只看哪一档(在别处改的也算): 重画这张图上标出来的那一根
    return card;
  }
  function drawOverview(range, sum) {
    var R = PB.R;
    var distribution = distCard = drawDistribution(range);

    var bottom = 0;
    for (var n = range.rows.length - 1; n >= Math.max(0, range.rows.length - 10); n--) if (range.rows[n][R.pnl] < 0) bottom += range.rows[n][R.pnl];
    var who = whoCard = drawWho(range);
    who.appendChild(h('p', { class: 'note', style: { 'margin-top': '10px' } },
      '盈利前 10 名合计 ', ui.pnl(sum.topGain), sum.gain ? '(占全部盈利的 ' + fmt.pct(sum.topGain / sum.gain, 0) + ')' : '',
      ' · 亏损前 10 名合计 ', ui.pnl(bottom)));
    // 1280 宽的笔记本上"谁在赚钱"也要放得下五列(按 2:1 分它只剩 375px, 数字一长就要横着滑), 见 app.css 的 .overview-cols
    return [h('div', { class: 'cols-main overview-cols' }, distribution, who), drawTrend(range)];
  }
  // 收起时里面的图都不画(也不去要 30 天的合计), 展开时才画。手机上那一排指标卡也收在里面(收起时打开排行榜第一屏就是榜单),
  // 宽一点的屏幕上指标卡一直在最上面。盈亏分布、谁在赚钱要数全部地址: 手上只有前几百名时等整份到了再画(filled)
  function overviewBox(range, sum, kpis) {
    var phone = phoneScreen();
    var box = h('div', { class: 'stack', id: 'board-overview' });
    var toggle = h('button', { class: 'btn small', type: 'button', 'aria-controls': 'board-overview' });
    var note = h('span', { class: 'sub' });
    // 展开着的时候榜单在三张图下面, 第一屏看不到: 给一个直接跳过去的
    var jump = h('button', { class: 'btn small jump-list', type: 'button', title: '跳过上面的图, 直接看榜单' }, '跳到榜单 ↓');
    jump.addEventListener('click', function () { ui.jumpTo(document.getElementById('board-list')); });
    function show() {
      toggle.textContent = overviewOpen ? '收起' : '展开';
      toggle.setAttribute('aria-expanded', String(overviewOpen));
      note.textContent = overviewOpen ? '盈亏分布 · 谁在赚钱 · 最近 30 天走势' : '已收起: ' + (phone ? '指标、' : '') + '盈亏分布、谁在赚钱、最近 30 天走势';
      jump.classList.toggle('hidden', !overviewOpen);
      kpis.classList.toggle('hidden', phone && !overviewOpen);
      box.classList.toggle('hidden', !overviewOpen);
      fill();
    }
    var waiting = false;         // 展开着, 整份还没到
    function fill() {
      var whole = range.brief ? range.whole : range;
      PB.clear(box);
      whoCard = null;
      distCard = null;
      trend = null;
      waiting = overviewOpen && !whole;
      if (waiting) box.appendChild(h('div', { class: 'card' }, h('p', { class: 'note card-body', role: 'status' }, '正在取全部 ' + fmt.int(range.people()) + ' 个地址, 到了就画…')));
      else if (overviewOpen) drawOverview(whole, sum).forEach(function (part) { box.appendChild(part); });
    }
    function ask() {
      if (!waiting) return;
      wantAll().catch(function (error) {
        if (!waiting || !box.isConnected) return;
        var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
        retry.addEventListener('click', function () { fill(); ask(); });
        PB.clear(box).appendChild(h('div', { class: 'card' }, h('p', { class: 'note card-body', role: 'status' },
          h('span', { class: 'loss' }, '没取到全部地址: ' + ((error && error.message) || String(error)) + ' '), retry)));
      });
    }
    toggle.addEventListener('click', function () {
      overviewOpen = !overviewOpen;
      if (phoneScreen()) overviewPhone = overviewOpen;
      else overviewWide = overviewOpen;
      persist();
      show();
      ask();
      PB.charts.flush();
    });
    show();
    var head = h('div', { class: 'section-head board-head' }, h('h2', null, '市场概况'), note, h('span', { class: 'spacer' }), jump, toggle);
    return {
      parts: phone ? [head, kpis, box] : [kpis, head, box], ask: ask,
      filled: function () { if (waiting) { fill(); PB.charts.flush(); } }
    };
  }
  // 这几天一个有成交的地址都没有(刚过零点还没有结算的轮次、那几天看板没开着……): 最上面直接说清楚, 不然下面一排 0 像是真的;
  // 有更早的、有数据的日子就给一个"查看最近有数据的日期"(几天的范围照旧, 截止到那一天)
  function emptyNotice(range) {
    if (range.rows.length) return null;
    var first = range.dates[0], last = range.dates[range.dates.length - 1], days = PB.status.days || [], found = null;
    for (var i = days.length - 1; i >= 0; i--) {
      if (days[i].date < first && days[i].settled > 0) { found = days[i].date; break; }
    }
    var what = range.rolling ? '近 ' + range.rolling + ' 小时' :
      range.dates.length > 1 ? PB.dates.short(first) + ' ~ ' + PB.dates.short(last) + ' 这 ' + range.dates.length + ' 天' :
        (last === PB.today() ? '今天(' + PB.dates.short(last) + ')' : PB.dates.short(last) + ' 这一天');
    var go = null;
    if (found) {
      go = h('button', { class: 'btn small primary', type: 'button', title: '换到 ' + found + (range.dates.length > 1 ? ', 照旧看 ' + range.dates.length + ' 天' : '') }, '查看最近有数据的日期(' + PB.dates.short(found) + ')');
      go.addEventListener('click', function () { PB.setSpan({ end: found }); });
    }
    return h('div', { class: 'banner empty-day', role: 'status' }, h('strong', null, what + '还没有数据'),
      '没有已结算、有成交的轮次, 下面的数都是 0。' + (found ? '' : range.rolling ? '可切回「当天」手动拉取数据。' : (PB.meta.online && !PB.meta.snapshot ? '可以点右上方的"拉取数据"。' : '')), go);
  }

  // ---------- 谁在赚钱: 按交易类型(做市商、散户……)或按成交方式(挂单占比)分组 ----------
  function drawWho(range) {
    var R = PB.R, body = h('div');
    var card = ui.card('谁在赚钱', '-', body), sub = card.querySelector('.card-head .sub');
    card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' },
      ui.seg([{ value: 'kind', label: '按交易类型' }, { value: 'role', label: '按成交方式' }], state.who, function (value) {
        state.who = value;
        show();
      }, '怎么分组')));
    function tally(groups, pick) {
      range.rows.forEach(function (row) {
        var group = pick(row);
        if (!group) return;
        group.count++;
        group.pnl += row[R.pnl];
        if (row[R.pnl] > 0) group.winners++;
      });
      return groups;
    }
    function show() {
      // 每一列都能点表头排序(再点一下倒过来): 数先从大到小; 第一列回到本来的顺序
      var groups, columns = [
        { key: 'count', title: '地址数', sort: true, cell: function (g) { return fmt.int(g.count); } },
        { key: 'win', title: '盈利占比', sort: true, tip: '这一组里净盈亏大于 0 的地址占多少', cell: function (g) { return fmt.pct(g.count ? g.winners / g.count : null); } },
        { key: 'pnl', title: '合计盈亏', sort: true, cell: function (g) { return ui.pnl(g.pnl); } },
        { key: 'each', title: '平均每个', sort: true, tip: '合计盈亏 ÷ 地址数', cell: function (g) { return g.count ? ui.pnl(g.pnl / g.count) : '–'; } }
      ];
      if (state.who === 'kind') {
        var byKind = {};
        groups = calc.STYLE_KINDS.map(function (kind) { return (byKind[kind] = { kind: kind, label: calc.STYLE_NAMES[kind], count: 0, pnl: 0, winners: 0 }); });
        tally(groups, function (row) { return byKind[kindOf(range, row)]; });
        groups = groups.filter(function (g) { return g.count; });
        columns.unshift({ key: 'order', title: '类型', sort: true, tip: '点一下回到本来的顺序, 再点一下倒过来', align: 'left', cls: 'left', cell: function (g) {
          return h('span', { title: state.kind === g.kind ? '下面的榜单正在只看' + g.label + ', 再点一次看全部' : '点一下, 下面的榜单只看' + g.label }, g.label);
        } });
      } else {
        groups = [
          { role: 'taker', label: '吃单为主', hint: '挂单占比低于 20%(八成以上是主动吃单)', count: 0, pnl: 0, winners: 0 },
          { role: 'mixed', label: '两种都有', hint: '挂单占比 20% ~ 80%', count: 0, pnl: 0, winners: 0 },
          { role: 'maker', label: '挂单为主', hint: '挂单占比高于 80%, 但也主动吃过单', count: 0, pnl: 0, winners: 0 },
          { role: 'pure', label: '只挂单', hint: '全是挂单成交, 一笔主动吃单都没有', count: 0, pnl: 0, winners: 0 }
        ];
        var byRole = Object.create(null);
        groups.forEach(function (g) { byRole[g.role] = g; });
        tally(groups, function (row) {
          var role = calc.roleOf(row);
          return byRole[role] || null;
        });
        columns.unshift({ key: 'order', title: '成交方式', sort: true, tip: '点一下回到本来的顺序(挂单从少到多), 再点一下倒过来', align: 'left', cls: 'left', cell: function (g) { return h('span', { title: g.hint }, g.label); } });
      }
      sub.textContent = (state.who === 'kind' ? '按成交行为推断的类型 · 点一行, 下面的榜单只看这一类(再点一次看全部)' : '按挂单占比分四组: 挂单是挂着等别人来吃, 其余是主动吃单(主动买、主动卖)')
        + ' · 点表头排序';
      var table = ui.table({
        columns: columns, rows: calc.sortGroups(groups, whoSort), sort: whoSort,
        onSort: function (key) { whoSort = calc.nextGroupSort(whoSort, key); persist(); show(); },
        onRow: state.who === 'kind' ? function (g) { pickKind(g.kind); } : null,
        rowClass: function (g) { return state.who === 'kind' && state.kind === g.kind ? 'is-picked' : ''; }
      });
      table.classList.add('who-table');
      PB.clear(body).appendChild(table);
    }
    show();
    card.refresh = show;         // 下面的榜单换了只看哪一类: 只重画这张表上标出来的那一行
    return card;
  }
  // 点"谁在赚钱"的一行: 下面的榜单只看这一类(再点一次看全部)。只重画榜单, 上面的图不动
  function pickKind(kind) {
    var picking = state.kind !== kind;
    change({ kind: picking ? kind : 'all' });
    if (picking) revealList();
  }
  // 点"盈亏分布"的一根柱子: 同上, 只看这一档
  function pickBand(band) {
    var picking = state.band !== band;
    change({ band: picking ? band : -1 });
    if (picking) revealList();
  }
  // 只看一部分时, 榜单在下面看不到的话, 滚过去
  function revealList() {
    var list = document.querySelector('.board-list');
    if (list && list.getBoundingClientRect().top > window.innerHeight - 80) {
      var still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
      list.scrollIntoView({ block: 'start', behavior: still ? 'auto' : 'smooth' });
    }
  }


  // ---------- 最近 30 天走势: 平台净收的手续费、市场成交额、参与地址、净费率换着看 ----------
  var TREND_DAYS = 30;
  function axisCount(value) { return value >= 1e4 ? fmt.num(value / 1e4, 1) + '万' : fmt.int(value); }
  function axisShare(value) { return fmt.pct(value, value && Math.abs(value) < 0.001 ? 3 : 2); }
  var TREND = {
    net: { tab: '平台净收', title: '平台每天净收的手续费', axis: PB.charts.axisMoney, tip: '所有地址的盈亏加起来取负, 就是平台收走的手续费(已经扣掉返佣)' },
    market: { tab: '成交额', title: '每天的市场成交额', axis: PB.charts.axisMoney, tip: '每笔成交只按吃单一侧算一次; 柱子底下青绿色那一段是开盘前成交的' },
    accounts: { tab: '参与地址', title: '每天参与的地址数', axis: axisCount, tip: '这一天在已结算的轮次里有过成交的地址数' },
    share: { tab: '净费率', title: '每天的净费率', axis: axisShare, tip: '平台净收 ÷ 市场成交额: 每成交 100 USDT 平台净收多少' }
  };
  var trend = null;            // 页面上现在的那张走势图; 重画以后换成新的, 旧的不再更新
  var trendOpen = false;       // "逐日明细"展开着没有(图重画时保持原样)
  var trendSort = { key: 'date', dir: 'desc' };   // "逐日明细"按哪一列排(点表头换, 再点一次倒过来; 默认最新的在最上面)
  function trendRows(day) {
    if (day.state === 'pending') return [{ label: '这一天', value: '还在算…' }];
    if (day.state === 'error') return [{ label: '这一天', value: '数据读不出来' }];
    if (day.state === 'absent') return [{ label: '这一天', value: '快照里没有' }];
    if (day.state === 'empty') return [{ label: '这一天', value: '还没有已结算的轮次' }];
    return [
      { label: '平台净收', value: fmt.usd(day.net) + ' USDT' },
      { label: '已结算轮次', value: fmt.int(day.settled) + ' / ' + fmt.int(day.expected) + (day.state === 'partial' ? '(还没结算完)' : '') },
      { label: '市场成交额', value: fmt.usd(day.market) },
      day.pre != null ? { label: '其中盘前', value: fmt.usd(day.pre) + '(' + fmt.pct(day.preShare, 1) + ')' } : null,
      { label: '参与地址', value: fmt.int(day.accounts) },
      { label: '手续费', value: fmt.usd(day.fees) },
      { label: '返佣', value: fmt.usd(day.rebates) },
      { label: '约占成交额', value: fmt.pct(day.share, 2) }
    ].filter(Boolean);
  }
  // "逐日明细": 每天一行, 点表头按那一列排(第一次从大到小, 再点一次从小到大); 没有数的(比如旧看板没给盘前的日子)排在最后
  var TREND_COLUMNS = [
    { key: 'date', title: '日期', align: 'left', cls: 'left', sort: true, value: function (day) { return day.date; },
      cell: function (day) { return day.date + ' ' + PB.dates.weekday(day.date) + (day.state === 'partial' ? ' (还没结算完)' : ''); } },
    { key: 'net', title: '平台净收', sort: true, value: function (day) { return day.net; }, cell: function (day) { return fmt.usd(day.net); } },
    { key: 'rounds', title: '已结算轮次', sort: true, value: function (day) { return day.settled; }, cell: function (day) { return fmt.int(day.settled) + ' / ' + fmt.int(day.expected); } },
    { key: 'market', title: '市场成交额', sort: true, value: function (day) { return day.market; }, cell: function (day) { return fmt.usd(day.market); } },
    { key: 'pre', title: '其中盘前', sort: true, tip: '市场成交额里开盘前成交的, 后面是占多少; 点表头按盘前成交额排, 再点一次倒过来',
      value: function (day) { return day.pre == null ? null : day.pre; }, cell: function (day) {
        return day.pre == null ? h('span', { class: 'muted' }, '–') : h('span', { class: 'nowrap' }, fmt.usd(day.pre), ' ', h('span', { class: 'muted' }, fmt.pct(day.preShare, 1)));
      } },
    { key: 'accounts', title: '参与地址', sort: true, value: function (day) { return day.accounts; }, cell: function (day) { return fmt.int(day.accounts); } },
    { key: 'fees', title: '手续费', sort: true, value: function (day) { return day.fees; }, cell: function (day) { return fmt.usd(day.fees); } },
    { key: 'rebates', title: '返佣', sort: true, value: function (day) { return day.rebates; }, cell: function (day) { return fmt.usd(day.rebates); } },
    { key: 'share', title: '约占成交额', sort: true, value: function (day) { return day.share; }, cell: function (day) { return fmt.pct(day.share, 2); } }
  ];
  function trendTable(days) {
    var rows = days.filter(function (day) { return day.state === 'done' || day.state === 'partial'; });
    if (!rows.length) return null;
    var holder = h('div');
    var details = h('details', { class: 'help trend-table' }, h('summary', null, '逐日明细(点表头可以排序)'), holder);
    function paint() {
      var column = TREND_COLUMNS.filter(function (item) { return item.key === trendSort.key; })[0] || TREND_COLUMNS[0];
      var sorted = calc.sortBy(rows, column.value, trendSort.dir, function (day) { return day.date; });
      PB.clear(holder).appendChild(ui.table({
        columns: TREND_COLUMNS, rows: sorted, sort: trendSort,
        onSort: function (key) {
          if (trendSort.key === key) trendSort.dir = trendSort.dir === 'desc' ? 'asc' : 'desc';
          else trendSort = { key: key, dir: 'desc' };
          paint();
        },
        onRow: function (day) { PB.setSpan({ end: day.date, days: 1 }); }
      }));
    }
    paint();
    details.open = trendOpen;
    details.addEventListener('toggle', function () { trendOpen = details.open; });
    return details;
  }
  // 走势图这几天里: 页面上点了要拉的还没拉完, 显示进度; 还有没拉全的日子(看板能拉数据时), 给一个"补拉缺的 N 天"
  function drawFetch(box, dates) {
    var jobs = (PB.status.sync && PB.status.sync.jobs) || [], today = PB.today();
    var progress = PB.calc.fetchProgress(dates, jobs);
    // 已经在排队、正在拉的日子不算; 今天、昨天刚结束的一两轮看板会自动补上, 也不算
    var behind = PB.calc.behind(dates, today, PB.dayInfo, function (date) {
      return jobs.some(function (job) { return job.date === date && (job.state === 'queued' || job.state === 'running'); });
    }, PB.dates.add(today, -1));
    PB.clear(box);
    if (progress) {
      var job = progress.job;
      box.appendChild(h('span', { class: 'chip busy' }, h('span', { class: 'dot' }), '正在补拉 ' + PB.dates.short(job.date) +
        (job.total ? ' · ' + fmt.int(job.done) + ' / ' + fmt.int(job.total) + ' 轮' : ' · 排队中') +
        (progress.days > 1 ? ' · 还有 ' + (progress.days - 1) + ' 天排队' : '')));
    }
    // 今天刚结束的那一两轮会自动补上, 不用提示; 过去还有缺的天、或今天差得多了才给按钮(和顶上的"拉取数据"一样)
    var hasPast = behind.dates.some(function (date) { return date < today; });
    if (PB.meta.online && !PB.meta.snapshot && (behind.lag > 3 || hasPast)) {
      var button = h('button', {
        class: 'btn small', type: 'button',
        title: '把这 ' + dates.length + ' 天里还没拉下来的轮次拉下来。看板在后台一天一天地拉, 一天要几分钟(看 API Key 的额度), 页面可以关掉; 拉的时候今天的排行榜照常更新'
      }, '补拉缺的 ' + behind.dates.length + ' 天');
      button.addEventListener('click', function () {
        button.disabled = true;
        PB.data.fetchDays(behind.dates);
      });
      box.appendChild(button);
    }
  }
  function drawTrend(range) {
    var end = PB.data.trendEnd(range.end, PB.today(), TREND_DAYS), dates = PB.dates.list(end, TREND_DAYS);
    var body = h('div', null, h('p', { class: 'note trend-wait' }, '正在加载…'));
    var card = ui.card(TREND[trendMetric].title, '最近 ' + TREND_DAYS + ' 天 · 点一根柱子只看那一天', body);
    card.classList.add('trend-card');
    var me = { card: card, dates: dates, timer: null, fetch: h('span', { class: 'trend-fetch' }), reply: null };
    me.drawFetch = function () { drawFetch(me.fetch, dates); };
    trend = me;
    // 换着看哪一项: 用手上这份数重画, 不再去要
    var title = card.querySelector('.card-head h2');
    card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' },
      ui.seg(calc.TREND_METRICS.map(function (key) { return { value: key, label: TREND[key].tab, title: TREND[key].tip }; }), trendMetric, function (value) {
        trendMetric = value;
        persist();
        title.textContent = TREND[value].title;
        if (me.reply) show(me.reply);
      }, '走势图看哪一项')));
    function fact(metric, series, info) {
      var money = metric === 'net' || metric === 'market';
      if (money) {
        return [series.total != null ? h('span', null, '合计 ', h('b', null, fmt.compact(series.total)), ' USDT') : null,
          series.average != null ? h('span', { title: '只算结算完了的日子(' + info.complete + ' 天)' }, '平均每天 ', h('b', null, fmt.compact(series.average))) : null,
          series.preTotal != null ? h('span', { title: fmt.usd(series.preTotal) + ' USDT: 每一轮的市场开盘以前就能下单, 早早挂着的单在开盘前被吃了' },
            '其中盘前 ', h('b', null, fmt.compact(series.preTotal)), '(' + fmt.pct(series.preShare, 1) + ')') : null];
      }
      if (metric === 'accounts') {
        return [series.average != null ? h('span', { title: '只算结算完了的日子(' + info.complete + ' 天)' }, '平均每天 ', h('b', null, fmt.int(Math.round(series.average))), ' 个') : null,
          series.peak ? h('span', null, '最多 ', h('b', null, fmt.int(series.peak.value)), ' 个(' + PB.dates.short(series.peak.date) + ')') : null];
      }
      return [series.total != null ? h('span', { title: '这几天合计的平台净收 ÷ 合计的市场成交额(按金额加权, 不是每天费率的平均)' }, '合计 ', h('b', null, fmt.pct(series.total, 3))) : null];
    }
    function show(reply) {
      me.reply = reply;
      var info = PB.calc.platformDays(reply, range.dates), metric = trendMetric, series = calc.trendSeries(info.days, metric);
      var marking = info.days.some(function (day) { return day.marked; }) && info.days.some(function (day) { return !day.marked; });
      var chart = h('div');
      // 成交额是紫色(和别处的成交额一样), 底下叠一段开盘前成交的; 别的几项是蓝色
      var tone = metric === 'market' ? 'fill-vol' : 'fill-accent', parts = metric === 'market' ? series.parts : null;
      PB.charts.bars(chart, {
        label: TREND[metric].title, height: 165, yFormat: TREND[metric].axis, labelEnd: true,
        items: info.days.map(function (day, index) {
          var partial = day.state === 'partial' ? ' bar-partial' : '';
          return {
            date: day.date, label: PB.dates.short(day.date), value: series.values[index] || 0, marked: marking && day.marked,
            cls: tone + partial, part: parts ? parts[index] : null, partCls: 'fill-pre' + partial,
            head: day.date + ' ' + PB.dates.weekday(day.date) + (marking && day.marked ? ' · 正在看' : ''), rows: trendRows(day)
          };
        }),
        onClick: function (item) { PB.setSpan({ end: item.date, days: 1 }); }
      });
      var facts = h('div', { class: 'trend-facts' },
        h('span', null, dates[0] + ' ~ ' + end),
        info.counted ? fact(metric, series, info) : null,
        info.pending ? h('span', null, '还有 ' + info.pending + ' 天在算, 马上就好…') : null,
        info.errors ? ui.failedDays(info.errors, load) : null,
        me.fetch);
      me.drawFetch();
      var legend = [];
      if (parts && series.preTotal != null) legend.push({ cls: 'bg-vol', label: '开盘以后成交的' }, { cls: 'bg-pre', label: '开盘前成交的(盘前)' });
      if (info.partial) legend.push({ cls: (metric === 'market' ? 'bg-vol' : 'bg-accent') + ' faded', label: '还没结算完的日子(比如今天), 数还会变' });
      if (marking) legend.push({ cls: 'bg-mark', label: '正在看的日子' });
      PB.clear(body);
      body.appendChild(facts);
      body.appendChild(chart);
      if (legend.length) body.appendChild(ui.legend(legend)).classList.add('trend-legend');
      var table = trendTable(info.days);
      if (table) body.appendChild(table);
      PB.charts.flush();
    }
    function load() {
      clearTimeout(me.timer);
      PB.data.totals(end, TREND_DAYS).then(function (reply) {
        if (trend !== me) return;
        show(reply);
        // 看板还有几天没算完: 过一会儿再要(换了页面就不要了)
        if (reply.pending) me.timer = setTimeout(function () { if (trend === me && card.isConnected) load(); }, 800);
      }, function (error) {
        if (trend !== me) return;
        var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
        retry.addEventListener('click', load);
        PB.clear(body).appendChild(h('p', { class: 'note' }, '取不到每天的合计: ' + (error && error.message ? error.message : String(error)) + ' ', retry));
      });
    }
    me.reload = load;
    load();
    return card;
  }
  // 每次刷新状态: 更新补拉的进度和按钮。走势图里哪一天有了新数据(比如今天又结算了一轮、补拉的那一天又拉了一些):
  // 只把这张图重新要一次。正在看的日子也变了的话整页会重画, 新画的图自己去要(同样的请求还没回来时不会再发)
  PB.on('status', function (changed) {
    if (!trend || !trend.card.isConnected) return;
    trend.drawFetch();
    if (changed && changed.some(function (date) { return trend.dates.indexOf(date) >= 0; })) trend.reload();
  });

  // ---------- 表格与批量选择 ----------
  // 页面上现在的这张榜: { range, all, holder, chips, savedBar, batchBar, controls }。换榜单、筛选、排序、翻页时只重画受影响的几块:
  // 工具栏(和上面的焦点)、指标卡、图都原样留着, 页面也不会跳
  var page = null;
  var WATCH_LIMIT = 300;
  var selected = new Map();       // lower -> original address
  var lastPickIndex = -1;
  var mobilePick = false;
  function live() { return !!(page && page.holder.isConnected); }

  // ---------- 先只有前几百名(range.brief, 见 data.js 的 spanBrief) ----------
  // 打开时先要前几百名画出来; 换榜、搜索、筛选、翻到后面、展开市场概况、导出这些要从全部地址里挑的, 到时候再取整份。
  // 电脑上画完就在后台取(点了不用等); 手机上用到才取, 省流量: 碰到工具栏(多半要筛了)就先取着
  // 前 have 名够不够画现在的这一页: 只够画盈利榜的前几页
  function fitsTop(s, have) { return s.sort === 'pnl' && s.dir === 'desc' && !filtering(s) && s.page * s.size <= have; }
  function enough() { return !page.range.brief || fitsTop(state, page.range.rows.length); }
  function wantAll() {
    var mine = page, range = page.range;
    return PB.data.wholeOf(range).then(function (whole) {
      if (page === mine && page.range === range && whole !== range) useAll(whole);
      return whole;
    });
  }
  function useAll(whole) {
    page.range = whole;
    page.all = columns(whole);
    if (!live()) return;
    PB.currentRange = whole;
    if (page.waiting) { drawTable(); drawChips(); }      // 不在等的话, 眼前这几行整份里也是一样的, 不重画
    else if (selected.size) drawBatchBar();
    page.overview.filled();
  }
  // 榜单上写着"正在取全部地址", 原来的行淡着留在下面(高度不跳); 没取到给一个重试
  function waitAll() {
    var holder = page.holder, before = holder.querySelector('.list-wait');
    page.waiting = true;
    if (before) before.remove();
    var note = h('p', { class: 'note list-wait', role: 'status' }, '正在取全部 ' + fmt.int(page.range.people()) + ' 个地址, 到了就按现在的条件排…');
    holder.insertBefore(note, holder.firstChild);
    holder.classList.add('is-waiting');
    wantAll().catch(function (error) {
      if (!note.isConnected) return;
      var retry = h('button', { class: 'btn small', type: 'button' }, '重试');
      retry.addEventListener('click', waitAll);
      PB.clear(note).appendChild(h('span', { class: 'loss' }, '没取到全部地址: ' + ((error && error.message) || String(error)) + ' '));
      note.appendChild(retry);
    });
  }
  // 现在的条件挑得出几个; 整份还没到、数不出来时是 null
  function matchCount() {
    if (!page.range.brief) return listRows(page.range, page.all).length;
    return filtering(state) ? null : page.range.people();
  }
  function matchText() {
    if (!live()) return '';
    var count = matchCount(), total = fmt.int(page.range.people());
    return count == null ? '正在取全部 ' + total + ' 个地址…' : '符合 ' + fmt.int(count) + ' / ' + total + ' 个地址';
  }

  function selectedList() {
    var list = [];
    selected.forEach(function (addr) { list.push(addr); });
    return list;
  }
  function openBatchRemarkModal(addrs) {
    var tagIn = h('input', { class: 'input', maxlength: 40, placeholder: '例如: #低频狙击 或 备注标签(可留空)', 'aria-label': '分组标签或观察备注前缀' });
    var namePrefix = h('input', { class: 'input', maxlength: 24, placeholder: '可选: 批量起备注名前缀，如 狙击手 → 狙击手1、狙击手2…', 'aria-label': '批量备注名前缀' });
    var skipNamed = h('input', { type: 'checkbox' });
    skipNamed.checked = true;
    var joinWatch = h('input', { type: 'checkbox', disabled: !!(PB.watch.pending || PB.watch.failed) });
    joinWatch.checked = !PB.watch.pending && !PB.watch.failed;
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var save = h('button', { class: 'btn primary', type: 'button' }, '应用到 ' + addrs.length + ' 个地址');
    cancel.addEventListener('click', ui.closeModal);
    function apply() {
      var tooLong = 0;      // 有几个地址的备注太长、没加上标签
      var tag = tagIn.value.trim();
      var prefix = PB.data.tidyName(namePrefix.value);
      var wantWatch = !!joinWatch.checked && !PB.watch.pending && !PB.watch.failed;
      if (!tag && !prefix && !wantWatch) { PB.toast('请至少填写标签、备注名前缀，或勾选加入观察列表', 'bad'); return; }
      var tasks = [], namedCount = 0;
      if (prefix) {
        var changes = {}, seq = 1;
        addrs.forEach(function (addr) {
          var k = addr.toLowerCase();
          if (skipNamed.checked && PB.remarkOf(k)) return;
          changes[k] = (prefix + (addrs.length > 1 ? seq++ : '')).slice(0, 40);
          namedCount++;
        });
        if (namedCount > 0) tasks.push(PB.remarks.change(changes));
      }
      var watchRes = null;
      if (wantWatch || tag) {
        var targets = wantWatch ? addrs : addrs.filter(function (a) { return PB.watch.has(a); });
        var newWatch = targets.filter(function (a) { return !PB.watch.has(a); }).length;
        if (wantWatch && PB.watch.items.length + newWatch > WATCH_LIMIT) {
          PB.toast('超出观察列表 300 个上限：当前已有 ' + PB.watch.items.length + ' 个，最多还能新增 ' + Math.max(0, WATCH_LIMIT - PB.watch.items.length) + ' 个', 'bad');
          return;
        }
        if (targets.length) {
          var entries = targets.map(function (addr) {
            var cur = PB.watch.get(addr);
            var curNote = (cur && cur.note) || '';
            var nextNote = curNote;
            if (tag) {
              if (!curNote) nextNote = tag;
              else if (!hasNoteTag(curNote, tag)) {
                // 备注最多 200 字: 放不下就不加(以前加在前面再截断, 原来备注的末尾被截掉了)
                if ((tag + ' ' + curNote).length <= 200) nextNote = tag + ' ' + curNote;
                else tooLong++;
              }
            }
            return { address: addr, label: '', note: nextNote };
          });
          watchRes = PB.watch.merge(entries);
          if (watchRes && watchRes.saved) tasks.push(watchRes.saved);
        }
      }
      ui.closeModal();
      Promise.all(tasks).then(function () {
        var parts = [];
        if (watchRes && watchRes.added) parts.push('新增观察 ' + watchRes.added + ' 个');
        if (watchRes && watchRes.updated) parts.push('更新备注 ' + watchRes.updated + ' 个');
        if (namedCount) parts.push('设置备注名 ' + namedCount + ' 个');
        if (tooLong) parts.push(tooLong + ' 个地址的观察备注快满 200 字了, 没加上标签');
        PB.toast(parts.length ? parts.join('，') : '已应用到所选地址', tooLong ? 'bad' : '', tooLong ? 6000 : 0);
        if (live()) { drawTable(); drawBatchBar(); }
      }, function (err) {
        PB.toast('保存失败: ' + ((err && err.message) || String(err)), 'bad');
      });
    }
    save.addEventListener('click', apply);
    tagIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { ev.preventDefault(); apply(); } });
    ui.modal('批量备注 / 打标签（' + addrs.length + ' 个地址）', h('div', { class: 'rename' },
      ui.formRow('观察备注 / 分组标签（支持 #标签，如 #低频狙击，观察页可按标签一键筛选）', tagIn),
      ui.formRow('批量备注名前缀（可选，存在 remarks.json）', namePrefix),
      h('label', { class: 'check' }, skipNamed, '已有备注名的地址保持原样（不覆盖）'),
      h('label', { class: 'check', style: { 'margin-top': '6px' } }, joinWatch, '同时加入观察列表（这样才能保存观察备注和 #标签）')),
      [cancel, save]);
  }
  function drawBatchBar() {
    if (!live() || !page.batchBar) return;
    var bar = PB.clear(page.batchBar);
    var list = selectedList();
    bar.classList.toggle('hidden', !list.length);
    if (!list.length) return;
    var rows = listRows(page.range, page.all);
    var visibleKeys = new Set(rows.map(function (r) { return r[0].toLowerCase(); }));
    // 只有前几百名、又没有筛选: 都在榜上, 只是还没取到
    var hiddenCnt = page.range.brief && !filtering(state) ? 0 : list.filter(function (a) { return !visibleKeys.has(a.toLowerCase()); }).length;
    var info = h('span', { class: 'batch-info' }, '已选 ', h('b', { class: 'num' }, fmt.int(list.length)), ' 个地址',
      hiddenCnt ? h('span', { class: 'muted' }, '（其中 ' + hiddenCnt + ' 个在当前筛选外）') : null);

    var pickAll = h('button', { class: 'btn small ghost', type: 'button', title: '选中当前筛选出的全部地址（上限 300 个）' },
      '全选当前筛选(' + fmt.int(Math.min(rows.length, WATCH_LIMIT)) + ')');
    pickAll.addEventListener('click', function () {
      var cap = Math.min(rows.length, WATCH_LIMIT);
      for (var i = 0; i < cap; i++) selected.set(rows[i][0].toLowerCase(), rows[i][0]);
      if (rows.length > WATCH_LIMIT) PB.toast('单次批量选择上限 300 个，已选中前 300 个');
      drawTable();
      drawBatchBar();
    });
    var clearBtn = h('button', { class: 'btn small ghost', type: 'button' }, '清空');
    clearBtn.addEventListener('click', function () {
      selected.clear();
      lastPickIndex = -1;
      drawTable();
      drawBatchBar();
    });

    var newWatchCnt = list.filter(function (a) { return !PB.watch.has(a); }).length;
    var watchBtn = h('button', {
      class: 'btn small primary', type: 'button',
      disabled: (PB.watch.pending || PB.watch.failed || !newWatchCnt) ? true : null,
      title: PB.watch.failed ? '观察列表未读出，暂禁止写入' : (newWatchCnt ? '把未观察的 ' + newWatchCnt + ' 个地址加入观察列表' : '所选地址均已在观察列表中')
    }, newWatchCnt ? '加入观察 (+' + newWatchCnt + ')' : '均已观察');
    watchBtn.addEventListener('click', function () {
      if (PB.watch.pending || PB.watch.failed) return;
      if (PB.watch.items.length + newWatchCnt > WATCH_LIMIT) {
        PB.toast('超出观察列表 300 个上限：当前已有 ' + PB.watch.items.length + ' 个，最多还能新增 ' + Math.max(0, WATCH_LIMIT - PB.watch.items.length) + ' 个', 'bad');
        return;
      }
      var res = PB.watch.merge(list.map(function (a) { return { address: a, label: '', note: '' }; }));
      if (!res) return;
      watchBtn.disabled = true;
      res.saved.then(function (ok) {
        if (ok) PB.toast('已加入观察列表 ' + res.added + ' 个地址');
        if (live()) { drawTable(); drawBatchBar(); }
      });
    });

    var tagBtn = h('button', { class: 'btn small', type: 'button', title: '给所选地址批量打 #分组标签 或批量起备注名' }, '批量备注…');
    tagBtn.addEventListener('click', function () { openBatchRemarkModal(list); });

    var copyBtn = h('button', { class: 'btn small', type: 'button', title: '复制所选钱包地址（每行一个）' }, '复制地址');
    copyBtn.addEventListener('click', function () { PB.copy(list.join('\n'), '已复制 ' + list.length + ' 个钱包地址'); });

    var pairBtn = !PB.meta.snapshot && list.length === 2
      ? h('button', { class: 'btn small', type: 'button', title: '逐轮比对这 2 个钱包的成交时间、方向、作息与集群相似度' }, '集群对比 →')
      : null;
    if (pairBtn) {
      pairBtn.addEventListener('click', function () {
        PB.go('/versus?mode=pair&a=' + list[0] + '&b=' + list[1]);
      });
    }

    var curveBtn = list.length >= 2 && list.length <= 4 && PB.watchCompare
      ? h('button', { class: 'btn small', type: 'button', title: '将这 ' + list.length + ' 个地址加入观察列表并打开累计盈亏对比曲线' }, '曲线对比 →')
      : null;
    if (curveBtn) {
      curveBtn.addEventListener('click', function () {
        var missing = list.filter(function (a) { return !PB.watch.has(a); });
        if (!missing.length) { PB.watchCompare(list); return; }
        if (PB.watch.pending || PB.watch.failed) { PB.toast('观察列表未就绪，暂无法加入对比', 'bad'); return; }
        if (PB.watch.items.length + missing.length > WATCH_LIMIT) { PB.toast('观察列表已达 300 上限，无法新增地址对比', 'bad'); return; }
        var res = PB.watch.merge(missing.map(function (a) { return { address: a, label: '', note: '' }; }));
        if (res && res.saved) res.saved.then(function (ok) { if (ok) PB.watchCompare(list); });
      });
    }

    bar.appendChild(info);
    bar.appendChild(pickAll);
    bar.appendChild(clearBtn);
    bar.appendChild(h('span', { class: 'spacer' }));
    if (pairBtn) bar.appendChild(pairBtn);
    if (curveBtn) bar.appendChild(curveBtn);
    bar.appendChild(copyBtn);
    bar.appendChild(tagBtn);
    bar.appendChild(watchBtn);
  }

  function drawTable() {
    var holder = page.holder, range = page.range, all = page.all;
    if (range.brief && !filtering(state)) state.page = Math.min(state.page, Math.max(1, Math.ceil(range.people() / state.size)));
    if (!enough()) { waitAll(); return; }
    page.waiting = false;
    holder.classList.remove('is-waiting');
    var visible = all.filter(function (column) { return state.hidden.indexOf(column.key) < 0; });
    var rows = listRows(range, all), total = range.brief ? range.people() : rows.length;
    var pages = Math.max(1, Math.ceil(total / state.size));
    if (state.page > pages) state.page = pages;
    var from = (state.page - 1) * state.size, slice = rows.slice(from, from + state.size);
    PB.data.wantNames(slice.map(function (row) { return row[0]; }));

    var narrow = ui.narrowScreen(), sortMoved = false;
    var showPick = !narrow || mobilePick;
    var tableColumns = [
      { key: 'rank', title: '#', align: 'center', cls: 'center rank', tip: '在当前排序和筛选下的名次', cell: function (row, index) { return String(index + 1); } },
      { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (row) { return ui.address(row[0]); } }
    ].concat(visible.map(function (column) {
      return { key: column.key, title: column.title, tip: column.tip, align: column.align, cls: column.cls, sort: !column.fixed, cell: column.cell };
    }));
    // 手机上: 正在排序的那一列挪到地址后面(比如方向榜的方向胜率), 决定名次的数不用横着滑才看得到
    if (narrow) {
      var sortAt = -1;
      tableColumns.forEach(function (column, index) { if (index > 1 && column.key === state.sort) sortAt = index; });
      if (sortAt > 2) tableColumns.splice(2, 0, tableColumns.splice(sortAt, 1)[0]);
      if (sortAt > 2 && page.lastSort != null && page.lastSort !== state.sort) sortMoved = true;
    }
    if (showPick) {
      var pagePicked = slice.filter(function (r) { return selected.has(r[0].toLowerCase()); }).length;
      var headBox = h('input', { type: 'checkbox', class: 'row-pick', 'aria-label': '全选本页地址', title: '全选 / 取消本页地址' });
      headBox.checked = slice.length > 0 && pagePicked === slice.length;
      headBox.indeterminate = pagePicked > 0 && pagePicked < slice.length;
      headBox.addEventListener('change', function () {
        if (headBox.checked) {
          slice.forEach(function (r) { if (selected.size < WATCH_LIMIT) selected.set(r[0].toLowerCase(), r[0]); });
        } else {
          slice.forEach(function (r) { selected.delete(r[0].toLowerCase()); });
        }
        drawTable();
        drawBatchBar();
      });
      tableColumns.unshift({
        key: 'pick', title: headBox, align: 'center', cls: 'center pick-col',
        tip: '勾选进行批量观察、批量备注、复制或集群对比（按住 Shift 可连选区间）',
        cell: function (row, absIdx) {
          var key = row[0].toLowerCase(), idxInPage = absIdx - from;
          var box = h('input', { type: 'checkbox', class: 'row-pick', 'aria-label': '选择 ' + (PB.nameOf(row[0]) || fmt.short(row[0])) });
          box.checked = selected.has(key);
          box.addEventListener('click', function (ev) {
            var want = box.checked;
            if (ev.shiftKey && lastPickIndex >= 0 && lastPickIndex < slice.length) {
              var lo = Math.min(lastPickIndex, idxInPage), hi = Math.max(lastPickIndex, idxInPage);
              for (var i = lo; i <= hi; i++) {
                var k = slice[i][0].toLowerCase();
                if (want) { if (selected.size < WATCH_LIMIT) selected.set(k, slice[i][0]); }
                else selected.delete(k);
              }
            } else {
              if (want) {
                if (selected.size >= WATCH_LIMIT) { box.checked = false; PB.toast('单次最多选择 300 个地址', 'bad'); return; }
                selected.set(key, row[0]);
              } else selected.delete(key);
            }
            lastPickIndex = idxInPage;
            drawTable();
            drawBatchBar();
          });
          return box;
        }
      });
    }
    page.lastSort = state.sort;

    // 重画(查到了昵称、翻了页、升降序反转)时保持横向滚动位置; 手机上换了排序列并把它前移到地址旁时复位到最左, 避免被固定的地址列裁切遮挡
    var before = holder.querySelector('.table-wrap'), left = before && !sortMoved ? before.scrollLeft : 0;
    PB.clear(holder);
    if (!rows.length) {
      var clear = range.rows.length && activeFilters().length ? h('button', { class: 'btn', type: 'button' }, '清空筛选条件') : null;
      if (clear) clear.addEventListener('click', clearAll);
      var byFlag = state.api !== 'all' && range.rows.length;
      holder.appendChild(ui.empty(range.rows.length ? '没有符合条件的地址' : '这段时间还没有已结算的轮次',
        byFlag ? '按"是不是 API 用户"筛只认已经查明标记的地址(现在知道 ' + fmt.int(PB.flags.size) + ' 个)。标记查不了的时候, 可以照"设置"里的引导自己查了再导入。'
          : state.sure && range.rows.length ? '没有明显超出误差的: 轮数少的时候误差大, 看几天的比看一天的容易看出来。'
          : range.rows.length ? '放宽筛选条件或清空搜索再试试。' : (PB.meta.online ? '可以点右上方的"拉取数据"。' : ''), clear));
      drawBatchBar();
      return;
    }
    holder.appendChild(ui.table({
      columns: tableColumns, rows: slice, offset: from, stickyHead: true,
      sort: { key: state.sort, dir: state.dir },
      onSort: function (key) {
        if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc';
        else { state.sort = key; state.dir = 'desc'; }
        change({ preset: '' });
      },
      onRow: function (row) { PB.go('/address/' + row[0]); },
      rowClass: function (row) {
        var cls = [];
        if (PB.watch.has(row[0])) cls.push('is-watch');
        if (selected.has(row[0].toLowerCase())) cls.push('is-picked');
        return cls.join(' ');
      }
    }));
    if (left) holder.querySelector('.table-wrap').scrollLeft = left;
    holder.appendChild(ui.pager(total, state, function (sizeChanged) {
      if (sizeChanged) persist();
      lastPickIndex = -1;
      drawTable();
      drawBatchBar();
      writeParams();
    }));
    drawBatchBar();
  }

  // ---------- 生效中的筛选条件 & 保存常用筛选方案 ----------
  function fmtPlainPnl(v) { return (v > 0 ? '+' : '') + fmt.num(v, Math.abs(v) % 1 ? 2 : 0) + 'U'; }
  function activeFilters() {
    var list = [], preset = presetOf(state.preset);
    // 榜单自带的门槛(比如胜率榜至少 30 轮)去掉以后, 就不再是那张榜了
    function lift(patch, key) { return preset && preset[key] ? Object.assign({ preset: '' }, patch) : patch; }
    if (state.quick !== 'all') list.push({ text: QUICK_NAMES[state.quick], clear: { quick: 'all' } });
    if (state.query.trim()) list.push({ text: '搜索 "' + state.query.trim() + '"', clear: { query: '' } });
    if (state.kind !== 'all') list.push({ text: '类型: ' + calc.STYLE_NAMES[state.kind], clear: { kind: 'all' } });
    if (state.role !== 'all') list.push({ text: '成交方式: ' + ROLE_NAMES[state.role], clear: { role: 'all' } });
    if (state.band >= 0) list.push({ text: '盈亏: ' + calc.BUCKETS[state.band].label, clear: { band: -1 } });
    if (state.api !== 'all') list.push({ text: API_NAMES[state.api] + '(已查明的)', clear: { api: 'all' } });
    if (state.sure) list.push({ text: '超额胜率明显超出误差', clear: { sure: false } });
    if (state.minRounds) list.push({ text: '至少 ' + state.minRounds + ' 轮', clear: lift({ minRounds: 0 }, 'minRounds') });
    if (state.maxRounds) list.push({ text: '最多 ' + state.maxRounds + ' 轮', clear: { maxRounds: 0 } });
    if (state.minDir) list.push({ text: '有效方向 ≥ ' + state.minDir + ' 次', clear: lift({ minDir: 0 }, 'minDir') });
    if (state.minVolume) list.push({ text: '成交额 ≥ ' + fmt.int(state.minVolume), clear: lift({ minVolume: 0 }, 'minVolume') });
    if (state.maxVolume) list.push({ text: '成交额 ≤ ' + fmt.int(state.maxVolume), clear: { maxVolume: 0 } });
    if (state.minPnl != null) list.push({ text: '净盈亏 ≥ ' + fmtPlainPnl(state.minPnl), clear: { minPnl: null } });
    if (state.maxPnl != null) list.push({ text: '净盈亏 ≤ ' + fmtPlainPnl(state.maxPnl), clear: { maxPnl: null } });
    if (state.minAvgBuy != null) list.push({ text: '均买价 ≥ ' + state.minAvgBuy.toFixed(2), clear: { minAvgBuy: null } });
    if (state.maxAvgBuy != null) list.push({ text: '均买价 ≤ ' + state.maxAvgBuy.toFixed(2), clear: { maxAvgBuy: null } });
    if (state.minMaker != null) list.push({ text: '挂单 ≥ ' + state.minMaker + '%', clear: { minMaker: null } });
    if (state.maxMaker != null) list.push({ text: '挂单 ≤ ' + state.maxMaker + '%', clear: { maxMaker: null } });
    return list;
  }
  function clearAll() {
    var preset = presetOf(state.preset);
    activeViewName = '';
    change(Object.assign({
      quick: 'all', query: '', kind: 'all', role: 'all', band: -1, api: 'all', sure: false,
      minRounds: 0, maxRounds: 0, minDir: 0, minVolume: 0, maxVolume: 0,
      minPnl: null, maxPnl: null, minAvgBuy: null, maxAvgBuy: null, minMaker: null, maxMaker: null
    }, preset && (preset.minRounds || preset.minDir || preset.minVolume) ? { preset: '' } : {}));
    if (live()) page.controls.search.focus();
  }
  function snapshotConfig() {
    return {
      preset: state.preset, sort: state.sort, dir: state.dir, quick: state.quick,
      minRounds: state.minRounds, maxRounds: state.maxRounds, minDir: state.minDir,
      minVolume: state.minVolume, maxVolume: state.maxVolume,
      minPnl: state.minPnl, maxPnl: state.maxPnl,
      minAvgBuy: state.minAvgBuy, maxAvgBuy: state.maxAvgBuy,
      minMaker: state.minMaker, maxMaker: state.maxMaker,
      role: state.role, kind: state.kind, band: state.band, api: state.api, sure: state.sure
    };
  }
  function defaultViewName() {
    var parts = [];
    if (state.minRounds && state.maxRounds) parts.push(state.minRounds + '–' + state.maxRounds + '轮');
    else if (state.maxRounds) parts.push('≤' + state.maxRounds + '轮');
    else if (state.minRounds) parts.push('≥' + state.minRounds + '轮');
    if (state.maxAvgBuy != null) parts.push('买价≤' + state.maxAvgBuy.toFixed(2));
    if (state.minPnl != null) parts.push('赚≥' + state.minPnl + 'U');
    if (state.sure) parts.push('明显超出误差');
    if (state.role !== 'all') parts.push(ROLE_NAMES[state.role].replace(/\(.*\)/, ''));
    if (state.quick !== 'all') parts.push(QUICK_NAMES[state.quick].replace(/^只看/, ''));
    return parts.slice(0, 3).join(' · ') || '自定义方案 ' + (savedViews.length + 1);
  }
  function openSaveViewModal() {
    var nameIn = h('input', { class: 'input', maxlength: 24, value: defaultViewName(), placeholder: '给这套筛选起个名字（最多 24 字）', 'aria-label': '筛选方案名称' });
    var summary = activeFilters().map(function (item) { return item.text; }).join(' · ') || '自定义排序';
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var save = h('button', { class: 'btn primary', type: 'button' }, '保存方案');
    cancel.addEventListener('click', ui.closeModal);
    function finish() {
      var name = nameIn.value.trim().slice(0, 24);
      if (!name) { PB.toast('先起一个方案名字', 'bad'); nameIn.focus(); return; }
      var cfg = snapshotConfig();
      var idx = -1;
      for (var i = 0; i < savedViews.length; i++) if (savedViews[i].name === name) { idx = i; break; }
      if (idx >= 0) savedViews[idx] = { name: name, cfg: cfg };
      else {
        if (savedViews.length >= SAVED_VIEWS_MAX) { PB.toast('最多保存 ' + SAVED_VIEWS_MAX + ' 套方案，请先删掉不用的', 'bad'); return; }
        savedViews.push({ name: name, cfg: cfg });
      }
      activeViewName = name;
      persistViews();
      ui.closeModal();
      PB.toast('已保存筛选方案「' + name + '」');
      if (live()) drawSavedViews();
    }
    save.addEventListener('click', finish);
    nameIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { ev.preventDefault(); finish(); } });
    ui.modal('保存当前筛选方案', h('div', { class: 'rename' },
      ui.formRow('方案名称（保存在本机浏览器，一键套用全部筛选与排序）', nameIn),
      h('p', { class: 'note' }, '包含条件：' + summary + ' · 排序 ' + state.sort + ' ' + (state.dir === 'asc' ? '升序' : '降序'))),
      [cancel, save]);
    nameIn.select();
  }
  function applySavedView(view) {
    var c = view.cfg || {};
    activeViewName = view.name;
    change({
      preset: c.preset || '', sort: c.sort || 'pnl', dir: c.dir === 'asc' ? 'asc' : 'desc',
      quick: QUICK_ALL.indexOf(c.quick) >= 0 ? c.quick : 'all',
      minRounds: +c.minRounds || 0, maxRounds: +c.maxRounds || 0, minDir: +c.minDir || 0,
      minVolume: +c.minVolume || 0, maxVolume: +c.maxVolume || 0,
      minPnl: c.minPnl != null ? Number(c.minPnl) : null, maxPnl: c.maxPnl != null ? Number(c.maxPnl) : null,
      minAvgBuy: c.minAvgBuy != null ? Number(c.minAvgBuy) : null, maxAvgBuy: c.maxAvgBuy != null ? Number(c.maxAvgBuy) : null,
      minMaker: c.minMaker != null ? Number(c.minMaker) : null, maxMaker: c.maxMaker != null ? Number(c.maxMaker) : null,
      role: ROLES.indexOf(c.role) >= 0 ? c.role : 'all',
      kind: c.kind === 'all' || calc.STYLE_KINDS.indexOf(c.kind) >= 0 ? (c.kind || 'all') : 'all',
      band: typeof c.band === 'number' ? c.band : -1,
      api: (c.api === 'api' || c.api === 'human') ? c.api : 'all',
      sure: c.sure === true && canTell()
    });
  }
  function drawSavedViews() {
    if (!live() || !page.savedBar) return;
    var bar = PB.clear(page.savedBar);
    bar.classList.toggle('hidden', !savedViews.length);
    if (!savedViews.length) return;
    bar.appendChild(h('span', { class: 'saved-views-lbl muted' }, '常用方案'));
    savedViews.forEach(function (view, idx) {
      var active = activeViewName === view.name;
      var applyBtn = h('button', {
        type: 'button', class: 'saved-view-btn' + (active ? ' is-active' : ''),
        title: '一键套用方案「' + view.name + '」'
      }, view.name);
      applyBtn.addEventListener('click', function () { applySavedView(view); });
      var delBtn = h('button', {
        type: 'button', class: 'saved-view-del',
        title: '删除方案「' + view.name + '」', 'aria-label': '删除方案 ' + view.name
      }, '×');
      delBtn.addEventListener('click', function (ev) {
        ev.stopPropagation();
        var removed = savedViews.splice(idx, 1)[0];
        if (activeViewName === removed.name) activeViewName = '';
        persistViews();
        drawSavedViews();
        PB.toast('已删除方案「' + removed.name + '」');
      });
      bar.appendChild(h('span', { class: 'saved-view-pill' + (active ? ' is-active' : '') }, applyBtn, delBtn));
    });
  }

  // ---------- 高级数值区间筛选浮层（净盈亏 / 均买价 / 成交额 / 挂单占比） ----------
  function advFilterControl() {
    var txt = h('span', { class: 'rounds-trigger-txt' }, '数值区间');
    var caret = h('span', { class: 'rounds-trigger-caret', 'aria-hidden': 'true' }, '▾');
    var btn = h('button', { type: 'button', class: 'input rounds-trigger adv-trigger', title: '自定义净盈亏、均买价、成交额、挂单占比区间', 'aria-label': '高级数值区间筛选' }, txt, caret);
    function syncBtn() {
      var n = advCount();
      txt.textContent = n ? '数值区间 (' + n + ')' : '数值区间';
      btn.classList.toggle('is-active', n > 0);
    }
    var anchor = ui.popover(btn, function (panel, close) {
      panel.classList.add('rounds-pop', 'adv-pop');
      var minPnlIn = h('input', { class: 'input num rounds-in', type: 'number', step: 'any', placeholder: '最少(可负)', value: state.minPnl != null ? state.minPnl : '', 'aria-label': '最低净盈亏 USDT' });
      var maxPnlIn = h('input', { class: 'input num rounds-in', type: 'number', step: 'any', placeholder: '最多(可负)', value: state.maxPnl != null ? state.maxPnl : '', 'aria-label': '最高净盈亏 USDT' });
      var minBuyIn = h('input', { class: 'input num rounds-in', type: 'number', min: 0, max: 1, step: '0.01', placeholder: '0.00', value: state.minAvgBuy != null ? state.minAvgBuy : '', 'aria-label': '最低均买价' });
      var maxBuyIn = h('input', { class: 'input num rounds-in', type: 'number', min: 0, max: 1, step: '0.01', placeholder: '1.00', value: state.maxAvgBuy != null ? state.maxAvgBuy : '', 'aria-label': '最高均买价' });
      var minVolIn = h('input', { class: 'input num rounds-in', type: 'number', min: 0, step: 100, placeholder: '最少', value: state.minVolume || '', 'aria-label': '最低成交额 USDT' });
      var maxVolIn = h('input', { class: 'input num rounds-in', type: 'number', min: 0, step: 100, placeholder: '最多', value: state.maxVolume || '', 'aria-label': '最高成交额 USDT' });
      var minMkIn = h('input', { class: 'input num rounds-in', type: 'number', min: 0, max: 100, step: 1, placeholder: '0%', value: state.minMaker != null ? state.minMaker : '', 'aria-label': '最低挂单占比%' });
      var maxMkIn = h('input', { class: 'input num rounds-in', type: 'number', min: 0, max: 100, step: 1, placeholder: '100%', value: state.maxMaker != null ? state.maxMaker : '', 'aria-label': '最高挂单占比%' });
      var countSpan = h('span', { class: 'rounds-count muted' });
      var resetBtn = h('button', { class: 'btn small ghost', type: 'button' }, '重置数值');
      var applyBtn = h('button', { class: 'btn primary small', type: 'button' }, '应用');

      function normPair(lo, hi) {
        if (lo != null && hi != null && lo > hi) return [hi, lo];
        return [lo, hi];
      }
      function updateCount() {
        countSpan.textContent = matchText();
      }
      function commit(closeAfter) {
        var pnl = normPair(parseOptNum(minPnlIn.value, -1e8, 1e8), parseOptNum(maxPnlIn.value, -1e8, 1e8));
        var buy = normPair(parseOptNum(minBuyIn.value, 0, 1), parseOptNum(maxBuyIn.value, 0, 1));
        var volLo = parsePosVol(minVolIn.value), volHi = parsePosVol(maxVolIn.value);
        if (volLo > 0 && volHi > 0 && volLo > volHi) { var tv = volLo; volLo = volHi; volHi = tv; }
        var mk = normPair(parseOptNum(minMkIn.value, 0, 100), parseOptNum(maxMkIn.value, 0, 100));
        minPnlIn.value = pnl[0] != null ? pnl[0] : ''; maxPnlIn.value = pnl[1] != null ? pnl[1] : '';
        minBuyIn.value = buy[0] != null ? buy[0] : ''; maxBuyIn.value = buy[1] != null ? buy[1] : '';
        minVolIn.value = volLo || ''; maxVolIn.value = volHi || '';
        minMkIn.value = mk[0] != null ? mk[0] : ''; maxMkIn.value = mk[1] != null ? mk[1] : '';
        activeViewName = '';
        change({
          minPnl: pnl[0], maxPnl: pnl[1],
          minAvgBuy: buy[0], maxAvgBuy: buy[1],
          minVolume: volLo, maxVolume: volHi,
          minMaker: mk[0], maxMaker: mk[1],
          preset: ''
        });
        updateCount();
        if (closeAfter) close();
        else if (ui.repositionPopover) {
          ui.repositionPopover();
          if (window.requestAnimationFrame) window.requestAnimationFrame(ui.repositionPopover);
        }
      }
      [minPnlIn, maxPnlIn, minBuyIn, maxBuyIn, minVolIn, maxVolIn, minMkIn, maxMkIn].forEach(function (inp) {
        inp.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { ev.preventDefault(); commit(true); } });
      });
      applyBtn.addEventListener('click', function () { commit(true); });
      resetBtn.addEventListener('click', function () {
        minPnlIn.value = ''; maxPnlIn.value = ''; minBuyIn.value = ''; maxBuyIn.value = '';
        minVolIn.value = ''; maxVolIn.value = ''; minMkIn.value = ''; maxMkIn.value = '';
        commit(true);
      });
      function quickPills(items) {
        return h('div', { class: 'rounds-pills adv-quick' }, items.map(function (it) {
          var b = h('button', { type: 'button', class: 'rounds-pill' }, it.label);
          b.addEventListener('click', function () { it.set(); commit(false); });
          return b;
        }));
      }
      panel.appendChild(h('h3', null, '净盈亏区间（USDT）'));
      panel.appendChild(h('div', { class: 'rounds-inputs' }, minPnlIn, h('span', { class: 'rounds-sep' }, '–'), maxPnlIn));
      panel.appendChild(quickPills([
        { label: '≥100U', set: function () { minPnlIn.value = '100'; maxPnlIn.value = ''; } },
        { label: '≥500U', set: function () { minPnlIn.value = '500'; maxPnlIn.value = ''; } },
        { label: '≥1000U', set: function () { minPnlIn.value = '1000'; maxPnlIn.value = ''; } },
        { label: '≤-500U', set: function () { minPnlIn.value = ''; maxPnlIn.value = '-500'; } }
      ]));
      panel.appendChild(h('h3', null, '均买价区间（0–1，找低价反转/尾盘）'));
      panel.appendChild(h('div', { class: 'rounds-inputs' }, minBuyIn, h('span', { class: 'rounds-sep' }, '–'), maxBuyIn));
      panel.appendChild(quickPills([
        { label: '≤0.35 抄底', set: function () { minBuyIn.value = ''; maxBuyIn.value = '0.35'; } },
        { label: '≤0.45 偏冷', set: function () { minBuyIn.value = ''; maxBuyIn.value = '0.45'; } },
        { label: '0.45–0.55', set: function () { minBuyIn.value = '0.45'; maxBuyIn.value = '0.55'; } },
        { label: '≥0.80 尾盘', set: function () { minBuyIn.value = '0.80'; maxBuyIn.value = ''; } }
      ]));
      panel.appendChild(h('h3', null, '成交额区间（USDT）'));
      panel.appendChild(h('div', { class: 'rounds-inputs' }, minVolIn, h('span', { class: 'rounds-sep' }, '–'), maxVolIn));
      panel.appendChild(quickPills([
        { label: '≥1000', set: function () { minVolIn.value = '1000'; maxVolIn.value = ''; } },
        { label: '≥1万', set: function () { minVolIn.value = '10000'; maxVolIn.value = ''; } },
        { label: '≤5000', set: function () { minVolIn.value = ''; maxVolIn.value = '5000'; } }
      ]));
      panel.appendChild(h('h3', null, '挂单占比区间（%）'));
      panel.appendChild(h('div', { class: 'rounds-inputs' }, minMkIn, h('span', { class: 'rounds-sep' }, '–'), maxMkIn));
      panel.appendChild(quickPills([
        { label: '0% 纯吃单', set: function () { minMkIn.value = '0'; maxMkIn.value = '0'; } },
        { label: '≤10%', set: function () { minMkIn.value = ''; maxMkIn.value = '10'; } },
        { label: '≥80% 做市', set: function () { minMkIn.value = '80'; maxMkIn.value = ''; } }
      ]));
      panel.appendChild(h('div', { class: 'rounds-foot' }, countSpan, h('span', { class: 'spacer' }), resetBtn, applyBtn));
      updateCount();
    }, 'left');
    anchor.classList.add('rounds-anchor');
    syncBtn();
    return { node: anchor, button: btn, sync: syncBtn };
  }

  // 手机上"筛选"按钮: 写着那一行里有几个条件在生效
  var filtersOpen = false;
  function paintFold() {
    var count = [state.quick !== 'all', state.minRounds, state.maxRounds, state.minDir, state.minVolume, advCount() > 0, state.kind !== 'all', state.role !== 'all', state.api !== 'all', state.sure].filter(Boolean).length;
    page.fold.textContent = '筛选' + (count ? ' ' + count : '') + (filtersOpen ? ' ▴' : ' ▾');
    page.fold.setAttribute('aria-expanded', String(filtersOpen));
    page.fold.title = filtersOpen ? '收起筛选条件' : '展开筛选条件' + (count ? '(' + count + ' 个在生效)' : '');
    page.filters.classList.toggle('folded', !filtersOpen);
  }
  function drawChips() {
    paintFold();
    drawSavedViews();
    var box = PB.clear(page.chips), list = activeFilters();
    var customSort = state.preset === '' || state.sort !== 'pnl' || state.dir !== 'desc';
    box.classList.toggle('hidden', !list.length && !customSort);
    if (!list.length && !customSort) return;
    var count = matchCount();
    box.appendChild(h('span', { class: 'filter-count', 'aria-live': 'polite' }, count == null ? matchText() :
      ['符合 ', h('b', null, fmt.int(count)), ' / ' + fmt.int(page.range.people()) + ' 个地址']));
    list.forEach(function (item, index) {
      var chip = h('button', { class: 'filter-chip', type: 'button', title: '去掉这个条件', 'aria-label': '去掉条件: ' + item.text },
        item.text, h('span', { class: 'x', 'aria-hidden': 'true' }, '×'));
      chip.addEventListener('click', function () {
        activeViewName = '';
        change(item.clear);
        // 焦点挪到同一位置上的下一个条件; 一个都不剩了就挪到搜索框
        var left = live() ? page.chips.querySelectorAll('.filter-chip') : [];
        var next = left[Math.min(index, left.length - 1)] || (live() ? page.controls.search : null);
        if (next) next.focus();
      });
      box.appendChild(chip);
    });
    var saveBtn = h('button', { class: 'btn small ghost save-view-btn', type: 'button', title: '将当前筛选条件和排序保存为常用方案，下次一键套用' }, '+ 存为方案');
    saveBtn.addEventListener('click', openSaveViewModal);
    box.appendChild(saveBtn);
    if (list.length) {
      var all = h('button', { class: 'link', type: 'button' }, '清空全部');
      all.addEventListener('click', clearAll);
      box.appendChild(all);
    }
    // 留下的里面最多有几个是碰巧的(按这段时间全部的地址算, 不随别的筛选变)
    if (state.sure && !page.range.brief) box.appendChild(h('span', { class: 'note luck-note' }, calc.luckNote(page.range.luck || (page.range.luck = calc.edgeTally(page.range.rows)))));
  }
  // 工具栏上的控件照现在的条件摆好(条件不是在控件上改的时候用: 点了 ×、清空、点了"谁在赚钱"的一行……)
  function syncControls() {
    var controls = page.controls;
    ui.segSet(controls.preset, state.preset);
    ui.segSet(controls.quick, state.quick);
    controls.rounds.sync(state.minRounds, state.maxRounds);
    if (controls.adv) controls.adv.sync();
    controls.dirs.value = String(state.minDir);
    // "有效方向"的门槛只在按方向胜率排、或者已经设了它的时候摆出来(别的榜用不上, 工具栏不多一个)
    controls.dirs.classList.toggle('hidden', !(state.sort === 'dirRate' || state.minDir));
    controls.volume.value = VOLUMES.indexOf(state.minVolume) >= 0 ? String(state.minVolume) : '0';
    controls.kind.value = state.kind;
    controls.role.value = state.role;
    controls.api.value = state.api;
    controls.sure.setAttribute('aria-pressed', String(state.sure));
    controls.sure.classList.toggle('is-active', state.sure);
    if (document.activeElement !== controls.search) controls.search.value = state.query;
  }
  // 改了条件: 回到第一页, 只重画受影响的几块, 地址栏跟着改
  function change(patch) {
    Object.assign(state, patch, { page: 1 });
    if (!live()) return;
    syncControls();
    if (whoCard && whoCard.isConnected) whoCard.refresh();
    if (distCard && distCard.isConnected) distCard.refresh();
    drawTable();
    drawChips();
    writeParams();
  }

  PB.views.board = {
    title: '排行榜',
    usesRange: true,
    usesRolling: true,
    keepsParams: true,
    load: function (ctx) {
      // 网址里写着的条件要从全部地址里挑(比如亏损榜): 直接要整份
      var params = PB.params(), next = paramsKey(params) === written ? state : readParams(params, Object.assign({}, state));
      return fitsTop(next, PB.data.BRIEF_ROWS) ? PB.data.spanBrief(ctx) : PB.data.spanRange(ctx);
    },
    // 查到了昵称、备注名改了、查到了"API"标记: 只有榜单上的名字会变, 只重画榜单
    repaint: function () {
      if (!live()) return false;
      drawTable();
      drawChips();
      return true;
    },
    draw: function (root, range) {
      PB.currentRange = range;
      // 网址里的榜单和筛选变了(后退、前进、打开了别人发来的链接): 照网址的来
      var params = PB.params(), key = paramsKey(params);
      if (key !== written) { readParams(params, state); written = key; }
      var all = columns(range);
      if (!all.some(function (column) { return column.key === state.sort && column.value && !column.fixed; })) {
        Object.assign(state, { sort: 'pnl', dir: 'desc', preset: 'profit', minRounds: 0, maxRounds: 0, minVolume: 0, maxVolume: 0, minPnl: null, maxPnl: null, minAvgBuy: null, maxAvgBuy: null, minMaker: null, maxMaker: null });
      }
      var sum = range.summary();
      var empty = emptyNotice(range);
      if (empty) root.appendChild(empty);
      var overview = overviewBox(range, sum, drawKpis(range, sum));
      root.appendChild(h('div', { class: 'stack' }, overview.parts));

      var holder = h('div');
      var search = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '搜地址/昵称/备注', value: state.query, 'aria-label': '搜索地址' });
      search.addEventListener('input', PB.debounce(function () {
        if (!live() || state.query === search.value) return;
        state.query = search.value;
        state.page = 1;
        drawTable();
        drawChips();
        writeParams();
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
            if (live()) drawTable();
          });
          panel.appendChild(h('label', null, box, column.title));
        });
      });
      var exportButton = h('button', { class: 'btn', type: 'button', title: '把当前筛选出来的全部地址导出成 CSV' }, '导出 CSV');
      exportButton.addEventListener('click', function () {
        if (page.range.brief) PB.toast('正在取全部地址, 到了就下载…');
        exportButton.disabled = true;
        wantAll().then(function (whole) { exportCsv(whole, listRows(whole, columns(whole))); }).catch(function (error) {
          PB.toast('没导出成: ' + ((error && error.message) || String(error)), 'bad');
        }).then(function () { exportButton.disabled = false; });
      });
      // 玩过的全部地址(去重): 看板这些天缓存里出现过的, 不用先把每一天都拉进页面(离线快照里没有这一项)
      var everyoneButton = PB.meta.snapshot ? null : h('button', { class: 'btn', type: 'button', title: '这些天玩过的全部地址, 同一个地址只算一次: 下载、复制, 或者拿去查 API 用户' }, '全部地址(去重)…');
      // 默认按这一页的日期范围算(在 12-03 当天打开的, 导出的就是 12-03 的); 窗口里也能改成近 30 天这样的历史范围
      if (everyoneButton) everyoneButton.addEventListener('click', function () { PB.openAddressExport({ end: range.dates[range.dates.length - 1], days: range.dates.length }); });

      var controls = {
        search: search,
        preset: ui.seg(PRESETS.filter(function (preset) { return !preset.multi || range.multi; }).map(function (preset) { return { value: preset.key, label: preset.label, title: preset.tip }; }), state.preset, function (key) {
          var preset = presetOf(key);
          activeViewName = '';
          change({
            preset: key, sort: preset.sort, dir: preset.dir, minRounds: preset.minRounds, maxRounds: 0,
            minDir: preset.minDir || 0, minVolume: preset.minVolume, maxVolume: 0,
            minPnl: null, maxPnl: null, minAvgBuy: null, maxAvgBuy: null, minMaker: null, maxMaker: null
          });
        }, '榜单'),
        quick: ui.seg(([{ value: 'all', label: '全部' }, { value: 'watch', label: '只看观察' }, { value: 'remark', label: '已备注', title: '只看起过备注名或写过观察备注的地址' }]
          .concat(PB.meta.snapshot ? [] : [{ value: 'anomaly', label: '异动', title: '只看全站异常盈利监控已触发或永久关注的钱包' }])
          .concat([{ value: 'win', label: '盈利' }, { value: 'lose', label: '亏损' }])),
          state.quick, function (value) { activeViewName = ''; change({ quick: value }); }, '快速筛选'),
        rounds: ui.roundsFilter({
          min: state.minRounds, max: state.maxRounds, minPresets: ROUNDS, maxPresets: MAX_ROUNDS, label: '轮数范围筛选',
          countText: matchText,
          onChange: function (min, max) { activeViewName = ''; change({ minRounds: min, maxRounds: max, preset: '' }); }
        }),
        adv: advFilterControl(),
        dirs: ui.select(DIRS.map(function (value) { return { value: value, label: value ? '有效方向 ≥ ' + value + ' 次' : '有效方向不限' }; }),
          state.minDir, function (value) { activeViewName = ''; change({ minDir: +value, preset: '' }); }, '至少押过几次方向(买得多的那一边)'),
        volume: ui.select(VOLUMES.map(function (value) { return { value: value, label: value ? '成交额 ≥ ' + fmt.int(value) : '成交额不限' }; }),
          VOLUMES.indexOf(state.minVolume) >= 0 ? state.minVolume : 0, function (value) { activeViewName = ''; change({ minVolume: +value, preset: '' }); }, '最低成交额'),
        kind: ui.select([{ value: 'all', label: '全部类型' }].concat(calc.STYLE_KINDS.map(function (kind) { return { value: kind, label: calc.STYLE_NAMES[kind] }; })),
          state.kind, function (value) { activeViewName = ''; change({ kind: value }); }, '交易类型'),
        role: ui.select([{ value: 'all', label: '成交方式不限' }, { value: 'taker', label: '吃单为主' }, { value: 'mixed', label: '两种都有' }, { value: 'maker', label: '挂单为主(也吃过)' },
          { value: 'pure', label: '只挂单(没主动吃过)' }],
          state.role, function (value) { activeViewName = ''; change({ role: value }); }, '成交方式'),
        // 只认已经查明的标记: 不会为了筛选去批量查
        api: ui.select([{ value: 'all', label: 'API 用户不限' }, { value: 'api', label: '只看 API 用户' }, { value: 'human', label: '只看非 API' }],
          state.api, function (value) { activeViewName = ''; change({ api: value }); }, '是不是 API 用户(只认已经查明的)'),
        sure: h('button', {
          class: 'btn' + (state.sure ? ' is-active' : '') + (canTell() ? '' : ' hidden'), type: 'button', 'aria-pressed': String(state.sure),
          title: '只留超额胜率超过 ± 误差一倍半、又不少于 ' + calc.EDGE.rounds + ' 轮的地址(多拿回的、少拿回的都留)。只超出 ± 一点点的不留: 几千个地址里, 光凭运气也会有上百个'
        }, '只看明显超出误差的')
      };
      controls.sure.addEventListener('click', function () { activeViewName = ''; change({ sure: !state.sure }); });
      controls.preset.classList.add('presets-seg');
      // 手机上第二行的筛选条件收在"筛选"后面(宽屏上一直摆着, 这个按钮不出现): 打开排行榜第一屏能看到榜单;
      // 生效中的条件照样在下面一行列着(可以点 × 去掉)
      var foldButton = h('button', { class: 'btn filters-toggle', type: 'button', 'aria-controls': 'board-filters' });
      foldButton.addEventListener('click', function () {
        filtersOpen = !filtersOpen;
        if (live()) paintFold();
        if (filtersOpen) soon();
      });
      var mobilePickBtn = h('button', { class: 'btn mobile-pick-toggle', type: 'button', 'aria-pressed': String(mobilePick) }, mobilePick ? '完成多选' : '多选');
      mobilePickBtn.addEventListener('click', function () {
        mobilePick = !mobilePick;
        mobilePickBtn.textContent = mobilePick ? '完成多选' : '多选';
        mobilePickBtn.setAttribute('aria-pressed', String(mobilePick));
        if (live()) drawTable();
      });
      var topNButton = h('button', {
        class: 'btn', type: 'button',
        title: '按任意市场和自定义时间范围提取每天前 N 名或区间前 N 名，支持一键导入观察列表或导出按日 CSV'
      }, 'Top N 提取/导出…');
      topNButton.addEventListener('click', function () {
        if (!PB.openTopExtractor) return;
        var end = range.dates && range.dates.length ? range.dates[range.dates.length - 1] : PB.today();
        var days = range.dates && range.dates.length > 1 ? range.dates.length : 10;
        PB.openTopExtractor({ scope: (PB.meta && PB.meta.series) || '', end: end, days: days, minRounds: state.minRounds, maxRounds: state.maxRounds });
      });
      // 第一行: 看哪张榜、搜索、列和导出; 第二行: 筛选条件; 第三行: 常用方案 / 生效中的条件 / 批量操作条
      var toolbar = h('div', { class: 'toolbar' }, controls.preset, search, foldButton, mobilePickBtn, h('span', { class: 'spacer' }), topNButton, columnMenu, everyoneButton, exportButton);
      var filters = h('div', { class: 'toolbar filters', id: 'board-filters', role: 'group', 'aria-label': '筛选条件' },
        controls.quick, controls.sure, controls.rounds.node, controls.adv.node, controls.dirs, controls.volume, controls.kind, controls.role, controls.api);
      controls.dirs.classList.toggle('hidden', !(state.sort === 'dirRate' || state.minDir));
      var savedBar = h('div', { class: 'saved-views-bar hidden' });
      var chips = h('div', { class: 'filter-chips hidden' });
      var batchBar = h('div', { class: 'board-batch-bar hidden' });
      // "跳到榜单"跳到这里(焦点也放过来, 键盘接着 Tab 就是榜单的工具栏)
      root.appendChild(h('section', { class: 'card flush board-list', id: 'board-list', tabindex: '-1', 'aria-label': '榜单', style: { 'margin-top': '14px' } }, toolbar, filters, savedBar, chips, batchBar, holder));
      page = { range: range, all: all, holder: holder, chips: chips, savedBar: savedBar, batchBar: batchBar, controls: controls, filters: filters, fold: foldButton, overview: overview };
      drawTable();
      drawChips();
      writeParams();
      overview.ask();
      // 多半要用到全部地址了: 先取着, 真点下去时少等一会儿(没取到的不用说, 用到的时候会再取)
      function soon() { if (live() && page.range.brief) wantAll().catch(function () {}); }
      search.addEventListener('focus', soon);
      filters.addEventListener('pointerdown', soon);
      filters.addEventListener('focusin', soon);
      if (!phoneScreen()) setTimeout(soon, 0);          // 等这一页放上去、画出来以后

      root.appendChild(h('div', { style: { 'margin-top': '14px' } }, ui.help('这些指标是怎么算的', [
        ['净盈亏', '每一轮: 卖出所得(扣手续费) + 返佣 − 买入花费 + 结算时手里份额的兑付。期间买了又卖的也都算进去。'],
        ['ROI', '净盈亏 ÷ 投入: 投进去的钱赚(亏)了百分之几。投入就是买入花掉的钱(不管后来卖没卖); 极少数卖出的份额比买入还多的地址(先把 1 USDT 铸造成一对 Up + Down 再卖出去, 多是做市商, 数字后面带 *), 铸造的本金也算进投入, 不然会虚高。一笔买入都没有的写"–"。"ROI 榜"只排至少 10 轮、成交额 1000 以上的, 免得只碰对一两次的排在前面。"显示列"里还有"利润率"(净盈亏 ÷ 成交额), 默认收着。'],
        ['胜率', '盈利的轮数 ÷ 参与的轮数。'],
        ['方向胜率', '只看净方向(买得多的那一边)有没有押对, 和仓位大小无关。平局和两边一样多的轮次不计。'],
        ['超额胜率', '合计毛利(没扣手续费) ÷ 一共买了多少份: 平均每买 1 份, 比成交价多拿回多少。0.8 买的押中拿回 1、多拿 0.2, 押错少拿 0.8: 价格公平的话, 不管怎么加仓、止损、反手, 平均下来都是 0。一直拿到结算的, 它就是按份数算的"押中几成 − 均买价"。后面的 ± 是误差(2 个标准差): 就算没有任何本事, 光凭运气也会差这么多, 所以没超过误差的、样本少的(不到 ' + calc.EDGE.rounds + ' 轮)都不上颜色。按这一列从大到小排时, 先是超出误差的(按超出多少), 再是看不出来的, 样本少的放在最后。看几千个地址时, 光凭运气的每 100 个里也有 5 个左右会碰巧超出误差(多拿回的、少拿回的各一半), 多看几天才可靠。点榜单上面的"只看明显超出误差的", 只留超过 ± 一倍半的(多拿回的、少拿回的都在): 光凭运气能到的, 一千个里最多一两个, 旁边会写这段时间最多有几个是碰巧的。'],
        ['仓位回报', '净盈亏 ÷ 每轮平均买入额(默认收在"显示列"中)。衡量同样单轮本金规模下撬动了多少倍净盈亏。'],
        ['盈亏比', '盈利轮次的总盈利 ÷ 亏损轮次的总亏损。大于 1 说明整体是赚的。'],
        ['均买价', '买入金额 ÷ 买入份额。0.5 附近多是开盘就进场; 接近 1 多是临近收盘、结果快确定时追进去。'],
        ['挂单占比', '以挂单(maker, 挂着等别人来吃)方式成交的金额占比, 剩下的就是主动吃单(主动买、主动卖)。100% 是一笔主动吃单都没有。高的通常是做市地址, 它们还会拆分/合并份额, 所以卖出额可能远大于买入额。'],
        ['类型', '按成交行为推断像哪类交易者: 盘前预挂(只挂单、只接开盘前的单, 一笔主动吃单都没有)、做市商、尾盘扫货、挂单押方向、套利、对冲、短线倒手、程序化押方向、大户、散户。不是平台标的身份; 轮数不到 10 的仅供参考(标签淡一些)。点地址进去能看到每一条依据。'],
        ['入场时间', '买入金额在一轮里的分布: 开盘前, 以及把一轮均分成 5 段(这个市场一轮 ' + PB.roundSpan() + ', 每段 ' + PB.spanText((PB.meta.interval || 300) / 5) + ')。'],
        ['市场成交额', '每笔成交只按吃单一侧计一次, 所以比各地址成交额相加要小。'],
        ['平台净收手续费', '所有地址的净盈亏加起来再取负: 大家互相输赢会抵消, 剩下亏掉的就是平台收走的手续费, 已经扣掉了返佣。按份额收的手续费, 平台实际收到多少要看结算时这些份额值多少, 所以和"手续费合计 − 返佣"会差一点。']
      ])));
    }
  };
})();
