// 全站异常盈利钱包监控: 异常盈利排行榜 + 单钱包 10 窗口指标与 15 维自动策略分析 + 报警阈值调参弹窗。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var WINDOWS = [
    { code: '15m', label: '15m' }, { code: '30m', label: '30m' }, { code: '1h', label: '1h' },
    { code: '2h', label: '2h' }, { code: '4h', label: '4h' }, { code: '6h', label: '6h' },
    { code: '12h', label: '12h' }, { code: '24h', label: '24h' }, { code: '3d', label: '3d' },
    { code: '7d', label: '7d' }
  ];
  var INTERVALS = [
    { value: '', label: '全部周期' },
    { value: '300', label: '5m' },
    { value: '900', label: '15m' },
    { value: '3600', label: '1h' },
    { value: '86400', label: '日盘' }
  ];
  var ROLES = [
    { value: 'all', label: '吃/挂不限' },
    { value: 'taker', label: '主动吃单为主' },
    { value: 'maker', label: '被动挂单为主' },
    { value: 'mixed', label: '吃挂混合' }
  ];
  var AGES = [
    { value: 'all', label: '新老不限' },
    { value: 'new', label: '新钱包 (≤72h)' },
    { value: 'old', label: '老账户 (>72h)' }
  ];
  var STATUSES = [
    { value: 'all', label: '全部' },
    { value: 'alerted', label: '已触发预警' },
    { value: 'tracked', label: '重点追踪' },
    { value: 'pinned', label: '永久关注' },
    { value: 'ignored', label: '已忽略' }
  ];
  var STATUS_LABEL = { auto: '自动追踪', pinned: '永久关注', ignored: '已忽略' };

  var state = {
    window: '24h',
    asset: '',
    interval: '',
    role: 'all',
    age: 'all',
    minPnl: '',
    status: 'all',
    sort: 'pnl',
    dir: 'desc',
    detailWin: '24h'
  };
  var filtersOpen = false;      // 手机上"筛选"那一行展开着没有(换窗口、换排序重画时记着)

  function tzOffset() { return (PB.meta && PB.meta.utcOffset) || 0; }

  // 等级写成几个字(手机上和策略写在一行里)
  function levelWord(level, status) {
    var lvl = level || 0;
    return lvl >= 3 ? '🔴 三级' : lvl === 2 ? '🟠 二级' : lvl === 1 ? '🟡 一级' : status === 'pinned' ? '★ 关注' : status === 'ignored' ? '已忽略' : '正常';
  }
  function levelTag(level, status) {
    var lvl = Math.min(3, level || 0);
    return h('span', { class: 'anom-pill ' + (lvl ? 'lvl-' + lvl : status === 'pinned' ? 'lvl-pin' : status === 'ignored' ? 'lvl-dim' : 'lvl-none') }, levelWord(level, status));
  }

  function ageText(hours) {
    if (hours == null || !isFinite(hours)) return '未知';
    if (hours < 1) return Math.max(1, Math.round(hours * 60)) + 'm';
    if (hours < 72) return hours.toFixed(1) + 'h';
    return Math.round(hours / 24) + '天';
  }

  function centsText(price) {
    if (price == null || !isFinite(price)) return '–';
    return (price * 100).toFixed(1) + '¢';
  }

  function usdMicro(v, signed) {
    if (v == null || !isFinite(v)) return '–';
    return signed ? fmt.signed(v) : fmt.usd(v, 0);
  }

  function pctOpt(v, digits) {
    if (v == null || !isFinite(v)) return '–';
    return fmt.pct(v, digits == null ? 1 : digits);
  }

  function signedPctOpt(v, digits) {
    if (v == null || !isFinite(v)) return '–';
    return fmt.signedPct(v, digits == null ? 1 : digits);
  }

  function shortTx(tx) {
    if (!tx || tx.length < 12) return tx || '–';
    return tx.slice(0, 6) + '…' + tx.slice(-4);
  }

  function watchActions(address, currentStatus, onDone) {
    var box = h('span', { class: 'anom-actions' });
    function btn(label, action, cls, title) {
      var b = h('button', { class: 'btn small ' + (cls || ''), type: 'button', title: title || '' }, label);
      b.addEventListener('click', function (ev) {
        ev.stopPropagation();
        b.disabled = true;
        PB.source.updateAnomalyWatch({ address: address, action: action }).then(function (res) {
          PB.toast(action === 'pin' ? '已设为永久关注' : action === 'ignore' ? '已忽略该钱包预警' : action === 'remove' ? '已移出异常追踪名单' : '已恢复自动追踪');
          if (PB.data && PB.data.refreshAnomalyBadges) PB.data.refreshAnomalyBadges(true);
          if (onDone) onDone(res);
        }, function (err) {
          b.disabled = false;
          PB.toast('操作失败: ' + ((err && err.message) || String(err)), 'bad');
        });
      });
      return b;
    }
    if (currentStatus !== 'pinned') box.appendChild(btn('永久关注', 'pin', 'primary', '加入重点名单并长期追踪'));
    else box.appendChild(btn('取消置顶', 'auto', '', '改回自动追踪状态'));
    if (currentStatus !== 'ignored') box.appendChild(btn('忽略', 'ignore', 'ghost', '不再对该钱包触发 Telegram 报警'));
    else box.appendChild(btn('恢复提醒', 'auto', '', '解除忽略并恢复报警'));
    if (currentStatus) box.appendChild(btn('移除', 'remove', 'ghost', '从异常追踪名单移除'));
    return box;
  }

  // ---------- 报警阈值调参弹窗(全部规则参数可改并持久化到 anomaly.json) ----------
  PB.openAnomalySettingsModal = function (onSaved) {
    var body = h('div', { class: 'anom-modal-body' }, h('p', { class: 'note' }, '正在读取当前异常检测阈值配置…'));
    var closeBtn = h('button', { class: 'btn', type: 'button' }, '关闭');
    closeBtn.addEventListener('click', ui.closeModal);
    var saveBtn = h('button', { class: 'btn primary', type: 'button', disabled: true }, '保存配置');
    var wrongSum = h('span', { class: 'anom-wrong-sum', role: 'status' });
    var dialog = ui.modal('异常盈利检测与报警阈值配置', body, [wrongSum, closeBtn, saveBtn], 'table');

    // 每个数字框记着能填多少(和看板那边认的范围一样)、是不是只能填整数: 填错的当场在旁边写明白, 改好了才能保存
    var numbers = [];
    function numInput(val, step, min, max, whole) {
      var node = h('input', { class: 'input num anom-num', type: 'number', value: val, step: step || '1', min: min, max: max });
      numbers.push({ node: node, was: val, min: min, max: max, whole: !!whole });
      node.addEventListener('change', checkNumbers);
      node.addEventListener('input', function () { if (node.classList.contains('is-bad')) checkNumbers(); });
      return node;
    }
    function checkNumbers() {
      var wrong = numbers.filter(function (item) {
        var why = PB.calc.numberWrong(item.node.value, item), box = item.node.closest('.anom-field'), note = box && box.querySelector('.anom-wrong');
        item.node.classList.toggle('is-bad', !!why);
        if (why) item.node.setAttribute('aria-invalid', 'true'); else item.node.removeAttribute('aria-invalid');
        if (note) note.textContent = why;
        return !!why;
      });
      wrongSum.textContent = wrong.length ? wrong.length + ' 项填得不对(标红的), 改好才能保存' : '';
      return wrong;
    }
    function field(label, input, unit) {
      return h('label', { class: 'anom-field' }, h('span', { class: 'muted' }, label), h('span', { class: 'anom-field-in' }, input, unit ? h('small', { class: 'muted' }, unit) : null),
        h('small', { class: 'anom-wrong' }));
    }

    PB.source.anomalySettings().then(function (reply) {
      if (!dialog.isConnected) return;
      var s = (reply && reply.settings) || {};
      var t1 = s.tier1 || {}, t2 = s.tier2 || {}, t3 = s.tier3 || {};
      var nw = s.newWallet || {}, lr = s.lowReversal || {}, ul = s.ultraLow || {}, st = s.streak || {}, sb = s.shortBurst || {}, os = s.oldShift || {};

      var enabled = h('input', { type: 'checkbox' }); enabled.checked = s.enabled !== false;
      var exTop = h('input', { type: 'checkbox' }); exTop.checked = s.requireExTopOpen !== false;
      var stratChg = h('input', { type: 'checkbox' }); stratChg.checked = s.alertOnStrategyChange !== false;
      var cooldown = numInput(s.cooldownMins != null ? s.cooldownMins : 60, '5', 0, 1440, true);
      var deltaPnl = numInput(s.deltaPnlU != null ? s.deltaPnlU : 500, '50', 0, 1000000);
      var roleFilter = ui.select([
        { value: 'all', label: 'Maker + Taker 全部' },
        { value: 'taker', label: '仅 Taker 占比≥50%' },
        { value: 'maker', label: '仅 Maker 占比≥50%' }
      ], s.roleFilter || 'all', function () {}, '报警统计角色');

      function tierInputs(t) {
        return {
          minRounds: numInput(t.minRounds || 6, '1', 1, 1000, true),
          minOpenTimes: numInput(t.minOpenTimes || 4, '1', 1, 1000, true),
          minPnlU: numInput(t.minPnlU || 500, '50', 1, 10000000),
          minRoiPct: numInput(t.minRoiPct != null ? t.minRoiPct : 20, '1', 0, 1000)
        };
      }
      var i1 = tierInputs(t1), i2 = tierInputs(t2), i3 = tierInputs(t3);

      var nwOn = h('input', { type: 'checkbox' }); nwOn.checked = nw.enabled !== false;
      var nwAge = numInput(nw.maxAgeHours || 72, '6', 1, 720, true);
      var nwRounds = numInput(nw.minRounds || 5, '1', 1, 500, true);
      var nwPnl = numInput(nw.minPnlU || 500, '50', 1, 1000000);
      var nwRoi = numInput(nw.minRoiPct != null ? nw.minRoiPct : 25, '1', 0, 1000);

      var lrOn = h('input', { type: 'checkbox' }); lrOn.checked = lr.enabled !== false;
      var lrPx = numInput(lr.maxPrice != null ? lr.maxPrice : 0.50, '0.01', 0.05, 0.95);
      var lrSec = numInput(lr.maxOffsetSecs || 60, '5', 5, 600, true);
      var lrRounds = numInput(lr.minRounds || 5, '1', 1, 500, true);
      var lrWr = numInput(lr.minWinRatePct || 75, '1', 1, 100);
      var lrPnl = numInput(lr.minPnlU || 800, '50', 1, 1000000);

      var ulOn = h('input', { type: 'checkbox' }); ulOn.checked = ul.enabled !== false;
      var ulPx = numInput(ul.maxPrice != null ? ul.maxPrice : 0.30, '0.01', 0.02, 0.50);
      var ulRounds = numInput(ul.minRounds || 5, '1', 1, 500, true);
      var ulWr = numInput(ul.minWinRatePct || 60, '1', 1, 100);
      var ulPnl = numInput(ul.minPnlU || 500, '50', 1, 1000000);

      var stOn = h('input', { type: 'checkbox' }); stOn.checked = st.enabled !== false;
      var stLen = numInput(st.minStreak || 6, '1', 2, 200, true);
      var stPnl = numInput(st.minPnlU || 500, '50', 1, 1000000);
      var stPx = numInput(st.maxAvgPrice != null ? st.maxAvgPrice : 0.70, '0.01', 0.10, 0.99);

      var sbOn = h('input', { type: 'checkbox' }); sbOn.checked = sb.enabled !== false;
      var sbPnl = numInput(sb.minPnlU || 1000, '50', 1, 1000000);
      var sbRounds = numInput(sb.minRounds || 5, '1', 1, 500, true);
      var sbOpen = numInput(sb.minOpenTimes || 3, '1', 1, 500, true);

      var osOn = h('input', { type: 'checkbox' }); osOn.checked = os.enabled !== false;
      var osPnl = numInput(os.minPnlU || 500, '50', 1, 1000000);
      var osSpd = numInput(os.speedRatio || 3.0, '0.5', 1.2, 50);
      var osSz = numInput(os.sizeRatio || 2.5, '0.5', 1.2, 50);
      var osFreq = numInput(os.freqRatio || 3.0, '0.5', 1.2, 50);

      PB.clear(body);
      var statusChips = h('div', { class: 'anom-status-row' },
        h('span', { class: 'chip ' + (reply.persisted ? 'ok' : '') }, reply.persisted ? '持久化文件已启用 (anomaly.json)' : '仅内存(未持久化)'),
        h('span', { class: 'chip' }, '通知方式: 仅看板存档追踪 (不发 TG 私信)'),
        h('span', { class: 'chip ' + (reply.bscRpcConfigured ? 'ok' : '') }, reply.bscRpcConfigured ? 'BSC RPC 已接入' : 'BSC RPC 未配置(可选)'),
        h('span', { class: 'chip' }, '已追踪 ' + fmt.int(reply.trackedCount || 0) + ' · 已存档 ' + fmt.int(reply.alertsSent || 0) + ' 次')
      );
      body.appendChild(statusChips);
      if (reply.lastError) body.appendChild(h('p', { class: 'note loss' }, '最近后台错误: ' + reply.lastError));

      body.appendChild(h('h3', { class: 'anom-sec-title' }, '全局开关与持续追踪'));
      body.appendChild(h('div', { class: 'anom-checks' },
        h('label', null, enabled, '启用全站异常盈利检测引擎（仅看板存档，不发 Telegram 私信）'),
        h('label', null, exTop, '三级预警要求剔除利润最高开盘时间组后净利仍 > 0'),
        h('label', null, stratChg, '策略类型发生明显变化时立即追加记录')
      ));
      body.appendChild(h('div', { class: 'anom-fields-row' },
        field('同等级冷却', cooldown, '分钟'),
        field('新增盈利追加记', deltaPnl, 'U'),
        field('报警角色筛选', roleFilter, '')
      ));

      body.appendChild(h('h3', { class: 'anom-sec-title' }, '三级滚动预警规则'));
      function tierBlock(title, inp) {
        return h('div', { class: 'anom-tier-row' },
          h('strong', null, title),
          field('已结算 ≥', inp.minRounds, '场'),
          field('独立开盘 ≥', inp.minOpenTimes, '个'),
          field('净利润 ≥', inp.minPnlU, 'U'),
          field('ROI ≥', inp.minRoiPct, '%')
        );
      }
      body.appendChild(tierBlock('🟡 一级 (1h)', i1));
      body.appendChild(tierBlock('🟠 二级 (6h)', i2));
      body.appendChild(tierBlock('🔴 三级 (24h)', i3));

      body.appendChild(h('h3', { class: 'anom-sec-title' }, '6 条独立特殊异常策略'));
      body.appendChild(h('div', { class: 'anom-tier-row' }, h('label', null, nwOn, '1. 新钱包暴利'), field('账龄 ≤', nwAge, 'h'), field('场次 ≥', nwRounds, '场'), field('净利 ≥', nwPnl, 'U'), field('ROI ≥', nwRoi, '%')));
      body.appendChild(h('div', { class: 'anom-tier-row' }, h('label', null, lrOn, '2. 低价反转'), field('价格 <', lrPx, ''), field('开盘 ≤', lrSec, 's'), field('场次 ≥', lrRounds, '场'), field('胜率 ≥', lrWr, '%'), field('净利 ≥', lrPnl, 'U')));
      body.appendChild(h('div', { class: 'anom-tier-row' }, h('label', null, ulOn, '3. 超低价高赔'), field('价格 ≤', ulPx, ''), field('场次 ≥', ulRounds, '场'), field('胜率 ≥', ulWr, '%'), field('净利 ≥', ulPnl, 'U')));
      body.appendChild(h('div', { class: 'anom-tier-row' }, h('label', null, stOn, '4. 连续高胜率'), field('同标的连胜 ≥', stLen, '场'), field('累计净利 ≥', stPnl, 'U'), field('均价 ≤', stPx, '')));
      body.appendChild(h('div', { class: 'anom-tier-row' }, h('label', null, sbOn, '5. 30m 暴利'), field('净利 ≥', sbPnl, 'U'), field('场次 ≥', sbRounds, '场'), field('独立开盘 ≥', sbOpen, '个')));
      body.appendChild(h('div', { class: 'anom-tier-row' }, h('label', null, osOn, '6. 老账户异动'), field('当日净利 ≥', osPnl, 'U'), field('盈速 ≥', osSpd, '×'), field('单笔 ≥', osSz, '×'), field('频次 ≥', osFreq, '×')));

      saveBtn.disabled = false;

      saveBtn.addEventListener('click', function () {
        var wrong = checkNumbers();
        if (wrong.length) {
          wrong[0].node.focus();
          if (wrong[0].node.scrollIntoView) wrong[0].node.scrollIntoView({ block: 'center' });
          PB.toast('没有保存: 有 ' + wrong.length + ' 项填得不对, 已经标红', 'bad');
          return;
        }
        saveBtn.disabled = true;
        saveBtn.textContent = '保存中…';
        var patch = {
          enabled: enabled.checked,
          tgEnabled: false,
          requireExTopOpen: exTop.checked,
          alertOnStrategyChange: stratChg.checked,
          cooldownMins: +cooldown.value,
          deltaPnlU: +deltaPnl.value,
          roleFilter: roleFilter.value,
          tier1: { minRounds: +i1.minRounds.value, minOpenTimes: +i1.minOpenTimes.value, minPnlU: +i1.minPnlU.value, minRoiPct: +i1.minRoiPct.value },
          tier2: { minRounds: +i2.minRounds.value, minOpenTimes: +i2.minOpenTimes.value, minPnlU: +i2.minPnlU.value, minRoiPct: +i2.minRoiPct.value },
          tier3: { minRounds: +i3.minRounds.value, minOpenTimes: +i3.minOpenTimes.value, minPnlU: +i3.minPnlU.value, minRoiPct: +i3.minRoiPct.value },
          newWallet: { enabled: nwOn.checked, maxAgeHours: +nwAge.value, minRounds: +nwRounds.value, minPnlU: +nwPnl.value, minRoiPct: +nwRoi.value },
          lowReversal: { enabled: lrOn.checked, maxPrice: +lrPx.value, maxOffsetSecs: +lrSec.value, minRounds: +lrRounds.value, minWinRatePct: +lrWr.value, minPnlU: +lrPnl.value },
          ultraLow: { enabled: ulOn.checked, maxPrice: +ulPx.value, minRounds: +ulRounds.value, minWinRatePct: +ulWr.value, minPnlU: +ulPnl.value },
          streak: { enabled: stOn.checked, minStreak: +stLen.value, minPnlU: +stPnl.value, maxAvgPrice: +stPx.value },
          shortBurst: { enabled: sbOn.checked, minPnlU: +sbPnl.value, minRounds: +sbRounds.value, minOpenTimes: +sbOpen.value },
          oldShift: { enabled: osOn.checked, minPnlU: +osPnl.value, speedRatio: +osSpd.value, sizeRatio: +osSz.value, freqRatio: +osFreq.value }
        };
        PB.source.saveAnomalySettings(patch).then(function (saved) {
          PB.meta.anomaly = saved;
          ui.closeModal();
          PB.toast('异常盈利检测配置已保存并生效');
          if (PB.data && PB.data.refreshAnomalyBadges) PB.data.refreshAnomalyBadges(true);
          if (onSaved) onSaved(saved);
        }, function (err) {
          saveBtn.disabled = false;
          saveBtn.textContent = '保存配置';
          PB.toast('保存失败: ' + ((err && err.message) || String(err)), 'bad', 8000);
        });
      });
    }, function (err) {
      if (!dialog.isConnected) return;
      PB.clear(body).appendChild(ui.empty('读取配置失败', (err && err.message) || String(err)));
    });
  };

  function listParams() {
    return {
      window: state.window,
      asset: state.asset,
      interval: state.interval,
      role: state.role,
      age: state.age,
      minPnl: state.minPnl,
      status: state.status,
      sort: state.sort,
      dir: state.dir
    };
  }

  // 列表上面那一行: 有多少在预警(各级几个)、盯着多少、存了多少次。以前是四个大格子, 手机上光它们就占了小半屏
  function summaryLine(summary, cfgWrap, alerts) {
    var tierSum = (summary.tier3 || 0) + (summary.tier2 || 0) + (summary.tier1 || 0);
    var activeSum = summary.active != null ? summary.active : Math.max(tierSum, summary.special || 0);
    var off = !!(cfgWrap.settings && cfgWrap.settings.enabled === false);
    function count(n) { return h('b', null, fmt.int(n || 0)); }
    function more(text) { return h('span', { class: 'wide-only' }, text); }      // 手机上不摆的那半句
    return h('section', { class: 'card anom-sum', 'aria-label': '现在的预警情况' },
      h('div', { class: 'anom-sum-now' }, count(activeSum), ' 个在预警 ',
        h('span', { class: 'anom-sum-tiers', title: '三级(24 小时)、二级(6 小时)、一级(1 小时)、命中特殊规则的各有几个。一个钱包可以同时命中几条; 只命中特殊规则的, 名单里标成一级' },
          '🔴 ', more('三级 '), count(summary.tier3), ' · 🟠 ', more('二级 '), count(summary.tier2), ' · 🟡 ', more('一级 '), count(summary.tier1), ' · 特殊规则 ', count(summary.special))),
      h('div', { class: 'anom-sum-rest' },
        h('span', null, '盯着 ', count(summary.totalWallets), ' 个钱包', more('(近 8 天 ' + fmt.int(summary.indexedRounds || 0) + ' 轮)')),
        h('span', null, '重点追踪 ', count(summary.tracked), summary.pinned || summary.ignored ? more('(永久关注 ' + fmt.int(summary.pinned || 0) + ', 已忽略 ' + fmt.int(summary.ignored || 0) + ')') : null),
        off ? h('span', { class: 'loss' }, '检测已暂停')
          : h('span', { title: '报警只存在看板里(见下面的"最近异常报警快照"), 不发 Telegram 私信' }, '存了 ', count(cfgWrap.alertsSent || alerts.length), ' 次预警',
            more('(不发 Telegram)' + (cfgWrap.lastAlertAt ? ', 最近 ' + fmt.dateTime(cfgWrap.lastAlertAt, tzOffset()) : '')))));
  }

  // ---------- 列表视图 (#/anomalies) ----------
  function drawList(root, reply, ctx) {
    var assets = reply.assets || [];
    var reqSeq = 0;

    var latestRows = [];
    var exportBtn = h('button', { class: 'btn', type: 'button', disabled: true, title: '导出当前筛选结果到 CSV 文件' }, '导出 CSV');
    var watchTopBtn = h('button', { class: 'btn', type: 'button', disabled: true, title: '将当前排名前 10 个异常/高盈利地址批量加入观察列表' }, '前 10 加观察');
    var refreshBtn = h('button', { class: 'btn', type: 'button', title: '重新扫描最新已结算轮次并刷新排行' }, '刷新');
    var settingsBtn = h('button', { class: 'btn primary', type: 'button', title: '调整三级预警与 6 条特殊策略阈值、冷却和 Telegram 报警开关' }, '报警阈值配置…');
    var foldBtn = h('button', { class: 'btn filters-toggle', type: 'button', 'aria-controls': 'anom-filters' });

    exportBtn.addEventListener('click', function () {
      if (!latestRows.length) return;
      var usd = function (v) { return v == null ? '' : (v / PB.MICRO).toFixed(6); };
      var ratio = function (v) { return v == null || !isFinite(v) ? '' : v.toFixed(6); };
      var header = ['序号', '预警等级', '追踪状态', '疑似策略', '地址', '名称', '净利润', '剔除最高开盘净利', '投入', 'ROI',
        '胜率', '盈利场次', '总场次', '独立开盘组', '最长连胜', '同标的连胜', '吃单占比', '账龄(小时)', '交易量', '主要盈利来源', '触发原因', '最近活跃'];
      var body = latestRows.map(function (r, i) {
        var mkts = (r.topMarkets || []).map(function (m) { return m.label + ' ' + fmt.signed(m.pnl, 0); }).join(' / ');
        var rules = (r.rules || []).map(function (x) { return x.label; }).join(' ; ');
        return [
          i + 1, r.level >= 3 ? '三级' : r.level === 2 ? '二级' : r.level === 1 ? '一级' : '正常',
          STATUS_LABEL[r.status] || '', r.strategy || '', r.address, PB.nameOf(r.address) || r.name || '',
          usd(r.pnl), usd(r.exTopOpenPnl), usd(r.invested), ratio(r.roi), ratio(r.winRate),
          r.wins, r.rounds, r.openTimes, r.maxStreak, r.sameSeriesStreak, ratio(r.takerShare),
          r.ageHours != null && isFinite(r.ageHours) ? r.ageHours.toFixed(1) : '', usd(r.volume), mkts, rules,
          r.lastTrade > 0 ? fmt.dateTimeSeconds(r.lastTrade, tzOffset()) : ''
        ];
      });
      var notes = [
        ['统计窗口', state.window],
        ['筛选条件', [
          state.asset ? '标的:' + state.asset : null,
          state.interval ? '周期:' + state.interval + 's' : null,
          state.role !== 'all' ? '角色:' + state.role : null,
          state.age !== 'all' ? '账龄:' + state.age : null,
          state.minPnl ? '最低盈利≥' + state.minPnl + 'U' : null,
          state.status !== 'all' ? '状态:' + state.status : null
        ].filter(Boolean).join('; ') || '默认'],
        ['钱包数', latestRows.length + ' 个'],
        ['导出时间', fmt.dateTime(PB.now(), tzOffset())]
      ];
      PB.csv('predict-anomalies-' + state.window + '-' + PB.today() + '.csv', header, body, notes);
      PB.toast('已导出异常监控 CSV（' + fmt.int(latestRows.length) + ' 个钱包）');
    });

    watchTopBtn.addEventListener('click', function () {
      var pick = latestRows.slice(0, 10);
      if (!pick.length) return;
      if (PB.watch.pending) { PB.toast('正在读取观察列表，请稍候再试', 'bad'); return; }
      if (PB.watch.failed) { PB.toast('观察列表未读出，暂不能批量导入', 'bad'); return; }
      var entries = pick.map(function (r, idx) {
        var existing = PB.watch.get(r.address);
        var note = existing && existing.note ? '' : ('异常监控(' + state.window + ') #' + (idx + 1) + (r.strategy ? ' · ' + r.strategy : '')).slice(0, 200);
        return { address: r.address, label: '', note: note };
      });
      var res = PB.watch.merge(entries);
      if (!res) return;
      res.saved.then(function (ok) {
        if (!ok && (res.added || res.updated)) return;
        PB.toast(res.added ? '已将 ' + res.added + ' 个新异常钱包加入观察列表' : '前 ' + pick.length + ' 个钱包都已在观察列表中');
      }, function (err) {
        PB.toast('导入失败: ' + ((err && err.message) || String(err)), 'bad');
      });
    });

    if (PB.researchTabs) root.appendChild(PB.researchTabs('anomalies'));
    root.appendChild(h('div', { class: 'page-head anom-head' },
      h('div', null,
        h('h1', null, '全站异常盈利监控'),
        h('div', { class: 'sub wide-only' }, '跨全站短周期涨跌市场实时滚动扫描 · 按完整地址去重归一 · 3 级预警 + 6 条特殊策略 + 15 维因果诊断')),
      h('div', { class: 'addr-row' }, watchTopBtn, exportBtn, settingsBtn, refreshBtn)));

    var stack = h('div', { class: 'stack' });
    root.appendChild(stack);

    var sumSlot = h('div');
    stack.appendChild(sumSlot);

    var cardTitle = h('h2', null, '异常盈利钱包排行 (' + state.window + ')');
    var cardMeta = h('span', { class: 'muted' }, '');
    var phoneMeta = h('span', { class: 'muted phone-only anom-count' }, '');      // 手机上标题那一行不摆, 个数写在排序旁边
    var tableHolder = h('div');
    var alertSlot = h('div');

    function paintData(rep) {
      var summary = (rep && rep.summary) || {}, rows = (rep && rep.rows) || [], alerts = (rep && rep.alerts) || [];
      latestRows = rows;
      exportBtn.disabled = !rows.length;
      watchTopBtn.disabled = !rows.length;
      watchTopBtn.textContent = rows.length ? '前 ' + Math.min(10, rows.length) + ' 加观察' : '前 10 加观察';
      var cfgWrap = (rep && rep.config) || {};
      PB.meta.anomaly = cfgWrap;

      PB.clear(sumSlot).appendChild(summaryLine(summary, cfgWrap, alerts));

      cardTitle.textContent = '异常盈利钱包排行 (' + state.window + ')';
      var total = (rep && rep.total) || rows.length;
      cardMeta.textContent = '匹配 ' + fmt.int(total) + ' 个钱包' + (total > rows.length ? ', 列出前 ' + fmt.int(rows.length) + ' 个' : '') + ' · 点一行看它的 15 维策略分析';
      phoneMeta.textContent = fmt.int(total) + ' 个钱包';

      PB.clear(tableHolder);
      if (!rows.length) {
        tableHolder.appendChild(ui.empty('当前筛选条件下暂无异常或盈利钱包',
          '放宽窗口、标的、最低盈利或追踪状态筛选再看；后台会在各市场轮次结算后自动增量刷新。'));
      } else {
        var narrow = ui.narrowScreen();
        // 手机上一格写两行: 地址下面是等级和策略, 净利润下面是 ROI, 胜率下面是赢了几场; 不用横着滑就看得到
        function two(top, under) { return narrow ? h('span', { class: 'anom-two' }, top, h('small', { class: 'muted' }, under)) : top; }
        function address(r) { return ui.address(r.address, { link: false, anomaly: false, name: PB.nameOf(r.address) || r.name || undefined }); }
        function why(r) { return (r.rules || []).map(function (x) { return x.label + (x.detail ? ' (' + x.detail + ')' : ''); }).join('\n'); }
        var cols = [
          { key: 'rank', title: '#', align: 'center', cls: 'center rank', cell: function (r, i) { return String(i + 1); } },
          narrow ? null : { key: 'score', title: '预警 / 策略', align: 'left', cls: 'left', sort: true, cell: function (r) {
            // 在预警的都在自动追踪名单里, 不用每行写一遍; 没在预警、还留在名单里的才写
            var tag = r.level && r.status === 'auto' ? '' : r.level || r.status === 'auto' ? STATUS_LABEL[r.status] : '';
            return h('span', { class: 'anom-cell-row', title: why(r) || r.strategy }, levelTag(r.level, r.status), h('small', { class: 'muted' }, r.strategy || '–', tag ? ' · ' + tag : ''));
          } },
          { key: 'address', title: narrow ? '钱包' : '钱包地址', align: 'left', cls: 'left', sticky: true, cell: function (r) {
            var open = { class: 'link small', title: '看这个钱包的 15 维策略分析' };
            // 点整行看它的分析只有鼠标能用: 旁边放一个链接, 用键盘(Tab + 回车)也打得开
            if (!narrow) return h('span', { class: 'anom-addr-cell' }, address(r), ' ', PB.link('/anomalies/' + r.address, open, '诊断 →'));
            return h('span', { class: 'anom-who' }, address(r),
              h('small', { title: why(r) || null }, levelWord(r.level, r.status), ' · ', PB.link('/anomalies/' + r.address, open, r.strategy || '诊断 →')));
          } },
          { key: 'pnl', title: '净利润', sort: true, tip: '所选滚动窗口内已结算净盈亏(含手续费与返佣)；悬停看剔除最高开盘时间组后的剩余净利', cell: function (r) {
            var exTip = '剔除最高开盘时间组后净利: ' + usdMicro(r.exTopOpenPnl, true) + ' U · 投入: ' + usdMicro(r.invested, false) + ' U';
            return two(h('span', { class: 'num ' + ui.tone(r.pnl), title: exTip }, usdMicro(r.pnl, true)), 'ROI ' + signedPctOpt(r.roi, 1));
          } },
          narrow ? null : { key: 'roi', title: 'ROI', sort: true, tip: '实际净利润 ÷ 已结算交易实际投入金额', cell: function (r) {
            return h('span', { class: 'num ' + (r.roi != null ? ui.tone(r.roi) : '') }, signedPctOpt(r.roi, 2));
          } },
          { key: 'winRate', title: '胜率', sort: true, tip: '盈利场次 ÷ 已结算场次', cell: function (r) {
            var share = fmt.int(r.wins) + '/' + fmt.int(r.rounds);
            return narrow ? two(pctOpt(r.winRate, 1), share) : h('span', { class: 'nowrap num' }, pctOpt(r.winRate, 1), h('small', { class: 'muted' }, ' ' + share));
          } },
          narrow ? null : { key: 'openTimes', title: '开盘组', tip: '独立开盘时间数量(剔除同开盘多标的同时下单的重复计数)', cell: function (r) { return fmt.int(r.openTimes); } },
          { key: 'maxStreak', title: '连胜', sort: true, tip: '窗口内最长连续盈利场次(括号为同标的同周期最长连胜)', cell: function (r) {
            return h('span', { class: 'num nowrap' }, fmt.int(r.maxStreak), r.sameSeriesStreak >= 4 ? h('small', { class: 'muted' }, ' (同' + r.sameSeriesStreak + ')') : null);
          } },
          narrow ? null : { key: 'taker', title: '吃单%', tip: '主动吃单金额占总成交额比例', cell: function (r) { return pctOpt(r.takerShare, 0); } },
          narrow ? null : { key: 'age', title: '账龄', sort: true, tip: '首次交易距今时长(未知表示尚未拉取平台首笔记录)', cell: function (r) { return h('span', { class: 'nowrap num' }, ageText(r.ageHours)); } },
          narrow ? null : { key: 'volume', title: '交易量', sort: true, cell: function (r) { return usdMicro(r.volume, false); } },
          { key: 'lastTrade', title: '最近活跃', sort: true, cell: function (r) {
            var info = fmt.lastTrade(r.lastTrade, tzOffset(), true);
            return h('span', { class: 'nowrap num' + (r.lastTrade > 0 ? '' : ' muted'), title: info.title || null }, info.text);
          } },
          // 一行写得下几个写几个(放不下的用 … 截掉, 停上去看全), 不再一个市场占一行
          narrow ? null : { key: 'markets', title: '主要盈利来源', align: 'left', cls: 'left anom-src', cell: function (r) {
            var list = r.topMarkets || [];
            if (!list.length) return '–';
            return h('span', { title: '赚得最多的几个市场:\n' + list.map(function (m) { return m.label + ' ' + fmt.signed(m.pnl); }).join('\n') }, list.map(function (m, i) {
              return [i ? h('span', { class: 'muted' }, ' · ') : null, m.label + ' ', h('span', { class: ui.tone(m.pnl) }, fmt.signed(m.pnl))];
            }));
          } },
          { key: 'ops', title: '追踪操作', align: 'right', cell: function (r) {
            return watchActions(r.address, r.status, function () { refreshInPlace(); });
          } }
        ].filter(Boolean);

        tableHolder.appendChild(ui.table({
          columns: cols,
          rows: rows,
          stickyHead: true,
          sort: { key: state.sort, dir: state.dir },
          onSort: function (key) {
            if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc';
            else { state.sort = key; state.dir = 'desc'; }
            sortSel.value = state.sort;
            refreshInPlace();
          },
          onRow: function (r) { PB.go('/anomalies/' + r.address); },
          rowClass: function (r) { return r.level >= 3 ? 'anom-row-l3' : r.level === 2 ? 'anom-row-l2' : r.status === 'ignored' ? 'dim' : ''; }
        }));
      }

      PB.clear(alertSlot);
      if (alerts.length) {
        var alertTable = ui.table({
          columns: [
            { key: 'time', title: '触发时间', align: 'left', cls: 'nowrap', cell: function (a) { return fmt.dateTime(a.triggeredAt, tzOffset()); } },
            { key: 'level', title: '等级', align: 'left', cell: function (a) { return levelTag(a.level, ''); } },
            { key: 'addr', title: '钱包', align: 'left', cls: 'left', cell: function (a) {
              return h('span', { class: 'anom-addr-cell' }, ui.address(a.address, { link: false, anomaly: false, name: PB.nameOf(a.address) || a.name || undefined }), ' ',
                PB.link('/anomalies/' + a.address, { class: 'link small', title: '看这个钱包的 15 维策略分析' }, '诊断 →'));
            } },
            { key: 'pnl', title: '窗口净利', cell: function (a) { return h('span', { class: 'num ' + ui.tone(a.windowPnl) }, usdMicro(a.windowPnl, true)); } },
            { key: 'roi', title: 'ROI', cell: function (a) { return signedPctOpt(a.roi, 2); } },
            { key: 'strategy', title: '疑似策略', align: 'left', cell: function (a) { return a.strategy || '–'; } },
            { key: 'rules', title: '触发原因', align: 'left', cls: 'left', cell: function (a) { return a.rules || '–'; } },
            { key: 'tg', title: '推送', cell: function (a) { return h('span', { class: 'chip ' + (a.tgSent ? 'ok' : '') }, a.tgSent ? '已推 TG' : '已存档'); } }
          ],
          rows: alerts,
          onRow: function (a) { PB.go('/anomalies/' + a.address); }
        });
        alertSlot.appendChild(ui.card('最近异常报警快照', '持久化于 SQLite anomaly_alerts，可用于事后复盘与回测', alertTable));
      }
    }

    function refreshInPlace() {
      var token = ++reqSeq;
      paintFold();
      tableHolder.classList.add('is-loading');
      PB.source.anomalies(listParams()).then(function (fresh) {
        if (token !== reqSeq || !tableHolder.isConnected) return;
        tableHolder.classList.remove('is-loading');
        paintData(fresh);
      }, function (err) {
        if (token !== reqSeq || !tableHolder.isConnected) return;
        tableHolder.classList.remove('is-loading');
        PB.toast('刷新异常排行失败: ' + ((err && err.message) || String(err)), 'bad');
      });
    }

    refreshBtn.addEventListener('click', refreshInPlace);
    settingsBtn.addEventListener('click', function () { PB.openAnomalySettingsModal(refreshInPlace); });

    // 筛选工具栏(保持常驻不销毁, 切换窗口/筛选/排序不丢焦点不整页闪烁)
    var winSeg = ui.seg(WINDOWS.map(function (w) { return { value: w.code, label: w.label }; }), state.window, function (v) {
      state.window = v; refreshInPlace();
    }, '统计滚动时间窗口');
    var statusSeg = ui.seg(STATUSES, state.status, function (v) {
      state.status = v; refreshInPlace();
    }, '追踪状态');
    var assetSel = ui.select([{ value: '', label: '全部标的' }].concat(assets.map(function (a) { return { value: a, label: a }; })),
      state.asset, function (v) { state.asset = v; refreshInPlace(); }, '交易标的');
    var ivSel = ui.select(INTERVALS, state.interval, function (v) { state.interval = v; refreshInPlace(); }, '市场周期');
    var roleSel = ui.select(ROLES, state.role, function (v) { state.role = v; refreshInPlace(); }, 'Maker / Taker');
    var ageSel = ui.select(AGES, state.age, function (v) { state.age = v; refreshInPlace(); }, '新老账户');
    var minPnlIn = h('input', { class: 'input num anom-minpnl', type: 'number', placeholder: '最低盈利 U', value: state.minPnl, step: '100', 'aria-label': '最低盈利金额(U)' });
    minPnlIn.addEventListener('change', function () { state.minPnl = minPnlIn.value.trim(); refreshInPlace(); });
    minPnlIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { state.minPnl = minPnlIn.value.trim(); refreshInPlace(); } });

    var sortSel = ui.select([
      { value: 'pnl', label: '按净利润' },
      { value: 'score', label: '按预警级别/评分' },
      { value: 'roi', label: '按 ROI' },
      { value: 'winRate', label: '按胜率' },
      { value: 'maxStreak', label: '按连续盈利场次' },
      { value: 'age', label: '按账户年龄' },
      { value: 'volume', label: '按交易量' },
      { value: 'lastTrade', label: '按最近活跃时间' }
    ], state.sort, function (v) { state.sort = v; state.dir = 'desc'; refreshInPlace(); }, '排序字段');

    var resetBtn = h('button', { class: 'btn small ghost', type: 'button' }, '重置筛选');
    resetBtn.addEventListener('click', function () {
      Object.assign(state, { window: '24h', asset: '', interval: '', role: 'all', age: 'all', minPnl: '', status: 'all', sort: 'pnl', dir: 'desc' });
      ctx.reload();
    });

    winSeg.classList.add('anom-win');
    var filterBar1 = h('div', { class: 'toolbar anom-bar' }, h('span', { class: 'muted wide-only' }, '窗口'), winSeg, phoneMeta, h('span', { class: 'spacer' }), sortSel, foldBtn);
    var filterBar2 = h('div', { class: 'toolbar filters anom-bar', id: 'anom-filters', role: 'group', 'aria-label': '筛选条件' }, statusSeg, assetSel, ivSel, roleSel, ageSel, minPnlIn, resetBtn);
    // 手机上这一排条件收在"筛选"后面, 按钮上写着几个在生效; 宽屏上一直摆着, 没有这个按钮
    function paintFold() {
      var count = [state.status !== 'all', state.asset, state.interval, state.role !== 'all', state.age !== 'all', state.minPnl].filter(Boolean).length;
      foldBtn.textContent = '筛选' + (count ? ' ' + count : '') + (filtersOpen ? ' ▴' : ' ▾');
      foldBtn.setAttribute('aria-expanded', String(filtersOpen));
      filterBar2.classList.toggle('folded', !filtersOpen);
    }
    foldBtn.addEventListener('click', function () { filtersOpen = !filtersOpen; paintFold(); });

    stack.appendChild(h('section', { class: 'card flush anom-list' },
      h('div', { class: 'card-head' }, cardTitle, cardMeta),
      filterBar1, filterBar2, tableHolder));
    stack.appendChild(alertSlot);

    paintFold();
    paintData(reply);

    stack.appendChild(ui.help('异常盈利检测规则与口径说明', [
      ['三级滚动预警', '🟡 一级(1h)：≥6场、独立开盘≥4、净利≥500U、ROI≥20%；🟠 二级(6h)：≥12场、独立开盘≥6、净利≥1500U、ROI≥15%；🔴 三级(24h)：≥20场、独立开盘≥10、净利≥3000U、ROI≥10%。默认均要求剔除利润最高的 1 个开盘时间组后净利仍 > 0。'],
      ['6 条特殊异常策略', '① 新钱包暴利(≤72h, ≥5场, ≥500U, ROI≥25%)；② 低价反转(<50¢, 开盘60s内主动吃单逆向, 24h≥5场, 胜率≥75%, ≥800U)；③ 超低价高赔(≤30¢, 24h≥5场, 胜率≥60%, ≥500U)；④ 同标的同周期连胜(≥6连胜, ≥500U, 均价≤70¢)；⑤ 30分钟短时暴利(≥1000U, ≥5场, ≥3独立开盘)；⑥ 老账户行为突变(对比过去7天基线的盈速、单笔、频次、胜率或 ROI 骤增)。'],
      ['因果约束与盈亏口径', 'ROI = 实际净利润 ÷ 已结算交易实际投入金额，平局按 0.5 兑付比例计，已扣除手续费与返佣。策略分析严格禁止使用成交时刻之后的数据推断入场条件。'],
      ['持续追踪机制', '首次触发自动加入重点追踪名单；同等级默认冷却 60 分钟，等级提升、新增盈利 ≥500U 或策略类型突变立即追加提醒，并保留报警快照。']
    ]));
  }

  // ---------- 单钱包 15 维策略分析页 (#/anomalies/<address>) ----------
  function drawDetail(root, data, ctx) {
    var addr = data.address, ev = data.evaluation || {}, watch = data.watch || null;
    var windows = data.windows || {}, an = data.analysis || {};
    var fills = data.recentFills || [], openPos = data.openPositions || [], integrity = data.dataIntegrity || {}, onchain = data.onchain || {}, alerts = data.alerts || [];
    var status = watch ? watch.status : '';
    var remark = PB.remarkOf(addr), nick = data.name || PB.names.get(addr.toLowerCase()) || '';      // 标题写自己起的备注名, 平台昵称放在旁边
    var copyBtn = h('button', { class: 'btn small', type: 'button' }, '复制地址');
    copyBtn.addEventListener('click', function () { PB.copy(addr); });

    root.appendChild(h('div', { class: 'page-head' },
      h('div', null,
        h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap', gap: '8px' } },
          h('h1', null, remark || nick || fmt.short(addr)),
          remark && nick && nick !== remark ? h('span', { class: 'chip' }, '平台昵称: ' + nick) : null,
          levelTag(ev.level, status),
          ev.strategy ? h('span', { class: 'chip ok' }, '疑似策略: ' + ev.strategy) : null),
        h('div', { class: 'addr-row', style: { 'margin-top': '6px', 'flex-wrap': 'wrap' } },
          ui.star(addr),
          h('span', { class: 'addr plain' }, h('span', { class: 'hex' }, addr)),
          copyBtn,
          ui.profileLink(addr, { class: 'btn small' }),
          PB.link('/address/' + addr, { class: 'btn small' }, '单市场地址页'),
          PB.link('/versus?mode=pair&a=' + addr, { class: 'btn small' }, '集群对比'))),
      h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } },
        watchActions(addr, status, function () { ctx.reload(); }),
        PB.link('/anomalies', { class: 'btn ghost' }, '← 返回异常监控'))));

    var stack = h('div', { class: 'stack' });
    root.appendChild(stack);

    // 触发评估与账户基础信息
    var w24 = windows['24h'] || {}, w7d = windows['7d'] || {};
    var rules = ev.rules || [];
    var ruleNodes = rules.length
      ? h('div', { class: 'anom-rule-list' }, rules.map(function (r) {
          return h('span', { class: 'chip ' + (r.tier >= 3 ? 'bad' : r.tier >= 1 ? 'busy' : 'ok'), title: r.detail || '' },
            r.label + (r.detail ? ' · ' + r.detail : ''));
        }))
      : h('p', { class: 'note' }, '当前时刻未命中任何报警阈值(仍可查看完整 10 窗口与 15 维特征)。');

    var balText = onchain.usdtBalance != null
      ? fmt.num(onchain.usdtBalance, 2) + ' U' + (onchain.bnbBalance != null ? ' · ' + fmt.num(onchain.bnbBalance, 3) + ' BNB' : '')
      : '未接 RPC';
    var evalKpis = h('div', { class: 'kpis' },
      ui.kpi('24h 净利润 / ROI', h('span', { class: ui.tone(w24.pnl || 0) }, usdMicro(w24.pnl || 0, true) + ' U'), 'ROI ' + signedPctOpt(w24.roi, 2) + ' · 投入 ' + usdMicro(w24.invested || 0, false) + ' U'),
      ui.kpi('24h 场次与胜率', pctOpt(w24.winRate, 1), fmt.int(w24.wins || 0) + '胜 ' + fmt.int(w24.losses || 0) + '负 · ' + fmt.int(w24.openTimes || 0) + ' 个独立开盘'),
      ui.kpi('账户首次交易与账龄', data.firstTrade ? fmt.dateTime(data.firstTrade, tzOffset()) : '待查询 / 未知', '账龄 ' + ageText(data.ageHours) + ' · 7天净利 ' + usdMicro(w7d.pnl || 0, true) + ' U'),
      ui.kpi('钱包余额 / 评分', balText, '异常综合评分 ' + fmt.int(ev.score || 0) + ' · 主触发 ' + (ev.primaryWindow || '24h'))
    );
    var shiftNote = null;
    if (ev.shiftMetrics && ev.shiftMetrics.length) {
      shiftNote = h('p', { class: 'note loss', style: { 'margin-top': '8px' } }, '老账户行为突变指标: ' + ev.shiftMetrics.join('；'));
    } else if (ev.shiftInsufficientHistory) {
      shiftNote = h('p', { class: 'note', style: { 'margin-top': '8px' } }, '老账户对比提示: 过去 7 天前置历史样本不足，未执行老账户突变判定。');
    }
    stack.appendChild(ui.card('异常评估与触发原因', watch ? ('追踪状态: ' + (STATUS_LABEL[watch.status] || watch.status) + (watch.lastAlertAt ? ' · 上次报警 ' + fmt.dateTime(watch.lastAlertAt, tzOffset()) : '')) : '未在重点追踪名单', evalKpis, ruleNodes, shiftNote));

    // 10 个滚动时间窗口全量指标表 + 点击切换各标的/周期独立盈亏拆解
    var winRows = WINDOWS.map(function (w) { return windows[w.code]; }).filter(Boolean);
    var marketBox = h('div', { class: 'anom-market-sub' });
    var winTableWrap = h('div');
    function paintMarketBreakdown(code) {
      state.detailWin = code;
      var wm = windows[code] || {};
      var bm = wm.byMarket || [];
      Array.prototype.forEach.call(winTableWrap.querySelectorAll('tbody tr'), function (tr, idx) {
        var row = winRows[idx];
        tr.classList.toggle('is-watch', !!(row && row.window === code));
      });
      PB.clear(marketBox);
      marketBox.appendChild(h('h3', { class: 'anom-sub-h' }, '各标的 × 周期独立盈亏 (' + (wm.label || code) + ')'));
      if (!bm.length) {
        marketBox.appendChild(h('p', { class: 'note' }, '该窗口暂无已结算场次。'));
        return;
      }
      marketBox.appendChild(ui.table({
        columns: [
          { key: 'label', title: '市场', align: 'left', cls: 'left', cell: function (m) { return m.label; } },
          { key: 'asset', title: '标的', cell: function (m) { return m.asset; } },
          { key: 'pnl', title: '净利润', cell: function (m) { return h('span', { class: 'num ' + ui.tone(m.pnl) }, usdMicro(m.pnl, true)); } },
          { key: 'invested', title: '投入', cell: function (m) { return usdMicro(m.invested, false); } },
          { key: 'roi', title: 'ROI', cell: function (m) { return signedPctOpt(m.roi, 2); } },
          { key: 'rounds', title: '场次', cell: function (m) { return fmt.int(m.wins) + '胜 / ' + fmt.int(m.rounds) + '场'; } },
          { key: 'vol', title: '交易量', cell: function (m) { return usdMicro(m.volume, false); } }
        ],
        rows: bm
      }));
    }

    var winTable = ui.table({
      columns: [
        { key: 'window', title: '窗口', align: 'left', cls: 'left nowrap', cell: function (m) { return h('strong', null, m.label || m.window); } },
        { key: 'pnl', title: '净利润', cell: function (m) { return h('span', { class: 'num ' + ui.tone(m.pnl) }, usdMicro(m.pnl, true)); } },
        { key: 'roi', title: 'ROI', cell: function (m) { return signedPctOpt(m.roi, 2); } },
        { key: 'invested', title: '累计投入', cell: function (m) { return usdMicro(m.invested, false); } },
        { key: 'rounds', title: '场次(开盘组)', cell: function (m) { return fmt.int(m.rounds) + ' (' + fmt.int(m.openTimes) + ')'; } },
        { key: 'wl', title: '盈/亏 · 胜率', cell: function (m) { return fmt.int(m.wins) + '/' + fmt.int(m.losses) + ' · ' + pctOpt(m.winRate, 1); } },
        { key: 'fills', title: '笔数', cell: function (m) { return fmt.int(m.fills); } },
        { key: 'maxWin', title: '最大单赚/亏', cell: function (m) { return h('span', { class: 'nowrap num' }, usdMicro(m.maxWin, true) + ' / ' + usdMicro(m.maxLoss, true)); } },
        { key: 'dd', title: '最大回撤', cell: function (m) { return usdMicro(m.maxDrawdown, false); } },
        { key: 'streak', title: '最长连胜', cell: function (m) { return fmt.int(m.maxStreak); } },
        { key: 'mt', title: '吃/挂%', cell: function (m) { return pctOpt(m.takerShare, 0) + ' / ' + pctOpt(m.makerShare, 0); } },
        { key: 'ud', title: '买涨/跌%', cell: function (m) { return pctOpt(m.upShare, 0) + ' / ' + pctOpt(m.downShare, 0); } },
        { key: 'avgP', title: '均价/均笔', cell: function (m) { return centsText(m.avgPrice) + ' · ' + (m.avgFillUsd != null ? fmt.num(m.avgFillUsd, 0) + 'U' : '–'); } },
        { key: 'ex', title: '去最高组净利', cell: function (m) { return h('span', { class: 'num ' + ui.tone(m.exTopOpenPnl) }, usdMicro(m.exTopOpenPnl, true)); } }
      ],
      rows: winRows,
      onRow: function (m) { paintMarketBreakdown(m.window); },
      rowClass: function (m) { return m.window === state.detailWin ? 'is-watch' : ''; }
    });
    winTableWrap.appendChild(winTable);
    paintMarketBreakdown(state.detailWin);
    stack.appendChild(ui.card('10 个滚动时间窗口全量统计', '点击任意窗口行查看对应的各标的 × 周期独立盈亏拆解', winTableWrap, marketBox));

    // 15 维自动策略分析面板
    stack.appendChild(drawAnalysis15(an, onchain));

    // 未结算仓位 & 盈亏数据完整性核对
    var integBox = h('div', { class: 'stack' });
    var warns = integrity.warnings || [];
    integBox.appendChild(h('div', { class: 'anom-status-row' },
      h('span', { class: 'chip ' + (integrity.checked ? (integrity.incomplete ? 'bad' : 'ok') : '') },
        integrity.checked ? (integrity.incomplete ? '标记: 数据可能不完整(含未知转入)' : '已核对未结算持仓与链上活动') : '离线模式未核对持仓'),
      h('span', { class: 'chip' }, '未结算持仓 ' + fmt.int(openPos.length) + ' 笔')));
    warns.forEach(function (w) { integBox.appendChild(h('p', { class: 'note ' + (integrity.incomplete ? 'loss' : '') }, '• ' + w)); });
    if (openPos.length) {
      integBox.appendChild(ui.table({
        columns: [
          { key: 'title', title: '未结算市场', align: 'left', cls: 'left', cell: function (p) { return p.title || ('#' + p.marketId); } },
          { key: 'outcome', title: '方向', cell: function (p) { return p.outcome || '–'; } },
          { key: 'shares', title: '持仓份额', cell: function (p) { return fmt.num(p.shares, 2); } },
          { key: 'val', title: '当前估值(U)', cell: function (p) { return p.valueUsd != null ? fmt.num(p.valueUsd, 2) : '–'; } }
        ],
        rows: openPos
      }));
    }
    stack.appendChild(ui.card('未结算仓位与数据完整性', '充值、提现、转账不计入交易利润；成本不明的转入仓位将单独标注', integBox));

    // 最近成交记录(附 BscScan 交易哈希链接)
    var fillsBody = fills.length
      ? ui.table({
          columns: [
            { key: 'time', title: '撮合时间', align: 'left', cls: 'nowrap', cell: function (f) { return fmt.dateTimeSeconds(f.executedAt, tzOffset()); } },
            { key: 'off', title: '距开盘', cell: function (f) { return f.offsetSecs != null ? (f.offsetSecs >= 0 ? '+' + f.offsetSecs + 's' : f.offsetSecs + 's') : '–'; } },
            { key: 'mkt', title: '市场', align: 'left', cls: 'left', cell: function (f) { return f.marketTitle || f.series || '–'; } },
            { key: 'side', title: '方向 / 角色', align: 'left', cell: function (f) { return (f.sideLabel || '') + ' (' + (f.role || '') + ')'; } },
            { key: 'px', title: '成交价', cell: function (f) { return centsText(f.price); } },
            { key: 'sh', title: '份额', cell: function (f) { return fmt.num(f.shares, 2); } },
            { key: 'usd', title: '金额(U)', cell: function (f) { return fmt.num(f.usd, 2); } },
            { key: 'tx', title: '交易哈希', align: 'left', cell: function (f) {
              if (!f.txHash || f.txHash.indexOf('0x') !== 0) return '–';
              return h('a', { class: 'link num', href: 'https://bscscan.com/tx/' + f.txHash, target: '_blank', rel: 'noopener noreferrer' }, shortTx(f.txHash) + ' ↗');
            } }
          ],
          rows: fills
        })
      : h('p', { class: 'note' }, '近 24 小时暂无缓存逐笔成交(离线模式或未开启上游 API 时仅基于已结算轮次统计)。');
    stack.appendChild(ui.card('最近逐笔成交明细', '撮合时间(executedAt)与链上交易哈希', fillsBody));

    // 历史报警快照
    if (alerts.length) {
      stack.appendChild(ui.card('该账户历史报警快照', '每次触发报警时自动冻结的核心指标快照，方便事后复盘', ui.table({
        columns: [
          { key: 'time', title: '触发时间', align: 'left', cls: 'nowrap', cell: function (a) { return fmt.dateTime(a.triggeredAt, tzOffset()); } },
          { key: 'level', title: '等级', align: 'left', cell: function (a) { return levelTag(a.level, ''); } },
          { key: 'pnl', title: '当时净利', cell: function (a) { return h('span', { class: 'num ' + ui.tone(a.windowPnl) }, usdMicro(a.windowPnl, true)); } },
          { key: 'roi', title: '当时 ROI', cell: function (a) { return signedPctOpt(a.roi, 2); } },
          { key: 'strat', title: '当时策略', align: 'left', cell: function (a) { return a.strategy || '–'; } },
          { key: 'rules', title: '触发规则', align: 'left', cls: 'left', cell: function (a) { return a.rules || '–'; } },
          { key: 'tg', title: '推送', cell: function (a) { return a.tgSent ? '已推 TG' : '已存档'; } }
        ],
        rows: alerts
      })));
    }
  }

  // ---------- 15 维自动策略分析卡片网格 ----------
  function drawAnalysis15(an, onchain) {
    function itemCard(num, title, body) {
      return h('div', { class: 'anom-dim' },
        h('div', { class: 'anom-dim-head' }, h('span', { class: 'anom-dim-num' }, String(num)), h('strong', null, title)),
        h('div', { class: 'anom-dim-body' }, body));
    }
    var ep = an.entryPhase || {};
    var od = an.offsetDistribution || {};
    var ex = an.execution || {};
    var sz = an.sizing || {};
    var ma = an.multiAssetSync || {};
    var hs = an.holdingStyle || {};
    var sm = an.scalingAndMartingale || {};
    var tc = an.timeConcentration || {};
    var pc = an.priceConcentration || [];
    var cr = an.concentrationRisk || {};
    var er = an.earlyReversal || {};
    var pre = an.preEntryMarket || {};
    var ut = an.untradedComparison || {};
    var aw = an.associatedWallets || {};

    // 2. 秒数分布条形图
    var buckets = od.buckets || [];
    var maxB = Math.max.apply(null, buckets.map(function (b) { return b.count || 0; }).concat([1]));
    var offsetBars = h('div', { class: 'anom-bars' }, buckets.map(function (b) {
      var pct = Math.round(((b.count || 0) / maxB) * 100);
      return h('div', { class: 'anom-bar-row' },
        h('span', { class: 'anom-bar-lbl' }, b.bucket),
        h('span', { class: 'anom-bar-track' }, h('span', { class: 'anom-bar-fill', style: { width: pct + '%' } })),
        h('span', { class: 'anom-bar-val num' }, fmt.int(b.count) + ' (' + fmt.num(b.usd || 0, 0) + 'U)'));
    }));

    // 9. 时段盈利 Top 小时
    var topHours = (tc.topHours || []).map(function (x) {
      return h('div', { class: 'anom-kv' }, h('span', null, PB.pad(x.hour) + ':00–' + PB.pad((x.hour + 1) % 24) + ':00 (' + x.rounds + '场)'),
        h('b', { class: 'num ' + ui.tone(x.pnl) }, usdMicro(x.pnl, true) + ' U'));
    });

    // 10. 价格区间盈利集中度
    var priceList = pc.map(function (p) {
      return h('div', { class: 'anom-kv' },
        h('span', null, p.band + ' · ' + fmt.int(p.rounds) + '场 · 胜率 ' + pctOpt(p.winRate, 0)),
        h('b', { class: 'num ' + ui.tone(p.pnl) }, usdMicro(p.pnl, true) + ' U'));
    });

    // 12. 低价反转按市场拆解
    var revMarkets = (er.byMarket || []).map(function (m) {
      return h('div', { class: 'anom-kv' }, h('span', null, m.label + ' (' + m.wins + '胜' + m.losses + '负)'),
        h('b', { class: 'num ' + ui.tone(m.pnl) }, usdMicro(m.pnl, true) + ' U'));
    });

    // 13. 买入前 5s/10s/30s/1m/5m/10m/15m 因果行情
    var preSamples = pre.samples || [];
    var preNode = h('div', null,
      h('p', { class: 'note' }, (pre.causalOnly ? '✓ 严格因果截断 · ' : '') + (pre.note || '')),
      preSamples.length ? h('div', { class: 'anom-mini-list' }, preSamples.slice(0, 5).map(function (s) {
        var ch = s.changesPct || {};
        var bits = ['5s', '10s', '30s', '1m', '5m', '10m', '15m'].filter(function (k) { return ch[k] != null; })
          .map(function (k) { return k + ':' + (ch[k] >= 0 ? '+' : '') + Number(ch[k]).toFixed(2) + '%'; });
        return h('div', { class: 'anom-kv' },
          h('span', null, (s.series || '') + ' ' + (s.side || '') + (s.price != null ? ' @' + centsText(s.price) : '')),
          h('span', { class: 'num muted' }, bits.join(' · ') || '无前序价差'));
      })) : h('p', { class: 'note' }, '暂无可用于因果对照的样本'));

    // 15. 关联钱包 + 链上资金流向(Etherscan V2) + 撮合 vs 确认延迟
    var cohorts = aw.cohorts || [];
    var funding = (onchain && onchain.fundingFlows) || [];
    var fundingStatus = (onchain && onchain.fundingStatus) || '';
    var fundingError = (onchain && onchain.fundingError) || '';
    var confirmSamples = (onchain && onchain.txConfirmSamples) || [];
    var fundingBox = null;
    if (fundingStatus === 'error') {
      fundingBox = h('p', { class: 'note loss', style: { 'margin-top': '6px' } },
        '链上外部资金查询失败: ' + (fundingError || '未知错误'));
    } else if (funding.length) {
      var showAllFunding = false;
      var fundRowsHost = h('div', { class: 'anom-mini-list' });
      var fundToggle = funding.length > 8
        ? h('button', { class: 'btn small ghost', type: 'button', style: { 'margin-top': '4px' } }, '展开全部 ' + fmt.int(funding.length) + ' 条')
        : null;
      function paintFunding() {
        PB.clear(fundRowsHost);
        var slice = showAllFunding ? funding : funding.slice(0, 8);
        slice.forEach(function (f) {
          var badge = f.isExchangeHot ? h('span', { class: 'tag', title: '主流交易所热钱包(不作为强关联证据)' }, f.exchangeName || 'CEX') : null;
          var tsText = f.timestamp ? fmt.dateTime(f.timestamp, tzOffset()) : '';
          fundRowsHost.appendChild(h('div', { class: 'anom-kv', title: (f.counterparty || '') + (tsText ? ' · ' + tsText : '') },
            h('span', { class: 'addr-row' },
              (f.direction === 'in' ? '转入 ← ' : '转出 → ') + fmt.short(f.counterparty || ''),
              badge,
              tsText ? h('small', { class: 'muted' }, tsText) : null),
            h('b', { class: 'num ' + (f.direction === 'in' ? 'gain' : 'loss') }, fmt.num(f.amountUsdt, 2) + ' U')));
        });
        if (fundToggle) fundToggle.textContent = showAllFunding ? '收起' : '展开全部 ' + fmt.int(funding.length) + ' 条';
      }
      if (fundToggle) fundToggle.addEventListener('click', function () { showAllFunding = !showAllFunding; paintFunding(); });
      paintFunding();
      fundingBox = h('div', { style: { 'margin-top': '6px' } },
        h('strong', { class: 'muted' }, '链上外部 USDT 充提 (' + fmt.int(funding.length) + ' 条 · 已过滤合约 ' + fmt.int((onchain && onchain.fundingFiltered) || 0) + ' 条)'),
        fundingStatus === 'partial'
          ? h('p', { class: 'note warn', style: { 'margin': '4px 0' } }, '部分分页中断（仅展示已拉回前段样本）：' + (fundingError || '请稍后重试'))
          : null,
        fundRowsHost,
        fundToggle);
    }
    var assocNode = h('div', null,
      cohorts.length
        ? h('div', { class: 'anom-mini-list' }, cohorts.slice(0, 5).map(function (c) {
            var sync1 = c.close15s != null ? c.close15s : 0;
            var syncL = c.closeLast15s != null ? c.closeLast15s : 0;
            var same = c.sameSide != null ? c.sameSide : 0;
            var ov = c.overlap != null ? c.overlap : 0;
            var tip = '重合 ' + ov + ' 轮 · 同向 ' + same + ' 轮 · 首笔 ≤15s 同步 ' + sync1 + ' 轮 · 末笔 ≤15s 同步 ' + syncL + ' 轮 · 双同步 ' + (c.closeBoth15s || 0) + ' 轮';
            return h('div', { class: 'anom-kv', title: tip },
              ui.address(c.address, { star: false, tag: false, anomaly: false }),
              h('span', { class: 'num muted' }, '同步 ' + fmt.int(sync1) + ' / 同向 ' + fmt.int(same) + ' / 重合 ' + fmt.int(ov)));
          }))
        : h('p', { class: 'note' }, '主市场(' + (aw.primarySeries || '–') + ')近 3 天未发现高频同向同步集群地址。'),
      fundingBox,
      confirmSamples.length
        ? h('div', { class: 'anom-mini-list', style: { 'margin-top': '6px' } },
            h('strong', { class: 'muted' }, '撮合时间 vs BSC 链上确认延迟'),
            confirmSamples.slice(0, 3).map(function (s) {
              return h('div', { class: 'anom-kv' }, h('span', { class: 'num' }, shortTx(s.txHash)), h('span', { class: 'num' }, '+' + fmt.int(s.lagSecs) + 's'));
            }))
        : null,
      h('p', { class: 'note', style: { 'margin-top': '4px' } }, (onchain && onchain.note) || '')
    );

    var grid = h('div', { class: 'anom-grid' },
      itemCard(1, '盘前买入 vs 盘中买入', h('div', null,
        h('div', { class: 'anom-big' }, ep.label || '–'),
        h('p', { class: 'note' }, '盘前占比 ' + pctOpt(ep.preShare, 1) + ' · 盘中占比 ' + pctOpt(ep.inRoundShare, 1)))),
      itemCard(2, '开盘前后成交秒数分布', h('div', null,
        offsetBars,
        h('p', { class: 'note' }, '统计来源: ' + (od.source === 'fills' ? '近 24h 逐笔成交' : '各轮首笔入场时间')))),
      itemCard(3, '主动吃单 vs 被动挂单', h('div', null,
        h('div', { class: 'anom-big' }, ex.label || '–'),
        h('p', { class: 'note' }, '金额吃单 ' + pctOpt(ex.takerUsdShare, 1) + ' / 挂单 ' + pctOpt(ex.makerUsdShare, 1) + ' · 笔数吃单 ' + pctOpt(ex.takerFillShare, 1)))),
      itemCard(4, '固定金额 vs 固定份额', h('div', null,
        h('div', { class: 'anom-big' }, sz.mode || '–'),
        h('p', { class: 'note' }, '典型下单 ' + (sz.typicalUsdLow != null ? fmt.num(sz.typicalUsdLow, 0) + '–' + fmt.num(sz.typicalUsdHigh, 0) + ' U' : '–') +
          ' · 均笔 ' + (sz.avgFillUsd != null ? fmt.num(sz.avgFillUsd, 0) + ' U' : '–') +
          (sz.cvUsd != null ? ' · 金额CV ' + sz.cvUsd.toFixed(2) + ' / 份额CV ' + (sz.cvShares != null ? sz.cvShares.toFixed(2) : '–') : '')))),
      itemCard(5, '多标的同开盘同向联动', h('div', null,
        h('div', { class: 'anom-big' }, fmt.int(ma.sameDirectionGroups || 0) + ' / ' + fmt.int(ma.multiAssetOpenGroups || 0) + ' 组同向'),
        h('p', { class: 'note' }, '同向占比 ' + pctOpt(ma.sameDirectionShare, 1) + ' · 同向组净利 ' + usdMicro(ma.sameDirectionPnl || 0, true) + ' U'))),
      itemCard(6, '单边持有到结算', h('div', null,
        h('div', { class: 'anom-big' }, fmt.int(hs.holdSingleRounds || 0) + ' 场 (' + pctOpt(hs.holdSingleShare, 1) + ')'),
        h('p', { class: 'note' }, '盘中提前卖出平仓 ' + fmt.int(hs.soldRounds || 0) + ' 场'))),
      itemCard(7, '双边对冲与低价锁利套利', h('div', null,
        h('div', { class: 'anom-big' }, '双边 ' + fmt.int(hs.bothSidesRounds || 0) + ' 场 · 锁利套利 ' + fmt.int(hs.pairLowArbRounds || 0) + ' 场'),
        h('p', { class: 'note' }, '双边锁利口径: 同时买涨买跌且双边均价和 < 97¢'))),
      itemCard(8, '连续加仓与亏损后翻倍(马丁)', h('div', null,
        h('div', { class: 'anom-big' }, '多笔加仓 ' + fmt.int(sm.multiFillScaleRounds || 0) + ' 场 · 马丁翻倍 ' + fmt.int(sm.martingaleDoublingHits || 0) + ' 次'),
        h('p', { class: 'note' }, '亏后下一场翻倍(≥1.7×)比例 ' + pctOpt(sm.martingaleRate, 1) + ' (样本 ' + fmt.int(sm.postLossNextRounds || 0) + ' 次)'))),
      itemCard(9, '特定时间段盈利集中度', h('div', null,
        h('p', { class: 'note' }, 'Top 3 小时占正盈利 ' + pctOpt(tc.top3HourShare, 1)),
        topHours.length ? h('div', { class: 'anom-mini-list' }, topHours) : h('p', { class: 'note' }, '暂无分时段数据'))),
      itemCard(10, '特定价格区间盈利集中度', h('div', { class: 'anom-mini-list' }, priceList.length ? priceList : [h('p', { class: 'note' }, '暂无买价分布')])),
      itemCard(11, '大额盈利场次依赖度', h('div', null,
        h('div', { class: 'anom-big' }, 'Top1 占 ' + pctOpt(cr.top1Share, 1) + ' · Top3 占 ' + pctOpt(cr.top3Share, 1)),
        h('p', { class: 'note ' + (cr.passesExTopOpen ? 'gain' : 'loss') },
          '剔除利润最高开盘组后净利 ' + usdMicro(cr.exTopOpenPnl || 0, true) + ' U (' + (cr.passesExTopOpen ? '通过分散校验' : '未通过分散校验') + ')'))),
      itemCard(12, '开盘 60s 内逆向低价买入', h('div', null,
        h('div', { class: 'anom-big' }, fmt.int(er.wins || 0) + ' 胜 ' + fmt.int(er.losses || 0) + ' 负 · 胜率 ' + pctOpt(er.winRate, 1)),
        h('p', { class: 'note' }, '累计净利 ' + usdMicro(er.pnl || 0, true) + ' U'),
        revMarkets.length ? h('div', { class: 'anom-mini-list' }, revMarkets) : null)),
      itemCard(13, '买入前 5s–15m 因果行情对比', preNode),
      itemCard(14, '同条件未买入场次对比', h('div', null,
        h('div', { class: 'anom-big' }, '跳过同类机会 ' + fmt.int(ut.sameConditionSkipped || 0) + ' 场'),
        h('p', { class: 'note' }, '跳过场次弱势方胜率 ' + pctOpt(ut.skippedUnderdogWinRate, 1) + ' vs 本账户低价反转胜率 ' + pctOpt(ut.walletReversalWinRate, 1)))),
      itemCard(15, '关联钱包与资金来源/去向', assocNode)
    );
    return ui.card('15 维自动策略分析', '基于近 24h(无数据则回退近 7 天)已结算轮次与逐笔成交 · 严格遵循因果约束', grid);
  }

  var anomSlot = null;
  PB.views.anomalies = {
    title: '异常监控',
    usesRange: false,
    ownsRefresh: true,
    repaint: function () {
      if (!anomSlot || !anomSlot.root || !anomSlot.root.isConnected) return false;
      var active = document.activeElement;
      if (active && (/^(INPUT|TEXTAREA|SELECT)$/.test(active.tagName) || active.isContentEditable)) return true;
      if (document.querySelector('.modal-back')) return true;
      var y = window.scrollY;
      if (anomSlot.loaded.mode === 'detail') drawDetail(anomSlot.root, anomSlot.loaded.data, anomSlot.ctx);
      else drawList(anomSlot.root, anomSlot.loaded.data, anomSlot.ctx);
      if (Math.abs(window.scrollY - y) > 2) window.scrollTo(0, y);
      return true;
    },
    load: function (ctx) {
      if (ctx.arg && PB.isAddress(ctx.arg)) {
        return PB.source.anomalyProfile(ctx.arg).then(function (profile) { return { mode: 'detail', data: profile }; });
      }
      return PB.source.anomalies(listParams()).then(function (list) { return { mode: 'list', data: list }; });
    },
    draw: function (root, loaded, ctx) {
      anomSlot = { root: root, loaded: loaded, ctx: ctx };
      if (loaded.mode === 'detail') drawDetail(root, loaded.data, ctx);
      else drawList(root, loaded.data, ctx);
    }
  };
})();
