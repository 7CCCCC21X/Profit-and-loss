// 成交提醒。只有这一套(以前"设置"里一套、实时监控页里又一套, 同一笔成交各弹一次): 实时数据每来一份就和上一份比, 挑出新的成交,
// 按规则提醒 —— 页面右下角的提示、声音、系统通知。和正在看哪一页无关, 页面切到后台时也照样(定时见 app.js)。
// 上半部分是纯计算(calc.*, 不碰页面, 测试里用 node 跑), 下半部分是声音、通知和设置面板。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, fmt = PB.fmt, calc = PB.calc;

  // ---------- 规则 ----------
  // watch 观察的地址成交(单笔不少于 watchMin USDT, 0 是每一笔都提醒), big 大单(单笔不少于 bigMin USDT, 不管是谁的),
  // smart 聪明钱一致看一边(至少 smartMin 个), close 快收盘了(还剩 closeSec 秒); sound 出声, notify 不在看这个窗口时发系统通知
  var RULES = ['watch', 'big', 'smart', 'close'];
  var DEFAULTS = { watch: false, watchMin: 0, big: false, bigMin: 1000, smart: false, smartMin: 3, close: false, closeSec: 30, sound: true, notify: true };
  // 每个门槛能填多少。大单最低是看板单独列出来的金额: 别人的成交不到这个数的看板不给页面, 填低了也提醒不了
  calc.alertLimits = function () {
    return { watchMin: [0, 1e7], bigMin: [(PB.meta && PB.meta.bigFill) || 500, 1e7], smartMin: [1, 30], closeSec: [5, 3600] };
  };
  calc.alertNumber = function (name, value) {
    var limit = calc.alertLimits()[name], number = Math.round(Number(value) || 0);
    return Math.max(limit[0], Math.min(limit[1], number));
  };
  // 存着的规则(saved)补全、改到能填的范围里。还没存过的话, 照以前那两套设置来: old 是"设置"里的"观察的地址下单时提示我"
  // (每一笔都提醒, 不出声), local 是实时监控页里的"本地提醒"(门槛填 0 是不要这一条)
  calc.alertRules = function (saved, old, local) {
    var rules = Object.assign({}, DEFAULTS), had = local && typeof local === 'object' ? local : null;
    if (saved && typeof saved === 'object') {
      Object.keys(DEFAULTS).forEach(function (name) { if (typeof saved[name] === typeof DEFAULTS[name]) rules[name] = saved[name]; });
    } else {
      if (had) {
        [['watch', 'watchMin', had.watchMinUsd], ['big', 'bigMin', had.bigFillMinUsd], ['smart', 'smartMin', had.smartMinConsensus], ['close', 'closeSec', had.closeWarnSec]]
          .forEach(function (item) {
            if (!(item[2] > 0)) return;
            rules[item[1]] = item[2];
            rules[item[0]] = !!had.enabled;
          });
        if (had.enabled) { rules.sound = had.sound !== false; rules.notify = !!had.desktop; }
      }
      if (old) {
        rules.watch = true;
        rules.watchMin = 0;
        rules.notify = true;
        if (!had || !had.enabled) rules.sound = false;
      }
    }
    ['watchMin', 'bigMin', 'smartMin', 'closeSec'].forEach(function (name) { rules[name] = calc.alertNumber(name, rules[name]); });
    return rules;
  };
  calc.alertCount = function (rules) { return RULES.filter(function (name) { return rules[name]; }).length; };

  // ---------- 挑出新的成交 ----------
  // 实时数据里的一行(持仓、成交)是不是聪明钱的: 加了星的聪明钱列在"观察"那一组, 但它还是聪明钱(看板给的 smart)
  calc.isSmart = function (item) { return !!item && (item.smart === true || item.group === 'smart'); };
  // 这几个地址里净持仓偏 Up 的几个、偏 Down 的几个; 一边不少于 least 个、而且是另一边的两倍以上, 才算一致(side: 0 看 Up, 1 看 Down)。
  // look: 页面上写哪一句 —— 'up' / 'down' 一致, 'split' 两边都有人而且谁也没多出一倍, 'few' 有方向的人太少、说不上一致, null 有方向的不到 2 个
  calc.leanOf = function (positions, least) {
    var up = 0, down = 0;
    (positions || []).forEach(function (position) {
      var net = position.sharesA - position.sharesB;
      if (net >= PB.MICRO) up++;
      else if (net <= -PB.MICRO) down++;
    });
    var side = up >= least && up >= down * 2 ? 0 : down >= least && down >= up * 2 ? 1 : null;
    var split = up + down >= least && Math.max(up, down) < Math.min(up, down) * 2;
    return { side: side, up: up, down: down, look: side === 0 ? 'up' : side === 1 ? 'down' : split ? 'split' : up + down >= 2 ? 'few' : null };
  };
  // 聪明钱(加了星的也算)偏哪一边
  calc.smartLean = function (positions, least) { return calc.leanOf((positions || []).filter(calc.isSmart), least); };
  // 一份份实时数据(/api/live 的回答)看过去, 挑出以前没见过的成交。整个页面只建一个, 换页面不重来(离开实时监控再回来, 旧成交不会又报一遍)。
  // 按"哪一轮的第几笔"(seq)认, 上一轮也看: 收盘前最后几秒的成交要过十来秒才出现在接口里, 那时候页面已经换到下一轮了。
  // read(data, smartMin, since) 返回: fresh 新出来的成交, opening 刚换到这一轮时它开盘前就有的成交(都是 { fill, round, last: 是不是上一轮的 }),
  //   lean 聪明钱刚变成一致看哪边(没变是 null)。since: 从几时开始看的(秒, 打开页面、打开提醒的那一刻): 头一份数据里在它以后成交的也算新的
  //   (页面刚打开时看板要先花几秒把这一轮拉下来, 这几秒里的成交和以前的是一起来的)
  // closing(now, sec): 这一轮只剩 sec 秒了, 返回 { round, left }(一轮只说一次)
  // reset(): 从头来(刚打开提醒): 下一份数据里已经有的都不算新的
  calc.alertFeed = function () {
    var seen = null;           // 轮次开始时间 → 看到第几笔了。null: 一份都还没看过; -1: 打开页面时这一轮还没拉好, 拉好的那一份算旧的
    var leans = {}, current = null, rung = 0;
    // 这一轮已经有几笔(看板记到第几笔了, 不只是给了页面的那些): 中途才收藏的地址, 收藏以前的成交不会当成新的报
    function top(round) { return (round.fills || []).reduce(function (most, fill) { return Math.max(most, fill.seq); }, round.legs || 0); }
    return {
      read: function (data, smartMin, since) {
        var out = { fresh: [], opening: [], lean: null }, round = data && data.round;
        if (!round || !round.start) return out;
        var first = !seen, known = seen = seen || {}, old = first || known[round.start] === -1;
        [data.prev, round].forEach(function (one) {
          if (!one || !one.start) return;
          var before = known[one.start], last = one !== round, fills = one.fills || [];
          if (first || before === -1) {
            // 头一份: 打开页面(打开提醒)以前就有的不算新的
            known[one.start] = one.primed ? top(one) : -1;
            if (one.primed && since) fills.forEach(function (fill) { if (one.start + fill.t >= since) out.fresh.push({ fill: fill, round: one, last: last }); });
            return;
          }
          if (last && before === undefined) { known[one.start] = one.primed ? top(one) : -1; return; }     // 上一轮从头到尾都没看过(电脑睡了一觉): 不翻它的旧账
          before = before || 0;
          fills.forEach(function (fill) {
            if (fill.seq > before) (!before && !last && fill.t < 0 ? out.opening : out.fresh).push({ fill: fill, round: one, last: last });
          });
          known[one.start] = Math.max(before, top(one));        // 看板重启后这一轮要重新拉, 那几秒里是空的: 看到哪里了照旧记着
        });
        var lean = calc.smartLean(round.positions, smartMin);
        if (round.primed && lean.side != null && leans[round.start] !== lean.side) {
          if (!old) out.lean = lean;
          leans[round.start] = lean.side;
        }
        current = round;
        Object.keys(known).map(Number).sort(function (a, b) { return b - a; }).slice(4).forEach(function (start) { delete known[start]; delete leans[start]; });
        return out;
      },
      closing: function (now, sec) {
        var left = current ? current.end - now : 0;
        if (!(left > 0 && left <= sec) || rung === current.start) return null;
        rung = current.start;
        return { round: current, left: left };
      },
      reset: function () { seen = null; leans = {}; }
    };
  };

  // ---------- 写成一句话 ----------
  function span(seconds) {
    var whole = Math.max(0, Math.round(seconds));
    if (whole < 90) return whole + ' 秒';
    if (whole < 3600) return Math.floor(whole / 60) + ' 分' + (whole % 60 ? ' ' + whole % 60 + ' 秒' : '');
    return fmt.beforeOpen(seconds);
  }
  // 一笔成交是什么时候的: 几点几分几秒, 离收盘(开盘)多远。收盘前最后几秒的要换轮以后才拉得到, 不写清楚会以为是刚刚成交的
  calc.fillWhen = function (fill, round, last, offset, now) {
    var at = round.start + fill.t, left = round.end - at, which = last ? '上一轮' : '';
    var clock = fmt.monthDay(at, offset) === fmt.monthDay(now, offset) ? fmt.clockSeconds(at, offset) : fmt.dateTimeSeconds(at, offset);
    return clock + ', ' + which + (fill.t < 0 ? '开盘前 ' + fmt.beforeOpen(-fill.t) : left < 0 ? '收盘后 ' + span(-left) : last ? '收盘前 ' + span(left) : '离收盘 ' + span(left));
  };
  function who(address) { return PB.nameOf(address) || fmt.short(address); }
  function priceText(price) { return fmt.price(price, 3).replace(/0$/, ''); }        // 0.550 → 0.55, 0.985 照写
  function fillText(row, offset, now) {
    return who(row.address) + ' ' + (row.maker ? '挂单' : '吃单') + (row.buy ? '买入' : '卖出') + ' ' + (row.side === 0 ? 'Up' : 'Down') + ' ' +
      fmt.usd(row.shares, 0) + ' 份 @' + priceText(row.price) + '(' + fmt.usd(row.usd) + ' USDT) · ' + calc.fillWhen(row, row.round, row.last, offset, now);
  }
  function tradeKey(item) { return item.round.start + '|' + (item.fill.event == null ? 's' + item.fill.seq : item.fill.event); }
  // 同一笔成交里同一个地址、同一个方向的几腿合成一条; 按成交先后排(先哪一轮, 再第几笔)
  function joinLegs(items) {
    var rows = [], index = {};
    items.forEach(function (item) {
      var fill = item.fill, key = [tradeKey(item), fill.address, fill.side, fill.buy].join('|'), row = index[key];
      if (!row) { rows.push(index[key] = Object.assign({}, fill, { round: item.round, last: item.last, trade: tradeKey(item) })); return; }
      row.shares += fill.shares;
      row.usd += fill.usd;
      row.seq = Math.max(row.seq, fill.seq);
      if (row.shares > 0) row.price = row.usd / row.shares;
    });
    return rows.sort(function (a, b) { return a.round.start - b.round.start || a.seq - b.seq; });
  }
  // 观察的地址这一轮开盘前就有的成交, 合成一句: 一轮一轮地挂单等成交的地址, 每次换轮都有一堆, 一笔一条会把屏幕占满
  var OPENING_SHOWN = 3;
  function openingText(rows, offset, now) {
    var people = [], index = {};
    rows.forEach(function (row) {
      var key = row.address.toLowerCase(), one = index[key];
      if (!one) people.push(one = index[key] = { address: row.address, total: 0, sums: {} });
      var what = (row.buy ? '买 ' : '卖 ') + (row.side === 0 ? 'Up' : 'Down');
      one.sums[what] = (one.sums[what] || 0) + row.usd;
      one.total += row.usd;
    });
    people.sort(function (a, b) { return b.total - a.total; });
    var latest = rows.reduce(function (best, row) { return row.t > best.t ? row : best; });
    return '这一轮开盘前就成交了 ' + rows.length + ' 笔(USDT): ' + people.slice(0, OPENING_SHOWN).map(function (one) {
      return who(one.address) + ' ' + Object.keys(one.sums).map(function (what) { return what + ' ' + fmt.usd(one.sums[what], 0); }).join('、');
    }).join('; ') + (people.length > OPENING_SHOWN ? '; 另外 ' + (people.length - OPENING_SHOWN) + ' 个地址' : '') +
      '。最后一笔 ' + calc.fillWhen(latest, latest.round, false, offset, now);
  }
  // 这一份数据里要提醒的, 一种一组, 要紧的在前: { kind, title, lines(提示里写的几行, 新的在下面), rows(每一条都写一句, 记到"最近的提醒"里, 新的在下面), count }。
  // found: calc.alertFeed 的 read 给的; now: 现在(秒); offset: 时区
  var LINES = 3, JUST_NOW = 60;
  calc.alertGroups = function (found, rules, offset, now) {
    var groups = [], told = {};
    function least(name) { return function (row) { return row.usd >= rules[name] * PB.MICRO; }; }
    function listed(kind, title, texts, extra) {
      var more = texts.length - LINES;
      groups.push({
        kind: kind, title: title, count: texts.length, rows: (extra ? [extra] : []).concat(texts),
        lines: (extra ? [extra] : []).concat(more > 0 ? ['另外还有 ' + more + ' 笔更早的, 到"实时监控"看全部'] : [], texts.slice(-LINES))
      });
    }
    if (rules.watch) {
      var mine = function (item) { return item.fill.group === 'watch'; };
      var fresh = joinLegs(found.fresh.filter(mine)).filter(least('watchMin')), opening = joinLegs(found.opening.filter(mine)).filter(least('watchMin'));
      fresh.concat(opening).forEach(function (row) { told[row.trade] = true; });
      if (fresh.length || opening.length) {
        listed('watch', fresh.length ? '观察的地址成交了' + (fresh.length > 1 ? ' ' + fresh.length + ' 笔' : '') : '观察的地址开盘前就成交了',
          fresh.map(function (row) { return fillText(row, offset, now); }), opening.length ? openingText(opening, offset, now) : null);
      }
    }
    if (rules.big) {
      // 一笔成交有几腿(吃单的、挂单的都够大): 只写吃单的那一腿, 没有就写最大的那一腿; 刚才按"观察的地址"说过的不再说一遍。
      // 刚换到这一轮时, 它开盘前的大单只说最近一分钟里的(早的可能是几个小时以前的)
      var trades = {};
      joinLegs(found.fresh.concat(found.opening.filter(function (item) { return now - item.round.start - item.fill.t <= JUST_NOW; })))
        .filter(least('bigMin')).forEach(function (row) {
          var best = trades[row.trade];
          if (told[row.trade] || (best && (!best.maker || (row.maker && row.usd <= best.usd)))) return;
          trades[row.trade] = row;
        });
      var bigs = Object.keys(trades).map(function (key) { return trades[key]; }).sort(function (a, b) { return a.round.start - b.round.start || a.seq - b.seq; });
      if (bigs.length) listed('big', '大单成交' + (bigs.length > 1 ? ' ' + bigs.length + ' 笔' : ''), bigs.map(function (row) { return fillText(row, offset, now); }));
    }
    if (rules.smart && found.lean) {
      listed('smart', '聪明钱方向一致', ['都在看 ' + (found.lean.side === 0 ? 'Up' : 'Down') + ': ' + found.lean.up + ' 个偏 Up, ' + found.lean.down + ' 个偏 Down']);
    }
    return groups;
  };

  // ---------- 声音 ----------
  var TONES = { watch: [659.3, 880], big: [523.3, 784], smart: [587.3, 880, 1174.7], close: [659.3, 523.3], lost: [523.3, 392, 311.1] };
  var audio = null, playedAt = 0, quiet = null;
  // 叫醒发声的部件再干活(then), 用完两秒让它歇着(一直开着会占着声卡, 有的电脑就不会自动睡眠了)
  function speak(then) {
    var Context = window.AudioContext || window.webkitAudioContext, asked = Date.now();
    if (!Context) return;
    try {
      audio = audio || new Context();
      clearTimeout(quiet);
      quiet = setTimeout(function () { if (audio.state === 'running') audio.suspend(); }, 2000);
      // 浏览器不让出声时(还没在页面上点过)会一直等到点了才放行: 过了一会儿的就不补响了
      if (audio.state === 'running') then();
      else audio.resume().then(function () { if (Date.now() - asked < 1500) then(); }, function () { /* 不让出声 */ });
    } catch (error) { /* 没有音频设备就不出声 */ }
  }
  function play(kind) {
    if (Date.now() - playedAt < 1200) return;
    playedAt = Date.now();
    speak(function () {
      TONES[kind].forEach(function (pitch, index) {
        var tone = audio.createOscillator(), volume = audio.createGain(), at = audio.currentTime + 0.02 + index * 0.11;
        tone.type = kind === 'close' || kind === 'lost' ? 'triangle' : 'sine';
        tone.frequency.setValueAtTime(pitch, at);
        volume.gain.setValueAtTime(0.0001, at);
        volume.gain.exponentialRampToValueAtTime(0.12, at + 0.015);
        volume.gain.exponentialRampToValueAtTime(0.0001, at + 0.22);
        tone.connect(volume);
        volume.connect(audio.destination);
        tone.start(at);
        tone.stop(at + 0.24);
      });
    });
  }
  // 浏览器要人在页面上点过(按过键)才让出声: 第一次点的时候就准备好, 免得真来提醒时是哑的
  var unlocked = false;
  function unlock() {
    if (unlocked || !rules.sound || !calc.alertCount(rules)) return;
    unlocked = true;
    speak(function () { /* 只是准备好 */ });
  }

  // ---------- 系统通知 ----------
  // 没在看这个窗口: 切到别的标签页、最小化, 或者窗口还看得见但焦点在别的窗口上(双屏时常见 —— 以前这时候不发)
  PB.away = function () { return document.hidden || (!!document.hasFocus && !document.hasFocus()); };
  PB.canNotify = function () { return !!window.Notification && Notification.permission === 'granted'; };
  // 问要不要允许通知(要在点击里调用)。返回 Promise, 给问完以后的状态
  PB.askNotify = function () {
    if (!window.Notification) return Promise.resolve('unsupported');
    if (Notification.permission !== 'default') return Promise.resolve(Notification.permission);
    return new Promise(function (done) {
      function finish() { done(Notification.permission); }
      try {
        var asked = Notification.requestPermission(finish);      // 旧的 Safari 只认回调
        if (asked && asked.then) asked.then(finish, finish);
      } catch (error) { finish(); }
    });
  };
  // 安卓的浏览器不让网页自己发通知, 要经过一个后台小程序(js/sw.js, 它只管通知, 不缓存也不拦任何请求)
  var helper = null;
  function helperReady() {
    if (!navigator.serviceWorker) return Promise.reject(new Error('不支持'));
    helper = helper || navigator.serviceWorker.register('js/sw.js').then(function (registration) {
      var worker = registration.installing || registration.waiting;
      if (registration.active || !worker) return registration;
      return new Promise(function (done, fail) {
        worker.addEventListener('statechange', function () {
          if (worker.state === 'activated') done(registration);
          else if (worker.state === 'redundant') fail(new Error('没装上'));
        });
      });
    });
    helper.catch(function () { helper = null; });
    return helper;
  }
  // 发一条系统通知: 允许了、又没在看这个窗口时才发。tag 一样的只留最新的一条(照样再响一次)
  PB.notify = function (title, body, tag) {
    if (!PB.canNotify() || !PB.away()) return;
    var options = { body: body, tag: tag, renotify: true };
    try {
      var note = new Notification(title, options);
      note.onclick = function () { window.focus(); note.close(); };
    } catch (error) {
      helperReady().then(function (registration) { return registration.showNotification(title, options); }).catch(function () { /* 发不出去就只在页面里提示 */ });
    }
  };

  // ---------- 提醒出来 ----------
  var rules = calc.alertRules(PB.store.get('alerts', null), !!PB.store.get('settings', {}).alerts, PB.store.get('live-alerts', null));
  var feed = calc.alertFeed(), log = [], LOG_KEEP = 40;
  function several() { return ((PB.meta && PB.meta.markets) || []).length > 1; }
  function tagged(title) { return (several() ? '[' + PB.marketLabel() + '] ' : '') + title; }
  function announce(group, start) {
    var clock = fmt.clockSeconds(PB.now(), PB.meta.utcOffset || 0);
    log = (group.rows || group.lines).map(function (text) { return { at: clock, kind: group.kind, text: text }; }).reverse().concat(log).slice(0, LOG_KEEP);
    PB.toast([h('strong', { class: 'toast-title' }, tagged(group.title)), group.lines.map(function (line) { return h('div', { class: 'toast-line' }, line); })],
      group.kind === 'lost' ? 'bad' : '', 7000 + 1500 * group.lines.length);
    // 一轮里同一种只留一条通知(来了新的就换成新的, 照样再响), 不一条条堆在通知栏里
    if (rules.notify) PB.notify(tagged(group.title), group.lines.join('\n'), 'predict-' + group.kind + '-' + ((PB.meta && PB.meta.series) || '') + '-' + start);
    PB.emit('alerted', group);
  }
  // 断了一分钟以上收不到新成交: 靠提醒的人要知道"没响"不等于"没成交"
  var LOST_AFTER = 60000, readAt = 0, heardAt = 0, beatAt = 0, lost = null, why = '', openedAt = Date.now();
  function lasting(since) { return calc.lasting((Date.now() - since) / 1000); }
  PB.alerts = {
    rules: function () { return rules; },
    on: function () { return calc.alertCount(rules) > 0; },
    log: function () { return log; },
    // 实时数据来了一份(没要到是 null)
    read: function (data) {
      var round = data && data.round, on = PB.alerts.on(), found = feed.read(data, rules.smartMin, PB.now() - (Date.now() - openedAt) / 1000);
      why = !data ? '连不上看板' : data.error || '';
      if (data) readAt = Date.now();
      if (!on) return;
      // 这一份是新鲜的: 看板那边没出错, 刚去接口取过成交(休市的市场取回来是空的, 也算取过)
      if (round && !data.error && data.now - (round.polledAt || 0) < 30) {
        if (lost) {
          announce({ kind: 'back', title: '提醒恢复了',
            lines: ['断了 ' + lasting(lost) + (Date.now() - lost > (data.interval || 300) * 1000 ? '。中间那几轮的成交没有补报, 到"轮次复盘"里看' : ', 这一轮里漏掉的马上补报')] }, 'feed');
        }
        lost = null;
        heardAt = Date.now();
      }
      var groups = calc.alertGroups(found, rules, PB.meta.utcOffset || 0, PB.now());
      groups.forEach(function (group) { announce(group, round.start); });
      if (groups.length && rules.sound) play(groups[0].kind);      // 一次只响一声, 按最要紧的那种
    },
    // 每秒一次(页面在后台时也是): 收盘倒计时, 是不是收不到数据了
    beat: function () {
      var at = Date.now(), slept = beatAt && at - beatAt > 30000;      // 隔了半分钟以上才跑: 电脑睡了一觉, 不算断线
      beatAt = at;
      if (!PB.alerts.on() || !PB.meta.online) { heardAt = 0; lost = null; return; }
      if (!heardAt || (slept && !lost)) heardAt = at;
      var closing = rules.close ? feed.closing(PB.now(), rules.closeSec) : null;
      if (closing) {
        announce({ kind: 'close', title: '快收盘了', lines: ['离收盘还有 ' + span(closing.left) + '(' + fmt.clockSeconds(closing.round.end, PB.meta.utcOffset || 0) + ' 收盘)'] }, closing.round.start);
        if (rules.sound) play('close');
      }
      if (!lost && at - heardAt > LOST_AFTER) {
        lost = heardAt;
        announce({ kind: 'lost', title: '提醒暂时收不到了', lines: ['已经 ' + lasting(heardAt) + '没有新的成交数据' + (why ? '(' + why + ')' : '') + ', 这段时间不响不等于没有成交'] }, 'feed');
        if (rules.sound) play('lost');
      }
    },
    // 改规则: 只存改了的那几项(开着几个标签页时, 别的标签页刚改的别的规则不会被盖回去)
    set: function (patch) {
      use(PB.store.patch('alerts', Object.assign(PB.store.get('alerts', null) ? {} : Object.assign({}, rules), patch)));
    },
    // 重新读存着的规则(别的标签页改了)
    reload: function () { use(PB.store.get('alerts', null)); }
  };
  function use(saved) {
    var before = PB.alerts.on();
    rules = calc.alertRules(saved);
    if (!before && PB.alerts.on()) {
      // 刚打开: 之前的成交不算新的。实时数据没有一直在看着的话(比如在排行榜页上), 马上去要一份, 从那一份起算
      if (Date.now() - readAt > 10000) { feed.reset(); openedAt = Date.now(); }
      heardAt = Date.now();
      lost = null;
      if (PB.pollLiveNow) PB.pollLiveNow();
    }
    PB.emit('settings');
  }
  if (window.addEventListener && window.document) {
    ['pointerdown', 'keydown'].forEach(function (name) { window.addEventListener(name, unlock, { capture: true, passive: true }); });
  }

  // ---------- 设置面板 ----------
  // 只盯正在看的市场; 写明要开着页面 —— 手机一锁屏浏览器就停了, 那种时候靠不住
  function scopeText() {
    return '只盯正在看的市场(' + PB.marketLabel() + ')。这个页面要开着, 切到别的窗口、别的标签页也照样提醒; 手机锁屏以后浏览器会停, 就收不到了。';
  }
  // 门槛、开关、声音、通知和最近的提醒都在这一块里。实时监控页头的按钮、"设置"里的"更多提醒"打开的是同一块
  PB.alertPanel = function () {
    var box = h('div', { class: 'alert-panel' }), offs = [];
    function check(name, label, title) {
      var input = h('input', { type: 'checkbox' });
      input.checked = !!rules[name];
      input.addEventListener('change', function () {
        var patch = {};
        patch[name] = input.checked;
        PB.alerts.set(patch);
        // 开了提醒就顺便问要不要允许系统通知(要在点击里问); 不允许也照样在页面里提示、出声
        if (input.checked && rules.notify && window.Notification && Notification.permission === 'default') PB.askNotify().then(drawNotify);
        if (input.checked && rules.sound) unlock();
      });
      offs.push(PB.on('settings', function () { input.checked = !!rules[name]; }));
      return h('label', { class: 'check', title: title }, input, label);
    }
    function number(name, before, unit) {
      var limit = calc.alertLimits()[name];
      var input = h('input', { class: 'input num alert-number', type: 'number', min: limit[0], max: limit[1], step: 1, value: rules[name], 'aria-label': before + '(' + unit + ')' });
      input.addEventListener('change', function () {
        var patch = {};
        patch[name] = calc.alertNumber(name, input.value);
        PB.alerts.set(patch);
        input.value = rules[name];
      });
      offs.push(PB.on('settings', function () { if (document.activeElement !== input) input.value = rules[name]; }));
      return h('span', { class: 'alert-limit' }, before, input, unit);
    }
    function rule(name, label, title, limit, note) {
      return h('div', { class: 'alert-rule' }, h('div', { class: 'alert-line' }, check(name, label, title), limit), note ? h('p', { class: 'note' }, note) : null);
    }
    var watched = PB.watch.items.length;
    box.appendChild(h('p', { class: 'note' }, scopeText()));
    box.appendChild(rule('watch', '观察的地址成交', '观察列表里的地址在这一轮有成交就提醒, 包括收盘前最后几秒的(要过十来秒才拉得到, 提醒里写着是几点几分成交的)',
      number('watchMin', '单笔 ≥', 'USDT'), watched || PB.watch.pending ? '0 是每一笔都提醒。' + (watched ? '现在观察着 ' + fmt.int(watched) + ' 个地址。' : '') : '观察列表还是空的: 先到排行榜点地址前面的 ☆ 收藏几个。'));
    box.appendChild(rule('big', '大单成交', '不管是谁的, 单笔达到这么多就提醒。一笔成交只提醒一次', number('bigMin', '单笔 ≥', 'USDT'),
      '最低 ' + fmt.int(calc.alertLimits().bigMin[0]) + ': 更小的成交看板不单独列出来。'));
    box.appendChild(rule('smart', '聪明钱方向一致', '昨天和今天最赚钱的那些地址(你加了星的也算), 这一轮的净持仓多数偏同一边(是另一边的两倍以上), 一轮里变成一致时提醒一次', number('smartMin', '至少', '个')));
    box.appendChild(rule('close', '快收盘了', '每一轮只剩这么多秒时提醒一次', number('closeSec', '还剩', '秒')));

    var hear = h('button', { class: 'btn small', type: 'button' }, '试听');
    hear.addEventListener('click', function () { playedAt = 0; play('watch'); });
    var notifyBox = h('div', { class: 'alert-line' });
    // 系统通知: 不支持、被禁止、还没问过各写各的
    function drawNotify() {
      PB.clear(notifyBox);
      var state = window.Notification ? Notification.permission : 'unsupported', side = null;
      if (state === 'default') {
        side = h('button', { class: 'btn small', type: 'button' }, '允许通知');
        side.addEventListener('click', function () { PB.askNotify().then(drawNotify); });
      } else if (state !== 'granted') side = h('span', { class: 'note' }, state === 'denied' ? '被浏览器禁止了, 到网站设置里打开' : '这个浏览器不支持');
      notifyBox.appendChild(check('notify', '没在看这个窗口时发系统通知', '切到别的标签页、别的窗口, 或者焦点在另一块屏幕上时'));
      if (side) notifyBox.appendChild(side);
    }
    drawNotify();
    box.appendChild(h('div', { class: 'alert-how' }, h('div', { class: 'alert-line' }, check('sound', '出声', '浏览器要先在页面上点一下才让出声'), hear), notifyBox));

    var list = h('div', { class: 'alert-log' }), wipe = h('button', { class: 'link', type: 'button' }, '清空');
    function drawLog() {
      PB.clear(list);
      wipe.classList.toggle('hidden', !log.length);
      if (!log.length) { list.appendChild(h('p', { class: 'note' }, '打开页面以后还没有提醒过。')); return; }
      log.forEach(function (item) { list.appendChild(h('div', { class: 'alert-log-row' }, h('span', { class: 'num muted' }, item.at), h('span', null, item.text))); });
    }
    wipe.addEventListener('click', function () { log = []; drawLog(); });
    drawLog();
    box.appendChild(h('div', { class: 'alert-line alert-log-head' }, h('b', null, '最近的提醒'), wipe));
    box.appendChild(list);
    // 面板收起来以后(不在页面上了)把挂着的几个监听摘掉
    offs.push(PB.on('alerted', function () { if (!box.isConnected) { drop(); return; } drawLog(); }));
    function drop() { offs.splice(0).forEach(function (off) { off(); }); }
    offs.push(PB.on('overlay', function () { setTimeout(function () { if (!box.isConnected) drop(); }, 0); }));
    return box;
  };
  // 实时监控页头的按钮: 写着开没开、开了几项
  PB.alertButton = function () {
    var button = h('button', { class: 'btn small alert-button', type: 'button', title: '观察的地址成交、大单、聪明钱方向一致、快收盘时提醒我' });
    function draw() {
      var count = calc.alertCount(rules);
      button.classList.toggle('active', count > 0);
      PB.clear(button);
      if (count) button.appendChild(h('span', { class: 'alert-dot', 'aria-hidden': 'true' }));
      button.appendChild(document.createTextNode(count ? '提醒 · 开着 ' + count + ' 项 ▾' : '提醒: 没开 ▾'));
    }
    draw();
    var off = PB.on('settings', function () { if (button.isConnected) draw(); else off(); });
    return PB.ui.popover(button, function (panel) {
      panel.classList.add('alert-pop');
      panel.appendChild(PB.alertPanel());
    });
  };
  // "设置"里的一行: 最常用的那个开关, 和打开全部提醒的按钮
  PB.alertSetting = function (close) {
    var input = h('input', { type: 'checkbox' }), more = h('button', { class: 'btn small', type: 'button', title: '大单、聪明钱方向一致、快收盘, 门槛, 声音, 系统通知, 最近的提醒' }, '更多提醒…');
    input.checked = rules.watch;
    input.addEventListener('change', function () {
      PB.alerts.set({ watch: input.checked });
      if (input.checked && rules.notify) PB.askNotify();
      PB.toast(input.checked ? '已开启: 观察列表里的地址在 ' + PB.marketLabel() + ' 成交时会提醒' : '已关闭观察地址的成交提醒');
    });
    more.addEventListener('click', function () { close(); PB.openAlerts(); });
    return h('div', null, h('label', { title: scopeText() }, input, '观察的地址成交时提醒我(只盯正在看的市场)'), h('div', { class: 'row' }, more));
  };
  PB.openAlerts = function () {
    var close = h('button', { class: 'btn', type: 'button' }, '关闭');
    close.addEventListener('click', function () { PB.ui.closeModal(); });
    PB.ui.modal('成交提醒', PB.alertPanel(), [close]);
  };
})();
