// 搜索框里认得哪些写法: 地址(整个的、页面上的短写、只记得其中一段)、时间和日期、场次的编号和链接、市场的名字。
// 顶栏搜索、各页表格上面的搜索框、"看哪个地址"的输入框都用这里的, 认的写法一样。这里只管认, 不碰页面。
(function () {
  'use strict';
  var PB = window.PB, find = PB.find = {};

  // ---------- 地址 ----------
  var WHOLE = /0x([0-9a-f]{40})(?![0-9a-f])/g;
  // 中间省略的短写: 0xb500…2717、0xb500...2717、b500***2717; 用空格隔开的每一段至少 3 位(免得把随便两个数当成地址)
  var DOTTED = /^(?:0x)?([0-9a-f]{2,38})\s*(?:…+|⋯+|\.{2,}|。{2,}|\*+|[~～])\s*([0-9a-f]{2,38})$/;
  var SPACED = /^(?:0x)?([0-9a-f]{3,38})\s+([0-9a-f]{3,38})$/;
  // 返回 { full: 里面整个的地址(小写, 不重复; 可以夹在主页链接、一段话里, 一次几个也行), digits: 填了几位(认不出来是 0),
  //   at: function (小写的地址) -> 0 对不上 / 1 在中间 / 2 在开头或最后 / 3 整个对上、或者短写的头尾都对上 }
  find.address = function (text) {
    var lower = String(text || '').trim().toLowerCase(), full = [], hit;
    WHOLE.lastIndex = 0;
    while ((hit = WHOLE.exec(lower))) if (full.indexOf('0x' + hit[1]) < 0) full.push('0x' + hit[1]);
    if (!full.length && /^[0-9a-f]{40}$/.test(lower)) full.push('0x' + lower);      // 复制时丢了开头的 0x
    if (full.length) return { full: full, digits: 40, at: function (key) { return full.indexOf(key) >= 0 ? 3 : 0; } };
    hit = lower.match(DOTTED) || lower.match(SPACED);
    if (hit) {
      var head = '0x' + hit[1], tail = hit[2];
      return { full: full, digits: hit[1].length + tail.length, at: function (key) {
        return key.slice(0, head.length) === head && key.slice(-tail.length) === tail ? 3 : 0;
      } };
    }
    hit = lower.match(/^(?:(0x)([0-9a-f]{0,39})|([0-9a-f]{1,39}))$/);
    if (!hit) return { full: full, digits: 0, at: function () { return 0; } };
    var own = hit[1] ? hit[2] : hit[3], front = '0x' + own, whole = !hit[1];      // 写了 0x 的只对开头
    return { full: full, digits: own.length, at: function (key) {
      if (key.slice(0, front.length) === front) return 2;
      if (!whole) return 0;
      return key.slice(-own.length) === own ? 2 : key.indexOf(own, 2) >= 0 ? 1 : 0;
    } };
  };
  // 看着是想填地址、只是位数不对(多粘了、少粘了、粘成了交易哈希): 返回它有几位, 不是这种情况返回 0
  find.wrongLength = function (text) {
    var hit = String(text || '').trim().match(/^0x([0-9a-f]+)$/i);
    return hit && hit[1].length !== 40 ? hit[1].length : 0;
  };
  // 表格上面的搜索框: 返回 function (地址, 名字) -> 留不留; 框空着返回 null(不筛)
  find.filter = function (text) {
    var lower = String(text || '').trim().toLowerCase();
    if (!lower) return null;
    var address = find.address(lower);
    return function (key, names) {
      return address.at(String(key).toLowerCase()) > 0 || String(names || '').toLowerCase().indexOf(lower) >= 0;
    };
  };

  // ---------- 时间和日期 ----------
  function two(value) { return (value < 10 ? '0' : '') + value; }
  // "14:35""昨天 14:35""01-01 14:35""1/1""2026-12-31 14:35:20""12月31日""14点半""10:35–10:40"(一段时间取开头)、Unix 秒或毫秒。
  // base: { today: 今天, day: 只写了时间时算哪一天(页面上选的那天), now: 现在的 Unix 秒, utc: function (日期, 这天的第几分钟) -> Unix 秒 }
  // 返回 { date, minutes(没写时间是 null), at(Unix 秒; 没写时间是 null) }; 写的是 Unix 时间的 date 是 null; 认不出来返回 null
  find.when = function (text, base) {
    var rest = String(text || '').trim().replace(/[０-９]/g, function (c) { return String.fromCharCode(c.charCodeAt(0) - 0xfee0); })
      .replace(/：/g, ':').replace(/／/g, '/').replace(/－/g, '-').replace(/\s+/g, ' ');
    if (/^1[6-9]\d{8}(\d{3})?$/.test(rest)) return { date: null, minutes: null, at: +rest.slice(0, 10) };
    var date = null, hit;
    if ((hit = rest.match(/^(\d{4}) ?[-\/.年] ?(\d{1,2}) ?[-\/.月] ?(\d{1,2})(?: ?[日号]|(?!\d))/))) {
      date = hit[1] + '-' + two(+hit[2]) + '-' + two(+hit[3]);
    } else if ((hit = rest.match(/^(\d{1,2}) ?(?:[-\/] ?(\d{1,2})(?![\d:])|月 ?(\d{1,2})(?: ?[日号]|(?![\d:])))/))) {
      // 没写年份: 今年的; 今年的还没到, 就是去年的
      var day = '-' + two(+hit[1]) + '-' + two(+(hit[2] || hit[3])), year = +base.today.slice(0, 4);
      date = year + day <= base.today ? year + day : (year - 1) + day;
    } else if ((hit = rest.match(/^(今天|今日|昨天|昨日|前天)/))) {
      date = PB.dates.add(base.today, hit[1].charAt(0) === '今' ? 0 : hit[1].charAt(0) === '昨' ? -1 : -2);
    }
    if (hit) {
      if (!PB.dates.valid(date)) return null;
      rest = rest.slice(hit[0].length).replace(/^[\sT,，的]+/i, '');
      if (!rest) return { date: date, minutes: null, at: null };
    }
    hit = rest.match(/^(\d{1,2})(?::(\d{2})(?::\d{2})?|[点时] ?(半|\d{1,2} ?分?)?)(?: ?[-–—~～至到] ?\d{1,2}(?::\d{2}){0,2}[点时]?(?:半|\d{1,2} ?分?)?)?$/);
    if (!hit) return null;
    var minute = hit[2] != null ? +hit[2] : hit[3] === '半' ? 30 : parseInt(hit[3], 10) || 0;
    if (+hit[1] > 23 || minute > 59) return null;
    var minutes = +hit[1] * 60 + minute, shown = date || base.day, at = base.utc(shown, minutes);
    // 只写了时间、今天还没到这个点: 说的是昨天的(以前打开的是一个还没有的轮次)
    if (!date && at > base.now) { shown = PB.dates.add(shown, -1); at = base.utc(shown, minutes); }
    return { date: shown, minutes: minutes, at: at };
  };

  // ---------- 场次的编号和链接 ----------
  var MONTHS = ['january', 'february', 'march', 'april', 'may', 'june', 'july', 'august', 'september', 'october', 'november', 'december'];
  var DATED = new RegExp('(bitcoin|ethereum|bnb)-up-or-down-(on-)?(' + MONTHS.join('|') + ')-(\\d{1,2})-(\\d{4})(?:-(\\d{1,2})(am|pm)-et)?(?![a-z0-9])');
  // 纽约当地的年、月(从 0 数)、日、钟点 -> Unix 秒: 夏令时差 4 个小时, 冬令时差 5 个小时, 哪个换回去对得上用哪个
  function eastern(year, month, day, hour) {
    var guess = Date.UTC(year, month, day, hour) / 1000, clock = null;
    try { clock = new Intl.DateTimeFormat('en-US', { timeZone: 'America/New_York', hourCycle: 'h23', hour: 'numeric' }); } catch (error) { return guess + 5 * 3600; }
    return +clock.format(new Date((guess + 4 * 3600) * 1000)) === hour ? guess + 4 * 3600 : guess + 5 * 3600;
  }
  // "btc-updown-5m-1796227200"这样的编号, 或者带着它的 Predict 链接; 1 小时、日涨跌的编号按美东日期起名
  // (bitcoin-up-or-down-december-6-2026-2am-et、bitcoin-up-or-down-on-december-5-2026, 和程序里的 clock.rs 一样)。返回 { series, start } 或 null
  find.round = function (text) {
    var lower = String(text || '').toLowerCase(), hit = lower.match(/([a-z0-9]+(?:-[a-z0-9]+)*)-(1[6-9]\d{8})(?!\d)/);
    if (hit) return { series: hit[1], start: +hit[2] };
    hit = lower.match(DATED);
    if (!hit || !!hit[2] === !!hit[6]) return null;
    var coin = { bitcoin: 'btc', ethereum: 'eth', bnb: 'bnb' }[hit[1]], month = MONTHS.indexOf(hit[3]);
    if (hit[2]) return { series: coin + '-updown-1d', start: eastern(+hit[5], month, +hit[4] - 1, 12) };      // 链接上是结束那天, 从前一天中午开始
    return { series: coin + '-updown-1h', start: eastern(+hit[5], month, +hit[4], +hit[6] % 12 + (hit[7] === 'pm' ? 12 : 0)) };
  };

  // ---------- 市场 ----------
  // 别的叫法 -> 系列名开头那一段, 或者分组(crypto / commodity / asia / us)。页面上写着的名字(黄金、英伟达…)不用列
  var ALIASES = {
    '比特币': 'btc', '大饼': 'btc', 'bitcoin': 'btc', '以太坊': 'eth', '以太': 'eth', '二饼': 'eth', 'ethereum': 'eth', '币安': 'bnb', '币安币': 'bnb',
    '金': 'xau', 'gold': 'xau', '白银': 'xag', 'silver': 'xag', '石油': 'cl', 'oil': 'cl', 'crude': 'cl', 'wti': 'cl',
    'nvidia': 'nvda', 'microsoft': 'msft', 'google': 'googl', 'amazon': 'amzn', 'broadcom': 'avgo', 'micron': 'mu', 'sandisk': 'sndk', 'tsmc': 'tsm',
    '特斯拉': 'tsla', 'tesla': 'tsla', '苹果': 'aapl', 'apple': 'aapl', '纳斯达克': 'qqq', '纳指': 'qqq', 'nasdaq': 'qqq', '标普': 'spy', '标普500': 'spy', 'sp500': 'spy',
    '加密': 'crypto', '加密货币': 'crypto', '大宗商品': 'commodity', '美股': 'us', '亚洲': 'asia'
  };
  var SPANS = [[300, ['5分钟', '5min', '5分', '5m']], [900, ['15分钟', '15min', '15分', '15m']], [3600, ['1小时', '60分钟', '小时', '60m', '1h']],
    [86400, ['日涨跌', '日盘', '一天', '24h', '1d', '日']]];
  function squeeze(text) { return String(text || '').toLowerCase().replace(/[\s·\-_/]/g, ''); }
  // 最后写着一轮多长("btc 5m""黄金15分钟""eth15"): 拆成 { name: 前面的名字, interval }; 没写是 null
  function splitSpan(compact) {
    for (var i = 0; i < SPANS.length; i++) {
      for (var j = 0; j < SPANS[i][1].length; j++) {
        var word = SPANS[i][1][j], cut = compact.length - word.length;
        if (cut >= 0 && compact.slice(cut) === word && !/\d/.test(compact.charAt(cut - 1))) return { name: compact.slice(0, cut), interval: SPANS[i][0] };
      }
    }
    var bare = compact.match(/^(.*[^\d])(5|15)$/);
    return bare ? { name: bare[1], interval: bare[2] === '5' ? 300 : 900 } : null;
  }
  function named(market, name) {
    var alias = Object.prototype.hasOwnProperty.call(ALIASES, name) ? ALIASES[name] : '';
    if (alias && (squeeze(market.symbol) === alias || String(market.series).split('-')[0] === alias || market.group === alias)) return true;
    return squeeze(market.label).indexOf(name) >= 0 || squeeze(market.series).indexOf(name) >= 0 || squeeze(market.symbol) === name;
  }
  // 这个市场和框里写的对得上多少(0 = 对不上): 写了一轮多长的, 长短不一样就不算("5m"不再把 15 分钟的也列出来)
  find.marketScore = function (market, text) {
    var lower = String(text || '').trim().toLowerCase(), compact = squeeze(lower);
    if (!compact) return 0;
    if (market.series === lower || squeeze(market.label) === compact || squeeze(market.series) === compact) return 100;
    var split = splitSpan(compact);
    if (split) {
      if (split.interval === market.interval && (!split.name || named(market, split.name))) return split.name ? 95 : 80;
      if (!/(5|15)$/.test(compact)) return 0;
    }
    if (named(market, compact)) return squeeze(market.symbol) === compact ? 78 : 75;
    var words = lower.split(/[\s\-_/·]+/).filter(Boolean);
    return words.length > 1 && words.every(function (word) {
      var span = splitSpan(word);
      return span && !span.name ? span.interval === market.interval : named(market, word);
    }) ? 65 : 0;
  };
  // 对得上的市场: 对得越准越前, 正在看的排前面, 其余照原来的次序。返回 { list, more: 没列出来的还有几个 }
  find.markets = function (markets, text, current, limit) {
    var hits = markets.map(function (market, index) { return { market: market, score: find.marketScore(market, text), index: index }; })
      .filter(function (hit) { return hit.score > 0; });
    hits.sort(function (a, b) {
      return b.score - a.score || (b.market.series === current) - (a.market.series === current) || a.index - b.index;
    });
    return { list: hits.slice(0, limit).map(function (hit) { return hit.market; }), more: Math.max(0, hits.length - limit) };
  };
})();
