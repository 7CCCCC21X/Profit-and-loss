// 钱包研究统一中心:
// - 共享子标签挂载于「钱包研究」(#/research) 与「异常盈利榜」(#/anomalies) 顶部
// - 阶段 2: 我的亏损对手反查 / 疑似毒流与盘口异动检测 (#/research?tab=predators)
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var WATCH_LIMIT = 300;
  var state = {
    tab: 'smartmoney',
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
    // 阶段 3A: 聪明钱 4 类分榜状态
    sm: {
      type: 'steady',
      scope: 'all',
      days: 14,
      end: '',
      minDays: 7,
      minWinDayPct: 70,
      requireExTop3: true,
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
      dir: 'desc'
    },
    // 阶段 4: 批量钱包集群发现状态
    clu: {
      seed: 'top',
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

  // 共享 5 模块子导航: 挂在「钱包研究」(#/research) 与「异常盈利榜」(#/anomalies) 顶部
  PB.researchTabs = function (activeKey) {
    var tabs = [
      { key: 'smartmoney', label: '聪明钱榜', desc: '稳定盈利 / 方向预测 / 低价反转 / 新号爆发 4 类筛选', href: '/research?tab=smartmoney' },
      { key: 'anomalies', label: '异常盈利榜', desc: '全站 10 窗口异动与 6 条特殊策略（仅看板存档）', href: '/anomalies' },
      { key: 'predators', label: '我的亏损对手', desc: '反查持续吃我挂单的毒流、档位与盘口异动', href: '/research?tab=predators' },
      { key: 'clusters', label: '钱包集群榜', desc: '≤50 钱包行为同步 + 链上资金共源 / 同步充提聚类', href: '/research?tab=clusters' },
      { key: 'postalert', label: '报警后追踪', desc: '检验异常报警后 +1h / +6h / +24h / +7d 真实延续收益', href: '/research?tab=postalert' }
    ];
    var nav = h('div', { class: 'res-tabs-list', role: 'tablist', 'aria-label': '钱包研究模块' });
    var activeDesc = '';
    tabs.forEach(function (t) {
      var active = t.key === activeKey;
      if (active) activeDesc = t.desc;
      nav.appendChild(PB.link(t.href, {
        class: 'res-tab' + (active ? ' active' : ''),
        'data-mod': t.key,
        role: 'tab',
        'aria-selected': active ? 'true' : 'false',
        title: t.desc
      }, h('span', { class: 'res-tab-dot is-' + t.key, 'aria-hidden': 'true' }), t.label));
    });
    return h('div', { class: 'res-tabs', 'data-active': activeKey },
      nav,
      activeDesc ? h('span', { class: 'res-tabs-desc muted small' }, activeDesc) : null
    );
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
    if (series && PB.meta && PB.meta.series && series !== PB.meta.series) {
      var merged = Object.assign({ href: '?market=' + encodeURIComponent(series) + '#' + path }, attrs || {});
      return h.apply(null, ['a', merged].concat(children));
    }
    return PB.link.apply(null, [path, attrs || {}].concat(children));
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

  function batchWatchSelected(addresses, noteText, itemLabel, onDone) {
    if (!addresses.length) return;
    var noun = itemLabel || '钱包';
    if (!PB.watch || PB.watch.pending) { PB.toast('正在读取观察列表，请稍候再试', 'bad'); return; }
    if (PB.watch.failed) { PB.toast('观察列表未读出，为避免覆盖已有数据暂不能导入', 'bad'); return; }
    var newCount = addresses.filter(function (a) { return !PB.watch.has(a); }).length;
    if (PB.watch.items.length + newCount > WATCH_LIMIT) {
      var left = Math.max(0, WATCH_LIMIT - PB.watch.items.length);
      PB.toast('超出观察列表 300 个上限，当前最多还能新增 ' + left + ' 个', 'bad');
      return;
    }
    var entries = addresses.map(function (addr) {
      return { address: addr, note: noteText || '钱包研究', keepNote: true };
    });
    var res = PB.watch.merge(entries);
    if (!res) return;
    res.saved.then(function (ok) {
      if (!ok && (res.added || res.updated)) return;
      PB.toast(res.added ? '已将 ' + res.added + ' 个新' + noun + '加入观察列表' : '所选' + noun + '均已在观察列表中');
      if (onDone) onDone();
    }, function (err) {
      PB.toast('加入观察列表失败: ' + ((err && err.message) || String(err)), 'bad');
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
      h('h3', null, '吃单后行情漂移（Markout）与盘口大额深度骤降紧随'),
      mk && (mk.samples > 0 || mk.depthDropEvents > 0)
        ? h('div', null,
            h('div', { class: 'res-mk-strip' },
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+1s 均漂移'), h('strong', { class: 'num ' + ((mk.drift1s || 0) > 0.25 ? 'loss' : '') }, signedCents(mk.drift1s))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+3s 均漂移 / 同向率'), h('strong', { class: 'num ' + ((mk.drift3s || 0) > 0.5 ? 'loss' : '') }, signedCents(mk.drift3s) + ' · ' + pctStr(mk.fav3sRate, 0))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+5s 均漂移 / 同向率'), h('strong', { class: 'num ' + ((mk.drift5s || 0) > 0.8 ? 'loss' : '') }, signedCents(mk.drift5s) + ' · ' + pctStr(mk.fav5sRate, 0))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '+10s 均漂移 / 同向率'), h('strong', { class: 'num ' + ((mk.drift10s || 0) > 1.0 ? 'loss' : '') }, signedCents(mk.drift10s) + ' · ' + pctStr(mk.fav10sRate, 0))),
              h('div', { class: 'res-mk-item' }, h('span', { class: 'muted' }, '深度骤降紧随吃单'), h('strong', { class: 'num ' + (mk.depthDropEvents > 0 ? 'loss' : '') }, (mk.depthDropEvents || 0) + ' 次（盘口样本 ' + (mk.samples || 0) + ' 轮）'))
            ),
            mk.depthDropSamples && mk.depthDropSamples.length
              ? h('div', { class: 'res-drop-list' },
                  h('div', { class: 'muted small' }, '大额深度骤降样本（吃单前 5s 内前 5 档挂单量骤降 ≥40% 且 ≥500 份）：'),
                  mk.depthDropSamples.map(function (ev) {
                    return h('div', { class: 'res-drop-row num' },
                      marketLink(data.series, '/round/' + ev.start, { class: 'mono' }, fmt.dateTime(ev.start, tzOffset())),
                      ' · ' + offsetLabel(ev.offsetSec) + ' · ' + ev.side + ' ' + ev.beforeShares + ' → ' + ev.afterShares + ' 份 (-' + ev.dropPct + '%)'
                    );
                  })
                )
              : null
          )
        : h('p', { class: 'muted small' }, data.book && data.book.available
            ? '该对手相遇轮次暂无命中的录制订单簿帧，或本轮无明确净方向。'
            : '当前市场尚未开启订单簿录制（启动时启用 --record 后即可自动核算吃单后 +1/+3/+5/+10s 漂移与深度骤降）。')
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
    if (!state.end) state.end = (lastData && lastData.end) || (ctx && ctx.end) || PB.today();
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
        if (endInput.value) { state.end = endInput.value; loadData(false); }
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
          if (key === 'drift5s') return (r.markout && r.markout.drift5s != null) ? r.markout.drift5s : -999;
          if (key === 'depthDropEvents') return (r.markout && r.markout.depthDropEvents) || 0;
          if (key === 'shareOfPeerPnl') return r.shareOfPeerPnl != null ? r.shareOfPeerPnl : -1;
          return r[key] != null ? r[key] : -1e18;
        };
        var d = (val(a) - val(b)) * mul;
        return d !== 0 ? d : (b.gainFromMe - a.gainFromMe);
      });
      return rows;
    }

    function drawResult(data) {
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

      var selectedList = Object.keys(state.checked).filter(function (k) { return state.checked[k]; });
      bodySlot.appendChild(h('div', { class: 'res-table-bar' },
        h('span', { class: 'muted small' }, '共 ' + rows.length + ' 个对手（点击任意行展开吃单时间、Markout 与逐轮详情）'),
        h('div', { class: 'res-table-ops' },
          h('button', {
            type: 'button', class: 'btn small',
            disabled: selectedList.length === 0 ? true : null,
            onclick: function () { batchWatchSelected(selectedList, '亏损对手反查 · ' + (data.marketLabel || data.series), '对手', function () { loadData(false); }); }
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
                onclick: function () {
                  state.selectedPeer = isOpen ? '' : r.address;
                  drawResult(data);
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
            drawResult(data);
          },
          onRow: function (r) {
            state.selectedPeer = (state.selectedPeer && state.selectedPeer.toLowerCase() === r.address.toLowerCase()) ? '' : r.address;
            drawResult(data);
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
          bodySlot.appendChild(renderDetailPanel(data, found, function () { state.selectedPeer = ''; drawResult(data); }));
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
        if (seq !== reqSeq) return;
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
        if (seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: function () { loadData(false); } }, '重试')
        ));
      });
    }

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
      'ROI', '活跃天数', '盈利天数', '盈利日占比', '总轮数', '胜率', '方向胜率', '价格优势(胜率-均买价)',
      '均买价', '吃单占比', '最大回撤(U)', '成交额(U)', '账龄(小时)', 'API标记', '已在观察列表'
    ];
    var typeMeta = SM_TYPES.filter(function (x) { return x.key === data.type; })[0];
    var notes = [
      ['报表', '钱包研究 - 聪明钱分榜 (' + (typeMeta ? typeMeta.label : data.type) + ')'],
      ['范围', (data.scopeLabel || data.scope) + ' | ' + (data.start || '') + ' ~ ' + (data.end || '') + ' (' + data.days + '天, 有效 ' + data.validDays + ' 天)']
    ];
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
        (r.watched || (PB.watch && PB.watch.has(r.address))) ? '是' : '否'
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
    if (!state.sm.end) state.sm.end = (lastData && lastData.end) || (ctx && ctx.end) || PB.today();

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
      endIn.addEventListener('change', function () { if (endIn.value) { state.sm.end = endIn.value; loadSm(); } });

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
        h('button', { type: 'button', class: 'btn small', onclick: function () { resetSmDefaults(state.sm.type); drawControls(counts); loadSm(); } }, '恢复建议参数')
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
        paramRow.appendChild(h('span', { class: 'muted small' }, '且要求 方向胜率 − 买入均价 > 0（扣成本后仍有真实优势）'));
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
      var selected = Object.keys(state.sm.checked).filter(function (k) { return state.sm.checked[k]; });
      var singleSeries = (data.scope && data.scope !== 'all' && data.scope.indexOf('asset:') !== 0) ? data.scope : '';

      // 概览提示条(结构化统计胶囊, 一眼看清样本覆盖与筛选入围数)
      var ageCov = data.newBurstAgeCoverage || {};
      bodySlot.appendChild(h('div', { class: 'res-cov-bar is-cat-' + (data.type || 'steady') },
        h('div', { class: 'res-cov-main' },
          h('span', { class: 'res-cat-dot is-' + (data.type || 'steady'), 'aria-hidden': 'true' }),
          h('strong', null, typeMeta ? typeMeta.label : ''),
          h('span', { class: 'res-stat-chip' }, (data.scopeLabel || data.scope) + ' · ' + (data.start || '') + ' ~ ' + (data.end || '')),
          h('span', { class: 'res-stat-chip num' }, '有效 ' + data.validDays + '/' + data.days + ' 天'),
          h('span', { class: 'res-stat-chip num' }, '扫描 ' + fmt.int(data.totalWalletsScanned || 0) + ' 个'),
          h('span', { class: 'res-stat-chip is-hi num' }, '入围 ' + fmt.int(data.matchedTotal || 0) + ' 个')
        ),
        data.exTop3TimedOut
          ? h('span', { class: 'warn small' }, '全站跨期轮次过多，「剔除最赚3轮」本次超时未核算（可缩小范围或天数）')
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
          title: '方向胜率 / 优势',
          sort: true,
          align: 'right',
          cell: function (r) {
            return h('div', { class: 'num' },
              h('div', null, pctStr(r.dirRate, 1) + ' ', h('span', { class: 'muted small' }, '(' + r.dirRounds + ')')),
              h('div', { class: 'small ' + ((r.priceEdge || 0) > 0 ? 'gain' : 'muted') }, r.priceEdge != null ? '优势 ' + fmt.signedPct(r.priceEdge, 1) : '–')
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
      PB.source.smartMoney(smQueryParams()).then(function (res) {
        if (seq !== reqSeq) return;
        lastData = res;
        drawControls(res.counts);
        drawResult(res);
      }, function (err) {
        if (seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载聪明钱榜失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: loadSm }, '重试')
        ));
      });
    }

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

  function drawPostAlert(root, initial) {
    PB.clear(root);
    root.appendChild(PB.researchTabs('postalert'));

    var lastData = (initial && initial.data) || null;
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
      var lvlSel = h('select', { 'aria-label': '报警等级筛选' },
        h('option', { value: '', selected: state.pa.level === '' ? true : null }, '全部等级'),
        h('option', { value: '3', selected: state.pa.level === '3' ? true : null }, '🔴 三级预警'),
        h('option', { value: '2', selected: state.pa.level === '2' ? true : null }, '🟠 二级预警'),
        h('option', { value: '1', selected: state.pa.level === '1' ? true : null }, '🟡 一级预警')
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
        h('span', { class: 'muted small' }, '报警回溯：'),
        dayPills,
        lvlSel,
        ruleIn,
        h('button', { type: 'button', class: 'btn primary small', onclick: function () { state.pa.rule = ruleIn.value.trim(); loadPa(); } }, '筛选'),
        state.pa.rule ? h('button', { type: 'button', class: 'btn small ghost', onclick: function () { state.pa.rule = ''; drawControls(); loadPa(); } }, '清空规则筛选') : null
      ));
    }

    function drawResult(data) {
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
              return h('div', { class: 'res-peer-cell' },
                h('div', { class: 'res-peer-main' },
                  PB.link('/anomalies/' + r.address, { class: 'res-peer-name' }, displayName(r)),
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

      if (data.note) bodySlot.appendChild(h('p', { class: 'muted small res-disclaimer' }, '统计口径：' + data.note));
    }

    function loadPa() {
      var seq = ++reqSeq;
      if (!lastData) {
        PB.clear(bodySlot);
        bodySlot.appendChild(h('p', { class: 'empty' }, '正在计算各报警后续 +1h / +6h / +24h / +7d 收益…'));
      }
      PB.source.postAlert({ days: state.pa.days, level: state.pa.level, rule: state.pa.rule }).then(function (res) {
        if (seq !== reqSeq) return;
        lastData = res;
        drawResult(res);
      }, function (err) {
        if (seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '加载报警后追踪失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: loadPa }, '重试')
        ));
      });
    }

    drawControls();
    if (lastData) drawResult(lastData);
    else loadPa();
  }

  // =========================================================================
  // 阶段 4: 批量钱包集群榜 (最多 50 钱包 N×N + 链上资金共源/归集/同步充提)
  // =========================================================================
  var CLU_SEEDS = [
    { key: 'top', label: '近区间盈利前 30' },
    { key: 'watchlist', label: '观察列表 (≤50)' },
    { key: 'predators', label: '我的亏损对手前 30' },
    { key: 'anomalies', label: '异常报警历史钱包' }
  ];

  var FUNDING_TAGS = { '资金直转': true, '共用私人入金源': true, '共用私人归集': true, '充提时间同步': true, '建号时间接近': true };

  function confBadge(conf, label) {
    if (conf === 'very_high') return h('span', { class: 'anom-pill lvl-3' }, label || '极高置信度');
    if (conf === 'high') return h('span', { class: 'anom-pill lvl-2' }, label || '高置信度');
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
      seed: c.seed || 'top',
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
    if (!state.clu.end) state.clu.end = (lastData && lastData.end) || (ctx && ctx.end) || PB.today();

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
      endIn.addEventListener('change', function () { if (endIn.value) { state.clu.end = endIn.value; triggerScan(true); } });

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
      var confCls = clu.confidence === 'very_high' ? 'conf-very-high' : clu.confidence === 'high' ? 'conf-high' : 'conf-medium';

      var head = h('div', { class: 'res-clu-head' },
        h('div', { class: 'res-clu-title' },
          h('strong', { class: 'res-clu-id' }, '集群 ' + clu.id),
          confBadge(clu.confidence, clu.confidenceLabel + ' · ' + clu.maxScore + '分'),
          h('span', { class: 'res-stat-chip num' }, clu.memberCount + ' 钱包 · ' + clu.edgeCount + ' 条强关联'),
          h('span', { class: 'res-clu-pnl num ' + (clu.combinedPnl >= 0 ? 'gain' : 'loss') }, '合计盈亏 ' + fmt.signed(clu.combinedPnl)),
          h('span', { class: 'muted small num' }, '成交额 ' + fmt.usd(clu.combinedVolume, 0))
        ),
        h('div', { class: 'res-detail-ops' },
          h('button', {
            type: 'button', class: 'btn small',
            onclick: function () { batchWatchSelected(memberAddrs, '集群' + clu.id + ' · ' + (data.marketLabel || data.series), '集群钱包', function () { loadClu(); }); }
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

      // 成员简表
      var mCols = [
        {
          key: 'address', title: '成员钱包', align: 'left',
          cell: function (m) {
            return h('div', { class: 'res-peer-main' },
              marketLink(data.series, '/address/' + m.address, { class: 'res-peer-name' }, displayName(m)),
              h('span', { class: 'mono muted small' }, shortAddr(m.address)),
              (m.watched || (PB.watch && PB.watch.has(m.address))) ? h('span', { class: 'topn-watched-tag' }, '已观察') : null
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

      // 两两关联证据表(行为证据用蓝色微胶囊, 链上资金证据用紫/红色微胶囊, 一眼区分证据来源)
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
        { key: 'score', title: '评分', align: 'right', cell: function (p) { return confBadge(p.confidence, String(p.score)); } },
        {
          key: 'behavior', title: '行为同步 / 轮换', align: 'right',
          cell: function (p) {
            var chips = [];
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
          fc.refreshed > 0 ? '（本次新刷新 ' + fc.refreshed + ' 个）' : ''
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
            ? '当前候选钱包不足 2 个，无法进行 N×N 集群对比。可切换到「近区间盈利前 30」或手动粘贴钱包地址。'
            : '在这 ' + data.scannedWallets + ' 个钱包中未发现达到阈值的关联集群（行为同步、轮换或链上资金关联）。可尝试延长天数、切换种子或勾选刷新链上充提。')
        ));
      } else {
        clusters.forEach(function (clu) {
          bodySlot.appendChild(renderClusterCard(data, clu));
        });
      }

      if (data.note) bodySlot.appendChild(h('p', { class: 'muted small res-disclaimer' }, '判定口径：' + data.note));
    }

    function loadClu() {
      var seq = ++reqSeq;
      PB.clear(bodySlot);
      bodySlot.appendChild(h('p', { class: 'empty' }, state.clu.fetchFunding ? '正在刷新链上充提并计算 N×N 钱包集群关联…' : '正在计算 N×N 行为同步与链上资金集群关联…'));
      PB.source.clusters(cluPayload()).then(function (res) {
        if (seq !== reqSeq) return;
        lastData = res;
        drawResult(res);
      }, function (err) {
        if (seq !== reqSeq) return;
        PB.clear(bodySlot);
        bodySlot.appendChild(h('div', { class: 'card' },
          h('p', { class: 'loss' }, '集群扫描失败：' + ((err && err.message) || String(err))),
          h('button', { type: 'button', class: 'btn small', onclick: loadClu }, '重试')
        ));
      });
    }

    drawControls();
    if (lastData) drawResult(lastData);
    else loadClu();
  }

  PB.views.research = {
    title: '钱包研究',
    usesRange: false,
    load: function (ctx) {
      var tab = (ctx && ctx.params && ctx.params.tab) || state.tab || 'smartmoney';
      state.tab = tab;
      if (tab === 'anomalies') return Promise.resolve({ tab: 'anomalies' });
      if (tab === 'postalert') {
        return PB.source.postAlert({ days: state.pa.days, level: state.pa.level, rule: state.pa.rule }).then(function (data) {
          return { tab: 'postalert', data: data };
        });
      }
      if (tab === 'clusters') {
        if (!state.clu.series) state.clu.series = (ctx && ctx.params && ctx.params.series) || PB.meta.series || '';
        if (!state.clu.end) state.clu.end = (ctx && ctx.end) || PB.today();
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
          var end = state.end || (ctx && ctx.end) || PB.today();
          var days = state.days || (cfg && cfg.defaultDays) || 14;
          return PB.source.predators({ address: addr, series: series, end: end, days: days, fetch: 0 }).then(function (data) {
            return { tab: 'predators', config: cfg, data: data };
          });
        });
      }
      if (ctx && ctx.params && ctx.params.type && ['steady', 'direction', 'reversal', 'newburst'].indexOf(ctx.params.type) >= 0) {
        if (state.sm.type !== ctx.params.type) resetSmDefaults(ctx.params.type);
      }
      if (!state.sm.end) state.sm.end = (ctx && ctx.end) || PB.today();
      return PB.source.smartMoney(smQueryParams()).then(function (data) {
        return { tab: 'smartmoney', data: data };
      });
    },
    draw: function (root, loaded, ctx) {
      var tab = (loaded && loaded.tab) || 'smartmoney';
      if (tab === 'anomalies') { PB.go('/anomalies'); return; }
      if (tab === 'predators') { drawPredators(root, loaded, ctx); return; }
      if (tab === 'clusters') { drawClusters(root, loaded, ctx); return; }
      if (tab === 'postalert') { drawPostAlert(root, loaded); return; }
      drawSmartMoney(root, loaded, ctx);
    }
  };
})();
