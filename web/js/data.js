// 数据层: 从看板服务(或快照文件里嵌的数据)取数, 并把多天的数据合并、算出各种指标。
(function () {
  'use strict';
  var PB = window.PB;

  // ---------- 数据来源 ----------
  function httpSource() {
    function request(path, options) {
      return fetch(path, options).then(function (response) {
        return response.json().catch(function () { return null; }).then(function (data) {
          if (!response.ok) throw new Error((data && data.error) || '请求失败(' + response.status + ')');
          return data;
        });
      }, function () { throw new Error('连不上看板服务, 它还在运行吗?'); });
    }
    function post(path, body) {
      return request(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    }
    return {
      meta: function () { return request('/api/meta'); },
      status: function () { return request('/api/status'); },
      day: function (date) { return request('/api/day?date=' + date); },
      addresses: function (date, list) {
        return request('/api/address?date=' + date + '&address=' + list.join(',')).then(function (data) { return data.addresses; });
      },
      round: function (start) { return request('/api/round?start=' + start); },
      names: function () { return request('/api/names').then(function (data) { return data.names; }); },
      lookupNames: function (list) { return post('/api/names', { addresses: list }).then(function (data) { return data.names; }); },
      watchlist: function () { return request('/api/watchlist').then(function (data) { return data.items; }); },
      saveWatchlist: function (items) { return post('/api/watchlist', { items: items }).then(function (data) { return data.items; }); },
      sync: function (date) { return post('/api/sync', { date: date }).then(function (data) { return data.job; }); },
      live: function () { return request('/api/live'); }
    };
  }

  // 快照: 数据都嵌在这个 HTML 文件里, 不发任何网络请求
  function snapshotSource(blob) {
    var days = {}, details = null, included = null;
    function ok(value) { return Promise.resolve(value); }
    function attempt(fn) { return new Promise(function (resolve) { resolve(fn()); }); }
    function getDetails() {
      if (!details) {
        details = PB.unpack(blob.details);
        included = new Set(blob.detailAddresses || []);
      }
      return details;
    }
    function getDay(date) {
      if (!blob.days[date]) throw new Error('快照里没有 ' + date + ' 的数据');
      return days[date] || (days[date] = PB.unpack(blob.days[date]));
    }
    return {
      meta: function () { return ok(blob.meta); },
      status: function () { return ok(blob.status); },
      day: function (date) { return attempt(function () { return getDay(date); }); },
      addresses: function (date, list) {
        return attempt(function () {
          var all = getDetails()[date] || {}, out = {};
          list.forEach(function (address) {
            var key = address.toLowerCase();
            out[key] = included.has(key) ? (all[key] || []) : null;   // null = 快照里没带这个地址的逐轮明细
          });
          return out;
        });
      },
      round: function (start) {
        return attempt(function () {
          var all = getDetails(), rows = [], names = {};
          Object.keys(blob.days).forEach(function (date) {
            getDay(date).rows.forEach(function (row) { names[row[0].toLowerCase()] = row[0]; });
          });
          Object.keys(all).forEach(function (date) {
            Object.keys(all[date]).forEach(function (key) {
              all[date][key].forEach(function (record) {
                if (record[0] === start) rows.push([names[key] || key].concat(record.slice(1)));
              });
            });
          });
          rows.sort(function (a, b) { return b[1] - a[1]; });
          return { start: start, rows: rows, partial: true };
        });
      },
      names: function () { return ok(blob.names || {}); },
      lookupNames: function () { return ok({}); },
      watchlist: function () { return ok(PB.store.get('snapshot-watch.' + (blob.meta.generatedAt || 0), blob.watchlist || [])); },
      saveWatchlist: function (items) { PB.store.set('snapshot-watch.' + (blob.meta.generatedAt || 0), items); return ok(items); },
      sync: function () { return Promise.reject(new Error('快照是离线文件, 不能拉取数据')); },
      live: function () { return ok({ enabled: false, round: null, prev: null, smart: [] }); }
    };
  }

  function mapLimit(items, limit, worker) {
    var results = new Array(items.length), next = 0;
    function run() {
      if (next >= items.length) return Promise.resolve();
      var index = next++;
      return Promise.resolve(worker(items[index], index)).then(function (value) { results[index] = value; return run(); });
    }
    var runners = [];
    for (var i = 0; i < Math.min(limit, items.length); i++) runners.push(run());
    return Promise.all(runners).then(function () { return results; });
  }

  function indexOf(fields) {
    var map = {};
    fields.forEach(function (name, position) { map[name] = position; });
    return map;
  }

  // ---------- 初始化 ----------
  PB.names = new Map();     // 小写地址 -> 昵称('' = 查过, 没有昵称)
  PB.status = { days: [], sync: { enabled: false, jobs: [] } };
  PB.statusAt = 0;

  var data = PB.data = {};
  var dayCache = new Map();        // 日期 -> { promise, signature, fetchedAt }
  var addressCache = new Map();    // 日期|小写地址 -> { signature, rows }
  var rangeCache = [];             // 最近算过的几个区间
  var askedNames = new Set();

  data.init = function () {
    var element = document.getElementById('snapshot-data');
    PB.source = element ? snapshotSource(JSON.parse(element.textContent)) : httpSource();
    return Promise.all([PB.source.meta(), PB.source.status(), PB.source.names(), PB.source.watchlist()]).then(function (parts) {
      PB.meta = parts[0];
      PB.R = indexOf(PB.meta.fields);
      PB.F = indexOf(PB.meta.recordFields);
      PB.D = indexOf(PB.meta.roundFields);
      PB.R.daysActive = PB.meta.fields.length;       // 多天合并后追加的两列
      PB.R.daysWon = PB.meta.fields.length + 1;
      applyStatus(parts[1]);
      Object.keys(parts[2] || {}).forEach(function (key) { PB.names.set(key.toLowerCase(), parts[2][key]); });
      PB.watch.load(parts[3] || []);
    });
  };

  function applyStatus(status) {
    var before = {};
    (PB.status.days || []).forEach(function (info) { before[info.date] = info.signature; });
    PB.status = status;
    PB.statusAt = Date.now();
    PB.clockSkew = status.now - Date.now() / 1000;    // 服务端时间 - 本机时间
    var changed = [];
    (status.days || []).forEach(function (info) {
      if (before[info.date] !== undefined && before[info.date] !== info.signature) changed.push(info.date);
    });
    return changed;
  }
  data.refreshStatus = function () {
    return PB.source.status().then(function (status) {
      var changed = applyStatus(status);
      PB.emit('status', changed);
      return changed;
    });
  };
  PB.now = function () { return Date.now() / 1000 + (PB.clockSkew || 0); };
  PB.dayInfo = function (date) {
    var days = PB.status.days || [];
    for (var i = 0; i < days.length; i++) if (days[i].date === date) return days[i];
    return null;
  };
  PB.today = function () { return PB.status.today || PB.meta.today; };

  // ---------- 一天的数据 ----------
  function indexDay(raw) {
    var index = new Map(), roundIndex = new Map(), i;
    for (i = 0; i < raw.rows.length; i++) index.set(raw.rows[i][0].toLowerCase(), raw.rows[i]);
    for (i = 0; i < raw.rounds.length; i++) roundIndex.set(raw.rounds[i][0], raw.rounds[i]);
    raw.index = index;
    raw.roundIndex = roundIndex;
    raw.end = raw.first + raw.slots * raw.interval;
    return raw;
  }
  data.day = function (date) {
    var info = PB.dayInfo(date), entry = dayCache.get(date);
    if (entry) {
      var stale = info && entry.signature && entry.signature !== info.signature && PB.statusAt > entry.fetchedAt;
      if (!stale) { dayCache.delete(date); dayCache.set(date, entry); return entry.promise; }
    }
    entry = { signature: null, fetchedAt: Date.now() };
    entry.promise = PB.source.day(date).then(function (raw) {
      entry.signature = raw.signature;
      entry.fetchedAt = Date.now();
      return indexDay(raw);
    });
    entry.promise.catch(function () { if (dayCache.get(date) === entry) dayCache.delete(date); });
    dayCache.set(date, entry);
    while (dayCache.size > 40) dayCache.delete(dayCache.keys().next().value);
    return entry.promise;
  };

  // ---------- 区间(一天或连续多天) ----------
  function mergeDays(days) {
    var R = PB.R;
    if (days.length === 1) return { rows: days[0].rows, index: days[0].index };
    var index = new Map(), rows = [], lastAt = R.last, extra = R.daysActive;
    days.forEach(function (day) {
      var source = day.rows;
      for (var n = 0; n < source.length; n++) {
        var row = source[n], key = row[0].toLowerCase(), total = index.get(key);
        if (!total) {
          total = row.slice();
          total[extra] = 1;
          total[extra + 1] = row[1] > 0 ? 1 : 0;
          index.set(key, total);
          rows.push(total);
        } else {
          for (var i = 1; i < lastAt; i++) total[i] += row[i];
          if (row[lastAt] > total[lastAt]) total[lastAt] = row[lastAt];
          total[extra] += 1;
          if (row[1] > 0) total[extra + 1] += 1;
        }
      }
    });
    rows.sort(function (a, b) { return b[1] - a[1]; });
    return { rows: rows, index: index };
  }

  function Range(end, dates, loaded) {
    var self = this;
    this.end = end;
    this.dates = dates;
    this.days = [];        // 取到了的日期(可能一轮都还没结算)
    this.failed = [];      // 没取到的日期
    loaded.forEach(function (item, position) {
      if (item && item.error) self.failed.push({ date: dates[position], error: item.error });
      else self.days.push(item);
    });
    var merged = mergeDays(this.days.length ? this.days : [{ rows: [], index: new Map() }]);
    this.rows = merged.rows;
    this.index = merged.index;
    this.rounds = [];
    this.settled = 0;
    this.total = 0;
    this.days.forEach(function (day) {
      self.settled += day.settled;
      self.total += day.slots - day.missing.length;
      for (var i = 0; i < day.rounds.length; i++) self.rounds.push(day.rounds[i]);
    });
    this.key = this.days.map(function (day) { return day.date + '@' + day.signature; }).join('|') + '#' + dates.join(',');
    this.multi = dates.length > 1;
  }
  Range.prototype.dayFor = function (start) {
    for (var i = 0; i < this.days.length; i++) if (start >= this.days[i].first && start < this.days[i].end) return this.days[i];
    return this.days[this.days.length - 1] || null;
  };
  Range.prototype.offsetFor = function (start) {
    var day = this.dayFor(start);
    return day ? day.utcOffset : (PB.meta.utcOffset || 0);
  };
  Range.prototype.row = function (address) { return this.index.get(address.toLowerCase()) || null; };
  Range.prototype.rankOf = function (address) {
    if (!this.ranks) {
      this.ranks = new Map();
      for (var i = 0; i < this.rows.length; i++) this.ranks.set(this.rows[i][0].toLowerCase(), i + 1);
    }
    return this.ranks.get(address.toLowerCase()) || null;
  };
  Range.prototype.summary = function () {
    if (!this.summaryCache) this.summaryCache = PB.calc.summary(this.rows, this.rounds);
    return this.summaryCache;
  };
  // 某个地址在区间里每一天的盈亏(没参与的那天是 null)
  Range.prototype.daily = function (address) {
    var key = address.toLowerCase();
    return this.days.map(function (day) {
      var row = day.index.get(key);
      return row ? row[1] : null;
    });
  };
  Range.prototype.label = function () {
    return this.multi ? this.dates[0] + ' ~ ' + this.dates[this.dates.length - 1] + '(' + this.dates.length + ' 天)' : this.dates[0];
  };

  data.range = function (end, count) {
    var dates = PB.dates.list(end, count);
    return mapLimit(dates, 4, function (date) {
      return data.day(date).catch(function (error) { return { error: error.message || String(error) }; });
    }).then(function (loaded) {
      var key = loaded.map(function (item, position) {
        return dates[position] + '@' + (item.error ? 'x' : item.signature);
      }).join('|') + '#' + dates.join(',');
      for (var i = 0; i < rangeCache.length; i++) if (rangeCache[i].key === key) return rangeCache[i];
      var range = new Range(end, dates, loaded);
      rangeCache.unshift(range);
      rangeCache.length = Math.min(rangeCache.length, 3);
      return range;
    });
  };

  // ---------- 地址的逐轮记录 ----------
  // 返回 Map(小写地址 -> 记录数组; 快照里没带明细的地址是 null)
  data.addressDays = function (addresses, day) {
    var result = new Map(), need = [];
    addresses.forEach(function (address) {
      var key = address.toLowerCase(), cached = addressCache.get(day.date + '|' + key);
      if (cached && cached.signature === day.signature) result.set(key, cached.rows);
      else need.push(address);
    });
    if (!need.length) return Promise.resolve(result);
    var chunks = [];
    for (var i = 0; i < need.length; i += 40) chunks.push(need.slice(i, i + 40));
    return mapLimit(chunks, 2, function (chunk) {
      return PB.source.addresses(day.date, chunk).then(function (found) {
        chunk.forEach(function (address) {
          var key = address.toLowerCase(), rows = found[key] === undefined ? [] : found[key];
          addressCache.set(day.date + '|' + key, { signature: day.signature, rows: rows });
          result.set(key, rows);
        });
      });
    }).then(function () {
      while (addressCache.size > 1500) addressCache.delete(addressCache.keys().next().value);
      return result;
    });
  };

  // 一个地址在整个区间里的每一轮(已经和轮次信息对上), 按时间先后
  data.addressRange = function (address, range) {
    var key = address.toLowerCase();
    return mapLimit(range.days, 3, function (day) {
      return data.addressDays([address], day).then(function (found) { return found.get(key); });
    }).then(function (perDay) {
      var rounds = [], available = true;
      perDay.forEach(function (rows, position) {
        if (rows === null) { available = false; return; }
        var day = range.days[position];
        for (var i = 0; i < rows.length; i++) rounds.push(PB.calc.join(rows[i], day));
      });
      return { available: available, rounds: rounds };
    });
  };

  data.round = function (start) { return PB.source.round(start); };

  // ---------- 昵称 ----------
  data.wantNames = function (addresses) {
    if (!PB.meta.online) return;
    var need = [];
    addresses.forEach(function (address) {
      var key = address.toLowerCase();
      if (!PB.names.has(key) && !askedNames.has(key)) { askedNames.add(key); need.push(address); }
    });
    for (var i = 0; i < need.length; i += 50) {
      PB.source.lookupNames(need.slice(i, i + 50)).then(function (names) {
        var fresh = false;
        Object.keys(names || {}).forEach(function (key) {
          if (names[key] && PB.names.get(key.toLowerCase()) !== names[key]) fresh = true;
          PB.names.set(key.toLowerCase(), names[key]);
        });
        if (fresh) PB.emit('names');
      }).catch(function () { /* 查不到昵称不影响使用 */ });
    }
  };
  // 显示用的名字: 自己起的标签优先, 其次是平台昵称
  PB.nameOf = function (address) {
    var item = PB.watch.get(address);
    if (item && item.label) return item.label;
    return PB.names.get(address.toLowerCase()) || '';
  };

  // ---------- 观察列表 ----------
  PB.watch = {
    items: [],
    map: new Map(),
    load: function (items) {
      this.items = items.slice();
      this.map = new Map();
      for (var i = 0; i < this.items.length; i++) this.map.set(this.items[i].address.toLowerCase(), this.items[i]);
    },
    has: function (address) { return this.map.has(address.toLowerCase()); },
    get: function (address) { return this.map.get(address.toLowerCase()) || null; },
    addresses: function () { return this.items.map(function (item) { return item.address; }); },
    commit: function (items) {
      var self = this;
      this.load(items);
      PB.emit('watch');
      return PB.source.saveWatchlist(this.items).then(function (saved) {
        self.load(saved);
      }, function (error) { PB.toast('观察列表没保存上: ' + error.message, 'bad'); });
    },
    add: function (address, label, note) {
      if (this.has(address)) return this.update(address, { label: label || this.get(address).label, note: note || this.get(address).note });
      if (this.items.length >= 300) { PB.toast('观察列表最多 300 个地址', 'bad'); return Promise.resolve(); }
      return this.commit(this.items.concat([{ address: address, label: label || '', note: note || '', addedAt: Math.round(Date.now() / 1000) }]));
    },
    remove: function (address) {
      var key = address.toLowerCase();
      return this.commit(this.items.filter(function (item) { return item.address.toLowerCase() !== key; }));
    },
    toggle: function (address) { return this.has(address) ? this.remove(address) : this.add(address); },
    update: function (address, patch) {
      var key = address.toLowerCase();
      return this.commit(this.items.map(function (item) {
        return item.address.toLowerCase() === key ? Object.assign({}, item, patch) : item;
      }));
    }
  };

  // ---------- 指标 ----------
  var calc = PB.calc = {
    buy: function (row) { return row[PB.R.buy_a] + row[PB.R.buy_b]; },
    sell: function (row) { return row[PB.R.sell_a] + row[PB.R.sell_b]; },
    volume: function (row) { var R = PB.R; return row[R.buy_a] + row[R.buy_b] + row[R.sell_a] + row[R.sell_b]; },
    winRate: function (row) { return row[PB.R.rounds] ? row[PB.R.wins] / row[PB.R.rounds] : null; },
    // 方向胜率: 有净方向且分出涨跌的轮次里, 净方向押对的比例
    dirRate: function (row) { return row[PB.R.dir_rounds] ? row[PB.R.dir_wins] / row[PB.R.dir_rounds] : null; },
    // 盈亏比: 盈利轮次的总盈利 ÷ 亏损轮次的总亏损
    profitFactor: function (row) {
      var gain = row[PB.R.gain], loss = gain - row[PB.R.pnl];
      if (loss <= 0) return gain > 0 ? Infinity : null;
      return gain / loss;
    },
    avgBuy: function (row) {
      var shares = row[PB.R.buy_shares_a] + row[PB.R.buy_shares_b];
      return shares > 0 ? calc.buy(row) / shares : null;
    },
    margin: function (row) { var volume = calc.volume(row); return volume ? row[PB.R.pnl] / volume : null; },
    makerShare: function (row) { var volume = calc.volume(row); return volume ? row[PB.R.maker_volume] / volume : null; },
    // 买入金额里 Up 占多少
    upShare: function (row) { var buy = calc.buy(row); return buy ? row[PB.R.buy_a] / buy : null; },
    stake: function (row) { return row[PB.R.rounds] ? calc.buy(row) / row[PB.R.rounds] : null; },
    perRound: function (row) { return row[PB.R.rounds] ? row[PB.R.pnl] / row[PB.R.rounds] : null; },
    phases: function (row) {
      var R = PB.R;
      return [row[R.buy_pre], row[R.buy_p1], row[R.buy_p2], row[R.buy_p3], row[R.buy_p4], row[R.buy_p5]];
    },
    // 买入金额里最后两段(对 5 分钟市场就是最后 2 分钟)占多少
    lateShare: function (row) {
      var R = PB.R, total = calc.buy(row);
      return total ? (row[R.buy_p4] + row[R.buy_p5]) / total : null;
    },
    daysWon: function (row) { return row[PB.R.daysWon] == null ? (row[PB.R.pnl] > 0 ? 1 : 0) : row[PB.R.daysWon]; },
    daysActive: function (row) { return row[PB.R.daysActive] == null ? 1 : row[PB.R.daysActive]; }
  };

  calc.summary = function (rows, rounds) {
    var R = PB.R, D = PB.D, out = {
      accounts: rows.length, winners: 0, losers: 0, volume: 0, maker: 0, fees: 0, rebates: 0, net: 0, gain: 0,
      up: 0, down: 0, tie: 0, roundVolume: 0
    };
    for (var i = 0; i < rows.length; i++) {
      var row = rows[i], pnl = row[R.pnl];
      if (pnl > 0) { out.winners++; out.gain += pnl; } else if (pnl < 0) out.losers++;
      out.net += pnl;
      out.volume += row[R.buy_a] + row[R.buy_b] + row[R.sell_a] + row[R.sell_b];
      out.maker += row[R.maker_volume];
      out.fees += row[R.fees];
      out.rebates += row[R.rebates];
    }
    out.marketVolume = out.volume - out.maker;      // 每笔成交只按吃单一侧计一次
    out.loss = out.gain - out.net;
    var top = 0;
    for (var n = 0; n < Math.min(10, rows.length); n++) if (rows[n][R.pnl] > 0) top += rows[n][R.pnl];
    out.topGain = top;                               // rows 默认按盈亏从高到低排
    for (var k = 0; k < rounds.length; k++) {
      var win = rounds[k][D.win];
      if (win === 0) out.up++; else if (win === 1) out.down++; else out.tie++;
      out.roundVolume += rounds[k][D.volume] || 0;
    }
    return out;
  };

  // 盈亏分布: 每个档位有多少地址、合计盈亏多少
  calc.histogram = function (rows) {
    var edges = [-1000, -100, -10, 0, 10, 100, 1000];
    var labels = ['亏 1000 以上', '亏 100~1000', '亏 10~100', '亏 10 以内', '赚 10 以内', '赚 10~100', '赚 100~1000', '赚 1000 以上'];
    var short = ['亏>1k', '亏100+', '亏10+', '亏<10', '赚<10', '赚10+', '赚100+', '赚>1k'];
    var buckets = labels.map(function (label, position) { return { label: label, short: short[position], count: 0, pnl: 0, sign: position < 4 ? -1 : 1 }; });
    var flat = 0;
    for (var i = 0; i < rows.length; i++) {
      var pnl = rows[i][PB.R.pnl], value = pnl / PB.MICRO, slot;
      if (pnl === 0) { flat++; continue; }
      if (value < 0) slot = value <= edges[0] ? 0 : value <= edges[1] ? 1 : value <= edges[2] ? 2 : 3;
      else slot = value < edges[4] ? 4 : value < edges[5] ? 5 : value < edges[6] ? 6 : 7;
      buckets[slot].count++;
      buckets[slot].pnl += pnl;
    }
    return { buckets: buckets, flat: flat };
  };

  // 把一条逐轮记录和这一轮的信息拼成一个对象
  calc.join = function (record, day) {
    var F = PB.F, D = PB.D, round = day.roundIndex.get(record[0]) || null;
    var item = {
      start: record[0], date: day.date, offset: day.utcOffset, round: round,
      win: round ? round[D.win] : null,
      startPrice: round ? round[D.startPrice] : null,
      endPrice: round ? round[D.endPrice] : null,
      pnl: record[F.pnl], makerVolume: record[F.maker_volume], fees: record[F.fees], rebates: record[F.rebates], fills: record[F.fills],
      buyA: record[F.buy_a], buySharesA: record[F.buy_shares_a], sellA: record[F.sell_a], sellSharesA: record[F.sell_shares_a],
      buyB: record[F.buy_b], buySharesB: record[F.buy_shares_b], sellB: record[F.sell_b], sellSharesB: record[F.sell_shares_b],
      first: record[F.t_first], last: record[F.t_last],
      phases: [record[F.buy_pre], record[F.buy_p1], record[F.buy_p2], record[F.buy_p3], record[F.buy_p4], record[F.buy_p5]]
    };
    item.buy = item.buyA + item.buyB;
    item.sell = item.sellA + item.sellB;
    item.volume = item.buy + item.sell;
    item.lean = (item.buySharesA - item.sellSharesA) - (item.buySharesB - item.sellSharesB);
    item.side = item.lean > 0 ? 0 : item.lean < 0 ? 1 : null;                 // 净方向: 0 = Up, 1 = Down
    var bought = item.side === 0 ? item.buyA : item.side === 1 ? item.buyB : 0;
    var shares = item.side === 0 ? item.buySharesA : item.side === 1 ? item.buySharesB : 0;
    item.sidePrice = shares > 0 ? bought / shares : null;                      // 在净方向上的平均买入价
    item.sideBuy = bought;
    item.correct = (item.win === 0 || item.win === 1) && item.side != null ? item.side === item.win : null;
    return item;
  };

  // 等额跟单的理论回报: 每轮在对方的净方向上、按对方的均价吃单买 1 USDT(手续费按 feeRate), 持有到结算。
  // 返回每 1 USDT 的盈亏; fade 为 true 时买相反方向(价格按 1 - p 估)。
  calc.copyReturn = function (item, fade, feeRate) {
    if (item.side == null || item.sidePrice == null || item.win == null) return null;
    var price = fade ? 1 - item.sidePrice : item.sidePrice;
    if (!(price > 0.001 && price < 0.999)) return null;
    var side = fade ? 1 - item.side : item.side;
    var shares = (1 / price) * (1 - feeRate * Math.min(price, 1 - price));
    var payout = item.win === 2 ? 0.5 : item.win === side ? 1 : 0;
    return shares * payout - 1;
  };
})();
