// 钱包研究统一中心（疑似操控钱包发现中心 + 专项研究工具 + 效果复盘）:
// - 默认首页: 疑似操控发现队列 (#/research 或 #/research?tab=triage)
// - 研究工具: 钱包集群榜 / 我的亏损对手 / 聪明钱榜 / 异常盈利榜
// - 效果复盘: 报警后收益追踪与规则复核转化 (#/research?tab=postalert)
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var WATCH_LIMIT = 300;
  var state = {
    tab: 'triage',
    address: '',
    series: '',
    days: 14,
    end: '',
    onlyLoss: true,
    onlyHighTaker: false,
    sort: 'gainFromMe',
    dir: 'desc',
    selectedPeer: '',
    checked: {},
    // 阶段 B: 疑似操控钱包统一发现队列状态
    tr: {
      status: 'pending',
      signal: 'all',
      series: '',
      days: 7,
      end: '',
      fetchFunding: false,
      showAdv: false,
      selectedId: '',
      syncWatch: true
    },
    // 阶段 3A: 聪明钱 4 类分榜状态
    sm: {
      type: 'steady',
      scope: 'all',
      days: 14,
      end: '',
      minDays: 7,
      minWinDayPct: 70,
      requireExTop3: true,
      clearEdge: false,          // 只看超额胜率明显超出误差的(4 类共用, 换类别不变)
      minTakerPct: 80,
      minDirRounds: 50,
      maxPrice: 40,
      minRounds: 20,
      maxAgeHours: 72,
      minPnl: 0,
      minRoiPct: 25,
      sort: 'pnl',
      dir: 'desc',
      checked: {}
    },
    // 阶段 3B: 报警后收益追踪状态
    pa: {
      days: 14,
      level: '',
      rule: '',
      sort: 'triggeredAt',
      dir: 'desc',
      showAllRules: false
    },
    // 阶段 4: 批量钱包集群发现状态(默认智能扩展含亏损配合号)
    clu: {
      seed: 'auto',
      series: '',
      days: 14,
      end: '',
      fetchFunding: false,
      customText: '',
      customAddresses: []
    }
  };

  function tzOffset() { return (PB.meta && PB.meta.utcOffset) || 0; }
  function shortAddr(a) { return a && a.length > 12 ? a.slice(0, 6) + '…' + a.slice(-4) : (a || ''); }
  function pctStr(v, d) { return (v == null || !isFinite(v)) ? '–' : fmt.pct(v, d == null ? 1 : d); }
  function centsStr(p) { return (p == null || !isFinite(p)) ? '–' : (p * 100).toFixed(1) + '¢'; }
  function signedCents(v) {
    if (v == null || !isFinite(v)) return '–';
    return (v > 0 ? '+' : '') + v.toFixed(2) + '¢';
  }
  function ageLabel(hVal) {
    if (hVal == null || !isFinite(hVal)) return '未知';
    if (hVal < 72) return hVal.toFixed(1) + 'h';
    return Math.round(hVal / 24) + '天';
  }
  function offsetLabel(sec) {
    if (sec == null || !isFinite(sec)) return '–';
    var n = Math.round(sec);
    if (n < 0) return '盘前 ' + Math.abs(n) + 's';
    if (n === 0) return '开盘 0s';
    return '盘中 +' + n + 's';
  }
  function relativeTimeLabel(tsSec, refSec) {
    if (!tsSec || !isFinite(tsSec) || tsSec <= 0) return '–';
    var base = (refSec && isFinite(refSec) && refSec > 0) ? refSec : Math.floor(Date.now() / 1000);
    var diff = base - tsSec;
    if (diff < 0) return fmt.dateTime(tsSec, tzOffset());
    if (diff < 90) return '刚刚';
    if (diff < 3600) return Math.round(diff / 60) + '分钟前';
    if (diff < 86400) return Math.round(diff / 3600) + '小时前';
    if (diff < 172800) return '昨天';
    if (diff < 7 * 86400) return Math.floor(diff / 86400) + '天前';
    return fmt.dateTime(tsSec, tzOffset());
  }
  function priorityBadge(priority, label) {
    if (priority === 'high') return h('span', { class: 'res-prio-pill is-high' }, '🔴 ' + (label || '重点复核'));
    if (priority === 'needs_data') return h('span', { class: 'res-prio-pill is-needs-data' }, '🟠 ' + (label || '待补数据'));
    return h('span', { class: 'res-prio-pill is-low' }, '🔵 ' + (label || '低优先'));
  }
  function roleBadge(m, isPureFunding) {
    if (!m) return null;
    if (isPureFunding || m.role === 'link_only' || m.linkType === 'link_only') {
      return h('span', { class: 'res-role-pill is-link', title: '仅通过链上资金往来关联，未发现异常交易行为重合' }, '资金关联成员');
    }
    if (m.role === 'peripheral') {
      var hopTxt = m.linkType === 'indirect' ? '外围·间接' + (m.hopsFromCore || 2) + '跳' : '外围·直连';
      return h('span', { class: 'res-role-pill is-periph', title: '仅通过资金或弱关联接入集群，并非核心异常行为方' }, hopTxt);
    }
    return h('span', { class: 'res-role-pill is-core', title: '直接参与核心异常交易行为的成员' }, m.roleLabel || '核心成员');
  }

  // 共享分层子导航: 主入口「疑似操控发现」| 研究工具（集群/对手/聪明钱/异常盈利）| 效果复盘 | 高级设置
  PB.researchTabs = function (activeKey) {
    var primary = { key: 'triage', label: '疑似操控发现', desc: '按异常交易行为与复核优先级排序的统一可疑清单（仅看板存档，不发 TG 私信）', href: '/research?tab=triage' };
    var tools = [
      { key: 'clusters', label: '钱包集群榜', desc: '≤50 钱包行为同步 + 对敲/单向利益转移 + 链上资金聚类', href: '/research?tab=clusters' },
      { key: 'predators', label: '我的亏损对手', desc: '反查持续吃我挂单的毒流、档位与盘口三段骤降', href: '/research?tab=predators' },
      { key: 'smartmoney', label: '聪明钱榜', desc: '稳定盈利 / 方向预测 / 低价反转 / 新号爆发 4 类筛选', href: '/research?tab=smartmoney' },
      { key: 'anomalies', label: '异常盈利榜', desc: '全站 10 窗口异动与 6 条特殊策略（仅看板存档）', href: '/anomalies' }
    ];
    var review = { key: 'postalert', label: '效果复盘', desc: '检验报警后 +1h / +6h / +24h / +7d 延续收益与规则复核转化', href: '/research?tab=postalert' };
    var activeDesc = '';
    var activeNode = null;

    function makeTab(t, extraCls) {
      var active = t.key === activeKey;
      if (active) activeDesc = t.desc;
      var node = PB.link(t.href, {
        class: 'res-tab' + (extraCls ? ' ' + extraCls : '') + (active ? ' active' : ''),
        'data-mod': t.key,
        role: 'tab',
        'aria-selected': active ? 'true' : 'false',
        title: t.desc
      }, h('span', { class: 'res-tab-dot is-' + t.key, 'aria-hidden': 'true' }), t.label);
      if (active) activeNode = node;
      return node;
    }

    var nav = h('div', { class: 'res-tabs-list', role: 'tablist', 'aria-label': '钱包研究模块' },
      makeTab(primary, 'is-primary-tab'),
      h('span', { class: 'res-tabs-sep', 'aria-hidden': 'true' }),
      h('span', { class: 'res-tabs-group-lbl' }, '研究工具'),
      tools.map(function (t) { return makeTab(t, ''); }),
      h('span', { class: 'res-tabs-sep', 'aria-hidden': 'true' }),
      makeTab(review, '')
    );

    // 异常盈利榜页面下方已有醒目的「报警阈值配置…」按钮，避免同一屏出现两个重复入口
    var showAdvBtn = activeKey !== 'anomalies' && (!PB.meta || !PB.meta.snapshot) && !!PB.openAnomalySettingsModal;
    var rightOps = h('div', { class: 'res-tabs-right' },
      activeDesc ? h('span', { class: 'res-tabs-desc muted small' }, activeDesc) : null,
      showAdvBtn
        ? h('button', {
            type: 'button',
            class: 'btn small ghost res-adv-cfg-btn',
            'aria-label': '高级设置',
            title: '打开全站异常与阈值高级设置（所有异常均仅看板存档，不发 TG 私信）',
            onclick: function () { PB.openAnomalySettingsModal(); }
          }, '⚙', h('span', { class: 'res-adv-cfg-lbl' }, ' 高级设置'))
        : null
    );

    var bar = h('div', { class: 'res-tabs', 'data-active': activeKey }, nav, rightOps);
    // 手机窄屏横向滚动子导航时，自动把当前激活 Tab 滚入可视区居中（仅水平滚动 nav，不跳动页面纵向位置）
    if (activeNode && typeof window.requestAnimationFrame === 'function') {
      window.requestAnimationFrame(function () {
        if (!nav.isConnected || nav.scrollWidth <= nav.clientWidth + 2) return;
        var targetLeft = activeNode.offsetLeft - Math.max(0, (nav.clientWidth - activeNode.offsetWidth) / 2);
        nav.scrollLeft = Math.max(0, Math.min(nav.scrollWidth - nav.clientWidth, Math.round(targetLeft)));
      });
    }
    return bar;
  };

  var knownNameMap = {};
  function seedKnownNames(list) {
    if (!Array.isArray(list)) return;
    list.forEach(function (item) {
      if (!item || !item.address || !PB.isAddress(item.address)) return;
      var low = item.address.toLowerCase();
      var nm = item.name || item.aName || '';
      if (nm) {
        knownNameMap[low] = nm;
        if (PB.names && !PB.names.has(low)) PB.names.set(low, nm);
      }
    });
  }

  function displayName(row) {
    return row.remark || PB.remarkOf(row.address) || row.name || PB.nameOf(row.address) || shortAddr(row.address);
  }

  function marketLink(series, path, attrs) {
    var children = Array.prototype.slice.call(arguments, 3);
    var node;
    if (series && PB.meta && PB.meta.series && series !== PB.meta.series) {
      var merged = Object.assign({ href: '?market=' + encodeURIComponent(series) + '#' + path }, attrs || {});
      node = h.apply(null, ['a', merged].concat(children));
    } else {
      node = PB.link.apply(null, [path, attrs || {}].concat(children));
    }
    if (ui.bindAddressCard && attrs && attrs.class && String(attrs.class).indexOf('res-peer-name') >= 0 && String(path).indexOf('/address/') === 0) {
      var addr = String(path).slice(9).split(/[?#]/)[0];
      if (PB.isAddress && PB.isAddress(addr)) ui.bindAddressCard(node, addr);
    }
    return node;
  }

  function goMarket(series, path) {
    if (series && PB.meta && PB.meta.series && series !== PB.meta.series) {
      window.location.href = '?market=' + encodeURIComponent(series) + '#' + path;
      return;
    }
    PB.go(path);
  }

  function resolveInputAddress(raw) {
    var text = String(raw || '').trim();
    if (!text) return '';
    if (PB.isAddress(text)) return text;
    var lower = text.toLowerCase();
    var found = '';
    if (PB.remarks && PB.remarks.each) {
      PB.remarks.each(function (name, key) {
        if (!found && String(name || '').toLowerCase() === lower) found = key;
      });
    }
    if (found) return found;
    if (PB.names && PB.names.forEach) {
      PB.names.forEach(function (name, key) {
        if (!found && name && String(name).toLowerCase() === lower) found = key;
      });
    }
    if (found) return found;
    var items = (PB.watch && PB.watch.items) || [];
    for (var i = 0; i < items.length; i++) {
      var it = items[i] || {};
      if (String(it.label || '').toLowerCase() === lower || String(PB.nameOf(it.address) || '').toLowerCase() === lower) {
        return it.address;
      }
    }
    var knownKeys = Object.keys(knownNameMap);
    for (var j = 0; j < knownKeys.length; j++) {
      if (String(knownNameMap[knownKeys[j]] || '').toLowerCase() === lower) return knownKeys[j];
    }
    return '';
  }

  function exportPredatorsCsv(data, rows) {
    var headers = [
      '序号', '对手地址', '名称/备注', '风险评分', '从我赚走(U)', '相遇轮数', '对手胜/负',
      '吃我挂单额(U)', '我吃对方额(U)', '对方吃我挂单占比', '开盘前占比', '首笔中位秒',
      '46-49¢档占比', '成交均价', '吃单后+3s漂移(¢)', '吃单后+5s漂移(¢)', '吃单后+10s漂移(¢)',
      '盘口深度骤降次数', '对手区间总盈亏(U)', '从我赚占其总盈利', '关联号数量', '特征标记'
    ];
    var notes = [
      ['报表', '钱包研究 - 我的亏损对手反查'],
      ['我的地址', (data.address || '') + (data.addressName ? ' (' + data.addressName + ')' : '')],
      ['范围', (data.marketLabel || data.series || '') + ' | ' + (data.start || '') + ' ~ ' + (data.end || '') + ' (' + (data.days || 0) + '天)'],
      ['覆盖', '对手方缓存 ' + ((data.coverage && data.coverage.cachedRounds) || 0) + '/' + ((data.coverage && data.coverage.totalRounds) || 0) + ' 轮 | 录制盘口 ' + ((data.book && data.book.matchedRounds) || 0) + ' 轮']
    ];
    var body = rows.map(function (r, idx) {
      var mk = r.markout || {};
      var t = r.timing || {};
      return [
        idx + 1,
        r.address,
        displayName(r),
        r.riskScore || 0,
        (r.gainFromMe / 1e6).toFixed(2),
        r.meetings,
        (r.peerWonRounds || 0) + '/' + (r.peerLostRounds || 0),
        (r.myMakerUsd / 1e6).toFixed(2),
        (r.myTakerUsd / 1e6).toFixed(2),
        (r.peerTakerShare * 100).toFixed(1) + '%',
        ((t.preOpenShare || 0) * 100).toFixed(1) + '%',
        t.medianOffsetSec != null ? Math.round(t.medianOffsetSec) : '',
        ((r.band46_49Share || 0) * 100).toFixed(1) + '%',
        r.avgMyPrice != null ? (r.avgMyPrice * 100).toFixed(1) + '¢' : '',
        mk.drift3s != null ? mk.drift3s.toFixed(2) : '',
        mk.drift5s != null ? mk.drift5s.toFixed(2) : '',
        mk.drift10s != null ? mk.drift10s.toFixed(2) : '',
        mk.depthDropEvents || 0,
        r.peerTotalPnl != null ? (r.peerTotalPnl / 1e6).toFixed(2) : '',
        r.shareOfPeerPnl != null ? (r.shareOfPeerPnl * 100).toFixed(1) + '%' : '',
        r.associatedCount || 0,
        (r.flags || []).join(' / ')
      ];
    });
    var fname = 'predators-' + shortAddr(data.address).replace('…', '') + '-' + (data.end || PB.today()) + '-' + (data.days || 14) + 'd.csv';
    PB.csv(fname, headers, body, notes);
    PB.toast('已导出亏损对手 CSV（' + rows.length + ' 条）');
  }

  // 截止日期: 在这一页里自己选过的就一直用它; 没选过的每次都跟着看板现在的日期走(以前第一次进来时定下就不变了:
  // 页面开过零点、或者第一次进来时排行榜停在以前某一天, 之后一直查那一天)
  function autoEnd(holder, ctx) {
    if (!holder.endPicked) holder.end = (ctx && ctx.end) || PB.today();
  }

  function batchWatchSelected(addresses, noteText, itemLabel, onDone) {
    if (!addresses.length) return Promise.resolve(false);
    var noun = itemLabel || '钱包';
    if (!PB.watch || PB.watch.pending) { PB.toast('正在读取观察列表，请稍候再试', 'bad'); return Promise.resolve(false); }
    if (PB.watch.failed) { PB.toast('观察列表未读出，为避免覆盖已有数据暂不能导入', 'bad'); return Promise.resolve(false); }
    var newCount = addresses.filter(function (a) { return !PB.watch.has(a); }).length;
    if (PB.watch.items.length + newCount > WATCH_LIMIT) {
      var left = Math.max(0, WATCH_LIMIT - PB.watch.items.length);
      PB.toast('超出观察列表 300 个上限，当前最多还能新增 ' + left + ' 个', 'bad');
      return Promise.resolve(false);
    }
    var entries = addresses.map(function (addr) {
      return { address: addr, note: noteText || '钱包研究', keepNote: true };
    });
    var res = PB.watch.merge(entries);
    if (!res) return Promise.resolve(false);
    return res.saved.then(function (ok) {
      if (!ok && (res.added || res.updated)) return false;
      PB.toast(res.added ? '已将 ' + res.added + ' 个新' + noun + '加入观察列表' : '所选' + noun + '均已在观察列表中');
      if (onDone) onDone();
      return true;
    }, function (err) {
      PB.toast('加入观察列表失败: ' + ((err && err.message) || String(err)), 'bad');
      return false;
    });
  }

  function riskBadge(score) {
    var s = score || 0;
    if (s >= 60) return h('span', { class: 'anom-pill lvl-3' }, '高危 ' + s);
    if (s >= 35) return h('span', { class: 'anom-pill lvl-2' }, '关注 ' + s);
    if (s >= 15) return h('span', { class: 'anom-pill lvl-1' }, '轻度 ' + s);
    return h('span', { class: 'anom-pill lvl-none' }, String(s));
  }

  function renderTimingBar(t) {
    t = t || {};
    var buckets = [
      { label: '≤-300s', val: t.pre300 || 0, pre: true },
      { label: '-300~-120s', val: t.pre120 || 0, pre: true },
      { label: '-120~-60s', val: t.pre60 || 0, pre: true },
      { label: '-60~-20s', val: t.pre20 || 0, pre: true },
      { label: '-20~0s', val: t.pre0 || 0, pre: true },
      { label: '开盘后', val: t.inRound || 0, pre: false }
    ];
    var total = buckets.reduce(function (acc, b) { return acc + b.val; }, 0) || 1;
    var wrap = h('div', { class: 'res-timing-grid' });
    buckets.forEach(function (b) {
      var pct = Math.round((b.val / total) * 100);
      wrap.appendChild(h('div', { class: 'res-timing-cell' + (b.pre && b.val > 0 ? ' is-pre' : '') },
        h('div', { class: 'res-timing-lbl' }, b.label),
        h('div', { class: 'res-timing-bar' }, h('div', { class: 'res-timing-fill', style: { width: pct + '%' } })),
        h('div', { class: 'res-timing-val num' }, b.val + ' 轮 (' + pct + '%)')
      ));
    });
    return wrap;
  }

  function renderDetailPanel(data, row, onClose) {
    var mk = row.markout || null;
    var assoc = row.associatedPeers || [];
    var meetings = row.recentMeetings || [];

    var head = h('div', { class: 'res-detail-head' },
      h('div', { class: 'res-detail-title' },
        h('strong', null, displayName(row)),
        h('span', { class: 'mono muted' }, row.address),
        riskBadge(row.riskScore),
        (row.flags || []).map(function (fl) { return h('span', { class: 'res-flag-chip' }, fl); })
      ),
      h('div', { class: 'res-detail-ops' },
        marketLink(data.series, '/versus?mode=pair&a=' + encodeURIComponent(data.address) + '&b=' + encodeURIComponent(row.address) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
          { class: 'btn small' }, '与我深度对比'),
        marketLink(data.series, '/address/' + row.address, { class: 'btn small' }, '地址画像'),
        PB.link('/anomalies/' + row.address, { class: 'btn small' }, '15维诊断'),
        h('button', { class: 'btn small ghost', type: 'button', onclick: onClose }, '收起')
      )
    );

    var timingSec = h('div', { class: 'res-detail-sec' },
      h('h3', null, '吃单时间分布（首笔距开盘秒 · 中位 ' + offsetLabel(row.timing && row.timing.medianOffsetSec) + '）'),
      renderTimingBar(row.timing)
    );

    var bookSec = h('div', { class: 'res-detail-sec' },
      h('h3', null, '吃单后行情漂移（Markout）与盘口三段深度骤降分析'),
      mk && (mk.samples > 0 || mk.depthDropEvents > 0 || mk.bookCoveredRounds > 0)
        ? h('div', null,
            h('div', { class: 'res-mk-strip' },
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+1s 均漂移'), h('strong', { class: 'num ' + ((mk.drift1s || 0) > 0.25 ? 'loss' : '') }, signedCents(mk.drift1s))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+3s 均漂移 / 同向率'), h('strong', { class: 'num ' + ((mk.drift3s || 0) > 0.5 ? 'loss' : '') }, signedCents(mk.drift3s) + ' · ' + pctStr(mk.fav3sRate, 0))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+5s 均漂移 / 同向率'), h('strong', { class: 'num ' + ((mk.drift5s || 0) > 0.8 ? 'loss' : '') }, signedCents(mk.drift5s) + ' · ' + pctStr(mk.fav5sRate, 0))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+10s 均漂移 / 同向率'), h('strong', { class: 'num ' + ((mk.drift10s || 0) > 1.0 ? 'loss' : '') }, signedCents(mk.drift10s) + ' · ' + pctStr(mk.fav10sRate, 0))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '吃单前 ≤t0 骤降 / 覆盖'), h('strong', { class: 'num ' + ((mk.preDropEvents || mk.depthDropEvents || 0) > 0 ? 'loss' : '') },
                (mk.preDropEvents != null ? mk.preDropEvents : (mk.depthDropEvents || 0)) + '/' + (mk.bookCoveredRounds || mk.samples || 0) + ' 轮'
                + (mk.bookCoverageRate != null ? ' (' + pctStr(mk.bookCoverageRate, 0) + ')' : '')))
            ),
            (mk.baselineSamples > 0 || mk.duringDropEvents > 0)
              ? h('div', { class: 'muted small res-book-baseline num' },
                  '同轮普通钱包自然基线：' + pctStr(mk.baselinePreDropRate || 0, 1) + '（' + (mk.baselineSamples || 0) + ' 样本）'
                  + (mk.liftRatio != null ? ' · 相对基线 ' + mk.liftRatio.toFixed(1) + '×' : '')
                  + (mk.duringDropEvents > 0 ? ' · 成交瞬间(0~800ms)消耗 ' + mk.duringDropEvents + ' 次（已单独剔除，不计入吃单前骤降）' : '')
                )
              : null,
            mk.depthDropSamples && mk.depthDropSamples.length
              ? h('div', { class: 'res-drop-list' },
                  h('div', { class: 'muted small' }, '吃单前 5s 严格 ≤t0 深度骤降样本（前 5 档挂单量骤降 ≥40% 且 ≥500 份；快照无法直接识别挂单主人，仅供参考）：'),
                  mk.depthDropSamples.map(function (ev) {
                    return h('div', { class: 'res-drop-row num' },
                      marketLink(data.series, '/round/' + ev.start, { class: 'mono' }, fmt.dateTime(ev.start, tzOffset())),
                      ' · ' + offsetLabel(ev.offsetSec) + ' · ' + ev.side + ' ' + ev.beforeShares + ' → ' + ev.afterShares + ' 份 (-' + ev.dropPct + '%) ',
                      marketLink(data.series, '/strategy/' + ev.start + '?at=' + Math.round(ev.offsetSec || 0), { class: 'link small' }, '回放该秒盘口 →')
                    );
                  })
                )
              : null
          )
        : h('p', { class: 'muted small' }, data.book && data.book.available
            ? '该对手相遇轮次暂无命中的录制订单簿帧，或本轮无明确净方向。'
            : '当前市场尚未开启订单簿录制（启动时启用 --record 后即可自动核算吃单后 +1/+3/+5/+10s 漂移与三段深度骤降）。')
    );

    var assocSec = h('div', { class: 'res-detail-sec' },
      h('h3', null, '疑似关联同伴（' + (row.associatedCount || 0) + ' 个）'),
      assoc.length
        ? h('div', { class: 'res-assoc-list' }, assoc.map(function (peer) {
            return h('div', { class: 'res-assoc-chip' },
              marketLink(data.series, '/versus?mode=pair&a=' + encodeURIComponent(row.address) + '&b=' + encodeURIComponent(peer.address) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
                { title: '打开这两个对手的双钱包集群深度对比' },
                (peer.name || shortAddr(peer.address)) + ' · ' + peer.kind + ' ' + peer.count + ' 轮'
              )
            );
          }))
        : h('p', { class: 'muted small' }, '在当前对手集合中未发现显著同步或相邻轮换的同伴钱包。')
    );

    var roundCols = [
      { key: 'start', title: '轮次时间', align: 'left', cell: function (m) { return marketLink(data.series, '/round/' + m.start, { class: 'mono' }, fmt.dateTime(m.start, tzOffset())); } },
      { key: 'gainFromMe', title: '从我赚走', align: 'right', cell: function (m) { return h('span', { class: 'num ' + (m.gainFromMe > 0 ? 'loss' : m.gainFromMe < 0 ? 'gain' : '') }, fmt.signed(m.gainFromMe)); } },
      { key: 'myMakerUsd', title: '吃我挂单额', align: 'right', cell: function (m) { return h('span', { class: 'num' }, fmt.usd(m.myMakerUsd, 0)); } },
      { key: 'myTakerUsd', title: '我吃对方额', align: 'right', cell: function (m) { return h('span', { class: 'num muted' }, fmt.usd(m.myTakerUsd, 0)); } },
      { key: 'myPrice', title: '均价', align: 'right', cell: function (m) { return h('span', { class: 'num' }, centsStr(m.myPrice)); } },
      { key: 'tFirst', title: '首笔距开盘', align: 'right', cell: function (m) { return h('span', { class: 'num' }, offsetLabel(m.tFirst)); } },
      { key: 'fills', title: '笔数', align: 'right', cell: function (m) { return h('span', { class: 'num' }, String(m.fills)); } },
      { key: 'win', title: '结算', align: 'right', cell: function (m) { return h('span', { class: 'num muted' }, m.win === 0 ? 'Up' : m.win === 1 ? 'Down' : m.win === 2 ? '平局' : '–'); } }
    ];
    var roundsSec = h('div', { class: 'res-detail-sec' },
      h('h3', null, '最痛相遇轮次明细（按对手盈利排序，最多 30 轮）'),
      meetings.length ? ui.table({ columns: roundCols, rows: meetings }) : h('p', { class: 'muted small' }, '暂无逐轮明细')
    );

    return h('div', { class: 'card res-detail-card' }, head, timingSec, bookSec, assocSec, roundsSec);
  }

  function drawPredators(root, initial, ctx) {
    PB.clear(root);
    root.appendChild(PB.researchTabs('predators'));

    var markets = (PB.meta && PB.meta.markets) || [{ series: PB.meta.series, label: PB.meta.label || PB.meta.series }];
    var configData = (initial && initial.config) || { myAddresses: [], defaultSeries: null, defaultDays: 14, persisted: false };
    var lastData = (initial && initial.data) || null;
    if (ctx && ctx.params && ctx.params.series) state.series = ctx.params.series;
    if (!state.series) state.series = (lastData && lastData.series) || configData.defaultSeries || PB.meta.series || (markets[0] && markets[0].series) || '';
    autoEnd(state, ctx);
    if (ctx && ctx.params && ctx.params.address && PB.isAddress(ctx.params.address)) state.address = ctx.params.address;
    if (!state.address && lastData && lastData.address) state.address = lastData.address;
    if (!state.address && configData.myAddresses && configData.myAddresses.length) state.address = configData.myAddresses[0];

    var ctrlSlot = h('div', { class: 'card res-ctrl-card' });
    var bodySlot = h('div', { class: 'res-body' });
    root.appendChild(ctrlSlot);
    root.appendChild(bodySlot);
    var reqSeq = 0;

    function knownAddressChoices() {
      var list = [], seen = {};
      var add = function (addr, label) {
        if (!addr || !PB.isAddress(addr)) return;
        var low = addr.toLowerCase();
        if (seen[low]) return;
        seen[low] = true;
        list.push({ address: addr, label: label || shortAddr(addr) });
      };
      (configData.myAddresses || []).forEach(function (a) { add(a, (PB.remarkOf(a) || PB.nameOf(a) || shortAddr(a))); });
      if (PB.remarks && PB.remarks.each) {
        PB.remarks.each(function (name, key) { add(key, name + ' (' + shortAddr(key) + ')'); });
      }
      ((PB.watch && PB.watch.items) || []).forEach(function (it) {
        if (it && it.address) add(it.address, (it.label || PB.nameOf(it.address) || shortAddr(it.address)) + ' (' + shortAddr(it.address) + ')');
      });
      return list;
    }

    function saveMyAddresses(nextList, selectAddr, successMsg) {
      return PB.source.saveResearchConfig({
        myAddresses: nextList,
        defaultSeries: state.series || null,
        defaultDays: state.days
      }).then(function (saved) {
        configData = saved;
        if (selectAddr) state.address = selectAddr;
        else if (!state.address && saved.myAddresses && saved.myAddresses.length) state.address = saved.myAddresses[0];
        if (successMsg) {
          PB.toast(saved && saved.persisted === false ? successMsg.replace('持久化保存', '当前会话生效') : successMsg);
        }
        drawControls();
        loadData(false);
      }, function (err) {
        PB.toast('保存我的地址失败: ' + ((err && err.message) || String(err)), 'bad');
      });
    }

    function drawControls() {
      PB.clear(ctrlSlot);
      var savedChips = h('div', { class: 'res-my-chips' }, h('span', { class: 'muted small' }, '我的地址：'));
      if (configData.myAddresses && configData.myAddresses.length) {
        configData.myAddresses.forEach(function (addr) {
          var active = state.address && state.address.toLowerCase() === addr.toLowerCase();
          var lbl = PB.remarkOf(addr) || PB.nameOf(addr) || shortAddr(addr);
          savedChips.appendChild(h('span', { class: 'res-my-chip' + (active ? ' active' : '') },
            h('button', {
              type: 'button',
              class: 'res-my-pick',
              title: addr,
              onclick: function () { state.address = addr; state.selectedPeer = ''; drawControls(); loadData(false); }
            }, lbl),
            h('button', {
              type: 'button',
              class: 'res-my-del',
              title: '移除此地址',
              'aria-label': '移除 ' + lbl,
              onclick: function () {
                var rest = (configData.myAddresses || []).filter(function (x) { return x.toLowerCase() !== addr.toLowerCase(); });
                if (state.address.toLowerCase() === addr.toLowerCase()) state.address = rest[0] || '';
                saveMyAddresses(rest, state.address, null);
              }
            }, '×')
          ));
        });
      } else {
        savedChips.appendChild(h('span', { class: 'muted small' }, '尚未保存常用地址（支持持久化，重新部署不丢失）'));
      }

      var addrInput = h('input', {
        type: 'text',
        class: 'res-addr-input',
        placeholder: '输入我的钱包地址或备注名/昵称（如 xiaoxiaoda）',
        value: state.address || ''
      });
      var quickSel = h('select', { class: 'res-quick-sel', 'aria-label': '从已备注或观察列表快选' },
        h('option', { value: '' }, '从备注/观察快选…')
      );
      knownAddressChoices().slice(0, 60).forEach(function (c) {
        quickSel.appendChild(h('option', { value: c.address }, c.label));
      });
      quickSel.addEventListener('change', function () {
        if (!quickSel.value) return;
        addrInput.value = quickSel.value;
        state.address = quickSel.value;
        quickSel.value = '';
        var list = (configData.myAddresses || []).slice();
        if (!list.some(function (x) { return x.toLowerCase() === state.address.toLowerCase(); })) {
          list.unshift(state.address);
          saveMyAddresses(list, state.address, '已设为我的地址并持久化保存');
        } else {
          drawControls();
          loadData(false);
        }
      });

      var applyAddr = function (persist) {
        var resolved = resolveInputAddress(addrInput.value);
        if (!resolved) {
          PB.toast('请输入完整的 0x 钱包地址，或已存在的备注名/昵称', 'bad');
          return;
        }
        state.address = resolved;
        state.selectedPeer = '';
        if (persist) {
          var list = (configData.myAddresses || []).slice();
          if (!list.some(function (x) { return x.toLowerCase() === resolved.toLowerCase(); })) list.unshift(resolved);
          saveMyAddresses(list, resolved, '已设为我的地址并持久化保存');
        } else {
          drawControls();
          loadData(false);
        }
      };
      addrInput.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') applyAddr(true); });

      var addrRow = h('div', { class: 'res-ctrl-row' },
        addrInput,
        h('button', { type: 'button', class: 'btn primary small', onclick: function () { applyAddr(true); } }, '保存并反查'),
        quickSel
      );

      var marketSel = h('select', { 'aria-label': '选择市场' });
      markets.forEach(function (m) {
        marketSel.appendChild(h('option', { value: m.series, selected: m.series === state.series ? true : null }, m.label || m.series));
      });
      marketSel.addEventListener('change', function () { state.series = marketSel.value; state.selectedPeer = ''; loadData(false); });

      var endInput = h('input', { type: 'date', value: state.end, 'aria-label': '截止日期' });
      endInput.addEventListener('change', function () {
        if (endInput.value) { state.end = endInput.value; state.endPicked = true; loadData(false); }
      });

      var dayBtns = h('span', { class: 'res-day-pills' });
      [3, 7, 14, 30].forEach(function (d) {
        dayBtns.appendChild(h('button', {
          type: 'button',
          class: 'btn small ' + (state.days === d ? 'primary' : 'ghost'),
          onclick: function () { state.days = d; drawControls(); loadData(false); }
        }, d + '天'));
      });

      var lossCb = h('input', { type: 'checkbox', checked: state.onlyLoss ? true : null });
      lossCb.addEventListener('change', function () { state.onlyLoss = lossCb.checked; if (lastData) drawResult(lastData); });

      var takerCb = h('input', { type: 'checkbox', checked: state.onlyHighTaker ? true : null });
      takerCb.addEventListener('change', function () { state.onlyHighTaker = takerCb.checked; if (lastData) drawResult(lastData); });

      var filterRow = h('div', { class: 'res-ctrl-row res-ctrl-wrap' },
        h('label', { class: 'res-inline-lbl' }, '市场', marketSel),
        h('label', { class: 'res-inline-lbl' }, '截止', endInput),
        dayBtns,
        h('label', { class: 'res-check-lbl' }, lossCb, '仅看从我赚走 > 0'),
        h('label', { class: 'res-check-lbl' }, takerCb, '仅看吃我挂单 ≥ 80%'),
        h('button', { type: 'button', class: 'btn small', onclick: function () { loadData(false); } }, '刷新')
      );

      ctrlSlot.appendChild(savedChips);
      ctrlSlot.appendChild(addrRow);
      ctrlSlot.appendChild(filterRow);
    }

    function filteredRows(data) {
      var rows = (data.rows || []).filter(function (r) {
        if (state.onlyLoss && !(r.gainFromMe > 0)) return false;
        if (state.onlyHighTaker && !(r.peerTakerShare >= 0.80)) return false;
        return true;
      });
      var key = state.sort, mul = state.dir === 'asc' ? 1 : -1;
      rows.sort(function (a, b) {
        var val = function (r) {
          if (key === 'preOpenShare') return (r.timing && r.timing.preOpenShare) || 0;
          // 这一列显示的是 +3 秒 / +10 秒, 按 +3 秒排(以前按表里没显示的 +5 秒排, 看着像没排好)
          if (key === 'drift5s') return (r.markout && r.markout.drift3s != null) ? r.markout.drift3s : -999;
          if (key === 'depthDropEvents') return (r.markout && r.markout.depthDropEvents) || 0;
          if (key === 'shareOfPeerPnl') return r.shareOfPeerPnl != null ? r.shareOfPeerPnl : -1;
          return r[key] != null ? r[key] : -1e18;
        };
        var d = (val(a) - val(b)) * mul;
        return d !== 0 ? d : (b.gainFromMe - a.gainFromMe);
      });
      return rows;
    }

    function drawResult(data, scrollToDetail) {
      PB.clear(bodySlot);
      if (data && data.rows) seedKnownNames(data.rows);
      if (!data || !data.configured) {
        bodySlot.appendChild(h('div', { class: 'card res-empty-guide' },
          h('h2', null, '设置「我的地址」开始反查亏损对手'),
          h('p', { class: 'muted' }, '在上方粘贴你自己的预挂/交易钱包地址（或从备注名/观察列表快选），点击「保存并反查」。系统会自动统计过去 14 天谁吃你挂单赚走最多钱、集中在开盘前几秒、是否专吃 46–49¢ 档位、吃单后行情是否立即同向移动，以及背后的关联集群规模。')
        ));
        return;
      }

      var cov = data.coverage || {};
      var sum = data.summary || {};
      var book = data.book || {};
      var rows = filteredRows(data);

      var covBanner = h('div', { class: 'res-cov-bar' + (cov.missingRounds > 0 ? ' is-warn' : '') },
        h('span', null,
          '对手方缓存覆盖 ',
          h('strong', { class: 'num' }, (cov.cachedRounds || 0) + ' / ' + (cov.totalRounds || 0) + ' 轮'),
          ' · 录制盘口命中 ',
          h('strong', { class: 'num' }, (book.matchedRounds || 0) + ' 轮'),
          cov.missingDates && cov.missingDates.length ? ' · 缺失日期：' + cov.missingDates.slice(0, 6).join(', ') + (cov.missingDates.length > 6 ? ' 等' : '') : ''
        ),
        cov.missingRounds > 0 && cov.canFetch
          ? h('button', {
              type: 'button',
              class: 'btn primary small',
              onclick: function () { loadData(true); }
            }, cov.fetching ? '继续补拉对手方缓存…' : '补拉缺失对手方缓存（每次 2 天）')
          : null
      );
      bodySlot.appendChild(covBanner);

      var worstLvl = null;
      (data.myMakerLevels || []).forEach(function (lv) {
        if (lv.isBand46_49 && (worstLvl == null || lv.pnl < worstLvl.pnl)) worstLvl = lv;
      });
      if (!worstLvl && data.myMakerLevels && data.myMakerLevels.length) {
        worstLvl = data.myMakerLevels.slice().sort(function (a, b) { return a.pnl - b.pnl; })[0];
      }
      var totalDrops = (data.rows || []).reduce(function (acc, r) { return acc + ((r.markout && r.markout.depthDropEvents) || 0); }, 0);
      bodySlot.appendChild(h('div', { class: 'res-kpi-grid' },
        h('div', { class: 'card res-kpi ' + (sum.myTotalPnl >= 0 ? 'is-gain' : 'is-loss') },
          h('div', { class: 'res-kpi-lbl' }, '我的区间净盈亏 / 挂单占比'),
          h('div', { class: 'res-kpi-val num ' + (sum.myTotalPnl >= 0 ? 'gain' : 'loss') }, fmt.signed(sum.myTotalPnl || 0)),
          h('div', { class: 'muted small num' }, '总成交 ' + fmt.usd(sum.myTotalVolume || 0, 0) + ' · 挂单 ' + pctStr(sum.myMakerShare, 1))
        ),
        h('div', { class: 'card res-kpi is-loss' },
          h('div', { class: 'res-kpi-lbl' }, '被盈利对手赚走总额'),
          h('div', { class: 'res-kpi-val num loss' }, fmt.usd(sum.totalLossToPredators || 0, 0)),
          h('div', { class: 'muted small num' }, '已识别 ' + (sum.totalPeers || 0) + ' 个对手 · 吃我挂单 ' + fmt.usd(sum.cachedMakerUsd || 0, 0))
        ),
        h('div', { class: 'card res-kpi ' + (worstLvl && worstLvl.pnl < 0 ? 'is-warn' : 'is-neutral') },
          h('div', { class: 'res-kpi-lbl' }, '最痛挂单价位（46–49¢ 优先）'),
          h('div', { class: 'res-kpi-val num ' + (worstLvl && worstLvl.pnl < 0 ? 'loss' : '') },
            worstLvl ? (worstLvl.price / 10).toFixed(1) + '¢ · ' + fmt.signed(worstLvl.pnl) : '暂无价位数据'),
          h('div', { class: 'muted small num' }, worstLvl ? worstLvl.rounds + ' 轮 · 挂单额 ' + fmt.usd(worstLvl.usd, 0) : '需拉取带价位的对手方缓存')
        ),
        h('div', { class: 'card res-kpi ' + (totalDrops > 0 ? 'is-vol' : 'is-neutral') },
          h('div', { class: 'res-kpi-lbl' }, '盘口毒流与深度骤降'),
          h('div', { class: 'res-kpi-val num ' + (totalDrops > 0 ? 'loss' : '') }, book.available ? totalDrops + ' 次骤降' : '未录盘口'),
          h('div', { class: 'muted small num' }, book.available ? '已比对 ' + (book.matchedRounds || 0) + ' 轮录制订单簿' : '开启 --record 后自动核算 Markout')
        )
      ));

      var makerLvls = (data.myMakerLevels || []).filter(function (lv) { return lv.usd > 0; });
      if (makerLvls.length) {
        bodySlot.appendChild(h('div', { class: 'card res-lvl-card' },
          h('div', { class: 'res-lvl-head' },
            h('strong', null, '我的挂单各价位盈亏分布'),
            h('span', { class: 'muted small' }, '高亮 46¢–49¢ 预挂区 · 仅统计我挂单被吃到的买入仓位')
          ),
          h('div', { class: 'res-lvl-chips' }, makerLvls.slice(0, 14).map(function (lv) {
            var toneCls = lv.pnl < 0 ? ' is-loss-lvl' : lv.pnl > 0 ? ' is-gain-lvl' : '';
            return h('div', { class: 'res-lvl-chip' + (lv.isBand46_49 ? ' is-band' : '') + toneCls },
              h('span', { class: 'res-lvl-px num' }, (lv.price / 10).toFixed(1) + '¢', lv.isBand46_49 ? h('span', { class: 'res-band-dot', title: '46–49¢ 重点预挂区' }, '重点') : null),
              h('span', { class: 'num res-lvl-pnl ' + (lv.pnl >= 0 ? 'gain' : 'loss') }, fmt.signed(lv.pnl)),
              h('span', { class: 'muted small num' }, fmt.usd(lv.usd, 0) + ' · ' + lv.rounds + '轮')
            );
          }))
        ));
      }

      var visiblePeerMap = {};
      rows.forEach(function (r) { visiblePeerMap[r.address] = true; });
      Object.keys(state.checked).forEach(function (k) { if (!visiblePeerMap[k]) delete state.checked[k]; });
      var selectedList = Object.keys(state.checked).filter(function (k) { return state.checked[k]; });
      bodySlot.appendChild(h('div', { class: 'res-table-bar' },
        h('span', { class: 'muted small' }, '共 ' + rows.length + ' 个对手（点击任意行展开吃单时间、Markout 与逐轮详情）'),
        h('div', { class: 'res-table-ops' },
          h('button', {
            type: 'button', class: 'btn small',
            disabled: selectedList.length === 0 ? true : null,
            onclick: function () { batchWatchSelected(selectedList, '亏损对手反查 · ' + (data.marketLabel || data.series), '对手', function () { if (lastData) drawResult(lastData); }); }
          }, '勾选加入观察 (' + selectedList.length + ')'),
          h('button', {
            type: 'button', class: 'btn small',
            disabled: rows.length === 0 ? true : null,
            onclick: function () { exportPredatorsCsv(data, rows); }
          }, '导出 CSV')
        )
      ));

      if (!rows.length) {
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'empty' }, cov.cachedRounds === 0
            ? '当前区间还没有对手方缓存。请点击上方「补拉缺失对手方缓存」，或先在对手方页拉取该地址的数据。'
            : '当前筛选条件下没有符合的对手。可取消勾选筛选条件查看全部对手。')
        ));
      } else {
        var allCb = h('input', {
          type: 'checkbox',
          'aria-label': '全选当前列表',
          checked: rows.length > 0 && rows.every(function (r) { return !!state.checked[r.address]; }) ? true : null
        });
        allCb.addEventListener('change', function () {
          rows.forEach(function (r) { state.checked[r.address] = allCb.checked; });
          drawResult(data);
        });

        var cols = [
          {
            key: '_sel',
            title: allCb,
            cell: function (r) {
              var cb = h('input', { type: 'checkbox', checked: state.checked[r.address] ? true : null, 'aria-label': '选择 ' + displayName(r) });
              cb.addEventListener('change', function () { state.checked[r.address] = cb.checked; drawResult(data); });
              return cb;
            }
          },
          { key: 'riskScore', title: '风险', sort: true, cell: function (r) { return riskBadge(r.riskScore); } },
          {
            key: 'address',
            title: '对手地址与特征',
            align: 'left',
            cell: function (r) {
              var name = displayName(r);
              return h('div', { class: 'res-peer-cell' },
                h('div', { class: 'res-peer-main' },
                  marketLink(data.series, '/address/' + r.address, { class: 'res-peer-name' }, name),
                  (r.watched || (PB.watch && PB.watch.has(r.address))) ? h('span', { class: 'topn-watched-tag' }, '已观察') : null
                ),
                h('div', { class: 'res-peer-sub' },
                  h('span', { class: 'mono muted small' }, shortAddr(r.address)),
                  (r.flags || []).slice(0, 3).map(function (fl) { return h('span', { class: 'res-flag-chip' }, fl); })
                )
              );
            }
          },
          {
            key: 'gainFromMe',
            title: '从我赚走',
            sort: true,
            align: 'right',
            cell: function (r) {
              return h('strong', { class: 'num ' + (r.gainFromMe > 0 ? 'loss' : r.gainFromMe < 0 ? 'gain' : '') }, fmt.signed(r.gainFromMe));
            }
          },
          {
            key: 'meetings',
            title: '相遇 / 胜负',
            sort: true,
            align: 'right',
            cell: function (r) {
              return h('span', { class: 'num' }, r.meetings + ' 轮 ', h('span', { class: 'muted small' }, r.peerWonRounds + '胜' + r.peerLostRounds + '负'));
            }
          },
          {
            key: 'peerTakerShare',
            title: '吃我挂单%',
            sort: true,
            align: 'right',
            cell: function (r) {
              return h('div', { class: 'num' },
                h('div', { class: r.peerTakerShare >= 0.85 ? 'loss' : '' }, pctStr(r.peerTakerShare, 0)),
                h('div', { class: 'muted small' }, fmt.usd(r.myMakerUsd, 0))
              );
            }
          },
          {
            key: 'preOpenShare',
            title: '开盘前 / 中位秒',
            sort: true,
            align: 'right',
            cell: function (r) {
              var t = r.timing || {};
              var tip = '≤-300s:' + t.pre300 + ' | -300~-120s:' + t.pre120 + ' | -120~-60s:' + t.pre60 + ' | -60~-20s:' + t.pre20 + ' | -20~0s:' + t.pre0 + ' | 盘中:' + t.inRound;
              return h('div', { class: 'num', title: tip },
                h('div', null, pctStr(t.preOpenShare, 0)),
                h('div', { class: 'muted small' }, offsetLabel(t.medianOffsetSec))
              );
            }
          },
          {
            key: 'band46_49Share',
            title: '46–49¢ 档',
            sort: true,
            align: 'right',
            cell: function (r) {
              return h('div', { class: 'num' },
                h('div', null, pctStr(r.band46_49Share, 0)),
                h('div', { class: 'muted small' }, '均 ' + centsStr(r.avgMyPrice))
              );
            }
          },
          {
            key: 'drift5s',
            title: '吃单后+3/+10s',
            tip: '按 +3 秒的漂移排序',
            sort: true,
            align: 'right',
            cell: function (r) {
              var mk = r.markout;
              if (!mk || (!mk.samples && !mk.depthDropEvents)) return h('span', { class: 'muted num' }, '–');
              return h('div', { class: 'num' },
                h('div', { class: (mk.drift3s || 0) > 0.5 ? 'loss' : '' }, signedCents(mk.drift3s) + ' / ' + signedCents(mk.drift10s)),
                h('div', { class: 'muted small' }, mk.samples + ' 轮盘口')
              );
            }
          },
          {
            key: 'depthDropEvents',
            title: '深度骤降',
            sort: true,
            align: 'right',
            cell: function (r) {
              var n = (r.markout && r.markout.depthDropEvents) || 0;
              return h('span', { class: 'num ' + (n >= 2 ? 'loss' : n === 1 ? 'warn' : 'muted') }, n > 0 ? n + ' 次' : '0');
            }
          },
          {
            key: 'shareOfPeerPnl',
            title: '盈利来自我',
            sort: true,
            align: 'right',
            cell: function (r) {
              if (r.shareOfPeerPnl == null) return h('span', { class: 'muted num' }, '–');
              return h('div', { class: 'num' },
                h('div', { class: r.shareOfPeerPnl >= 0.45 ? 'loss' : '' }, pctStr(Math.min(r.shareOfPeerPnl, 1), 0)),
                h('div', { class: 'muted small' }, '总 ' + fmt.signed(r.peerTotalPnl || 0))
              );
            }
          },
          {
            key: 'associatedCount',
            title: '关联号',
            sort: true,
            align: 'right',
            cell: function (r) {
              return h('span', { class: 'num ' + ((r.associatedCount || 0) >= 2 ? 'loss' : 'muted') }, String(r.associatedCount || 0));
            }
          },
          {
            key: '_op',
            title: '操作',
            align: 'right',
            cell: function (r) {
              var isOpen = state.selectedPeer && state.selectedPeer.toLowerCase() === r.address.toLowerCase();
              return h('button', {
                type: 'button',
                class: 'btn small ' + (isOpen ? 'primary' : 'res-act-btn'),
                onclick: function (ev) {
                  if (ev) ev.stopPropagation();
                  state.selectedPeer = isOpen ? '' : r.address;
                  drawResult(data, !isOpen);
                }
              }, isOpen ? '收起' : '详情');
            }
          }
        ];

        var tbl = ui.table({
          columns: cols,
          rows: rows,
          sort: { key: state.sort, dir: state.dir },
          stickyHead: true,
          onSort: function (k) {
            if (state.sort === k) state.dir = state.dir === 'desc' ? 'asc' : 'desc';
            else { state.sort = k; state.dir = 'desc'; }
            drawResult(data, false);
          },
          onRow: function (r) {
            var opening = !(state.selectedPeer && state.selectedPeer.toLowerCase() === r.address.toLowerCase());
            state.selectedPeer = opening ? r.address : '';
            drawResult(data, opening);
          },
          rowClass: function (r) {
            return (state.selectedPeer && state.selectedPeer.toLowerCase() === r.address.toLowerCase()) ? 'res-row-active' : '';
          }
        });
        bodySlot.appendChild(h('div', { class: 'card res-table-card' }, tbl));
      }

      if (state.selectedPeer) {
        var found = (data.rows || []).filter(function (r) { return r.address.toLowerCase() === state.selectedPeer.toLowerCase(); })[0];
        if (found) {
          var detailNode = renderDetailPanel(data, found, function () { state.selectedPeer = ''; drawResult(data, false); });
          bodySlot.appendChild(detailNode);
          if (scrollToDetail && typeof detailNode.scrollIntoView === 'function') {
            window.requestAnimationFrame(function () {
              detailNode.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
            });
          }
        }
      }

      if (data.disclaimer) {
        bodySlot.appendChild(h('p', { class: 'muted small res-disclaimer' }, '口径说明：' + data.disclaimer));
      }
    }

    function loadData(triggerFetch) {
      var seq = ++reqSeq;
      if (!lastData) {
        PB.clear(bodySlot);
        bodySlot.appendChild(h('p', { class: 'empty' }, triggerFetch ? '正在补拉缺失对手方缓存并重新核算…' : '正在计算亏损对手与毒流特征…'));
      }
      PB.source.predators({
        address: state.address,
        series: state.series,
        end: state.end,
        days: state.days,
        fetch: triggerFetch ? 1 : 0
      }).then(function (res) {
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        lastData = res;
        if (res.address && !state.address) {
          state.address = res.address;
          drawControls();
        }
        drawResult(res);
        if (triggerFetch && res.coverage && res.coverage.triggeredDays && res.coverage.triggeredDays.length) {
          PB.toast('已触发补拉：' + res.coverage.triggeredDays.join(', ') + (res.coverage.missingRounds > 0 ? '，可再次点击继续补齐' : '，缓存已补齐'));
        }
      }, function (err) {
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: function () { loadData(false); } }, '重试')
        ));
      });
    }

    activeResearchRepaint = function () {
      if (!bodySlot.isConnected) return;
      drawControls();
      if (lastData) drawResult(lastData);
    };

    drawControls();
    if (lastData) drawResult(lastData);
    else loadData(false);
  }

  // =========================================================================
  // 阶段 3A: 聪明钱 4 类分榜 (#/research?tab=smartmoney)
  // =========================================================================
  var SM_TYPES = [
    { key: 'steady', label: '稳定盈利型', desc: '多日活跃、高盈利日占比、剔除最赚 3 轮后仍盈利' },
    { key: 'direction', label: '方向预测型', desc: '主动吃单为主、高定向场次、扣买入成本后有正优势' },
    { key: 'reversal', label: '低价反转型', desc: '低买价区间(≤40¢)、足够场次、扣费后仍盈利' },
    { key: 'newburst', label: '新号爆发型', desc: '首次交易≤72h、短周期高净利与高 ROI' }
  ];

  function smQueryParams() {
    var s = state.sm;
    var p = {
      type: s.type,
      scope: s.scope || 'all',
      end: s.end || PB.today(),
      days: s.days || 14
    };
    if (s.type === 'steady') {
      p.minDays = s.minDays;
      p.minWinDayPct = s.minWinDayPct;
      p.requireExTop3 = s.requireExTop3 ? 1 : 0;
      p.minPnl = s.minPnl;
    } else if (s.type === 'direction') {
      p.minTakerPct = s.minTakerPct;
      p.minDirRounds = s.minDirRounds;
      p.minPnl = s.minPnl;
    } else if (s.type === 'reversal') {
      p.maxPrice = s.maxPrice;
      p.minRounds = s.minRounds;
      p.minPnl = s.minPnl;
    } else if (s.type === 'newburst') {
      p.maxAgeHours = s.maxAgeHours;
      p.minRounds = s.minRounds;
      p.minPnl = s.minPnl;
      p.minRoiPct = s.minRoiPct;
    }
    if (s.clearEdge) p.clearEdge = 1;
    return p;
  }

  function resetSmDefaults(kind) {
    state.sm.type = kind;
    state.sm.checked = {};
    if (kind === 'steady') {
      state.sm.minDays = 7; state.sm.minWinDayPct = 70; state.sm.requireExTop3 = true; state.sm.minPnl = 0;
    } else if (kind === 'direction') {
      state.sm.minTakerPct = 80; state.sm.minDirRounds = 50; state.sm.minPnl = 0;
    } else if (kind === 'reversal') {
      state.sm.maxPrice = 40; state.sm.minRounds = 20; state.sm.minPnl = 0;
    } else if (kind === 'newburst') {
      state.sm.maxAgeHours = 72; state.sm.minRounds = 5; state.sm.minPnl = 500; state.sm.minRoiPct = 25;
    }
  }

  function exportSmartMoneyCsv(data, rows) {
    var headers = [
      '序号', '钱包地址', '名称/备注', '类型', '区间净盈亏(U)', '剔除最赚3轮后盈亏(U)', '未上榜日盈亏(U)',
      'ROI', '活跃天数', '盈利天数', '盈利日占比', '总轮数', '胜率', '方向胜率', '超额胜率(每买 1 份比成交价多拿回多少)',
      '均买价', '吃单占比', '最大回撤(U)', '成交额(U)', '账龄(小时)', 'API标记', '已在观察列表', '超额胜率误差(±)'
    ];
    var typeMeta = SM_TYPES.filter(function (x) { return x.key === data.type; })[0];
    var notes = [
      ['报表', '钱包研究 - 聪明钱分榜 (' + (typeMeta ? typeMeta.label : data.type) + ')'],
      ['范围', (data.scopeLabel || data.scope) + ' | ' + (data.start || '') + ' ~ ' + (data.end || '') + ' (' + data.days + '天, 有效 ' + data.validDays + ' 天)']
    ];
    if (data.params && data.params.clearEdge) notes.push(['只看明显超出误差的', '是(至少 ' + calc.EDGE.rounds + ' 轮、超额胜率超过 ± 误差的一倍半)']);
    var body = rows.map(function (r, idx) {
      return [
        idx + 1,
        r.address,
        displayName(r),
        typeMeta ? typeMeta.label : data.type,
        (r.pnl / 1e6).toFixed(2),
        r.exTop3RoundsPnl != null ? (r.exTop3RoundsPnl / 1e6).toFixed(2) : '',
        (r.nonTopDaysPnl / 1e6).toFixed(2),
        r.roi != null ? (r.roi * 100).toFixed(2) + '%' : '',
        r.activeDays,
        r.profitDays,
        (r.profitDayRatio * 100).toFixed(1) + '%',
        r.rounds,
        r.winRate != null ? (r.winRate * 100).toFixed(1) + '%' : '',
        r.dirRate != null ? (r.dirRate * 100).toFixed(1) + '%' : '',
        r.priceEdge != null ? (r.priceEdge * 100).toFixed(2) + '%' : '',
        r.avgBuyPrice != null ? (r.avgBuyPrice * 100).toFixed(1) + '¢' : '',
        (r.takerShare * 100).toFixed(1) + '%',
        (r.maxDrawdown / 1e6).toFixed(2),
        (r.volume / 1e6).toFixed(2),
        r.ageHours != null ? r.ageHours.toFixed(1) : '',
        r.apiFlag || '',
        (r.watched || (PB.watch && PB.watch.has(r.address))) ? '是' : '否',
        r.priceEdgeError != null ? (calc.EDGE.sigma * r.priceEdgeError * 100).toFixed(2) + '%' : ''
      ];
    });
    var fname = 'smartmoney-' + (data.type || 'steady') + '-' + (data.end || PB.today()) + '-' + (data.days || 14) + 'd.csv';
    PB.csv(fname, headers, body, notes);
    PB.toast('已导出聪明钱 CSV（' + rows.length + ' 条）');
  }

  function buildScopeOptions() {
    var opts = [{ value: 'all', label: '全站全部市场' }];
    var markets = (PB.meta && PB.meta.markets) || [];
    var assets = {}, assetList = [];
    markets.forEach(function (m) {
      var sym = (m.symbol || (m.series || '').split('-')[0] || '').toUpperCase();
      if (sym && !assets[sym]) { assets[sym] = 0; assetList.push(sym); }
      if (sym) assets[sym]++;
    });
    assetList.forEach(function (sym) {
      if (assets[sym] >= 2) opts.push({ value: 'asset:' + sym, label: '全部 ' + sym + ' 市场 (' + assets[sym] + ')' });
    });
    markets.forEach(function (m) {
      opts.push({ value: m.series, label: m.label || m.series });
    });
    return opts;
  }

  function drawSmartMoney(root, initial, ctx) {
    PB.clear(root);
    root.appendChild(PB.researchTabs('smartmoney'));

    var lastData = (initial && initial.data) || null;
    if (ctx && ctx.params && ctx.params.type && ['steady', 'direction', 'reversal', 'newburst'].indexOf(ctx.params.type) >= 0) {
      if (state.sm.type !== ctx.params.type) resetSmDefaults(ctx.params.type);
    }
    autoEnd(state.sm, ctx);

    var ctrlSlot = h('div', { class: 'card res-ctrl-card' });
    var bodySlot = h('div', { class: 'res-body' });
    root.appendChild(ctrlSlot);
    root.appendChild(bodySlot);
    var reqSeq = 0;

    function numInput(val, min, max, step, width, onChange) {
      var inp = h('input', {
        type: 'number',
        value: String(val),
        min: String(min),
        max: String(max),
        step: String(step || 1),
        style: { width: (width || 68) + 'px' }
      });
      inp.addEventListener('change', function () {
        var n = parseFloat(inp.value);
        if (!isNaN(n)) { onChange(n); loadSm(); }
      });
      return inp;
    }

    function drawControls(counts) {
      PB.clear(ctrlSlot);
      counts = counts || (lastData && lastData.counts) || {};
      // 1. 4 类聪明钱切换胶囊(各带专属色标区分策略类型)
      var typeRow = h('div', { class: 'res-sm-types' });
      SM_TYPES.forEach(function (t) {
        var active = state.sm.type === t.key;
        var cnt = counts[t.key];
        typeRow.appendChild(h('button', {
          type: 'button',
          class: 'res-sm-pill is-cat-' + t.key + (active ? ' active' : ''),
          title: t.desc,
          onclick: function () {
            resetSmDefaults(t.key);
            drawControls(counts);
            loadSm();
          }
        },
          h('span', { class: 'res-cat-dot is-' + t.key, 'aria-hidden': 'true' }),
          h('span', { class: 'res-sm-pill-lbl' }, t.label),
          cnt != null ? h('span', { class: 'res-sm-pill-cnt num' }, String(cnt)) : null
        ));
      });
      ctrlSlot.appendChild(typeRow);

      // 2. 范围 + 区间
      var scopeSel = h('select', { 'aria-label': '选择统计范围' });
      buildScopeOptions().forEach(function (o) {
        scopeSel.appendChild(h('option', { value: o.value, selected: o.value === state.sm.scope ? true : null }, o.label));
      });
      scopeSel.addEventListener('change', function () { state.sm.scope = scopeSel.value; loadSm(); });

      var endIn = h('input', { type: 'date', value: state.sm.end, 'aria-label': '截止日期' });
      endIn.addEventListener('change', function () { if (endIn.value) { state.sm.end = endIn.value; state.sm.endPicked = true; loadSm(); } });

      var dayPills = h('span', { class: 'res-day-pills' });
      [7, 14, 30].forEach(function (d) {
        dayPills.appendChild(h('button', {
          type: 'button',
          class: 'btn small ' + (state.sm.days === d ? 'primary' : 'ghost'),
          onclick: function () { state.sm.days = d; drawControls(counts); loadSm(); }
        }, d + '天'));
      });

      ctrlSlot.appendChild(h('div', { class: 'res-ctrl-row' },
        h('label', { class: 'res-inline-lbl' }, '范围', scopeSel),
        h('label', { class: 'res-inline-lbl' }, '截止', endIn),
        dayPills,
        h('button', { type: 'button', class: 'btn small', onclick: function () { loadSm(); } }, '刷新'),
        h('button', { type: 'button', class: 'btn small', onclick: function () { resetSmDefaults(state.sm.type); state.sm.clearEdge = false; drawControls(counts); loadSm(); } }, '恢复建议参数')
      ));

      // 3. 当前类别的专属参数微调条
      var paramRow = h('div', { class: 'res-ctrl-row res-param-strip' });
      var s = state.sm;
      if (s.type === 'steady') {
        var ex3Cb = h('input', { type: 'checkbox', checked: s.requireExTop3 ? true : null });
        ex3Cb.addEventListener('change', function () { s.requireExTop3 = ex3Cb.checked; loadSm(); });
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '活跃天数 ≥', numInput(s.minDays, 1, 30, 1, 56, function (v) { s.minDays = Math.round(v); })));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '盈利日占比 ≥', numInput(s.minWinDayPct, 0, 100, 5, 62, function (v) { s.minWinDayPct = v; }), '%'));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '净利 >', numInput(s.minPnl, 0, 1000000, 100, 76, function (v) { s.minPnl = v; }), 'U'));
        paramRow.appendChild(h('label', { class: 'res-check-lbl' }, ex3Cb, '剔除最赚 3 轮后仍盈利'));
      } else if (s.type === 'direction') {
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '主动吃单 ≥', numInput(s.minTakerPct, 0, 100, 5, 62, function (v) { s.minTakerPct = v; }), '%'));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '有效方向场次 ≥', numInput(s.minDirRounds, 1, 5000, 10, 68, function (v) { s.minDirRounds = Math.round(v); })));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '净利 >', numInput(s.minPnl, 0, 1000000, 100, 76, function (v) { s.minPnl = v; }), 'U'));
        paramRow.appendChild(h('span', { class: 'muted small' }, '且要求 超额胜率 > 0（平均每买 1 份, 比成交价多拿回来的, 未扣手续费）'));
      } else if (s.type === 'reversal') {
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '均买价 ≤', numInput(s.maxPrice, 1, 95, 2, 60, function (v) { s.maxPrice = v; }), '¢'));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '参与轮数 ≥', numInput(s.minRounds, 1, 5000, 5, 66, function (v) { s.minRounds = Math.round(v); })));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '扣费后净利 >', numInput(s.minPnl, 0, 1000000, 100, 76, function (v) { s.minPnl = v; }), 'U'));
      } else {
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '首次交易 ≤', numInput(s.maxAgeHours, 1, 720, 6, 64, function (v) { s.maxAgeHours = v; }), '小时'));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '轮数 ≥', numInput(s.minRounds, 1, 1000, 1, 58, function (v) { s.minRounds = Math.round(v); })));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, '净利 ≥', numInput(s.minPnl, 0, 1000000, 100, 76, function (v) { s.minPnl = v; }), 'U'));
        paramRow.appendChild(h('label', { class: 'res-inline-lbl' }, 'ROI ≥', numInput(s.minRoiPct, 0, 1000, 5, 62, function (v) { s.minRoiPct = v; }), '%'));
      }
      var clearCb = h('input', { type: 'checkbox', checked: s.clearEdge ? true : null });
      clearCb.addEventListener('change', function () { s.clearEdge = clearCb.checked; loadSm(); });
      paramRow.appendChild(h('label', { class: 'res-check-lbl', title: '超额胜率超过 ± 误差一倍半、又不少于 ' + calc.EDGE.rounds + ' 轮的才留下。只超出 ± 一点点的不留: 几千个地址里, 光凭运气也会有上百个' }, clearCb, '只看明显超出误差的'));
      ctrlSlot.appendChild(paramRow);
    }

    function sortedRows(data) {
      var rows = (data.rows || []).slice();
      var key = state.sm.sort, mul = state.sm.dir === 'asc' ? 1 : -1;
      rows.sort(function (a, b) {
        var av = a[key] != null ? a[key] : -1e18;
        var bv = b[key] != null ? b[key] : -1e18;
        var d = (av - bv) * mul;
        return d !== 0 ? d : (b.pnl - a.pnl);
      });
      return rows;
    }

    function drawResult(data) {
      PB.clear(bodySlot);
      if (!data) return;
      seedKnownNames(data.rows || []);
      var rows = sortedRows(data);
      var typeMeta = SM_TYPES.filter(function (x) { return x.key === data.type; })[0];
      var visibleSmMap = {};
      rows.forEach(function (r) { visibleSmMap[r.address] = true; });
      Object.keys(state.sm.checked).forEach(function (k) { if (!visibleSmMap[k]) delete state.sm.checked[k]; });
      var selected = Object.keys(state.sm.checked).filter(function (k) { return state.sm.checked[k]; });
      var singleSeries = (data.scope && data.scope !== 'all' && data.scope.indexOf('asset:') !== 0) ? data.scope : '';

      // 概览提示条(结构化统计胶囊, 一眼看清样本覆盖与筛选入围数)
      var ageCov = data.newBurstAgeCoverage || {}, clearOnly = !!(data.params && data.params.clearEdge);
      bodySlot.appendChild(h('div', { class: 'res-cov-bar is-cat-' + (data.type || 'steady') },
        h('div', { class: 'res-cov-main' },
          h('span', { class: 'res-cat-dot is-' + (data.type || 'steady'), 'aria-hidden': 'true' }),
          h('strong', null, typeMeta ? typeMeta.label : ''),
          h('span', { class: 'res-stat-chip' }, (data.scopeLabel || data.scope) + ' · ' + (data.start || '') + ' ~ ' + (data.end || '')),
          h('span', { class: 'res-stat-chip num' }, '有效 ' + data.validDays + '/' + data.days + ' 天'),
          h('span', { class: 'res-stat-chip num' }, '扫描 ' + fmt.int(data.totalWalletsScanned || 0) + ' 个'),
          h('span', { class: 'res-stat-chip is-hi num' }, '入围 ' + fmt.int(data.matchedTotal || 0) + ' 个'),
          clearOnly ? null : h('span', { class: 'res-stat-chip num', title: '超额胜率超过 ± 误差一倍半、又不少于 ' + calc.EDGE.rounds + ' 轮的, 多半不是碰巧。勾上"只看明显超出误差的"就只列这些' },
            '其中明显超出误差 ' + fmt.int(data.clearEdge || 0) + ' 个')
        ),
        clearOnly && data.edgeTally ? h('span', { class: 'muted small luck-note' }, '扫描的里面, ' + calc.luckNote(data.edgeTally)) : null,
        data.exTop3TimedOut
          ? h('span', { class: 'warn small' }, '全站跨期轮次过多，「剔除最赚3轮」本次超时未核算（可缩小范围或天数）')
          : data.exTop3Unchecked > 0
          ? h('span', { class: 'muted small' }, '「剔除最赚3轮」只核算了盈利最多的前 200 个，另外 ' + fmt.int(data.exTop3Unchecked) + ' 个没核算（表里写 –，没有因此去掉）')
          : (data.type === 'newburst' && ageCov.ageUnknown > 0
              ? h('span', { class: 'muted small' }, '账龄已缓存 ' + ageCov.ageKnown + ' / ' + ageCov.candidates + ' 个候选（未查账龄的不会误判为新号）')
              : null)
      ));

      bodySlot.appendChild(h('div', { class: 'res-table-bar' },
        h('span', { class: 'muted small' }, typeMeta ? typeMeta.desc : ''),
        h('div', { class: 'res-table-ops' },
          h('button', {
            type: 'button', class: 'btn small',
            disabled: selected.length === 0 ? true : null,
            onclick: function () {
              batchWatchSelected(selected, '聪明钱·' + (typeMeta ? typeMeta.label : ''), '聪明钱钱包', function () { drawResult(data); });
            }
          }, '勾选加入观察 (' + selected.length + ')'),
          h('button', {
            type: 'button', class: 'btn small',
            disabled: selected.length < 2 ? true : null,
            onclick: function () {
              if (selected.length === 2) {
                goMarket(singleSeries, '/versus?mode=pair&a=' + encodeURIComponent(selected[0]) + '&b=' + encodeURIComponent(selected[1]) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days);
              } else if (PB.watchCompare) {
                var picks = selected.slice(0, 4);
                var needAdd = picks.some(function (a) { return !PB.watch || !PB.watch.has(a); });
                if (needAdd) {
                  batchWatchSelected(picks, '聪明钱·' + (typeMeta ? typeMeta.label : ''), '聪明钱钱包', function () {
                    PB.watchCompare(picks);
                  });
                } else {
                  PB.watchCompare(picks);
                }
              }
            }
          }, selected.length === 2 ? '双钱包集群对比' : '加入观察并对比'),
          h('button', {
            type: 'button', class: 'btn small',
            disabled: rows.length === 0 ? true : null,
            onclick: function () { exportSmartMoneyCsv(data, rows); }
          }, '导出 CSV')
        )
      ));

      if (!rows.length) {
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'empty' }, data.type === 'newburst' && ageCov.ageUnknown > 0
            ? '当前区间暂无已确认账龄 ≤ ' + state.sm.maxAgeHours + 'h 的新号入围（有 ' + ageCov.ageUnknown + ' 个高收益钱包尚未在地址页查询过首次交易时间）。'
            : clearOnly ? '没有明显超出误差的：这段时间够得上门槛的钱包，光凭运气也做得到。天数多一点更容易看出来，或者去掉上面的「只看明显超出误差的」。'
            : '当前筛选条件下暂无符合的聪明钱钱包，可适当放宽上方门槛或切换范围/天数。')
        ));
        return;
      }

      var allCb = h('input', {
        type: 'checkbox',
        'aria-label': '全选当前聪明钱列表',
        checked: rows.length > 0 && rows.every(function (r) { return !!state.sm.checked[r.address]; }) ? true : null
      });
      allCb.addEventListener('change', function () {
        rows.forEach(function (r) { state.sm.checked[r.address] = allCb.checked; });
        drawResult(data);
      });

      var cols = [
        {
          key: '_sel',
          title: allCb,
          cell: function (r) {
            var cb = h('input', { type: 'checkbox', checked: state.sm.checked[r.address] ? true : null, 'aria-label': '选择 ' + displayName(r) });
            cb.addEventListener('change', function () { state.sm.checked[r.address] = cb.checked; drawResult(data); });
            return cb;
          }
        },
        {
          key: 'address',
          title: '钱包地址',
          align: 'left',
          cell: function (r) {
            return h('div', { class: 'res-peer-cell' },
              h('div', { class: 'res-peer-main' },
                marketLink(singleSeries, '/address/' + r.address, { class: 'res-peer-name' }, displayName(r)),
                r.apiFlag === 'api' ? h('span', { class: 'tag api' }, 'API') : null,
                (r.watched || (PB.watch && PB.watch.has(r.address))) ? h('span', { class: 'topn-watched-tag' }, '已观察') : null
              ),
              h('div', { class: 'mono muted small' }, shortAddr(r.address))
            );
          }
        },
        {
          key: 'pnl',
          title: '区间净盈亏',
          sort: true,
          align: 'right',
          cell: function (r) {
            return h('div', { class: 'num' },
              h('strong', { class: 'res-pnl-main ' + (r.pnl >= 0 ? 'gain' : 'loss') }, fmt.signed(r.pnl)),
              h('div', { class: 'muted small' }, 'ROI ' + (r.roi != null ? fmt.signedPct(r.roi, 1) : '–'))
            );
          }
        },
        {
          key: 'exTop3RoundsPnl',
          title: '剔除最赚3轮',
          sort: true,
          align: 'right',
          cell: function (r) {
            if (r.exTop3RoundsPnl == null) return h('span', { class: 'num muted' }, '–');
            return h('span', { class: 'num res-ex3-val ' + (r.exTop3RoundsPnl > 0 ? 'gain' : r.exTop3RoundsPnl < 0 ? 'loss' : '') }, fmt.signed(r.exTop3RoundsPnl));
          }
        },
        {
          key: 'nonTopDaysPnl',
          title: '未上榜日盈亏',
          sort: true,
          align: 'right',
          cell: function (r) {
            var tip = '区间上日榜 Top 10 共 ' + r.top10Days + ' 天（上榜日盈亏 ' + fmt.signed(r.top10DaysPnl) + '）';
            return h('div', { class: 'num', title: tip },
              h('div', { class: r.nonTopDaysPnl > 0 ? 'gain' : r.nonTopDaysPnl < 0 ? 'loss' : 'muted' }, fmt.signed(r.nonTopDaysPnl)),
              h('div', { class: 'muted small' }, '上榜 ' + r.top10Days + ' 天')
            );
          }
        },
        {
          key: 'profitDayRatio',
          title: '盈利日占比',
          sort: true,
          align: 'right',
          cell: function (r) {
            var strong = r.profitDayRatio != null && r.profitDayRatio >= 0.70;
            return h('div', { class: 'num' },
              h('div', null, h('span', { class: strong ? 'res-ratio-pill is-good' : '' }, pctStr(r.profitDayRatio, 0))),
              h('div', { class: 'muted small' }, r.profitDays + ' / ' + r.activeDays + ' 天')
            );
          }
        },
        {
          key: 'dirRate',
          title: '方向胜率 / 超额',
          tip: '超额胜率: 合计毛利(未扣手续费) ÷ 一共买了多少份, 平均每买 1 份比成交价多拿回多少。± 是误差, 光凭运气也会差这么多; 超过它、又不少于 30 轮的才上颜色',
          sort: true,
          align: 'right',
          cell: function (r) {
            return h('div', { class: 'num' },
              h('div', null, pctStr(r.dirRate, 1) + ' ', h('span', { class: 'muted small' }, '(' + r.dirRounds + ')')),
              h('div', { class: 'small nowrap ' + (calc.beyondLuck(r.priceEdge, r.priceEdgeError, r.rounds) ? ui.tone(r.priceEdge) : 'muted') },
                r.priceEdge != null ? '超额 ' + fmt.signedPct(r.priceEdge, 1) + (r.priceEdgeError != null ? ' ±' + fmt.pct(calc.EDGE.sigma * r.priceEdgeError, 1) : '') : '–')
            );
          }
        },
        {
          key: 'avgBuyPrice',
          title: '均买价 / 吃单%',
          sort: true,
          align: 'right',
          cell: function (r) {
            return h('div', { class: 'num' },
              h('div', null, centsStr(r.avgBuyPrice)),
              h('div', { class: 'muted small' }, '吃单 ' + pctStr(r.takerShare, 0))
            );
          }
        },
        {
          key: 'maxDrawdown',
          title: '日度回撤',
          sort: true,
          align: 'right',
          cell: function (r) {
            return h('span', { class: 'num ' + (r.maxDrawdown > 0 ? 'loss' : 'muted') }, r.maxDrawdown > 0 ? '-' + fmt.usd(r.maxDrawdown, 0) : '0');
          }
        },
        {
          key: 'ageHours',
          title: '账龄',
          sort: true,
          align: 'right',
          cell: function (r) { return h('span', { class: 'num muted' }, ageLabel(r.ageHours)); }
        },
        {
          key: '_op',
          title: '查看',
          align: 'right',
          cell: function (r) {
            return h('span', { class: 'res-row-links' },
              marketLink(singleSeries, '/address/' + r.address, { class: 'btn small res-act-btn' }, '画像'),
              PB.link('/anomalies/' + r.address, { class: 'btn small res-act-btn' }, '诊断')
            );
          }
        }
      ];

      bodySlot.appendChild(h('div', { class: 'card res-table-card' }, ui.table({
        columns: cols,
        rows: rows,
        stickyHead: true,
        sort: { key: state.sm.sort, dir: state.sm.dir },
        onSort: function (k) {
          if (state.sm.sort === k) state.sm.dir = state.sm.dir === 'desc' ? 'asc' : 'desc';
          else { state.sm.sort = k; state.sm.dir = 'desc'; }
          drawResult(data);
        }
      })));
    }

    function loadSm() {
      var seq = ++reqSeq;
      if (!lastData) {
        PB.clear(bodySlot);
        bodySlot.appendChild(h('p', { class: 'empty' }, '正在扫描多日聪明钱榜单…'));
      }
      // 天数多、市场多的要算一两秒: 这时候表里还是改条件之前的, 先变淡
      bodySlot.classList.add('is-loading');
      PB.source.smartMoney(smQueryParams()).then(function (res) {
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        bodySlot.classList.remove('is-loading');
        lastData = res;
        drawControls(res.counts);
        drawResult(res);
      }, function (err) {
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        bodySlot.classList.remove('is-loading');
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载聪明钱榜失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: loadSm }, '重试')
        ));
      });
    }

    activeResearchRepaint = function () {
      if (!bodySlot.isConnected || !lastData) return;
      drawResult(lastData);
    };

    drawControls(lastData && lastData.counts);
    if (lastData) drawResult(lastData);
    else loadSm();
  }

  // =========================================================================
  // 阶段 3B: 报警后收益追踪 (+1h / +6h / +24h / +7d, #/research?tab=postalert)
  // =========================================================================
  function horizonCellNode(hObj) {
    if (!hObj) return h('span', { class: 'muted num' }, '–');
    if (hObj.pending) {
      return h('div', { class: 'num' },
        h('span', { class: 'res-pending-pill' }, '进行中'),
        hObj.rounds > 0 ? h('div', { class: 'muted small' }, fmt.signed(hObj.pnl) + ' · ' + hObj.rounds + '轮') : null
      );
    }
    if (!hObj.rounds) return h('span', { class: 'muted num small' }, '0 轮');
    return h('div', { class: 'num' },
      h('div', { class: hObj.pnl > 0 ? 'gain' : hObj.pnl < 0 ? 'loss' : '' }, fmt.signed(hObj.pnl)),
      h('div', { class: 'muted small' }, hObj.wins + '/' + hObj.rounds + '轮' + (hObj.roi != null ? ' · ' + fmt.signedPct(hObj.roi, 0) : ''))
    );
  }

  function rollupCellNode(r) {
    if (!r || !r.active) return h('span', { class: 'muted num small' }, r && r.pending ? '进行中(' + r.pending + ')' : '无样本');
    return h('div', { class: 'num' },
      h('div', { class: r.totalPnl > 0 ? 'gain' : r.totalPnl < 0 ? 'loss' : '' }, pctStr(r.profitableRate, 0) + ' · ' + fmt.signed(r.totalPnl)),
      h('div', { class: 'muted small' }, '中位 ' + fmt.signed(r.medianPnl || 0) + ' (' + r.active + '条)')
    );
  }

  function exportPostAlertCsv(data, rows) {
    var headers = [
      '报警时间', '等级', '钱包地址', '名称/备注', '触发规则', '疑似策略', '触发时窗口净利(U)',
      '+1h状态', '+1h净利(U)', '+1h轮数', '+6h状态', '+6h净利(U)', '+6h轮数',
      '+24h状态', '+24h净利(U)', '+24h轮数', '+7d状态', '+7d净利(U)', '+7d轮数'
    ];
    var hCols = function (ho) {
      if (!ho) return ['', '', ''];
      return [ho.pending ? '进行中' : '已完成', (ho.pnl / 1e6).toFixed(2), ho.rounds];
    };
    var notes = [
      ['报表', '钱包研究 - 报警后收益追踪 (+1h / +6h / +24h / +7d)'],
      ['范围', '回溯 ' + data.days + '天 | 报警总数 ' + data.totalAlerts + ' | 严格前向口径(start >= triggeredAt)']
    ];
    var body = rows.map(function (r) {
      var hz = r.horizons || {};
      return [
        fmt.dateTime(r.triggeredAt, tzOffset()),
        r.level,
        r.address,
        displayName(r),
        r.rules || '',
        r.strategy || '',
        (r.windowPnl / 1e6).toFixed(2)
      ].concat(hCols(hz['1h']), hCols(hz['6h']), hCols(hz['24h']), hCols(hz['7d']));
    });
    PB.csv('post-alert-tracking-' + (data.days || 14) + 'd.csv', headers, body, notes);
    PB.toast('已导出报警后追踪 CSV（' + rows.length + ' 条）');
  }

  function exportReviewLogCsv(suspData, rows) {
    var headers = ['更新时间', '状态', '类型', '线索名称', '地址列表', '备注/排除原因', '变更次数', '快照行为分'];
    var statusCn = { pending: '待复核', watching: '观察中', dismissed: '已排除' };
    var notes = [
      ['报表', '钱包研究 - 历史复核与排除台账 (research.json)'],
      ['范围', ((suspData && (suspData.marketLabel || suspData.series)) || '') + ' | 共 ' + rows.length + ' 条记录']
    ];
    var body = rows.map(function (r) {
      return [
        r.updatedAt ? fmt.dateTime(r.updatedAt, tzOffset()) : '',
        statusCn[r.status] || r.status,
        r.kind === 'cluster' ? '集群' : '单钱包',
        r.title || r.id,
        (r.addresses || []).join(' '),
        r.reason || '',
        r.historyCount || 0,
        r.snapshotBehaviorScore || 0
      ];
    });
    PB.csv('research-review-log-' + PB.today() + '.csv', headers, body, notes);
    PB.toast('已导出历史复核台账 CSV（' + rows.length + ' 条）');
  }

  function drawPostAlert(root, initial) {
    PB.clear(root);
    root.appendChild(PB.researchTabs('postalert'));

    var lastData = (initial && initial.data) || null;
    var lastSusp = (initial && initial.susp) || null;
    var logFilter = 'all';
    var ctrlSlot = h('div', { class: 'card res-ctrl-card' });
    var bodySlot = h('div', { class: 'res-body' });
    root.appendChild(ctrlSlot);
    root.appendChild(bodySlot);
    var reqSeq = 0;

    function drawControls() {
      PB.clear(ctrlSlot);
      var dayPills = h('span', { class: 'res-day-pills' });
      [7, 14, 30, 60].forEach(function (d) {
        dayPills.appendChild(h('button', {
          type: 'button',
          class: 'btn small ' + (state.pa.days === d ? 'primary' : 'ghost'),
          onclick: function () { state.pa.days = d; drawControls(); loadPa(); }
        }, '近' + d + '天'));
      });
      var lvlSel = h('select', { 'aria-label': '触发强度筛选' },
        h('option', { value: '', selected: state.pa.level === '' ? true : null }, '全部触发'),
        h('option', { value: '3', selected: state.pa.level === '3' ? true : null }, '高优先 (24h 持续)'),
        h('option', { value: '2', selected: state.pa.level === '2' ? true : null }, '中优先 (6h 异动)'),
        h('option', { value: '1', selected: state.pa.level === '1' ? true : null }, '低优先 (1h 初现)')
      );
      lvlSel.addEventListener('change', function () { state.pa.level = lvlSel.value; loadPa(); });

      var ruleIn = h('input', {
        type: 'text',
        placeholder: '按触发规则关键词筛选（如 新钱包 / 低价反转）',
        value: state.pa.rule || '',
        style: { width: '260px', 'max-width': '100%' }
      });
      ruleIn.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { state.pa.rule = ruleIn.value.trim(); loadPa(); } });

      ctrlSlot.appendChild(h('div', { class: 'res-ctrl-row' },
        h('span', { class: 'muted small' }, '复盘回溯：'),
        dayPills,
        lvlSel,
        ruleIn,
        h('button', { type: 'button', class: 'btn primary small', onclick: function () { state.pa.rule = ruleIn.value.trim(); loadPa(); } }, '筛选'),
        state.pa.rule ? h('button', { type: 'button', class: 'btn small ghost', onclick: function () { state.pa.rule = ''; drawControls(); loadPa(); } }, '清空规则筛选') : null
      ));
    }

    function renderRuleEffectivenessSection(susp) {
      if (!susp) return null;
      var ruleStats = susp.ruleStats || [];
      var cnt = susp.counts || {};
      var reviewedTotal = (cnt.watching || 0) + (cnt.dismissed || 0);
      var overallConfirm = reviewedTotal > 0 ? (cnt.watching || 0) / reviewedTotal : null;

      var wrap = h('div', { class: 'card res-table-card res-section-card res-eff-card' },
        h('div', { class: 'res-subpanel-head' },
          h('strong', null, '疑似操控规则复核转化率（检验哪些规则真正值得查）'),
          h('span', { class: 'muted small num' },
            (susp.marketLabel || susp.series) + ' · ' + (susp.start || '') + ' ~ ' + (susp.end || '')
            + ' · 已复核 ' + reviewedTotal + '/' + (cnt.total || 0)
            + (overallConfirm != null ? (' · 确认观察率 ' + pctStr(overallConfirm, 0)) : '')
            + ((cnt.reopened || 0) > 0 ? (' · 自动重提 ' + cnt.reopened) : '')
          )
        )
      );

      if (!ruleStats.length) {
        wrap.appendChild(h('p', { class: 'empty small' }, '当前窗口暂未触发疑似操控规则，待产生线索并完成「观察 / 排除」复核后将自动统计各规则命中率。'));
        return wrap;
      }

      var effCols = [
        { key: 'label', title: '检测规则', align: 'left', cell: function (r) { return h('strong', null, r.label || r.code); } },
        { key: 'total', title: '命中线索', align: 'right', cell: function (r) { return h('span', { class: 'num' }, String(r.total || 0)); } },
        { key: 'watching', title: '确认观察', align: 'right', cell: function (r) { return h('strong', { class: 'num ' + ((r.watching || 0) > 0 ? 'gain' : 'muted') }, String(r.watching || 0)); } },
        { key: 'dismissed', title: '已排除', align: 'right', cell: function (r) { return h('span', { class: 'num muted' }, String(r.dismissed || 0)); } },
        { key: 'pending', title: '待复核', align: 'right', cell: function (r) { return h('span', { class: 'num' }, String(r.pending || 0)); } },
        {
          key: 'confirmRate', title: '人工确认率', align: 'right',
          cell: function (r) {
            if (r.confirmRate == null) return h('span', { class: 'muted small num' }, '待复核');
            var cls = r.confirmRate >= 0.6 ? 'gain' : r.confirmRate <= 0.25 ? 'loss' : 'warn';
            return h('strong', { class: 'num ' + cls }, pctStr(r.confirmRate, 0));
          }
        },
        {
          key: '_go', title: '操作', align: 'right', cls: 'nowrap',
          cell: function (r) {
            var paD = Number(state.pa.days) || 14;
            var tDays = paD >= 30 ? 30 : paD >= 14 ? 14 : 7;
            // 天数用这一页自己的参数(tdays): 写成 days / end 的话会被当成全站的日期范围, 回到排行榜时天数就变了
            var q = '/research?tab=triage&status=pending&signal=' + encodeURIComponent(r.code) + '&tdays=' + tDays;
            if (state.tr.series) q += '&series=' + encodeURIComponent(state.tr.series);
            return PB.link(q, { class: 'btn small res-act-btn' }, '去复核 →');
          }
        }
      ];
      // 默认优先展示已复核规则 + 最多 5 条高频命中规则，避免 12 行规则表把下方的逐条报警收益与台账挤出首屏
      var sortedRules = ruleStats.slice().sort(function (a, b) {
        var ra = (a.watching || 0) + (a.dismissed || 0);
        var rb = (b.watching || 0) + (b.dismissed || 0);
        return (rb - ra) || ((b.total || 0) - (a.total || 0));
      });
      var defaultCount = Math.max(5, sortedRules.filter(function (r) { return ((r.watching || 0) + (r.dismissed || 0)) > 0; }).length);
      var canFold = sortedRules.length > defaultCount;
      var shownRules = (canFold && !state.pa.showAllRules) ? sortedRules.slice(0, defaultCount) : sortedRules;
      wrap.appendChild(ui.table({ columns: effCols, rows: shownRules }));
      if (canFold) {
        wrap.appendChild(h('div', { style: { padding: '8px 12px', 'text-align': 'center', 'border-top': '1px solid var(--border)' } },
          h('button', {
            type: 'button',
            class: 'btn small ghost',
            onclick: function () { state.pa.showAllRules = !state.pa.showAllRules; drawResult(lastData, lastSusp); }
          }, state.pa.showAllRules ? '收起未复核规则 ▴' : ('展开全部 ' + sortedRules.length + ' 条检测规则 ▾'))
        ));
      }
      return wrap;
    }

    function renderReviewLogSection(susp) {
      var allLogs = (susp && susp.reviewLog) || [];
      var shownLogs = allLogs.filter(function (r) {
        return logFilter === 'all' || r.status === logFilter;
      });
      var statusBadge = function (st) {
        if (st === 'watching') return h('span', { class: 'res-status-pill is-watching' }, '观察中');
        if (st === 'dismissed') return h('span', { class: 'res-status-pill is-dismissed' }, '已排除');
        return h('span', { class: 'res-status-pill is-pending' }, '待复核');
      };

      var filterPills = h('div', { class: 'res-log-filters' }, [
        { k: 'all', lbl: '全部 (' + allLogs.length + ')' },
        { k: 'watching', lbl: '观察中' },
        { k: 'dismissed', lbl: '已排除' },
        { k: 'pending', lbl: '待复核' }
      ].map(function (f) {
        return h('button', {
          type: 'button',
          class: 'btn small ' + (logFilter === f.k ? 'primary' : 'ghost'),
          onclick: function () { logFilter = f.k; drawResult(lastData, lastSusp); }
        }, f.lbl);
      }));

      var card = h('div', { class: 'card res-table-card res-section-card res-reviewlog-card' },
        h('div', { class: 'res-subpanel-head' },
          h('strong', null, '历史调查与排除台账（持久化于 research.json）'),
          h('div', { class: 'res-table-ops' },
            filterPills,
            h('button', {
              type: 'button',
              class: 'btn small',
              disabled: shownLogs.length === 0 ? true : null,
              onclick: function () { exportReviewLogCsv(susp, shownLogs); }
            }, '导出台账 CSV')
          )
        )
      );

      if (!shownLogs.length) {
        card.appendChild(h('p', { class: 'empty small' }, allLogs.length ? '该状态下暂无复核记录。' : '尚未保存过人工复核记录。在「疑似操控发现」中点击「加入观察中」或「标记已排除」后将自动存档于此。'));
        return card;
      }

      var logCols = [
        { key: 'updatedAt', title: '更新时间', align: 'left', cls: 'nowrap', cell: function (r) { return h('span', { class: 'num muted small' }, r.updatedAt ? fmt.dateTime(r.updatedAt, tzOffset()) : '–'); } },
        { key: 'status', title: '状态', align: 'left', cls: 'nowrap', cell: function (r) { return statusBadge(r.status); } },
        {
          key: 'title', title: '钱包 / 集群', align: 'left',
          cell: function (r) {
            return h('div', { class: 'res-peer-cell' },
              h('strong', null, r.title || r.id),
              h('span', { class: 'muted small mono' }, (r.addresses || []).slice(0, 2).map(shortAddr).join(' · ') + ((r.addresses || []).length > 2 ? (' +' + ((r.addresses || []).length - 2)) : ''))
            );
          }
        },
        { key: 'reason', title: '复核备注 / 排除原因', align: 'left', cell: function (r) { return h('span', { class: 'small' }, r.reason || '—'); } },
        { key: 'historyCount', title: '变更', align: 'right', cls: 'nowrap', cell: function (r) { return h('span', { class: 'num muted small' }, (r.historyCount || 1) + ' 次'); } }
      ];
      card.appendChild(ui.table({ columns: logCols, rows: shownLogs }));
      return card;
    }

    function drawResult(data, susp) {
      PB.clear(bodySlot);
      if (!data) return;
      seedKnownNames(data.rows || []);
      var sum = data.summary || {};
      var horizonsMeta = [
        { k: '1h', title: '报警后 +1 小时' },
        { k: '6h', title: '报警后 +6 小时' },
        { k: '24h', title: '报警后 +24 小时' },
        { k: '7d', title: '报警后 +7 天' }
      ];

      // 4 个前向窗口 KPI 卡片(按延续盈亏/进行中区分顶部色条与状态徽章)
      bodySlot.appendChild(h('div', { class: 'res-kpi-grid' }, horizonsMeta.map(function (hm) {
        var s = sum[hm.k] || {};
        var rateTxt = s.active > 0 ? pctStr(s.profitableRate, 1) + ' 延续盈利' : '暂无已完成活跃样本';
        var toneCls = s.active > 0 ? ((s.totalPnl || 0) > 0 ? 'is-gain' : (s.totalPnl || 0) < 0 ? 'is-loss' : 'is-neutral') : 'is-warn';
        return h('div', { class: 'card res-kpi ' + toneCls },
          h('div', { class: 'res-kpi-top' },
            h('span', { class: 'res-kpi-lbl' }, hm.title),
            h('span', { class: 'res-kpi-state num' },
              '完成 ' + (s.completed || 0) + (s.pending ? ' · 进行中 ' + s.pending : ''))
          ),
          h('div', { class: 'res-kpi-val num ' + ((s.totalPnl || 0) > 0 ? 'gain' : (s.totalPnl || 0) < 0 ? 'loss' : 'muted') },
            s.active > 0 ? fmt.signed(s.totalPnl || 0) : '–'),
          h('div', { class: 'muted small num' }, rateTxt + (s.active > 0 ? ' · 中位 ' + fmt.signed(s.medianPnl || 0) : ''))
        );
      })));

      // 阶段 C: 疑似操控规则复核转化率看板
      var effSec = renderRuleEffectivenessSection(susp);
      if (effSec) bodySlot.appendChild(effSec);

      // 各触发规则有效性对比表
      var byRule = data.byRule || [];
      if (byRule.length) {
        var ruleCols = [
          { key: 'rule', title: '触发规则（点击行筛选下方明细）', align: 'left', cell: function (r) {
            return h('span', { class: 'res-rule-cell' }, h('strong', null, r.rule), h('span', { class: 'res-rule-hint' }, '筛选 →'));
          } },
          { key: 'alerts', title: '触发次数', align: 'right', cell: function (r) { return h('span', { class: 'num' }, String(r.alerts)); } },
          { key: 'h1', title: '+1h 胜率 / 净利', align: 'right', cell: function (r) { return rollupCellNode(r.h1); } },
          { key: 'h6', title: '+6h 胜率 / 净利', align: 'right', cell: function (r) { return rollupCellNode(r.h6); } },
          { key: 'h24', title: '+24h 胜率 / 净利', align: 'right', cell: function (r) { return rollupCellNode(r.h24); } },
          { key: 'd7', title: '+7d 胜率 / 净利', align: 'right', cell: function (r) { return rollupCellNode(r.d7); } }
        ];
        bodySlot.appendChild(h('div', { class: 'card res-table-card res-section-card' },
          h('div', { class: 'res-subpanel-head' },
            h('strong', null, '各报警规则后续跟踪价值评估'),
            h('span', { class: 'muted small' }, '仅计已走完窗口且有后续成交的报警 · 点击任意规则行过滤下方明细')
          ),
          ui.table({
            columns: ruleCols,
            rows: byRule,
            onRow: function (r) { state.pa.rule = r.rule; drawControls(); loadPa(); }
          })
        ));
      }

      // 逐条报警追踪明细
      var rows = (data.rows || []).slice();
      var shownTxt = (data.shownAlerts != null && data.shownAlerts < data.totalAlerts)
        ? '（下表展示最新 ' + data.shownAlerts + ' 条，上方汇总计全部 ' + data.totalAlerts + ' 条）'
        : '';
      bodySlot.appendChild(h('div', { class: 'res-table-bar' },
        h('span', { class: 'muted small' }, '近 ' + data.days + ' 天共 ' + data.totalAlerts + ' 条历史报警（涉及 ' + data.uniqueWallets + ' 个独立钱包）' + shownTxt),
        h('div', { class: 'res-table-ops' },
          h('button', { type: 'button', class: 'btn small', disabled: rows.length === 0 ? true : null, onclick: function () { exportPostAlertCsv(data, rows); } }, '导出 CSV')
        )
      ));

      if (!rows.length) {
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'empty' }, '当前回溯范围内还没有已保存的异常报警记录（anomaly_alerts）。异常监控触发预警后会自动存档并在此持续跟踪后续 +1h / +6h / +24h / +7d 收益。')
        ));
      } else {
        var lvlPill = function (lv) {
          if (lv >= 3) return h('span', { class: 'anom-pill lvl-3' }, '🔴 三级');
          if (lv === 2) return h('span', { class: 'anom-pill lvl-2' }, '🟠 二级');
          return h('span', { class: 'anom-pill lvl-1' }, '🟡 一级');
        };
        var alertCols = [
          { key: 'triggeredAt', title: '触发时间', align: 'left', cls: 'nowrap', cell: function (r) { return h('span', { class: 'num' }, fmt.dateTime(r.triggeredAt, tzOffset())); } },
          { key: 'level', title: '等级', align: 'left', cell: function (r) { return lvlPill(r.level); } },
          {
            key: 'address',
            title: '钱包与触发原因',
            align: 'left',
            cell: function (r) {
              var nameLink = PB.link('/anomalies/' + r.address, { class: 'res-peer-name' }, displayName(r));
              if (ui.bindAddressCard && r.address) ui.bindAddressCard(nameLink, r.address);
              return h('div', { class: 'res-peer-cell' },
                h('div', { class: 'res-peer-main' },
                  nameLink,
                  r.watched ? h('span', { class: 'topn-watched-tag' }, '已观察') : null
                ),
                h('div', { class: 'muted small' }, r.rules || r.strategy || shortAddr(r.address))
              );
            }
          },
          {
            key: 'windowPnl',
            title: '触发时净利',
            align: 'right',
            cell: function (r) {
              return h('div', { class: 'num' },
                h('div', { class: r.windowPnl >= 0 ? 'gain' : 'loss' }, fmt.signed(r.windowPnl)),
                h('div', { class: 'muted small' }, r.windowRoi != null ? fmt.signedPct(r.windowRoi, 1) : '')
              );
            }
          },
          { key: 'h1', title: '报警后 +1h', align: 'right', cell: function (r) { return horizonCellNode(r.horizons && r.horizons['1h']); } },
          { key: 'h6', title: '报警后 +6h', align: 'right', cell: function (r) { return horizonCellNode(r.horizons && r.horizons['6h']); } },
          { key: 'h24', title: '报警后 +24h', align: 'right', cell: function (r) { return horizonCellNode(r.horizons && r.horizons['24h']); } },
          { key: 'd7', title: '报警后 +7d', align: 'right', cell: function (r) { return horizonCellNode(r.horizons && r.horizons['7d']); } }
        ];
        bodySlot.appendChild(h('div', { class: 'card res-table-card' }, ui.table({
          columns: alertCols,
          rows: rows,
          stickyHead: true,
          onRow: function (r) { PB.go('/anomalies/' + r.address); }
        })));
      }

      // 阶段 C: 持久化历史调查与排除台账
      if (susp) bodySlot.appendChild(renderReviewLogSection(susp));

      if (data.note) bodySlot.appendChild(h('p', { class: 'muted small res-disclaimer' }, '统计口径：' + data.note));
    }

    function loadPa() {
      var seq = ++reqSeq;
      if (!lastData) {
        PB.clear(bodySlot);
        bodySlot.appendChild(h('p', { class: 'empty' }, '正在计算规则复核转化率与各报警后续 +1h / +6h / +24h / +7d 收益…'));
      }
      var paReq = PB.source.postAlert({ days: state.pa.days, level: state.pa.level, rule: state.pa.rule });
      var suspReq = PB.source.suspicious({
        series: state.tr.series || (PB.meta && PB.meta.series) || '',
        end: PB.today(),
        days: Math.min(30, state.pa.days || 14),
        status: 'all',
        signal: 'all',
        fetchFunding: 0
      }).catch(function () { return null; });
      Promise.all([paReq, suspReq]).then(function (pair) {
        if (seq !== reqSeq) return;
        lastData = pair[0];
        lastSusp = pair[1];
        drawResult(pair[0], pair[1]);
      }, function (err) {
        if (seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载效果复盘失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: loadPa }, '重试')
        ));
      });
    }

    drawControls();
    if (lastData) drawResult(lastData, lastSusp);
    else loadPa();
  }

  // =========================================================================
  // 阶段 4: 批量钱包集群榜 (最多 50 钱包 N×N + 链上资金共源/归集/同步充提)
  // =========================================================================
  var CLU_SEEDS = [
    { key: 'auto', label: '智能扩展 50 (含亏损号)' },
    { key: 'top', label: '近区间盈利前 30' },
    { key: 'watchlist', label: '观察列表 (≤50)' },
    { key: 'predators', label: '我的亏损对手前 30' },
    { key: 'anomalies', label: '异常报警历史钱包' }
  ];

  var FUNDING_TAGS = { '资金直转': true, '共用私人入金源': true, '共用私人归集': true, '充提时间同步': true, '建号时间接近': true };

  function confBadge(conf, label) {
    if (conf === 'very_high') return h('span', { class: 'anom-pill lvl-3' }, label || '极高置信度');
    if (conf === 'high') return h('span', { class: 'anom-pill lvl-2' }, label || '高置信度');
    if (conf === 'link_only') return h('span', { class: 'anom-pill lvl-none' }, label || '仅资金关联');
    return h('span', { class: 'anom-pill lvl-1' }, label || '中置信度');
  }

  function parsePastedAddresses(text) {
    var tokens = String(text || '').split(/[\s,;，；\t\r\n]+/).filter(Boolean);
    var out = [], seen = {}, invalid = [];
    tokens.forEach(function (tok) {
      var addr = resolveInputAddress(tok);
      if (!addr) { invalid.push(tok); return; }
      var low = addr.toLowerCase();
      if (!seen[low]) { seen[low] = true; out.push(addr); }
    });
    return { addresses: out, invalid: invalid };
  }

  function exportClustersCsv(data) {
    var pairs = (data && data.pairs) || [];
    var headers = [
      '钱包A', '名称A', '钱包B', '名称B', '关联评分', '置信度', '证据标签',
      '重合轮数', 'Jaccard', '同向轮数', '首笔≤15s同步', '首尾双≤15s', '仓位倍数中位数', '仓位对数IQR',
      '相邻轮换次数', '作息余弦', '共同对手方', '直转笔数', '共用私人入金源数', '共用私人归集数', '充提同步间隔(秒)'
    ];
    var notes = [
      ['报表', '钱包研究 - 批量钱包集群关联证据表'],
      ['范围', (data.marketLabel || data.series) + ' | ' + (data.start || '') + ' ~ ' + (data.end || '') + ' (' + data.days + '天) | 扫描 ' + data.scannedWallets + ' 钱包 | 发现 ' + data.clusterCount + ' 集群']
    ];
    var body = pairs.map(function (p) {
      var f = p.funding || {};
      return [
        p.a, p.aName || shortAddr(p.a),
        p.b, p.bName || shortAddr(p.b),
        p.score, p.confidenceLabel || p.confidence,
        (p.tags || []).join(' / '),
        p.overlap, p.jaccard, p.sameSide + '/' + p.dirOverlap,
        p.sync15, p.syncBoth15,
        p.medianSizeRatio != null ? p.medianSizeRatio.toFixed(2) + 'x' : '',
        p.iqrSizeRatio != null ? p.iqrSizeRatio.toFixed(3) : '',
        p.adjacentSwitches, p.hourCosine, p.sharedCounterparties,
        (f.directTransfers || []).length,
        (f.sharedInPeers || []).length,
        (f.sharedOutPeers || []).length,
        (f.syncedGapsSec || []).map(function (g) { return g + 's'; }).join(' / ')
      ];
    });
    PB.csv('wallet-clusters-' + (data.end || PB.today()) + '-' + (data.days || 14) + 'd.csv', headers, body, notes);
    PB.toast('已导出集群关联证据 CSV（' + pairs.length + ' 对）');
  }

  function cluPayload() {
    var c = state.clu;
    var p = {
      series: c.series || PB.meta.series || '',
      end: c.end || PB.today(),
      days: c.days || 14,
      seed: c.seed || 'auto',
      fetchFunding: !!(c.fetchFunding && PB.meta && PB.meta.online)
    };
    if (c.seed === 'custom' && c.customAddresses && c.customAddresses.length) {
      p.addresses = c.customAddresses.slice(0, 50);
    }
    return p;
  }

  function drawClusters(root, initial, ctx) {
    PB.clear(root);
    root.appendChild(PB.researchTabs('clusters'));

    var markets = (PB.meta && PB.meta.markets) || [{ series: PB.meta.series, label: PB.meta.label || PB.meta.series }];
    var lastData = (initial && initial.data) || null;
    if (!state.clu.series) state.clu.series = (lastData && lastData.series) || PB.meta.series || (markets[0] && markets[0].series) || '';
    autoEnd(state.clu, ctx);

    var ctrlSlot = h('div', { class: 'card res-ctrl-card' });
    var bodySlot = h('div', { class: 'res-body' });
    root.appendChild(ctrlSlot);
    root.appendChild(bodySlot);
    var reqSeq = 0;

    function drawControls() {
      PB.clear(ctrlSlot);
      // 1. 选种模式按钮行
      var seedRow = h('div', { class: 'res-sm-types' });
      CLU_SEEDS.forEach(function (s) {
        var active = state.clu.seed === s.key;
        seedRow.appendChild(h('button', {
          type: 'button',
          class: 'res-sm-pill' + (active ? ' active' : ''),
          onclick: function () { state.clu.seed = s.key; drawControls(); loadClu(); }
        }, s.label));
      });
      seedRow.appendChild(h('button', {
        type: 'button',
        class: 'res-sm-pill' + (state.clu.seed === 'custom' ? ' active' : ''),
        onclick: function () { state.clu.seed = 'custom'; drawControls(); }
      }, '手动粘贴 (≤50 钱包)'));
      ctrlSlot.appendChild(seedRow);

      function triggerScan(autoFromControl) {
        if (state.clu.seed === 'custom') {
          var parsed = parsePastedAddresses(state.clu.customText || '');
          if (parsed.addresses.length < 2) {
            if (!autoFromControl) PB.toast('请至少输入 2 个有效钱包地址或备注名/昵称', 'bad');
            return;
          }
          if (!autoFromControl && parsed.addresses.length > 50) {
            PB.toast('单次集群扫描最多支持 50 个钱包，已截取前 50 个', 'bad');
          }
          state.clu.customAddresses = parsed.addresses.slice(0, 50);
          if (!autoFromControl && parsed.invalid.length) {
            PB.toast('已跳过 ' + parsed.invalid.length + ' 条无法识别的条目，正在扫描 ' + state.clu.customAddresses.length + ' 个钱包');
          }
        }
        loadClu();
      }

      // 2. 市场 + 截止日 + 天数 + 链上资金刷新开关
      var marketSel = h('select', { 'aria-label': '选择市场' });
      markets.forEach(function (m) {
        marketSel.appendChild(h('option', { value: m.series, selected: m.series === state.clu.series ? true : null }, m.label || m.series));
      });
      marketSel.addEventListener('change', function () { state.clu.series = marketSel.value; triggerScan(true); });

      var endIn = h('input', { type: 'date', value: state.clu.end, 'aria-label': '截止日期' });
      endIn.addEventListener('change', function () { if (endIn.value) { state.clu.end = endIn.value; state.clu.endPicked = true; triggerScan(true); } });

      var dayPills = h('span', { class: 'res-day-pills' });
      [7, 14, 30].forEach(function (d) {
        dayPills.appendChild(h('button', {
          type: 'button',
          class: 'btn small ' + (state.clu.days === d ? 'primary' : 'ghost'),
          onclick: function () { state.clu.days = d; drawControls(); triggerScan(true); }
        }, d + '天'));
      });

      var online = !!(PB.meta && PB.meta.online);
      var fundCb = h('input', {
        type: 'checkbox',
        checked: (state.clu.fetchFunding && online) ? true : null,
        disabled: online ? null : true
      });
      fundCb.addEventListener('change', function () { state.clu.fetchFunding = fundCb.checked; });

      ctrlSlot.appendChild(h('div', { class: 'res-ctrl-row' },
        h('label', { class: 'res-inline-lbl' }, '市场', marketSel),
        h('label', { class: 'res-inline-lbl' }, '截止', endIn),
        dayPills,
        h('label', {
          class: 'res-check-lbl' + (online ? '' : ' muted'),
          title: online
            ? '勾选后本次扫描会通过 Etherscan V2 补拉最多 12 个未缓存钱包的链上 USDT 外部充提记录（需配置 PREDICT_ETHERSCAN_API_KEY）'
            : '当前为离线模式，仅使用本地已缓存的链上充提记录'
        }, fundCb, online ? '顺带刷新链上充提 (每次≤12个)' : '顺带刷新链上充提 (离线禁用)'),
        h('button', { type: 'button', class: 'btn primary small', onclick: function () { triggerScan(false); } }, '开始集群扫描')
      ));

      // 3. 自定义最多 50 地址粘贴框
      if (state.clu.seed === 'custom') {
        var ta = h('textarea', {
          class: 'res-clu-textarea',
          rows: '4',
          placeholder: '每行或用逗号/空格分隔，粘贴最多 50 个 0x 钱包地址（也支持输入已保存的备注名/昵称）…'
        }, state.clu.customText || '');
        ta.value = state.clu.customText || '';
        ta.addEventListener('input', function () { state.clu.customText = ta.value; });

        ctrlSlot.appendChild(h('div', { class: 'res-clu-custom' },
          ta,
          h('div', { class: 'res-ctrl-row' },
            h('button', { type: 'button', class: 'btn primary small', onclick: function () { triggerScan(false); } }, '扫描粘贴的地址'),
            h('button', { type: 'button', class: 'btn small ghost', onclick: function () { state.clu.customText = ''; state.clu.customAddresses = []; drawControls(); } }, '清空')
          )
        ));
      }
    }

    function renderClusterCard(data, clu) {
      var members = clu.members || [];
      var pairs = clu.pairs || [];
      var memberAddrs = members.map(function (m) { return m.address; });
      var isPureFunding = (clu.behaviorScore || 0) === 0;
      var confCls = clu.priority === 'high' || clu.confidence === 'very_high'
        ? 'conf-very-high'
        : (clu.priority === 'needs_data' || clu.confidence === 'high' ? 'conf-high' : 'conf-medium');

      var memberStatTxt = clu.memberCount + ' 钱包'
        + (isPureFunding
            ? '（仅资金关联）'
            : (clu.coreCount != null ? '（核心 ' + clu.coreCount + (clu.peripheralCount ? ' / 外围 ' + clu.peripheralCount : '') + '）' : ''))
        + ' · ' + clu.edgeCount + ' 条关联';

      var head = h('div', { class: 'res-clu-head' },
        h('div', { class: 'res-clu-title' },
          h('strong', { class: 'res-clu-id' }, '集群 ' + clu.id),
          clu.priority ? priorityBadge(clu.priority, clu.priorityLabel) : confBadge(clu.confidence, clu.confidenceLabel + ' · ' + clu.maxScore + '分'),
          clu.behaviorScore != null
            ? h('span', { class: 'res-stat-chip num', title: '三维正交评分：异常交易行为 / 关联程度 / 证据完整度' },
                '行为 ' + clu.behaviorScore + ' · 关联 ' + (clu.linkScore || 0) + ' · 完整度 ' + (clu.evidenceScore || 0))
            : null,
          h('span', { class: 'res-stat-chip num' }, memberStatTxt),
          h('span', { class: 'res-clu-pnl num ' + (clu.combinedPnl >= 0 ? 'gain' : 'loss') }, '净盈亏 ' + fmt.signed(clu.combinedPnl)),
          h('span', { class: 'muted small num' }, '成交额 ' + fmt.usd(clu.combinedVolume, 0))
        ),
        h('div', { class: 'res-detail-ops' },
          h('button', {
            type: 'button', class: 'btn small',
            onclick: function () { batchWatchSelected(memberAddrs, '集群' + clu.id + ' · ' + (data.marketLabel || data.series), '集群钱包', function () { if (lastData) drawResult(lastData); }); }
          }, '整组加入观察 (' + memberAddrs.length + ')'),
          members.length >= 2
            ? marketLink(data.series, '/versus?mode=pair&a=' + encodeURIComponent(members[0].address) + '&b=' + encodeURIComponent(members[1].address) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
                { class: 'btn small primary' }, '头部双钱包深度对比')
            : null
        )
      );

      var tagsRow = h('div', { class: 'res-clu-tags' }, (clu.evidenceTags || []).map(function (t) {
        return h('span', { class: FUNDING_TAGS[t] ? 'res-flag-chip is-fund' : 'res-flag-chip is-beh' }, t);
      }));

      var fundBox = (clu.fundingHighlights && clu.fundingHighlights.length)
        ? h('div', { class: 'res-clu-fundbox' },
            h('strong', { class: 'small res-clu-fundlbl' }, '链上资金关联线索'),
            clu.fundingHighlights.map(function (txt) { return h('span', { class: 'res-clu-funditem num' }, txt); })
          )
        : null;

      // 成员简表(清晰区分核心成员 vs 外围成员 / 纯资金关联成员)
      var mCols = [
        {
          key: 'address', title: '成员钱包', align: 'left',
          cell: function (m) {
            return h('div', { class: 'res-peer-main' },
              roleBadge(m, isPureFunding),
              marketLink(data.series, '/address/' + m.address, { class: 'res-peer-name' }, displayName(m)),
              h('span', { class: 'mono muted small' }, shortAddr(m.address)),
              (m.watched || (PB.watch && PB.watch.has(m.address))) ? h('span', { class: 'topn-watched-tag' }, '已观察') : null
            );
          }
        },
        {
          key: 'maxBehaviorScore', title: '行为 / 关联', align: 'right',
          cell: function (m) {
            if (m.maxBehaviorScore == null && m.maxLinkScore == null) return h('span', { class: 'muted small' }, '–');
            return h('span', { class: 'num small' },
              h('strong', { class: (m.maxBehaviorScore || 0) >= 36 ? 'loss' : 'muted' }, String(m.maxBehaviorScore || 0)),
              h('span', { class: 'muted' }, ' / ' + (m.maxLinkScore || 0))
            );
          }
        },
        { key: 'pnl', title: '区间净盈亏', align: 'right', cell: function (m) { return h('strong', { class: 'num ' + (m.pnl >= 0 ? 'gain' : 'loss') }, fmt.signed(m.pnl)); } },
        { key: 'rounds', title: '轮数', align: 'right', cell: function (m) { return h('span', { class: 'num' }, String(m.rounds)); } },
        { key: 'volume', title: '成交额', align: 'right', cell: function (m) { return h('span', { class: 'num' }, fmt.usd(m.volume, 0)); } },
        {
          key: 'fundingStatus', title: '链上充提缓存', align: 'right',
          cell: function (m) {
            if (m.fundingStatus === 'ok') return h('span', { class: 'res-ev-chip fund-ok num' }, m.fundingCount + ' 笔外部流水');
            if (m.fundingStatus === 'partial') return h('span', { class: 'res-ev-chip warn-chip num' }, '部分 ' + m.fundingCount + ' 笔');
            if (m.fundingStatus === 'error') return h('span', { class: 'res-ev-chip err-chip' }, '查询失败');
            return h('span', { class: 'muted small' }, '未拉取');
          }
        },
        {
          key: '_op', title: '查看', align: 'right',
          cell: function (m) {
            return h('span', { class: 'res-row-links' },
              marketLink(data.series, '/address/' + m.address, { class: 'btn small res-act-btn' }, '画像'),
              PB.link('/anomalies/' + m.address, { class: 'btn small res-act-btn' }, '诊断')
            );
          }
        }
      ];

      // 两两关联证据表(行为证据用蓝色微胶囊, 链上资金证据用红/紫色微胶囊, 对敲/利益转移高亮警示)
      var pCols = [
        {
          key: 'pair', title: '钱包对 (A ↔ B)', align: 'left',
          cell: function (p) {
            return h('span', { class: 'res-pair-lbl' },
              h('strong', null, p.aName || shortAddr(p.a)),
              h('span', { class: 'muted' }, ' ↔ '),
              h('strong', null, p.bName || shortAddr(p.b))
            );
          }
        },
        {
          key: 'score', title: '行为 / 关联', align: 'right',
          cell: function (p) {
            var lbl = p.behaviorScore != null ? ('行' + p.behaviorScore + '·关' + (p.linkScore || 0)) : String(p.score);
            return confBadge(p.confidence, lbl);
          }
        },
        {
          key: 'behavior', title: '对敲 / 行为同步 / 轮换', align: 'right',
          cell: function (p) {
            var chips = [];
            var dt = p.directTrade || {};
            if (dt.rounds > 0) chips.push(h('span', { class: 'res-ev-chip err-chip num' }, '直接互成交 ' + dt.rounds + ' 轮 · ' + fmt.usd(dt.usd || 0, 0)));
            if (dt.netEdgeA && Math.abs(dt.netEdgeA) >= 200000000) chips.push(h('span', { class: 'res-ev-chip err-chip num' }, '净转 ' + fmt.usd(Math.abs(dt.netEdgeA), 0)));
            if (p.sync15Opp > 0 && p.oppSide >= 3) chips.push(h('span', { class: 'res-ev-chip warn-chip num' }, '反向同步 ' + p.sync15Opp + '/' + p.oppSide));
            if (p.overlap > 0) chips.push(h('span', { class: 'res-ev-chip beh num' }, '重合 ' + p.overlap + ' 轮 · J=' + Math.round(p.jaccard * 100) + '%'));
            if (p.sync15 > 0) chips.push(h('span', { class: 'res-ev-chip beh num' }, '首同步 ' + p.sync15 + (p.syncBoth15 > 0 ? '/双 ' + p.syncBoth15 : '')));
            if (p.medianSizeRatio != null && p.iqrSizeRatio != null && p.iqrSizeRatio <= 0.22) chips.push(h('span', { class: 'res-ev-chip beh num' }, p.medianSizeRatio.toFixed(2) + 'x 仓位'));
            if (p.adjacentSwitches >= 4) chips.push(h('span', { class: 'res-ev-chip beh num' }, '轮换 ' + p.adjacentSwitches + ' 次'));
            return chips.length ? h('div', { class: 'res-ev-list' }, chips) : h('span', { class: 'muted small' }, '–');
          }
        },
        {
          key: 'funding', title: '链上资金关联', align: 'right',
          cell: function (p) {
            var f = p.funding || {}, chips = [];
            if (f.directTransfers && f.directTransfers.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '直转 ' + f.directTransfers.length + ' 笔'));
            if (f.sharedInPeers && f.sharedInPeers.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '共入金 ' + f.sharedInPeers.length));
            if (f.sharedOutPeers && f.sharedOutPeers.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '共归集 ' + f.sharedOutPeers.length));
            if (f.syncedGapsSec && f.syncedGapsSec.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '同步充提 ' + f.syncedGapsSec.length + ' 次 (' + f.syncedGapsSec.slice(0, 3).map(function (g) { return g + 's'; }).join('/') + ')'));
            return chips.length ? h('div', { class: 'res-ev-list' }, chips) : h('span', { class: 'muted small' }, '无/未缓存');
          }
        },
        {
          key: '_cmp', title: '对比', align: 'right',
          cell: function (p) {
            return marketLink(data.series, '/versus?mode=pair&a=' + encodeURIComponent(p.a) + '&b=' + encodeURIComponent(p.b) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
              { class: 'btn small res-act-btn' }, '深度对比');
          }
        }
      ];

      return h('div', { class: 'card res-clu-card ' + confCls },
        head,
        tagsRow,
        fundBox,
        h('div', { class: 'res-subpanel' },
          h('div', { class: 'res-subpanel-head' }, h('strong', null, '集群成员明细'), h('span', { class: 'res-subpanel-cnt num' }, members.length + ' 个钱包')),
          ui.table({ columns: mCols, rows: members })
        ),
        h('div', { class: 'res-subpanel' },
          h('div', { class: 'res-subpanel-head' }, h('strong', null, '内部关联证据矩阵'), h('span', { class: 'res-subpanel-cnt num' }, pairs.length + ' 对关联')),
          ui.table({ columns: pCols, rows: pairs })
        )
      );
    }

    function drawResult(data) {
      PB.clear(bodySlot);
      if (!data) return;
      var fc = data.fundingCoverage || {};
      var clusters = data.clusters || [];
      var pairs = data.pairs || [];
      clusters.forEach(function (clu) { seedKnownNames(clu.members || []); });

      bodySlot.appendChild(h('div', { class: 'res-cov-bar' },
        h('span', null,
          (data.marketLabel || data.series) + ' · ' + (data.start || '') + ' ~ ' + (data.end || '')
          + ' · 已扫描 ', h('strong', { class: 'num' }, String(data.scannedWallets || 0)), ' 个钱包 · 发现 ',
          h('strong', { class: 'num' }, String(clusters.length)), ' 个关联集群（', String(pairs.length), ' 对强关联） · 链上充提缓存 ',
          h('strong', { class: 'num' }, (fc.ok || 0) + ' / ' + (data.scannedWallets || 0)),
          fc.refreshed > 0 ? '（本次新刷新 ' + fc.refreshed + ' 个）' : '',
          fc.excludedFuture > 0 ? ' · 已过滤 ' + fc.excludedFuture + ' 条截止日后未来转账' : ''
        ),
        h('div', { class: 'res-table-ops' },
          h('button', {
            type: 'button', class: 'btn small',
            disabled: pairs.length === 0 ? true : null,
            onclick: function () { exportClustersCsv(data); }
          }, '导出关联证据 CSV')
        )
      ));

      if (!clusters.length) {
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'empty' }, (data.scannedWallets || 0) < 2
            ? '当前候选钱包不足 2 个，无法进行 N×N 集群对比。可切换到「智能扩展 50」或手动粘贴钱包地址。'
            : '在这 ' + data.scannedWallets + ' 个钱包中未发现达到阈值的关联集群（行为同步、对敲、轮换或链上资金关联）。可尝试延长天数、切换种子或勾选刷新链上充提。')
        ));
      } else {
        clusters.forEach(function (clu) {
          bodySlot.appendChild(renderClusterCard(data, clu));
        });
      }

      if (data.note) bodySlot.appendChild(h('p', { class: 'muted small res-disclaimer' }, '判定口径：' + data.note));
    }

    // 正在扫的那一次的条件: 一模一样的再点一次(连点两下)不再发第二个请求(N×N 扫描很重, 勾着链上充提时还会重复去查 Etherscan)
    var cluInFlight = null;
    function loadClu() {
      var payload = cluPayload(), sig = JSON.stringify(payload);
      if (cluInFlight === sig) return;
      cluInFlight = sig;
      var seq = ++reqSeq;
      PB.clear(bodySlot);
      bodySlot.appendChild(h('p', { class: 'empty' }, state.clu.fetchFunding ? '正在刷新链上充提并计算 N×N 钱包集群关联…' : '正在计算 N×N 行为同步与链上资金集群关联…'));
      PB.source.clusters(payload).then(function (res) {
        if (cluInFlight === sig) cluInFlight = null;
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        lastData = res;
        drawResult(res);
      }, function (err) {
        if (cluInFlight === sig) cluInFlight = null;
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '集群扫描失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: loadClu }, '重试')
        ));
      });
    }

    activeResearchRepaint = function () {
      if (!bodySlot.isConnected || !lastData) return;
      drawResult(lastData);
    };

    drawControls();
    if (lastData) drawResult(lastData);
    else loadClu();
  }

  // =========================================================================
  // 阶段 B: 疑似操控钱包统一发现中心 (默认首页 #/research & #/research?tab=triage)
  // =========================================================================
  var SIGNAL_FILTERS = [
    { key: 'all', label: '全部线索' },
    { key: 'high', label: '仅重点复核' },
    { key: 'wash', label: '对敲 / 利益单向转移' },
    { key: 'coord', label: '多钱包协同 / 轮换' },
    { key: 'book', label: '盘口骤降 / 吃我挂单' },
    { key: 'late', label: '尾盘集中大额' },
    { key: 'funding', label: '链上资金关联' },
    { key: 'anomaly', label: '全站异常盈利' }
  ];

  var DISMISS_PRESETS = ['正常做市商', '个人多钱包无异常', '偶发同向重合'];

  var activeDrawerCleanup = null;
  var activeResearchRepaint = null;
  var deferredResearchRepaint = false;
  function closeEvidenceDrawer() {
    if (activeDrawerCleanup) {
      var fn = activeDrawerCleanup;
      activeDrawerCleanup = null;
      fn();
    }
    var stale = document.querySelectorAll('.res-drawer-backdrop');
    for (var i = 0; i < stale.length; i++) {
      if (stale[i].parentNode) stale[i].parentNode.removeChild(stale[i]);
    }
    if (deferredResearchRepaint) {
      deferredResearchRepaint = false;
      if (activeResearchRepaint) activeResearchRepaint();
    }
  }
  PB.closeDrawers = closeEvidenceDrawer;
  function closeDrawerIfNav(e) {
    if (e && (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button)) return;
    closeEvidenceDrawer();
  }

  function itemMatchesSignal(item, filterKey) {
    if (!filterKey || filterKey === 'all') return true;
    if (filterKey === 'high') return item.priority === 'high';
    var codes = item.signalCodes || [];
    var has = function (list) {
      for (var i = 0; i < codes.length; i++) {
        if (list.indexOf(codes[i]) >= 0) return true;
      }
      return false;
    };
    if (filterKey === 'wash') return has(['wash_direct', 'one_way_transfer', 'opp_sync_pending']);
    if (filterKey === 'coord') return has(['coord_sync', 'coord_overlap', 'coord_size', 'rotation', 'new_cluster_member']);
    if (filterKey === 'book') return has(['book_pre_drop', 'predator_toxic']);
    if (filterKey === 'late') return has(['late_round']);
    if (filterKey === 'funding') return has(['funding_direct', 'funding_shared_in', 'funding_shared_out', 'funding_sync']);
    if (filterKey === 'anomaly') return has(['anomaly_t1', 'anomaly_t2', 'anomaly_t3']);
    return codes.indexOf(filterKey) >= 0;
  }

  function exportTriageCsv(data, items) {
    var headers = [
      '复核状态', '新证据重提', '复核优先级', '类型', '钱包/集群', '地址列表', '核心异常',
      '异常行为分', '关联程度分', '证据完整度', '命中轮次', '总轮次', '最近活跃时间',
      '合计盈利(U)', '合计亏损(U)', '净盈亏(U)', '成交额(U)', '复核备注'
    ];
    var statusCn = { pending: '待复核', watching: '观察中', dismissed: '已排除' };
    var notes = [
      ['报表', '钱包研究 - 疑似操控钱包发现队列'],
      ['范围', (data.marketLabel || data.series) + ' | ' + (data.start || '') + ' ~ ' + (data.end || '') + ' (' + data.days + '天) | 截断时间戳 ' + (data.asOf || '')]
    ];
    var body = items.map(function (it) {
      var sc = it.scores || {};
      return [
        statusCn[it.status] || it.status,
        it.reopened ? '是' : '否',
        it.priorityLabel || it.priority,
        it.kind === 'cluster' ? '集群' : '单钱包',
        it.title || '',
        (it.addresses || []).join(' '),
        (it.topReasons || []).join(' ; '),
        sc.behaviorScore || 0,
        sc.linkScore || 0,
        sc.evidenceScore || 0,
        it.hitRounds || 0,
        it.totalRounds || 0,
        it.lastActive ? fmt.dateTime(it.lastActive, tzOffset()) : '',
        ((it.combinedGain || 0) / 1e6).toFixed(2),
        ((it.combinedLoss || 0) / 1e6).toFixed(2),
        ((it.combinedPnl || 0) / 1e6).toFixed(2),
        ((it.combinedVolume || 0) / 1e6).toFixed(2),
        it.reviewReason || ''
      ];
    });
    PB.csv('suspicious-triage-' + (data.end || PB.today()) + '-' + (data.days || 7) + 'd.csv', headers, body, notes);
    PB.toast('已导出可疑线索队列 CSV（' + items.length + ' 条）');
  }

  function scoreMeterNode(label, val, toneCls, hint) {
    var v = Math.max(0, Math.min(100, Math.round(val || 0)));
    return h('div', { class: 'res-meter-box', title: hint || '' },
      h('div', { class: 'res-meter-head' },
        h('span', { class: 'res-meter-lbl' }, label),
        h('strong', { class: 'num res-meter-val ' + toneCls }, v + ' / 100')
      ),
      h('div', { class: 'res-meter-track' },
        h('div', { class: 'res-meter-fill ' + toneCls, style: { width: v + '%' } })
      ),
      hint ? h('div', { class: 'muted small res-meter-hint' }, hint) : null
    );
  }

  function submitReviewAction(data, item, nextStatus, reasonText, syncWatch, onSuccess) {
    var sc = item.scores || {};
    var payload = {
      id: item.id,
      kind: item.kind,
      addresses: item.addresses || [],
      status: nextStatus,
      reason: String(reasonText || '').trim(),
      snapshotBehaviorScore: sc.behaviorScore || 0,
      snapshotEvidenceCodes: (item.signalCodes || []).filter(function (c) { return c !== 'new_cluster_member'; })
    };
    return PB.source.saveResearchReview(payload).then(function () {
      var stLabel = nextStatus === 'watching' ? '观察中' : nextStatus === 'dismissed' ? '已排除' : '待复核';
      PB.toast('已将「' + (item.title || item.id) + '」标记为' + stLabel);
      var watchDone = Promise.resolve();
      if (nextStatus === 'watching' && syncWatch && item.addresses && item.addresses.length) {
        var note = '疑似操控·' + ((item.topReasons && item.topReasons[0]) || (data.marketLabel || data.series));
        watchDone = batchWatchSelected(item.addresses, note.slice(0, 60), '可疑钱包');
      }
      return watchDone.then(function () {
        if (onSuccess) onSuccess();
      });
    }, function (err) {
      PB.toast('保存复核状态失败：' + ((err && err.message) || String(err)), 'bad');
    });
  }

  function openEvidenceDrawer(data, item, triggerEl, onReviewed) {
    closeEvidenceDrawer();
    var sc = item.scores || {};
    var ev = item.evidence || {};
    var members = item.members || [];
    var pairs = ev.pairs || [];
    var sampleRounds = ev.sampleRounds || [];
    var fundingHighlights = ev.fundingHighlights || [];
    var preds = ev.predators || [];
    var anoms = ev.anomalies || [];
    var lateList = ev.lateRound || [];
    var history = item.reviewHistory || [];

    var statusCn = item.status === 'watching' ? '观察中' : item.status === 'dismissed' ? '已排除' : '待复核';
    var statusCls = item.status === 'watching' ? 'is-watching' : item.status === 'dismissed' ? 'is-dismissed' : 'is-pending';

    var dismissOpen = false;
    var reviewBusy = false;
    var reviewBtns = [];
    var dismissBox = h('div', { class: 'res-dismiss-box', style: { display: 'none' } });
    var dismissInput = h('input', {
      type: 'text',
      class: 'res-dismiss-in',
      placeholder: '填写排除原因（可选，如：正常做市商 / 个人多钱包）…',
      value: item.reviewReason || ''
    });
    dismissInput.value = item.reviewReason || '';

    var syncCb = h('input', { type: 'checkbox', checked: state.tr.syncWatch ? true : null });
    syncCb.addEventListener('change', function () { state.tr.syncWatch = syncCb.checked; });

    function setReviewBusy(on) {
      reviewBusy = on;
      reviewBtns.forEach(function (b) { if (b) b.disabled = on; });
      dismissInput.disabled = on;
    }
    function doReview(nextStatus, reason) {
      if (reviewBusy) return;
      setReviewBusy(true);
      submitReviewAction(data, item, nextStatus, reason, state.tr.syncWatch, function () {
        closeEvidenceDrawer();
        state.tr.selectedId = '';
        if (onReviewed) onReviewed();
      }).then(function () { setReviewBusy(false); }, function () { setReviewBusy(false); });
    }

    dismissBox.appendChild(h('div', { class: 'res-dismiss-presets' },
      h('span', { class: 'muted small' }, '快捷原因：'),
      DISMISS_PRESETS.map(function (txt) {
        return h('button', {
          type: 'button',
          class: 'btn small ghost',
          onclick: function () { dismissInput.value = txt; dismissInput.focus(); }
        }, txt);
      })
    ));
    var confirmDismissBtn = h('button', { type: 'button', class: 'btn small primary', onclick: function () { doReview('dismissed', dismissInput.value); } }, '确认排除');
    reviewBtns.push(confirmDismissBtn);
    dismissBox.appendChild(h('div', { class: 'res-dismiss-row' },
      dismissInput,
      confirmDismissBtn,
      h('button', { type: 'button', class: 'btn small ghost', onclick: function () { dismissOpen = false; dismissBox.style.display = 'none'; } }, '取消')
    ));
    dismissInput.addEventListener('keydown', function (e) {
      if (e.key === 'Enter') doReview('dismissed', dismissInput.value);
    });

    // 1. 头部
    var closeBtn = h('button', {
      type: 'button',
      class: 'btn small ghost res-drawer-close',
      'aria-label': '关闭证据面板',
      onclick: function () { closeEvidenceDrawer(); state.tr.selectedId = ''; }
    }, '✕ 关闭');

    var header = h('div', { class: 'res-drawer-head' },
      h('div', { class: 'res-drawer-title-wrap' },
        h('div', { class: 'res-drawer-badges' },
          priorityBadge(item.priority, item.priorityLabel),
          h('span', { class: 'res-status-pill ' + statusCls }, statusCn),
          item.reopened ? h('span', { class: 'res-reopen-pill' }, '新证据重提') : null,
          h('span', { class: 'muted small num' }, '最近活跃 ' + relativeTimeLabel(item.lastActive, data.asOf))
        ),
        h('h2', { class: 'res-drawer-title' }, item.title || item.id)
      ),
      closeBtn
    );

    // 2. 新证据重提 / 老集群新增成员横幅(如有)
    var newMemList = item.newMembers || [];
    var reopenBanner = (item.reopened || (item.newEvidence && item.newEvidence.length) || newMemList.length)
      ? h('div', { class: 'res-reopen-banner' },
          h('strong', null, item.reopened ? '⚡ 已排除线索因新关键证据自动重回待复核：' : '🆕 集群动态更新：'),
          h('span', null, (item.newEvidence || []).join('；') || ('老集群新增 ' + newMemList.length + ' 个关联成员')),
          newMemList.length
            ? h('div', { class: 'small', style: { 'margin-top': '4px' } },
                '新增成员：' + newMemList.map(function (nm) { return (nm.name || shortAddr(nm.address)) + ' (' + shortAddr(nm.address) + ')'; }).join('、'))
            : null
        )
      : null;

    // 3. 三维正交评分面板
    var scorePanel = h('div', { class: 'res-score-3d' },
      scoreMeterNode('异常交易行为分', sc.behaviorScore || 0, (sc.behaviorScore || 0) >= 45 ? 'is-red' : 'is-amber', '对敲、利益转移、盘口骤降、强协同、尾盘大额'),
      scoreMeterNode('钱包关联程度分', sc.linkScore || 0, 'is-purple', '链上直转、共用私人出入金、充提同步、建号接近'),
      scoreMeterNode('证据完整度', sc.evidenceScore || 0, 'is-green', '对手缓存、录制盘口、链上资金与样本轮数覆盖')
    );

    var pureFundingWarn = ((sc.behaviorScore || 0) === 0 && (sc.linkScore || 0) >= 38)
      ? h('div', { class: 'res-pure-fund-note small' },
          '说明：当前仅检测到链上资金关联，未发现异常交易行为重合，已自动降为低优先；同一控制人的多个正常钱包也可能存在资金往来，切勿直接等同于操控。')
      : null;

    // 4. 一键复核操作栏
    var watchBtn = item.status !== 'watching'
      ? h('button', { type: 'button', class: 'btn small primary', onclick: function () { doReview('watching', item.reviewReason || '重点跟踪'); } }, '★ 加入观察中')
      : null;
    var reopenBtn = item.status !== 'pending'
      ? h('button', { type: 'button', class: 'btn small ghost', onclick: function () { doReview('pending', ''); } }, '↺ 恢复待复核')
      : null;
    reviewBtns.push(watchBtn, reopenBtn);
    var actionBar = h('div', { class: 'res-triage-actions' },
      h('div', { class: 'res-triage-btn-row' },
        watchBtn,
        item.status !== 'dismissed'
          ? h('button', {
              type: 'button',
              class: 'btn small',
              onclick: function () {
                dismissOpen = !dismissOpen;
                dismissBox.style.display = dismissOpen ? '' : 'none';
                if (dismissOpen) dismissInput.focus();
              }
            }, '✕ 标记已排除')
          : null,
        reopenBtn,
        item.status !== 'watching'
          ? h('label', { class: 'res-check-lbl small' }, syncCb, '同步加入全局观察列表')
          : null
      ),
      item.reviewReason
        ? h('div', { class: 'muted small' }, '当前复核备注：' + item.reviewReason + (item.reviewedAt ? '（' + fmt.dateTime(item.reviewedAt, tzOffset()) + '）' : ''))
        : null,
      dismissBox
    );

    // 5. 核心异常原因摘要
    var reasonsSec = h('div', { class: 'res-drawer-sec' },
      h('h3', null, '入选核心原因（' + (item.topReasons || []).length + ' 条）'),
      h('ul', { class: 'res-reason-list' }, (item.topReasons || []).map(function (r) {
        return h('li', null, r);
      }))
    );

    // 6. 成员与盈亏汇总（区分核心成员 vs 外围成员 + 集群链上资金流向聚合）
    var ffs = ev.fundingFlowSummary || null;
    var hasFlowSummary = ffs && ((ffs.directTransferCount || 0) > 0 || (ffs.extInUsd || 0) > 0 || (ffs.extOutUsd || 0) > 0);
    var finStrip = h('div', { class: 'res-fin-strip num' },
      h('span', { class: 'res-fin-chip gain' }, '合计盈利 ' + fmt.signed(item.combinedGain || 0)),
      h('span', { class: 'res-fin-chip loss' }, '合计亏损 ' + fmt.signed(item.combinedLoss || 0)),
      h('span', { class: 'res-fin-chip ' + ((item.combinedPnl || 0) >= 0 ? 'gain' : 'loss') }, '净盈亏 ' + fmt.signed(item.combinedPnl || 0)),
      h('span', { class: 'res-fin-chip muted' }, '成交额 ' + fmt.usd(item.combinedVolume || 0, 0)),
      ev.coreCount != null && (sc.behaviorScore || 0) > 0
        ? h('span', { class: 'res-fin-chip muted' }, '核心 ' + ev.coreCount + ' (' + fmt.signed(ev.corePnl || 0) + ') / 外围 ' + (ev.peripheralCount || 0) + (ev.peripheralCount ? ' (' + fmt.signed(ev.peripheralPnl || 0) + ')' : ''))
        : null
    );
    var flowStrip = hasFlowSummary
      ? h('div', { class: 'res-flow-strip num small' },
          h('strong', { class: 'res-clu-fundlbl' }, '集群链上资金流向'),
          (ffs.directTransferCount || 0) > 0
            ? h('span', { class: 'res-clu-funditem' }, '内部直转 $' + Number(ffs.directTransferUsd || 0).toFixed(0) + ' (' + ffs.directTransferCount + ' 笔)')
            : null,
          (ffs.extInUsd || 0) > 0 ? h('span', { class: 'res-clu-funditem gain' }, '外部入金 +$' + Number(ffs.extInUsd || 0).toFixed(0)) : null,
          (ffs.extOutUsd || 0) > 0 ? h('span', { class: 'res-clu-funditem loss' }, '外部出金 -$' + Number(ffs.extOutUsd || 0).toFixed(0)) : null,
          ((ffs.extInUsd || 0) > 0 || (ffs.extOutUsd || 0) > 0)
            ? h('span', { class: 'res-clu-funditem' }, '净外部流向 ' + ((ffs.netExtFlowUsd || 0) >= 0 ? '+$' : '-$') + Math.abs(Number(ffs.netExtFlowUsd || 0)).toFixed(0))
            : null
        )
      : null;

    var isPureFunding = (sc.behaviorScore || 0) === 0;
    var memberNodes = members.map(function (m) {
      var mEvs = (m.memberEvidence || []).slice(0, 4);
      return h('div', { class: 'res-drawer-member' + (m.role === 'peripheral' ? ' is-periph' : '') },
        h('div', { class: 'res-dm-top' },
          h('div', { class: 'res-peer-main' },
            roleBadge(m, isPureFunding),
            marketLink(data.series, '/address/' + m.address, { class: 'res-peer-name', onclick: closeDrawerIfNav }, displayName(m)),
            h('span', { class: 'mono muted small' }, shortAddr(m.address)),
            (m.watched || (PB.watch && PB.watch.has(m.address))) ? h('span', { class: 'topn-watched-tag' }, '已观察') : null
          ),
          h('div', { class: 'res-row-links' },
            marketLink(data.series, '/address/' + m.address, { class: 'btn small res-act-btn', onclick: closeDrawerIfNav }, '画像'),
            PB.link('/anomalies/' + m.address, { class: 'btn small res-act-btn', onclick: closeDrawerIfNav }, '15维诊断')
          )
        ),
        h('div', { class: 'res-dm-meta num small' },
          h('span', { class: (m.pnl || 0) >= 0 ? 'gain' : 'loss' }, '盈亏 ' + fmt.signed(m.pnl || 0)),
          h('span', { class: 'muted' }, (m.rounds || 0) + ' 轮 · 额 ' + fmt.usd(m.volume || 0, 0)),
          m.maxBehaviorScore != null ? h('span', { class: 'muted' }, '行为 ' + m.maxBehaviorScore + ' / 关联 ' + (m.maxLinkScore || 0)) : null,
          m.fundingStatus === 'ok' ? h('span', { class: 'res-ev-chip fund-ok' }, (m.fundingCount || 0) + ' 笔链上流水') : null
        ),
        mEvs.length
          ? h('div', { class: 'res-dm-tags' }, mEvs.map(function (t) {
              return h('span', { class: FUNDING_TAGS[t] ? 'res-ev-chip fund' : 'res-ev-chip beh' }, t);
            }))
          : null
      );
    });

    var membersSec = h('div', { class: 'res-drawer-sec' },
      h('h3', null, item.kind === 'cluster' ? ('集群成员与角色分级（' + members.length + ' 个钱包）') : '主体钱包概览'),
      finStrip,
      flowStrip,
      h('div', { class: 'res-drawer-members' }, memberNodes)
    );

    // 7. 钱包对关系与双钱包深度对比入口(集群)
    var pairsSec = null;
    if (pairs.length) {
      pairsSec = h('div', { class: 'res-drawer-sec' },
        h('h3', null, '钱包对异常关系（' + pairs.length + ' 对）'),
        h('div', { class: 'res-drawer-pairs' }, pairs.slice(0, 8).map(function (p) {
          var dt = p.directTrade || {};
          var chips = [];
          if (dt.rounds > 0) chips.push(h('span', { class: 'res-ev-chip err-chip num' }, '直接互成交 ' + dt.rounds + ' 轮 · ' + fmt.usd(dt.usd || 0, 0) + ' U'));
          if (dt.netEdgeA && Math.abs(dt.netEdgeA) >= 200000000) chips.push(h('span', { class: 'res-ev-chip err-chip num' }, '单向净转 ' + fmt.usd(Math.abs(dt.netEdgeA), 0) + ' U'));
          if (p.sync15Opp > 0 && p.oppSide >= 3) chips.push(h('span', { class: 'res-ev-chip warn-chip num' }, '反向同步 ' + p.sync15Opp + '/' + p.oppSide));
          if (p.overlap > 0) chips.push(h('span', { class: 'res-ev-chip beh num' }, '重合 ' + p.overlap + ' 轮 (J=' + Math.round((p.jaccard || 0) * 100) + '%)'));
          if (p.adjacentSwitches >= 4) chips.push(h('span', { class: 'res-ev-chip beh num' }, '轮换 ' + p.adjacentSwitches + ' 次'));
          var f = p.funding || {};
          if (f.directTransfers && f.directTransfers.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '直转 ' + f.directTransfers.length + ' 笔'));
          if (f.sharedInPeers && f.sharedInPeers.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '共入金 ' + f.sharedInPeers.length));
          if (f.sharedOutPeers && f.sharedOutPeers.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '共归集 ' + f.sharedOutPeers.length));
          if (f.syncedGapsSec && f.syncedGapsSec.length) chips.push(h('span', { class: 'res-ev-chip fund num' }, '同步充提 ' + f.syncedGapsSec.slice(0, 3).map(function (g) { return g + 's'; }).join('/')));
          return h('div', { class: 'res-drawer-pair-row' },
            h('div', { class: 'res-dp-top' },
              h('span', null, h('strong', null, p.aName || shortAddr(p.a)), h('span', { class: 'muted' }, ' ↔ '), h('strong', null, p.bName || shortAddr(p.b))),
              h('div', { class: 'res-row-links' },
                h('span', { class: 'muted small num' }, '行' + (p.behaviorScore || 0) + ' · 关' + (p.linkScore || 0)),
                marketLink(data.series, '/versus?mode=pair&a=' + encodeURIComponent(p.a) + '&b=' + encodeURIComponent(p.b) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
                  { class: 'btn small res-act-btn', onclick: closeDrawerIfNav }, '双钱包对比 →')
              )
            ),
            chips.length ? h('div', { class: 'res-dm-tags' }, chips) : null
          );
        }))
      );
    }

    // 8. 盘口三段骤降 + 基线对比(如有)
    var bookSec = null;
    var bookSummaryNodes = [];
    preds.forEach(function (pr) {
      var mk = pr.markout || {};
      if (mk.bookCoveredRounds > 0 || mk.preDropEvents > 0 || mk.samples > 0) {
        bookSummaryNodes.push(h('div', { class: 'res-book-box num small' },
          h('div', null,
            h('strong', null, displayName(pr) + '：'),
            '吃单前 ≤t0 骤降 ', h('strong', { class: (mk.preDropEvents || 0) > 0 ? 'loss' : '' }, (mk.preDropEvents || 0) + '/' + (mk.bookCoveredRounds || mk.samples || 0) + ' 轮'),
            mk.bookCoverageRate != null ? '（盘口覆盖率 ' + pctStr(mk.bookCoverageRate, 0) + '）' : '',
            mk.baselineSamples > 0 ? ' · 同轮普通钱包基线 ' + pctStr(mk.baselinePreDropRate || 0, 1) + (mk.liftRatio != null ? '（' + mk.liftRatio.toFixed(1) + '×）' : '') : ''
          ),
          h('div', { class: 'muted' },
            '吃单后 +3s/' + signedCents(mk.drift3s) + ' · +5s/' + signedCents(mk.drift5s) + ' · +10s/' + signedCents(mk.drift10s)
            + (mk.duringDropEvents > 0 ? ' · 成交瞬间消耗 ' + mk.duringDropEvents + ' 次（已剔除）' : '')
          )
        ));
      }
    });
    if (bookSummaryNodes.length) {
      bookSec = h('div', { class: 'res-drawer-sec' },
        h('h3', null, '盘口异常与同轮自然基线对比'),
        bookSummaryNodes,
        h('p', { class: 'muted small' }, '注：录制快照仅含各档位聚合深度，无法识别未成交挂单所属钱包，仅作异常线索核验参考。')
      );
    }

    // 9. 异常轮次样本(一键跳轮次明细 + 精准秒盘口回放!)
    var roundsSec = null;
    if (sampleRounds.length) {
      var kindLbl = function (k) {
        if (k === 'opp_sync') return '反向同步';
        if (k === 'same_sync') return '同向同步';
        if (k === 'direct_trade') return '直接互成交';
        if (k === 'sync') return '同步交易';
        return k || '异常轮次';
      };
      roundsSec = h('div', { class: 'res-drawer-sec' },
        h('h3', null, '异常轮次样本（点击直接复盘与回放该秒盘口）'),
        h('div', { class: 'res-sample-rounds' }, sampleRounds.slice(0, 10).map(function (sr) {
          var sec = sr.offsetSec != null ? sr.offsetSec : (sr.tFirst != null ? sr.tFirst : (sr.tA != null ? sr.tA : 0));
          var pairPrefix = sr.pairLabel ? (sr.pairLabel + ' · ') : '';
          var detailTxt = '';
          if (sr.dropPct != null) {
            detailTxt = pairPrefix + (sr.side || '') + ' 前5档 ' + sr.beforeShares + ' → ' + sr.afterShares + ' 份 (-' + sr.dropPct + '%)';
          } else if (sr.directFills > 0) {
            detailTxt = pairPrefix + kindLbl(sr.kind) + ' · 直接互成交 ' + sr.directFills + ' 笔 ' + fmt.usd(sr.directUsd || 0, 0) + ' U';
          } else if (sr.tA != null && sr.tB != null) {
            detailTxt = pairPrefix + kindLbl(sr.kind) + ' · ' + offsetLabel(sr.tA) + ' vs ' + offsetLabel(sr.tB) + ' (差 ' + (sr.gapSec || 0) + 's)';
          } else if (sr.buyUsd != null) {
            detailTxt = '尾盘 ' + offsetLabel(sec) + ' · 买入 ' + fmt.usd(sr.buyUsd, 0) + ' U · 盈亏 ' + fmt.signed(sr.pnl || 0);
          } else if (sr.gainFromMe != null) {
            detailTxt = offsetLabel(sec) + ' · 从我赚走 ' + fmt.signed(sr.gainFromMe);
          }
          return h('div', { class: 'res-sr-row num' },
            h('div', { class: 'res-sr-info' },
              h('span', { class: 'mono' }, fmt.dateTime(sr.start, tzOffset())),
              h('span', { class: 'muted small' }, detailTxt)
            ),
            h('div', { class: 'res-row-links' },
              marketLink(data.series, '/round/' + sr.start, { class: 'btn small res-act-btn', onclick: closeDrawerIfNav }, '轮次明细'),
              marketLink(data.series, '/strategy/' + sr.start + '?at=' + Math.round(sec || 0), { class: 'btn small res-act-btn', onclick: closeDrawerIfNav }, '盘口回放')
            )
          );
        }))
      );
    }

    // 10. 链上资金往来(严格 Point-in-Time < asOf)
    var directTransfers = [];
    pairs.forEach(function (p) {
      var f = p.funding || {};
      (f.directTransfers || []).forEach(function (dt) { directTransfers.push(dt); });
    });
    var fundSec = (fundingHighlights.length || directTransfers.length)
      ? h('div', { class: 'res-drawer-sec' },
          h('h3', null, '链上资金往来（严格截断于 ' + (data.end || '') + ' 日终前）'),
          fundingHighlights.length
            ? h('div', { class: 'res-clu-fundbox' }, fundingHighlights.map(function (txt) { return h('span', { class: 'res-clu-funditem num' }, txt); }))
            : null,
          directTransfers.length
            ? h('div', { class: 'res-sample-rounds' }, directTransfers.slice(0, 8).map(function (dt) {
                return h('div', { class: 'res-sr-row num small' },
                  h('span', { class: 'mono' }, shortAddr(dt.from) + ' → ' + shortAddr(dt.to)),
                  h('strong', null, '$' + Number(dt.amountUsd || 0).toFixed(2)),
                  h('span', { class: 'muted' }, dt.time ? fmt.dateTime(dt.time, tzOffset()) : '')
                );
              }))
            : null
        )
      : null;

    // 11. 历史异常盈利 / 尾盘统计
    var extraSec = (anoms.length || lateList.length)
      ? h('div', { class: 'res-drawer-sec' },
          h('h3', null, '全站异常预警与尾盘大额明细'),
          anoms.map(function (a) {
            return h('div', { class: 'res-sr-row num small' },
              h('span', null, 'L' + (a.level || 1) + ' · ' + (a.reasons || a.strategy || '异常盈利')),
              h('span', { class: 'gain' }, fmt.signed(a.pnl || 0)),
              h('span', { class: 'muted' }, a.triggeredAt ? fmt.dateTime(a.triggeredAt, tzOffset()) : '')
            );
          }),
          lateList.map(function (lw) {
            return h('div', { class: 'res-sr-row num small' },
              h('span', null, '尾盘大额 ' + (lw.lateRounds || 0) + '/' + (lw.totalRounds || 0) + ' 轮'),
              h('span', null, '尾盘买入 ' + fmt.usd(lw.lateBuyUsd || 0, 0)),
              h('span', { class: 'muted' }, '尾盘胜 ' + (lw.lateWins || 0) + ' 轮')
            );
          })
        )
      : null;

    // 12. 复核操作记录
    var histSec = history.length
      ? h('div', { class: 'res-drawer-sec' },
          h('h3', null, '复核操作历史（已持久化至 research.json）'),
          h('div', { class: 'res-hist-list small' }, history.slice().reverse().map(function (hi) {
            var stTxt = hi.status === 'watching' ? '加入观察中' : hi.status === 'dismissed' ? '标记已排除' : '恢复待复核';
            return h('div', { class: 'res-hist-row num' },
              h('span', { class: 'muted' }, hi.at ? fmt.dateTime(hi.at, tzOffset()) : ''),
              h('strong', null, stTxt),
              hi.reason ? h('span', { class: 'muted' }, '· ' + hi.reason) : null
            );
          }))
        )
      : null;

    var drawer = h('aside', {
      class: 'res-drawer',
      role: 'dialog',
      'aria-modal': 'true',
      'aria-label': '可疑线索证据面板'
    },
      header,
      h('div', { class: 'res-drawer-body' },
        reopenBanner,
        scorePanel,
        pureFundingWarn,
        actionBar,
        reasonsSec,
        membersSec,
        pairsSec,
        bookSec,
        roundsSec,
        fundSec,
        extraSec,
        histSec
      )
    );

    var backdrop = h('div', { class: 'res-drawer-backdrop' }, drawer);
    backdrop.addEventListener('click', function (e) {
      if (e.target === backdrop) { closeEvidenceDrawer(); state.tr.selectedId = ''; }
    });
    function onKey(e) {
      if (e.key === 'Escape') { closeEvidenceDrawer(); state.tr.selectedId = ''; }
    }
    function onHash() {
      closeEvidenceDrawer();
      state.tr.selectedId = '';
    }
    document.addEventListener('keydown', onKey);
    window.addEventListener('hashchange', onHash);
    document.body.appendChild(backdrop);
    closeBtn.focus();
    var shut = PB.layer ? PB.layer(function () { closeEvidenceDrawer(); state.tr.selectedId = ''; }) : function () {};    // 后退先关它

    activeDrawerCleanup = function () {
      shut();
      document.removeEventListener('keydown', onKey);
      window.removeEventListener('hashchange', onHash);
      if (backdrop.parentNode) backdrop.parentNode.removeChild(backdrop);
      if (triggerEl && typeof triggerEl.focus === 'function' && document.body.contains(triggerEl)) {
        triggerEl.focus();
      }
    };
  }

  function triageQueryParams(withFunding) {
    var t = state.tr;
    return {
      series: t.series || (PB.meta && PB.meta.series) || '',
      end: t.end || PB.today(),
      days: t.days || 7,
      status: 'all',
      signal: 'all',
      fetchFunding: (withFunding && PB.meta && PB.meta.online) ? 1 : 0
    };
  }

  function applyTriageCtx(ctx) {
    if (!ctx) return;
    if (ctx.params) {
      if (ctx.params.series) state.tr.series = ctx.params.series;
      if (ctx.params.status && ['pending', 'watching', 'dismissed'].indexOf(ctx.params.status) >= 0) {
        state.tr.status = ctx.params.status;
      }
      if (ctx.params.signal) state.tr.signal = ctx.params.signal;
    }
    if (ctx.params && Number(ctx.params.tdays) >= 1) state.tr.days = Math.min(30, Math.floor(Number(ctx.params.tdays)));
    else if (ctx.hasDays && Number(ctx.days) >= 1) state.tr.days = Math.min(30, Number(ctx.days));
    if (ctx.hasEnd && ctx.end) state.tr.end = ctx.end;
  }

  function drawTriage(root, initial, ctx) {
    closeEvidenceDrawer();
    PB.clear(root);
    root.appendChild(PB.researchTabs('triage'));

    var markets = (PB.meta && PB.meta.markets) || [{ series: PB.meta.series, label: PB.meta.label || PB.meta.series }];
    var lastData = (initial && initial.data) || null;
    applyTriageCtx(ctx);
    if (!state.tr.series) state.tr.series = (lastData && lastData.series) || PB.meta.series || (markets[0] && markets[0].series) || '';
    autoEnd(state.tr, ctx);

    var topSlot = h('div', { class: 'res-triage-head' });
    var bodySlot = h('div', { class: 'res-body' });
    root.appendChild(topSlot);
    root.appendChild(bodySlot);
    var reqSeq = 0;

    function filteredItems(data) {
      var all = (data && data.items) || [];
      return all.filter(function (it) {
        return it.status === state.tr.status && itemMatchesSignal(it, state.tr.signal);
      });
    }

    function resetAndReload(withFunding) {
      closeEvidenceDrawer();
      state.tr.selectedId = '';
      lastData = null;
      drawTop(null);
      loadTriage(withFunding);
    }

    function drawTop(data) {
      PB.clear(topSlot);
      var cnt = (data && data.counts) || { pending: 0, watching: 0, dismissed: 0, reopened: 0 };

      // 1. 三状态复核队列标签: 待复核 / 观察中 / 已排除
      var queues = [
        { key: 'pending', label: '待复核', count: cnt.pending || 0, reopened: cnt.reopened || 0 },
        { key: 'watching', label: '观察中', count: cnt.watching || 0, reopened: 0 },
        { key: 'dismissed', label: '已排除', count: cnt.dismissed || 0, reopened: 0 }
      ];
      var queueBar = h('div', { class: 'res-triage-queues', role: 'tablist', 'aria-label': '线索复核队列' },
        queues.map(function (q) {
          var active = state.tr.status === q.key;
          return h('button', {
            type: 'button',
            role: 'tab',
            'aria-selected': active ? 'true' : 'false',
            class: 'res-queue-tab is-' + q.key + (active ? ' active' : ''),
            'data-queue': q.key,
            onclick: function () {
              state.tr.status = q.key;
              drawTop(lastData);
              if (lastData) drawList(lastData);
            }
          },
            h('span', { class: 'res-queue-lbl' }, q.label),
            h('span', { class: 'res-queue-cnt num' }, String(q.count)),
            q.reopened > 0 ? h('span', { class: 'res-reopen-mini num', title: '有 ' + q.reopened + ' 条曾排除的线索出现新关键证据并自动重提' }, '+' + q.reopened + ' 重提') : null
          );
        })
      );

      // 2. 单行极简筛选条: 市场 ▾ | 近N天 ▾ | 全部线索 ▾ | 高级选项 ▾
      var marketSel = h('select', { 'aria-label': '选择市场', class: 'res-triage-sel' });
      markets.forEach(function (m) {
        marketSel.appendChild(h('option', { value: m.series, selected: m.series === state.tr.series ? true : null }, m.label || m.series));
      });
      marketSel.addEventListener('change', function () { state.tr.series = marketSel.value; resetAndReload(false); });

      var daySel = h('select', { 'aria-label': '统计天数', class: 'res-triage-sel' },
        [1, 7, 14, 30].map(function (d) {
          return h('option', { value: String(d), selected: state.tr.days === d ? true : null }, d === 1 ? '仅截止日 (1天)' : ('近 ' + d + ' 天'));
        })
      );
      daySel.addEventListener('change', function () { state.tr.days = Number(daySel.value) || 7; resetAndReload(false); });

      var sigKnown = SIGNAL_FILTERS.some(function (sf) { return sf.key === state.tr.signal; });
      var sigOpts = SIGNAL_FILTERS.map(function (sf) {
        return h('option', { value: sf.key, selected: state.tr.signal === sf.key ? true : null }, sf.label);
      });
      if (!sigKnown && state.tr.signal) {
        var matchedRule = ((data && data.ruleStats) || []).filter(function (rs) { return rs.code === state.tr.signal; })[0];
        var ruleLabel = (matchedRule && matchedRule.label) || state.tr.signal;
        sigOpts.push(h('option', { value: state.tr.signal, selected: true }, '指定规则：' + ruleLabel));
      }
      var sigSel = h('select', { 'aria-label': '按异常类型筛选', class: 'res-triage-sel' }, sigOpts);
      sigSel.addEventListener('change', function () {
        state.tr.signal = sigSel.value;
        drawTop(lastData);
        if (lastData) drawList(lastData);
      });

      var advBtn = h('button', {
        type: 'button',
        class: 'btn small ghost res-adv-toggle',
        'aria-expanded': state.tr.showAdv ? 'true' : 'false',
        onclick: function () { state.tr.showAdv = !state.tr.showAdv; drawTop(lastData); }
      }, state.tr.showAdv ? '收起高级选项 ▴' : '高级选项 ▾');

      var filterBar = h('div', { class: 'res-triage-bar' },
        marketSel,
        daySel,
        sigSel,
        advBtn
      );

      // 3. 默认折叠的高级参数区（截止日期回看 / 单次链上充提刷新 / CSV 导出 / 刷新）
      var advPanel = null;
      if (state.tr.showAdv) {
        var endIn = h('input', { type: 'date', value: state.tr.end, 'aria-label': '历史回看截止日期' });
        endIn.addEventListener('change', function () { if (endIn.value) { state.tr.end = endIn.value; state.tr.endPicked = true; resetAndReload(false); } });

        var online = !!(PB.meta && PB.meta.online);
        var fundCb = h('input', {
          type: 'checkbox',
          checked: (state.tr.fetchFunding && online) ? true : null,
          disabled: online ? null : true
        });
        fundCb.addEventListener('change', function () { state.tr.fetchFunding = fundCb.checked; });

        var visibleItems = filteredItems(data);
        var lowPureItems = (state.tr.status === 'pending' ? visibleItems : []).filter(function (it) {
          return it.priority === 'low' && ((it.scores && it.scores.behaviorScore) || 0) === 0;
        });
        var cov = (data && data.coverage) || {};
        var rescanBtn = h('button', {
          type: 'button',
          class: 'btn small primary',
          onclick: function () {
            var wantFund = !!(state.tr.fetchFunding && online);
            // 单次生效: 触发后自动复位，避免后续复核/切页反复打 Etherscan 外部接口
            state.tr.fetchFunding = false;
            resetAndReload(wantFund);
          }
        }, '重新扫描');
        var batchDismissBtn = null;
        if (lowPureItems.length > 0) {
          batchDismissBtn = h('button', {
            type: 'button',
            class: 'btn small',
            title: '将当前列表里所有「低优先、0 异常行为」的纯资金关联线索一键归入已排除（若日后出现异常交易会自动重提）',
            onclick: function () {
              if (batchDismissBtn.disabled) return;
              batchDismissBtn.disabled = true;
              batchDismissBtn.textContent = '批量排除中…';
              var chain = Promise.resolve();
              var done = 0, failed = 0, lastErr = null;
              lowPureItems.forEach(function (it) {
                chain = chain.then(function () {
                  var sc = it.scores || {};
                  return PB.source.saveResearchReview({
                    id: it.id,
                    kind: it.kind,
                    addresses: it.addresses || [],
                    status: 'dismissed',
                    reason: '仅资金关联暂不跟踪',
                    snapshotBehaviorScore: sc.behaviorScore || 0,
                    snapshotEvidenceCodes: (it.signalCodes || []).filter(function (c) { return c !== 'new_cluster_member'; })
                  }).then(function () {
                    done++;
                  }, function (err) {
                    failed++;
                    lastErr = err;
                  });
                });
              });
              chain.then(function () {
                if (failed === 0) {
                  PB.toast('已批量排除 ' + done + ' 条低优先纯资金关联线索');
                } else if (done > 0) {
                  PB.toast('批量排除完成：成功 ' + done + ' 条，失败 ' + failed + ' 条', 'bad');
                } else {
                  PB.toast('批量排除失败：' + ((lastErr && lastErr.message) || String(lastErr || '请求失败')), 'bad');
                }
                if (bodySlot.isConnected) loadTriage(false);
              });
            }
          }, '批量排除纯资金线索 (' + lowPureItems.length + ')');
        }
        advPanel = h('div', { class: 'res-triage-adv' },
          h('label', { class: 'res-inline-lbl' }, '历史截止日', endIn),
          h('label', { class: 'res-check-lbl' + (online ? '' : ' muted') }, fundCb, online ? '本次刷新链上充提 (≤12个)' : '链上充提刷新 (离线禁用)'),
          rescanBtn,
          h('button', {
            type: 'button',
            class: 'btn small',
            disabled: visibleItems.length === 0 ? true : null,
            onclick: function () { if (lastData) exportTriageCsv(lastData, filteredItems(lastData)); }
          }, '导出当前队列 CSV'),
          batchDismissBtn,
          !cov.myAddressConfigured
            ? PB.link('/research?tab=predators', { class: 'btn small ghost' }, '去配置我的地址（开启吃单毒流与盘口骤降）')
            : null
        );
      }

      topSlot.appendChild(h('div', { class: 'card res-triage-ctrl' }, queueBar, filterBar, advPanel));
    }

    function openItem(data, item, triggerEl) {
      state.tr.selectedId = item.id;
      openEvidenceDrawer(data, item, triggerEl, function () { if (bodySlot.isConnected) loadTriage(false); });
    }

    function drawList(data) {
      PB.clear(bodySlot);
      if (!data) return;
      (data.items || []).forEach(function (it) { seedKnownNames(it.members || []); });

      var items = filteredItems(data);
      var cov = data.coverage || {};
      var fc = cov.funding || {};

      // 精简一行覆盖与防未来泄露提示条
      bodySlot.appendChild(h('div', { class: 'res-triage-meta muted small num' },
        h('span', null,
          (data.marketLabel || data.series) + ' · ' + (data.start || '') + ' ~ ' + (data.end || '')
          + ' · 已扫描 ' + (cov.scannedWallets || 0) + ' 钱包'
          + (cov.bookAvailable ? (' · 已录盘口 ' + (cov.bookMatchedRounds || 0) + ' 轮') : '')
          + (fc.excludedFuture > 0 ? (' · 已滤除 ' + fc.excludedFuture + ' 条截止日后未来转账') : '')
        ),
        h('span', { class: 'res-triage-guard' }, '仅看板复核存档 · 不发 TG 私信')
      ));

      if (!items.length) {
        var emptyMsg = state.tr.status === 'pending'
          ? '当前筛选条件下没有待复核的可疑线索。可尝试延长天数、切换市场，或在「我的亏损对手」中配置自己的地址以开启盘口骤降检测。'
          : state.tr.status === 'watching'
            ? '「观察中」队列暂无线索。点击任意待复核线索进入证据面板，即可一键加入观察中。'
            : '「已排除」队列暂无记录。';
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'empty' }, emptyMsg),
          state.tr.signal !== 'all'
            ? h('div', { style: { 'text-align': 'center', 'padding-bottom': '10px' } },
                h('button', { type: 'button', class: 'btn small', onclick: function () { state.tr.signal = 'all'; drawTop(data); drawList(data); } }, '重置线索筛选'))
            : null
        ));
        return;
      }

      // 1) 桌面端 6 列极简核心表 (优先级 / 钱包或集群 / 核心异常 / 命中轮次 / 最近出现 / 查看证据)
      var cols = [
        {
          key: 'priority',
          title: '优先级',
          align: 'left',
          cls: 'nowrap',
          cell: function (it) {
            return h('div', { class: 'res-triage-prio-cell' },
              priorityBadge(it.priority, it.priorityLabel),
              it.reopened ? h('span', { class: 'res-reopen-pill' }, '新证据') : null,
              (it.newMembers && it.newMembers.length) ? h('span', { class: 'res-new-member-pill' }, '+' + it.newMembers.length + '新成员') : null
            );
          }
        },
        {
          key: 'title',
          title: '钱包 / 集群',
          align: 'left',
          cell: function (it) {
            var ev = it.evidence || {};
            var sc = it.scores || {};
            var sub = it.kind === 'cluster'
              ? ((sc.behaviorScore || 0) === 0
                  ? ('纯资金关联 ' + (it.addresses || []).length + ' 人')
                  : ('集群 ' + (it.addresses || []).length + ' 人' + (ev.coreCount != null ? '（核心 ' + ev.coreCount + (ev.peripheralCount ? ' / 外围 ' + ev.peripheralCount : '') + '）' : '')))
              : shortAddr((it.addresses && it.addresses[0]) || '');
            return h('div', { class: 'res-triage-who' },
              h('div', { class: 'res-triage-who-title' },
                h('strong', null, it.title || it.id),
                it.kind === 'wallet' && (it.watched || (PB.watch && PB.watch.has(it.addresses && it.addresses[0])))
                  ? h('span', { class: 'topn-watched-tag' }, '已观察')
                  : null
              ),
              h('div', { class: 'muted small num' }, sub + ' · 行为 ' + (sc.behaviorScore || 0) + ' / 关联 ' + (sc.linkScore || 0))
            );
          }
        },
        {
          key: 'topReasons',
          title: '核心异常',
          align: 'left',
          cell: function (it) {
            return h('div', { class: 'res-triage-reasons' },
              (it.topReasons || []).slice(0, 3).map(function (r, idx) {
                return h('div', { class: 'res-triage-reason-line' + (idx === 0 ? ' is-lead' : '') }, r);
              }),
              it.reviewReason && state.tr.status !== 'pending'
                ? h('div', { class: 'muted small' }, '备注：' + it.reviewReason)
                : null
            );
          }
        },
        {
          key: 'hitRounds',
          title: '命中轮次',
          align: 'right',
          cls: 'nowrap',
          cell: function (it) {
            if (!it.totalRounds && !it.hitRounds) return h('span', { class: 'muted num' }, '—');
            return h('strong', { class: 'num' }, (it.hitRounds || 0) + '/' + (it.totalRounds || it.hitRounds || 0));
          }
        },
        {
          key: 'lastActive',
          title: '最近出现',
          align: 'right',
          cls: 'nowrap',
          cell: function (it) {
            return h('span', {
              class: 'num muted small',
              title: it.lastActive ? fmt.dateTime(it.lastActive, tzOffset()) : ''
            }, relativeTimeLabel(it.lastActive, data.asOf));
          }
        },
        {
          key: '_op',
          title: '操作',
          align: 'right',
          cls: 'nowrap',
          cell: function (it) {
            var btn = h('button', {
              type: 'button',
              class: 'btn small primary res-ev-open-btn',
              onclick: function (e) {
                e.stopPropagation();
                openItem(data, it, btn);
              }
            }, '查看证据');
            return btn;
          }
        }
      ];

      bodySlot.appendChild(h('div', { class: 'card res-table-card res-triage-desktop' },
        ui.table({
          columns: cols,
          rows: items,
          stickyHead: true,
          onRow: function (it, e) { openItem(data, it, e && e.currentTarget); },
          rowClass: function (it) { return it.reopened ? 'res-row-reopened' : ''; }
        })
      ));

      // 2) 手机端原生卡片流 (<=640px 自动替代宽表，首张卡片在首屏立即可见可点!)
      var cards = h('div', { class: 'res-triage-cards' }, items.map(function (it) {
        var sc = it.scores || {};
        var hitTxt = (!it.totalRounds && !it.hitRounds) ? '仅资金关联' : ('命中 ' + (it.hitRounds || 0) + '/' + (it.totalRounds || it.hitRounds || 0) + ' 轮');
        var evBtn = h('button', {
          type: 'button',
          class: 'btn small primary',
          onclick: function () { openItem(data, it, evBtn); }
        }, '查看证据');
        var cardOps = [evBtn];
        function mkCardAction(label, cls, nextSt, reason, syncW) {
          var b = h('button', {
            type: 'button',
            class: cls,
            onclick: function () {
              if (b.disabled) return;
              b.disabled = true;
              submitReviewAction(data, it, nextSt, reason, syncW, function () {
                if (bodySlot.isConnected) loadTriage(false);
              }).then(function () { b.disabled = false; }, function () { b.disabled = false; });
            }
          }, label);
          return b;
        }
        if (it.status !== 'watching') cardOps.push(mkCardAction('观察', 'btn small', 'watching', '重点跟踪', true));
        if (it.status !== 'dismissed') cardOps.push(mkCardAction('排除', 'btn small ghost', 'dismissed', '', false));
        else cardOps.push(mkCardAction('恢复待复核', 'btn small ghost', 'pending', '', false));
        return h('article', { class: 'card res-triage-card is-' + (it.priority || 'low') + (it.reopened ? ' is-reopened' : '') },
          h('div', { class: 'res-tc-top' },
            h('div', { class: 'res-tc-badges' },
              priorityBadge(it.priority, it.priorityLabel),
              it.reopened ? h('span', { class: 'res-reopen-pill' }, '新证据') : null,
              (it.newMembers && it.newMembers.length) ? h('span', { class: 'res-new-member-pill' }, '+' + it.newMembers.length + '新成员') : null
            ),
            h('span', { class: 'muted small num' }, relativeTimeLabel(it.lastActive, data.asOf))
          ),
          h('div', { class: 'res-tc-title' }, it.title || it.id),
          h('div', { class: 'res-tc-sub muted small num' }, hitTxt + ' · 行为 ' + (sc.behaviorScore || 0) + ' / 关联 ' + (sc.linkScore || 0)),
          h('div', { class: 'res-tc-reasons' }, (it.topReasons || []).slice(0, 3).map(function (r) {
            return h('div', { class: 'res-triage-reason-line' }, r);
          })),
          h('div', { class: 'res-tc-ops' }, cardOps)
        );
      }));
      bodySlot.appendChild(cards);

      // 若此前打开的抽屉仍在当前数据里，保持刷新连贯
      if (state.tr.selectedId) {
        var found = (data.items || []).filter(function (x) { return x.id === state.tr.selectedId; })[0];
        if (!found) state.tr.selectedId = '';
      }
    }

    function loadTriage(withFunding) {
      var seq = ++reqSeq;
      if (!lastData) {
        PB.clear(bodySlot);
        bodySlot.appendChild(h('p', { class: 'empty' }, '正在扫描全市场可疑钱包、对敲与集群线索…'));
      }
      PB.source.suspicious(triageQueryParams(withFunding === true)).then(function (res) {
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        lastData = res;
        drawTop(res);
        drawList(res);
      }, function (err) {
        if (!bodySlot.isConnected || seq !== reqSeq) return;
        lastData = null;
        drawTop(null);
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载可疑钱包发现队列失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: function () { loadTriage(false); } }, '重试')
        ));
      });
    }

    activeResearchRepaint = function () {
      if (!bodySlot.isConnected || !lastData) return;
      drawList(lastData);
    };

    drawTop(lastData);
    if (lastData) drawList(lastData);
    else loadTriage(false);
  }

  PB.views.research = {
    title: '钱包研究',
    usesRange: false,
    ownsRefresh: true,
    repaint: function () {
      if (document.querySelector('.res-drawer-backdrop')) {
        deferredResearchRepaint = true;
        return true;
      }
      var active = document.activeElement;
      if (active && (/^(INPUT|TEXTAREA|SELECT)$/.test(active.tagName) || active.isContentEditable)) return true;
      if (activeResearchRepaint) {
        activeResearchRepaint();
        return true;
      }
      return true;
    },
    load: function (ctx) {
      closeEvidenceDrawer();
      var tab = (ctx && ctx.params && ctx.params.tab) || 'triage';
      state.tab = tab;
      if (tab === 'anomalies') return Promise.resolve({ tab: 'anomalies' });
      if (tab === 'postalert') {
        var paReq = PB.source.postAlert({ days: state.pa.days, level: state.pa.level, rule: state.pa.rule });
        var suspReq = PB.source.suspicious({
          series: state.tr.series || (PB.meta && PB.meta.series) || '',
          end: PB.today(),
          days: Math.min(30, state.pa.days || 14),
          status: 'all',
          signal: 'all',
          fetchFunding: 0
        }).catch(function () { return null; });
        return Promise.all([paReq, suspReq]).then(function (pair) {
          return { tab: 'postalert', data: pair[0], susp: pair[1] };
        });
      }
      if (tab === 'clusters') {
        if (!state.clu.series) state.clu.series = (ctx && ctx.params && ctx.params.series) || PB.meta.series || '';
        autoEnd(state.clu, ctx);
        return PB.source.clusters(cluPayload()).then(function (data) {
          return { tab: 'clusters', data: data };
        });
      }
      if (tab === 'predators') {
        if (ctx && ctx.params && ctx.params.address && PB.isAddress(ctx.params.address)) {
          state.address = ctx.params.address;
        }
        return PB.source.researchConfig().then(function (cfg) {
          var addr = state.address || (cfg && cfg.myAddresses && cfg.myAddresses[0]) || '';
          var series = (ctx && ctx.params && ctx.params.series) || state.series || (cfg && cfg.defaultSeries) || PB.meta.series || '';
          autoEnd(state, ctx);
          var end = state.end;
          var days = state.days || (cfg && cfg.defaultDays) || 14;
          return PB.source.predators({ address: addr, series: series, end: end, days: days, fetch: 0 }).then(function (data) {
            return { tab: 'predators', config: cfg, data: data };
          });
        });
      }
      if (tab === 'smartmoney') {
        if (ctx && ctx.params && ctx.params.type && ['steady', 'direction', 'reversal', 'newburst'].indexOf(ctx.params.type) >= 0) {
          if (state.sm.type !== ctx.params.type) resetSmDefaults(ctx.params.type);
        }
        autoEnd(state.sm, ctx);
        return PB.source.smartMoney(smQueryParams()).then(function (data) {
          return { tab: 'smartmoney', data: data };
        });
      }
      // 默认首页: 疑似操控钱包发现中心 (triage)
      applyTriageCtx(ctx);
      if (!state.tr.series) state.tr.series = PB.meta.series || '';
      autoEnd(state.tr, ctx);
      return PB.source.suspicious(triageQueryParams(false)).then(function (data) {
        return { tab: 'triage', data: data };
      });
    },
    draw: function (root, loaded, ctx) {
      closeEvidenceDrawer();
      activeResearchRepaint = null;
      deferredResearchRepaint = false;
      var tab = (loaded && loaded.tab) || 'triage';
      if (tab === 'anomalies') { PB.go('/anomalies'); return; }
      if (tab === 'predators') { drawPredators(root, loaded, ctx); return; }
      if (tab === 'clusters') { drawClusters(root, loaded, ctx); return; }
      if (tab === 'postalert') { drawPostAlert(root, loaded); return; }
      if (tab === 'smartmoney') { drawSmartMoney(root, loaded, ctx); return; }
      drawTriage(root, loaded, ctx);
    }
  };
})();
