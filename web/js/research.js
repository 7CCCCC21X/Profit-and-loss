// 钱包研究统一中心:
// - 共享子标签挂载于「钱包研究」(#/research) 与「异常盈利榜」(#/anomalies) 顶部
// - 阶段 2: 我的亏损对手反查 / 疑似毒流与盘口异动检测 (#/research?tab=predators)
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt;
  PB.views = PB.views || {};

  var WATCH_LIMIT = 300;
  var state = {
    tab: 'predators',
    address: '',
    series: '',
    days: 14,
    end: '',
    onlyLoss: true,
    onlyHighTaker: false,
    sort: 'gainFromMe',
    dir: 'desc',
    selectedPeer: '',
    checked: {}
  };

  function tzOffset() { return (PB.meta && PB.meta.utcOffset) || 0; }
  function shortAddr(a) { return a && a.length > 12 ? a.slice(0, 6) + '…' + a.slice(-4) : (a || ''); }
  function pctStr(v, d) { return (v == null || !isFinite(v)) ? '–' : fmt.pct(v, d == null ? 1 : d); }
  function centsStr(p) { return (p == null || !isFinite(p)) ? '–' : (p * 100).toFixed(1) + '¢'; }
  function signedCents(v) {
    if (v == null || !isFinite(v)) return '–';
    return (v > 0 ? '+' : '') + v.toFixed(2) + '¢';
  }
  function offsetLabel(sec) {
    if (sec == null || !isFinite(sec)) return '–';
    var n = Math.round(sec);
    if (n < 0) return '盘前 ' + Math.abs(n) + 's';
    if (n === 0) return '开盘 0s';
    return '盘中 +' + n + 's';
  }

  // 共享子导航: 挂在「钱包研究」(#/research) 与「异常盈利榜」(#/anomalies) 顶部
  PB.researchTabs = function (activeKey) {
    var tabs = [
      { key: 'anomalies', label: '异常盈利榜', desc: '全站 10 窗口异动与特殊策略', href: '/anomalies' },
      { key: 'predators', label: '我的亏损对手', desc: '反查持续吃我挂单的毒流与盘口异动', href: '/research?tab=predators' }
    ];
    var bar = h('div', { class: 'res-tabs', role: 'tablist', 'aria-label': '钱包研究模块' });
    tabs.forEach(function (t) {
      var active = t.key === activeKey;
      bar.appendChild(PB.link(t.href, {
        class: 'res-tab' + (active ? ' active' : ''),
        role: 'tab',
        'aria-selected': active ? 'true' : 'false',
        title: t.desc
      }, t.label));
    });
    return bar;
  };

  function displayName(row) {
    return row.remark || PB.remarkOf(row.address) || row.name || PB.nameOf(row.address) || shortAddr(row.address);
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
    var items = (PB.watch && PB.watch.items) || [];
    for (var i = 0; i < items.length; i++) {
      var it = items[i] || {};
      if (String(it.label || '').toLowerCase() === lower || String(PB.nameOf(it.address) || '').toLowerCase() === lower) {
        return it.address;
      }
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
    var esc = function (v) {
      var s = v == null ? '' : String(v);
      return /[",\n\r]/.test(s) ? '"' + s.replace(/"/g, '""') + '"' : s;
    };
    var lines = [
      '# 钱包研究 - 我的亏损对手反查',
      '# 我的地址: ' + (data.address || '') + (data.addressName ? ' (' + data.addressName + ')' : ''),
      '# 市场: ' + (data.marketLabel || data.series || '') + ' | 区间: ' + (data.start || '') + ' ~ ' + (data.end || '') + ' (' + (data.days || 0) + '天)',
      '# 对手方缓存覆盖: ' + ((data.coverage && data.coverage.cachedRounds) || 0) + ' / ' + ((data.coverage && data.coverage.totalRounds) || 0) + ' 轮 | 录制盘口覆盖: ' + ((data.book && data.book.matchedRounds) || 0) + ' 轮',
      headers.map(esc).join(',')
    ];
    rows.forEach(function (r, idx) {
      var mk = r.markout || {};
      var t = r.timing || {};
      lines.push([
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
      ].map(esc).join(','));
    });
    var blob = new Blob(['\ufeff' + lines.join('\n')], { type: 'text/csv;charset=utf-8' });
    var url = URL.createObjectURL(blob);
    var a = document.createElement('a');
    a.href = url;
    a.download = 'predators-' + shortAddr(data.address).replace('…', '') + '-' + (data.end || PB.today()) + '-' + (data.days || 14) + 'd.csv';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(function () { URL.revokeObjectURL(url); }, 2000);
    PB.toast('已导出亏损对手 CSV（' + rows.length + ' 条）');
  }

  function batchWatchSelected(addresses, marketLabel, onDone) {
    if (!addresses.length) return;
    if (!PB.watch || PB.watch.pending) { PB.toast('正在读取观察列表，请稍候再试', 'bad'); return; }
    if (PB.watch.failed) { PB.toast('观察列表未读出，为避免覆盖已有数据暂不能导入', 'bad'); return; }
    var newCount = addresses.filter(function (a) { return !PB.watch.has(a); }).length;
    if (PB.watch.items.length + newCount > WATCH_LIMIT) {
      var left = Math.max(0, WATCH_LIMIT - PB.watch.items.length);
      PB.toast('超出观察列表 300 个上限，当前最多还能新增 ' + left + ' 个', 'bad');
      return;
    }
    var entries = addresses.map(function (addr) {
      return { address: addr, note: '亏损对手反查 · ' + marketLabel, keepNote: true };
    });
    var res = PB.watch.merge(entries);
    if (!res) return;
    res.saved.then(function (ok) {
      if (!ok && (res.added || res.updated)) return;
      PB.toast(res.added ? '已将 ' + res.added + ' 个新对手加入观察列表' : '勾选的对手均已在观察列表中');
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
        PB.link('/versus?mode=pair&a=' + encodeURIComponent(data.address) + '&b=' + encodeURIComponent(row.address) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
          { class: 'btn small' }, '与我深度对比'),
        PB.link('/address/' + row.address, { class: 'btn small' }, '地址画像'),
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
                      PB.link('/round/' + ev.start, { class: 'mono' }, fmt.dateTime(ev.start, tzOffset())),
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
              PB.link('/versus?mode=pair&a=' + encodeURIComponent(row.address) + '&b=' + encodeURIComponent(peer.address) + '&end=' + encodeURIComponent(data.end) + '&days=' + data.days,
                { title: '打开这两个对手的双钱包集群深度对比' },
                (peer.name || shortAddr(peer.address)) + ' · ' + peer.kind + ' ' + peer.count + ' 轮'
              )
            );
          }))
        : h('p', { class: 'muted small' }, '在当前对手集合中未发现显著同步或相邻轮换的同伴钱包。')
    );

    var roundCols = [
      { key: 'start', title: '轮次时间', cell: function (m) { return PB.link('/round/' + m.start, { class: 'mono' }, fmt.dateTime(m.start, tzOffset())); } },
      { key: 'gainFromMe', title: '从我赚走', align: 'right', cell: function (m) { return h('span', { class: 'num ' + (m.gainFromMe > 0 ? 'loss' : m.gainFromMe < 0 ? 'win' : '') }, fmt.signed(m.gainFromMe)); } },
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

    function saveMyAddresses(nextList, selectAddr) {
      return PB.source.saveResearchConfig({
        myAddresses: nextList,
        defaultSeries: state.series || null,
        defaultDays: state.days
      }).then(function (saved) {
        configData = saved;
        if (selectAddr) state.address = selectAddr;
        else if (!state.address && saved.myAddresses && saved.myAddresses.length) state.address = saved.myAddresses[0];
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
                saveMyAddresses(rest, state.address);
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
          saveMyAddresses(list, state.address);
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
          saveMyAddresses(list, resolved);
          PB.toast('已设为我的地址并持久化保存');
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
        h('div', { class: 'card res-kpi' },
          h('div', { class: 'muted small' }, '我的区间净盈亏 / 挂单占比'),
          h('div', { class: 'res-kpi-val num ' + (sum.myTotalPnl >= 0 ? 'win' : 'loss') }, fmt.signed(sum.myTotalPnl || 0)),
          h('div', { class: 'muted small num' }, '总成交 ' + fmt.usd(sum.myTotalVolume || 0, 0) + ' · 挂单 ' + pctStr(sum.myMakerShare, 1))
        ),
        h('div', { class: 'card res-kpi' },
          h('div', { class: 'muted small' }, '被盈利对手赚走总额'),
          h('div', { class: 'res-kpi-val num loss' }, fmt.usd(sum.totalLossToPredators || 0, 0)),
          h('div', { class: 'muted small num' }, '已识别 ' + (sum.totalPeers || 0) + ' 个对手 · 吃我挂单 ' + fmt.usd(sum.cachedMakerUsd || 0, 0))
        ),
        h('div', { class: 'card res-kpi' },
          h('div', { class: 'muted small' }, '最痛挂单价位（46–49¢ 优先）'),
          h('div', { class: 'res-kpi-val num ' + (worstLvl && worstLvl.pnl < 0 ? 'loss' : '') },
            worstLvl ? (worstLvl.price / 10).toFixed(1) + '¢ · ' + fmt.signed(worstLvl.pnl) : '暂无价位数据'),
          h('div', { class: 'muted small num' }, worstLvl ? worstLvl.rounds + ' 轮 · 挂单额 ' + fmt.usd(worstLvl.usd, 0) : '需拉取带价位的对手方缓存')
        ),
        h('div', { class: 'card res-kpi' },
          h('div', { class: 'muted small' }, '盘口毒流与深度骤降'),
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
            return h('div', { class: 'res-lvl-chip' + (lv.isBand46_49 ? ' is-band' : '') },
              h('span', { class: 'res-lvl-px num' }, (lv.price / 10).toFixed(1) + '¢'),
              h('span', { class: 'num ' + (lv.pnl >= 0 ? 'win' : 'loss') }, fmt.signed(lv.pnl)),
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
            onclick: function () { batchWatchSelected(selectedList, data.marketLabel || data.series, function () { loadData(false); }); }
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
            cls: 'left',
            cell: function (r) {
              var name = displayName(r);
              return h('div', { class: 'res-peer-cell' },
                h('div', { class: 'res-peer-main' },
                  PB.link('/address/' + r.address, { class: 'res-peer-name' }, name),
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
              return h('strong', { class: 'num ' + (r.gainFromMe > 0 ? 'loss' : r.gainFromMe < 0 ? 'win' : '') }, fmt.signed(r.gainFromMe));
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
                class: 'btn small ' + (isOpen ? 'primary' : 'ghost'),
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

  PB.views.research = {
    title: '钱包研究',
    usesRange: false,
    load: function (ctx) {
      var tab = (ctx && ctx.params && ctx.params.tab) || state.tab || 'predators';
      state.tab = tab;
      if (ctx && ctx.params && ctx.params.address && PB.isAddress(ctx.params.address)) {
        state.address = ctx.params.address;
      }
      return PB.source.researchConfig().then(function (cfg) {
        var addr = state.address || (cfg && cfg.myAddresses && cfg.myAddresses[0]) || '';
        var series = (ctx && ctx.params && ctx.params.series) || state.series || (cfg && cfg.defaultSeries) || PB.meta.series || '';
        var end = state.end || (ctx && ctx.end) || PB.today();
        var days = state.days || (cfg && cfg.defaultDays) || 14;
        return PB.source.predators({ address: addr, series: series, end: end, days: days, fetch: 0 }).then(function (data) {
          return { tab: tab, config: cfg, data: data };
        });
      });
    },
    draw: function (root, loaded, ctx) {
      if (loaded && loaded.tab === 'anomalies') {
        PB.go('/anomalies');
        return;
      }
      drawPredators(root, loaded, ctx);
    }
  };
})();
