// 工具: 拼 DOM、格式化数字和时间、本地设置、提示条。
(function () {
  'use strict';
  var PB = window.PB = window.PB || {};
  var SVG_NS = 'http://www.w3.org/2000/svg';
  var MICRO = 1e6;

  // ---------- 市场 ----------
  // 看哪个市场: 地址里 # 前面的 ?market=系列名(比如 ?market=eth-updown-5m); 不写就是看板的第一个市场(默认 BTC 5 分钟),
  // 以前的链接照旧。换市场就是重新打开一页: 各个市场的数据、页面上记着的东西互不掺和
  PB.market = (function () {
    var found = /(?:^\?|&)market=([a-z0-9-]{1,60})(?:&|$)/.exec((window.location && window.location.search) || '');
    return found ? found[1] : '';
  })();
  // 现在看的市场的名字(BTC 5 分钟)、押的是哪个币的价格(BTC)
  PB.marketLabel = function () { return (PB.meta && PB.meta.market && PB.meta.market.label) || 'BTC 5 分钟'; };
  PB.marketSymbol = function () { return (PB.meta && PB.meta.market && PB.meta.market.symbol) || 'BTC'; };
  // 一段时间怎么写: 3600 → 1 小时, 300 → 5 分钟, 90 → 1 分 30 秒, 45 → 45 秒
  PB.spanText = function (seconds) {
    seconds = Math.round(seconds);
    if (seconds >= 3600 && seconds % 3600 === 0) return seconds / 3600 + ' 小时';
    if (seconds >= 60) return seconds % 60 ? Math.floor(seconds / 60) + ' 分 ' + (seconds % 60) + ' 秒' : seconds / 60 + ' 分钟';
    return seconds + ' 秒';
  };
  // 现在看的市场一轮多长(5 分钟、15 分钟)
  PB.roundSpan = function () { return PB.spanText((PB.meta && PB.meta.interval) || 300); };
  // 一轮多长的短写法: 300 → 5m, 900 → 15m, 3600 → 1h, 45 → 45s
  PB.shortSpan = function (seconds) { return seconds % 3600 === 0 ? seconds / 3600 + 'h' : seconds % 60 === 0 ? seconds / 60 + 'm' : seconds + 's'; };
  // 导出文件名里的市场: 看板只管一个市场时不写(和以前一样); 管着几个时每个市场都写上(BTC-5m、BTC-15m、ETH-5m), 几个市场导出的文件
  // 不会重名, 单独发给别人也知道是哪个市场。快照里只有一个市场: 不是 BTC 5 分钟的也写上
  PB.fileTag = function () {
    var meta = PB.meta || {}, market = meta.market;
    if (!market || !market.symbol || !market.interval) return '';
    var several = (meta.markets || []).length > 1 || (meta.snapshot && market.series !== 'btc-updown-5m');
    return several ? market.symbol + '-' + PB.shortSpan(market.interval) + '-' : '';
  };

  // ---------- DOM ----------
  // 文字一律走 textContent / createTextNode: 昵称、备注都是别人能随便填的内容, 不能当成 HTML。
  function append(node, child) {
    if (child == null || child === false || child === true) return;
    if (Array.isArray(child)) { for (var i = 0; i < child.length; i++) append(node, child[i]); return; }
    node.appendChild(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  function setAttrs(node, attrs, svg) {
    for (var key in attrs) {
      var value = attrs[key];
      if (value == null || value === false) continue;
      if (key === 'class') { if (svg) node.setAttribute('class', value); else node.className = value; }
      else if (key === 'style') { for (var name in value) node.style.setProperty(name, value[name]); }
      else if (key === 'dataset') { for (var item in value) node.dataset[item] = value[item]; }
      else if (key.slice(0, 2) === 'on' && typeof value === 'function') node.addEventListener(key.slice(2), value);
      else if (key === 'text') node.textContent = value;
      else if (key === 'value' && !svg) node.value = value;
      else if (value === true) node.setAttribute(key, '');
      else node.setAttribute(key, value);
    }
  }
  PB.h = function (tag, attrs) {
    var node = document.createElement(tag);
    if (attrs) setAttrs(node, attrs, false);
    for (var i = 2; i < arguments.length; i++) append(node, arguments[i]);
    return node;
  };
  PB.s = function (tag, attrs) {
    var node = document.createElementNS(SVG_NS, tag);
    if (attrs) setAttrs(node, attrs, true);
    for (var i = 2; i < arguments.length; i++) append(node, arguments[i]);
    return node;
  };
  PB.clear = function (node) { while (node.firstChild) node.removeChild(node.firstChild); return node; };

  // ---------- 数字 ----------
  function group(text) { return text.replace(/\B(?=(\d{3})+(?!\d))/g, ','); }
  function num(value, digits) {
    if (value == null || !isFinite(value)) return '–';
    if (digits == null) digits = 2;
    var fixed = Math.abs(value).toFixed(digits);
    var parts = fixed.split('.');
    var negative = value < 0 && Number(fixed) !== 0;
    return (negative ? '-' : '') + group(parts[0]) + (parts[1] ? '.' + parts[1] : '');
  }

  // ---------- 时区 ----------
  // 某个时刻在看板时区里的 UTC 偏移(秒)。看板时区是 IANA 名字(比如 America/New_York)时逐个时刻算, 夏令时切换的那天也对;
  // 固定偏移("UTC+08:00")、UTC、浏览器认不出来的名字, 都用 fallback(服务给的这一天午夜的偏移)
  var zone = { name: null, format: null, cache: new Map() };
  PB.offsetAt = function (seconds, fallback) {
    fallback = fallback || 0;
    var name = PB.meta && PB.meta.timezone;
    if (typeof name !== 'string' || !name || /^utc/i.test(name) || !isFinite(seconds) || typeof Intl === 'undefined') return fallback;
    if (zone.name !== name) {
      zone.name = name; zone.cache = new Map(); zone.format = null;
      try {
        zone.format = new Intl.DateTimeFormat('en-US', { timeZone: name, hourCycle: 'h23', year: 'numeric', month: 'numeric',
          day: 'numeric', hour: 'numeric', minute: 'numeric', second: 'numeric' });
      } catch (error) { zone.format = null; }
    }
    if (!zone.format) return fallback;
    // 偏移只在整刻钟上变: 按 15 分钟一格记下来
    var slot = Math.floor(seconds / 900), known = zone.cache.get(slot);
    if (known === undefined) {
      var at = slot * 900, parts = {};
      try {
        zone.format.formatToParts(new Date(at * 1000)).forEach(function (part) { parts[part.type] = +part.value; });
        known = Date.UTC(parts.year, parts.month - 1, parts.day, parts.hour % 24, parts.minute, parts.second) / 1000 - at;
      } catch (error) { known = NaN; }
      if (!isFinite(known)) return fallback;
      if (zone.cache.size > 20000) zone.cache.clear();
      zone.cache.set(slot, known);
    }
    return known;
  };

  // 开盘前多久(秒数, 正的): 不到 10 秒、带小数的写到 0.1 秒("2.4 秒", 实时成交精确到 0.1 秒), 不到 90 秒写秒("12 秒"),
  // 不到 90 分写分("3 分"), 再早写小时(到 0.1 小时: "1.5 小时", 整的不写小数: "2 小时")
  function beforeOpen(seconds) {
    if (seconds < 0.05) return '不到 0.1 秒';
    var tenths = Math.round(seconds * 10);
    if (tenths < 100 && tenths % 10) return (tenths / 10).toFixed(1) + ' 秒';
    if (seconds < 89.5) return Math.round(seconds) + ' 秒';
    if (seconds < 5400) return Math.round(seconds / 60) + ' 分';
    var hours = Math.round(seconds / 360);
    return (hours % 10 ? (hours / 10).toFixed(1) : String(hours / 10)) + ' 小时';
  }
  var fmt = PB.fmt = {
    num: num,
    int: function (value) { return value == null ? '–' : group(String(Math.round(value))); },
    // 金额在数据里都是百万分之一 USDT 的整数
    usd: function (micro, digits) { return micro == null ? '–' : num(micro / MICRO, digits); },
    signed: function (micro, digits) {
      if (micro == null) return '–';
      var text = num(micro / MICRO, digits);
      return micro > 0 && !/^0(\.0+)?$/.test(text) ? '+' + text : text;
    },
    // 大数用"万 / 亿"缩写, 给指标卡用
    compact: function (micro, signed) {
      if (micro == null) return '–';
      var value = micro / MICRO, size = Math.abs(value), text;
      if (size >= 1e8) text = num(value / 1e8, 2) + ' 亿';
      else if (size >= 1e4) text = num(value / 1e4, 2) + ' 万';
      else text = num(value, 2);
      return signed && value > 0 ? '+' + text : text;
    },
    pct: function (ratio, digits) {
      if (ratio == null || !isFinite(ratio)) return '–';
      return (ratio * 100).toFixed(digits == null ? 1 : digits) + '%';
    },
    // 占比: 和 pct 一样, 只是不是 0 的不写成 0%、不到 100% 的不写成 100%(主动吃单只占一点点: <1%, 挂单: >99%)
    part: function (ratio, digits) {
      if (ratio == null || !isFinite(ratio)) return '–';
      var d = digits == null ? 1 : digits, text = (ratio * 100).toFixed(d), unit = Math.pow(10, -d);
      if (ratio > 0 && Number(text) === 0) return '<' + unit.toFixed(d) + '%';
      if (ratio < 1 && Number(text) === 100) return '>' + (100 - unit).toFixed(d) + '%';
      return text + '%';
    },
    // 很小的涨跌(占开盘价的多少, 0.0001 是 0.01%): 一轮常常只动万分之几, 写到小数点后 4 位; 不是 0 的不写成 0
    tinyPct: function (ratio, signed) {
      if (ratio == null || !isFinite(ratio)) return '–';
      var size = Math.abs(ratio);
      if (size > 0 && size < 5e-7) return '<0.0001%';
      return (ratio < 0 ? '-' : signed && ratio > 0 ? '+' : '') + (size * 100).toFixed(4) + '%';
    },
    signedPct: function (ratio, digits) {
      if (ratio == null || !isFinite(ratio)) return '–';
      var d = digits == null ? 1 : digits, val = ratio * 100, text = Math.abs(val).toFixed(d);
      if (Number(text) === 0) return text + '%';
      return (val > 0 ? '+' : '-') + text + '%';
    },
    price: function (value, digits) { return value == null || !isFinite(value) ? '–' : value.toFixed(digits == null ? 3 : digits); },
    ratio: function (value) { return value == null ? '–' : !isFinite(value) ? '∞' : value >= 100 ? '>100' : value.toFixed(2); },
    short: function (address) { return address ? address.slice(0, 6) + '…' + address.slice(-4) : ''; },
    // 文件、磁盘的大小(字节)
    bytes: function (size) {
      if (size == null || !isFinite(size)) return '–';
      return size >= 1073741824 ? num(size / 1073741824, 2) + ' GB' : size >= 1048576 ? num(size / 1048576, 1) + ' MB' : num(size / 1024, 0) + ' KB';
    },
    // 时间: 数据里是 Unix 秒, offset 是这一天(午夜)的时区偏移(秒); 夏令时切换的那天按 PB.offsetAt 逐个时刻改正
    clock: function (seconds, offset) {
      var date = new Date((seconds + PB.offsetAt(seconds, offset)) * 1000);
      return pad(date.getUTCHours()) + ':' + pad(date.getUTCMinutes());
    },
    clockSeconds: function (seconds, offset) {
      var date = new Date((seconds + PB.offsetAt(seconds, offset)) * 1000);
      return pad(date.getUTCHours()) + ':' + pad(date.getUTCMinutes()) + ':' + pad(date.getUTCSeconds());
    },
    monthDay: function (seconds, offset) {
      var date = new Date((seconds + PB.offsetAt(seconds, offset)) * 1000);
      return pad(date.getUTCMonth() + 1) + '-' + pad(date.getUTCDate());
    },
    dateTime: function (seconds, offset) { return fmt.monthDay(seconds, offset) + ' ' + fmt.clock(seconds, offset); },
    dateTimeSeconds: function (seconds, offset) { return fmt.monthDay(seconds, offset) + ' ' + fmt.clockSeconds(seconds, offset); },
    // 最后一次交易时间: 单日展示 HH:MM:SS(精确到秒), 多日/滚动区间/跨日盘前成交展示 MM-DD HH:MM, 悬停给完整时间 + 距今多久(非快照)
    lastTrade: function (seconds, offset, withDate, expectedDay) {
      if (!(seconds > 0)) return { text: '–', title: '' };
      var full = fmt.dateTimeSeconds(seconds, offset);
      var showDate = !!withDate || (!!expectedDay && fmt.monthDay(seconds, offset) !== String(expectedDay).slice(-5));
      var text = showDate ? fmt.dateTime(seconds, offset) : fmt.clockSeconds(seconds, offset);
      var title = full;
      if (!(PB.meta && PB.meta.snapshot)) {
        var now = typeof PB.now === 'function' ? PB.now() : Math.floor(Date.now() / 1000);
        var age = now - seconds;
        if (age >= 0 && age < 30 * 86400) title = full + ' · ' + fmt.ago(age);
      }
      return { text: text, title: title };
    },
    // 距开盘的秒数 -> "第 42 秒" / "开盘前 3 分"
    // 距这一轮开盘的秒数: 开盘前的写"开盘前 2.4 秒 / 12 秒 / 3 分 / 2 小时", 开盘后的写"第 N 秒"(地址页、轮次复盘)
    offset: function (seconds) {
      if (seconds == null) return '–';
      if (seconds < 0) return '开盘前 ' + beforeOpen(-seconds);
      return '第 ' + seconds + ' 秒';
    },
    // 同上, 开盘后的写成"2:31"(实时监控、对手方页)
    sinceOpen: function (seconds) {
      if (seconds == null) return '–';
      if (seconds < 0) return '开盘前 ' + beforeOpen(-seconds);
      return Math.floor(seconds / 60) + ':' + pad(Math.floor(seconds % 60));
    },
    beforeOpen: beforeOpen,
    // 第一笔到最后一笔(one: 一个时刻怎么写, 默认 sinceOpen; 也可以是几点几分几秒): 两头都写成"开盘前 …"的只写一次
    // "开盘前", 单位一样的再省一个单位("开盘前 4.6–2.4 秒"; 不一样的 "开盘前 3 分 – 12 秒"), 写出来一样的只写一个
    openSpan: function (first, last, one) {
      one = one || fmt.sinceOpen;
      if (first == null) return '–';
      var a = one(first), b = last == null ? a : one(last), early = /^开盘前 ([\d.]+) (秒|分|小时)$/;
      if (a === b) return a;
      var x = early.exec(a), y = early.exec(b);
      if (x && y) return x[2] === y[2] ? '开盘前 ' + x[1] + '–' + y[1] + ' ' + x[2] : a + ' – ' + y[1] + ' ' + y[2];
      return a + ' – ' + b;
    },
    ago: function (seconds) {
      if (seconds == null || !isFinite(seconds)) return '–';
      if (seconds < 90) return Math.max(0, Math.round(seconds)) + ' 秒前';
      if (seconds < 5400) return Math.round(seconds / 60) + ' 分钟前';
      if (seconds < 129600) return Math.round(seconds / 3600) + ' 小时前';
      return Math.round(seconds / 86400) + ' 天前';
    }
  };
  function pad(value) { return value < 10 ? '0' + value : String(value); }
  PB.pad = pad;
  PB.MICRO = MICRO;

  // ---------- 日期(YYYY-MM-DD 字符串) ----------
  PB.dates = {
    add: function (iso, days) {
      var parts = iso.split('-');
      var date = new Date(Date.UTC(+parts[0], +parts[1] - 1, +parts[2] + days));
      return date.getUTCFullYear() + '-' + pad(date.getUTCMonth() + 1) + '-' + pad(date.getUTCDate());
    },
    // 写法对、而且真有这一天: 浏览器会把 2026-02-31 进位成 03-03 而不是报错, 所以换算回来要和原来一样
    valid: function (iso) {
      if (!/^\d{4}-\d{2}-\d{2}$/.test(iso || '')) return false;
      var date = new Date(iso + 'T00:00:00Z');
      return !isNaN(date.getTime()) && date.toISOString().slice(0, 10) === iso;
    },
    list: function (end, count) {
      var out = [];
      for (var back = count - 1; back >= 0; back--) out.push(PB.dates.add(end, -back));
      return out;
    },
    short: function (iso) { return iso.slice(5); },
    weekday: function (iso) { return '周' + '日一二三四五六'.charAt(new Date(iso + 'T00:00:00Z').getUTCDay()); }
  };

  // ---------- 本地设置(浏览器不让存的时候就只留在内存里) ----------
  var memory = {};
  PB.store = {
    get: function (key, fallback) {
      try {
        var raw = window.localStorage.getItem('predict-board.' + key);
        if (raw != null) return JSON.parse(raw);
      } catch (error) { /* 存不了就用内存里的 */ }
      return Object.prototype.hasOwnProperty.call(memory, key) ? memory[key] : fallback;
    },
    set: function (key, value) {
      memory[key] = value;
      try { window.localStorage.setItem('predict-board.' + key, JSON.stringify(value)); } catch (error) { /* 忽略 */ }
    },
    // 只改其中几项, 别的照存着的(开着几个标签页时, 别的标签页刚改过的不会被这一页的旧值盖回去)。返回改完的整份
    patch: function (key, changes) {
      var next = Object.assign({}, PB.store.get(key, {}), changes);
      PB.store.set(key, next);
      return next;
    }
  };

  // ---------- 杂项 ----------
  // 屏幕窄(手机竖着拿): 有些表格把要紧的列挪到前面、图画矮一点。和 app.css 里 560px 那一档对得上
  PB.narrow = function () { return !!(window.matchMedia && window.matchMedia('(max-width: 560px)').matches); };
  PB.isAddress = function (text) { return /^0x[0-9a-fA-F]{40}$/.test(text || ''); };
  PB.debounce = function (fn, wait) {
    var timer = null;
    return function () {
      var args = arguments, self = this;
      clearTimeout(timer);
      timer = setTimeout(function () { fn.apply(self, args); }, wait);
    };
  };
  // 一段时间里最多跑一次(连续不断地触发时也会按时跑, 不像 debounce 要等到安静下来)
  PB.throttle = function (fn, wait) {
    var timer = null;
    return function () {
      if (timer) return;
      timer = setTimeout(function () { timer = null; fn(); }, wait);
    };
  };
  PB.clamp = function (value, low, high) { return Math.max(low, Math.min(high, value)); };
  PB.sum = function (list, pick) {
    var total = 0;
    for (var i = 0; i < list.length; i++) total += pick ? pick(list[i]) : list[i];
    return total;
  };
  PB.median = function (values) {
    if (!values.length) return null;
    var sorted = values.slice().sort(function (a, b) { return a - b; });
    var middle = sorted.length >> 1;
    return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
  };

  // note: 复制成了时提示的话(默认"已复制")
  PB.copy = function (text, note) {
    function fallback() {
      var area = PB.h('textarea', { class: 'sr-only' });
      area.value = text;
      document.body.appendChild(area);
      area.select();
      var ok = false;
      try { ok = document.execCommand('copy'); } catch (error) { ok = false; }
      area.remove();
      return ok;
    }
    var done = function (ok) { PB.toast(ok ? note || '已复制' : '复制失败, 请手动选中复制', ok ? '' : 'bad'); return ok; };
    // 返回的 Promise 说明复制成了没有, 需要接着做点什么的地方可以用
    if (navigator.clipboard && navigator.clipboard.writeText) {
      return navigator.clipboard.writeText(text).then(function () { return done(true); }, function () { return done(fallback()); });
    }
    return Promise.resolve(done(fallback()));
  };

  PB.download = function (filename, text, type) {
    var blob;
    try { blob = new Blob([text], { type: type || 'text/plain;charset=utf-8' }); } catch (error) { blob = null; }
    return PB.saveBlob(filename, blob);
  };
  // 把一块二进制数据(图片这类)存成文件
  PB.saveBlob = function (filename, blob) {
    try {
      if (!blob) throw new Error('没有内容');
      var url = URL.createObjectURL(blob);
      var link = PB.h('a', { href: url, download: filename, class: 'sr-only' });
      document.body.appendChild(link);
      link.click();
      link.remove();
      setTimeout(function () { URL.revokeObjectURL(url); }, 4000);
      return true;
    } catch (error) {
      PB.toast('这个环境不能保存文件', 'bad');
      return false;
    }
  };
  // CSV 的一格。表格软件会把 = + - @ 开头(或者制表符、回车开头)的格子当成公式算: 这样开头、又不是普通十进制数(比如 -12.5)的,
  // 前面加一个 ' 只当文字。和看板程序自己导出 CSV 的规矩一样(py.rs 的 inert_text); -Infinity 这类不算数
  var DECIMAL = /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/;
  // 一段日期(PB.data.range 的结果)写进导出文件的说明: 统计范围、时区、实际计入几天、没读出来的和还没有数据的日子、导出时间;
  // extra 是这份导出自己的几行(筛选条件、样本……), 放在导出时间前面。partial: 有日子没读出来, 文件名要标出来(PB.partialName)
  PB.rangeNotes = function (range, extra) {
    var dates = range.dates || [], failed = range.failed || [], days = range.days || [];
    var empty = days.filter(function (day) { return !day.settled; }).map(function (day) { return day.date; });
    var spanText = range.rolling && range.rollingWindow
      ? '滚动近 ' + range.rolling + ' 小时(' + PB.fmt.dateTime(range.rollingWindow.first, PB.meta.utcOffset || 0) + ' ~ ' + PB.fmt.dateTime(range.rollingWindow.end, PB.meta.utcOffset || 0) + ')'
      : dates[0] + (dates.length > 1 ? ' ~ ' + dates[dates.length - 1] : '') + '(' + dates.length + ' 天)';
    var notes = [
      ['统计范围', spanText],
      ['市场', PB.marketLabel()],
      ['时区', PB.meta.timezone + '(每一天按这个时区划分)'],
      // 知道有数据的是几天(全部地址的导出: 看板只告诉页面几天有数据)就照实写: 没有数据的日子不算"计入"
      ['实际计入', range.rolling
        ? '滚动近 ' + range.rolling + ' 小时(覆盖 ' + (range.rollingDates || dates).join('、') + ')'
        : range.counted != null
          ? '请求 ' + dates.length + ' 天: 有数据 ' + range.counted + ' 天、没有数据 ' + Math.max(0, dates.length - failed.length - range.counted) + ' 天、读不出来 ' + failed.length + ' 天'
          : (dates.length - failed.length) + ' / ' + dates.length + ' 天']
    ];
    if (failed.length) notes.push(['没读出来的日子(不在这份数里)', failed.map(function (item) { return item.date + '(' + item.error + ')'; }).join('; ')]);
    if (empty.length) notes.push(['还没有数据的日子', empty.join('、')]);
    (extra || []).forEach(function (note) { if (note) notes.push(note); });
    notes.push(['导出时间', PB.exportTime()]);
    return { notes: notes, partial: failed.length > 0 };
  };
  // 现在(看板的时区): 2026-12-04 09:30(Asia/Shanghai), 写在导出文件里
  PB.exportTime = function () {
    var now = PB.now(), offset = PB.offsetAt ? PB.offsetAt(now, PB.meta.utcOffset || 0) : (PB.meta.utcOffset || 0);
    return new Date((now + offset) * 1000).toISOString().slice(0, 16).replace('T', ' ') + '(' + PB.meta.timezone + ')';
  };
  // 有日子没读出来的导出: 文件名在扩展名前面加 -partial, 一眼看得出不是完整的
  PB.partialName = function (name, partial) { return partial ? name.replace(/(\.\w+)$/, '-partial$1') : name; };
  PB.csvCell = function (value) {
    var text = value == null ? '' : String(value);
    if (/^[=+\-@\t\r]/.test(text) && !DECIMAL.test(text)) text = "'" + text;
    return /[",\n\r]/.test(text) ? '"' + text.replace(/"/g, '""') + '"' : text;
  };
  // 表格导出成 CSV(带 BOM, Excel 打开中文不乱码)。notes: 写在表格前面的几行说明([名字, 内容…]): 统计范围、时区、实际计入几天、
  // 哪几天没读出来…… 离开页面以后, 光看文件也知道这份数是怎么来的。说明每行以 # 开头(读表的程序一般能当注释跳过), 空一行再接表头
  PB.csv = function (filename, header, rows, notes) {
    var cell = function (value) { return PB.csvCell(value); };
    var lines = (notes || []).map(function (note) { return ['# ' + note[0]].concat(note.slice(1)).map(cell).join(','); });
    if (lines.length) lines.push('');
    lines.push(header.map(cell).join(','));
    for (var i = 0; i < rows.length; i++) lines.push(rows[i].map(cell).join(','));
    return PB.download(filename, '﻿' + lines.join('\r\n') + '\r\n', 'text/csv;charset=utf-8');
  };

  var toastBox = null;
  // page 为真: 只和这一页有关的提示(填的地址不对、最多对比几个……), 换页面时一起收起来, 不留到别的页面上误导人
  PB.toast = function (message, kind, keep, page) {
    if (!toastBox) { toastBox = PB.h('div', { class: 'toasts', role: 'status', 'aria-live': 'polite' }); document.body.appendChild(toastBox); }
    var node = PB.h('div', { class: 'toast' + (kind ? ' ' + kind : ''), 'data-page': page ? '' : null }, message);
    toastBox.appendChild(node);
    // 最多同时四条: 先收最早的普通提示, 红色的(出错、可能是价格源断了)尽量留着
    while (toastBox.children.length > 4) {
      var plain = Array.prototype.filter.call(toastBox.children, function (item) { return item !== node && !item.classList.contains('bad'); })[0];
      toastBox.removeChild(plain || toastBox.firstChild);
    }
    setTimeout(function () { node.remove(); }, keep || 3200);
    return node;
  };
  PB.clearPageToasts = function () {
    if (toastBox) Array.prototype.forEach.call(toastBox.querySelectorAll('.toast[data-page]'), function (node) { node.remove(); });
  };

  // 简单的事件: 数据变了通知界面
  var listeners = {};
  // 返回取消订阅的函数: 按次画出来的那一块(比如地址页的异动横幅)换掉时摘掉自己, 免得每画一次就多挂一个、把旧页面一直留在内存里
  PB.on = function (name, fn) {
    (listeners[name] = listeners[name] || []).push(fn);
    return function () {
      var list = listeners[name] || [], at = list.indexOf(fn);
      if (at >= 0) list.splice(at, 1);
    };
  };
  PB.emit = function (name, detail) { (listeners[name] || []).slice().forEach(function (fn) { fn(detail); }); };
})();
