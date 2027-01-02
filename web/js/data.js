// 数据层: 从看板服务(或快照文件里嵌的数据)取数, 并把多天的数据合并、算出各种指标。
(function () {
  'use strict';
  var PB = window.PB;

  // 看板服务说"需要登录"(登录过期了, 或者在别的标签页里退出了登录): 刷新页面 —— 没登录时服务给出来的就是登录页,
  // 登录后回到现在看的这一页。一个页面只刷新一次; 十秒内刚刷新过也不再刷新, 免得万一哪里不对时刷个没完。
  var leaving = false;
  PB.loggedOut = function () {
    if (leaving) return true;
    var now = Date.now(), last = 0;
    try { last = +window.sessionStorage.getItem('predict-board.relogin') || 0; } catch (error) { last = 0; }
    if (now - last < 10000) return false;
    try { window.sessionStorage.setItem('predict-board.relogin', String(now)); } catch (error) { /* 记不下来就算了 */ }
    leaving = true;
    window.location.reload();
    return true;
  };
  function needLogin(response) {
    if (response.status !== 401) return;
    throw new Error(PB.loggedOut() ? '登录已经失效, 正在回到登录页…' : '登录已经失效, 请刷新页面重新登录');
  }

  // ---------- 和看板还连不连得上 ----------
  // 每个请求出发、得到回答、没连上都记一笔, 看现在算不算断线了(时间都是毫秒):
  //   没连上以后再试一次还是没连上(隔了一秒半以上: 网络抖一下马上就好的不算); 或者没连上以后三秒里也没有哪个请求得到回答;
  //   或者定时问的那几个(quick)等了四秒半还没有回音。
  // 断了以后要等到有一个请求得到回答, 才算又连上。
  // 浏览器对同一个地址常常最多同时连六条: 一下子发得比这多(几十天的数据头一次打开), 后面的在排队, 多等 QUEUED 再说没有回应
  var SILENT = 4500, TWICE = 1500, ALONE = 3000, LANES = 6, QUEUED = 12000;
  PB.netWatch = function (started) {
    var heard = started, fails = 0, failedAt = 0, why = '', down = false, flying = [];
    function land(ticket) { flying = flying.filter(function (one) { return one !== ticket; }); }
    function drop(ticket) { ticket.late = true; if (ticket.stop) ticket.stop(); }
    function queue() { return flying.length > LANES ? QUEUED : 0; }
    return {
      // limit: 最多等多久; quick: 定时问的、看板马上就该有回答的; stop: 怎么掐掉它
      begin: function (now, limit, quick, stop) {
        var ticket = { at: now, limit: limit, quick: quick, stop: stop, late: false };
        flying.push(ticket);
        return ticket;
      },
      done: function (ticket, now) { land(ticket); heard = Math.max(heard, now); fails = 0; down = false; },
      fail: function (ticket, now, reason) {
        land(ticket);
        // 它出发以后别的请求得到过回答: 是这一个的事, 不是断线。本来就要算很久的(不是 quick)等超时了也不算
        if (ticket.at < heard || (ticket.late && !ticket.quick)) return;
        why = reason;
        if (!fails) { fails = 1; failedAt = now; }
        else if (ticket.at >= failedAt) fails++;        // 头一次没连上以后才出发的也没连上(一起在路上、一起断的只算一次)
      },
      // 掐掉等太久的: 连接断在半路时它会一直干等, 那一块就再也不更新了
      sweep: function (now) {
        var more = queue();
        flying.forEach(function (ticket) { if (!ticket.late && now - ticket.at >= ticket.limit + (ticket.quick ? more : 0)) drop(ticket); });
      },
      // 人点了"马上重试": 正等着的那几个 quick 不等了
      hurry: function () { flying.forEach(function (ticket) { if (!ticket.late && ticket.quick) drop(ticket); }); },
      // 刚才有没连上的、还没有哪个请求又连上: 该马上再试一次
      shaky: function () { return fails > 0 || down; },
      // 连着: null; 断了: { since: 上一次得到回答的时候, why: 怎么断的 }
      look: function (now) {
        var patience = SILENT + queue();
        var silent = flying.some(function (ticket) { return ticket.quick && now - Math.max(ticket.at, heard) >= patience; });
        if (fails && now - failedAt >= (fails > 1 ? TWICE : ALONE)) down = true;
        else if (silent && !down) { down = true; why = '看板没有回应'; }
        return down ? { since: heard, why: why } : null;
      }
    };
  };
  var net = PB.net = PB.netWatch(Date.now());
  // 每个请求最多等多久(毫秒)。QUICK: 数据状态、订单簿, 看板都是现成的, 等久了就是连不上。别的可能要算好一阵子
  // (几十天的合计、钱包研究), 给足时间; 实时数据、平局在刚过零点、看板刚启动时也要先算一会儿, 不拿它们判断断没断线
  var QUICK = { '/api/status': 8000, '/api/book': 6000 }, LIMIT = { '/api/live': 15000, '/api/ties': 30000, '/api/anomalybadges': 30000 }, PATIENT = 300000;

  // ---------- 数据来源 ----------
  function httpSource() {
    // 看的不是第一个市场时, 每个请求都说是哪个市场(series=系列名; 和市场无关的接口不看它)
    function withMarket(path) {
      if (!PB.market || path.indexOf('/api/') !== 0 || /[?&]series=/.test(path)) return path;     // 指明了哪个市场的不改
      return path + (path.indexOf('?') >= 0 ? '&' : '?') + 'series=' + encodeURIComponent(PB.market);
    }
    function partOf(options) {
      if (!options) return '';
      if (options.since) return '&since=' + encodeURIComponent(options.since);
      return (options.top ? '&top=' + options.top : '') + (options.top && options.address ? '&address=' + options.address : '');
    }
    // 汇总页不要整份时: { top, sort, dir, least, interval, group } 先只要前几名和全体的合计(回答里带 brief);
    // { since } 手上已经有整份了, 只要从那一份(它的 version)以后变了的, 说不清变了什么时照样给整份。没给的都不写
    function overallPart(part) {
      return ['since', 'top', 'sort', 'dir', 'least', 'interval', 'group'].map(function (name) {
        return part && part[name] ? '&' + name + '=' + encodeURIComponent(part[name]) : '';
      }).join('');
    }
    // 近 24 小时(range.rollingWindow): 只算这一段时间里开始的轮次, [first, end)。看整几天的没有这一段
    function windowOf(win) { return win && win.first > 0 && win.end > win.first ? '&from=' + win.first + '&to=' + win.end : ''; }
    function request(path, options) {
      var name = path.split('?')[0], quick = QUICK[name], stopper = window.AbortController ? new AbortController() : null;
      var ticket = net.begin(Date.now(), quick || LIMIT[name] || PATIENT, !!quick, stopper && function () { stopper.abort(); });
      // 没连上(不是看板报的错): 记一笔, 错误上也标明(cut)
      function lost(reason, message) {
        net.fail(ticket, Date.now(), ticket.late ? '看板没有回应' : reason);
        var error = new Error(ticket.late ? '看板一直没有回应, 先不等了' : message);
        error.cut = true;
        return error;
      }
      return fetch(withMarket(path), stopper ? Object.assign({}, options, { signal: stopper.signal }) : options).then(function (response) {
        if (response.status === 401) net.done(ticket, Date.now());
        needLogin(response);
        var garbled = false;
        return response.json().catch(function () { garbled = true; return null; }).then(function (data) {
          if (ticket.late) throw lost();
          if (!response.ok) {
            // 看板自己报的错都带着一句 error; 不带的是前面的代理给的(看板没起来、正在重启部署)
            var own = data && typeof data.error === 'string', error;
            if (own) { net.done(ticket, Date.now()); error = new Error(data.error); }
            else error = lost('看板没起来, 可能正在重启: ' + response.status, '请求失败(' + response.status + ')');
            error.status = response.status;     // 调用的地方有的要看状态码和回答的内容(比如观察列表的 409)
            error.data = data;
            throw error;
          }
          // 说是成功, 内容却读不出来(连接断在半路, 或者被中间的什么换成了别的页面): 不能当成"没有数据"。
          // 保存东西的(POST)不在这里报错: 不知道存上没有, 由保存的地方自己处理(见 PB.watch.flush)
          if (garbled) {
            var broken = lost('看板的回答读不出来', '看板的回答读不出来, 可能只收到了一半');
            if (!options || options.method !== 'POST') throw broken;
            return null;
          }
          net.done(ticket, Date.now());
          return data;
        });
      }, function () { throw lost('连不上看板', '连不上看板服务, 它还在运行吗?'); });
    }
    function post(path, body) {
      return request(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    }
    return {
      meta: function () { return request('/api/meta'); },
      status: function () { return request('/api/status'); },
      // options: { since: 手上那一份的签名 } 只要从那以后变了的(回答里带 since; 看板说不准变了哪些时照旧给整份, 就没有);
      // { top, address } 先只要前几名、全体的合计和这个地址自己的一行(回答里带 brief)
      day: function (date, options) { return request('/api/day?date=' + date + partOf(options)); },
      addresses: function (date, list) {
        return request('/api/address?date=' + date + '&address=' + list.join(',')).then(function (data) { return data.addresses; });
      },
      round: function (start) { return request('/api/round?start=' + start); },
      // 每天全体地址的合计(平台每天净收的手续费): 到 end 为止 days 天, 从早到晚; 看板还没算完的日子带着 pending
      totals: function (end, days) { return request('/api/totals?end=' + end + '&days=' + days); },
      // 全部市场合起来(汇总页): 到 end 为止 days 天每个地址的盈亏、玩过哪几个市场; 给了 address 只要这一个地址(和它排第几),
      // 给的是一个列表(最多 60 个)就只要这几个地址的。
      // 看板还没算完的市场带着 pending(过一会儿再要)。给了 hours 就不看 end 和 days, 算滚动近几个小时(每个市场和它自己的近 24H 榜是同一批轮次)
      // part: 不要整份, 见 overallPart(汇总页从 data.overallTop、data.overallWhole 来)
      overall: function (end, days, address, hours, part) {
        return request('/api/overall?' + (hours ? 'hours=' + hours : 'end=' + end + '&days=' + days) + (address ? '&address=' + encodeURIComponent(address) : '') + overallPart(part));
      },
      // 策略页: 到 end 为止 days 天里每一天各轮的概况(结果、BTC 起止价、成交额、价格走势), 从早到晚; 还没算完的日子带着 pending
      // hours: 滚动近几个小时的(不分天, 算哪几轮和近 24H 排行榜一样), 给了就不看 end / days; 下面的 ties、correlate 也是
      rounds: function (end, days, hours) { return request('/api/rounds?' + (hours ? 'hours=' + hours : 'end=' + end + '&days=' + days)); },
      // 到 end(不给就是今天)为止 days 天里出现过的全部地址, 同一个地址只算一次, 带着 API 用户标记(导出、拿去查用)
      // series: 要哪个市场的(不给就是现在看的这个)
      allAddresses: function (end, days, series) {
        return request('/api/addresses?days=' + days + (end ? '&end=' + end : '') + (series ? '&series=' + encodeURIComponent(series) : ''));
      },
      // 按日/区间 Top N 批量提取与导出(支持单市场、按标的、按大类或全部市场)
      dailyTop: function (params) {
        var qs = Object.keys(params || {}).filter(function (k) { return params[k] != null && params[k] !== ''; })
          .map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
        return request('/api/dailytop' + (qs ? '?' + qs : ''));
      },
      names: function () { return request('/api/names').then(function (data) { return data.names; }); },
      lookupNames: function (list) { return post('/api/names', { addresses: list }).then(function (data) { return data.names; }); },
      // 观察列表: { items, revision }。存的时候带上是在哪个版本上改的(base), 别的页面在这之间存过的话回答 409
      watchlist: function () { return request('/api/watchlist'); },
      saveWatchlist: function (items, base) { return post('/api/watchlist', base == null ? { items: items } : { items: items, base: base }); },
      // 备注名: { names: {小写地址: 名字} }。存的时候只发改了的那几个({地址: 名字}, 空的名字 = 不要了), 看板交回整份
      remarks: function () { return request('/api/remarks'); },
      saveRemarks: function (changes) { return post('/api/remarks', { set: changes }); },
      sync: function (date, series) {
        return post('/api/sync' + (series ? '?series=' + encodeURIComponent(series) : ''), { date: date }).then(function (data) { return data.job; });
      },
      live: function () { return request('/api/live'); },
      // 平局提醒: 看板管的各个市场到今天为止 days 天判了平局的轮次, 每天结算了几轮、平了几轮(和看的是哪个市场无关)
      ties: function (days, hours) { return request('/api/ties?' + (hours ? 'hours=' + hours : 'days=' + days)); },
      // Telegram: 查状态, 改平局提醒的开关/范围和每天小结的设置(digest), 发测试消息, 现在就发一条昨天的小结(凭据只留在看板服务端)
      telegram: function () { return request('/api/telegram'); },
      setTelegram: function (patch) { return post('/api/telegram', patch); },
      testTelegram: function () { return post('/api/telegram', { action: 'test' }); },
      sendDigest: function () { return post('/api/telegram', { action: 'digest' }); },
      // 联网自检: Predict 接口、Telegram、Etherscan Key(服务端 15 秒内再问给上次的结果)
      selfcheck: function () { return request('/api/selfcheck'); },
      // 全站异常盈利钱包检测: 排行榜、轻量徽章表、15 维深度策略分析、参数配置持久化、重点追踪
      anomalies: function (params) {
        var qs = Object.keys(params || {}).filter(function (k) { return params[k] != null && params[k] !== ''; })
          .map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
        return request('/api/anomalies' + (qs ? '?' + qs : ''));
      },
      anomalyBadges: function () { return request('/api/anomalybadges'); },
      anomalyProfile: function (address) { return request('/api/anomalyprofile?address=' + encodeURIComponent(address)); },
      anomalySettings: function () { return request('/api/anomalysettings'); },
      saveAnomalySettings: function (patch) { return post('/api/anomalysettings', patch); },
      updateAnomalyWatch: function (payload) { return post('/api/anomalywatch', payload); },
      testAnomalyAlert: function () { return post('/api/anomalywatch', { action: 'test' }); },
      // 钱包研究: 配置持久化(我的地址)与我的亏损对手反查/毒流检测
      researchConfig: function () { return request('/api/researchconfig'); },
      saveResearchConfig: function (payload) { return post('/api/researchconfig', payload); },
      predators: function (params) {
        var qs = Object.keys(params || {}).filter(function (k) { return params[k] != null && params[k] !== ''; })
          .map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
        return request('/api/predators' + (qs ? '?' + qs : ''));
      },
      smartMoney: function (params) {
        var qs = Object.keys(params || {}).filter(function (k) { return params[k] != null && params[k] !== ''; })
          .map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
        return request('/api/smartmoney' + (qs ? '?' + qs : ''));
      },
      postAlert: function (params) {
        var qs = Object.keys(params || {}).filter(function (k) { return params[k] != null && params[k] !== ''; })
          .map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
        return request('/api/postalert' + (qs ? '?' + qs : ''));
      },
      clusters: function (payload) { return post('/api/clusters', payload || {}); },
      suspicious: function (params) {
        var qs = Object.keys(params || {}).filter(function (k) { return params[k] != null && params[k] !== ''; })
          .map(function (k) { return encodeURIComponent(k) + '=' + encodeURIComponent(params[k]); }).join('&');
        return request('/api/suspicious' + (qs ? '?' + qs : ''));
      },
      saveResearchReview: function (payload) { return post('/api/researchreview', payload || {}); },
      // 实时监控里的对手方: 一个地址这一轮(round = 'prev': 上一轮)和每个对手的往来
      livePeers: function (address, round) { return request('/api/livepeers?address=' + address + '&round=' + (round === 'prev' ? 'prev' : 'now')); },
      book: function (next) { return request('/api/book' + (next ? '?round=next' : '')); },
      // 某个地址某一天的对手方; options.peer: 只看和这个对手逐轮的往来; options.brief: 没拉完就先不带明细;
      // options.levels: 'only' 只要按价位的账(不带对手明细); options.peek: 只看缓存里有的, 不去拉
      versus: function (date, address, options) {
        options = options || {};
        return request('/api/versus?date=' + date + '&address=' + address + (options.peer ? '&peer=' + options.peer : '') + (options.brief ? '&brief=1' : '') +
          (options.levels ? '&levels=' + options.levels : '') + (options.peek ? '&peek=1' : '') + windowOf(options.window));
      },
      // 某个地址在某一轮里的对手方(每个对手一行, 赢得多的在前); 第一次查要把这一轮它自己的成交拉下来, 没拉完时带着 pending
      versusRound: function (start, address) { return request('/api/versus?address=' + address + '&start=' + start); },
      flags: function () { return request('/api/flags'); },
      // 一个地址在 Predict 上的第一笔成交(接口不给注册日期, 拿它当"注册了多久"的近似); 看板服务没查过的当场去查, 要几秒
      account: function (address) { return request('/api/account?address=' + address); },
      // 一个地址的真实活跃天数(Predict 全平台近 days 天 + 当前市场本地已缓存全部天数), 不受顶部所选日期限制
      activity: function (address, days) { return request('/api/activity?address=' + address + '&days=' + (days || 30)); },
      // 滚动近 N 小时(不按自然日截断): 刚过零点也能看过去 24 小时的完整排行和轮次
      recent: function (hours, options) { return request('/api/recent?hours=' + (hours || 24) + partOf(options)); },
      // 同向同步下单地址(疑似关联/同路地址): 和目标地址在同一轮、同方向、15 秒内同步进场
      cohorts: function (address, end, days, win) {
        return request('/api/cohorts?address=' + encodeURIComponent(address) + '&end=' + end + '&days=' + days + windowOf(win));
      },
      // 双钱包集群与成交时间比对(A vs B, 纯本地缓存)
      pair: function (a, b, end, days, win) {
        return request('/api/pair?a=' + encodeURIComponent(a) + '&b=' + encodeURIComponent(b) + '&end=' + end + '&days=' + days + windowOf(win));
      },
      // 单轮疑似同集群钱包自动识别(本轮首尾时间贴近 + 近期参与场次重合度交叉验证)
      roundClusters: function (start, days, scope, gap) {
        var qs = '?start=' + start + '&days=' + (days || 3) + '&scope=' + encodeURIComponent(scope || 'win') + '&gap=' + (gap || 15);
        return request('/api/roundclusters' + qs);
      },
      // 同周期跨市场同向联动统计(如 BTC 5m vs ETH 5m)
      correlate: function (end, days, hours) { return request('/api/correlate?' + (hours ? 'hours=' + hours : 'end=' + end + '&days=' + days)); },
      // 基于已录制真实订单簿的 +0s / +2s / +5s / +10s 延迟跟单实测
      // fetch: 它卖过、两边都买过的轮次, 缺的逐笔成交去拉(一轮一次请求); 不然只看拉过的
      copycheck: function (address, end, days, budget, win, fetch) {
        return request('/api/copycheck?address=' + encodeURIComponent(address) + '&end=' + end + '&days=' + days + (budget ? '&budget=' + budget : '') +
          (fetch ? '&fetch=1' : '') + windowOf(win));
      },
      // 订单簿录制与策略分析: name 是 recorder / recorded / replay / calibration / backtest
      lab: function (name, params) {
        var query = Object.keys(params || {}).filter(function (key) { return params[key] != null && params[key] !== ''; })
          .map(function (key) { return key + '=' + encodeURIComponent(params[key]); }).join('&');
        return request('/api/' + name + (query ? '?' + query : ''));
      },
      lookupFlags: function (list) { return post('/api/flags', { addresses: list }); },
      saveFlags: function (results, source) { return post('/api/flags', { results: results, source: source }); },
      // 退出登录(设了访问密码才有): 让这个浏览器不再带着登录的 Cookie
      logout: function () { return post('/api/logout', {}); },
      // 离线快照: 到 end 为止的 days 天打成一个网页文件; withWatch: 带不带观察列表、备注名和备注。拿到的是文件内容
      snapshot: function (end, days, withWatch) {
        return fetch(withMarket('/api/snapshot?end=' + end + '&days=' + days + '&watchlist=' + (withWatch ? 1 : 0))).then(function (response) {
          needLogin(response);
          if (response.ok) return response.blob();
          return response.json().catch(function () { return null; }).then(function (data) {
            throw new Error((data && data.error) || '请求失败(' + response.status + ')');
          });
        }, function () { throw new Error('连不上看板服务, 它还在运行吗?'); });
      },
      // 在 predict.fun 页面上手动查"是不是 API 用户"用的那段代码(原文; 引导里把待查的地址填进去再给用户复制)
      checkScript: function () {
        return fetch('/tools/api-check.js', { cache: 'no-cache' }).then(function (response) {
          needLogin(response);
          if (!response.ok) throw new Error('取不到查询代码(' + response.status + ')');
          return response.text();
        }, function () { throw new Error('连不上看板服务, 它还在运行吗?'); });
      }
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
      // 每天的合计: 快照里没有看板可问, 用带进来的那几天自己加; 没带的日子标上 absent
      totals: function (end, count) {
        return attempt(function () {
          return {
            end: end, pending: 0, hourFields: PB.calc.HOUR_FIELDS,
            days: PB.dates.list(end, count).map(function (date) {
              return Object.prototype.hasOwnProperty.call(blob.days, date) ? PB.calc.dayTotals(getDay(date)) : { date: date, absent: true };
            })
          };
        });
      },
      // 各轮的概况: 用带进来的那几天自己挑; 没带的日子标上 absent
      rounds: function (end, count) {
        return attempt(function () {
          var fields = PB.calc.PATTERN_FIELDS;
          return {
            end: end, pending: 0, fields: fields,
            days: PB.dates.list(end, count).map(function (date) {
              if (!Object.prototype.hasOwnProperty.call(blob.days, date)) return { date: date, absent: true };
              var day = getDay(date), at = {};
              (day.roundFields || []).forEach(function (name, index) { at[name] = index; });
              return { date: date, utcOffset: day.utcOffset, interval: day.interval, slots: day.slots, settled: day.settled, complete: day.complete,
                rounds: (day.rounds || []).map(function (line) { return fields.map(function (name) { return at[name] == null ? null : line[at[name]]; }); }) };
            })
          };
        });
      },
      // 离线快照里按日/区间提取 Top N: 只针对快照携带的这一个市场与已嵌日期计算
      dailyTop: function (params) {
        return attempt(function () {
          params = params || {};
          var R = PB.R, mode = params.mode === 'range' ? 'range' : 'daily', metric = params.metric || 'pnl';
          var top = Math.max(1, Math.min(200, +(params.top || 10)));
          var onlyProfit = params.onlyProfit != null ? (params.onlyProfit === 1 || params.onlyProfit === '1' || params.onlyProfit === true)
            : (metric === 'pnl' || metric === 'loss');
          var minRounds = Math.max(0, +(params.minRounds || 0));
          var maxRounds = Math.max(0, +(params.maxRounds || 0));
          var minVol = Math.max(0, +(params.minVolume || 0)) * PB.MICRO;
          var apiF = params.api || 'all', roleF = params.role || 'all';
          var end = params.end || (blob.status && blob.status.today) || Object.keys(blob.days || {}).sort().pop() || '';
          var start = params.start || PB.dates.add(end, -(Math.max(1, +(params.days || 10)) - 1));
          if (!PB.dates.valid(start) || !PB.dates.valid(end) || start > end) throw new Error('日期范围无效');
          var dates = [], cur = start;
          while (cur <= end && dates.length < 60) { dates.push(cur); cur = PB.dates.add(cur, 1); }
          var flags = blob.flags || {}, names = blob.names || {};
          var rangeMap = Object.create(null), dayStats = [], emptyDays = [], incompleteDays = [], countedDays = 0;
          var dailyPicks = [], sumMeta = Object.create(null);
          function toAcc(row) {
            var ba = row[R.buy_a] || 0, sa = row[R.sell_a] || 0, bb = row[R.buy_b] || 0, sb = row[R.sell_b] || 0;
            var bsa = row[R.buy_shares_a] || 0, ssa = row[R.sell_shares_a] || 0, bsb = row[R.buy_shares_b] || 0, ssb = row[R.sell_shares_b] || 0;
            var minted = Math.max(ssa - bsa, ssb - bsb, 0);
            return {
              address: row[0], pnl: row[R.pnl] || 0, invested: ba + bb + minted, volume: ba + sa + bb + sb,
              rounds: row[R.rounds] || 0, wins: row[R.wins] || 0, losses: row[R.losses] || 0,
              fees: row[R.fees] || 0, rebates: row[R.rebates] || 0, fills: row[R.fills] || 0,
              makerVolume: row[R.maker_volume] || 0, dirRounds: row[R.dir_rounds] || 0, dirWins: row[R.dir_wins] || 0,
              last: row[R.last] || 0, activeDays: 1
            };
          }
          function pass(acc, key) {
            if (acc.rounds < minRounds || (maxRounds > 0 && acc.rounds > maxRounds) || acc.volume < minVol) return false;
            if (metric === 'pnl' && onlyProfit && acc.pnl <= 0) return false;
            if (metric === 'loss' && onlyProfit && acc.pnl >= 0) return false;
            if (metric === 'roi' && (acc.invested <= 0 || (onlyProfit && acc.pnl <= 0))) return false;
            if (metric === 'volume' && (acc.volume <= 0 || (onlyProfit && acc.pnl <= 0))) return false;
            if (metric === 'winRate' && (acc.rounds <= 0 || (onlyProfit && acc.pnl <= 0))) return false;
            var fl = Object.prototype.hasOwnProperty.call(flags, key) ? flags[key] : null;
            if (apiF === 'api' && fl !== 1) return false;
            if (apiF === 'human' && fl !== 0) return false;
            if (apiF === 'no_api' && fl === 1) return false;
            if (roleF === 'taker' && !(acc.volume > 0 && acc.makerVolume * 2 < acc.volume)) return false;
            if (roleF === 'maker' && !(acc.volume > 0 && acc.makerVolume * 2 >= acc.volume)) return false;
            if (roleF === 'pure' && !(acc.volume > 0 && acc.volume - acc.makerVolume <= 10000)) return false;
            return true;
          }
          function cmp(a, b) {
            if (metric === 'loss') return (a.acc.pnl - b.acc.pnl) || (b.acc.volume - a.acc.volume) || (a.key < b.key ? -1 : 1);
            if (metric === 'roi') return ((b.acc.pnl / b.acc.invested) - (a.acc.pnl / a.acc.invested)) || (b.acc.pnl - a.acc.pnl) || (a.key < b.key ? -1 : 1);
            if (metric === 'volume') return (b.acc.volume - a.acc.volume) || (b.acc.pnl - a.acc.pnl) || (a.key < b.key ? -1 : 1);
            if (metric === 'winRate') return ((b.acc.wins / b.acc.rounds) - (a.acc.wins / a.acc.rounds)) || (b.acc.rounds - a.acc.rounds) || (b.acc.pnl - a.acc.pnl);
            return (b.acc.pnl - a.acc.pnl) || (b.acc.volume - a.acc.volume) || (a.key < b.key ? -1 : 1);
          }
          var byDateAccs = {};
          dates.forEach(function (date) {
            if (!Object.prototype.hasOwnProperty.call(blob.days, date)) {
              emptyDays.push(date);
              dayStats.push({ date: date, settled: 0, total: 0, complete: false, traders: 0, picked: 0 });
              return;
            }
            var day = getDay(date), rows = day.rows || [];
            if (!day.settled || !rows.length) {
              emptyDays.push(date);
              dayStats.push({ date: date, settled: day.settled || 0, total: day.slots || 0, complete: !!day.complete, traders: 0, picked: 0 });
              return;
            }
            countedDays++;
            if (!day.complete) incompleteDays.push(date);
            var list = rows.map(function (row) { return { key: row[0].toLowerCase(), acc: toAcc(row) }; });
            byDateAccs[date] = list;
            list.forEach(function (item) {
              var curAcc = rangeMap[item.key];
              if (!curAcc) rangeMap[item.key] = Object.assign({}, item.acc);
              else {
                curAcc.pnl += item.acc.pnl; curAcc.invested += item.acc.invested; curAcc.volume += item.acc.volume;
                curAcc.rounds += item.acc.rounds; curAcc.wins += item.acc.wins; curAcc.losses += item.acc.losses;
                curAcc.fees += item.acc.fees; curAcc.rebates += item.acc.rebates; curAcc.fills += item.acc.fills;
                curAcc.makerVolume += item.acc.makerVolume; curAcc.dirRounds += item.acc.dirRounds; curAcc.dirWins += item.acc.dirWins;
                if (item.acc.last > curAcc.last) curAcc.last = item.acc.last;
                curAcc.activeDays++;
              }
            });
            var pickedToday = 0;
            if (mode === 'daily') {
              var ranked = list.filter(function (it) { return pass(it.acc, it.key); }).sort(cmp).slice(0, top);
              pickedToday = ranked.length;
              ranked.forEach(function (it, idx) {
                var r = idx + 1;
                dailyPicks.push({ date: date, rank: r, key: it.key, acc: it.acc });
                var m = sumMeta[it.key];
                if (!m) sumMeta[it.key] = { appearances: 1, bestRank: r, rankSum: r, topDaysPnl: it.acc.pnl, dates: [{ date: date, rank: r, pnl: it.acc.pnl }] };
                else { m.appearances++; m.bestRank = Math.min(m.bestRank, r); m.rankSum += r; m.topDaysPnl += it.acc.pnl; m.dates.push({ date: date, rank: r, pnl: it.acc.pnl }); }
              });
            }
            dayStats.push({ date: date, settled: day.settled, total: day.slots, complete: !!day.complete, traders: list.length, picked: pickedToday });
          });
          var order;
          if (mode === 'daily') {
            order = Object.keys(sumMeta).sort(function (a, b) {
              return (sumMeta[b].appearances - sumMeta[a].appearances) || cmp({ key: a, acc: rangeMap[a] }, { key: b, acc: rangeMap[b] });
            });
          } else {
            order = Object.keys(rangeMap).map(function (k) { return { key: k, acc: rangeMap[k] }; })
              .filter(function (it) { return pass(it.acc, it.key); }).sort(cmp).slice(0, top).map(function (it) { return it.key; });
            var set = new Set(order);
            dates.forEach(function (date, dIdx) {
              var list = byDateAccs[date];
              if (!list) return;
              var sorted = list.slice().sort(cmp), pickedCount = 0;
              sorted.forEach(function (it, idx) {
                if (!set.has(it.key)) return;
                pickedCount++;
                var r = idx + 1;
                dailyPicks.push({ date: date, rank: r, key: it.key, acc: it.acc });
                var m = sumMeta[it.key];
                if (!m) sumMeta[it.key] = { appearances: 1, bestRank: r, rankSum: r, topDaysPnl: it.acc.pnl, dates: [{ date: date, rank: r, pnl: it.acc.pnl }] };
                else { m.appearances++; m.bestRank = Math.min(m.bestRank, r); m.rankSum += r; m.topDaysPnl += it.acc.pnl; m.dates.push({ date: date, rank: r, pnl: it.acc.pnl }); }
              });
              if (dayStats[dIdx]) dayStats[dIdx].picked = pickedCount;
            });
          }
          var overallRank = Object.create(null);
          order.forEach(function (k, i) { overallRank[k] = i + 1; });
          var summary = order.map(function (k, i) {
            var t = rangeMap[k], m = sumMeta[k] || { appearances: t.activeDays, bestRank: 0, rankSum: 0, topDaysPnl: t.pnl, dates: [] };
            return {
              overallRank: i + 1, address: t.address, name: names[k] || '', apiFlag: Object.prototype.hasOwnProperty.call(flags, k) ? flags[k] : null,
              appearances: m.appearances, activeDays: t.activeDays, bestRank: m.bestRank,
              avgRank: m.appearances && m.rankSum ? Math.round(m.rankSum / m.appearances * 100) / 100 : null,
              topDaysPnl: m.topDaysPnl, nonTopDaysPnl: t.pnl - m.topDaysPnl, totalRangePnl: t.pnl,
              top3RoundsPnl: null, exTop3RoundsPnl: null, top3RoundsCount: null, invested: t.invested,
              roi: t.invested > 0 ? t.pnl / t.invested : null, volume: t.volume, rounds: t.rounds, wins: t.wins, losses: t.losses,
              winRate: t.rounds > 0 ? t.wins / t.rounds : null, dirRounds: t.dirRounds, dirWins: t.dirWins,
              dirRate: t.dirRounds > 0 ? t.dirWins / t.dirRounds : null,
              makerShare: t.volume > 0 ? Math.min(1, Math.max(0, t.makerVolume / t.volume)) : null,
              fees: t.fees, rebates: t.rebates, lastTrade: t.last,
              dates: m.dates.slice().sort(function (a, b) { return a.date < b.date ? 1 : -1; })
            };
          });
          dailyPicks.sort(function (a, b) { return (a.date < b.date ? 1 : a.date > b.date ? -1 : 0) || (a.rank - b.rank); });
          var daily = dailyPicks.map(function (item) {
            var a = item.acc, t = rangeMap[item.key] || a, m = sumMeta[item.key];
            return {
              date: item.date, rank: item.rank, overallRank: overallRank[item.key] || 0,
              address: a.address, name: names[item.key] || '', apiFlag: Object.prototype.hasOwnProperty.call(flags, item.key) ? flags[item.key] : null,
              appearances: m ? m.appearances : 1, pnl: a.pnl, invested: a.invested,
              roi: a.invested > 0 ? a.pnl / a.invested : null, volume: a.volume, rounds: a.rounds, wins: a.wins, losses: a.losses,
              winRate: a.rounds > 0 ? a.wins / a.rounds : null, dirRounds: a.dirRounds, dirWins: a.dirWins,
              dirRate: a.dirRounds > 0 ? a.dirWins / a.dirRounds : null,
              makerShare: a.volume > 0 ? Math.min(1, Math.max(0, a.makerVolume / a.volume)) : null,
              fees: a.fees, rebates: a.rebates, lastTrade: a.last, totalRangePnl: t.pnl
            };
          });
          return {
            meta: {
              scope: blob.meta.series, scopeLabel: (blob.meta.market && blob.meta.market.label) || blob.meta.series, scopeKind: 'market',
              markets: blob.meta.market ? [blob.meta.market] : [], start: start, end: end, days: dates.length, countedDays: countedDays,
              emptyDays: emptyDays, incompleteDays: incompleteDays, failedDays: [], mode: mode, metric: metric, top: top,
              onlyProfit: onlyProfit, minRounds: minRounds, maxRounds: maxRounds, minVolume: minVol, api: apiF, role: roleF,
              utcOffset: blob.meta.utcOffset || 0, timezone: blob.meta.timezone || '', uniqueCount: summary.length, dailyRowCount: daily.length
            },
            dayStats: dayStats, summary: summary, daily: daily
          };
        });
      },
      // 快照里没带平局记录(设置里也不给打开)
      ties: function () { return Promise.reject(new Error('离线快照里没有平局记录, 运行 predict web 可以看')); },
      telegram: function () { return ok({ configured: false, enabled: false, scope: 'crypto', chats: 0, sent: 0, lastSentAt: null, lastError: null }); },
      setTelegram: function () { return Promise.reject(new Error('快照是离线文件, 不能修改 Telegram 提醒')); },
      testTelegram: function () { return Promise.reject(new Error('快照是离线文件, 不能发送 Telegram 测试消息')); },
      sendDigest: function () { return Promise.reject(new Error('快照是离线文件, 不能往 Telegram 发小结')); },
      anomalies: function () { return Promise.reject(new Error('快照是离线文件, 里面没有全站异常盈利监控数据。请运行 predict web 查看。')); },
      anomalyBadges: function () { return ok({}); },
      anomalyProfile: function () { return Promise.reject(new Error('快照是离线文件, 里面没有全站异常盈利分析数据。请运行 predict web 查看。')); },
      anomalySettings: function () { return ok({ settings: { enabled: false, tgEnabled: false }, persisted: false, tgConfigured: false }); },
      saveAnomalySettings: function () { return Promise.reject(new Error('快照是离线文件, 不能修改异常盈利配置')); },
      updateAnomalyWatch: function () { return Promise.reject(new Error('快照是离线文件, 不能修改异常追踪状态')); },
      testAnomalyAlert: function () { return Promise.reject(new Error('快照是离线文件, 不能发送异常测试消息')); },
      researchConfig: function () { return ok({ myAddresses: [], defaultSeries: null, defaultDays: 14, persisted: false }); },
      saveResearchConfig: function () { return Promise.reject(new Error('快照是离线文件, 不能保存钱包研究配置')); },
      predators: function () { return Promise.reject(new Error('快照是离线文件, 里面没有对手方反查数据。请运行 predict web 查看。')); },
      smartMoney: function () { return Promise.reject(new Error('快照是离线文件, 里面没有聪明钱多日分榜数据。请运行 predict web 查看。')); },
      postAlert: function () { return Promise.reject(new Error('快照是离线文件, 里面没有报警后收益追踪数据。请运行 predict web 查看。')); },
      clusters: function () { return Promise.reject(new Error('快照是离线文件, 里面没有批量钱包集群分析数据。请运行 predict web 查看。')); },
      suspicious: function () { return Promise.reject(new Error('快照是离线文件, 里面没有疑似操控发现队列数据。请运行 predict web 查看。')); },
      saveResearchReview: function () { return Promise.reject(new Error('快照是离线文件, 不能保存复核状态')); },
      names: function () { return ok(blob.names || {}); },
      lookupNames: function () { return ok({}); },
      watchlist: function () { return ok({ items: PB.store.get('snapshot-watch.' + (blob.meta.generatedAt || 0), blob.watchlist || []), revision: null }); },
      saveWatchlist: function (items) { PB.store.set('snapshot-watch.' + (blob.meta.generatedAt || 0), items); return ok({ items: items, revision: null }); },
      // 备注名也一样: 快照里带的那一份打底, 改动只存在这个浏览器里
      remarks: function () { return ok({ names: PB.store.get('snapshot-remarks.' + (blob.meta.generatedAt || 0), blob.remarks || {}) }); },
      saveRemarks: function (changes) {
        var key = 'snapshot-remarks.' + (blob.meta.generatedAt || 0);
        var names = applyNames(Object.assign({}, PB.store.get(key, blob.remarks || {})), changes);
        PB.store.set(key, names);
        return ok({ names: names });
      },
      sync: function () { return Promise.reject(new Error('快照是离线文件, 不能拉取数据')); },
      live: function () { return ok({ enabled: false, round: null, prev: null, smart: [] }); },
      livePeers: function () { return ok({ enabled: false, round: null }); },
      book: function () { return ok({ enabled: false, book: null }); },
      versus: function () { return Promise.reject(new Error('快照是离线文件, 里面没有对手方数据。请运行 predict web 查看。')); },
      overall: function () { return Promise.reject(new Error('快照是离线文件, 只带着一个市场, 没有全部市场的汇总。请运行 predict web 查看。')); },
      versusRound: function () { return Promise.reject(new Error('快照是离线文件, 里面没有对手方数据。请运行 predict web 查看。')); },
      recent: function () { return Promise.reject(new Error('快照是离线文件, 不支持滚动 24 小时。请运行 predict web 查看。')); },
      cohorts: function () { return Promise.reject(new Error('快照是离线文件, 没有同步下单数据。请运行 predict web 查看。')); },
      pair: function () { return Promise.reject(new Error('快照是离线文件, 不支持双钱包集群对比。请运行 predict web 查看。')); },
      roundClusters: function () { return Promise.reject(new Error('快照是离线文件, 不支持单轮集群自动识别。请运行 predict web 查看。')); },
      correlate: function () { return Promise.reject(new Error('快照是离线文件, 只带着一个市场。请运行 predict web 查看。')); },
      copycheck: function () { return Promise.reject(new Error('快照是离线文件, 里面没有订单簿录制数据。请运行 predict web 查看。')); },
      lab: function () { return Promise.reject(new Error('快照是离线文件, 里面没有订单簿录制数据。请运行 predict web 查看。')); },
      flags: function () { return ok({ state: 'off', reason: '', known: Object.keys(blob.flags || {}).length, api: [], all: blob.flags || {} }); },
      account: function (address) { return ok({ address: address.toLowerCase(), state: 'snapshot' }); },
      activity: function (address, days) {
        var key = address.toLowerCase(), covered = 0, dates = [], from = null, to = null;
        Object.keys(blob.days || {}).sort().forEach(function (date) {
          var day = getDay(date);
          if (!day || !day.rounds || !day.rounds.length) return;
          covered++;
          if (!from) from = date;
          to = date;
          if ((day.rows || []).some(function (row) { return row[0] && row[0].toLowerCase() === key; })) dates.push(date);
        });
        return ok({
          address: key, tz: blob.meta.timezone, today: blob.status.today, days: days || 30,
          platform: { state: 'snapshot', days: days || 30, covered: 0, dates: [] },
          local: { series: blob.meta.series, covered: covered, total: covered, pending: 0, failed: 0, from: from, to: to, dates: dates }
        });
      },
      lookupFlags: function () { return ok({ flags: {}, pending: 0, state: 'off', reason: '' }); },
      saveFlags: function () { return Promise.reject(new Error('快照是离线文件, 不能保存')); },
      checkScript: function () { return Promise.reject(new Error('快照是离线文件, 里面没有带查询代码。请运行 predict web。')); }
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

  PB.mapLimit = mapLimit;      // 一组请求同时最多发 limit 个(对手方弹窗、观察列表也用)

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
  var dayCache = new Map();        // 日期 -> { promise, signature, fetchedAt, raw(要到的), old(正在重新要时: 以前要到的那一份) }
  var addressCache = new Map();    // 日期|小写地址 -> { signature, rows }
  var rangeCache = [];             // 最近算过的几个区间
  var askedNames = new Set();

  // 启动时要的几样里, 只有 meta 和 status 是非要不可的: 等这两样到了就画页面。观察列表、备注名、昵称、API 用户标记
  // 在后台读(见 data.loadRest), 哪一样慢都不拖着整个页面; 取不到也照样能用, 各自记下没取到
  function failure(error) { return { failed: (error && error.message) || String(error) }; }
  data.init = function () {
    var element = document.getElementById('snapshot-data');
    PB.source = element ? snapshotSource(JSON.parse(element.textContent)) : httpSource();
    var meta = PB.source.meta(), status = PB.source.status().catch(function (error) { return { failed: error }; });
    return Promise.all([meta, status]).then(function (parts) {
      if (parts[0].seriesMissing && PB.market) {
        // 地址里写的市场看板没管(旧链接, 或者看板改了管哪几个市场): 换回第一个市场, 地址栏里也去掉, 页面上说一声
        PB.marketMissing = PB.market;
        PB.market = '';
        try { window.history.replaceState(window.history.state, '', window.location.pathname + window.location.hash); } catch (error) { /* 改不了就算了 */ }
        return PB.source.status().then(function (fresh) { return [parts[0], fresh]; });
      }
      if (parts[1] && parts[1].failed) throw parts[1].failed;
      return parts;
    }).then(function (parts) {
      PB.meta = parts[0];
      PB.R = indexOf(PB.meta.fields);
      PB.F = indexOf(PB.meta.recordFields);
      PB.D = indexOf(PB.meta.roundFields);
      PB.R.daysActive = PB.meta.fields.length;       // 多天合并后追加的两列
      PB.R.daysWon = PB.meta.fields.length + 1;
      applyStatus(parts[1]);
    });
  };
  // 读到以前: 昵称、API 用户标记不另外去问(免得把已经知道的又问一遍); 观察列表不让改(见 PB.watch.pending)
  var namesLoaded = true, flagsLoaded = true, namesLater = [];
  // 启动时的昵称还在读(顶栏搜索这时候搜不到昵称, 说"正在读"而不是"没找到")
  data.namesLoading = function () { return !namesLoaded; };
  // 从看板认得的地址里找: 观察列表、备注名、昵称、榜单上的(range; 没有就不给)。写法见 find.js; 名字里带着这几个字的也算。
  // 次序: 短写头尾都对上 > 观察列表 > 备注名 > 昵称 > 开头或最后对上(名次高的在前) > 夹在中间的(至少填了 4 位才算)。
  // 返回 { list: [{ address, why: 为什么列它, sure: 地址的开头、最后对得上 }], more: 没列出来的还有几个 }
  data.searchAddresses = function (text, options) {
    var lower = String(text || '').trim().toLowerCase(), shape = PB.find.address(lower), range = options.range || null, best = new Map(), order = 0;
    var least = /^0x/.test(lower) ? 1 : 3;          // 不带 0x 的至少填 3 位才按地址找, 不然"ad""bed"这样的词会翻出一堆
    function put(level, address, why, sure) {
      var key = address.toLowerCase(), known = best.get(key);
      if (!known || level < known.level) best.set(key, { level: level, order: order++, address: address, why: why, sure: !!sure });
    }
    function byAddress(address, why) {
      if (!shape.digits) return;
      var at = shape.at(address.toLowerCase());
      if (at === 3) put(0, address, why, true);
      else if (at === 2 && shape.digits >= least) put(4, address, why, true);
      else if (at === 1 && shape.digits >= 4) put(5, address, why);
    }
    function spell(key) { return range && range.index.has(key) ? range.index.get(key)[0] : key; }       // 榜上有的用榜上的写法
    PB.watch.items.forEach(function (item) {
      var at = shape.digits ? shape.at(item.address.toLowerCase()) : 0;
      if (at === 3) put(0, item.address, '观察列表', true);
      else if (at === 2 || (at && shape.digits >= 3) || (PB.remarkOf(item.address) + '\n' + (item.note || '')).toLowerCase().indexOf(lower) >= 0) put(1, item.address, '观察列表', at === 2);
    });
    PB.remarks.each(function (name, key) { if (name.toLowerCase().indexOf(lower) >= 0) put(2, spell(key), '备注名'); });
    if (range) range.rows.forEach(function (row, index) { byAddress(row[0], '第 ' + (index + 1) + ' 名'); });
    // 榜单上没有的(看别的日子时出现过、或者在不看日期的页面上): 看板认得的昵称和地址里接着找, 在哪个页面上搜都一样找得到
    PB.names.forEach(function (name, key) {
      var listed = range && range.index.has(key), away = range && !listed && !options.partial;
      if (name && lower.length >= 2 && name.toLowerCase().indexOf(lower) >= 0) put(3, spell(key), away ? '昵称 · 不在这一页的日期里' : '昵称');
      if (!listed) byAddress(key, away ? '不在这一页的日期里' : name ? '昵称' : '地址');
    });
    var hits = Array.from(best.values()).sort(function (a, b) { return a.level - b.level || a.order - b.order; });
    return { list: hits.slice(0, options.limit).map(function (hit) { return { address: hit.address, why: hit.why, sure: hit.sure }; }), more: Math.max(0, hits.length - options.limit) };
  };
  // 填地址的输入框用, 回车时框里写的可能是链接、短写、名字: 里面有一个完整地址就是它; 名字一模一样(不分大小写)的
  // 只有一个就是它; 没有一模一样的, 就看名字里带着这几个字的是不是只有一个; 短写、只记得开头或最后几位的, 看板认得的地址里
  // 只有一个对得上就是它。返回 { address } 或 { error: 给人看的一句 }
  data.findAddress = function (text) {
    text = String(text || '').trim();
    if (PB.isAddress(text)) return { address: text };
    if (!text) return { error: '先填一个地址, 或者备注名、昵称' };
    var shape = PB.find.address(text);
    if (shape.full.length) return shape.full.length === 1 ? { address: shape.full[0] } : { error: '这里有 ' + shape.full.length + ' 个地址, 一次填一个' };
    var lower = text.toLowerCase(), exact = [], partial = [];
    function consider(name, key) {
      if (!name) return;
      var low = String(name).toLowerCase();
      if (low === lower) { if (exact.indexOf(key) < 0) exact.push(key); } else if (low.indexOf(lower) >= 0 && partial.indexOf(key) < 0) partial.push(key);
    }
    PB.remarks.each(consider);
    PB.names.forEach(function (name, key) { consider(name, key); });
    // 一个地址既有备注名又有昵称、两个都对上: 只算一次
    partial = partial.filter(function (key) { return exact.indexOf(key) < 0; });
    var hits = exact.length ? exact : partial;
    if (hits.length === 1) return { address: hits[0] };
    if (hits.length) return { error: '有 ' + hits.length + ' 个地址的名字里有"' + text + '", 从下拉里选一个' };
    if (shape.digits >= 4) {
      var known = data.searchAddresses(text, { range: PB.currentRange && (PB.currentRange.whole || PB.currentRange), limit: 1000 }).list.filter(function (hit) { return hit.sure; });
      if (known.length === 1) return { address: known[0].address };
      if (known.length) return { error: '有 ' + known.length + ' 个地址对得上"' + text + '", 多填几位, 或者从下拉里选一个' };
    }
    // 看着是想填地址、只是位数不对(少粘了几位、多了一位): 说地址的格式, 别说"没找到叫 0x12 的"
    if (/^0x[0-9a-f]*$/i.test(text)) return { error: '地址应当是 0x 开头、后面 40 位十六进制字符(这里是 ' + (text.length - 2) + ' 位); 也可以填备注名、昵称' };
    return { error: '没找到叫"' + text + '"的地址; 也可以粘贴完整的 0x 地址' };
  };
  // 页面画出来以后在后台读的几样, 读到了各自发事件, 页面跟着补上。返回全部读完(不管成没成)的 Promise
  data.loadRest = function () {
    namesLoaded = flagsLoaded = false;
    PB.watch.pending = true;
    var flags = PB.source.flags().then(function (summary) { data.loadFlags(summary); }, function () { /* 取不到标记不影响别的 */ })
      .then(function () { flagsLoaded = true; });
    var names = PB.source.names().then(function (found) {
      var fresh = false;
      Object.keys(found || {}).forEach(function (key) {
        if (PB.names.get(key.toLowerCase()) !== found[key]) fresh = true;
        PB.names.set(key.toLowerCase(), found[key]);
      });
      if (fresh) PB.emit('names');
    }, function () { /* 昵称之后看到哪个地址会再要 */ }).then(function () {
      namesLoaded = true;
      if (namesLater.length) data.wantNames(namesLater.splice(0));
    });
    var watch = PB.source.watchlist().catch(failure).then(function (reply) {
      if (reply && reply.failed) PB.watch.fail(reply.failed);
      else if (!data.validWatch(reply)) PB.watch.fail(WATCH_BAD_REPLY);
      else PB.watch.load(reply.items, reply.revision);
      PB.emit('watch');
      // 列表里有地址: 星标、"只看观察的"、旧版本留下的标签(也是名字)跟着重画; 空的就不用动
      if (PB.watch.items.length) PB.emit('names');
    });
    var asked = PB.remarks.generation;
    var remarks = PB.source.remarks().catch(failure).then(function (reply) {
      if (PB.remarks.generation !== asked) return;     // 读的时候已经存上过一次: 存完拿到的整份比这份新
      if (reply && reply.failed) PB.remarks.fail(reply.failed);
      else if (!validRemarks(reply)) PB.remarks.fail('看板回答的备注名格式不对');
      else PB.remarks.load(reply.names);
      if (Object.keys(PB.remarks.shown).length) PB.emit('names');      // 一个备注名都没有就不用重画
      PB.emit('remarks');
    });
    if (!PB.meta.snapshot) data.refreshAnomalyBadges(true);
    return Promise.all([flags, names, watch, remarks]);
  };

  // 全站异常盈利徽章缓存(小写地址 -> {level, score, strategy, status, rules})
  PB.anomalyBadges = {};
  var badgesAt = 0, badgesBusy = false;
  data.refreshAnomalyBadges = function (force) {
    if (PB.meta && PB.meta.snapshot) return Promise.resolve(PB.anomalyBadges);
    if (badgesBusy || (!force && Date.now() - badgesAt < 25000)) return Promise.resolve(PB.anomalyBadges);
    badgesBusy = true;
    return PB.source.anomalyBadges().then(function (map) {
      badgesBusy = false;
      badgesAt = Date.now();
      if (map && typeof map === 'object' && !Array.isArray(map)) {
        PB.anomalyBadges = map;
        PB.emit('anomalybadges', map);
      }
      return PB.anomalyBadges;
    }, function () {
      badgesBusy = false;
      return PB.anomalyBadges;
    });
  };

  // 看板回答的观察列表像不像样: 要有 items(每一项都有地址)和版本号。回答是 200 但内容坏了(不是 JSON、是空对象……)
  // 不能当成"列表是空的": 那样页面就会拿着空列表去存, 把看板上的列表冲掉
  var WATCH_BAD_REPLY = '看板回答的观察列表格式不对';
  function validRemarks(reply) { return !!reply && typeof reply === 'object' && !!reply.names && typeof reply.names === 'object' && !Array.isArray(reply.names); }
  data.validWatch = function (reply) {
    // 版本号: 看板给的是一串字; 离线快照里没有版本号, 是 null
    if (!reply || typeof reply !== 'object' || !Array.isArray(reply.items) || !(reply.revision === null || typeof reply.revision === 'string')) return false;
    return reply.items.every(function (item) { return item && typeof item === 'object' && typeof item.address === 'string'; });
  };

  // 看板回答的状态像不像样: 空的、缺了 days 的不能用(以前照样换上, 页面的自动更新跟着就停了)
  function applyStatus(status) {
    if (!status || typeof status !== 'object' || !Array.isArray(status.days)) throw new Error('看板回答的数据状态格式不对');
    var hadStatus = PB.statusAt > 0, before = {};
    (PB.status.days || []).forEach(function (info) { before[info.date] = info.signature; });
    PB.status = status;
    PB.statusAt = Date.now();
    if (isFinite(status.now)) PB.clockSkew = status.now - Date.now() / 1000;    // 服务端时间 - 本机时间
    var changed = [];
    (status.days || []).forEach(function (info) {
      if (before[info.date] !== undefined && before[info.date] !== info.signature) changed.push(info.date);
      else if (hadStatus && before[info.date] === undefined && (info.settled > 0 || info.missing > 0)) changed.push(info.date);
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

  // ---------- 几个市场 ----------
  // 排在前面的几个市场是常用的(BTC 5 分钟、BTC 15 分钟、ETH 5 分钟; 看板那边后台同步也先顾着它们)
  PB.MAIN_MARKETS = 3;
  var MARKET_GROUPS = [{ key: 'crypto', label: '加密' }, { key: 'commodity', label: '黄金 · 原油' }, { key: 'asia', label: '亚洲个股' },
    { key: 'us', label: '美股 · ETF' }, { key: 'other', label: '其他' }];
  // 市场下拉框怎么分组: 看板管的市场多(5 个以上)时, 前面三个是"常用", 别的按标的分组(加密、黄金和原油、亚洲个股、美股和 ETF);
  // 少的时候不分组(和以前一样排一排)。每组 { key, label(不分组时是 null), items }
  PB.marketGroups = function (markets) {
    var list = (markets || []).filter(function (item) { return item && item.series; });
    if (list.length <= 4) return list.length ? [{ key: 'all', label: null, items: list }] : [];
    var groups = [{ key: 'main', label: '常用', items: list.slice(0, PB.MAIN_MARKETS) }], rest = list.slice(PB.MAIN_MARKETS);
    var known = MARKET_GROUPS.map(function (group) { return group.key; });
    MARKET_GROUPS.forEach(function (group) {
      var items = rest.filter(function (item) { return (known.indexOf(item.group) >= 0 ? item.group : 'other') === group.key; });
      if (items.length) groups.push({ key: group.key, label: group.label, items: items });
    });
    return groups;
  };
  // 在另一个市场里打开某一页(要重新载入页面): hash 是 # 后面那一段, 比如 '/address/0x…?end=2026-12-06'
  PB.marketHref = function (series, hash) {
    var markets = (PB.meta && PB.meta.markets) || [], first = markets.length ? markets[0].series : '';
    return window.location.pathname + (!series || series === first ? '' : '?market=' + encodeURIComponent(series)) + '#' + hash;
  };

  // ---------- 一天的数据 ----------
  function indexDay(raw) {
    var index = new Map(), roundIndex = new Map(), i;
    for (i = 0; i < raw.rows.length; i++) index.set(raw.rows[i][0].toLowerCase(), raw.rows[i]);
    for (i = 0; i < raw.rounds.length; i++) roundIndex.set(raw.rounds[i][0], raw.rounds[i]);
    raw.index = index;
    raw.roundIndex = roundIndex;
    if (!(raw.end > raw.first)) raw.end = raw.first + raw.slots * raw.interval;
    return raw;
  }
  // held: 手上已经有的那一份 —— 只要从那以后变了的, 自己合起来(一天的榜单一兆多, 每结算一轮只动其中几百个地址)。
  // 请求还在路上时又结算了一轮(状态里已经有了, 带回来的这份里还没有): 再要一次, 不然要等到下一轮结算页面才会换上
  // part: 只要一小份(见下面"先只要前几百名")
  function askDay(date, held, again, part) {
    var sent = Date.now();
    return PB.source.day(date, part || (held ? { since: held.signature } : null)).then(function (raw) {
      if (raw.since != null) raw = held && raw.since === held.signature ? PB.calc.mergeDay(held, raw) : null;
      if (!raw) return askDay(date, null, again);       // 合不起来: 整份重新要
      var info = PB.dayInfo(date);
      return !again && info && PB.statusAt > sent && raw.signature !== info.signature && raw.settled < info.settled ? askDay(date, raw, true, part) : raw;
    });
  }
  data.day = function (date, force) {
    var info = PB.dayInfo(date), entry = dayCache.get(date);
    if (entry && !force) {
      var stale = info && entry.signature && entry.signature !== info.signature && PB.statusAt > entry.fetchedAt;
      if (!stale) { dayCache.delete(date); dayCache.set(date, entry); return entry.promise; }
    }
    entry = { signature: null, fetchedAt: Date.now(), raw: null, old: entry ? (entry.raw ? entry : entry.old) : null };
    entry.promise = askDay(date, entry.old && !force ? entry.old.raw : null).then(function (raw) {
      entry.signature = raw.signature;
      entry.fetchedAt = Date.now();
      entry.old = null;
      return entry.raw = indexDay(raw);
    });
    // 没要到: 以前要到的那一份放回去(下次照样重新要, 见 data.keptDay), 没有的话就当没要过
    entry.promise.catch(function () {
      if (dayCache.get(date) !== entry) return;
      if (entry.old) dayCache.set(date, entry.old); else dayCache.delete(date);
    });
    dayCache.set(date, entry);
    while (dayCache.size > 40) dayCache.delete(dayCache.keys().next().value);
    return entry.promise;
  };
  // 这一天上一次要到的那一份: { raw, at: 什么时候要到的(毫秒) }; 没要到过是 null
  data.keptDay = function (date) {
    var entry = dayCache.get(date), good = entry && (entry.raw ? entry : entry.old);
    return good ? { raw: good.raw, at: good.fetchedAt } : null;
  };

  // ---------- 先只要前几百名 ----------
  // 一天的榜单有一万多个地址、压缩后一兆多, 手机网慢时要等好几秒, 而打开排行榜先看到的只是盈利榜的头一页, 打开地址页要的只是它自己那一行。
  // 所以手上还没有这一天的整份时, 先要前 BRIEF_ROWS 名、各轮的概况、全体地址的合计(和这个地址自己的一行), 几十 KB, 先画出来;
  // 整份另外要(见 data.wholeOf): 到了以后换榜、搜索、筛选都是现成的, 以后每结算一轮只要变了的。
  // 只有单独一天和滚动近 24 小时能这样: 几天合起来的前几百名, 不是每天的前几百名拼起来的
  data.BRIEF_ROWS = 300;
  var briefCache = new Map();        // 日期(或 recent|小时)|小写地址 -> { promise, signature, fetchedAt, raw }
  function indexBrief(raw) {
    indexDay(raw);
    var asked = raw.brief && raw.brief.asked;
    if (asked && asked.row) raw.index.set(asked.address, asked.row);
    return raw;
  }
  // 这一份里说得准这个地址有没有成交、排第几
  function briefKnows(raw, key) {
    var asked = raw.brief && raw.brief.asked;
    return !raw.brief || !key || raw.index.has(key) || !!(asked && asked.address === key);
  }
  function askBrief(what, address, fresh, ask) {
    var key = address ? address.toLowerCase() : '', keys = [what + '|', what + '|' + key], entry = null;
    keys.forEach(function (one) {
      var known = briefCache.get(one);
      if (!entry && known && (known.raw ? fresh(known) && briefKnows(known.raw, key) : one === keys[1])) entry = known;
    });
    if (entry) return entry.promise;
    entry = { signature: null, fetchedAt: Date.now(), raw: null };
    entry.promise = ask({ top: data.BRIEF_ROWS, address: key }).then(function (raw) {
      entry.signature = raw.signature;
      entry.fetchedAt = Date.now();
      return entry.raw = indexBrief(raw);
    });
    entry.promise.catch(function () { if (briefCache.get(keys[1]) === entry) briefCache.delete(keys[1]); });
    briefCache.set(keys[1], entry);
    while (briefCache.size > 20) briefCache.delete(briefCache.keys().next().value);
    return entry.promise;
  }
  // 这一天的一小份; 手上已经有整份的(过时了也算: 只要去问变了哪些)直接用整份
  function dayWith(date, address) {
    if (PB.meta.snapshot || data.keptDay(date)) return data.day(date);
    return askBrief(date, address, function (entry) {
      var info = PB.dayInfo(date);
      return !(info && entry.signature !== info.signature && PB.statusAt > entry.fetchedAt);
    }, function (part) { return askDay(date, null, false, part); }).then(function (raw) {
      // 一共就没几个地址, 前几百名就是全部: 当整份存着
      if (raw.brief && raw.brief.accounts === raw.rows.length) delete raw.brief;
      if (!raw.brief && !dayCache.has(date)) dayCache.set(date, { signature: raw.signature, fetchedAt: Date.now(), raw: raw, old: null, promise: Promise.resolve(raw) });
      return raw;
    });
  }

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
          for (var j = lastAt + 1; j < extra; j++) total[j] += row[j];     // last 后面是判断交易类型用的几列, 也是相加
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
    this.kept = [];        // 这次没刷新成功、还在用上一次那份数据的日期: { date, error, at }(见 data.range)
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
  // 只有前几百名的(brief): 整份到了以后, 别的地址从整份里查(见 data.wholeOf)
  Range.prototype.row = function (address) { return this.index.get(address.toLowerCase()) || (this.whole ? this.whole.row(address) : null); };
  // 一共多少个地址(只有前几百名的, 看板另外给了总数)
  Range.prototype.people = function () { return this.brief ? this.brief.accounts : this.rows.length; };
  Range.prototype.rankOf = function (address) {
    if (!this.ranks) {
      this.ranks = new Map();
      for (var i = 0; i < this.rows.length; i++) this.ranks.set(this.rows[i][0].toLowerCase(), i + 1);
    }
    return this.ranks.get(address.toLowerCase()) || null;
  };
  // 这个地址在区间的全部地址里排在哪: rank 从赚得最多的数起(排行榜"盈利榜"上的名次), lossRank 从亏得最多的数起
  // ("亏损榜"上的名次: 那张榜按盈亏从低到高排, 一样多的保持原来的先后, 这里也这样数), total 一共多少个地址
  Range.prototype.standing = function (address) {
    if (this.whole) return this.whole.standing(address);
    var asked = this.brief && this.brief.asked, total = this.people();
    if (asked && asked.row && asked.address === address.toLowerCase()) return { rank: asked.rank, lossRank: asked.lossRank, total: total, pnl: asked.row[PB.R.pnl] };
    var rank = this.rankOf(address);
    if (!rank) return null;
    var rows = this.rows, pnl = PB.R.pnl, at = rank - 1, value = rows[at][pnl], first = at, last = at;
    while (first > 0 && rows[first - 1][pnl] === value) first--;
    while (last + 1 < rows.length && rows[last + 1][pnl] === value) last++;
    return { rank: rank, lossRank: total - last + (at - first), total: total, pnl: value };
  };
  Range.prototype.summary = function () {
    if (!this.summaryCache) this.summaryCache = PB.calc.summary(this.rows, this.rounds, this.brief);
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
  // 一个地址(它在这个区间里的那一行)像哪类交易者: { m: 判断用的数, verdict: PB.calc.style 的结果 }。排行榜和地址页都从这里取, 算过的记着
  Range.prototype.styleOf = function (row) {
    var key = row[0].toLowerCase();
    if (this.whole && !this.index.has(key)) return this.whole.styleOf(row);
    if (!this.styles) this.styles = new Map();
    var known = this.styles.get(key);
    if (!known) {
      var m = PB.calc.styleMetrics(row, this.days);
      known = { m: m, verdict: PB.calc.style(m) };
      this.styles.set(key, known);
    }
    return known;
  };
  // 一个地址(它在这个区间里的那一行)的投入和其中铸造的本金(见 calc.invested): 看几天时一天一天算了再加(和"全部市场"页一样,
  // 不让这一天多卖的和另一天多买的互相抵掉), 算过的记着
  Range.prototype.stakeOf = function (row) {
    var calc = PB.calc;
    if (!this.multi) return { invested: calc.invested(row), minted: calc.minted(row), buy: calc.buy(row) };
    var key = row[0].toLowerCase();
    if (!this.stakes) this.stakes = new Map();
    var known = this.stakes.get(key);
    if (!known) {
      known = { invested: 0, minted: 0, buy: calc.buy(row) };
      this.days.forEach(function (day) {
        var own = day.index.get(key);
        if (own) { known.invested += calc.invested(own); known.minted += calc.minted(own); }
      });
      this.stakes.set(key, known);
    }
    return known;
  };
  // ROI: 净盈亏 ÷ 投入(没有投入的是 null)
  Range.prototype.roi = function (row) { return PB.calc.roiOf(row[PB.R.pnl], this.stakeOf(row).invested); };
  Range.prototype.label = function () {
    if (this.rolling) return '近 ' + this.rolling + ' 小时';
    return this.multi ? this.dates[0] + ' ~ ' + this.dates[this.dates.length - 1] + '(' + this.dates.length + ' 天)' : this.dates[0];
  };

  data.range = function (end, count) {
    var dates = PB.dates.list(end, count), kept = [];
    return mapLimit(dates, 4, function (date) {
      return data.day(date).catch(function (error) {
        var reason = error.message || String(error), old = data.keptDay(date);
        if (!old) return { error: reason };
        kept.push({ date: date, error: reason, at: old.at });      // 刷新没成: 以前的那份照样用, 页面上注明(以前整天丢掉, 榜单一下空了)
        return old.raw;
      });
    }).then(function (loaded) {
      kept.sort(function (a, b) { return a.date < b.date ? -1 : 1; });
      var key = loaded.map(function (item, position) {
        return dates[position] + '@' + (item.error ? 'x' : item.signature);
      }).join('|') + '#' + dates.join(',');
      for (var i = 0; i < rangeCache.length; i++) if (rangeCache[i].key === key) { rangeCache[i].kept = kept; return rangeCache[i]; }
      var range = new Range(end, dates, loaded);
      range.kept = kept;
      rangeCache.unshift(range);
      rangeCache.length = Math.min(rangeCache.length, 3);
      return range;
    });
  };

  // 滚动近 N 小时(默认 24 小时): 直接从 /api/recent 取回精确截止到当前已结算轮次的合并榜单和轮次列表
  function rollingRange(day, hours) {
    var range = new Range(day.date, [day.date], [day]);
    range.rolling = day.hours || hours;
    range.rollingDates = day.dates && day.dates.length ? day.dates : [day.date];
    range.rollingWindow = { first: day.first, end: day.end };
    range.key = 'recent|' + range.rolling + '|' + day.signature;
    return range;
  }
  data.recent = function (hours) {
    var hCount = hours || 24;
    return PB.source.recent(hCount).then(function (raw) { return rollingRange(indexDay(raw), hCount); });
  };
  // 排行榜、地址页(address: 要看的地址)打开时: 手上没有整份就先用前几百名(range.brief, 见上面"先只要前几百名")
  data.spanBrief = function (ctx, address) {
    if (PB.meta.snapshot || (!ctx.rolling && (ctx.days !== 1 || data.keptDay(ctx.end)))) return data.spanRange(ctx);
    var ask = ctx.rolling ? askBrief('recent|' + ctx.rolling, address, function (entry) {
      // 滚动窗口跟着时间往前挪: 只在刚要到的十几秒里(从排行榜点进地址页)接着用
      return Date.now() - entry.fetchedAt < 15000;
    }, function (part) { return PB.source.recent(ctx.rolling, part); }) : dayWith(ctx.end, address);
    return ask.then(function (raw) {
      if (!raw.brief && !ctx.rolling) return data.spanRange(ctx);          // 已经是整份了
      if (raw.range) return raw.range.whole || raw.range;
      var range = raw.range = ctx.rolling ? rollingRange(raw, ctx.rolling) : new Range(ctx.end, [ctx.end], [raw]);
      if (!raw.brief || raw.brief.accounts === raw.rows.length) return range;
      range.brief = raw.brief;
      range.key = 'top|' + range.key;
      range.ask = { end: ctx.end, days: ctx.days, rolling: ctx.rolling };
      return range;
    });
  };
  // 一个区间的整份: 本来就是整份的原样给回; 只有前几百名的去要, 要到了记在 range.whole 上(一份只要一次, 没要到的下次再要)
  data.wholeOf = function (range) {
    if (!range.brief) return Promise.resolve(range);
    if (range.whole) return Promise.resolve(range.whole);
    if (!range.fetching) {
      range.fetching = data.spanRange(range.ask).then(function (whole) {
        if (whole.failed.length && !whole.days.length) throw new Error(whole.failed[0].error);
        range.whole = whole;
        return whole;
      });
      range.fetching.catch(function () { range.fetching = null; });
    }
    return range.fetching;
  };
  data.spanRange = function (ctx) {
    return ctx && ctx.rolling ? data.recent(ctx.rolling) : data.range(ctx.end, ctx.days);
  };

  // ---------- 全部市场的汇总(汇总页) ----------
  // 整份有一万多个地址、压缩后 2 MB 左右, 每结算一轮都要换新的: 先只要前几名(几十 KB), 用到整份才要(什么时候用到见 all.js),
  // 要到了留着, 以后只要变了的(一百 KB 左右), 自己合进去。看板没给 version 的(比如有市场读不出来)不留, 下次还是要整份
  var OVERALL_KEEP = 2, overallKept = new Map(), overallAsking = new Map();        // 哪一段 -> 手上的整份 / 正在要的
  data.overallKey = function (ctx) { return ctx.rolling ? ctx.rolling + 'h' : ctx.end + '|' + ctx.days; };
  // want: 要哪一小份 { top, sort, dir, least, interval, group, address }; 回答是一小份的记着是照什么要的
  function askOverall(ctx, want, since) {
    var part = Object.assign({}, want, since ? { since: since } : null);
    return PB.source.overall(ctx.end, ctx.days, want.address || null, ctx.rolling, part).then(function (raw) {
      if (raw.brief) raw.want = want;
      return raw;
    });
  }
  data.overallHeld = function (ctx) { return overallKept.get(data.overallKey(ctx)) || null; };
  data.overallTop = function (ctx, want) { return askOverall(ctx, want); };
  // 最新的整份; version: 刚拿到的前几名是哪一版, 手上的整份正好是那一版就不用再问。
  // 还有市场没算完的时候看板只给前几名(照 want 给, 带着 brief 和 pending): 过一会儿再来要
  data.overallWhole = function (ctx, want, version) {
    var key = data.overallKey(ctx), asking = overallAsking.get(key), held = data.overallHeld(ctx);
    if (held && version && held.version === version) return Promise.resolve(held);
    if (asking) return asking;
    function newer(held) {
      return askOverall(ctx, want, held ? held.version : '0').then(function (raw) {
        if (raw.since == null) return raw;
        if (!held) throw new Error('看板给的不是整份');
        return (raw.since === held.version && PB.calc.mergeOverall(held, raw)) || newer(null);       // 合不起来: 整份重新要
      });
    }
    asking = newer(held).then(function (raw) {
      if (raw.version && !raw.brief) {
        overallKept.delete(key);
        overallKept.set(key, raw);
        if (overallKept.size > OVERALL_KEEP) overallKept.delete(overallKept.keys().next().value);
      }
      return raw;
    });
    function done() { overallAsking.delete(key); }
    asking.then(done, done);
    overallAsking.set(key, asking);
    return asking;
  };

  // ---------- 每天全体地址的合计(平台每天净收的手续费) ----------
  // 记住最近几次算完了的回答(看板的手续费走势、复盘页的近几天成交额来回切换时不用重新要),
  // 按"到哪天、几天、这几天各自的数据签名"认: 哪天有了新数据就重新要。
  // 还有日子没算完(pending)的回答不记, 页面过一会儿再来要; 同样的请求还没回来时, 不再发第二个
  var TOTALS_KEEP = 6, totalsDone = new Map(), totalsAsking = null;
  function totalsKey(end, count) {
    return end + '|' + count + '|' + PB.dates.list(end, count).map(function (date) {
      var info = PB.dayInfo(date);
      return info ? info.signature : '';
    }).join(',');
  }
  // 回答里还有没算完的日子, 或者有读不出来的日子(看板照样回 200, 那一天带着 error): 不记 —— 下次再要, 读不出来的那天可能就好了
  data.settledReply = function (reply) {
    return !!reply && !reply.pending && !(reply.days || []).some(function (day) { return day && day.error; });
  };
  data.totals = function (end, count) {
    var key = totalsKey(end, count);
    if (totalsDone.has(key)) {          // 用到的挪到最后, 满了先丢最久没用的
      var kept = totalsDone.get(key);
      totalsDone.delete(key);
      totalsDone.set(key, kept);
      return Promise.resolve(kept);
    }
    if (totalsAsking && totalsAsking.key === key) return totalsAsking.promise;
    var asking = { key: key };
    function finish() { if (totalsAsking === asking) totalsAsking = null; }
    asking.promise = PB.source.totals(end, count).then(function (reply) {
      finish();
      if (data.settledReply(reply)) {
        totalsDone.delete(key);
        totalsDone.set(key, reply);
        if (totalsDone.size > TOTALS_KEEP) totalsDone.delete(totalsDone.keys().next().value);
      }
      return reply;
    }, function (error) { finish(); throw error; });
    totalsAsking = asking;
    return asking.promise;
  };
  // 近 hours 小时的用什么记: 昨天、今天的数据变了, 或者又收盘了一轮(这一段往前挪了一格), 都算换了一份
  function recentKey(hours) {
    var slot = Math.floor((PB.now() - (PB.meta.roundOffset || 0)) / (PB.meta.interval || 300));
    return hours + 'h|' + slot + '|' + totalsKey(PB.today(), 2);
  }
  // 策略页的各轮概况: 和每天的合计一样按"到哪天、几天、这几天各自的数据签名"记住, 还有日子没算完的回答不记。hours: 要滚动近几个小时的
  var ROUNDS_KEEP = 4, roundsDone = new Map(), roundsAsking = null;
  data.rounds = function (end, count, hours) {
    var key = hours ? recentKey(hours) : totalsKey(end, count);
    if (roundsDone.has(key)) {
      var kept = roundsDone.get(key);
      roundsDone.delete(key);
      roundsDone.set(key, kept);
      return Promise.resolve(kept);
    }
    if (roundsAsking && roundsAsking.key === key) return roundsAsking.promise;
    var asking = { key: key };
    function finish() { if (roundsAsking === asking) roundsAsking = null; }
    asking.promise = PB.source.rounds(end, count, hours).then(function (reply) {
      finish();
      if (data.settledReply(reply)) {
        roundsDone.delete(key);
        roundsDone.set(key, reply);
        if (roundsDone.size > ROUNDS_KEEP) roundsDone.delete(roundsDone.keys().next().value);
      }
      return reply;
    }, function (error) { finish(); throw error; });
    roundsAsking = asking;
    return asking.promise;
  };
  // 走势图画到哪一天: 一般到今天(点柱子换日子时, 图不跟着挪); 看的日子比这 count 天还早, 就画到看的那天
  data.trendEnd = function (rangeEnd, today, count) {
    if (!today) return rangeEnd;
    return rangeEnd && rangeEnd < PB.dates.add(today, 1 - count) ? rangeEnd : today;
  };

  // ---------- 拉取数据 ----------
  // 把这几天排进看板的"拉取"队列: 一天一个请求, 按给的先后排(看板在后台照这个顺序一天一天地拉)。
  // 排到一半没排上(比如排队的太多了)就不往下排, 说明原因(已经排上的照样在拉); 不管怎样都马上刷新一次状态, 好显示进度
  data.fetchDays = function (dates) {
    return dates.reduce(function (chain, date) {
      return chain.then(function () { return PB.source.sync(date); });
    }, Promise.resolve()).then(function () {
      PB.toast('已开始拉取, 进度会显示在这里');
    }, function (error) {
      PB.toast(error && error.message ? error.message : String(error), 'bad');
    }).then(function () {
      return data.refreshStatus().catch(function () { /* 服务暂时连不上, 下次刷新状态时再显示 */ });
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

  // 一个地址在区间里每一轮的明细: { available: 有没有逐轮明细(快照里只带了重点地址), rounds, failed: [{ date, error }] }。
  // 哪一天没读出来, 只是那一天缺着(写在 failed 里, 页面说一声、给重试), 别的日子照常 —— 不让一天的失败把整页冲掉
  data.addressRange = function (address, range) {
    var key = address.toLowerCase();
    if (range.rolling && range.rollingDates && range.rollingWindow) {
      var win = range.rollingWindow;
      return mapLimit(range.rollingDates, 3, function (date) {
        return dayWith(date, address).then(function (day) {
          if (day.index && !day.index.has(key)) return { day: day, rows: [] };
          return data.addressDays([address], day).then(function (found) { return { day: day, rows: found.get(key) }; });
        }).catch(function (error) {
          return { date: date, failed: (error && error.message) || String(error) };
        });
      }).then(function (perDay) {
        var rounds = [], available = true, failed = [];
        perDay.forEach(function (entry) {
          if (entry.failed) { failed.push({ date: entry.date, error: entry.failed }); return; }
          if (entry.rows === null) { available = false; return; }
          for (var i = 0; i < entry.rows.length; i++) {
            var joined = PB.calc.join(entry.rows[i], entry.day);
            if (joined.start >= win.first && joined.start < win.end) rounds.push(joined);
          }
        });
        rounds.sort(function (a, b) { return a.start - b.start; });
        return { available: available, rounds: rounds, failed: failed };
      });
    }
    return mapLimit(range.days, 3, function (day) {
      // 榜单里已经知道这一天它没有已结算成交: 直接返回空, 不发 /api/address 请求也不扫库
      if (day.index && !day.index.has(key)) return Promise.resolve([]);
      return data.addressDays([address], day).then(function (found) { return found.get(key); }, function (error) {
        return { failed: (error && error.message) || String(error) };
      });
    }).then(function (perDay) {
      var rounds = [], available = true, failed = [];
      perDay.forEach(function (rows, position) {
        var day = range.days[position];
        if (rows === null) { available = false; return; }
        if (rows && rows.failed) { failed.push({ date: day.date, error: rows.failed }); return; }
        for (var i = 0; i < rows.length; i++) rounds.push(PB.calc.join(rows[i], day));
      });
      return { available: available, rounds: rounds, failed: failed };
    });
  };

  data.round = function (start) { return PB.source.round(start); };

  // 一个地址在 Predict 上的第一笔成交: { state: done(firstTrade: Unix 秒; rough: 以前的版本查的、还没核实) /
  // none(查不到成交) / offline / snapshot / pending(正在查) / busy(同时查的太多) / failed(error, retry 秒后能再查) }。
  // 查准了的(done 且不是 rough)不会再变, 记着, 同一个地址不再问; "查不到成交"的会过期(它可能后来开始交易了),
  // 每次都问看板服务(它在一天以内直接答缓存里的, 不去接口)
  var accountsKnown = new Map();
  data.account = function (address) {
    var key = address.toLowerCase(), known = accountsKnown.get(key);
    if (known) return Promise.resolve(known);
    return PB.source.account(key).then(function (answer) {
      if (answer && answer.state === 'done' && !answer.rough) accountsKnown.set(key, answer);
      return answer;
    });
  };

  // 一个地址的真实活跃天数(Predict 全平台近 days 天 + 当前市场本地已缓存全部天数);
  // 已完成且本地没有 pending 的缓存一分钟, 切换地址/重画页时直接用
  var activityKnown = new Map();
  var ACTIVITY_CACHE_MS = 60 * 1000;
  data.activity = function (address, days, force) {
    var span = days || 30, addr = address.toLowerCase();
    var series = (PB.meta && PB.meta.series) || '', today = PB.today ? PB.today() : '';
    var key = addr + '|' + span + '|' + today + '|' + series;
    var cached = !force && activityKnown.get(key);
    if (cached && Date.now() - cached.at < ACTIVITY_CACHE_MS) return Promise.resolve(cached.answer);
    return PB.source.activity(addr, span).then(function (answer) {
      var ready = answer && answer.platform && (answer.platform.state === 'done' || answer.platform.state === 'snapshot') &&
        !(answer.local && answer.local.pending > 0);
      if (ready) {
        if (activityKnown.size > 200) activityKnown.clear();
        activityKnown.set(key, { at: Date.now(), answer: answer });
      }
      return answer;
    });
  };

  // ---------- 是不是 API 用户 ----------
  // PB.flags: 小写地址 -> 1 是 API 用户 / 0 不是 / 2 平台上查不到这个账户; 没查过的地址不在里面。
  // 标记来自 predict.fun 网站自己的接口: 先由看板服务慢慢查; 它被网站拒绝时, 改由这个页面自己去问;
  // 还是不行, 就只能把在 predict.fun 页面上查到的结果导入进来(右上角"设置"里有分步引导)。
  // 自动查询没开(--no-api-check、只读缓存)时, 页面仍然会问看板服务: 它不去网站查, 只回答已经存着的标记。
  PB.flags = new Map();
  PB.flagInfo = { state: 'off', reason: '', browser: '', known: 0 };
  var ACCOUNT_QUERY = 'query GetPredictAccount($address: Address!) { account(address: $address) { address name } }';
  var API_USER_QUERY = 'query GetIsApiUser($address: Address!) { isApiUser(address: $address) }';
  var flagWaiting = new Map();      // 小写地址 -> 原始写法: 问过了、还没有结果的
  var flagWanted = new Map();       // 小写地址 -> 原始写法: 页面上出现过、想知道标记的(给"复制待查地址"用)
  var flagAsked = new Set();
  // 问过看板、看板上没有它的标记(没查过、也没导入过)的地址: 页面上标"待查"。查到了、导入了就拿掉
  var flagNone = new Set();
  var flagTimer = null, flagBusy = false;
  var browser = { busy: false, strikes: 0 };

  PB.flagOf = function (address) {
    var value = PB.flags.get(address.toLowerCase());
    return value === undefined ? null : value;
  };
  // "待查": 看板上没有这个地址的标记(没查过、也没导入过)。要问过看板才算(没问过的可能看板那边有, 不先标出来);
  // 离线快照里没有标记的都算
  PB.flagUnknown = function (address) {
    var key = address.toLowerCase();
    return !PB.flags.has(key) && (!!PB.meta.snapshot || flagNone.has(key));
  };
  function setFlags(found) {
    var fresh = false;
    Object.keys(found || {}).forEach(function (key) {
      var lower = key.toLowerCase();
      if (PB.flags.get(lower) !== found[key]) fresh = true;
      PB.flags.set(lower, found[key]);
      flagWaiting.delete(lower);
      flagNone.delete(lower);
    });
    if (fresh) PB.emit('flags');
  }
  data.loadFlags = function (summary) {
    if (!summary) return;
    PB.flagInfo.state = summary.state || 'off';
    PB.flagInfo.reason = summary.reason || '';
    PB.flagInfo.known = summary.known || 0;
    // 用户导入的结果: { at: 最近一次导入的时间(秒), count: 现在有几个地址的标记是导入来的 }; 没导入过(或旧版看板)是 null
    PB.flagInfo.imported = summary.imported || null;
    var fresh = false;
    function put(address, value) {
      var lower = address.toLowerCase();
      if (PB.flags.get(lower) !== value) fresh = true;
      PB.flags.set(lower, value);
      flagWaiting.delete(lower);
      flagNone.delete(lower);
    }
    (summary.api || []).forEach(function (address) { put(address, 1); });
    // 看板查明不是 API 用户的(旧版看板不给这一项): 排行榜"只看非 API"刷新以后也筛得出来
    (summary.human || []).forEach(function (address) { put(address, 0); });
    Object.keys(summary.all || {}).forEach(function (key) { put(key, summary.all[key]); });
    if (fresh) PB.emit('flags');
  };
  // 页面上出现过、但还不知道是不是 API 用户的地址, 最近出现的在前(给"复制待查地址"用)
  data.unknownFlags = function () {
    var out = [];
    flagWanted.forEach(function (address, key) { if (!PB.flags.has(key)) out.push(address); });
    return out.reverse();
  };
  function forgetWaiting() {
    flagWaiting.forEach(function (address, key) { flagAsked.delete(key); });
    flagWaiting.clear();
  }
  function scheduleFlags(wait) { if (!flagTimer) flagTimer = setTimeout(askFlags, wait); }
  data.wantFlags = function (addresses) {
    var added = false;
    addresses.forEach(function (address) {
      var key = address.toLowerCase();
      if (PB.flags.has(key)) return;
      flagWanted.delete(key);
      flagWanted.set(key, address);
      if (flagWanted.size > 3000) flagWanted.delete(flagWanted.keys().next().value);
      // 自动查询没开的时候也要问看板服务: 它不会去 predict.fun 查, 但以前查到的、导入过的结果都存在它那里
      if (PB.meta.snapshot || flagAsked.has(key)) return;
      flagAsked.add(key);
      flagWaiting.set(key, address);
      added = true;
    });
    if (added) scheduleFlags(80);
  };
  function askFlags() {
    flagTimer = null;
    if (!flagsLoaded) { scheduleFlags(300); return; }       // 启动时的标记还没读到: 读到了再问缺的
    if (flagBusy || browser.busy || !flagWaiting.size) return;
    flagBusy = true;
    var asking = Array.from(flagWaiting.keys()).slice(-300);
    PB.source.lookupFlags(asking.map(function (key) { return flagWaiting.get(key); })).then(function (reply) {
      flagBusy = false;
      var before = PB.flagInfo.state;
      PB.flagInfo.state = reply.state;
      PB.flagInfo.reason = reply.reason || '';
      setFlags(reply.flags);
      // 问了看板也没有标记的: 标上"待查"(看板正在查的也是待查, 查到了再换)。不让整页重画, 只在画好的地址旁边补上(见 ui.js)
      var none = asking.filter(function (key) { return !PB.flags.has(key) && !flagNone.has(key); });
      none.forEach(function (key) { flagNone.add(key); });
      if (none.length) PB.emit('flagsnone', none);
      if (before !== reply.state) PB.emit('flagstate');
      if (!flagWaiting.size) return;
      if (reply.state === 'blocked') browserLookup();
      else if (reply.state === 'ok' && reply.pending) scheduleFlags(2500);
      else if (reply.state === 'off') {
        // 自动查询没开: 看板服务只回答它已经知道的。问过的地址, 这次打开页面期间不再问(之后导入的结果会直接记到页面里)
        asking.forEach(function (key) { flagWaiting.delete(key); });
        if (flagWaiting.size) scheduleFlags(80);
      } else forgetWaiting();                    // 这些暂时查不了, 以后页面再问到时重试
    }, function () { flagBusy = false; scheduleFlags(15000); });
  }

  // 由浏览器直接去问 predict.fun。查法和节奏跟看板服务一样: 一次一个地址, 每个请求前先歇一下, 同时最多两个。
  function pause(ms) { return new Promise(function (resolve) { setTimeout(resolve, ms); }); }
  function gql(query, address, operation, halted) {
    var attempt = 0;
    function once() {
      return pause(300).then(function () {
        if (halted()) throw new Error('已经停手了');
        var control = window.AbortController ? new AbortController() : null;
        var timer = setTimeout(function () { if (control) control.abort(); }, 15000);
        return fetch(PB.meta.graphql, {
          method: 'POST', mode: 'cors', credentials: 'omit', referrerPolicy: 'no-referrer', cache: 'no-store',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ query: query, variables: { address: address }, operationName: operation }),
          signal: control ? control.signal : undefined
        }).then(function (response) {
          var retry = response.status === 429 || (response.status >= 500 && response.status < 600);
          var after = Number(response.headers.get('Retry-After'));
          return response.text().then(function (body) {
            clearTimeout(timer);
            var json = null, error;
            try { json = JSON.parse(body); } catch (problem) { json = null; }
            if (response.status === 401 || response.status === 403 || (!json && !retry)) {
              error = new Error('predict.fun 拒绝了查询(HTTP ' + response.status + ')');
              error.refused = true;
              throw error;
            }
            var errors = json && Array.isArray(json.errors) ? json.errors : [];
            if (errors.some(function (item) { return /RATE[\s_-]*LIMIT|TOO[\s_-]*MANY[\s_-]*REQUESTS/i.test(((item && item.message) || '') + ' ' + ((item && item.extensions && item.extensions.code) || '')); })) retry = true;
            if (response.ok && json && !errors.length && json.data) return json.data;
            error = new Error('HTTP ' + response.status);
            error.retry = retry;
            error.wait = isFinite(after) && after > 0 ? Math.min(after, 60) * 1000 : 0;
            throw error;
          });
        }, function (problem) {      // 网络不通、超时, 或者浏览器按跨域规则拦下了
          clearTimeout(timer);
          var error = new Error('连不上 predict.fun, 或者它不允许这个页面直接查询');
          error.retry = true;
          error.network = true;
          throw error;
        });
      }).catch(function (error) {
        if (error.refused || !error.retry || attempt >= 2 || halted()) throw error;
        attempt++;
        return pause(Math.max(1000 * Math.pow(2, attempt - 1), error.wait || 0)).then(once);
      });
    }
    return once();
  }
  function browserBlocked() { return Date.now() < PB.store.get('flag-browser-rest', 0); }
  function browserLookup() {
    if (browser.busy || !flagWaiting.size) return;
    if (browserBlocked()) { PB.flagInfo.browser = 'blocked'; forgetWaiting(); PB.emit('flagstate'); return; }
    browser.busy = true;
    PB.flagInfo.browser = 'running';
    PB.emit('flagstate');
    var results = {}, taken = new Set(), stopped = false;
    function halted() { return stopped; }
    function flush() {
      var batch = results;
      results = {};
      if (Object.keys(batch).length) PB.source.saveFlags(batch, 'browser').catch(function () { /* 存不上只是下次还得再查 */ });
    }
    function next() {
      if (stopped) return Promise.resolve();
      var keys = Array.from(flagWaiting.keys()), key = null;
      for (var i = keys.length - 1; i >= 0; i--) if (!taken.has(keys[i])) { key = keys[i]; break; }     // 最近问的先查
      if (key === null) return Promise.resolve();
      taken.add(key);
      var address = flagWaiting.get(key);
      return gql(ACCOUNT_QUERY, address, 'GetPredictAccount', halted).then(function (found) {
        var canonical = found.account && found.account.address;
        if (!PB.isAddress(canonical)) return null;                      // 平台上查不到这个账户
        return gql(API_USER_QUERY, canonical, 'GetIsApiUser', halted).then(function (answer) {
          if (answer.isApiUser === true || answer.isApiUser === false) return answer.isApiUser;
          throw new Error('接口没有返回明确的 true / false');
        });
      }).then(function (value) {
        browser.strikes = 0;
        results[address] = value;
        var found = {};
        found[key] = value === true ? 1 : value === false ? 0 : 2;
        setFlags(found);
        if (Object.keys(results).length >= 10) flush();
      }, function (error) {
        flagWaiting.delete(key);
        flagAsked.delete(key);
        if (stopped) return;
        browser.strikes += 1;
        if (error.refused || browser.strikes >= 2) {                    // 不让查就停手, 半小时内不再试
          stopped = true;
          PB.flagInfo.browserReason = error.message || '';
          PB.store.set('flag-browser-rest', Date.now() + 30 * 60000);
        }
      }).then(next);
    }
    Promise.all([next(), next()]).then(function () {
      flush();
      browser.busy = false;
      PB.flagInfo.browser = stopped ? 'blocked' : 'ok';
      if (stopped) forgetWaiting();
      PB.emit('flagstate');
      if (!stopped && flagWaiting.size) scheduleFlags(500);
    });
  }

  // 导入在别处查到的结果。认几种写法: predict.fun 页面上那段查询代码导出的 CSV(表头里有"地址"和"API用户"两列);
  // 看板自己导出的全部地址 CSV(表头"地址 … API用户标记", 开头 # 起头的说明行跳过, 值是 是 / 否 / 查不到账户 / 未查);
  // 每行一个"地址 是/否"; JSON(地址 -> true/false, 或 [{address, isApiUser}])。
  // 返回 { results, skipped, unanswered }: skipped 是没看懂的行数; unanswered 是地址没问题、但那一次没查出结果的
  // (查询代码把出错、中途停下的也列在 CSV 里), 这些不算写错, 回去再查一次就行。
  var NO_ANSWER = {};
  data.parseFlags = function (text) {
    var results = {}, skipped = 0, unanswered = 0;
    function verdict(value) {
      if (value === true || value === false || value === null) return value;
      var word = String(value == null ? '' : value).trim().toLowerCase();
      if (['是', 'yes', 'y', 'true', '1', 'api'].indexOf(word) >= 0) return true;
      if (['否', '不是', 'no', 'n', 'false', '0'].indexOf(word) >= 0) return false;
      if (['未找到', '查不到', '查不到账户', '平台上查不到', '没有账户', 'null', 'none'].indexOf(word) >= 0) return null;
      if (['错误', '已停止', '未知', '等待查询', '查询中', '未查', 'error', 'unknown'].indexOf(word) >= 0) return NO_ANSWER;
      return undefined;
    }
    function put(address, value) {
      address = String(address == null ? '' : address).trim().replace(/^'/, '');
      var answer = verdict(value);
      if (!PB.isAddress(address) || answer === undefined) skipped++;
      else if (answer === NO_ANSWER) unanswered++;
      else results[address] = answer;
    }
    text = String(text || '').replace(/^\uFEFF/, '').trim();
    if (/^[\[{]/.test(text)) {
      try {
        var parsed = JSON.parse(text);
        if (Array.isArray(parsed)) parsed.forEach(function (item) { if (item) put(item.address || item['地址'], 'isApiUser' in item ? item.isApiUser : 'api' in item ? item.api : item['API用户']); });
        else Object.keys(parsed).forEach(function (key) { put(key, parsed[key]); });
        return { results: results, skipped: skipped, unanswered: unanswered };
      } catch (error) { /* 不是 JSON, 按文本处理 */ }
    }
    function cells(line) {
      if (line.indexOf('"') < 0) {
        // 有逗号的按逗号分, 空的格子留着(不然后面的列会错位, 比如昵称是空的); 没有逗号的("地址 是")按空白、分号分
        if (/[,，]/.test(line)) return line.split(/[,，]/).map(function (item) { return item.trim(); });
        return line.split(/[\s;|；]+/).filter(Boolean);
      }
      var out = [], cell = '', quoted = false;
      for (var i = 0; i < line.length; i++) {
        var ch = line[i];
        if (quoted) {
          if (ch === '"' && line[i + 1] === '"') { cell += '"'; i++; } else if (ch === '"') quoted = false; else cell += ch;
        } else if (ch === '"') quoted = true;
        else if (ch === ',') { out.push(cell); cell = ''; } else cell += ch;
      }
      out.push(cell);
      return out.map(function (item) { return item.trim(); });
    }
    var addressAt = -1, flagAt = -1, first = true;
    text.split(/\r?\n/).forEach(function (line) {
      if (!line.trim() || /^\s*#/.test(line)) return;      // 空行、导出文件开头的说明行
      var row = cells(line);
      if (first) {
        first = false;
        row.forEach(function (name, index) {
          var label = name.replace(/\s+/g, '').toLowerCase();
          if (label === '地址' || label === 'address') addressAt = index;
          if (['api用户', 'api用户标记', '是不是api用户', 'isapiuser', 'api'].indexOf(label) >= 0) flagAt = index;
        });
        if (addressAt >= 0 && flagAt >= 0) return;      // 这一行是表头
        addressAt = flagAt = -1;
      }
      if (addressAt >= 0) put(row[addressAt], row[flagAt]);
      else put(row[0], row[row.length - 1]);
    });
    return { results: results, skipped: skipped, unanswered: unanswered };
  };

  // 在 predict.fun 页面上手动查用的代码: 把待查的地址填进查询代码里留好的位置, 得到可以直接粘贴到控制台的一段。
  // 这段文字是要当代码运行的, 所以只放写法合法的地址(0x + 40 位十六进制), 别的一律不放; 重复的只留第一个。
  var SCRIPT_SLOT = '/*@ADDRESSES@*/';
  data.flagScript = function (template, addresses) {
    if (typeof template !== 'string' || template.split(SCRIPT_SLOT).length !== 2) throw new Error('查询代码不完整, 请刷新页面再试');
    var seen = new Set(), list = [];
    (addresses || []).forEach(function (address) {
      var written = String(address), key = written.toLowerCase();
      if (!PB.isAddress(written) || seen.has(key)) return;
      seen.add(key);
      list.push("'" + written + "'");
    });
    return { code: template.replace(SCRIPT_SLOT, function () { return list.join(', '); }), count: list.length };
  };
  // 看板是不是用明文 http、从别的机器打开的: 这样的页面, 网络上经过的人能把查询代码换掉, 引导里要另外警告。
  // 本机(localhost、*.localhost、127.x.x.x、::1)不经过网络, 不算; https 和离线快照(file:)也不算。
  data.sentInTheClear = function (protocol, hostname) {
    if (protocol !== 'http:') return false;
    var host = String(hostname || '').toLowerCase().replace(/^\[|\]$/g, '').replace(/\.$/, '');
    if (host === 'localhost' || /\.localhost$/.test(host) || host === '::1') return false;
    return !/^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host);
  };
  // 一批一批(每批 1000 个)存进看板, 一批存完再存下一批; onProgress(存好了几个, 一共几个): 几万个地址要存一会儿, 给页面报进度。
  // saved: 存好了的(地址 -> 存的值, 一个 Map, 由调用的地方留着): 每存好一批就记进去、先在页面上用上(不等全部存完);
  // 中途哪一批没存上就停下报错, 再调一次只存还没存好的(或者值改了的)。全部存完再向看板要一次概况(要不到也不要紧)
  data.importFlags = function (results, onProgress, saved) {
    saved = saved || new Map();
    var keys = Object.keys(results), chunks = [];
    var todo = keys.filter(function (key) { return !(saved.has(key) && saved.get(key) === results[key]); });
    for (var i = 0; i < todo.length; i += 1000) chunks.push(todo.slice(i, i + 1000));
    function stored() { return keys.filter(function (key) { return saved.has(key) && saved.get(key) === results[key]; }).length; }
    return chunks.reduce(function (chain, chunk) {
      return chain.then(function () {
        var part = {}, found = {};
        chunk.forEach(function (key) { part[key] = results[key]; });
        return PB.source.saveFlags(part, 'import').then(function () {
          chunk.forEach(function (key) {
            saved.set(key, results[key]);
            found[key] = results[key] === true ? 1 : results[key] === false ? 0 : 2;
          });
          setFlags(found);
          PB.flagInfo.known = Math.max(PB.flagInfo.known, PB.flags.size);
          if (onProgress) onProgress(stored(), keys.length);
        });
      });
    }, Promise.resolve()).then(function () {
      return PB.source.flags().then(function (summary) {
        data.loadFlags(summary);
        PB.flagInfo.known = Math.max(PB.flagInfo.known, PB.flags.size);
      }, function () {}).then(function () { return keys.length; });
    });
  };

  // 导出全部地址(/api/addresses 的回答)拆成页面要用的几样:
  // unchecked: 还没查过的地址(参与轮数多的在前, 看板已经排好), rows: 每个地址一个对象, 下载 CSV 用。
  // 页面上后来才知道标记的(自动查到的、刚导入的)也算查过了: 以看板这边和页面手里的, 哪个知道算哪个
  data.addressExport = function (reply) {
    var fields = (reply && reply.fields) || [], at = {};
    fields.forEach(function (name, index) { at[name] = index; });
    var rows = [], unchecked = [];
    ((reply && reply.rows) || []).forEach(function (line) {
      var address = String(line[at.address] || ''), key = address.toLowerCase();
      if (!PB.isAddress(address)) return;
      var flag = line[at.flag] == null && PB.flags.has(key) ? PB.flags.get(key) : line[at.flag];
      rows.push({ address: address, flag: flag == null ? null : flag, days: line[at.days], rounds: line[at.rounds], pnl: line[at.pnl], last: line[at.last] });
      if (flag == null) unchecked.push(address);
    });
    return { rows: rows, unchecked: unchecked };
  };

  // ---------- 昵称 ----------
  data.wantNames = function (addresses) {
    data.wantFlags(addresses);
    if (!PB.meta.online) return;
    if (!namesLoaded) { namesLater.push.apply(namesLater, addresses); return; }     // 启动时的昵称还没读到: 读到了再看缺哪些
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
  // 显示用的名字: 自己起的名字(备注名, 或者观察列表里旧版本留下的标签)优先, 其次是平台昵称
  PB.nameOf = function (address) {
    return PB.remarkOf(address) || PB.names.get(address.toLowerCase()) || '';
  };
  // 自己起的名字(不算平台昵称): 备注名; 没有的话是观察列表里旧版本留下的标签。改名字的输入框里填的就是它
  PB.remarkOf = function (address) {
    var remark = PB.remarks.get(address), item = remark ? null : PB.watch.get(address);
    return remark || (item && item.label) || '';
  };
  // 搜索框用: 自己起的名字和平台昵称都能搜到(小写; 两样之间隔一个换行, 搜的字不会跨过去)
  PB.nameText = function (address) {
    return (PB.remarkOf(address) + '\n' + (PB.names.get(address.toLowerCase()) || '')).toLowerCase();
  };
  // 有没有设置过备注(备注名, 或者观察列表里的观察备注)
  PB.hasRemark = function (address) {
    if (PB.remarkOf(address)) return true;
    var item = PB.watch.get(address);
    return !!(item && (item.note || '').trim());
  };
  // 全部设置过备注的地址(去重): 备注名(remarks.json) ∪ 观察列表里带备注或旧标签的地址
  PB.remarkEntries = function () {
    var map = Object.create(null), out = [];
    function ensure(address) {
      var key = String(address || '').toLowerCase();
      if (!PB.isAddress(key)) return null;
      if (!map[key]) {
        map[key] = { key: key, address: address, remark: '', note: '', watched: false, item: null };
        out.push(map[key]);
      }
      return map[key];
    }
    PB.remarks.each(function (name, key) {
      var entry = ensure(key);
      if (entry) entry.remark = name;
    });
    PB.watch.items.forEach(function (item) {
      var remark = PB.remarkOf(item.address), note = (item.note || '').trim();
      if (!remark && !note) return;
      var entry = ensure(item.address);
      if (!entry) return;
      entry.address = item.address;
      entry.remark = remark;
      entry.note = item.note || '';
      entry.watched = true;
      entry.item = item;
    });
    out.forEach(function (entry) {
      if (entry.watched) return;
      var item = PB.watch.get(entry.key);
      if (item) {
        entry.address = item.address;
        entry.watched = true;
        entry.item = item;
        entry.note = item.note || '';
      }
    });
    return out;
  };
  // 改一个地址的名字(各处改名字都走这里): 改的是备注名, 不会因此加入观察列表。
  // 留空 = 不要名字了: 观察列表里旧版本留下的标签也一起清掉, 免得它又显示出来。
  // 返回保存的 Promise: 都存上了是 true; 有没存上的是 false(没存上的那边会说原因); 本来就是这样、不用改是 null
  PB.rename = function (address, name) {
    name = tidyName(name);
    var item = PB.watch.get(address), jobs = [PB.remarks.set(address, name)];
    if (!name && item && item.label) jobs.push(PB.watch.update(address, { label: '' }));
    return Promise.all(jobs).then(function (results) {
      return results.indexOf(false) >= 0 ? false : results.indexOf(true) >= 0 ? true : null;
    });
  };
  // 这个地址在 Predict 网站上的主页。一律用地址, 不用平台昵称(昵称能改, 还可能带空格和符号)
  PB.profileUrl = function (address) { return 'https://predict.fun/zh-cn/portfolio/' + encodeURIComponent(address); };

  // ---------- 备注名 ----------
  // 名字的整理和看板一样: 两头的空白去掉、中间连着的空白并成一个空格, 最多 40 个字(按字符数, 一个表情也算一个)
  var SPACES = /[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\u001c-\u001f]+/;
  function tidyName(text) {
    var words = String(text == null ? '' : text).split(SPACES).filter(Boolean).join(' ');
    return Array.from(words).slice(0, 40).join('');
  }
  data.tidyName = tidyName;
  // 批量导入备注名解析器: 兼容 remarks.json、watchlist.json、对象映射、导出 CSV(含 # 注释和表头)、
  // 以及每行 "地址 备注名" / "地址,备注名" / "备注名 地址" / "地址:备注名" 等常见写法。
  // 重复地址后者覆盖前者, 不含备注名的裸地址记在 noName 里, 无法识别的行记在 bad 里。
  function splitDelimLine(line, sep) {
    var cols = [], cur = '', quoted = false;
    for (var i = 0; i < line.length; i++) {
      var ch = line[i];
      if (quoted) {
        if (ch === '"') {
          if (line[i + 1] === '"') { cur += '"'; i++; }
          else quoted = false;
        } else cur += ch;
      } else if (ch === '"' && !cur.trim()) {
        quoted = true;
      } else if (ch === sep) {
        cols.push(cur);
        cur = '';
      } else {
        cur += ch;
      }
    }
    cols.push(cur);
    return cols;
  }
  PB.parseRemarkImport = function (text) {
    var byKey = Object.create(null), order = [], bad = 0, noName = 0, dup = 0;
    text = String(text == null ? '' : text).replace(/^\uFEFF/, '').trim();
    if (!text) return { entries: [], bad: 0, noName: 0, dup: 0 };
    function add(address, rawName, strictString) {
      address = typeof address === 'string' ? address.trim().replace(/^'/, '') : '';
      if (!PB.isAddress(address)) { bad++; return; }
      if (strictString) {
        if (rawName == null || rawName === '') { noName++; return; }
        if (typeof rawName !== 'string') { bad++; return; }
      }
      var name = tidyName(rawName);
      if (!name) { noName++; return; }
      var key = address.toLowerCase();
      if (byKey[key]) {
        dup++;
        byKey[key].name = name;
        byKey[key].address = address;
      } else {
        byKey[key] = { address: address, key: key, name: name };
        order.push(byKey[key]);
      }
    }
    function pickObjName(entry) {
      if (typeof entry.remark === 'string' && tidyName(entry.remark)) return entry.remark;
      if (typeof entry.label === 'string' && tidyName(entry.label)) return entry.label;
      if (typeof entry.name === 'string' && tidyName(entry.name)) return entry.name;
      if (entry.remark != null && typeof entry.remark !== 'string') return entry.remark;
      if (entry.label != null && typeof entry.label !== 'string') return entry.label;
      if (entry.name != null && typeof entry.name !== 'string') return entry.name;
      return '';
    }
    if (text[0] === '{' || text[0] === '[') {
      try {
        var parsed = JSON.parse(text);
        if (Array.isArray(parsed)) {
          parsed.forEach(function (entry) {
            if (!entry || typeof entry !== 'object') { bad++; return; }
            add(entry.address, pickObjName(entry), true);
          });
          return { entries: order, bad: bad, noName: noName, dup: dup };
        }
        if (parsed && typeof parsed === 'object') {
          if (parsed.names && typeof parsed.names === 'object' && !Array.isArray(parsed.names)) {
            Object.keys(parsed.names).forEach(function (addr) { add(addr, parsed.names[addr], true); });
            return { entries: order, bad: bad, noName: noName, dup: dup };
          }
          if (Array.isArray(parsed.items)) {
            parsed.items.forEach(function (entry) {
              if (!entry || typeof entry !== 'object') { bad++; return; }
              add(entry.address, pickObjName(entry), true);
            });
            return { entries: order, bad: bad, noName: noName, dup: dup };
          }
          var keys = Object.keys(parsed);
          if (keys.some(function (k) { return PB.isAddress(k); })) {
            keys.forEach(function (addr) { add(addr, parsed[addr], true); });
            return { entries: order, bad: bad, noName: noName, dup: dup };
          }
        }
      } catch (error) { /* 不是 JSON, 按行解析 */ }
    }
    var ADDR_RE = /0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g;
    var HEADER_RE = /^"?(地址|钱包|序号|排名|备注|名称|address|wallet|addr|index|rank|#)/i;
    var headerAddrAt = -1, headerNameAt = -1, headerDelim = '';
    function cleanCell(raw) {
      return String(raw == null ? '' : raw).trim().replace(/^'/, '');
    }
    text.split(/\r?\n/).forEach(function (rawLine) {
      var line = rawLine.trim();
      if (!line || line[0] === '#') return;
      var found = line.match(ADDR_RE);
      if (!found) {
        var hDelim = line.indexOf('\t') >= 0 ? '\t' : line.indexOf(',') >= 0 ? ',' : line.indexOf(';') >= 0 ? ';' : '';
        if (hDelim && headerAddrAt < 0) {
          var hCols = splitDelimLine(line, hDelim);
          var aIdx = -1, nIdx = -1;
          for (var hi = 0; hi < hCols.length; hi++) {
            var lbl = hCols[hi].replace(/\s+/g, '').toLowerCase();
            if (aIdx < 0 && (lbl === '地址' || lbl === '钱包' || lbl === 'address' || lbl === 'wallet' || lbl === 'addr')) aIdx = hi;
            if (nIdx < 0 && (lbl === '备注名' || lbl === '备注' || lbl === '名称' || lbl === 'remark' || lbl === 'label' || lbl === 'name')) nIdx = hi;
          }
          if (aIdx >= 0 && nIdx >= 0) { headerAddrAt = aIdx; headerNameAt = nIdx; headerDelim = hDelim; return; }
        }
        if (!HEADER_RE.test(line)) bad++;
        return;
      }
      if (found.length > 1) { noName += found.length; return; }
      var addr = found[0], rawName = '', matchedDelim = false;
      var delim = headerDelim && line.indexOf(headerDelim) >= 0
        ? headerDelim
        : (line.indexOf('\t') >= 0 ? '\t' : line.indexOf(',') >= 0 ? ',' : line.indexOf(';') >= 0 ? ';' : '');
      if (delim) {
        var cols = splitDelimLine(line, delim);
        var idx = -1;
        for (var c = 0; c < cols.length; c++) {
          var cellAddr = cleanCell(cols[c]);
          if (PB.isAddress(cellAddr) && cellAddr.toLowerCase() === addr.toLowerCase()) { idx = c; break; }
        }
        if (idx >= 0) {
          matchedDelim = true;
          if (headerAddrAt === idx && headerNameAt >= 0 && headerNameAt < cols.length && headerNameAt !== idx) {
            var namedCell = cols[headerNameAt].trim();
            if (namedCell && !PB.isAddress(cleanCell(namedCell))) rawName = namedCell;
          } else {
            var nextCell = idx + 1 < cols.length ? cols[idx + 1].trim() : '';
            var prevCell = idx > 0 ? cols[idx - 1].trim() : '';
            if (nextCell && !PB.isAddress(cleanCell(nextCell))) rawName = nextCell;
            else if (idx + 1 >= cols.length && prevCell && !/^\d+$/.test(prevCell) && !PB.isAddress(cleanCell(prevCell))) rawName = prevCell;
          }
        }
      }
      if (!matchedDelim) {
        var pos = line.indexOf(addr);
        var after = line.slice(pos + 42).replace(/^[\s,;\t:=：\-—–|]+/, '').replace(/^["']|["']$/g, '').trim();
        var before = line.slice(0, pos).replace(/[\s,;\t:=：\-—–|]+$/, '').replace(/^\d+[.)、\s]+/, '').replace(/^["']|["']$/g, '').trim();
        rawName = after || before;
      }
      add(addr, rawName, false);
    });
    return { entries: order, bad: bad, noName: noName, dup: dup };
  };
  // 把 {小写地址: 名字} 的改动套到 names 上: 空的名字 = 删掉
  function applyNames(names, changes) {
    Object.keys(changes || {}).forEach(function (key) {
      var name = tidyName(changes[key]);
      key = key.toLowerCase();
      if (!PB.isAddress(key)) return;
      if (name) names[key] = name; else delete names[key];
    });
    return names;
  }

  // 自己给地址起的名字, 和观察列表分开存: 起了名字不用加入观察列表, 能给很多地址起名字。
  // 改动先显示出来, 排队保存, 一次只发一个请求; 发的是"这几个地址改成什么"(空的名字 = 不要了), 不是整份:
  // 两个页面各改各的地址互不覆盖, 改同一个地址的后存的算数。看板每次交回存好以后的整份, 页面换成那一份
  // (顺便看到别的页面刚改的)。没存上(断网、登录失效、磁盘满了): 还没存上的改动都作废, 回到看板上的那一份, 并说一声。
  // 每一步改动返回一个 Promise: 存上了是 true; 没存上是 false; 本来就是这样、不用改是 null。
  PB.remarks = {
    confirmed: {},      // 看板确认过的: 小写地址 -> 名字
    shown: {},          // 显示用的: confirmed 依次套上还没存上的改动
    ops: [],            // 还没存上的改动: [{ changes: {小写地址: 名字}, done }]
    saving: false,
    pending: true,
    failed: null,       // 启动时没读出来的原因。存的是改动不是整份, 照样能改; 存上一次就换成看板上的整份
    generation: 0,      // 看板确认过的那一份换过几次(存上一次加一): 启动时在后台读的那份, 读的时候存上过的就不用了
    load: function (names) {
      this.pending = false;
      this.failed = null;
      this.confirmed = applyNames({}, names);
      this.generation++;
      this.show();
    },
    fail: function (reason) {
      this.load({});
      this.failed = reason;
    },
    // 重新读一次(启动时没读出来的话): 正在存的时候不读, 存完看板会交回整份
    reload: function () {
      var self = this;
      return PB.source.remarks().then(function (saved) {
        if (!validRemarks(saved)) throw new Error('看板回答的备注名格式不对');
        if (!self.failed || self.saving || self.ops.length) return;
        self.load(saved.names);
        PB.emit('names');
        PB.emit('remarks');
      });
    },
    show: function () {
      var shown = Object.assign({}, this.confirmed);
      this.ops.forEach(function (op) { applyNames(shown, op.changes); });
      this.shown = shown;
    },
    get: function (address) {
      var key = String(address || '').toLowerCase();
      return Object.prototype.hasOwnProperty.call(this.shown, key) ? this.shown[key] : '';
    },
    // 每一个起了名字的地址: fn(名字, 小写地址)
    each: function (fn) {
      var shown = this.shown;
      Object.keys(shown).forEach(function (key) { fn(shown[key], key); });
    },
    set: function (address, name) {
      var changes = {};
      changes[String(address || '').toLowerCase()] = name;
      return this.change(changes);
    },
    // 一次改好几个: {地址: 名字}
    change: function (changes) {
      var self = this, wanted = {}, any = false;
      Object.keys(changes || {}).forEach(function (address) {
        var key = address.toLowerCase(), name = tidyName(changes[address]);
        if (!PB.isAddress(key) || self.get(key) === name) return;
        wanted[key] = name;
        any = true;
      });
      if (!any) return Promise.resolve(null);
      var op = { changes: wanted, done: null };
      var promise = new Promise(function (resolve) { op.done = resolve; });
      this.ops.push(op);
      this.show();
      PB.emit('names');
      this.flush();
      return promise;
    },
    flush: function () {
      var self = this;
      if (this.saving || !this.ops.length) return;
      this.saving = true;
      var sending = this.ops.slice(), changes = {};
      sending.forEach(function (op) { Object.assign(changes, op.changes); });
      PB.source.saveRemarks(changes).then(function (saved) {
        if (!validRemarks(saved)) {
          // 不知道存上没有: 改动留着(再存一次同样的名字也没关系), 过几秒再试; 显示的还是改好的样子
          self.failed = '保存备注名时看板的回答格式不对';
          PB.toast('备注名保存时看板的回答不对, 不知道存上没有: 几秒后再存一次', 'bad', 6000);
          self.retryLater = true;
          return;
        }
        self.ops = self.ops.slice(sending.length);
        self.load(saved.names);
        sending.forEach(function (op) { op.done(true); });
      }, function (error) {
        var dropped = self.ops;
        self.ops = [];
        self.show();
        PB.toast('备注名没保存上, 已经恢复成保存前的样子: ' + (error && error.message || '原因不明'), 'bad');
        dropped.forEach(function (op) { op.done(false); });
      }).then(function () {
        self.saving = false;
        PB.emit('names');
        if (self.retryLater) {
          self.retryLater = false;
          setTimeout(function () { self.flush(); }, 5000);
          return;
        }
        self.flush();
      });
    }
  };

  // ---------- 观察列表 ----------
  // 一次加进来好几个(粘贴、导入): 不在列表里的加到后面; 已经在的只更新填了的标签和备注。返回新的列表和加了、改了几个
  function mergeWatch(items, found, now) {
    var merged = items.slice(), index = {}, added = 0, updated = 0;
    merged.forEach(function (item, position) { index[item.address.toLowerCase()] = position; });
    found.forEach(function (entry) {
      var key = entry.address.toLowerCase();
      if (index[key] == null) {
        index[key] = merged.length;
        merged.push({ address: entry.address, label: entry.label || '', note: entry.note || '', addedAt: now });
        added++;
      } else if (entry.label || entry.note) {
        var old = merged[index[key]];
        // keepNote: 已经在观察的地址, 自己写过的观察备注不换掉(钱包研究里批量加的, 只给还没写备注的补一条)
        var note = entry.note && !(entry.keepNote && old.note) ? entry.note : old.note;
        var label = entry.label || old.label;
        if (note === old.note && label === old.label) return;
        merged[index[key]] = Object.assign({}, old, { label: label, note: note });
        updated++;
      }
    });
    return { items: merged, added: added, updated: updated };
  }

  // 改动先显示出来, 同时排队保存, 一次只发一个保存请求(连着点几下也不会乱序):
  //   confirmed / revision 是看板确认过的那一份和它的版本号; ops 是还没存上的改动, 每一步是"对列表做什么"的一个函数;
  //   页面上显示的(items)是 confirmed 依次套上 ops。存的时候把显示的这一份连同 revision 发过去:
  //   - 存上了: 换成看板给的那一份;
  //   - 别的页面刚存过(409): 换成看板现在的那一份, 把这几步改动在它上面重新做一遍再存 ——
  //     两个页面各改各的地址, 两边的改动都留得下来; 重来 3 次还是被抢先, 就放弃这几步, 显示看板上最新的那一份;
  //   - 别的原因没存上(断网、登录失效、磁盘满了): 还没存上的改动都作废, 页面回到看板确认过的那一份, 并说一声。
  // 每一步改动返回一个 Promise: 存上了是 true; 没存上、或者根本不用改是 false。
  PB.watch = {
    items: [],
    map: new Map(),
    confirmed: [],
    revision: null,
    ops: [],
    saving: false,
    removed: null,      // 最近一次移除的 { items, at }: 观察列表页给"撤销"用
    // 启动时没读出来的原因。这时页面上的列表是空的, 不是真的: 不许改 —— 一存, 看板上存着的整份就被这份空的换掉了
    failed: null,
    // 启动时还没读到(页面先画出来了, 在后台读): 也不许改, 道理一样
    pending: true,
    load: function (items, revision) {
      this.failed = null;
      this.pending = false;
      this.confirmed = (items || []).slice();
      this.revision = revision == null ? null : revision;
      this.show();
    },
    fail: function (reason) {
      this.load([], null);
      this.failed = reason;
    },
    // 存的时候看板的回答坏了: 不知道存上没有。先不让再改(写保护), 还没存上的改动留着, 重新读到列表以后在它上面接着存
    lost: function (reason) {
      this.failed = reason;
      this.show();
    },
    // 重新读一次; 读到了发 'watch'
    reload: function () {
      var self = this;
      return PB.source.watchlist().then(function (saved) {
        if (!data.validWatch(saved)) {
          var bad = new Error(WATCH_BAD_REPLY);
          if (self.failed) self.failed = bad.message;
          throw bad;
        }
        if (self.failed) {
          self.load(saved.items, saved.revision);
          PB.emit('watch');
          self.flush();          // 出错前还没存上的改动, 在新读到的列表上接着存
        }
      }, function (error) {
        if (self.failed) self.failed = (error && error.message) || String(error);
        throw error;
      });
    },
    blocked: function () {
      if (this.pending) {
        PB.toast('观察列表还在读取, 稍等一下再改', 'bad', 4000);
        return true;
      }
      if (!this.failed) return false;
      PB.toast('观察列表还没读出来(' + this.failed + '), 先不能改, 免得把看板上存着的列表冲掉。到"观察列表"页点"重新读取"', 'bad', 8000);
      return true;
    },
    show: function () {
      var items = this.confirmed;
      this.ops.forEach(function (op) { items = op.apply(items); });
      this.items = items;
      this.map = new Map();
      for (var i = 0; i < items.length; i++) this.map.set(items[i].address.toLowerCase(), items[i]);
    },
    has: function (address) { return this.map.has(address.toLowerCase()); },
    get: function (address) { return this.map.get(address.toLowerCase()) || null; },
    addresses: function () { return this.items.map(function (item) { return item.address; }); },
    change: function (apply) {
      if (this.blocked()) return Promise.resolve(false);
      var op = { apply: apply, done: null };
      var promise = new Promise(function (resolve) { op.done = resolve; });
      this.ops.push(op);
      this.show();
      PB.emit('watch');
      this.flush();
      return promise;
    },
    flush: function () {
      var self = this;
      if (this.saving || !this.ops.length || this.failed || this.pending) return;     // 列表没读对的时候不存: 读到了再存
      this.saving = true;
      var tries = 0;
      function attempt() {
        var sending = self.ops.slice();
        return PB.source.saveWatchlist(self.items, self.revision).then(function (saved) {
          if (!data.validWatch(saved)) {
            // 不知道存上没有: 改动留着(不算失败), 先不让再改, 去重新读一次; 读到了在新列表上接着存
            self.lost('保存观察列表时看板的回答格式不对, 不知道存上没有');
            PB.toast('观察列表保存时看板的回答不对, 不知道存上没有: 正在重新读取, 读到了接着存', 'bad', 8000);
            self.reload().catch(function () { PB.emit('watch'); });
            return;
          }
          self.ops = self.ops.slice(sending.length);
          self.load(saved.items, saved.revision);
          sending.forEach(function (op) { op.done(true); });
        }, function (error) {
          var latest = error && error.status === 409 ? error.data : null;
          if (latest && Array.isArray(latest.items) && tries < 3) {
            tries++;
            self.load(latest.items, latest.revision);      // 在看板现在的那一份上, 把还没存上的改动重新做一遍
            PB.emit('watch');
            return attempt();
          }
          var dropped = self.ops;
          self.ops = [];
          if (latest && Array.isArray(latest.items)) {
            self.load(latest.items, latest.revision);
            PB.toast('观察列表一直在被别的页面修改, 这次的改动没保存上; 现在显示的是看板上最新的列表', 'bad');
          } else {
            self.show();
            PB.toast('观察列表没保存上, 已经恢复成保存前的样子: ' + (error && error.message || '原因不明'), 'bad');
          }
          dropped.forEach(function (op) { op.done(false); });
        });
      }
      attempt().then(function () {
        self.saving = false;
        PB.emit('watch');
        self.flush();
      });
    },
    add: function (address, label, note) {
      if (this.has(address)) return this.update(address, { label: label || this.get(address).label, note: note || this.get(address).note });
      if (this.items.length >= 300) { PB.toast('观察列表最多 300 个地址', 'bad'); return Promise.resolve(false); }
      var now = Math.round(Date.now() / 1000), entry = { address: address, label: label || '', note: note || '' };
      this.removed = null;
      return this.change(function (items) { return mergeWatch(items, [entry], now).items; });
    },
    // 一次加好几个: 返回 { added, updated, saved }(saved 是保存的 Promise); 超过 300 个时不加, 返回 null
    merge: function (found) {
      if (this.blocked()) return null;
      var now = Math.round(Date.now() / 1000), result = mergeWatch(this.items, found, now);
      if (result.items.length > 300) { PB.toast('观察列表最多 300 个地址', 'bad'); return null; }
      if (result.added) this.removed = null;
      var saved = result.added || result.updated ? this.change(function (items) { return mergeWatch(items, found, now).items; }) : Promise.resolve(false);
      return { added: result.added, updated: result.updated, saved: saved };
    },
    remove: function (address) {
      var key = address.toLowerCase(), item = this.get(address);
      if (!item) return Promise.resolve(false);
      this.removed = { items: [item], at: Date.now() };
      return this.change(function (items) { return items.filter(function (entry) { return entry.address.toLowerCase() !== key; }); });
    },
    // 把移除的加回来(撤销): 已经在列表里的不重复加
    restore: function (list) {
      this.removed = null;
      return this.change(function (items) {
        var present = new Set(items.map(function (item) { return item.address.toLowerCase(); }));
        return items.concat(list.filter(function (item) { return !present.has(item.address.toLowerCase()); }));
      });
    },
    toggle: function (address) { return this.has(address) ? this.remove(address) : this.add(address); },
    update: function (address, patch) {
      var key = address.toLowerCase();
      return this.change(function (items) {
        return items.map(function (item) { return item.address.toLowerCase() === key ? Object.assign({}, item, patch) : item; });
      });
    }
  };
  PB.watch.merged = mergeWatch;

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
    // 铸造的本金: 卖出的份额比买入的多时(先把 1 USDT 铸造成一对 Up + Down 再卖出去, 多是做市地址), 多卖的那部分是 1 USDT 一份铸造的。
    // 份额和金额都是百万分之一, 一份正好 1 USDT。这一行是几天合起来的话各天之间会互相抵掉一些(所以是下限); 一天一天算的见 Range.prototype.stakeOf
    minted: function (row) { var R = PB.R; return Math.max(0, row[R.sell_shares_a] - row[R.buy_shares_a], row[R.sell_shares_b] - row[R.buy_shares_b]); },
    // 投入(算 ROI 用): 买入花掉的钱 + 铸造的本金(绝大多数地址没有铸造, 投入就是买入额)
    invested: function (row) { return calc.buy(row) + calc.minted(row); },
    // ROI: 净盈亏 ÷ 投入, 投进去的钱赚(亏)了百分之几; 没有投入的(一笔买入都没有, 也没有多卖)是 null
    roi: function (row) { var put = calc.invested(row); return put > 0 ? row[PB.R.pnl] / put : null; },
    // 净盈亏 ÷ 投入(投入不是正数的是 null): 汇总页这类已经有合计的地方用
    roiOf: function (pnl, invested) { return invested > 0 ? pnl / invested : null; },
    // 挂单占比 = 1 − 主动吃单占比(和 takerVolume 一个口径: 一笔主动吃单都没有的正好是 100%)
    makerShare: function (row) { var volume = calc.volume(row); return volume ? (volume - calc.takerVolume(row)) / volume : null; },
    // 有主动吃单的轮数: 看板一轮一轮数的(服务端 STYLE_FIELDS 的 taker_rounds, 四舍五入差出来的几个百万分之一不算);
    // 以前导出的快照里没有这一列: null
    takerRounds: function (row) {
      var at = PB.R.taker_rounds;
      return at == null || row[at] == null ? null : row[at];
    },
    // 主动吃单的成交额(百万分之一 USDT): 成交额 − 挂单成交额。一轮主动吃单都没有的是 0(各轮四舍五入差出来的几个
    // 百万分之一不算); 有的话至少算 1, 再少也不会被当成没有。没有逐轮数的(旧快照): 差出来的不超过"轮数 × 3"当 0
    takerVolume: function (row) {
      var taker = calc.volume(row) - (row[PB.R.maker_volume] || 0), rounds = calc.takerRounds(row);
      if (rounds != null) return rounds > 0 ? Math.max(taker, 1) : 0;
      return taker <= Math.max(1, row[PB.R.rounds] || 0) * 3 ? 0 : taker;
    },
    // 成交方式: pure 只挂单(一笔主动吃单都没有) / maker 挂单为主(挂单占比高于 80%, 但也主动吃过单) /
    // mixed 两种都有(20% ~ 80%) / taker 吃单为主(低于 20%); 没成交的 null。排行榜的筛选和"谁在赚钱"的分组都按它
    roleOf: function (row) {
      var share = calc.makerShare(row);
      if (share == null) return null;
      if (calc.takerVolume(row) === 0) return 'pure';
      return share < 0.2 ? 'taker' : share > 0.8 ? 'maker' : 'mixed';
    },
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

  // 表格按一列排: value(row) 取值(数或字符串), dir 'desc' 从大到小 / 'asc' 从小到大; 没有值的(null、算不出来的)不管怎么排都在最后;
  // 一样的按 tie(row) 从大到小(比如日期新的在前), 没给 tie 或还一样的保持原来的先后。返回新的数组, 原来的不动
  calc.sortBy = function (rows, value, dir, tie) {
    var sign = dir === 'asc' ? 1 : -1;
    function missing(x) { return x == null || (typeof x === 'number' && !isFinite(x)); }
    return rows.map(function (row, index) { return { row: row, value: value(row), index: index }; }).sort(function (a, b) {
      var x = a.value, y = b.value;
      if (missing(x)) return missing(y) ? a.index - b.index : 1;
      if (missing(y)) return -1;
      if (x !== y) return x < y ? -sign : sign;
      if (tie) {
        var p = tie(a.row), q = tie(b.row);
        if (p !== q) return p < q ? 1 : -1;
      }
      return a.index - b.index;
    }).map(function (item) { return item.row; });
  };

  // 一轮的市场成交额里开盘前成交的(flow 第一格: 开盘前那一段, 每笔只算吃单一侧, 和这一轮的成交额一样算); 没有分段成交额的是 null
  calc.preOf = function (round) {
    var flow = round[PB.D.flow];
    return flow && flow.length && flow[0] != null ? flow[0] : null;
  };
  // 几轮加起来的开盘前成交额: pre, 是几轮的(preRounds), 这几轮的市场成交额(preBase, 算占比用; 都有分段成交额的时候就是全部的)
  calc.preSum = function (rounds) {
    var out = { pre: 0, preRounds: 0, preBase: 0 };
    rounds.forEach(function (round) {
      var pre = calc.preOf(round);
      if (pre == null) return;
      out.pre += pre;
      out.preRounds++;
      out.preBase += round[PB.D.volume] || 0;
    });
    out.preShare = out.preBase > 0 ? out.pre / out.preBase : null;
    return out;
  };

  // brief: rows 只有前几百名时, 全体地址的合计由看板给(见 data.spanBrief), 不从 rows 加
  calc.summary = function (rows, rounds, brief) {
    var R = PB.R, D = PB.D, out = {
      accounts: rows.length, winners: 0, losers: 0, volume: 0, maker: 0, fees: 0, rebates: 0, net: 0, gain: 0,
      up: 0, down: 0, tie: 0, roundVolume: 0
    };
    if (brief) ['accounts', 'winners', 'losers', 'volume', 'maker', 'fees', 'rebates', 'net', 'gain'].forEach(function (name) { out[name] = brief[name]; });
    for (var i = 0; i < rows.length && !brief; i++) {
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
    // 市场成交额里开盘前成交的: pre、preRounds(有分段成交额的轮数)、preShare(占这几轮的市场成交额多少)
    var pre = calc.preSum(rounds);
    out.pre = pre.pre;
    out.preRounds = pre.preRounds;
    out.preShare = pre.preShare;
    return out;
  };

  // 手上那一天(old)合上看板给的"从那以后变了的"(delta: 变了的轮次和地址, 都是整行; 见 /api/day 的 since): 和重新要来的整份一模一样
  // (先后也一样: 净盈亏从高到低, 一样多的成交额大的在前, 再一样的按地址)。old 不动, 别处可能还在用。对不上的返回 null
  calc.mergeDay = function (old, delta) {
    var R = PB.R, changed = new Set(), rows = [], next = 0, starts = new Set();
    function before(a, b) {
      if (a[R.pnl] !== b[R.pnl]) return a[R.pnl] > b[R.pnl];
      var x = calc.volume(a), y = calc.volume(b);
      return x !== y ? x > y : a[0].toLowerCase() < b[0].toLowerCase();
    }
    delta.rows.forEach(function (row) { changed.add(row[0].toLowerCase()); });
    old.rows.forEach(function (row) {
      if (changed.has(row[0].toLowerCase())) return;
      while (next < delta.rows.length && before(delta.rows[next], row)) rows.push(delta.rows[next++]);
      rows.push(row);
    });
    while (next < delta.rows.length) rows.push(delta.rows[next++]);
    delta.rounds.forEach(function (round) { starts.add(round[0]); });
    var rounds = old.rounds.filter(function (round) { return !starts.has(round[0]); }).concat(delta.rounds);
    if (rounds.length !== delta.settled) return null;
    rounds.sort(function (a, b) { return a[0] - b[0]; });
    var day = Object.assign({}, delta, { rows: rows, rounds: rounds });
    delete day.since;
    return day;
  };

  // 一天里全体地址的合计(和看板 /api/totals 给的每一天一样), 快照里用
  calc.dayTotals = function (day) {
    var sum = calc.summary(day.rows, []), pre = calc.preSum(day.rounds);
    return {
      date: day.date, slots: day.slots, settled: day.settled, missing: day.missing.length, complete: day.complete,
      accounts: sum.accounts, pnl: sum.net, fees: sum.fees, rebates: sum.rebates, volume: sum.volume, maker: sum.maker,
      pre: pre.pre, preRounds: pre.preRounds, hours: calc.dayHours(day)
    };
  };

  // ---------- 每小时成交额 ----------
  // 一天里每个钟点一行(0 点到 23 点), 各列和看板 /api/totals 每一天的 hours 一样:
  // 已结算的轮数、市场成交额(每笔成交只算吃单一侧)、手续费、地址数(每一轮的加起来)、成交笔数、Up 赢几轮、Down 赢几轮、
  // 市场成交额里开盘前成交的(后来加的, 放在最后)
  calc.HOUR_FIELDS = ['rounds', 'volume', 'fees', 'accounts', 'events', 'up', 'down', 'pre'];
  // 某个时刻是几点(看板的时区)。offset 是那一天零点的偏移, 夏令时切换的那天按 PB.offsetAt 逐个时刻改正
  calc.hourOf = function (seconds, offset) {
    var local = seconds + PB.offsetAt(seconds, offset);
    return Math.floor((((local % 86400) + 86400) % 86400) / 3600);
  };
  // 一天的各轮按开始时间是几点加到 24 个钟点里(和看板算的一样); 一轮都还没结算的日子是空的
  calc.dayHours = function (day) {
    var D = PB.D, hours = [];
    if (!day.rounds.length) return hours;
    for (var hour = 0; hour < 24; hour++) hours.push([0, 0, 0, 0, 0, 0, 0, 0]);
    day.rounds.forEach(function (round) {
      var cell = hours[calc.hourOf(round[D.start], day.utcOffset)], win = round[D.win];
      cell[0]++;
      cell[1] += round[D.volume] || 0;
      cell[2] += round[D.fees] || 0;
      cell[3] += round[D.accounts] || 0;
      cell[4] += round[D.events] || 0;
      if (win === 0) cell[5]++; else if (win === 1) cell[6]++;
      cell[7] += calc.preOf(round) || 0;
    });
    return hours;
  };
  // /api/totals 的回答里每一天是什么情况(和 platformDays 一样): pending 还在算、error 读不出来、absent 快照里没有、
  // empty 一轮都还没结算、partial 还没结算完、done 结算完了
  function totalsState(day) {
    return day.pending ? 'pending' : day.error ? 'error' : day.absent ? 'absent' : !day.settled ? 'empty' : day.complete ? 'done' : 'partial';
  }
  // 近几天每一天, 交给 calc.hourView: marked 是正在看的日子
  calc.hourDays = function (reply, marked) {
    return ((reply && reply.days) || []).map(function (day) {
      var state = totalsState(day), counted = state === 'done' || state === 'partial';
      return { date: day.date, state: state, complete: !!day.complete, hours: counted ? day.hours || [] : [], marked: !!(marked && marked.indexOf(day.date) >= 0) };
    });
  };
  // 每个钟点的成交额。days: [{ date, state, complete, hours, marked }](hours 每一行的各列是 fields); perHour: 一个小时几轮。
  // 一个钟点"收齐了": 那一天结算完了, 或者这个钟点的轮次都结算了。平均每天只算收齐了的(今天还没到、正在进行的钟点不算进去)。
  // 返回 {
  //   days: 每天一行 { date, state, marked, total(这一天的成交额), pre(其中开盘前的), cells: 24 格, 没有数据的是 null,
  //                    有的是 { hour, rounds, volume, fees, accounts, events, up, down, pre, finished } },
  //   hours: 24 个钟点 { hour, 各项的合计(volume、pre 等, 有数据的都算), seen(有数据的天数), days(收齐了的天数), finished(收齐了的成交额),
  //                    value(平均每天: 收齐了的; 一天都没收齐的按有的数算), partial(一天都没收齐), preValue(value 里开盘前的, 一样算) },
  //   counted(有数据的天数), pending(还在算的天数), total(成交额合计), pre(其中开盘前的), hasPre(看板给了开盘前的成交额),
  //   mean(各钟点平均每天的平均), top(平均每天最多的三个钟点), low(最少的钟点), ranked(有收齐数据的钟点数),
  //   scale({ low, high }: 收齐了的格子里最少、最多的成交额, 热力图按它分深浅)
  // }
  var HOUR_SUMS = ['volume', 'rounds', 'events', 'accounts', 'fees', 'up', 'down', 'pre'];
  calc.hourView = function (days, fields, perHour) {
    var at = {}, hours = [], low = Infinity, high = -Infinity;
    var out = { days: [], hours: hours, counted: 0, pending: 0, errors: 0, total: 0, pre: 0, tie: 0, hasPre: fields.indexOf('pre') >= 0,
      mean: null, top: [], low: null, ranked: 0, scale: null };
    fields.forEach(function (name, index) { at[name] = index; });
    for (var hour = 0; hour < 24; hour++) {
      var blank = { hour: hour, seen: 0, days: 0, finished: 0, finishedPre: 0, tie: 0 };
      HOUR_SUMS.forEach(function (key) { blank[key] = 0; });
      hours.push(blank);
    }
    days.forEach(function (day) {
      var row = { date: day.date, state: day.state, marked: !!day.marked, total: 0, pre: 0, tie: 0, cells: [] };
      out.days.push(row);
      if (day.state === 'pending') out.pending++;
      if (day.state === 'error') out.errors++;
      if (!day.hours || !day.hours.length) return;
      out.counted++;
      for (var hour = 0; hour < 24; hour++) {
        var source = day.hours[hour], cell = null;
        if (source && source[at.rounds] > 0) {
          cell = { hour: hour };
          HOUR_SUMS.forEach(function (key) { cell[key] = source[at[key]] || 0; });
          cell.tie = Math.max(0, cell.rounds - cell.up - cell.down);
          cell.finished = !!day.complete || cell.rounds >= perHour;
          var sum = hours[hour];
          HOUR_SUMS.forEach(function (key) { sum[key] += cell[key]; });
          sum.tie += cell.tie;
          sum.seen++;
          if (cell.finished) {
            sum.days++;
            sum.finished += cell.volume;
            sum.finishedPre += cell.pre;
            low = Math.min(low, cell.volume);
            high = Math.max(high, cell.volume);
          }
          row.total += cell.volume;
          row.pre += cell.pre;
          row.tie += cell.tie;
          out.total += cell.volume;
          out.pre += cell.pre;
          out.tie += cell.tie;
        }
        row.cells.push(cell);
      }
    });
    hours.forEach(function (sum) {
      sum.partial = !sum.days && sum.seen > 0;
      sum.value = sum.days ? sum.finished / sum.days : sum.seen ? sum.volume / sum.seen : 0;
      sum.preValue = sum.days ? sum.finishedPre / sum.days : sum.seen ? sum.pre / sum.seen : 0;
    });
    var ranked = hours.filter(function (sum) { return sum.days > 0; });
    out.ranked = ranked.length;
    if (ranked.length) {
      out.mean = ranked.reduce(function (total, sum) { return total + sum.value; }, 0) / ranked.length;
      ranked.sort(function (a, b) { return b.value - a.value || a.hour - b.hour; });
      out.top = ranked.slice(0, 3).map(function (sum) { return sum.hour; });
      out.low = ranked[ranked.length - 1].hour;
      out.scale = { low: low, high: high };
    }
    return out;
  };
  // 热力图的深浅: 按收齐了的格子里最少到最多, 均分成 5 级(1 最浅, 5 最深); 没有数据的是 0。
  // 没收齐的格子比最少的还少, 算 1 级; 所有格子一样多时都算中间那一级
  calc.heatLevel = function (value, scale) {
    if (value == null || !scale) return 0;
    if (!(scale.high > scale.low)) return 3;
    return Math.max(1, Math.min(5, 1 + Math.floor((value - scale.low) / (scale.high - scale.low) * 5)));
  };

  // ---------- 一个地址每个钟点的盈亏 ----------
  // rounds: calc.join 拼好的逐轮(带 date、offset); dates: 所选的日期(从早到晚)。钟点按每一轮开始的时刻、看板的时区(夏令时那天也对, 和看板一样)。
  // done(date, hour): 那一天的那个钟点结算完了没有(不给就当都结算完了)。返回 {
  //   hours: 24 个钟点 { hour, pnl, rounds, wins, losses, buy, volume, days(有成交的天数), partial(有还没结算完的) },
  //   days: 每天一行 { date, pnl, rounds, cells: 24 格(没成交的是 null, 有的是 { hour, pnl, rounds, wins, losses, buy, volume, partial }) },
  //   active(有成交的钟点数), up / down(赚了 / 亏了的钟点数), best / worst(赚得最多 / 亏得最多的钟点; 没有赚的 / 亏的是 null),
  //   peak(格子里盈亏的绝对值最大是多少, 热力图按它分深浅)
  // }
  var PNL_SUMS = ['pnl', 'rounds', 'wins', 'losses', 'buy', 'volume'];
  calc.addressHours = function (rounds, dates, done) {
    var hours = [], rows = new Map(), out = { hours: hours, days: [], active: 0, up: 0, down: 0, best: null, worst: null, peak: 0 };
    function blank(hour) {
      var cell = { hour: hour, partial: false };
      PNL_SUMS.forEach(function (key) { cell[key] = 0; });
      return cell;
    }
    function rowOf(date) {
      var row = rows.get(date);
      if (!row) {
        row = { date: date, pnl: 0, rounds: 0, cells: [] };
        for (var hour = 0; hour < 24; hour++) row.cells.push(null);
        rows.set(date, row);
        out.days.push(row);
      }
      return row;
    }
    for (var hour = 0; hour < 24; hour++) { hours.push(blank(hour)); hours[hour].days = 0; }
    dates.forEach(rowOf);
    rounds.forEach(function (item) {
      var at = calc.hourOf(item.start, item.offset), row = rowOf(item.date), cell = row.cells[at], sum = hours[at];
      if (!cell) {
        cell = row.cells[at] = blank(at);
        cell.partial = !!done && !done(item.date, at);
        sum.days++;
        if (cell.partial) sum.partial = true;
      }
      [cell, sum].forEach(function (target) {
        target.pnl += item.pnl;
        target.rounds++;
        target.buy += item.buy;
        target.volume += item.volume;
        if (item.pnl > 0) target.wins++; else if (item.pnl < 0) target.losses++;
      });
      row.pnl += item.pnl;
      row.rounds++;
    });
    out.days.sort(function (a, b) { return a.date < b.date ? -1 : a.date > b.date ? 1 : 0; });
    hours.forEach(function (sum) {
      if (!sum.rounds) return;
      out.active++;
      if (sum.pnl > 0) { out.up++; if (!out.best || sum.pnl > out.best.pnl) out.best = sum; }
      if (sum.pnl < 0) { out.down++; if (!out.worst || sum.pnl < out.worst.pnl) out.worst = sum; }
    });
    out.days.forEach(function (row) {
      row.cells.forEach(function (cell) { if (cell) out.peak = Math.max(out.peak, Math.abs(cell.pnl)); });
    });
    return out;
  };
  // 热力图一格的颜色: 赚的 g1 ~ g4、亏的 n1 ~ n4(越大越深), 不赚不亏的 z, 没成交的 ''。
  // 按占 peak 的比例开平方分级(少数几格特别大时, 别的格子不至于全挤在最浅的一级):
  // 不到 peak 的 1/16(含)是 1 级, 1/4(含)以内 2 级, 9/16(含)以内 3 级, 再大是 4 级
  calc.pnlLevel = function (value, peak) {
    if (value == null) return '';
    if (!value || !(peak > 0)) return 'z';
    return (value > 0 ? 'g' : 'n') + Math.max(1, Math.min(4, Math.ceil(Math.sqrt(Math.abs(value) / peak) * 4)));
  };
  // 每一天的每个钟点结算完了没有: 那一天都结算完了(或者没开出来), 或者那个钟点里的轮次都有了结果(结算了或没开出来)
  calc.doneHours = function (days, interval) {
    var D = PB.D, perHour = interval > 0 ? Math.max(1, Math.floor(3600 / interval)) : 12, open = new Map();
    days.forEach(function (day) {
      if (day.complete) return;
      var counts = [];
      for (var hour = 0; hour < 24; hour++) counts.push(0);
      day.rounds.forEach(function (round) { counts[calc.hourOf(round[D.start], day.utcOffset)]++; });
      (day.missing || []).forEach(function (start) { counts[calc.hourOf(start, day.utcOffset)]++; });
      open.set(day.date, counts);
    });
    return function (date, hour) {
      var counts = open.get(date);
      return !counts || counts[hour] >= perHour;
    };
  };

  // ---------- 一个地址的活跃情况(地址页的"账号与活跃") ----------
  // 星期几: 0 = 周一 … 6 = 周日。日期都是看板时区里的那一天
  calc.WEEKDAYS = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];
  calc.weekdayIndex = function (iso) { return (new Date(iso + 'T00:00:00Z').getUTCDay() + 6) % 7; };
  // 一个时刻(Unix 秒)在看板时区里是哪一天
  calc.localDate = function (seconds) {
    return new Date((seconds + PB.offsetAt(seconds, PB.meta.utcOffset || 0)) * 1000).toISOString().slice(0, 10);
  };
  // 从 from 到 to(YYYY-MM-DD)过了几天
  calc.daysBetween = function (from, to) { return Math.round((Date.parse(to + 'T00:00:00Z') - Date.parse(from + 'T00:00:00Z')) / 86400000); };
  // "最活跃的时段"是连着几个钟点
  calc.WINDOW = 3;
  // key: 小写地址; days: 区间里取到了的日子(range.days, 按日期先后), 一轮都还没结算的日子不算"有数据";
  // rounds: 这个地址的逐轮(calc.join 拼好的), 快照里没带明细时不给。返回 {
  //   covered(有数据的天数), active(它有成交的天数), first / last(第一个 / 最后一个有成交的日子), streak(最长连着几天都有成交),
  //   rounds, pnl, volume(按每天那一行加起来),
  //   days: 7 个星期几 { day, name, covered(这个星期几有数据的天数), active, rounds, pnl, volume, wins, losses,
  //     mean(平均每个有数据的这一天几轮; 区间里没有这个星期几是 null) },
  //   busiest: 平均每天轮数最多的星期几(一样多的取来得天数多的, 再一样取靠前的), 一轮都没有是 null;
  //   quiet: 有数据、但一天都没来过的星期几,
  //   cells: 7 行 × 24 格(星期几 × 每一轮开始的钟点), 一格 { rounds, pnl, volume, days(有成交的天数) } 或 null; peak(一格最多几轮),
  //   hours: 24 个钟点各几轮, activeHours(有成交的钟点数),
  //   window: 连着 WINDOW 个钟点轮数最多的一段(可以跨零点; 一样多取开始得早的), 两头没有成交的钟点去掉
  //     { from, to(不含; 跨零点时比 from 小), rounds, share(占全部轮次) }
  //   (没给 rounds 时 cells、hours、window 都是 null)
  // }
  calc.activity = function (key, days, rounds) {
    var R = PB.R, out = {
      covered: 0, active: 0, first: null, last: null, streak: 0, rounds: 0, pnl: 0, volume: 0, days: [], busiest: null, quiet: [],
      cells: null, peak: 0, hours: null, activeHours: 0, window: null
    };
    calc.WEEKDAYS.forEach(function (name, day) {
      out.days.push({ day: day, name: name, covered: 0, active: 0, rounds: 0, pnl: 0, volume: 0, wins: 0, losses: 0, mean: null });
    });
    var run = 0;
    days.forEach(function (day) {
      if (!day.rounds || !day.rounds.length) return;
      var sum = out.days[calc.weekdayIndex(day.date)], row = day.index.get(key);
      out.covered++;
      sum.covered++;
      if (!row) return;
      // 连着的: 上一个有成交的日子正好是前一天(中间隔着没有数据的日子也算断了)
      run = out.last && PB.dates.add(out.last, 1) === day.date ? run + 1 : 1;
      out.streak = Math.max(out.streak, run);
      if (!out.first) out.first = day.date;
      out.last = day.date;
      out.active++;
      sum.active++;
      [out, sum].forEach(function (target) {
        target.rounds += row[R.rounds];
        target.pnl += row[R.pnl];
        target.volume += calc.volume(row);
      });
      sum.wins += row[R.wins];
      sum.losses += row[R.losses];
    });
    out.days.forEach(function (sum) {
      if (!sum.covered) return;
      sum.mean = sum.rounds / sum.covered;
      if (!sum.active) out.quiet.push(sum.day);
      var best = out.busiest == null ? null : out.days[out.busiest];
      if (sum.rounds && (!best || sum.mean > best.mean || (sum.mean === best.mean && sum.active > best.active))) out.busiest = sum.day;
    });
    if (!rounds) return out;
    out.cells = [];
    out.hours = [];
    for (var day = 0; day < 7; day++) {
      var line = [];
      for (var hour = 0; hour < 24; hour++) line.push(null);
      out.cells.push(line);
    }
    for (var at = 0; at < 24; at++) out.hours.push(0);
    var seen = new Set();
    rounds.forEach(function (item) {
      var day = calc.weekdayIndex(item.date), hour = calc.hourOf(item.start, item.offset), cell = out.cells[day][hour];
      if (!cell) cell = out.cells[day][hour] = { rounds: 0, pnl: 0, volume: 0, days: 0 };
      if (!seen.has(item.date + '|' + hour)) { seen.add(item.date + '|' + hour); cell.days++; }
      cell.rounds++;
      cell.pnl += item.pnl;
      cell.volume += item.volume;
      out.hours[hour]++;
      out.peak = Math.max(out.peak, cell.rounds);
    });
    out.activeHours = out.hours.filter(Boolean).length;
    if (!rounds.length) return out;
    var best = null;
    for (var from = 0; from < 24; from++) {
      var count = 0;
      for (var step = 0; step < calc.WINDOW; step++) count += out.hours[(from + step) % 24];
      if (!best || count > best.rounds) best = { from: from, size: calc.WINDOW, rounds: count };
    }
    // 只在 10 点来过的: 是 10:00–11:00, 不是 08:00–11:00
    while (!out.hours[best.from]) { best.from = (best.from + 1) % 24; best.size--; }
    while (!out.hours[(best.from + best.size - 1) % 24]) best.size--;
    out.window = { from: best.from, to: (best.from + best.size) % 24, rounds: best.rounds, share: best.rounds / rounds.length };
    return out;
  };

  // 一组排序(或未排序)的 ISO 日期里, 最长连续自然日天数
  calc.dateStreak = function (dates) {
    if (!dates || !dates.length) return 0;
    var sorted = Array.from(new Set(dates)).sort(), best = 0, run = 0, prev = null;
    sorted.forEach(function (day) {
      run = prev && PB.dates.add(prev, 1) === day ? run + 1 : 1;
      if (run > best) best = run;
      prev = day;
    });
    return best;
  };

  // Predict 全平台活跃天数摘要: 结合 /api/activity 的 platform 与已确认的首次交易日期 firstDate(rough 时不传)。
  // 若首次交易日期落在窗口内, 自动按"自首次交易起"计算分母(allTime = true), 避免把建号前的空日子算进去
  calc.platformActivity = function (platform, firstDate, today) {
    var state = (platform && platform.state) || 'failed';
    var days = (platform && platform.days) || 30;
    var until = (platform && platform.until) || today || '';
    var windowSince = (platform && platform.windowSince) || (platform && platform.since) || (until ? PB.dates.add(until, -(days - 1)) : '');
    var rawDates = Array.from(new Set((platform && platform.dates) || [])).sort();
    var knownFirst = firstDate || (platform && platform.firstDate) || null;
    var allTime = !!knownFirst && (!!(platform && platform.allTime) ||
      !!(windowSince && until && knownFirst >= windowSince && knownFirst <= until && (!rawDates.length || knownFirst <= rawDates[0])));
    var since = allTime && knownFirst > windowSince ? knownFirst : ((platform && platform.since) || windowSince);
    var dates = rawDates.filter(function (day) { return (!since || day >= since) && (!until || day <= until); });
    var span = since && until ? Math.max(1, calc.daysBetween(since, until) + 1) : days;
    var covered = state === 'done' ? span : Math.min(span, (platform && platform.covered) || 0);
    var active = dates.length;
    var cut7 = until ? PB.dates.add(until, -6) : '';
    var cut30 = until ? PB.dates.add(until, -29) : '';
    var recent7 = cut7 ? dates.filter(function (day) { return day >= cut7; }).length : 0;
    var recent30 = cut30 ? dates.filter(function (day) { return day >= cut30; }).length : 0;
    return {
      state: state, days: days, since: since, until: until, allTime: allTime, firstDate: knownFirst,
      active: active, covered: covered, total: span,
      rate: covered > 0 ? active / covered : null,
      streak: calc.dateStreak(dates),
      recent7: recent7, recent7Base: Math.min(7, span),
      recent30: recent30,
      first: dates.length ? dates[0] : null,
      last: dates.length ? dates[dates.length - 1] : null,
      canExpand: !allTime && days < 90,
      checked: platform && platform.checked != null ? platform.checked : null,
      error: platform && platform.error, retry: platform && platform.retry
    };
  };

  // 当前市场本地缓存全部天数的活跃摘要(/api/activity 的 local)
  calc.localActivity = function (local) {
    if (!local) return null;
    var dates = Array.from(new Set(local.dates || [])).sort();
    var covered = local.covered || 0, active = dates.length;
    return {
      series: local.series || '', covered: covered, total: local.total != null ? local.total : covered,
      pending: local.pending || 0, failed: local.failed || 0,
      active: active, rate: covered > 0 ? active / covered : null,
      streak: calc.dateStreak(dates),
      from: local.from || null, to: local.to || null,
      first: dates.length ? dates[0] : null, last: dates.length ? dates[dates.length - 1] : null
    };
  };

  // 一天里的"连续": 时间上紧挨着、结果相同(都是 Up 赢或都是 Down 赢)的轮次连成一段, 按时间排。
  // 平局、没开出来的、还没结算或没拉到的轮次把它断开: 中间缺了一轮就不知道到底连没连上, 不往一起算。
  // 返回 { list: [{ win, from, to, length }], longest: { up, down }(最长连涨、连跌几轮), of: Map(开始时间 -> 所在的那一段) }
  calc.runs = function (day) {
    var D = PB.D, list = [], of = new Map(), longest = { up: 0, down: 0 }, run = null;
    day.rounds.forEach(function (round) {
      var start = round[D.start], win = round[D.win];
      if (win !== 0 && win !== 1) { run = null; return; }
      if (run && run.win === win && start === run.to + day.interval) { run.to = start; run.length++; }
      else { run = { win: win, from: start, to: start, length: 1 }; list.push(run); }
      of.set(start, run);
    });
    list.forEach(function (item) {
      if (item.win === 0) longest.up = Math.max(longest.up, item.length);
      else longest.down = Math.max(longest.down, item.length);
    });
    return { list: list, longest: longest, of: of };
  };

  // ---- 微差: 收盘价和开盘价只差一点点的轮次 ---- //
  // 阈值有两种算法: 'abs' 按价差(BTC ≤5 就是差 5 美元以内), 'pct' 按百分比(0.01 就是差不到开盘价的 0.01%)。
  // 各个市场的价格差很多(BTC 几万、个股一两百), 按百分比才能都用同一个阈值。下面是百分比的默认值和几个快捷档位
  calc.GAP_PCT = 0.01;
  calc.GAP_PCTS = [0.005, 0.01, 0.02, 0.05, 0.1];
  // 一轮的涨跌占开盘价的多少(带正负, 0.0001 是 0.01%); 没有价格的是 null
  calc.moveRatio = function (open, close) { return open > 0 && close != null ? (close - open) / open : null; };
  // 收盘价和开盘价差多少: 按价差, 或者占开盘价的百分之几; 没有价格的是 null
  calc.gapOf = function (open, close, unit) {
    if (open == null || close == null) return null;
    if (unit !== 'pct') return Math.abs(close - open);
    var ratio = calc.moveRatio(open, close);
    return ratio == null ? null : Math.abs(ratio) * 100;
  };
  // 在不在阈值以内(正好等于的算; 小数算出来的一点点误差不算超出)
  calc.gapWithin = function (gap, limit) { return gap != null && limit > 0 && gap <= limit + 1e-9; };
  // 这个阈值换成另一种算法大约是多少: 价差换成百分之几, 百分之几换成价差; 没有价格可以拿来换算的是 null
  calc.gapSwap = function (limit, unit, price) {
    if (!(limit > 0) || !(price > 0)) return null;
    return unit === 'pct' ? limit / 100 * price : limit / price * 100;
  };

  // 地图上要标出哪几段: 'longest' 是最长的连涨和最长的连跌(一样长的都标; 只有 1 轮的不算连续),
  // 一个数 N(至少 2)是连续 N 轮以上的; 别的(比如 'none')一段都不标
  calc.markedRuns = function (runs, mode) {
    var least = mode === 'longest' ? 2 : (Number(mode) >= 2 ? Number(mode) : Infinity);
    return runs.list.filter(function (run) {
      if (run.length < least) return false;
      return mode !== 'longest' || run.length === (run.win === 0 ? runs.longest.up : runs.longest.down);
    });
  };
  // "标出连续: 最长"标出来的几段太碎(震荡的一天最长只连 2 轮、却有几十段; 或者一样长的最长段超过 8 段): 图上只垫淡淡的底色,
  // 不写"涨 2"这样的角标, 下面的时间段先收起来("共 N 段", 点了再展开)。不然几十个角标叠在一起, 看不出什么。
  // 自己选的"≥4 / ≥5 / ≥6"照常标(那是特意要看的)
  calc.RUNS_SHOWN = 8;
  calc.quietRuns = function (runs, mode, chosen) {
    if (mode !== 'longest' || !chosen || !chosen.length) return false;
    return chosen.length > calc.RUNS_SHOWN || Math.max(runs.longest.up, runs.longest.down) <= 2;
  };

  // 这几天里还没拉全的日子, 和一共还差多少轮。今天以后的不算; busy(date) 为真的也不算(比如已经在排队的);
  // 给了 fresh(比如昨天)的话, 从这天起只差一两轮(不超过 3 轮)的也不算: 刚结束的轮次看板马上会自动补上。
  // info(date) 是看板给的这一天的状态(没有就是一轮都还没拉, 按一整天的轮数算: 5 分钟一轮是 288 轮)
  calc.behind = function (dates, today, info, busy, fresh) {
    var out = { dates: [], lag: 0 };
    dates.forEach(function (date) {
      if (date > today || (busy && busy(date))) return;
      var day = info(date), lag = day ? day.ended - day.settled - day.missing : Math.round(86400 / ((PB.meta && PB.meta.interval) || 300));
      if (lag > 0 && !(fresh && date >= fresh && lag <= 3)) { out.dates.push(date); out.lag += lag; }
    });
    return out;
  };

  // 最近一两天(今天; 刚过零点时还有昨天)里有没有已经收盘、结果还没到的轮次。days 是看板给的每天的状态, 从早到晚
  calc.awaiting = function (days) {
    return (days || []).slice(-2).some(function (day) { return day.ended > day.settled + day.missing; });
  };

  // 过多久再问一次看板的数据状态(毫秒)。平时 9 秒(断线也是靠它发现的, 见 PB.netWatch), 有拉取任务在排队或进行中 4 秒。
  // 看板在一轮收盘后十几秒去拿结果: 收盘后第 18 ~ 90 秒之间, 还有收盘了、结果没到的轮次(awaiting), 每 3 秒问一次,
  // 结果一到页面马上换上; 快到这段时间了就等到那时候(至少 1 秒)。interval 是每轮秒数, offset 是轮次开始时间的对齐偏移
  var SOON_FROM = 18, SOON_UNTIL = 90;
  calc.statusWait = function (now, interval, offset, busy, awaiting) {
    var normal = busy ? 4000 : 9000;
    if (!(interval > 0) || !isFinite(now)) return normal;
    var since = (((now - (offset || 0)) % interval) + interval) % interval;   // 这一轮开盘(上一轮收盘)过去了几秒
    if (awaiting && since >= SOON_FROM && since < SOON_UNTIL) return Math.min(normal, 3000);
    var until = (since < SOON_FROM ? SOON_FROM - since : interval - since + SOON_FROM) * 1000;
    return Math.max(1000, Math.min(normal, Math.ceil(until)));
  };

  // 这几天里页面上点了要拉、还没拉完的任务(看板自己补今天新轮次的那种不算): 正在拉的那个(没有就是排在最前面的), 一共几天
  calc.fetchProgress = function (dates, jobs) {
    var mine = (jobs || []).filter(function (job) {
      return job.kind === 'manual' && (job.state === 'queued' || job.state === 'running') && dates.indexOf(job.date) >= 0;
    });
    if (!mine.length) return null;
    return { job: mine.filter(function (job) { return job.state === 'running'; })[0] || mine[0], days: mine.length };
  };

  // 走势图上的每一天。平台净收 = 全体地址的净盈亏取负(大家互相输赢抵消以后, 剩下的就是平台收走的, 已经扣掉返佣)。
  // state: done 结算完了 / partial 还有轮次没结算(比如今天), 数还会变 / empty 一轮都还没结算 /
  //        absent 快照里没有这一天 / error 看板读不出这一天 / pending 看板还在算
  // marked: 正在看的那几天。另外给出合计(有数据的日子)和日均(只算结算完的日子)
  calc.platformDays = function (reply, marked) {
    var out = { days: [], total: 0, counted: 0, complete: 0, average: null, pending: 0, partial: 0, errors: 0 }, completeSum = 0;
    ((reply && reply.days) || []).forEach(function (day) {
      var item = { date: day.date, marked: !!(marked && marked.indexOf(day.date) >= 0), state: totalsState(day) };
      if (item.state === 'pending') out.pending++;
      else if (item.state === 'error') out.errors++;
      else if (item.state === 'done' || item.state === 'partial') {
        item.net = 0 - day.pnl;
        item.market = day.volume - day.maker;          // 每笔成交只算吃单一侧, 同"市场成交额"
        item.share = item.market > 0 ? item.net / item.market : null;
        // 市场成交额里开盘前成交的(看板给了才有): 是几轮的、占多少
        if (day.pre != null) {
          item.pre = day.pre;
          item.preRounds = day.preRounds;
          item.preShare = item.market > 0 ? day.pre / item.market : null;
        }
        item.fees = day.fees;
        item.rebates = day.rebates;
        item.accounts = day.accounts;
        item.settled = day.settled;
        item.expected = day.slots - day.missing;       // 开出来了的轮数(没开出来的不算)
        out.total += item.net;
        out.counted++;
        if (day.complete) { out.complete++; completeSum += item.net; } else out.partial++;
      }
      out.days.push(item);
    });
    out.average = out.complete ? completeSum / out.complete : null;
    return out;
  };

  // "最近 30 天走势"可以换着看的几项: 平台净收 net、市场成交额 market、参与地址 accounts、净费率 share(平台净收 ÷ 市场成交额)。
  // days 是 calc.platformDays(...).days。返回每天的值(没有数的日子是 null)和概括: 金额两项给合计和日均(日均只算结算完的日子);
  // 地址数给日均和最多的那一天(各天的地址会重复, 加起来没有意义); 净费率按金额加权(合计净收 ÷ 合计成交额), 不是每天费率的平均
  calc.TREND_METRICS = ['net', 'market', 'accounts', 'share'];
  calc.trendSeries = function (days, metric) {
    var counted = days.filter(function (day) { return day.state === 'done' || day.state === 'partial'; });
    var complete = counted.filter(function (day) { return day.state === 'done'; });
    function total(list, key) { return list.reduce(function (sum, day) { return sum + day[key]; }, 0); }
    var out = {
      values: days.map(function (day) { return day.state === 'done' || day.state === 'partial' ? day[metric] : null; }),
      total: null, average: null, peak: null
    };
    if (metric === 'share') {
      var market = total(counted, 'market'), done = total(complete, 'market');
      out.total = market > 0 ? total(counted, 'net') / market : null;
      out.average = done > 0 ? total(complete, 'net') / done : null;
    } else if (metric === 'accounts') {
      out.average = complete.length ? total(complete, 'accounts') / complete.length : null;
      counted.forEach(function (day) { if (!out.peak || day.accounts > out.peak.value) out.peak = { date: day.date, value: day.accounts }; });
    } else {
      out.total = counted.length ? total(counted, metric) : null;
      out.average = complete.length ? total(complete, metric) / complete.length : null;
    }
    if (metric === 'market') {
      // 成交额里开盘前成交的: 每天一个(没有的日子是 null), 合计和占合计的多少(只算有开盘前成交额的日子)
      var withPre = counted.filter(function (day) { return day.pre != null; }), base = total(withPre, 'market');
      out.parts = days.map(function (day) { return (day.state === 'done' || day.state === 'partial') && day.pre != null ? day.pre : null; });
      out.preTotal = withPre.length ? total(withPre, 'pre') : null;
      out.preShare = base > 0 ? out.preTotal / base : null;
    }
    return out;
  };

  // 最大回撤: 把每一轮的盈亏按时间先后累加起来(从 0 起), 从之前的最高点往下跌得最多的那一段。rounds: [{ start, pnl }], 按时间先后。
  // 返回 { amount: 跌了多少(正数; 没跌过是 0), peak: 高点是哪一轮结算后(null = 还没开始时的 0), trough: 跌到最低的那一轮,
  //        peakValue / troughValue: 那两处的累计盈亏, rounds: 从高点到最低点经过几轮, recovered: 之后哪一轮涨回了高点(还没涨回是 null) }
  calc.drawdown = function (rounds) {
    var total = 0, high = 0, highAt = -1, best = null;
    rounds.forEach(function (item, index) {
      total += item.pnl;
      if (total > high) { high = total; highAt = index; }
      else if (high - total > (best ? best.amount : 0)) best = { amount: high - total, peakAt: highAt, troughAt: index, peakValue: high, troughValue: total };
    });
    if (!best) return { amount: 0, peak: null, trough: null, peakValue: high, troughValue: high, rounds: 0, recovered: null };
    var recovered = null, sum = best.troughValue;
    for (var i = best.troughAt + 1; i < rounds.length; i++) {
      sum += rounds[i].pnl;
      if (sum >= best.peakValue) { recovered = rounds[i]; break; }
    }
    return { amount: best.amount, peak: best.peakAt >= 0 ? rounds[best.peakAt] : null, trough: rounds[best.troughAt],
      peakValue: best.peakValue, troughValue: best.troughValue, rounds: best.troughAt - best.peakAt, recovered: recovered };
  };

  // 盈亏分布的八档: 名字、短名(柱子窄时用)、写进网址用的 key。档的边界: 亏的一边 ≤ −1000 / ≤ −100 / ≤ −10 / < 0, 赚的一边 < 10 / < 100 / < 1000 / 再往上
  calc.BUCKETS = [
    { key: 'l1000', label: '亏 1000 以上', short: '亏>1k' }, { key: 'l100', label: '亏 100~1000', short: '亏100+' },
    { key: 'l10', label: '亏 10~100', short: '亏10+' }, { key: 'l0', label: '亏 10 以内', short: '亏<10' },
    { key: 'w0', label: '赚 10 以内', short: '赚<10' }, { key: 'w10', label: '赚 10~100', short: '赚10+' },
    { key: 'w100', label: '赚 100~1000', short: '赚100+' }, { key: 'w1000', label: '赚 1000 以上', short: '赚>1k' }
  ];
  // 净盈亏(百万分之一 USDT)落在第几档; 不赚不亏的不在任何一档里(-1)
  calc.bucketOf = function (pnl) {
    if (!pnl) return -1;
    var value = pnl / PB.MICRO;
    if (value < 0) return value <= -1000 ? 0 : value <= -100 ? 1 : value <= -10 ? 2 : 3;
    return value < 10 ? 4 : value < 100 ? 5 : value < 1000 ? 6 : 7;
  };
  // 盈亏分布: 每个档位有多少地址、合计盈亏多少
  calc.histogram = function (rows) {
    var buckets = calc.BUCKETS.map(function (bucket, position) { return { key: bucket.key, label: bucket.label, short: bucket.short, count: 0, pnl: 0, sign: position < 4 ? -1 : 1 }; });
    var flat = 0;
    for (var i = 0; i < rows.length; i++) {
      var pnl = rows[i][PB.R.pnl], slot = calc.bucketOf(pnl);
      if (slot < 0) { flat++; continue; }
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

  // 照着它做一轮, 投入多少(spent)、赚亏多少(profit)、价格公平时输赢的方差(luck, 算误差用), 单位和 item 里的钱一样:
  // 份数、价格、进出都和它一样(它中途卖了、反手了也照做),
  // 每一笔都按吃单扣手续费(费率 feeRate), 剩下的拿到结算。fade 为 true 时全程反着做: 它按 p 买 Up, 就按 1 − p 买一样多的 Down; 它卖, 也跟着卖。
  // 几轮合起来的收益率要用"合计赚亏 ÷ 合计投入"(按比例缩小了跟也是这个数), 不能把每一轮的收益率平均: 那等于每一轮都投一样多, 可它这一轮
  // 一共要买多少, 收盘了才知道 —— 价格公平时, 越跌越买的地址那样算也有 +18%。
  // 有买入的轮次都算: 以前只看"最后的净方向", 平掉了的轮次不算、减过仓的当成一直拿着, 止损型的地址就显得很赚钱。
  // 吃单手续费是 费率 × min(p, 1 − p) × 份数(折成 USDT): 买入时从拿到的份额里扣, 要再除以 p 折成份数; 卖出时从卖得的钱里扣。
  // 1 USDT 买到 1 / p 份, 净得 (1 / p) × (1 − 费率 × min(p, 1 − p) / p) 份: 和回测里的算法(settle_return)是同一个式子。
  calc.copyRound = function (item, fade, feeRate) {
    if (item.win == null) return null;
    var legs = [], spent = 0, back = 0, odd = false, held = [0, 0], cost = [0, 0], got = [0, 0];
    [[item.buyA, item.buySharesA, item.sellA, item.sellSharesA], [item.buyB, item.buySharesB, item.sellB, item.sellSharesB]].forEach(function (cells, side) {
      var bought = cells[1] || 0, sold = cells[3] || 0, over = Math.max(0, sold - bought);
      if (bought > 0) legs.push({ side: side, buy: true, price: cells[0] / bought, shares: bought });
      if (sold > over) legs.push({ side: side, buy: false, price: cells[2] / sold, shares: sold - over });
      // 卖得比买得多: 多出来的是拆分份额得来的, 等于按 1 − 价 买另一边
      if (over > 0) legs.push({ side: 1 - side, buy: true, price: 1 - cells[2] / sold, shares: over });
    });
    legs.forEach(function (leg) {
      var price = fade ? 1 - leg.price : leg.price, worth = payoutOf(fade ? 1 - leg.side : leg.side, item.win);
      if (!(price > 0.001 && price < 0.999)) { odd = true; return; }
      var fee = feeRate * Math.min(price, 1 - price) * leg.shares;
      held[leg.side] += leg.buy ? leg.shares : -leg.shares;
      if (leg.buy) {
        cost[leg.side] += price * leg.shares;
        got[leg.side] += leg.shares;
        spent += price * leg.shares;
        back += (leg.shares - fee / price) * worth;
      } else back += price * leg.shares - fee - leg.shares * worth;
    });
    if (!(spent > 0) || odd) return null;
    var lean = held[0] - held[1], on = lean > 0 ? 0 : 1, paid = got[on] > 0 ? cost[on] / got[on] : 0;
    return { spent: spent, profit: back - spent, luck: lean * lean * paid * (1 - paid) };
  };
  // 几轮的 copyRound 合起来(算不了的那几轮是 null, 不算): n 轮数、wins 赚的轮数、spent / profit 合计投入和赚亏、roi 收益率、
  // error 误差(1 个标准差: 光凭运气会差多少; 和 calc.edgeOf 一样, 实际每一轮的起伏、按价格推出来的取大的)
  calc.copySum = function (results) {
    var out = { n: 0, wins: 0, spent: 0, profit: 0, roi: null, error: null }, square = 0, luck = 0;
    results.forEach(function (one) {
      if (!one) return;
      out.n++;
      if (one.profit > 0) out.wins++;
      out.spent += one.spent;
      out.profit += one.profit;
      square += one.profit * one.profit;
      luck += one.luck;
    });
    if (out.spent > 0) {
      out.roi = out.profit / out.spent;
      out.error = Math.sqrt(Math.max(square, luck)) / out.spent;
    }
    return out;
  };
  // 收益率、超额胜率看不看得出好坏: 至少 30 轮、超出误差(2 个标准差)才算。看不出的, 页面上不上颜色
  calc.beyondLuck = function (roi, error, rounds) {
    return roi != null && error > 0 && rounds >= calc.EDGE.rounds && Math.abs(roi) >= calc.EDGE.sigma * error;
  };
  // 跟单实测(/api/copycheck)该说什么: { kind, text }。kind: off 没有录制 / none 没得算 / need 缺逐笔, 先不给结论 / table 有结果。
  // 缺的都是它中途卖过、反过手的轮次: 只算剩下的, 等于事后把它止损的那些剔掉, 数会偏
  calc.copyCheckLook = function (reply) {
    function count(value) { return PB.fmt.int(value || 0); }
    if (!reply || !reply.available) return { kind: 'off', text: '还没有录下来的订单簿(启动时加 --record 就会录), 有了才能按当时的盘口算。' };
    if (!reply.totalDirectional) return { kind: 'none', text: '所选日期里它没有已结算的成交。' };
    if (!reply.totalRecorded) return { kind: 'none', text: '它成交过的 ' + count(reply.totalDirectional) + ' 轮都没有录下盘口, 没法实测。' };
    if (!reply.complete) {
      return {
        kind: 'need',
        text: '要算的 ' + count(reply.scannedRounds) + ' 轮里, 有 ' + count(reply.missing) + ' 轮它中途卖过、或者两边都买过, 要拉它在这几轮的逐笔成交才知道怎么跟(一轮一次请求)。缺着这些先不给结论: 只算剩下的, 等于把它止损、反手的轮次剔掉, 数会偏。'
      };
    }
    if (!reply.recordedMatched) {
      return { kind: 'none', text: '录了盘口的 ' + count(reply.scannedRounds) + ' 轮里, 它成交的那一刻都没录到盘口(多半是开盘前很早就成交的), 没法实测。' };
    }
    var most = Math.max.apply(null, reply.delays.map(function (row) { return row.follow.exits || 0; }));
    return {
      kind: 'table',
      text: '按 ' + count(reply.recordedMatched) + ' 轮算(它一共成交 ' + count(reply.totalDirectional) + ' 轮, 录了盘口的 ' + count(reply.totalRecorded) + ' 轮' +
        (reply.totalRecorded > reply.scannedRounds ? ', 只算最近 ' + count(reply.scannedRounds) + ' 轮' : '') + ')' +
        (most ? ', 其中 ' + count(most) + ' 轮跟着它中途卖过' : '') + (reply.missing ? ' · 还缺 ' + count(reply.missing) + ' 轮的逐笔' : '') +
        (reply.recordedMatched < calc.COPY_ROUNDS ? '。不到 ' + calc.COPY_ROUNDS + ' 轮, 运气成分大, 先别当真。' : '。')
    };
  };
  calc.COPY_ROUNDS = 30;        // 跟单实测不到这么多轮: 注明样本少

  // ---------- 交易类型: 一个地址像哪类交易者 ----------
  // 按成交行为推断, 不是平台标的身份。门槛照着真实数据里各类地址的分布定(见 README"地址的交易类型")。
  // 从上往下一条条看, 第一条对上的就是它: 盘前预挂 → 做市商 → 尾盘扫货 → 挂单押方向 → 套利 / 对冲 → 短线倒手 → 程序化押方向 → 大户 → 散户。
  var STYLE = calc.STYLE = {
    pre: 0.9,         // 买入额里开盘前成交的 ≥ 90%, 而且一笔主动吃单都没有(全是挂单成交): 盘前预挂
    pureNear: 0.03,   // 主动吃单不到成交额的 3%: 离"一笔都没有"很近(换一天可能就是盘前预挂)
    maker: 0.6,       // 挂单占比 ≥ 60%: 挂单为主
    both: 0.4,        // Up、Down 两边都有成交的轮次 ≥ 40%: 两边都做
    late: 0.6,        // 买入额里最后两段的占 60% 以上 ...
    high: 0.8,        // ... 而且均买价 ≥ 0.80: 尾盘扫货
    pair: 0.97,       // 两边都买的轮次里, 两边均价加起来不到 0.97 的(看板数好了, 门槛和服务端 PAIR_LOW 一样) ...
    pairShare: 0.5,   // ... 过半: 在锁利润(套利), 否则算对冲
    sold: 0.5,        // 中途卖出过的轮次 ≥ 50% ...
    resell: 0.5,      // ... 而且卖出额 ≥ 买入额的一半: 短线倒手
    busy: 0.5,        // 参与的轮次 ≥ 50% ...
    allDay: 0.8,      // ... 或者 80% 以上的小时里有成交(看的时段要有 12 个小时以上): 程序在跑。两样都要至少 30 轮
    botRounds: 30,
    wideHours: 12,
    big: 200,         // 每轮买入 ≥ 200 USDT: 大资金
    early: 0.5,       // 买入额里开盘前的占一半以上(还不到盘前预挂): 标"开盘前下单"
    few: 10,          // 不到 10 轮: 仅供参考
    enough: 30        // 不到 30 轮: 最多算"比较像"
  };

  // 判断要用的数。row: 这个地址在所选日期里的那一行(排行榜的; 多天的已经合并, 判断类型用的几列看板按天数好了, 见服务端 STYLE_FIELDS);
  // days: 所选日期里取到了的每一天。参与率、有成交的小时只算它有成交的那几天: 看 7 天时, 只来了一天、那天一整天都在的, 不会被平均成"偶尔来"。
  calc.styleMetrics = function (row, days) {
    var R = PB.R, key = row[0].toLowerCase(), n = row[R.rounds] || 0, active = 0, settled = 0, open = 0;
    days.forEach(function (day) {
      if (!day.index || !day.index.has(key)) return;
      active++;
      settled += day.settled;
      open += calc.openHours(day);
    });
    var buy = calc.buy(row), sell = calc.sell(row), pairs = row[R.pair_rounds] || 0, hours = row[R.active_hours] || 0;
    return {
      rounds: n, days: active, settled: settled,
      part: settled ? Math.min(1, n / settled) : null,             // 参与了它有成交的那几天里多少轮
      hours: hours, openHours: open,                                // 有成交的小时 / 那几天里有结算轮次的小时
      allDay: open ? Math.min(1, hours / open) : null,
      maker: calc.makerShare(row),
      taker: calc.takerVolume(row),                                  // 主动吃单的成交额(百万分之一 USDT; 只差四舍五入的算 0)
      takerShare: calc.volume(row) ? calc.takerVolume(row) / calc.volume(row) : null,
      takerRounds: calc.takerRounds(row),                            // 有主动吃单的轮数(旧快照里没有: null)
      both: n ? row[R.both_rounds] / n : null,
      late: calc.lateShare(row),
      avg: calc.avgBuy(row),
      pairs: pairs, pairLow: row[R.pair_low] || 0,
      pair: pairs ? row[R.pair_low] / pairs : null,                 // 两边都买的轮次里, 两边均价加起来不到 STYLE.pair 的占多少
      sold: n ? row[R.sold_rounds] / n : null,
      resell: buy ? sell / buy : sell > 0 ? Infinity : null,
      early: buy ? row[R.buy_pre] / buy : null,
      stake: n ? buy / n : null                                      // 每轮买入(百万分之一 USDT)
    };
  };
  // 一天里有已结算轮次的钟点有几个(算一次记在这一天上)
  calc.openHours = function (day) {
    if (day.openHours == null) {
      var D = PB.D, seen = new Set();
      for (var i = 0; i < day.rounds.length; i++) seen.add(calc.hourOf(day.rounds[i][D.start], day.utcOffset));
      day.openHours = seen.size;
    }
    return day.openHours;
  };

  // 十类按判断的先后, 和各自的名字
  calc.STYLE_KINDS = ['pre', 'maker', 'sniper', 'limit', 'arb', 'hedge', 'flip', 'bot', 'whale', 'retail'];
  calc.STYLE_NAMES = { pre: '盘前预挂', maker: '做市商', sniper: '尾盘扫货', limit: '挂单押方向', arb: '套利', hedge: '对冲', flip: '短线倒手', bot: '程序化押方向', whale: '大户', retail: '散户' };

  // 一条检查: 够不够门槛(pass), 离门槛近不近(near: 换一天很可能就落到另一边)。没有这个数的(比如没买过就没有均买价)算不够
  var UNMET = { pass: false, near: false };
  function meets(value, edge, near) {
    if (value == null || value !== value) return UNMET;
    return { pass: value >= edge, near: Math.abs(value - edge) < near };
  }
  function styleChecks(m) {
    var bot = m.rounds >= STYLE.botRounds, wide = m.openHours >= STYLE.wideHours, big = STYLE.big * PB.MICRO;
    return {
      pre: meets(m.early, STYLE.pre, 0.05),
      // 一笔主动吃单都没有; 有一点(不到成交额的 3%)的算接近
      pure: m.taker == null ? UNMET : { pass: m.taker === 0, near: m.taker > 0 && m.takerShare != null && m.takerShare < STYLE.pureNear },
      maker: meets(m.maker, STYLE.maker, 0.08),
      both: meets(m.both, STYLE.both, 0.08),
      late: meets(m.late, STYLE.late, 0.08),
      high: meets(m.avg, STYLE.high, 0.05),
      pair: m.pair == null ? UNMET : { pass: m.pair > STYLE.pairShare, near: Math.abs(m.pair - STYLE.pairShare) < 0.08 },
      sold: meets(m.sold, STYLE.sold, 0.08),
      resell: meets(m.resell, STYLE.resell, 0.08),
      busy: bot ? meets(m.part, STYLE.busy, 0.08) : UNMET,
      allDay: bot && wide ? meets(m.allDay, STYLE.allDay, 0.08) : UNMET,
      big: meets(m.stake, big, big * 0.2)
    };
  }
  function styleKind(pass) {
    if (pass.pre && pass.pure) return 'pre';
    if (pass.maker && pass.both) return 'maker';
    if (pass.late && pass.high) return 'sniper';
    if (pass.maker) return 'limit';
    if (pass.both) return pass.pair ? 'arb' : 'hedge';
    if (pass.sold && pass.resell) return 'flip';
    if (pass.busy || pass.allDay) return 'bot';
    if (pass.big) return 'whale';
    return 'retail';
  }
  // m 是 calc.styleMetrics 的结果。返回: 它是哪一类(kind); 像到什么程度(level: strong 很像 / fair 比较像 / weak 轮数太少, 仅供参考);
  // 每条检查的结果(checks); 离门槛近的检查换到另一边会是哪一类(also: [{ kind, checks: [是哪几条检查] }]); 附加的标签(tags: allDay / big / early)
  calc.style = function (m) {
    var checks = styleChecks(m), pass = {}, also = [], tags = [];
    Object.keys(checks).forEach(function (key) { pass[key] = checks[key].pass; });
    var kind = styleKind(pass);
    Object.keys(checks).forEach(function (key) {
      if (!checks[key].near) return;
      var flipped = Object.assign({}, pass);
      flipped[key] = !pass[key];
      var other = styleKind(flipped);
      if (other === kind) return;
      var known = also.filter(function (item) { return item.kind === other; })[0];
      if (known) known.checks.push(key); else also.push({ kind: other, checks: [key] });
    });
    var level = m.rounds < STYLE.few ? 'weak' : also.length || m.rounds < STYLE.enough ? 'fair' : 'strong';
    if (kind !== 'bot' && (pass.busy || pass.allDay)) tags.push('allDay');
    if (kind !== 'whale' && pass.big) tags.push('big');
    if (kind !== 'pre' && m.early != null && m.early >= STYLE.early) tags.push('early');
    return { kind: kind, level: level, checks: checks, also: also, tags: tags };
  };
  // 对手方按交易类型合计。items 是对手方页合并好的对手: { kind, usd, edge, self }; 自成交那一行不算。
  // 返回各组 { kind, peers, usd, edge, won, lost }: 按 STYLE_KINDS 的先后, 只列有对手的; kind 不是这十类之一的(排行榜里找不到, 判断不了)归到 'unknown', 放最后
  calc.peerKinds = function (items) {
    var groups = {};
    items.forEach(function (item) {
      if (item.self) return;
      var key = calc.STYLE_KINDS.indexOf(item.kind) >= 0 ? item.kind : 'unknown';
      var group = groups[key] || (groups[key] = { kind: key, peers: 0, usd: 0, edge: 0, won: 0, lost: 0 });
      group.peers += 1;
      group.usd += item.usd;
      group.edge += item.edge;
      if (item.edge > 0) group.won += 1;
      else if (item.edge < 0) group.lost += 1;
    });
    return calc.STYLE_KINDS.concat(['unknown']).map(function (key) { return groups[key]; }).filter(Boolean);
  };

  // 一轮的对手方(地址页"这一轮的对手方"、实时监控的"对手方")按哪一列排: 份额(默认)、输赢、若涨 / 若跌的输赢、成交额、
  // 笔数、它吃单占比、买入、卖出、第一笔成交的时间。rows 里每个对手是 { address, shares, edge, ifA, ifB, usd, fills, taker, buy, sell, first };
  // dir 是 'asc'(从小到大)或 'desc'。一样大的按成交额从大到小、再按地址排, 每次排出来的先后都一样。不改原来的数组
  var PEER_SORT = {
    shares: function (row) { return row.shares; }, edge: function (row) { return row.edge; }, ifA: function (row) { return row.ifA; }, ifB: function (row) { return row.ifB; },
    usd: function (row) { return row.usd; }, fills: function (row) { return row.fills; }, taker: function (row) { return row.usd ? row.taker / row.usd : 0; },
    buy: function (row) { return row.buy; }, sell: function (row) { return row.sell; }, time: function (row) { return row.first; }
  };
  calc.PEER_SORTS = Object.keys(PEER_SORT);
  calc.sortPeers = function (rows, key, dir) {
    var pick = PEER_SORT[key] || PEER_SORT.shares, sign = dir === 'asc' ? 1 : -1;
    function value(row) { var number = pick(row); return typeof number === 'number' && isFinite(number) ? number : -Infinity; }
    return rows.slice().sort(function (a, b) {
      var x = value(a), y = value(b);
      if (x !== y) return x < y ? -sign : sign;
      if (a.usd !== b.usd) return b.usd - a.usd;
      var p = String(a.address).toLowerCase(), q = String(b.address).toLowerCase();
      return p < q ? -1 : p > q ? 1 : 0;
    });
  };
  // 点表头: 点的是正在排的那一列就倒过来, 换了一列就先从大到小
  calc.nextPeerSort = function (sort, key) {
    return sort && sort.key === key ? { key: key, dir: sort.dir === 'desc' ? 'asc' : 'desc' } : { key: key, dir: 'desc' };
  };

  // 对手方页"同步下单地址"那张表按哪一列排: close15s 同步强弱(默认, 就是服务端排好的先后: 首尾双同步多、场次重合度高的在前)、
  // overlap 重合场次、sameRate 同向率、avgGap 首笔平均差几秒(不分谁早谁晚)、peerPnl 对方在重合轮次里的盈亏。
  // sort 是 { key, dir }, dir 是 'asc'(从小到大)或 'desc'。一样大的照默认的先后, 没有值的都在最后。不改原来的数组
  var COHORT_SORT = {
    overlap: function (row) { return row.overlap; },
    sameRate: function (row) { return row.sameRate; },
    avgGap: function (row) { return row.avgGap == null ? null : Math.abs(row.avgGap); },
    peerPnl: function (row) { return row.peerPnl; }
  };
  calc.sortCohorts = function (rows, sort) {
    var value = sort && COHORT_SORT[sort.key];
    if (value) return calc.sortBy(rows, value, sort.dir);
    return sort && sort.dir === 'asc' ? rows.slice().reverse() : rows.slice();
  };
  // 点表头: 点的是正在排的那一列就倒过来; 换了一列先从大到小, 时差先从小到大(最接近的在前, 和双钱包对比里的一样)
  calc.nextCohortSort = function (sort, key) {
    if (sort && sort.key === key) return { key: key, dir: sort.dir === 'desc' ? 'asc' : 'desc' };
    return { key: key, dir: key === 'avgGap' ? 'asc' : 'desc' };
  };

  // 排行榜"谁在赚钱"那张表按哪一列排: order 本来的先后(交易类型、成交方式本来的顺序)、count 地址数、win 盈利占比、
  // pnl 合计盈亏、each 平均每个。groups 里每一组是 { count, winners, pnl }, 传进来的先后就是本来的顺序; sort 是 { key, dir }
  // (dir: 'asc' 从小到大 / 'desc' 从大到小), 没有或认不得的照本来的顺序。一样大的照本来的顺序; 按数排时, 一个地址都没有的组
  // (按成交方式分时会有)没有可比的数, 不管从大到小还是从小到大都放在最后。不改原来的数组
  var GROUP_SORT = {
    count: function (g) { return g.count || null; },
    win: function (g) { return g.count ? g.winners / g.count : null; },
    pnl: function (g) { return g.count ? g.pnl : null; },
    each: function (g) { return g.count ? g.pnl / g.count : null; }
  };
  calc.GROUP_SORTS = ['order'].concat(Object.keys(GROUP_SORT));
  calc.sortGroups = function (groups, sort) {
    var key = sort && sort.key, sign = sort && sort.dir === 'desc' ? -1 : 1, pick = GROUP_SORT[key];
    if (!pick && key !== 'order') return groups.slice();
    return groups.map(function (group, index) {
      var value = pick ? pick(group) : index;
      return { group: group, index: index, value: typeof value === 'number' && isFinite(value) ? value : null };
    }).sort(function (a, b) {
      if ((a.value === null) !== (b.value === null)) return a.value === null ? 1 : -1;
      if (a.value !== b.value) return a.value < b.value ? -sign : sign;
      return a.index - b.index;
    }).map(function (item) { return item.group; });
  };
  // 点表头: 点的是正在排的那一列就倒过来; 换了一列, 数先从大到小, "类型"(本来的顺序)先从头往下
  calc.nextGroupSort = function (sort, key) {
    if (sort && sort.key === key) return { key: key, dir: sort.dir === 'desc' ? 'asc' : 'desc' };
    return { key: key, dir: key === 'order' ? 'asc' : 'desc' };
  };

  // ---------- 策略: 从各轮的概况里找规律 ----------
  // 一轮的价格走势(path)是开盘前 + 把一轮十等分, 每一格里 Up 的成交均价(那一格没有成交是 null); 买 Down 的价格按 1 − Up 算。
  calc.PATTERN_FIELDS = ['start', 'win', 'startPrice', 'endPrice', 'volume', 'path', 'flow'];
  calc.TAKER_FEE = 0.02;        // 吃单费率(平台目前是 2%): 手续费 = 费率 × min(价格, 1 − 价格) × 份数, 从买到的份额里扣
  calc.STREAK_MAX = 6;          // 连续几轮: 1 ~ 5 轮各算各的, 6 轮以上合在一起
  // 按价格 price 吃单买 1 USDT、拿到结算, 兑付 payout(赢 1 / 平局 0.5 / 输 0)时的盈亏。和 calc.copyRound、回测里的式子一样
  calc.betReturn = function (price, payout, fee) {
    var shares = (1 / price) * (1 - fee * Math.min(price, 1 - price) / price);
    return shares * payout - 1;
  };
  function payoutOf(side, win) { return win === 2 ? 0.5 : win === side ? 1 : 0; }
  // 第 bucket 格的价格买 side 那一边: { side, price }; 那一格没有成交, 或者价格太极端(低于 0.01 / 高于 0.99)就不买
  function priceAt(round, bucket, side) {
    var up = round.path[bucket];
    if (typeof up !== 'number' || !(up > 0 && up < 1)) return null;
    var price = side === 0 ? up : 1 - up;
    return price >= 0.01 && price <= 0.99 ? { side: side, price: price } : null;
  }
  // 看第 look 格谁领先(Up 的均价高于 0.5 就是 Up), 在下一格(fill)按均价买领先(leader 为 true)或者落后的一边
  function leaderAt(round, look, fill, leader) {
    var up = round.path[look];
    if (typeof up !== 'number' || up === 0.5 || !(up > 0 && up < 1)) return null;
    return priceAt(round, fill, (up > 0.5) === leader ? 0 : 1);
  }
  // 常见打法: pick(这一轮, 紧挨着的上一轮, 到上一轮为止的连续 { side, length }) -> 买哪边、什么价, 或者不买。只用下单那一刻已经知道的:
  // 开盘前的按开盘前那一格的均价买; 看上一轮谁赢(连着几轮)的, 要等上一轮收盘、也就是这一轮开盘时才知道, 按开盘后第一格的均价买
  // (以前按开盘前的均价: 那时候上一轮还没出结果, 等知道了, 那个价格已经买不到了, 会把亏钱的打法算成赚钱);
  // 盘中的看上一格谁领先, 在下一格按均价买(赢的时候多半比真去买贵一点, 偏保守)。
  // name 里的时刻按一轮多长算(5 分钟一轮: 一格 30 秒)
  calc.PATTERN_PLAYS = [
    { key: 'preUp', group: 'pre', pick: function (r) { return priceAt(r, 0, 0); } },
    { key: 'preDown', group: 'pre', pick: function (r) { return priceAt(r, 0, 1); } },
    { key: 'follow', group: 'open', pick: function (r, prev) { return prev && prev.win !== 2 ? priceAt(r, 1, prev.win) : null; } },
    { key: 'fade', group: 'open', pick: function (r, prev) { return prev && prev.win !== 2 ? priceAt(r, 1, 1 - prev.win) : null; } },
    { key: 'runFade', group: 'open', run: 3, pick: function (r, prev, run) { return run.length >= 3 ? priceAt(r, 1, 1 - run.side) : null; } },
    { key: 'runFollow', group: 'open', run: 3, pick: function (r, prev, run) { return run.length >= 3 ? priceAt(r, 1, run.side) : null; } },
    { key: 'lead', group: 'mid', look: 2, pick: function (r) { return leaderAt(r, 2, 3, true); } },
    { key: 'lag', group: 'mid', look: 2, pick: function (r) { return leaderAt(r, 2, 3, false); } },
    { key: 'leadMid', group: 'mid', look: 6, pick: function (r) { return leaderAt(r, 6, 7, true); } },
    { key: 'leadLate', group: 'late', look: 8, pick: function (r) { return leaderAt(r, 8, 9, true); } },
    { key: 'leadLast', group: 'late', look: 9, pick: function (r) { return leaderAt(r, 9, 10, true); } },
    { key: 'lagLate', group: 'late', look: 8, pick: function (r) { return leaderAt(r, 8, 9, false); } }
  ];
  // /api/rounds 的回答 -> 分出了结果(Up / Down / 平局)的各轮, 按开始时间排好
  calc.patternRounds = function (reply) {
    var at = {}, list = [];
    (reply.fields || []).forEach(function (name, index) { at[name] = index; });
    (reply.days || []).forEach(function (day) {
      (day.rounds || []).forEach(function (line) {
        var win = line[at.win];
        if (win !== 0 && win !== 1 && win !== 2) return;
        list.push({ start: line[at.start], win: win, date: day.date, offset: day.utcOffset || 0, interval: day.interval || 300,
          open: line[at.startPrice], close: line[at.endPrice], volume: line[at.volume] || 0, path: line[at.path] || [], flow: line[at.flow] || [] });
      });
    });
    list.sort(function (a, b) { return a.start - b.start; });
    return list;
  };
  // 这几天应有几轮(策略页的覆盖比例用): 一天按 slots 算; 还没过完、还没拉全的那天(complete 不是 true)只算已经结束的轮次
  // (info(date) 是看板给的这一天的状态, 有 ended; 近 24 小时的那一份里都结束了, 不用给 info); 平台上没有的(休市的时段, missing)不算;
  // 还在算(pending)、读不出来的日子没有 slots, 不算
  calc.expectedRounds = function (days, info) {
    return (days || []).reduce(function (sum, day) {
      if (!day || !day.slots) return sum;
      var known = !day.complete && info ? info(day.date) : null;
      var ended = known && known.ended != null ? Math.min(known.ended, day.slots) : day.slots;
      return sum + Math.max(0, ended - (day.missing || 0));
    }, 0);
  };
  // 一个打法的成绩: n 次、胜率(平局算半次)、平均买入价、每 1 USDT 的平均盈亏和它的标准误、每次投 stake 的合计和最大回撤、赚钱的天数
  function playScore(play, trades, stake) {
    var out = { key: play.key, group: play.group, n: trades.length, wins: 0, price: null, mean: null, err: null, total: 0, drawdown: 0, days: 0, upDays: 0 };
    if (!trades.length) return out;
    var sum = 0, square = 0, prices = 0, run = 0, peak = 0, byDay = new Map();
    trades.forEach(function (trade) {
      out.wins += trade.payout;
      prices += trade.price;
      sum += trade.ret;
      square += trade.ret * trade.ret;
      run += trade.ret * stake;
      peak = Math.max(peak, run);
      out.drawdown = Math.max(out.drawdown, peak - run);
      byDay.set(trade.date, (byDay.get(trade.date) || 0) + trade.ret);
    });
    var n = trades.length;
    out.price = prices / n;
    out.mean = sum / n;
    out.err = n > 1 ? Math.sqrt(Math.max(0, (square - sum * sum / n) / (n - 1)) / n) : null;
    out.total = sum * stake;
    out.days = byDay.size;
    byDay.forEach(function (value) { if (value > 0) out.upDays++; });
    return out;
  }
  // "多早能看出结果": 样本够的几段(按时间先后, 每段 { n, wins, price }, price 是领先一边的均价之和)里, 准的比例和领先一边的价格
  // 怎么变: 'up' 一路变高、'down' 一路变低、'flat' 差不多、'peak' 中间比两头都高、'dip' 中间比两头都低、'mixed' 有起有落。
  // 准的比例差 5 个百分点以上、价格差 0.02 以上才算变了; "一路变高"是首尾差够了、中间也没有哪一步明显往回走
  // (以前只比首尾: 50% → 90% → 60% 会说成越来越高)。另给 rateChange / priceChange(末段减首段)、rateAt / priceAt
  // (中间最高或最低的是第几段, 不是 peak / dip 时是 null)。不到两段就没有趋势(null)
  calc.LEAD_RATE_STEP = 0.05;
  calc.LEAD_PRICE_STEP = 0.02;
  function trendShape(values, step) {
    var eps = 1e-9, first = values[0], last = values[values.length - 1], change = last - first;
    var rises = true, falls = true, top = -1, bottom = -1;
    for (var i = 1; i < values.length; i++) {
      if (values[i] - values[i - 1] <= -step + eps) rises = false;
      if (values[i] - values[i - 1] >= step - eps) falls = false;
      if (i < values.length - 1) {
        if (top < 0 || values[i] > values[top]) top = i;
        if (bottom < 0 || values[i] < values[bottom]) bottom = i;
      }
    }
    var peak = top > 0 && values[top] - Math.max(first, last) >= step - eps, dip = bottom > 0 && Math.min(first, last) - values[bottom] >= step - eps;
    var way = peak && dip ? 'mixed' : peak ? 'peak' : dip ? 'dip'
      : change >= step - eps ? (rises ? 'up' : 'mixed') : change <= -step + eps ? (falls ? 'down' : 'mixed') : 'flat';
    return { way: way, change: Math.round(change * 1e4) / 1e4, at: way === 'peak' ? top : way === 'dip' ? bottom : null };
  }
  calc.leadTrend = function (points) {
    if (!points || points.length < 2) return { rate: null, price: null };
    var rate = trendShape(points.map(function (point) { return point.wins / point.n; }), calc.LEAD_RATE_STEP);
    var price = trendShape(points.map(function (point) { return point.price / point.n; }), calc.LEAD_PRICE_STEP);
    return { rate: rate.way, price: price.way, rateChange: rate.change, priceChange: price.change, rateAt: rate.at, priceAt: price.at };
  };
  // 把 leadTrend 的结果说成话(策略页"多早能看出结果"): { rate: '中段最高(开盘 1:00 时), 末段比首段高 10 个百分点', price: … }。
  // names[i] 是第 i 段叫什么
  calc.leadWords = function (trend, names) {
    var fmt = PB.fmt;
    function points(change) { return fmt.num(Math.abs(change) * 100, 0) + ' 个百分点'; }
    function say(way, change, at, words, gap) {
      var ends = Math.abs(change) < 0.005 ? '末段和首段差不多' : '末段比首段' + (change > 0 ? words.more : words.less) + ' ' + gap;
      if (way === 'up') return words.rising + '(' + words.more + '了 ' + gap + ')';
      if (way === 'down') return words.falling + '(' + words.less + '了 ' + gap + ')';
      if (way === 'flat') return '差不多';
      if (way === 'peak') return words.top + '(' + names[at] + '), ' + ends;
      if (way === 'dip') return words.bottom + '(' + names[at] + '), ' + ends;
      return words.mixed + ', ' + ends;
    }
    return {
      rate: say(trend.rate, trend.rateChange, trend.rateAt, { more: '高', less: '低', rising: '越来越高', falling: '反而越来越低', top: '中段最高', bottom: '中段最低', mixed: '有起有落' },
        points(trend.rateChange)),
      price: say(trend.price, trend.priceChange, trend.priceAt, { more: '贵', less: '便宜', rising: '越来越贵', falling: '反而越来越便宜', top: '中段最贵', bottom: '中段最便宜', mixed: '有涨有跌' },
        fmt.price(Math.abs(trend.priceChange), 2))
    };
  };
  // 比例 rate(样本 n)离一半差了两个标准差以上: 不太像运气
  calc.offHalf = function (rate, n) { return n > 0 && Math.abs(rate - 0.5) >= 2 * Math.sqrt(0.25 / n); };
  // 次数够多(30 次以上)才拿来说规律
  calc.STREAK_ENOUGH = 30;
  // 策略页"连续以后"那一句(streaks 是 calc.patterns 的 streaks; 连着 3 轮的一次都没有就是 null)。看到的结果和能不能当规律分开说:
  // 次数够、离一半差得多的算规律("明显多"); 一边倒、但次数不到 30 的照实写样本内几次里几次, 注明样本少
  // (不拿它说规律, 也不说"押反转、押接着都没有优势": 打法的表里它可能正赚得多, 两处对不上)
  calc.streakNote = function (streaks) {
    var fmt = PB.fmt, three = streaks && streaks[2], enough = calc.STREAK_ENOUGH;
    if (!three || !three.n) return null;
    function after(cell) { return '连着 ' + cell.k + (cell.k === calc.STREAK_MAX ? ' 轮以上' : ' 轮') + '以后'; }
    var odd = streaks.filter(function (cell) { return cell.n >= enough && calc.offHalf(cell.same / cell.n, cell.n); });
    var lopsided = streaks.filter(function (cell) { return cell.n >= 5 && cell.n < enough && calc.offHalf(cell.same / cell.n, cell.n); });
    var said = '连着 3 轮同一边以后, 下一轮接着是这一边的 ' + fmt.pct(three.same / three.n, 0) + '(' + fmt.int(three.n) + ' 次)。';
    if (odd.length) said += odd.map(function (cell) {
      var rate = cell.same / cell.n;
      return after(cell) + (rate > 0.5 ? '接着' : '反过来') + '的明显多(接着的 ' + fmt.pct(rate, 0) + ', ' + fmt.int(cell.n) + ' 次)';
    }).join('; ') + '。';
    if (lopsided.length) said += '样本内一边倒的: ' + lopsided.map(function (cell) {
      return after(cell) + (cell.same * 2 > cell.n ? ' ' + cell.same + '/' + cell.n + ' 次接着' : ' ' + (cell.n - cell.same) + '/' + cell.n + ' 次反转');
    }).join('; ') + ' —— 次数不到 ' + enough + ', 样本较少, 不能当规律。';
    if (!odd.length && !lopsided.length) said += '看不出连了几轮以后更容易反转或者接着。';
    return said;
  };

  // 从各轮里找规律。rounds: calc.patternRounds 的结果; options.fee 吃单费率, options.stake 每次投多少(算合计用)。返回:
  // - up / down / ties: 各赢了几轮(rounds 是一共几轮)
  // - lead[格]: { n, wins, price } 这一格里领先(Up 均价不是正好 0.5)的一边最后赢了几轮(平局不算), 领先一边的平均价格之和
  // - streaks[k - 1]: 紧挨着的轮次里, 正好连着 k 轮同一边(最后一项是 STREAK_MAX 轮以上)以后, 下一轮 { n, same, up: { n, same }, down: { n, same } }
  //   (平局、中间缺了轮次都会断开; 下一轮是平局的不算)
  // - plays: 每个常见打法的成绩(见 playScore), 顺序同 PATTERN_PLAYS
  calc.patterns = function (rounds, options) {
    options = options || {};
    var fee = options.fee == null ? calc.TAKER_FEE : options.fee, stake = options.stake || 100;
    var out = { rounds: rounds.length, up: 0, down: 0, ties: 0, lead: [], streaks: [], plays: [] };
    var buckets = rounds.reduce(function (most, round) { return Math.max(most, round.path.length); }, 0);
    for (var b = 0; b < buckets; b++) out.lead.push({ n: 0, wins: 0, price: 0 });
    for (var k = 0; k < calc.STREAK_MAX; k++) out.streaks.push({ k: k + 1, n: 0, same: 0, up: { n: 0, same: 0 }, down: { n: 0, same: 0 } });
    var trades = calc.PATTERN_PLAYS.map(function () { return []; });
    var run = { side: null, length: 0 };
    rounds.forEach(function (round, index) {
      if (round.win === 0) out.up++;
      else if (round.win === 1) out.down++;
      else out.ties++;
      var before = index > 0 ? rounds[index - 1] : null;
      var prev = before && round.start === before.start + round.interval ? before : null;
      if (!prev) run = { side: null, length: 0 };
      // 连续以后的下一轮
      if (run.length > 0 && round.win !== 2) {
        var cell = out.streaks[Math.min(run.length, calc.STREAK_MAX) - 1], part = run.side === 0 ? cell.up : cell.down, same = round.win === run.side ? 1 : 0;
        cell.n++; cell.same += same; part.n++; part.same += same;
      }
      // 各格里领先的一边
      if (round.win !== 2) {
        round.path.forEach(function (up, bucket) {
          if (typeof up !== 'number' || up === 0.5 || !(up >= 0 && up <= 1)) return;
          var slot = out.lead[bucket];
          slot.n++;
          slot.price += Math.max(up, 1 - up);
          if ((up > 0.5 ? 0 : 1) === round.win) slot.wins++;
        });
      }
      // 常见打法
      calc.PATTERN_PLAYS.forEach(function (play, at) {
        var bet = play.pick(round, prev, run);
        if (!bet) return;
        var payout = payoutOf(bet.side, round.win);
        trades[at].push({ date: round.date, price: bet.price, payout: payout, ret: calc.betReturn(bet.price, payout, fee) });
      });
      // 这一轮算进连续里(给下一轮用)
      if (round.win === 2) run = { side: null, length: 0 };
      else if (run.length > 0 && run.side === round.win) run = { side: round.win, length: run.length + 1 };
      else run = { side: round.win, length: 1 };
    });
    out.plays = calc.PATTERN_PLAYS.map(function (play, at) { return playScore(play, trades[at], stake); });
    return out;
  };
  // 平均数离 0 不到两个标准误: 多半是运气(样本太少也算)
  calc.isNoise = function (mean, err) { return mean == null || err == null || Math.abs(mean) < 2 * err; };

  // ---------- 订单簿 ----------
  // 接口按 Up 报价: bids 是想买 Up 的挂单, asks 是想卖 Up 的挂单, 每一档是 [价格, 份数], 最优的在前。
  // 想卖 Up 的挂单同时也就是想买 Down 的(价格是 1 - p), 所以看 Down(side = 1)时把两边对调、价格取补数。
  calc.bookSides = function (raw, side) {
    if (side !== 1) return { bids: raw.bids || [], asks: raw.asks || [] };
    function flip(levels) { return (levels || []).map(function (level) { return [Math.round((1 - level[0]) * 10000) / 10000, level[1]]; }); }
    return { bids: flip(raw.asks), asks: flip(raw.bids) };
  };
  // 这份盘口有多新。有两个时间: fetchedAt 是看板最近一次从接口拿到它的时刻(看板的钟), updatedAt 是交易所标的
  // "盘口最后变动的时刻"(交易所的钟, 接口没给就是 null)。接口偶尔会把一份旧盘口当成新的反复给出来: 这时 fetchedAt
  // 一直在走, updatedAt 却停在原地 —— 只看前者, 旧盘口就会被当成实时的。
  // 返回 fetched: 看板已经多少秒没拿到新的了; idle: 拿到的这一份在交易所那边已经多少秒没变过(不知道就是 null)。
  // 两边的钟可能有固定的偏差, 所以 idle 算的是"两个时间的差"比见过的最小值多出多少; 这个最小值由调用方记着,
  // 每次把上一次返回的 floor 传回来(第一次传 null)。
  calc.bookAge = function (raw, now, floor) {
    var lag = raw.updatedAt == null ? null : raw.fetchedAt - raw.updatedAt;
    var least = lag == null ? (floor == null ? null : floor) : (floor == null ? lag : Math.min(floor, lag));
    return { fetched: now - raw.fetchedAt, idle: lag == null ? null : lag - least, floor: least };
  };
  // 盘口在交易所那边超过这么多秒没变过, 就不当它是实时的(和回测里 --max-lag 的默认值一样)
  calc.BOOK_IDLE = 10;
  // 订单簿上面那行小字写什么、这份盘口还能不能当实时的看。整个页面建一个, 每画一次问一次: 它自己记着两边的钟差
  // (bookAge 的 floor)。when: "08:35–08:40 这一轮"这样的说明; data: 看板服务给的 { book, error }, 还没拿到是 null;
  // now: 现在(秒); failed: 看板服务本身连不上; next: 看的是下一轮。
  // 返回 text 和 doubtful(要标红, 按这份盘口做的估算也要注明)。里面分两种"不新":
  //   stale: 看板这边好几秒没拿到新的了(接口报错、网络不通)。
  //   idle: 每秒都拿到了, 但拿到的这一份在交易所那边很久没变过 —— 开盘前挂单的人少, 这很平常; 开盘之后盘口每秒都在变,
  //         这样多半是接口把旧盘口当成新的给了出来, 不能当实时的看
  calc.bookWatch = function () {
    var floor = null;
    return function (when, data, now, failed, next) {
      var raw = data && data.book, ages = raw ? calc.bookAge(raw, now, floor) : null;
      if (ages) floor = ages.floor;
      var stale = ages != null && ages.fetched > 6;
      var idle = !stale && ages != null && ages.idle != null && ages.idle > calc.BOOK_IDLE;
      var text = failed ? '连不上看板服务, 正在重试…'
        : !raw ? when
        : stale ? when + ' · 已经 ' + Math.round(ages.fetched) + ' 秒没有更新' + (data.error ? '(' + data.error + ')' : '')
        : idle ? when + ' · 每秒在取, 但这份盘口在交易所那边已经 ' + Math.round(ages.idle) + ' 秒没有变过' + (next ? '(开盘前常见)' : ', 可能是接口给了旧数据')
        : when + ' · 每秒更新';
      return { text: text, doubtful: !!(failed || stale || (idle && !next)) };
    };
  };
  // 磁盘快满了该怎么说。disk: 看板服务给的 { total, free, spare, room, low, full }(读不出来是 null); held: 后台同步
  // 已经因为空间不够停下了(空间回升一点之后才恢复, 所以这时候 full 可能已经是 false); book: 是不是录制卡片上的那一句。
  // 空间充裕返回 null; 否则返回 { title, text, full }。room 里算上了数据文件里清理旧数据空出来的地方: 盘满了但文件里
  // 有地方, 照常写, 不用提醒
  calc.diskNote = function (disk, held, book) {
    if (!disk || !(disk.full || disk.low || held)) return null;
    var fmt = PB.fmt, room = fmt.bytes(disk.room), full = !!(disk.full || held);
    var tip = book ? '可以设 PREDICT_BOOK_KEEP_DAYS 只保留最近几天的订单簿, 或者换一块大一点的盘。'
      : '可以设 PREDICT_CACHE_KEEP_DAYS(排行缓存)或 PREDICT_BOOK_KEEP_DAYS(订单簿)只保留最近几天, 或者换一块大一点的盘。';
    var text = !full ? (book ? '订单簿' : '') + '还能写 ' + room + '(整块盘 ' + fmt.bytes(disk.total) + ')。' + tip
      : book ? '能写的空间只剩 ' + room + ', 录制器现在不存新的订单簿(每一轮的结算结果照常记), 腾出空间以后自动接着存。' + tip
      : '能写的空间只剩 ' + room + ': 新的轮次先不拉了(在录订单簿的话, 订单簿也先不存), 已经缓存的照常能看; 腾出空间以后自动接着来。' + tip;
    return { title: '磁盘快满了', text: text, full: full };
  };
  // 停更、换新协议的横幅写什么(health: /api/status 里的 health, 见看板的 health.rs; series: 正在看的市场; now: 现在, 秒):
  // stopped 哪几个市场停在几点、为什么、什么时候自动再试; waiting 正在看的这个市场在等平台结算;
  // moved 换到(要换到)看板读不了的新协议上的市场, key 是"知道了"记的是哪几个, here 是正在看的市场已经换过去了(一直写着, 不能收起)。
  // 没有的是 null; 磁盘快满了另有横幅(diskNote)。正在看的市场排在前面。
  // 看板启动以后接口一次都没连上过的(unreached): 看到的全是以前存下来的, 标题写明白; 刚重启、正在看的市场下一轮还没出来的, 数据还不算旧
  var STOPPED = { key: 1, store: 1, api: 1, data: 1, empty: 1, stuck: 1, unreached: 1 }, HEALTH_SHOWN = 4;
  calc.stamp = function (seconds, offset, now) {
    var fmt = PB.fmt;
    return fmt.monthDay(seconds, offset) === fmt.monthDay(now, offset) ? fmt.clock(seconds, offset) : fmt.dateTime(seconds, offset);
  };
  calc.stopped = function (market) { return !!(market && market.trouble && (STOPPED[market.trouble.cause] || market.trouble.cause === 'disk')); };
  calc.healthNotes = function (health, series, offset, now) {
    var notes = { stopped: null, waiting: null, moved: null }, stamp = function (at) { return calc.stamp(at, offset, now); };
    var markets = ((health && health.markets) || []).slice().sort(function (a, b) { return (b.series === series) - (a.series === series); });
    function some(list, write) {
      return list.slice(0, HEALTH_SHOWN).map(write).join('、') + (list.length > HEALTH_SHOWN ? ' 等 ' + list.length + ' 个市场' : '');
    }
    var groups = [], again = Infinity, mine = markets[0] && markets[0].series === series ? markets[0] : null;
    markets.forEach(function (market) {
      var trouble = market.trouble;
      if (!trouble || !STOPPED[trouble.cause]) return;
      if (trouble.retryAt > now) again = Math.min(again, trouble.retryAt);
      // 同一个原因的写在一起(接口出错的报错文字各不一样, 也算一个原因, 写第一个的)
      var same = groups.filter(function (group) { return group.cause === trouble.cause && (trouble.cause === 'api' || group.reason === trouble.reason); })[0];
      if (same) same.markets.push(market);
      else groups.push({ cause: trouble.cause, reason: trouble.reason, markets: [market] });
    });
    if (groups.length) {
      var cold = groups.every(function (group) { return group.cause === 'unreached'; });
      var fresh = cold && !!(mine && mine.latest) && now - mine.latest < (mine.interval || 0) + 60;
      notes.stopped = { title: fresh ? '还没连上 Predict 接口' : cold ? '现在是旧数据' : '数据停更了', text: groups.map(function (group) {
        return some(group.markets, function (market) { return market.label + (market.latest ? '停在 ' + stamp(market.latest) : '还没有数据'); }) + ': ' + group.reason;
      }).join('; ') + '。看板会自动再试' + (again < Infinity ? '(下一次 ' + stamp(again) + ')' : '') + ', 好了这条自己消失。这段时间榜单和各种提醒都停在上面的时间, 先别照着它下单。' };
    }
    if (mine && mine.trouble && mine.trouble.cause === 'unsettled') {
      notes.waiting = { title: '在等平台结算', text: mine.trouble.reason + ', 收盘已经 ' + Math.max(1, Math.round((now - mine.trouble.since) / 60)) + ' 分钟了。结算出来会自动补上。' };
    }
    var moved = markets.filter(function (market) { return market.switch; });
    if (moved.length) {
      var gone = moved.filter(function (market) { return market.switch.at <= now; }), here = !!(mine && mine.switch && mine.switch.at <= now);
      notes.moved = {
        title: gone.length ? '有市场换到 Predict 新协议上了' : '有市场要换到 Predict 新协议上',
        text: some(moved, function (market) { return market.label + '(' + stamp(market.switch.at) + ' 开盘的一轮起' + (market.switch.at > now ? '要换' : '已经换') + ')'; }) +
          '。这一版看板读不到新协议上的成交: 从那一轮起没有新的榜单、对手方和实时成交, 不是没人交易; 以前的数据不受影响。',
        key: moved.map(function (market) { return market.series + '@' + market.switch.at; }).sort().join(','), here: here
      };
    }
    return notes;
  };
  // 实时监控顶上那一句(data: /api/live 的回答, now: 现在, 秒; cut: 刚才那一次没连上看板, data 是上一次的)。
  // 后台上一次去取成交出错了(data.error): 一直写着"成交更新中断", 外加上次取成功是多久以前(round.polledAt; 一次都没成功过就不写),
  // 出错的原因放在 title 里; 没出错: "更新于 …", 按后台上次取到这一轮成交的时候算; 这一轮还一次都没取到(刚开盘、看板刚启动)就说正在取。
  // bad: 下面的成交不能当实时的看(标红、数字变淡): 连不上、出错了, 或者二十秒以上没有更新(平时几秒一次)
  calc.LIVE_OLD = 20;
  calc.liveStamp = function (data, now, cut) {
    var fmt = PB.fmt, round = data && data.round, at = round && round.polledAt;
    if (!data) return { text: '连不上看板服务, 正在重试…', title: '', bad: true };
    if (cut) return { text: '连不上看板 · 下面是' + (at ? ' ' + fmt.ago(now - at) + '的' : '') + '旧数据', title: '正在自动重试, 连上了马上更新', bad: true };
    if (data.error) return { text: '成交更新中断' + (at ? ' · 上次成功 ' + fmt.ago(now - at) : ''), title: String(data.error), bad: true };
    if (round && !at) return { text: '正在取这一轮的成交…', title: '', bad: false };
    at = at || data.now;
    return { text: at ? '更新于 ' + fmt.ago(now - at) : '正在更新', title: '', bad: !!at && now - at > calc.LIVE_OLD };
  };
  // ---------- 断线、没刷新成功时怎么写 ----------
  // 有多久: "25 秒" / "3 分钟" / "2 小时 5 分"
  calc.lasting = function (seconds) {
    var whole = Math.max(0, Math.round(seconds)), minutes = Math.round(whole / 60);
    if (whole < 90) return whole + ' 秒';
    if (minutes < 60) return minutes + ' 分钟';
    return Math.floor(minutes / 60) + ' 小时' + (minutes % 60 ? ' ' + minutes % 60 + ' 分' : '');
  };
  // 顶栏底下那条红的(look: PB.net.look 给的 { since, why }; 连得上、但看板一直报错的是 { since, why, sick: true }; offline: 浏览器说这台设备没网)。
  // title 是怎么回事, since 是从几点起没有新数据
  calc.cutNote = function (look, offline, offset, now) {
    var title = look.sick ? '看板出错了(' + look.why + ')' : offline ? '这台设备断网了' : '连不上看板' + (look.why && look.why !== '连不上看板' ? '(' + look.why + ')' : '');
    return { title: title, hint: '从 ' + calc.keptAt(look.since, offset, now) + ' 起就没有新数据了, 正在自动重试, 连上了这一条会自己收起' };
  };
  calc.cutAge = function (seconds) { return '已经 ' + calc.lasting(seconds) + '没有新数据, 页面上的都是旧的, 先别照着下单'; };
  // 本机钟上的一刻(毫秒)写成几点几分: 不是今天的带上日期
  calc.keptAt = function (at, offset, now) {
    var seconds = at / 1000 + (PB.clockSkew || 0), fmt = PB.fmt;
    return fmt.monthDay(seconds, offset) === fmt.monthDay(now, offset) ? fmt.clock(seconds, offset) : fmt.dateTime(seconds, offset);
  };
  // 所选的几天里, 有的没读出来(range.failed)、有的没刷新成功还在用以前那一份(range.kept): 页面最上面怎么写。都好好的是 null。
  // 只看一天的页面, 那一天没读出来它自己会说, 这里不重复
  calc.coverageNote = function (range, singleDay, offset, now) {
    var failed = singleDay ? [] : range.failed || [], kept = range.kept || [];
    if (!failed.length && !kept.length) return null;
    function each(list, write) {
      var groups = {};
      list.forEach(function (item) { (groups[item.error] = groups[item.error] || []).push(item); });
      return Object.keys(groups).map(function (reason) {
        return write(groups[reason].map(function (item) { return PB.dates.short(item.date); }).join('、'), reason, groups[reason]);
      });
    }
    var parts = each(failed, function (dates, reason) { return dates + ' 读取失败(' + reason + ')'; });
    if (failed.length) parts.push('下面的合计、排名和导出的 CSV 只算读到的日子');
    each(kept, function (dates, reason, items) {
      var oldest = Math.min.apply(null, items.map(function (item) { return item.at; }));
      parts.push(dates + ' 没刷新成功(' + reason + '), 用的还是 ' + calc.keptAt(oldest, offset, now) + ' 的数据');
    });
    return { title: failed.length ? '已计入 ' + range.days.length + ' / ' + range.dates.length + ' 天' : '数据没刷新成功', text: parts.join(' · ') };
  };

  // 数字框填得对不对(rule: { was 打开时的数, min, max, whole 只能是整数 }): 对的返回空, 不对的返回怎么改。
  // 没动过的不挑: 配置文件里手工写成范围外的, 别拦着改别的
  calc.numberWrong = function (text, rule) {
    text = String(text == null ? '' : text).trim();
    if (text !== '' && text === String(rule.was)) return '';
    var value = Number(text);
    if (text === '' || !isFinite(value)) return '要填数字';
    if (value < rule.min || value > rule.max) {
      // 价格按 0 ~ 1 填: 写 95 的多半是想填 95¢
      return '要在 ' + rule.min + ' ~ ' + rule.max + ' 之间' + (rule.max < 1 && value >= rule.min * 100 && value <= rule.max * 100 ? '(' + value + '¢ 填 ' + value / 100 + ')' : '');
    }
    return rule.whole && value % 1 ? '要填整数' : '';
  };

  // ---------- 平局提醒 ----------
  // 一轮收盘价和开盘价一样就判平局, 两边每份各兑 0.5(吃单的手续费白付)。正常行情里很少; 一连几轮平局、几个市场同一时刻
  // 收盘的都平, 多半是价格源停了(一直报同一个价, 或者不报)。看板的 /api/ties 给出各个市场最近几天的平局, 这里算出提醒用的样子。
  calc.TIE_RECENT = 3600;     // 页头横幅: 收盘在最近 1 小时里的平局
  calc.TIE_FRESH = 1800;      // 弹提示: 收盘 30 分钟以内的才算新出来的(看板补拉到的几小时前的平局不弹)
  // scope: 'crypto' 只看加密货币的市场(BTC / ETH / BNB 的价格源是一类, 断报时会一起平), 'all' 看板管的全部市场;
  // 看板没管加密货币的市场时就是全部。回答:
  //   markets: [{ series, label, group, interval, latest, streak(最近结算的那几轮连着几轮平局, 0 = 最近一轮没平),
  //              run(最近 1 小时里最长连着几轮), ties: [{ series, label, start, end, startPrice, endPrice }](从早到晚),
  //              days: [{ date, settled, ties }](从早到晚) }]
  //   recent: 最近 1 小时的平局(收盘晚的在前); together: 同一时刻收盘、几个市场都平的 [{ end, labels }](晚的在前);
  //   streak: 现在还连着平局最多的市场 { label, count }(没有连着 2 轮以上的是 null); ongoing: 有市场最近结算的一轮是平局;
  //   alarm: 'outage'(最近 1 小时有连着平局的, 或者几个市场同时平) / 'recent'(只是有平局) / null
  calc.tieView = function (reply, scope, now) {
    var all = (reply && reply.markets) || [], at = { start: 0, startPrice: 1, endPrice: 2 };
    ((reply && reply.tieFields) || []).forEach(function (name, index) { at[name] = index; });
    var crypto = all.filter(function (market) { return market.group === 'crypto'; });
    var chosen = scope === 'all' || !crypto.length ? all : crypto, dates = (reply && reply.dates) || [];
    var since = now - calc.TIE_RECENT;
    var markets = chosen.map(function (market) {
      var interval = market.interval > 0 ? market.interval : 300;
      var ties = (market.ties || []).map(function (line) {
        var start = line[at.start];
        return { series: market.series, label: market.label, start: start, end: start + interval,
          startPrice: line[at.startPrice] == null ? null : line[at.startPrice], endPrice: line[at.endPrice] == null ? null : line[at.endPrice] };
      });
      var starts = new Set(ties.map(function (tie) { return tie.start; }));
      var streak = 0;
      if (market.latest != null) while (starts.has(market.latest - streak * interval)) streak++;
      var run = 0, current = 0, previous = null;
      ties.forEach(function (tie) {
        if (tie.end <= since) return;
        current = previous != null && tie.start - previous === interval ? current + 1 : 1;
        previous = tie.start;
        run = Math.max(run, current);
      });
      return { series: market.series, label: market.label, group: market.group, interval: interval, latest: market.latest == null ? null : market.latest,
        streak: streak, run: run, ties: ties,
        days: dates.map(function (date, index) { var cells = (market.days || [])[index] || [0, 0]; return { date: date, settled: cells[0] || 0, ties: cells[1] || 0 }; }) };
    });
    var order = {};
    markets.forEach(function (market, index) { order[market.series] = index; });
    var recent = [];
    markets.forEach(function (market) { market.ties.forEach(function (tie) { if (tie.end > since) recent.push(tie); }); });
    recent.sort(function (a, b) { return b.end - a.end || order[a.series] - order[b.series]; });
    var byEnd = new Map();
    recent.forEach(function (tie) {
      var list = byEnd.get(tie.end) || [];
      if (!list.some(function (other) { return other.series === tie.series; })) list.push(tie);
      byEnd.set(tie.end, list);
    });
    var together = [];
    byEnd.forEach(function (list, end) {
      if (list.length < 2) return;
      list.sort(function (a, b) { return order[a.series] - order[b.series]; });
      together.push({ end: end, labels: list.map(function (tie) { return tie.label; }) });
    });
    together.sort(function (a, b) { return b.end - a.end; });
    var top = null;
    markets.forEach(function (market) { if (market.streak >= 2 && (!top || market.streak > top.count)) top = { label: market.label, count: market.streak }; });
    var outage = markets.some(function (market) { return market.run >= 2; }) || together.length > 0;
    return { markets: markets, recent: recent, together: together, streak: top,
      ongoing: markets.some(function (market) { return market.streak > 0; }), alarm: outage ? 'outage' : recent.length ? 'recent' : null };
  };
  // 这次新出来的平局(seen 里没记过的, 键是"系列名:开始时间"): 收盘 30 分钟以内的才算, 从早到晚
  calc.freshTies = function (view, seen, now) {
    var out = [];
    ((view && view.markets) || []).forEach(function (market) {
      market.ties.forEach(function (tie) { if (!seen[tie.series + ':' + tie.start] && tie.end >= now - calc.TIE_FRESH) out.push(tie); });
    });
    return out.sort(function (a, b) { return a.end - b.end; });
  };
  // 一轮的时间段 "12:10–12:15"(dated: 前面带上日期 "12-11 12:10–12:15")
  calc.tieSpan = function (tie, dated) {
    var fmt = PB.fmt, offset = PB.meta.utcOffset || 0;
    return (dated ? fmt.monthDay(tie.start, offset) + ' ' : '') + fmt.clock(tie.start, offset) + '–' + fmt.clock(tie.end, offset);
  };
  // 价格: 有几位小数写几位(最多 3 位), 带千分位
  calc.tiePrice = function (value) {
    if (value == null || !isFinite(value)) return '–';
    return PB.fmt.num(value, 3).replace(/(\.\d*?)0+$/, '$1').replace(/\.$/, '');
  };
  // 起止价那一句: 一样的写"起止价都是 X, 价格没变"; 不知道的不写
  calc.tiePriceNote = function (tie) {
    if (tie.startPrice == null || tie.endPrice == null) return '';
    return tie.startPrice === tie.endPrice ? '起止价都是 ' + calc.tiePrice(tie.startPrice) + ', 价格没变'
      : '起止价 ' + calc.tiePrice(tie.startPrice) + ' → ' + calc.tiePrice(tie.endPrice);
  };
  // 新出来的平局(fresh, calc.freshTies 给的)怎么提示: { bad(连着平局、几个市场同时平: 可能是价格源断了), title(浏览器通知的标题), text }
  calc.tieAlert = function (view, fresh) {
    if (!fresh || !fresh.length) return null;
    var markets = (view && view.markets) || [], groups = [];
    markets.forEach(function (market) {
      var mine = fresh.filter(function (tie) { return tie.series === market.series; });
      if (mine.length) groups.push({ market: market, ties: mine });
    });
    var ends = new Map();
    fresh.forEach(function (tie) { ends.set(tie.end, (ends.get(tie.end) || 0) + 1); });
    var together = [];
    ends.forEach(function (count) { if (count > 1) together.push(count); });
    var withEarlier = ((view && view.together) || []).some(function (group) { return ends.has(group.end); });
    // 加重(可能是价格源断了)和 Telegram 一样: 新出来的这一轮挨着另一轮平局、这个市场最近几轮连着平、或者几个市场同一时刻收盘都平。
    // 以前看的是最近一小时里有没有连着两轮: 一小时前连着平过、现在又单独平了一轮, 页面喊"先别下单", Telegram 只是普通提醒
    function adjacent(group) {
      var interval = group.market.interval, starts = new Set(group.market.ties.map(function (tie) { return tie.start; }));
      return group.ties.some(function (tie) { return starts.has(tie.start - interval) || starts.has(tie.start + interval); });
    }
    var bad = together.length > 0 || withEarlier || groups.some(function (group) { return group.market.streak >= 2 || adjacent(group); });
    var parts = groups.map(function (group) {
      var market = group.market, ties = group.ties, last = ties[ties.length - 1];
      if (market.streak >= 2) return market.label + '连着 ' + market.streak + ' 轮平局(最近一轮 ' + calc.tieSpan(last) + ')';
      var note = calc.tiePriceNote(last);
      return market.label + ' ' + ties.map(function (tie) { return calc.tieSpan(tie); }).join('、') + (ties.length > 1 ? ' 这 ' + ties.length + ' 轮' : ' 这一轮') +
        '判了平局' + (note ? '(' + note + ')' : '');
    });
    var shown = parts.length > 3 ? parts.slice(0, 3).concat(['另外还有 ' + (parts.length - 3) + ' 个市场']) : parts;
    return {
      bad: bad,
      title: bad ? '可能是价格源断了: 连着平局' : fresh.length > 1 ? '有 ' + fresh.length + ' 轮判了平局' : '有一轮判了平局',
      text: (bad ? '可能是价格源断了。' : '') + shown.join('; ') + '。平局时两边每份各兑 0.5' + (bad ? ', 先别下单, 等恢复正常再说。' : '。')
    };
  };
  // 平局记录的"每天几轮": 每一天(从早到晚) { date, ties, settled, markets: [{ label, ties }](这一天有平局的市场, 按看板管的先后) }
  calc.tieDays = function (view) {
    var markets = (view && view.markets) || [];
    if (!markets.length) return [];
    return markets[0].days.map(function (day, index) {
      var out = { date: day.date, ties: 0, settled: 0, markets: [] };
      markets.forEach(function (market) {
        var cell = market.days[index] || { ties: 0, settled: 0 };
        out.ties += cell.ties;
        out.settled += cell.settled;
        if (cell.ties) out.markets.push({ label: market.label, ties: cell.ties });
      });
      return out;
    });
  };
  // 平局记录的"平局的是哪几轮": 收盘晚的在前, 每轮 { tie, run(这个市场连着几轮都是平局, 这一轮在里面),
  // with(同一时刻收盘也平局的别的市场, 按看板管的先后) }
  calc.tieRows = function (view) {
    var markets = (view && view.markets) || [], rows = [], byEnd = new Map(), order = {};
    markets.forEach(function (market, index) {
      order[market.series] = index;
      var block = [];
      function flush() {
        block.forEach(function (tie) { rows.push({ tie: tie, run: block.length, with: [] }); });
        block = [];
      }
      market.ties.forEach(function (tie) {
        if (block.length && tie.start - block[block.length - 1].start !== market.interval) flush();
        block.push(tie);
      });
      flush();
    });
    rows.forEach(function (row) {
      var list = byEnd.get(row.tie.end) || [];
      list.push(row);
      byEnd.set(row.tie.end, list);
    });
    rows.forEach(function (row) {
      row.with = byEnd.get(row.tie.end).filter(function (other) { return other.tie.series !== row.tie.series; }).map(function (other) { return other.tie.label; });
    });
    return rows.sort(function (a, b) { return b.tie.end - a.tie.end || order[a.tie.series] - order[b.tie.series]; });
  };
  // 过多久再问一次平局(毫秒): 每一轮收盘后第 15 ~ 120 秒(结果陆续到的时候)5 秒一次, 平时 20 秒; 快到那段时间了就等到那时候
  calc.tieWait = function (now) {
    if (!isFinite(now)) return 20000;
    var since = ((now % 300) + 300) % 300;
    if (since >= 15 && since < 120) return 5000;
    var until = (since < 15 ? 15 - since : 300 - since + 15) * 1000;
    return Math.max(1000, Math.min(20000, Math.ceil(until)));
  };

  // 按价位的账(/api/versus 回答里的 levelFields + levels): 每个(价位, 方向, 买卖)一行 ->
  // [{ price(0.49), side(0 Up / 1 Down), buy, rounds, fills, shares, usd, worth, taker, edge }](份数、金额照旧是百万分之一, 和别处一样交给 fmt)。
  // edge 是拿到结算的输赢: 买入的 = 结算时值多少 − 花了多少, 卖出的 = 收了多少 − 结算时值多少(不含手续费和返佣)
  calc.levelRows = function (reply) {
    var at = {};
    ((reply && reply.levelFields) || []).forEach(function (name, index) { at[name] = index; });
    if (at.price == null) return [];
    return ((reply && reply.levels) || []).map(function (line) {
      var usd = line[at.usd], worth = line[at.worth], buy = line[at.buy] === 1;
      return { price: line[at.price] / 1000, side: line[at.side], buy: buy, rounds: line[at.rounds] || 0, fills: line[at.fills], shares: line[at.shares],
        usd: usd, worth: worth, taker: line[at.taker], edge: buy ? worth - usd : usd - worth };
    });
  };
  // 不分方向时每个(价位, 买卖)出现过的轮数(回答里的 levelRounds): "价位千分之一:买卖" -> 轮数
  calc.levelRounds = function (reply) {
    var out = new Map();
    ((reply && reply.levelRounds) || []).forEach(function (line) { out.set(line[0] + ':' + line[1], line[2]); });
    return out;
  };
  // 几份(几天的)按价位的账合在一起: 同一个价位、方向、买卖的加起来(轮数也加: 每天的轮次不重复)。
  // merge: 不分方向 —— 同一个价位、同是买(或卖)的 Up 和 Down 合成一行(side 是 null, 另记 up / down 各多少份);
  // 这时的轮数用 roundLists(和 lists 一一对应的 calc.levelRounds): 同一轮两边都在这个价位成交的只算一轮。
  // 价高的在前, 一样的价位买入在前、Up 在前
  calc.mergeLevels = function (lists, merge, roundLists) {
    var rows = new Map();
    (lists || []).forEach(function (list) {
      (list || []).forEach(function (item) {
        var key = Math.round(item.price * 1000) + ':' + (item.buy ? 1 : 0) + ':' + (merge ? '*' : item.side);
        var row = rows.get(key);
        if (!row) {
          row = { price: item.price, side: merge ? null : item.side, buy: item.buy, rounds: 0, fills: 0, shares: 0, usd: 0, worth: 0, taker: 0, edge: 0, up: 0, down: 0 };
          rows.set(key, row);
        }
        ['rounds', 'fills', 'shares', 'usd', 'worth', 'taker', 'edge'].forEach(function (name) { row[name] += item[name]; });
        if (item.side === 0) row.up += item.shares; else row.down += item.shares;
      });
    });
    if (merge && roundLists) {
      rows.forEach(function (row) {
        var key = Math.round(row.price * 1000) + ':' + (row.buy ? 1 : 0);
        row.rounds = roundLists.reduce(function (sum, known) { return sum + ((known && known.get(key)) || 0); }, 0);
      });
    }
    return Array.from(rows.values()).sort(function (a, b) {
      return b.price - a.price || (a.buy === b.buy ? 0 : a.buy ? -1 : 1) || (a.side || 0) - (b.side || 0);
    });
  };
  // 汇总页(/api/overall)的回答: 每个地址一行换成对象 { address, pnl, volume, rounds, wins, losses, fees, rebates, fills,
  // markets: [{ index, series, label, name, interval, pnl, volume, rounds, wins, losses, fees, rebates, fills }] }(各市场盈亏绝对值大的在前)。
  // 金额照旧是百万分之一
  var OVERALL_SUMS = ['pnl', 'volume', 'rounds', 'wins', 'losses', 'fees', 'rebates', 'fills'];
  calc.overallRows = function (reply) {
    var at = {}, own = {}, markets = (reply && reply.markets) || [];
    ((reply && reply.fields) || []).forEach(function (name, index) { at[name] = index; });
    ((reply && reply.marketFields) || []).forEach(function (name, index) { own[name] = index; });
    if (at.address == null) return [];
    return ((reply && reply.rows) || []).map(function (line) {
      var row = { address: line[at.address], markets: [] };
      OVERALL_SUMS.forEach(function (name) { row[name] = line[at[name]] || 0; });
      row.invested = picked(line, at.invested);
      if (at.last != null) row.last = picked(line, at.last);
      row.markets = (line[at.markets] || []).map(function (cells) {
        var index = cells[own.market], info = markets[index] || {};
        var item = { index: index, series: info.series || '', label: info.label || '?', name: info.name || info.label || '?', interval: info.interval || 0 };
        OVERALL_SUMS.forEach(function (name) { item[name] = cells[own[name]] || 0; });
        item.invested = picked(cells, own.invested);
        if (own.last != null) item.last = picked(cells, own.last);
        return item;
      });
      return row;
    });
  };
  // 手上的整份汇总(old)合上看板给的"那以后变了的"(delta: /api/overall 的 since): 和重新要来的整份一模一样, 先后也一样。
  // delta.rows 每行是 [地址, [动了的那几个市场各一格, 列同 marketFields], [不在榜上了的市场是第几个]], 最后一格是 null 的整行换掉;
  // delta.gone 是走了的地址; 合计、最后交易、先后在这里算。合完对一遍账: 一共几个地址, 每个市场有几个地址、盈亏、成交额,
  // 都要和 delta 里各市场的概况一样, 对不上的返回 null(整份重新要)。old 不动, 别处可能还在用
  calc.mergeOverall = function (old, delta) {
    var at = {}, own = {}, rows = new Map();
    delta.fields.forEach(function (name, index) { at[name] = index; });
    delta.marketFields.forEach(function (name, index) { own[name] = index; });
    var sums = OVERALL_SUMS.concat('invested').map(function (name) { return [at[name], own[name]]; });
    function line(address, cells) {
      var row = delta.fields.map(function () { return 0; });
      cells.sort(function (a, b) { return Math.abs(b[own.pnl]) - Math.abs(a[own.pnl]) || a[own.market] - b[own.market]; });
      cells.forEach(function (cell) {
        sums.forEach(function (pair) { row[pair[0]] += cell[pair[1]]; });
        row[at.last] = Math.max(row[at.last], cell[own.last]);
      });
      row[at.address] = address;
      row[at.markets] = cells;
      return row;
    }
    old.rows.forEach(function (row) { rows.set(row[at.address].toLowerCase(), row); });
    delta.gone.forEach(function (address) { rows.delete(address); });
    var known = delta.rows.every(function (change) {
      var key = change[0].toLowerCase(), was = change[2] && rows.get(key), cells = new Map();
      if (change[2] && !was) return false;
      if (was) was[at.markets].forEach(function (cell) { cells.set(cell[own.market], cell); });
      (change[2] || []).forEach(function (market) { cells.delete(market); });
      change[1].forEach(function (cell) { cells.set(cell[own.market], cell); });
      rows.set(key, line(change[0], Array.from(cells.values())));
      return true;
    });
    if (!known || rows.size !== delta.count) return null;
    var tally = delta.markets.map(function () { return [0, 0, 0]; });
    rows.forEach(function (row) {
      row[at.markets].forEach(function (cell) {
        var sum = tally[cell[own.market]];
        sum[0] += 1;
        sum[1] += cell[own.pnl];
        sum[2] += cell[own.volume];
      });
    });
    var agree = delta.markets.every(function (market, index) {
      return tally[index][0] === market.addresses && tally[index][1] === market.pnl && tally[index][2] === market.volume;
    });
    if (!agree) return null;
    var whole = Object.assign({}, delta, { rows: Array.from(rows.values()).sort(function (a, b) {
      return b[at.pnl] - a[at.pnl] || b[at.volume] - a[at.volume] || (a[at.address] < b[at.address] ? -1 : 1);
    }) });
    delete whole.since;
    delete whole.gone;
    return whole;
  };
  // 投入(算 ROI 用)是后来加的一格: 回答里没有这一列(更早的看板)就是 null, ROI 写"–"
  function picked(cells, at) { return at == null || cells[at] == null ? null : cells[at]; }
  // 汇总页只要一个地址时的每一天(回答里的 daily, 各列见 dailyFields; 各市场那一格同 marketFields): 从早到晚
  // [{ date, pnl, volume, rounds, wins, losses, fees, rebates, fills, markets: [{ index, series, label, name, interval, pnl, volume, … }] }]
  calc.overallDaily = function (reply) {
    var at = {}, own = {}, markets = (reply && reply.markets) || [];
    ((reply && reply.dailyFields) || []).forEach(function (name, index) { at[name] = index; });
    ((reply && reply.marketFields) || []).forEach(function (name, index) { own[name] = index; });
    if (at.date == null) return [];
    return ((reply && reply.daily) || []).map(function (line) {
      var day = { date: line[at.date] };
      OVERALL_SUMS.forEach(function (name) { day[name] = line[at[name]] || 0; });
      day.invested = picked(line, at.invested);
      day.markets = (line[at.markets] || []).map(function (cells) {
        var index = cells[own.market], info = markets[index] || {};
        var item = { index: index, series: info.series || '', label: info.label || '?', name: info.name || info.label || '?', interval: info.interval || 0 };
        OVERALL_SUMS.forEach(function (name) { item[name] = cells[own[name]] || 0; });
        item.invested = picked(cells, own.invested);
        return item;
      });
      return day;
    });
  };
  // 每一天的成交额概况: 合计、有成交的天数、平均每天(只算有成交的)、最多的那一天
  calc.dailySummary = function (days) {
    var active = (days || []).filter(function (day) { return day.volume > 0; });
    var total = PB.sum(active, function (day) { return day.volume; });
    var top = active.reduce(function (best, day) { return !best || day.volume > best.volume ? day : best; }, null);
    return { days: (days || []).length, active: active.length, total: total, mean: active.length ? total / active.length : 0, top: top };
  };

  // 汇总页的排序: 总盈亏、成交额、轮数、胜率、玩了几个市场、最后交易; 一样的按总盈亏、再按地址
  calc.overallSorters = {
    pnl: function (row) { return row.pnl; }, volume: function (row) { return row.volume; }, rounds: function (row) { return row.rounds; },
    rate: function (row) { return row.rounds ? row.wins / row.rounds : -1; }, markets: function (row) { return row.markets.length; },
    fees: function (row) { return row.fees - row.rebates; },
    // ROI: 净盈亏 ÷ 投入; 没有投入的(null)不管从大到小还是从小到大都排最后
    roi: function (row) { return calc.roiOf(row.pnl, row.invested); },
    last: function (row) { return row.last > 0 ? row.last : null; }
  };
  calc.sortOverall = function (rows, key, dir) {
    var pick = calc.overallSorters[key] || calc.overallSorters.pnl, sign = dir === 'asc' ? 1 : -1;
    return rows.slice().sort(function (a, b) {
      var x = pick(a), y = pick(b), tie = b.pnl - a.pnl || (a.address < b.address ? -1 : a.address > b.address ? 1 : 0);
      if (x == null || y == null) return x == null && y == null ? tie : x == null ? 1 : -1;      // 没有数值的排最后
      return sign * (x - y) || tie;
    });
  };

  // 价位写成 0.49(整分的写两位, 不是整分的写三位: 0.485)
  // 按价位的"预期对实际"(只算买入的; 看板按天算好的 levelEv, 各列见它的 fields): 几天合起来。
  // scope: 'all' 全部买入的 / 'maker' 只算挂单被吃到的; merge: 不分方向(每个价位一行) / 分 Up / Down(每个价位每个方向一行)。
  // 每一行和合计: rounds 有成交的轮数, shares / usd / worth(百万分之一), pnl 实际 = worth − usd, ev 预期(看板一轮一轮算好的:
  // 几乎都在开盘前买的那几轮按五五开, 在 p 买的一份值 0.5 − p; 开盘后买的按成交价, 是 0), pre 按五五开算的轮数, diff = pnl − ev,
  // sigma = √var 光凭运气正常会晃多大(也是看板一轮一轮加的; 百万分之一 USDT), z = diff ÷ sigma, avg 均价, perEv / perPnl 每份的预期 / 实际(USDT), size 平均每次(一轮一个方向)成交多少份(百万分之一),
  // both / hedged 两边都成交的轮数和配成对那部分的盈亏, one / won / excess 只成交一边(含两边不等时多出的)而且分出输赢的轮数、
  // 其中那一边赢的轮数、那部分的盈亏。found: 看板给了(旧看板没有)
  calc.LEVEL_EV_SUMS = ['rounds', 'shares', 'usd', 'worth', 'both', 'hedged', 'one', 'won', 'excess', 'ev', 'var', 'pre'];
  calc.levelEv = function (replies, scope, merge) {
    var rows = new Map(), sides = new Map(), found = false;
    function blank() { var out = {}; calc.LEVEL_EV_SUMS.forEach(function (key) { out[key] = 0; }); return out; }
    var total = Object.assign(blank(), { price: null, side: null });
    (replies || []).forEach(function (reply) {
      var ev = reply && reply.levelEv, part = ev && ev[scope];
      if (!part || !ev.fields) return;
      found = true;
      var at = {};
      ev.fields.forEach(function (name, index) { at[name] = index; });
      function add(target, cells) { calc.LEVEL_EV_SUMS.forEach(function (key) { target[key] += cells[at[key]] || 0; }); }
      function keyOf(cells) { return merge ? String(cells[at.price]) : cells[at.price] + ':' + cells[at.side]; }
      ((merge ? part.merged : part.split) || []).forEach(function (cells) {
        var key = keyOf(cells);
        if (!rows.has(key)) rows.set(key, Object.assign(blank(), { price: cells[at.price] / 1000, side: merge ? null : cells[at.side] }));
        add(rows.get(key), cells);
      });
      // 一轮一个方向算一次: 平均每次成交多少份
      (part.split || []).forEach(function (cells) { var key = keyOf(cells); sides.set(key, (sides.get(key) || 0) + (cells[at.rounds] || 0)); });
      if (part.total) add(total, part.total);
    });
    function finish(item, times) {
      item.pnl = item.worth - item.usd;
      item.diff = item.pnl - item.ev;
      item.sigma = Math.sqrt(item.var) * PB.MICRO;
      item.z = item.sigma > 0 ? item.diff / item.sigma : null;
      item.avg = item.shares > 0 ? item.usd / item.shares : null;
      item.perEv = item.shares > 0 ? item.ev / item.shares : null;
      item.perPnl = item.shares > 0 ? item.pnl / item.shares : null;
      item.size = times > 0 ? item.shares / times : null;
      item.winRate = item.one > 0 ? item.won / item.one : null;
      return item;
    }
    var list = Array.from(rows.entries()).map(function (entry) { return finish(entry[1], sides.get(entry[0]) || 0); });
    list.sort(function (a, b) { return b.price - a.price || (a.side || 0) - (b.side || 0); });
    return { found: found, rows: list, total: finish(total, 0) };
  };
  // 预期是怎么算的: 几乎都在开盘前买的那几轮按五五开, 开盘后买的按成交价(价格里已经带着当时的胜率, 平均下来不赚不亏)
  calc.evBasis = function (total) {
    var fmt = PB.fmt, late = total.rounds - total.pre;
    if (!late) return '都是开盘前买的, 按五五开: 一份值 0.5 − 均价';
    var fair = '价格里已经带着当时的胜率(0.9 买的本来就该赢九成), 平均下来应当不赚不亏, 预期是 0';
    return total.pre ? fmt.int(total.pre) + ' 轮是开盘前买的, 按五五开(一份值 0.5 − 均价); ' + fmt.int(late) + ' 轮是开盘后买的, ' + fair : '开盘后买的: ' + fair;
  };
  // 偏离几个 σ 的说法(和 huice 一样): −2σ 以下、+2σ 以上不像运气; 中间的还在运气范围内。有成交的不到 30 轮的, 差得再多也只说样本少
  calc.evVerdict = function (total) {
    var fmt = PB.fmt;
    if (!total || !total.rounds) return null;
    if (!(total.sigma > 0)) return { kind: 'flat', text: '这些轮次都是两边配得正好的对子, 没有押方向的部分: 赚的是 1 减去两边的价钱' };
    var z = total.z, sig = calc.sigmaText(z), few = total.rounds < 30, wide = Math.abs(z) >= 2;
    var gap = z <= -2 ? '实际比预期少 ' + fmt.usd(-total.diff) + '(偏离 ' + sig + ')' : z >= 2 ? '实际比预期多 ' + fmt.usd(total.diff) + '(偏离 ' + sig + ')'
      : '实际和预期差 ' + fmt.signed(total.diff) + ', 偏离 ' + sig + ', 还在运气范围内(±2σ)';
    if (few) return { kind: 'few', text: gap + (wide ? ', 但' : '; ') + '有成交的不到 30 轮, 样本少' + (wide ? ', 先别当真' : '') };
    if (!wide) return { kind: 'luck', text: gap };
    return z < 0 ? { kind: 'low', text: gap + ': 不像运气, 看下面是哪几个档位亏的' } : { kind: 'high', text: gap + ': 不像运气, 买到的比价格里隐含的机会好' };
  };
  calc.sigmaText = function (z) { return z == null || !isFinite(z) ? '–' : (z >= 0 ? '+' : '−') + Math.abs(z).toFixed(1) + 'σ'; };
  // 每份多少: +5.0¢ 这样(1 USDT = 100¢)
  calc.cents = function (value) { return value == null || !isFinite(value) ? '–' : (value >= 0 ? '+' : '−') + Math.abs(value * 100).toFixed(1) + '¢'; };

  calc.levelPrice = function (price) {
    var milli = Math.round(price * 1000);
    return milli % 10 === 0 ? (milli / 1000).toFixed(2) : (milli / 1000).toFixed(3);
  };

  // 用户填的一串数: 中文逗号、顿号、空格都认; "无 / 不设 / 不限"当作 none
  calc.tidyList = function (text) {
    return String(text == null ? '' : text).replace(/，|、/g, ',').replace(/无|不设|不限/g, 'none').replace(/\s+/g, '')
      .replace(/^,+|,+$/g, '').toLowerCase();
  };
  var LIST = /^\d+(\.\d+)?(,\d+(\.\d+)?){0,19}$/, MAYBE = /^(none|\d+(\.\d+)?)(,(none|\d+(\.\d+)?)){0,19}$/, ONE = /^\d+(\.\d+)?$/;
  var COUNT = /^\d{1,6}$/, TOP = /^[1-9]\d{0,2}$/;
  // 策略页的回测表单 -> 请求参数。form: 表单里填的原文({ side: [...], from, to, ... }); end / days: 统计范围; hours: 看的是滚动近几个小时(不看 end / days)。
  // 返回 { params, problem }: problem 是第一处没填或写法不对的地方, 都对就是 null。
  // "和多少秒前比""至少变动"只有追涨 / 抄底用得上: 没选这两个方向时不看也不发(服务那边按默认值算)。
  // 批量比较的设置(entries 至少成交几次、top 显示前几组、sort 按盈亏 pnl 还是收益率 roi 排)只有真的要比较好几组时才发
  calc.backtestRequest = function (form, end, days, hours) {
    var sides = Array.isArray(form.side) ? form.side : [];
    var params = Object.assign(hours ? { hours: hours } : { date: end, days: days }, { side: sides.join(',') }), problem = sides.length ? null : '至少选一个方向';
    function take(key, name, pattern, optional) {
      var text = calc.tidyList(form[key]);
      if (optional && text === 'none' && pattern !== MAYBE) text = '';
      if (!text) { if (!optional) problem = problem || name + '还没填'; return; }
      if (!pattern.test(text)) {
        problem = problem || name + '的写法不对: ' + (pattern === ONE ? '应当是一个数字' : pattern === COUNT ? '应当是一个整数'
          : pattern === TOP ? '应当是 1 ~ 999 的整数' : pattern === MAYBE ? '应当是数字或"不设", 多个用逗号隔开' : '应当是数字, 多个用逗号隔开');
        return;
      }
      params[key] = text;
    }
    take('from', '进场窗口的开始', LIST); take('to', '进场窗口的结束', LIST);
    take('min', '卖一价下限', LIST); take('max', '卖一价上限', LIST);
    if (sides.indexOf('momentum') >= 0 || sides.indexOf('reversal') >= 0) { take('lookback', '回看秒数', LIST); take('move', '价格变动', LIST); }
    take('stake', '每次投入', ONE); take('latency', '下单延迟', ONE);
    take('spread', '价差上限', ONE, true);
    take('tp', '止盈', MAYBE, true); take('sl', '止损', MAYBE, true); take('exit', '到点平仓', MAYBE, true);
    if (calc.backtestCombos(params) > 1) {
      take('entries', '至少成交几次', COUNT, true); take('top', '显示前几组', TOP, true);
      if (form.sort === 'roi') params.sort = 'roi';
    }
    return { params: params, problem: problem };
  };
  // 批量比较结果里的一组 -> 只回测这一组的请求(看它的明细): 范围和投入、延迟、价差照批量比较的那次(base), 规则用这一组的
  calc.strategyParams = function (base, strategy) {
    var params = Object.assign(base.hours ? { hours: base.hours } : { date: base.date, days: base.days }, { side: strategy.side, from: String(strategy.from), to: String(strategy.to),
      min: String(strategy.minPrice), max: String(strategy.maxPrice), stake: base.stake, latency: base.latency });
    if (base.spread) params.spread = base.spread;
    if (strategy.side === 'momentum' || strategy.side === 'reversal') { params.lookback = String(strategy.lookback); params.move = String(strategy.minMove); }
    if (strategy.takeProfit != null) params.tp = String(strategy.takeProfit);
    if (strategy.stopLoss != null) params.sl = String(strategy.stopLoss);
    if (strategy.exitAt != null) params.exit = String(strategy.exitAt);
    return params;
  };
  // 这组参数一共要比较多少组, 和看板那边数的一样: 能写多个值的参数, 各自值的个数乘起来;
  // 回看秒数和变动幅度只有勾了追涨或抄底才乘进去(看板那边超过上限就不算, 页面上先说)
  calc.backtestCombos = function (params) {
    var total = 1, sides = String(params.side || '').split(',');
    function count(key) { if (params[key]) total *= String(params[key]).split(',').length; }
    ['side', 'from', 'to', 'min', 'max', 'tp', 'sl', 'exit'].forEach(count);
    if (sides.indexOf('momentum') >= 0 || sides.indexOf('reversal') >= 0) { count('lookback'); count('move'); }
    return total;
  };
  // 回测明细里的一笔 -> 回放页的地址: 打开就停在成交的那一秒, 图上标出进场、出场。
  // 秒数往上取整: 回放里"第 s 秒"看到的是那一刻之前最近的一帧, 往上取整才看得到成交用的那一帧
  calc.replayPath = function (trade) {
    var query = ['at=' + (Math.ceil(trade.entryMs / 1000) - trade.round), 'side=' + (trade.side === 'Down' ? 'down' : 'up')];
    if (trade.entryPrice != null) query.push('px=' + (+trade.entryPrice).toFixed(3));
    if (trade.exitMs != null) query.push('out=' + (Math.ceil(trade.exitMs / 1000) - trade.round));
    if (trade.exit && trade.exit !== 'settle') query.push('exit=' + trade.exit);
    if (trade.exitPrice != null) query.push('opx=' + (+trade.exitPrice).toFixed(3));
    return '/strategy/' + trade.round + '?' + query.join('&');
  };
  // 回放页地址里带着的那一笔(first ~ last 是录到的秒数范围; 认不得的值当没带, 进场的秒数不对就当没有这一笔)
  calc.replayTrade = function (params, first, last) {
    function second(text) { return /^-?\d{1,5}$/.test(text || '') && +text >= first && +text <= last ? +text : null; }
    function price(text) { return /^\d(\.\d{1,4})?$/.test(text || '') && +text <= 1 ? +text : null; }
    var at = second(params.at);
    if (at == null) return null;
    return { at: at, side: params.side === 'down' ? 1 : 0, price: price(params.px), out: second(params.out),
      exit: ['takeProfit', 'stopLoss', 'timed'].indexOf(params.exit) >= 0 ? params.exit : null, exitPrice: price(params.opx) };
  };
  // 回放里的一秒从哪一边看: Up 原样; Down 的卖一 = 1 − Up 的买一、Down 的买一 = 1 − Up 的卖一, 两边的量也对调
  calc.replayPoint = function (point, side) {
    if (side !== 1) return point;
    function flip(value) { return value == null ? null : Math.round((1 - value) * 10000) / 10000; }
    return { t: point.t, ask: flip(point.bid), bid: flip(point.ask), askSize: point.bidSize, bidSize: point.askSize,
      askDepth: point.bidDepth, bidDepth: point.askDepth };
  };
  // 拿 spend USDT 从最便宜的一档开始往上吃卖盘: 能买到多少份、均价多少、吃到哪个价、吃了几档; short = 卖盘不够
  calc.sweep = function (asks, spend) {
    var left = spend, shares = 0, levels = 0, worst = null;
    for (var i = 0; i < asks.length && left > 1e-9; i++) {
      var price = asks[i][0], size = asks[i][1];
      if (!(price > 0 && size > 0)) continue;
      var take = price * size <= left ? size : left / price;
      shares += take;
      left -= take * price;
      levels += 1;
      worst = price;
    }
    var spent = spend - Math.max(0, left);
    return { shares: shares, spent: spent, average: shares > 0 ? spent / shares : null, levels: levels, worst: worst, short: left > 0.005 };
  };
  // 把 sweep 的结果写成一句话。ask: 卖一(没有就是 null); digits: 价格写几位小数; doubtful: 盘口可能已经过时(见 bookWatch)
  calc.sweepText = function (hit, ask, digits, doubtful) {
    var fmt = PB.fmt;
    return (hit.shares > 0
      ? '均价 ' + hit.average.toFixed(4) + ' · 得 ' + fmt.num(hit.shares, 0) + ' 份 · 吃到 ' + hit.worst.toFixed(digits) + '(' + hit.levels + ' 档)' +
        (hit.short ? ' · 卖盘不够, 只能成交 ' + fmt.num(hit.spent, 0) + ' USDT' : ask ? ' · 比卖一贵 ' + fmt.pct(hit.average / ask - 1, 2) : '')
      : '现在没有卖盘, 买不到') + (doubtful ? ' · 这是按可能已经过时的盘口算的' : '');
  };

  // ---------- 资金流向图(对手方): 建图、每边只画前几个、展开一层、分列摆位置、时间轴 ----------
  // 输入的每一行是一个对手。行属于谁(中间那个地址, 或者被展开的那个对手)下面叫"本方":
  //   { address 对手, buy 本方从对手那买入的金额, sell 本方卖给对手的金额(百万分之一 USDT), shares 份额, fills 笔数,
  //     edge 本方对这个对手的输赢(按结算价; 没结算是 null), ifUp / ifDown 没结算时若 Up / Down 赢本方的输赢(实时的才有),
  //     taker / maker 本方吃单 / 挂单的金额, rounds 相遇的轮数, first / last 第一笔 / 最后一笔成交(Unix 秒; 不知道是 null) }
  // 钱的方向: 本方买入是本方付钱(钱流向对手), 卖出是对手付钱(钱流进本方); 两样都有的看净额。
  // 图从左往右是钱流的方向: 付钱给本方的对手摆在本方左边一列, 收了本方的钱的摆在右边一列。
  calc.FLOW_LIMIT = 12;
  function flowKey(address) { return String(address == null ? '' : address).toLowerCase(); }
  function flowPair(a, b) { return a < b ? a + '|' + b : b + '|' + a; }
  function flowAmount(row) { return (row.buy || 0) + (row.sell || 0); }
  // 'out': 本方付钱给对手(对手在右边); 'in': 对手付钱给本方(在左边)。买卖一样多的算本方付钱
  calc.flowSide = function (row) {
    var buy = row.buy || 0, sell = row.sell || 0;
    return buy > sell || (buy === sell && buy > 0) ? 'out' : 'in';
  };
  // 每边先画哪几个: 'usd' 成交额大的(默认), 'edge' 输赢的金额大的('time' 也是先挑成交额大的, 只是画的时候按时间排);
  // 一样的按成交额、再按地址
  function flowOrder(rank) {
    return function (a, b) {
      if (rank === 'edge') {
        var x = Math.abs(a.edge || 0), y = Math.abs(b.edge || 0);
        if (x !== y) return y - x;
      }
      var p = flowAmount(a), q = flowAmount(b);
      if (p !== q) return q - p;
      var s = flowKey(a.address), t = flowKey(b.address);
      return s < t ? -1 : s > t ? 1 : 0;
    };
  }
  // 第一笔成交早的在前(不知道时间的在后); 一样早的成交额大的在前
  function flowEarlier(a, b) {
    var x = a.first == null ? Infinity : a.first, y = b.first == null ? Infinity : b.first;
    if (x !== y) return x < y ? -1 : 1;
    return flowAmount(b) - flowAmount(a);
  }
  function flowLine(owner, other, side, row, fold) {
    function pick(name) { return row[name] == null ? null : row[name]; }
    return {
      key: fold ? other : flowPair(owner, other), from: side === 'out' ? owner : other, to: side === 'out' ? other : owner,
      owner: owner, other: other, side: side, fold: !!fold, cross: false, amount: flowAmount(row), buy: row.buy || 0, sell: row.sell || 0,
      shares: row.shares || 0, fills: row.fills || 0, taker: row.taker || 0, maker: row.maker || 0, rounds: pick('rounds'),
      edge: pick('edge'), ifUp: pick('ifUp'), ifDown: pick('ifDown'), first: pick('first'), last: pick('last')
    };
  }
  // 几行合成一行("其余 N 个"那一条线): 金额这些相加; 输赢有一个不知道就是不知道; 时间取最早的第一笔和最晚的最后一笔
  calc.flowSum = function (rows) {
    var sum = { buy: 0, sell: 0, shares: 0, fills: 0, taker: 0, maker: 0, rounds: null, edge: 0, ifUp: 0, ifDown: 0, first: null, last: null };
    rows.forEach(function (row) {
      ['buy', 'sell', 'shares', 'fills', 'taker', 'maker'].forEach(function (name) { sum[name] += row[name] || 0; });
      ['edge', 'ifUp', 'ifDown'].forEach(function (name) { sum[name] = sum[name] == null || row[name] == null ? null : sum[name] + row[name]; });
      if (row.first != null && (sum.first == null || row.first < sum.first)) sum.first = row.first;
      if (row.last != null && (sum.last == null || row.last > sum.last)) sum.last = row.last;
    });
    return sum;
  };
  // 建图。spec: { focus 中间的地址, layers: [{ owner 本方, rows }](第一层是中间那个地址自己的, 后面是依次展开的对手),
  //   limit 每边先画几个(默认 FLOW_LIMIT; 多出来的合成"其余 N 个", 只多一个的不合), limits: { '本方|in' 或 '本方|out': 这一边画几个 },
  //   rank: 'usd' / 'edge' 先画哪几个; 'time': 挑成交额大的, 从上往下按第一笔成交的先后排(不知道时间的在后) }
  // 返回 { focus, nodes, edges, self(中间那个地址自成交的行数, 不画) }:
  //   节点 { key 小写地址(合起来的是 'fold|本方|in/out'), address, column 第几列(中间是 0, 左负右正), parent 谁带进来的, block 第几层,
  //          side 在本方的哪边, rank 这一边的第几个, focus, expanded 展开过没有, fold: null 或 { owner, side, count, rows } }
  //   连线 { key, from 付钱的, to 收钱的, owner 本方, other, side, fold, cross, amount 成交额, buy, sell, shares, fills, taker, maker, rounds, edge, ifUp, ifDown, first, last }
  // 已经在图上的对手只加一条线(cross: 不是它把对手带进来的那条, 画成虚线); 两个地址之间已经有线了(从另一头展开时画过)不再画;
  // 本方不在图上了(带它进来的那层收起了)的层跳过
  calc.flowGraph = function (spec) {
    var focus = flowKey(spec.focus), limit = spec.limit || calc.FLOW_LIMIT, limits = spec.limits || {}, order = flowOrder(spec.rank);
    var nodes = [], index = new Map(), lines = [], seen = new Set(), self = 0;
    function add(node) { nodes.push(node); index.set(node.key, node); return node; }
    function link(line) { seen.add(line.key); lines.push(line); }
    add({ key: focus, address: spec.focus, column: 0, parent: null, block: -1, side: null, rank: 0, focus: true, expanded: false, fold: null });
    (spec.layers || []).forEach(function (layer, block) {
      var ownerKey = flowKey(layer.owner), owner = index.get(ownerKey);
      if (!owner || owner.fold || owner.expanded) return;
      owner.expanded = true;
      var groups = { in: [], out: [] };
      (layer.rows || []).forEach(function (row) {
        var key = flowKey(row.address);
        if (!key) return;
        if (key === ownerKey) { if (owner.focus) self += 1; return; }
        if (!(flowAmount(row) > 0) || seen.has(flowPair(ownerKey, key))) return;
        var side = calc.flowSide(row);
        if (index.has(key)) {
          var line = flowLine(ownerKey, key, side, row, false);
          line.cross = true;
          link(line);
          return;
        }
        groups[side].push(row);
      });
      ['in', 'out'].forEach(function (side) {
        var rows = groups[side].sort(order), keep = limits[ownerKey + '|' + side] || limit;
        var cut = rows.length > keep + 1 ? keep : rows.length, column = owner.column + (side === 'out' ? 1 : -1);
        var shown = rows.slice(0, cut);
        if (spec.rank === 'time') shown.sort(flowEarlier);
        shown.forEach(function (row, rank) {
          var key = flowKey(row.address);
          add({ key: key, address: row.address, column: column, parent: ownerKey, block: block, side: side, rank: rank, focus: false, expanded: false, fold: null });
          link(flowLine(ownerKey, key, side, row, false));
        });
        if (cut < rows.length) {
          var rest = rows.slice(cut), foldKey = 'fold|' + ownerKey + '|' + side;
          add({ key: foldKey, address: null, column: column, parent: ownerKey, block: block, side: side, rank: cut, focus: false, expanded: false,
            fold: { owner: ownerKey, side: side, count: rest.length, rows: rest } });
          link(flowLine(ownerKey, foldKey, side, calc.flowSum(rest), true));
        }
      });
    });
    return { focus: focus, nodes: nodes, edges: lines, self: self };
  };
  // 摆位置(单位是像素, y 是方框的中心)。每一列从上往下: 同一个本方带进来的挨在一起(按挑的先后, "其余 N 个"在最后),
  // 这一块尽量和本方对齐; 一列里几块挤在一起就往下推, 推完整列往回挪一些(各块离想要的位置差不多), 中间那个地址一直在 0。
  // 本方挪了, 跟着它的也要挪, 所以来回排几遍。size 可以改方框大小、间距、列宽; size.heights(Map: key -> 高度)给某几个方框加高
  // (线多的: 接线的地方排得开)。返回 Map: key -> { x, y, w, h }
  calc.flowLayout = function (graph, size) {
    size = Object.assign({ width: 176, height: 46, focusWidth: 204, focusHeight: 62, gap: 16, blockGap: 30, column: 420 }, size || {});
    var at = new Map(), columns = new Map(), heights = size.heights || new Map();
    graph.nodes.forEach(function (node) {
      var tall = Math.max(node.focus ? size.focusHeight : size.height, heights.get(node.key) || 0);
      at.set(node.key, { x: node.column * size.column, y: 0, w: node.focus ? size.focusWidth : size.width, h: tall });
      var column = columns.get(node.column);
      if (!column) { column = new Map(); columns.set(node.column, column); }
      var group = node.focus ? '' : node.parent, block = column.get(group);
      if (!block) { block = { parent: node.focus ? null : node.parent, order: node.focus ? -1 : node.block, nodes: [] }; column.set(group, block); }
      block.nodes.push(node);
    });
    function pack(blocks, middle) {
      blocks.forEach(function (block) {
        var parent = block.parent == null ? null : at.get(block.parent);
        block.want = parent ? parent.y : 0;
        block.height = block.nodes.reduce(function (sum, node) { return sum + at.get(node.key).h; }, 0) + size.gap * (block.nodes.length - 1);
      });
      blocks.sort(function (a, b) { return a.want - b.want || a.order - b.order; });
      var cursor = -Infinity, pull = 0, weight = 0, pin = 0;
      blocks.forEach(function (block) {
        var top = Math.max(block.want - block.height / 2, cursor), y = top;
        block.nodes.forEach(function (node) {
          var box = at.get(node.key);
          box.y = y + box.h / 2;
          y += box.h + size.gap;
          if (node.focus) pin = box.y;
        });
        pull += (block.want - (top + block.height / 2)) * block.nodes.length;
        weight += block.nodes.length;
        cursor = top + block.height + size.blockGap;
      });
      var shift = middle ? -pin : weight ? pull / weight : 0;
      blocks.forEach(function (block) { block.nodes.forEach(function (node) { at.get(node.key).y += shift; }); });
    }
    var keys = Array.from(columns.keys()).sort(function (a, b) { return Math.abs(a) - Math.abs(b) || a - b; });
    for (var pass = 0; pass < 4; pass++) {
      keys.forEach(function (key) { pack(Array.from(columns.get(key).values()), key === 0); });
    }
    at.forEach(function (box) { box.y = Math.round(box.y); });
    return at;
  };
  // 时间轴: 每条线一张卡片("其余 N 个"那几条除外), 最后一笔成交晚的在前; 不知道时间的放最后; 一样的成交额大的在前
  calc.flowEvents = function (graph) {
    return graph.edges.filter(function (line) { return !line.fold; }).sort(function (a, b) {
      var x = a.last == null ? -Infinity : a.last, y = b.last == null ? -Infinity : b.last;
      if (x !== y) return x < y ? 1 : -1;
      if (a.amount !== b.amount) return b.amount - a.amount;
      return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
    });
  };
  // ---------- 两个市场是不是一起涨跌(策略页"同周期市场联动") ----------
  // rate: 同一时刻的两轮结果一样的比例, rounds: 一共比了几轮。两个市场互不相干时大约是 50%, 离 50% 不到 1.96 个标准误的当碰巧
  // (even); 再远的才说同向 / 反向, 差 10 个百分点以上的写"经常"。不到 30 轮的不下结论, 算不出来的是 null。
  // 这不是赚亏, 页面上不用红绿
  calc.sameWay = function (rate, rounds) {
    if (rate == null || !(rounds > 0)) return null;
    var error = 1.96 * Math.sqrt(0.25 / rounds);
    if (rounds < 30) return { even: true, error: error, text: '轮数太少, 看不出来' };
    if (Math.abs(rate - 0.5) <= error) return { even: true, error: error, text: '和抛硬币差不多' };
    return { even: false, error: error, text: (rate >= 0.6 || rate <= 0.4 ? '经常' : '略偏') + (rate > 0.5 ? '同向' : '反向') };
  };

  // 一张长表先列前 limit 行: 后面的收起来, 点"展开全部"再列。keep(row) 为真的(比如正在看的市场)排在后面也列出来;
  // 只差一两行就全列了的直接全列, 不值得点一下
  calc.firstFew = function (list, limit, keep) {
    if (list.length <= limit + 2) return list;
    return list.filter(function (row, index) { return index < limit || !!(keep && keep(row)); });
  };

  // ---------- 值得注意的往来(对手方页): 从每个对手的合计里按几条规则挑出来; 只是提示, 不是定论 ----------
  // rows: 对手方页合起来的每个对手 { address, rounds 相遇轮数, usd 成交额, buy 它买入, sell 它卖出, edge 它的输赢, won / lost 它赢 / 输了几轮(旧看板没有是 null), self 是不是它自己 }
  // rounds: 它这些天参与、并且拉到了对手方的轮数(算"常驻"的比例用)。金额都是百万分之一 USDT。
  // 返回 { regular 常驻(它参与的轮次里一大半都碰到), beats 总是赢它, beaten 总是输给它, wash 来回对做(又买又卖、输赢几乎是 0),
  //        big 占比大(它的成交额有一大块是和这一个做的), self 自成交那一行(没有是 null), total 它和别人(不算自己)的成交额 }, 每一组按要紧的程度排好
  calc.NOTABLE = { regularRounds: 10, regularShare: 0.6, sidedRounds: 5, sidedShare: 0.8, sidedEdge: 5e6, sidedPart: 0.02,
    washVolume: 100e6, washSide: 0.25, washEdge: 0.01, washRounds: 2, bigShare: 0.25 };
  calc.notablePeers = function (rows, rounds) {
    var rule = calc.NOTABLE, others = rows.filter(function (row) { return !row.self; });
    var total = others.reduce(function (sum, row) { return sum + row.usd; }, 0);
    function sided(row, mine) {
      var met = (row.won || 0) + (row.lost || 0), side = mine ? row.won : row.lost;
      if (row.won == null || met < rule.sidedRounds || side < rule.sidedShare * met) return false;
      var floor = Math.max(rule.sidedEdge, rule.sidedPart * row.usd);
      return mine ? row.edge >= floor : row.edge <= -floor;
    }
    function by(pick) { return function (a, b) { return pick(b) - pick(a) || (a.address < b.address ? -1 : 1); }; }
    return {
      regular: rounds > 0 ? others.filter(function (row) { return row.rounds >= rule.regularRounds && row.rounds >= rule.regularShare * rounds; }).sort(by(function (row) { return row.rounds; })) : [],
      beats: others.filter(function (row) { return sided(row, true); }).sort(by(function (row) { return row.edge; })),
      beaten: others.filter(function (row) { return sided(row, false); }).sort(by(function (row) { return -row.edge; })),
      wash: others.filter(function (row) {
        return row.usd >= rule.washVolume && row.rounds >= rule.washRounds && row.buy >= rule.washSide * row.usd && row.sell >= rule.washSide * row.usd &&
          Math.abs(row.edge) <= rule.washEdge * row.usd;
      }).sort(by(function (row) { return row.usd; })),
      big: total > 0 ? others.filter(function (row) { return row.usd >= rule.bigShare * total; }).sort(by(function (row) { return row.usd; })) : [],
      self: rows.filter(function (row) { return row.self; })[0] || null,
      total: total
    };
  };

  // ---------- 对手 × 钟点(对手方页的热力图): 主要对手在一天里哪几个钟点和它成交、输赢 ----------
  // peers: [{ address, usd 成交额(挑谁用), cells: 24 格(没成交是 null, 有的是 { usd, edge, rounds }) }]; 挑成交额最大的 limit 个。
  // 返回 { rows: [{ address, usd, edge, rounds, cells }](成交额大的在前; usd / edge / rounds 是这 24 格加起来的),
  //   scale: { low, high } 有成交的格子里成交额最少、最多(按它分深浅, 见 heatLevel), peak: 格子里输赢的绝对值最大是多少(见 pnlLevel) }
  calc.peerHours = function (peers, limit) {
    var picked = peers.filter(function (peer) { return peer.cells && peer.cells.some(Boolean); }).sort(function (a, b) {
      return b.usd - a.usd || (a.address < b.address ? -1 : 1);
    }).slice(0, limit);
    var low = Infinity, high = 0, peak = 0;
    var rows = picked.map(function (peer) {
      var row = { address: peer.address, usd: 0, edge: 0, rounds: 0, cells: peer.cells };
      peer.cells.forEach(function (cell) {
        if (!cell) return;
        row.usd += cell.usd;
        row.edge += cell.edge;
        row.rounds += cell.rounds;
        low = Math.min(low, cell.usd);
        high = Math.max(high, cell.usd);
        peak = Math.max(peak, Math.abs(cell.edge));
      });
      return row;
    });
    return { rows: rows, scale: rows.length ? { low: low, high: high } : null, peak: peak };
  };

  // 一轮的对手方(看板的 /api/versus?start=, 各列见 fields)换成流向图的行: 时间从"距开盘几秒"换成 Unix 秒
  calc.flowRoundRows = function (reply) {
    var at = {}, start = reply ? reply.start : null;
    ((reply && reply.fields) || []).forEach(function (name, i) { at[name] = i; });
    function when(value) { return start == null || value == null ? null : start + value; }
    return ((reply && reply.rows) || []).map(function (line) {
      var taker = line[at.taker_usd] || 0, maker = line[at.maker_usd] || 0, buy = line[at.buy_usd] || 0;
      return { address: line[at.address], buy: buy, sell: taker + maker - buy, shares: line[at.shares] || 0, fills: line[at.fills] || 0,
        taker: taker, maker: maker, rounds: 1, edge: line[at.edge] == null ? null : line[at.edge], first: when(line[at.t_first]), last: when(line[at.t_last]) };
    });
  };
  // 实时监控的对手方(/api/livepeers, 各列见 fields): 结算了用实际的输赢(平局两边各算一半), 没结算的输赢是 null, 带着若涨 / 若跌
  calc.flowLiveRows = function (reply) {
    var at = {}, start = reply && reply.round ? reply.round.start : null, win = reply ? reply.win : null;
    ((reply && reply.fields) || []).forEach(function (name, i) { at[name] = i; });
    function when(value) { return start == null || value == null ? null : start + value; }
    return ((reply && reply.rows) || []).map(function (line) {
      var up = line[at.if_a], down = line[at.if_b];
      return { address: line[at.address], buy: line[at.buy_usd] || 0, sell: line[at.sell_usd] || 0, shares: line[at.shares] || 0, fills: line[at.fills] || 0,
        taker: line[at.taker_usd] || 0, maker: line[at.maker_usd] || 0, rounds: 1, ifUp: up == null ? null : up, ifDown: down == null ? null : down,
        edge: win === 0 ? up : win === 1 ? down : win === 2 ? (up + down) / 2 : null, first: when(line[at.t_first]), last: when(line[at.t_last]) };
    });
  };

  // ---------- 进阶交易质量与资金效率指标 ----------
  // 超额胜率(Edge): 合计毛利(没扣手续费) ÷ 一共买进多少份 —— 平均每买 1 份, 比成交价多拿回多少。一直拿到结算的, 就是按份数算的"押中几成 − 均买价"。
  // 只把钱和份数加起来除, 不按轮平均: 价格公平时, 随便怎么加仓、止损、反手, 合计的期望都是 0。按轮平均(每一轮算一个"押没押中 − 均价")的话,
  // 那一轮的均价、最后的方向都是事后才定下来的: 越跌越买的、止损的没有优势也会算出 +10% 上下, 越涨越买的、止盈的算出负数。
  // 行里的 oversold(卖得比买得多的份数) / edge_sq / edge_var 是看板一轮一轮加好的(服务端 EDGE_FIELDS)。
  // 返回 { rounds 轮数, shares 一共买进多少份, gross 合计毛利(都是百万分之一), mean 超额胜率, error 误差(1 个标准差: 价格完全公平时光凭运气会差多少),
  //        sigma 差了几个标准差, level: 'few' 不到 30 轮, 'luck' 在运气的范围里, 'good' / 'bad' 明显比成交价多 / 少拿回来 };
  // 误差取两个里大的: 实际每一轮的起伏, 和按价格推出来的(全买在 0.95 以上又还没输过的, 实际起伏很小, 其实只是还没碰上输的那一轮)。
  // 没买过的、以前导出的快照里没有这几列的是 null
  // clear: "只看明显超出误差的"要差几个标准差。± 写的是 2 个, 光凭运气一边也有 2.3% 会超出: 几千个地址里就是一百来个, 和真有优势的
  // 分不开(真实数据 3 天: 超出 ± 的 111 个, 光凭运气最多 117 个)。3 个标准差(± 的一倍半)以外, 光凭运气一边最多 luck 这么多
  calc.EDGE = { rounds: 30, sigma: 2, clear: 3, luck: 0.00135 };
  calc.edgeOf = function (row) {
    var R = PB.R, shares = row && R.oversold != null ? row[R.buy_shares_a] + row[R.buy_shares_b] + row[R.oversold] : 0;
    if (!(shares > 0)) return null;
    var gross = row[R.pnl] + row[R.fees] - row[R.rebates], mean = gross / shares;
    var error = Math.sqrt(Math.max(row[R.edge_sq] || 0, row[R.edge_var] || 0) / 100) * 1e6 / shares, sigma = error > 0 ? mean / error : null;
    return {
      rounds: row[R.rounds], shares: shares, gross: gross, mean: mean, error: error, sigma: sigma,
      level: row[R.rounds] < calc.EDGE.rounds || sigma == null ? 'few' : Math.abs(sigma) < calc.EDGE.sigma ? 'luck' : sigma > 0 ? 'good' : 'bad'
    };
  };
  calc.edge = function (row) { var found = calc.edgeOf(row); return found ? found.mean : null; };
  // "只看明显超出误差的"留不留这个地址: 明显多拿回的、明显少拿回的都留(亏损榜上看的就是后一种)
  calc.clearEdge = function (row) { var found = calc.edgeOf(row); return !!found && found.level !== 'few' && Math.abs(found.sigma) >= calc.EDGE.clear; };
  // 这些地址里: enough 够 30 轮的几个, good / bad 明显多 / 少拿回的各几个
  calc.edgeTally = function (rows) {
    var out = { enough: 0, good: 0, bad: 0 };
    rows.forEach(function (row) {
      var found = calc.edgeOf(row);
      if (!found || found.level === 'few') return;
      out.enough++;
      if (Math.abs(found.sigma) >= calc.EDGE.clear) out[found.sigma > 0 ? 'good' : 'bad']++;
    });
    return out;
  };
  // "只看明显超出误差的"旁边那句话: 留下的里面最多有几个是碰巧的。tally 见上(没有 bad 的只说多拿回的)
  calc.luckNote = function (tally) {
    var luck = tally.enough * calc.EDGE.luck, int = PB.fmt.int, both = tally.bad != null;
    if (!tally.enough) return '这段时间没有够 ' + calc.EDGE.rounds + ' 轮的地址';
    return '够 ' + calc.EDGE.rounds + ' 轮的 ' + int(tally.enough) + ' 个地址里, 明显多拿回的 ' + int(tally.good) + ' 个' + (both ? '、明显少拿回的 ' + int(tally.bad) + ' 个' : '') +
      '; 光凭运气, ' + (both ? '一边' : '') + (luck < 1 ? '不到 1 个' : '最多 ' + int(luck) + ' 个左右') +
      (tally.good && luck >= tally.good / 2 ? '。多拿回的这几个可能是碰巧的, 多看几天' : '');
  };
  // 排行榜按超额胜率排时用的数。从大到小: 先是超出误差、多拿回来的(按超出多少), 再是看不出来的(按数的大小), 然后是超出误差、少拿回来的;
  // 样本少的当作没有数, 怎么排都在最后。只按数的大小排的话, 最前面全是误差很大、靠一两轮撞上的
  calc.edgeRank = function (row) {
    var found = calc.edgeOf(row), out = found ? calc.EDGE.sigma * found.error : 0;
    if (!found || found.level === 'few') return null;
    return found.level === 'good' ? 2 + found.mean - out : found.level === 'bad' ? found.mean + out - 2 : found.mean;
  };
  // 仓位回报倍数: 净盈亏 ÷ 每轮平均买入额。衡量同样单轮本金规模下的产出效率
  calc.capReturn = function (row) {
    var R = PB.R;
    if (!row) return null;
    var per = calc.stake(row);
    return per > 0 ? row[R.pnl] / per : null;
  };
  // 地址画像「资金效率与盈利质量」:
  //   估算所需本金 = 单轮最大下注额 + 最大回撤(至少覆盖单轮峰值仓位与连亏缓冲)
  //   日均资金效率 = (净盈亏 ÷ 估算本金) ÷ 活跃天数; 资金周转倍数 = 区间总投入 ÷ 估算本金
  //   收益回撤比(Calmar) = 净盈亏 ÷ 最大回撤; 盈利集中度 = 最赚 3 轮占总正盈利比例 + 去极值净盈亏
  calc.qualityStats = function (row, rounds, drawdown, invested, opts) {
    var R = PB.R, list = rounds || [], partial = !!(opts && opts.partial);
    var stakes = [], winPnls = [], daysSet = Object.create(null), roundPnlSum = 0, roundBuySum = 0;
    list.forEach(function (item) {
      var st = Math.max(item.buy || 0, item.sell || 0);
      if (st > 0) stakes.push(st);
      if (item.pnl > 0) winPnls.push(item.pnl);
      if (item.date) daysSet[item.date] = true;
      roundPnlSum += item.pnl || 0;
      roundBuySum += item.buy || 0;
    });
    // 明细有部分天读取失败时, 分子/分母统一用已加载轮次汇总, 避免和含失败天的榜单汇总错配
    var pnl = partial ? roundPnlSum : (row ? row[R.pnl] : roundPnlSum);
    var effInvested = partial ? roundBuySum : invested;
    stakes.sort(function (a, b) { return a - b; });
    winPnls.sort(function (a, b) { return b - a; });
    var maxStake = stakes.length ? stakes[stakes.length - 1] : 0;
    var p90Stake = stakes.length ? stakes[Math.min(stakes.length - 1, Math.floor(stakes.length * 0.9))] : 0;
    var ddAmount = drawdown && drawdown.amount > 0 ? drawdown.amount : 0;
    var estCapital = maxStake + ddAmount;
    var daysActive = opts && opts.effectiveDays > 0
      ? opts.effectiveDays
      : Math.max(1, Object.keys(daysSet).length || (row && row[R.daysActive]) || 1);
    var totalCapEff = estCapital > 0 ? pnl / estCapital : null;
    var dailyCapEff = totalCapEff != null ? totalCapEff / daysActive : null;
    var turnover = estCapital > 0 && effInvested > 0 ? effInvested / estCapital : null;
    var calmar = ddAmount > 0 ? pnl / ddAmount : (pnl > 0 && list.length >= 5 ? Infinity : null);
    var winTotal = winPnls.reduce(function (s, v) { return s + v; }, 0);
    var top3Sum = winPnls.slice(0, 3).reduce(function (s, v) { return s + v; }, 0);
    var top3Share = winTotal > 0 ? top3Sum / winTotal : null;
    var trimmedPnl = list.length >= 6 && winPnls.length >= 3 ? pnl - top3Sum : null;
    return {
      pnl: pnl, maxStake: maxStake, p90Stake: p90Stake, estCapital: estCapital, daysActive: daysActive,
      totalCapEff: totalCapEff, dailyCapEff: dailyCapEff, turnover: turnover, calmar: calmar,
      top3Share: top3Share, top3Sum: top3Sum, trimmedPnl: trimmedPnl, winRounds: winPnls.length,
      roundsCount: list.length, edge: calc.edgeOf(row)
    };
  };
  // 观察列表「近期状态对比」: 当前 vs 近 N 天基线(判断近期是升温、转弱还是稳健)
  calc.watchMomentum = function (curRow, curRange, baseRow, baseRange) {
    var R = PB.R;
    if (!curRow || !baseRow) return null;
    var curRounds = curRow[R.rounds] || 0, baseRounds = baseRow[R.rounds] || 0;
    var spanDays = baseRange && baseRange.dates && baseRange.dates.length ? baseRange.dates.length : 7;
    var loadedDays = baseRange && baseRange.days ? baseRange.days.length : spanDays;
    var spanLabel = '近 ' + spanDays + ' 天', avgLabel = spanDays + ' 日均值';
    var baseDays = Math.max(1, calc.daysActive(baseRow) || loadedDays || 1);
    if (loadedDays < 2 || baseDays < 2 || baseRounds <= curRounds) {
      return { state: 'thin', label: '样本少', title: '历史基线天数不足(需至少 2 天数据, 不能只和当天自己对比), 暂不判状态' };
    }
    if (curRounds < 3 || baseRounds < 5) {
      return { state: 'thin', label: '样本少', title: '当前 ' + curRounds + ' 轮 / ' + spanLabel + ' ' + baseRounds + ' 轮, 样本偏少暂不判状态' };
    }
    var curPnl = curRow[R.pnl], basePnl = baseRow[R.pnl];
    var curRoi = curRange && typeof curRange.roi === 'function' ? curRange.roi(curRow) : calc.roi(curRow);
    var baseRoi = baseRange && typeof baseRange.roi === 'function' ? baseRange.roi(baseRow) : calc.roi(baseRow);
    var curWr = calc.winRate(curRow), baseWr = calc.winRate(baseRow);
    var baseAvgPnl = basePnl / baseDays;
    var roiDelta = curRoi != null && baseRoi != null ? curRoi - baseRoi : 0;
    var wrDelta = curWr != null && baseWr != null ? curWr - baseWr : 0;
    var detail = '当前: 胜率 ' + (curWr == null ? '–' : (curWr * 100).toFixed(0) + '%') +
      (curRoi == null ? '' : ' / ROI ' + PB.fmt.signedPct(curRoi, 1)) +
      '(' + curRounds + ' 轮) · ' + spanLabel + ': 胜率 ' + (baseWr == null ? '–' : (baseWr * 100).toFixed(0) + '%') +
      (baseRoi == null ? '' : ' / ROI ' + PB.fmt.signedPct(baseRoi, 1)) +
      '(' + baseRounds + ' 轮, 日均 ' + PB.fmt.signed(baseAvgPnl) + ')';
    if (curPnl > 0 && (roiDelta >= 0.03 || wrDelta >= 0.06 || (baseAvgPnl > 0 && curPnl >= baseAvgPnl * 1.5))) {
      return { state: 'up', label: '升温', title: '近期表现优于 ' + avgLabel + ' · ' + detail };
    }
    if ((curPnl < 0 && basePnl > 0) || roiDelta <= -0.05 || wrDelta <= -0.08) {
      return { state: 'down', label: '转弱', title: '近期表现弱于 ' + avgLabel + ' · ' + detail };
    }
    return { state: 'flat', label: '稳健', title: '近期表现与 ' + avgLabel + '接近 · ' + detail };
  };
})();
