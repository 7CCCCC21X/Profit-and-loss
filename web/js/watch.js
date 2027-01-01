// 观察列表: 把关注的地址放在一起, 看它们在所选日期的表现、互相对比, 以及这一轮正在做什么。
(function () {
  'use strict';
  var PB = window.PB, h = PB.h, ui = PB.ui, fmt = PB.fmt, calc = PB.calc;
  PB.views = PB.views || {};

  var SLOTS = ['accent', 'down', 's3', 's4'];        // 对比曲线的颜色, 一个地址占一个, 选定后不变
  var state = {
    tab: 'watch',
    sort: 'pnl', dir: 'desc', compare: [], touched: false, query: '', pager: { page: 1, size: 100 },
    remarkScope: 'all', remarkQuery: '', remarkSort: 'pnl', remarkDir: 'desc', remarkPager: { page: 1, size: 100 },
    clearedRemark: null
  };
  state.tag = '';
  state.batchMode = false;
  state.showOverall = true;
  var selected = new Set(), lastPickIdx = -1;
  var activeView = null, writtenTab = null, importRefresh = null;

  // 解析观察备注里的 #标签(例如 #聪明钱 #操控号), 大小写不敏感去重
  function extractTags(note) {
    var raw = String(note || ''), seen = Object.create(null), list = [];
    var re = /#([\u4e00-\u9fa5A-Za-z0-9_-]{1,20})/g, m;
    while ((m = re.exec(raw))) {
      var low = m[1].toLowerCase();
      if (seen[low]) continue;
      seen[low] = true;
      list.push({ key: low, label: '#' + m[1] });
    }
    return list;
  }
  function normalizeTagName(input) {
    var cleaned = String(input || '').trim().replace(/^#+/, '').replace(/\s+/g, '');
    var m = cleaned.match(/^([\u4e00-\u9fa5A-Za-z0-9_-]{1,20})/);
    return m ? m[1] : '';
  }
  function batchRemoveWatch(addresses) {
    if (PB.watch.blocked()) return Promise.resolve(false);
    var keys = new Set(addresses.map(function (a) { return a.toLowerCase(); }));
    var gone = PB.watch.items.filter(function (item) { return keys.has(item.address.toLowerCase()); });
    if (!gone.length) return Promise.resolve(false);
    PB.watch.removed = { items: gone, at: Date.now() };
    return PB.watch.change(function (items) {
      return items.filter(function (entry) { return !keys.has(entry.address.toLowerCase()); });
    });
  }
  function batchTagWatch(addresses, rawTag, mode) {
    batchTagWatch.tooLong = 0;          // 这一次有几个备注太长、没加上标签(给提示用)
    var tag = normalizeTagName(rawTag);
    if (!tag) return Promise.resolve(false);
    if (PB.watch.blocked()) return Promise.resolve(false);
    var tagText = '#' + tag, lowTag = tag.toLowerCase();
    var keys = new Set(addresses.map(function (a) { return a.toLowerCase(); }));
    var removeRe = new RegExp('(^|\\s)#' + tag.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '(?=$|\\s|[，,。.;；/])', 'gi');
    return PB.watch.change(function (items) {
      return items.map(function (item) {
        if (!keys.has(item.address.toLowerCase())) return item;
        var note = String(item.note || '');
        if (mode === 'remove') {
          var stripped = note.replace(removeRe, ' ').replace(/\s{2,}/g, ' ').trim();
          return stripped === note ? item : Object.assign({}, item, { note: stripped });
        }
        var exists = extractTags(note).some(function (t) { return t.key === lowTag; });
        if (exists) return item;
        var next = note.trim() ? note.trim() + ' ' + tagText : tagText;
        // 备注最多 200 字: 放不下就不加(以前加在末尾再截断, 标签被截掉了, 提示里还说加上了)
        if (next.length > 200) { batchTagWatch.tooLong++; return item; }
        return Object.assign({}, item, { note: next });
      });
    });
  }
  // 跨市场全站汇总缓存(带 range.key 数据签名防新轮结算后陈旧, 并跟踪 pending 状态支持自动补齐)。
  // 只要观察列表里这些地址的(全部地址的一份有一万多行, 压缩后还有 2 MB 左右); asked 是已经问到的, 后来才加进列表的没问过, 要再问一次
  var OVERALL_POLL_MS = 1200, OVERALL_MAX_TRIES = 30, OVERALL_LIVE_TTL_MS = 30000;
  var OVERALL_BATCH = 60;       // 一次最多问几个地址(看板那边的上限), 多的分几次
  function freshOverall(key) {
    return { key: key, map: null, asked: new Set(), markets: [], pending: 0, curPending: false, fetchedAt: 0, failedAt: 0, inflight: null, tries: 0 };
  }
  var overallCache = freshOverall(null);
  function overallCacheFor(range) {
    var days = Math.max(1, (range.dates && range.dates.length) || 1);
    var key = (range.key || '') + '|' + range.end + '|' + days;
    if (overallCache.key !== key) overallCache = freshOverall(key);
    return overallCache;
  }
  // 这些地址的(近 24 小时的: 每个市场都算过去 24 小时, 和左边"净盈亏"是同一段时间), 一批一份回答
  function askOverall(range, keys) {
    var days = Math.max(1, (range.dates && range.dates.length) || 1), batches = [];
    for (var i = 0; i < keys.length; i += OVERALL_BATCH) batches.push(keys.slice(i, i + OVERALL_BATCH));
    return PB.mapLimit(batches, 2, function (batch) { return PB.source.overall(range.end, days, batch, range.rolling); });
  }
  PB.on('remarks', function () {
    if (importRefresh) importRefresh();
    if (!activeView || !activeView.node || !activeView.node.isConnected) return;
    if (activeView.node.contains(document.activeElement) && /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement.tagName)) return;
    if (state.tab === 'remarks') { activeView.ctx.redraw(); return; }
    // 在观察列表页签时也同步更新"全部备注 (N)"角标数字, 不打断页面状态
    var badge = activeView.node.querySelector('.watch-head-row .seg button[data-value="remarks"]');
    if (badge && PB.remarkEntries) badge.textContent = '全部备注' + (PB.remarks.pending ? '' : ' (' + fmt.int(PB.remarkEntries().length) + ')');
  });
  // 逐轮记录一批取几个地址(同时取两批)
  var ROUND_BATCH = 40;

  function compared(address) {
    var key = address.toLowerCase();
    return state.compare.filter(function (entry) { return entry.key === key; })[0] || null;
  }
  function toggleCompare(address) {
    var key = address.toLowerCase();
    state.touched = true;
    if (compared(address)) { state.compare = state.compare.filter(function (entry) { return entry.key !== key; }); return true; }
    if (state.compare.length >= SLOTS.length) { PB.toast('最多同时对比 ' + SLOTS.length + ' 个地址, 先取消一个', 'bad', 0, true); return false; }
    var used = state.compare.map(function (entry) { return entry.slot; });
    for (var slot = 0; slot < SLOTS.length; slot++) if (used.indexOf(slot) < 0) break;
    state.compare.push({ key: key, slot: slot });
    return true;
  }
  PB.watchCompare = function (addresses) {
    var list = (addresses || []).filter(function (a) { return PB.isAddress(a); }).slice(0, SLOTS.length);
    if (!list.length) return;
    state.tab = 'watch';
    state.touched = true;
    state.compare = list.map(function (a, i) { return { key: a.toLowerCase(), slot: i }; });
    PB.go('/watch');
  };

  // ---------- 导入 / 导出 ----------
  function parseImport(text) {
    var items = [], bad = 0;
    text = text.trim();
    if (!text) return { items: items, bad: bad };
    if (text[0] === '{' || text[0] === '[') {
      try {
        var parsed = JSON.parse(text), list = Array.isArray(parsed) ? parsed : (parsed.items || []);
        list.forEach(function (entry) {
          var address = typeof entry === 'string' ? entry : entry && entry.address;
          if (PB.isAddress(address)) items.push({ address: address, label: String((entry && entry.label) || '').slice(0, 40), note: String((entry && entry.note) || '').slice(0, 200) });
          else bad++;
        });
        return { items: items, bad: bad };
      } catch (error) { /* 不是 JSON, 按一行一个地址来读 */ }
    }
    text.split(/\r?\n/).forEach(function (line) {
      line = line.trim();
      if (!line) return;
      var found = line.match(/0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g);
      if (!found) { bad++; return; }
      if (found.length > 1) { found.forEach(function (address) { items.push({ address: address, label: '', note: '' }); }); return; }
      var rest = line.slice(line.indexOf(found[0]) + 42).replace(/^[\s,;\t]+/, '');
      var parts = rest.split(/[,\t]/);
      items.push({ address: found[0], label: (parts[0] || '').trim().slice(0, 40), note: parts.slice(1).join(',').trim().slice(0, 200) });
    });
    return { items: items, bad: bad };
  }
  // 一次加好几个: 名字(label)存成备注名, 观察列表里只放地址和备注。
  // message({ added, updated, named }) 是都存上以后要说的话(没存上的话那边会说原因)
  function addMany(found, message) {
    var names = {}, changes = {};
    found.forEach(function (entry) { if (entry.label) names[entry.address.toLowerCase()] = entry.label; });
    var result = PB.watch.merge(found.map(function (entry) { return { address: entry.address, label: '', note: entry.note || '' }; }));
    if (!result) return null;
    Object.keys(names).forEach(function (key) { if (PB.data.tidyName(names[key]) !== PB.remarkOf(key)) changes[key] = names[key]; });
    var named = Object.keys(changes).length;
    Promise.all([result.saved, named ? PB.remarks.change(changes) : null]).then(function (saved) {
      if ((saved[0] || !(result.added || result.updated)) && saved[1] !== false) PB.toast(message({ added: result.added, updated: result.updated, named: named }));
    }, function (error) {
      PB.toast('保存失败: ' + ((error && error.message) || '请求失败'), 'bad');
    });
    return result;
  }
  function openImport() {
    var area = h('textarea', { class: 'input', rows: 9, spellcheck: 'false', 'aria-label': '要导入的地址, 一行一个', placeholder: '0x1234…abcd, 备注名, 备注\n0x5678…ef01\n\n也可以直接贴导出的 JSON' });
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var ok = h('button', { class: 'btn primary', type: 'button' }, '导入');
    cancel.addEventListener('click', ui.closeModal);
    ok.addEventListener('click', function () {
      var parsed = parseImport(area.value);
      if (!parsed.items.length) { PB.toast('没有找到地址', 'bad'); return; }
      var result = addMany(parsed.items, function (done) {
        return '新增 ' + done.added + ' 个' + (done.updated ? ', 更新了 ' + done.updated + ' 个的备注' : '') + (done.named ? ', 填了 ' + done.named + ' 个备注名' : '') +
          (parsed.bad ? ', 有 ' + parsed.bad + ' 行没认出来' : '');
      });
      if (result) ui.closeModal();
    });
    ui.modal('批量导入', h('div', null,
      h('p', { class: 'note', style: { 'margin-bottom': '8px' } }, '一行一个地址, 后面可以用逗号跟上备注名和备注。已经在列表里的地址只更新填了的备注名和备注。'),
      area), [cancel, ok]);
  }
  function exportList() {
    // 名字(备注名)写在 label 里: 再导入、给旧版本的看板用, 都认得
    var items = PB.watch.items.map(function (item) { return Object.assign({}, item, { label: PB.remarkOf(item.address) }); });
    PB.download('watchlist.json', JSON.stringify({ items: items }, null, 2) + '\n', 'application/json;charset=utf-8');
  }

  // ---------- 批量导入 / 导出备注名(不加入观察列表) ----------
  var REMARK_BATCH = 500;
  var REMARK_LIMIT = 5000;
  function exportRemarksJson() {
    var names = {};
    Object.keys(PB.remarks.shown || {}).sort().forEach(function (key) {
      var val = PB.remarks.shown[key];
      if (val) names[key] = val;
    });
    PB.download('remarks.json', JSON.stringify({ names: names }, null, 2) + '\n', 'application/json;charset=utf-8');
  }
  var WATCH_LIMIT = 300;
  function openRemarkImport(onDone) {
    var mode = 'skip';       // skip: 仅补新地址(跳过已有备注); overwrite: 覆盖更新已有备注名
    var busy = false;
    var plan = null;
    var dialog = null;
    var area = h('textarea', {
      class: 'input', rows: 9, spellcheck: 'false',
      'aria-label': '要批量导入备注的钱包列表',
      placeholder: '0x1234…abcd, 操控钱包 1号\n聪明钱主号 0x5678…ef01\n0x9abc…def0\t尾盘狙击\n\n也支持直接粘贴 remarks.json、watchlist.json 或导出的备注 CSV'
    });
    var file = h('input', {
      type: 'file', class: 'remark-import-file',
      accept: '.txt,.csv,.json,text/plain,text/csv,application/json',
      'aria-label': '选择本地 TXT、CSV 或 JSON 文件'
    });
    var modeSeg = ui.seg([
      { value: 'skip', label: '仅补新地址（跳过已有）', title: '已经有备注名的地址保持原样，只给还没备注的地址写入' },
      { value: 'overwrite', label: '覆盖已有备注名', title: '已有备注名的地址也按新列表更新' }
    ], mode, function (next) { if (busy) return; mode = next; refresh(); }, '已有备注冲突处理');
    var watchBox = h('input', { type: 'checkbox', disabled: !!(PB.watch.pending || PB.watch.failed) });
    var watchLabel = h('label', { class: 'remark-import-check', title: '默认不勾选，仅写入备注名(remarks.json)；勾选后同时把这些地址加入观察列表' },
      watchBox, ' 同时加入观察列表');
    var summary = h('p', { class: 'note remark-import-summary', role: 'status' });
    var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
    var ok = h('button', { class: 'btn primary', type: 'button', disabled: true }, '导入备注');

    function setControlsDisabled(off) {
      area.disabled = off;
      file.disabled = off;
      cancel.disabled = off;
      watchBox.disabled = off || !!(PB.watch.pending || PB.watch.failed);
      Array.prototype.forEach.call(modeSeg.querySelectorAll('button'), function (b) { b.disabled = off; });
    }
    function computePlan() {
      var parsed = PB.parseRemarkImport(area.value);
      var toAdd = [], toUpdate = [], skipped = [], same = [];
      parsed.entries.forEach(function (entry) {
        var cur = PB.remarkOf(entry.key);
        if (!cur) toAdd.push(entry);
        else if (cur === entry.name) same.push(entry);
        else if (mode === 'overwrite') toUpdate.push(entry);
        else skipped.push(entry);
      });
      var wantWatch = !!watchBox.checked && !PB.watch.pending && !PB.watch.failed;
      var toWatch = wantWatch ? parsed.entries.filter(function (entry) { return !PB.watch.has(entry.key); }) : [];
      var currentTotal = Object.keys(PB.remarks.shown || {}).length;
      var overLimit = currentTotal + toAdd.length > REMARK_LIMIT;
      var watchOver = wantWatch && (PB.watch.items.length + toWatch.length > WATCH_LIMIT);
      return {
        parsed: parsed, toAdd: toAdd, toUpdate: toUpdate, skipped: skipped, same: same,
        wantWatch: wantWatch, toWatch: toWatch,
        currentTotal: currentTotal, overLimit: overLimit, watchOver: watchOver
      };
    }
    function refresh() {
      if (busy) return;
      plan = computePlan();
      var p = plan.parsed, totalWrite = plan.toAdd.length + plan.toUpdate.length, watchAdd = plan.toWatch.length;
      PB.clear(summary);
      summary.classList.remove('loss');
      if (PB.remarks.pending) {
        summary.textContent = '正在读取现有备注名，读取完成后即可核对重复项并导入…';
        ok.disabled = true;
        ok.textContent = '等待读取…';
        return;
      }
      if (PB.remarks.failed && mode === 'skip') {
        summary.classList.add('loss');
        summary.textContent = '现有备注名未能读取，无法核对服务端已有备注。请先在页面上方点「重新读取」，或改选「覆盖已有备注名」。';
        ok.disabled = true;
        ok.textContent = '导入备注';
        return;
      }
      if (!area.value.trim()) {
        summary.textContent = '支持格式：每行「地址 备注名」「地址, 备注名」「备注名 地址」，或 remarks.json / watchlist.json / 备注 CSV。';
        ok.disabled = true;
        ok.textContent = '导入备注';
        return;
      }
      if (!p.entries.length) {
        summary.classList.add('loss');
        var why = [];
        if (p.noName) why.push(fmt.int(p.noName) + ' 个地址缺少备注名');
        if (p.bad) why.push(fmt.int(p.bad) + ' 行格式无法识别');
        summary.textContent = '没有识别到有效的「地址 + 备注名」' + (why.length ? '（' + why.join('，') + '）' : '') + '。';
        ok.disabled = true;
        ok.textContent = '导入备注';
        return;
      }
      if (plan.overLimit) {
        summary.classList.add('loss');
        summary.textContent = '超出 ' + fmt.int(REMARK_LIMIT) + ' 个备注上限（当前已有 ' + fmt.int(plan.currentTotal) + ' 个 + 将新增 ' + fmt.int(plan.toAdd.length) + ' 个），请删减后再导入。';
        ok.disabled = true;
        ok.textContent = '导入备注';
        return;
      }
      if (plan.watchOver) {
        summary.classList.add('loss');
        summary.textContent = '勾选「同时加入观察列表」后将超出 ' + fmt.int(WATCH_LIMIT) + ' 个观察上限（当前已有 ' + fmt.int(PB.watch.items.length) + ' 个 + 将新加 ' + fmt.int(watchAdd) + ' 个），请取消勾选或删减后再导入。';
        ok.disabled = true;
        ok.textContent = '导入备注';
        return;
      }
      var parts = ['识别 ' + fmt.int(p.entries.length) + ' 个'];
      parts.push('将新增 ' + fmt.int(plan.toAdd.length) + ' 个');
      if (plan.toUpdate.length) parts.push('覆盖 ' + fmt.int(plan.toUpdate.length) + ' 个');
      if (plan.skipped.length) parts.push('跳过已有 ' + fmt.int(plan.skipped.length) + ' 个');
      if (plan.same.length) parts.push('已相同 ' + fmt.int(plan.same.length) + ' 个');
      if (plan.wantWatch) parts.push(watchAdd ? '另加入观察 ' + fmt.int(watchAdd) + ' 个' : '均已在观察列表');
      var extra = [];
      if (p.noName) extra.push(fmt.int(p.noName) + ' 个裸地址无备注名已忽略');
      if (p.dup) extra.push(fmt.int(p.dup) + ' 条重复地址取后者');
      if (p.bad) extra.push(fmt.int(p.bad) + ' 行未识别');
      summary.textContent = parts.join(' · ') + (extra.length ? '（' + extra.join('，') + '）' : '');
      var canRun = totalWrite > 0 || (plan.wantWatch && watchAdd > 0);
      ok.disabled = busy || !canRun;
      if (totalWrite > 0) ok.textContent = '导入 ' + fmt.int(totalWrite) + ' 个备注';
      else if (plan.wantWatch && watchAdd > 0) ok.textContent = '加入观察列表 (' + fmt.int(watchAdd) + ')';
      else ok.textContent = '无需更新';
    }
    area.addEventListener('input', PB.debounce(refresh, 120));
    watchBox.addEventListener('change', refresh);
    importRefresh = function () {
      if (!dialog || !dialog.isConnected) { importRefresh = null; return; }
      if (!busy) refresh();
    };
    file.addEventListener('change', function () {
      var chosen = file.files && file.files[0];
      if (!chosen) return;
      if (chosen.size > 5 * 1024 * 1024) {
        PB.toast('文件太大（超过 5 MB），请拆分后再导入', 'bad', 0, true);
        file.value = '';
        return;
      }
      var reader = new FileReader();
      reader.onload = function () {
        area.value = String(reader.result || '');
        refresh();
      };
      reader.onerror = function () { PB.toast('文件读取失败', 'bad', 0, true); };
      reader.readAsText(chosen, 'utf-8');
    });
    cancel.addEventListener('click', function () { if (!busy) ui.closeModal(); });
    ok.addEventListener('click', function () {
      if (busy) return;
      refresh();
      if (!plan || plan.overLimit || plan.watchOver) return;
      var todo = plan.toAdd.concat(plan.toUpdate);
      var wantWatch = plan.wantWatch && plan.toWatch.length > 0;
      if (!todo.length && !wantWatch) return;
      busy = true;
      setControlsDisabled(true);
      ok.disabled = true;
      var addCount = plan.toAdd.length, updateCount = plan.toUpdate.length, skipCount = plan.skipped.length;
      var watchTargets = wantWatch ? plan.toWatch.slice() : [];
      var chunks = [];
      for (var i = 0; i < todo.length; i += REMARK_BATCH) chunks.push(todo.slice(i, i + REMARK_BATCH));
      var savedEntries = 0;
      function runChunk(idx) {
        if (idx >= chunks.length) return Promise.resolve(true);
        if (chunks.length > 1) ok.textContent = '正在导入 ' + fmt.int(savedEntries) + ' / ' + fmt.int(todo.length) + '…';
        else ok.textContent = '正在保存…';
        var batch = {};
        chunks[idx].forEach(function (entry) { batch[entry.key] = entry.name; });
        return PB.remarks.change(batch).then(function (okFlag) {
          if (okFlag === false) return false;
          savedEntries += chunks[idx].length;
          return runChunk(idx + 1);
        });
      }
      runChunk(0).then(function (allOk) {
        if (!allOk) {
          busy = false;
          if (dialog && dialog.isConnected) { setControlsDisabled(false); refresh(); }
          if (savedEntries > 0) PB.toast('已先保存前 ' + fmt.int(savedEntries) + ' 个备注，其余未存上，可点导入重试', 'bad', 8000);
          return;
        }
        var watchAdded = 0;
        var watchDone = Promise.resolve(true);
        if (watchTargets.length) {
          ok.textContent = '正在加入观察列表…';
          var mergeRes = PB.watch.merge(watchTargets.map(function (entry) { return { address: entry.address, label: '', note: '' }; }));
          if (mergeRes) {
            watchAdded = mergeRes.added;
            watchDone = mergeRes.saved || Promise.resolve(true);
          } else {
            watchDone = Promise.resolve(false);
          }
        }
        watchDone.then(function (watchOk) {
          busy = false;
          if (dialog && dialog.isConnected) ui.closeModal(true);
          var msg = [];
          if (addCount) msg.push('新增 ' + fmt.int(addCount) + ' 个');
          if (updateCount) msg.push('覆盖 ' + fmt.int(updateCount) + ' 个');
          if (skipCount) msg.push('跳过已有 ' + fmt.int(skipCount) + ' 个');
          if (watchAdded && watchOk !== false) msg.push('同时加入观察列表 ' + fmt.int(watchAdded) + ' 个');
          if (watchTargets.length && watchOk === false) {
            if (msg.length) PB.toast('备注名已导入（' + msg.join('，') + '），但加入观察列表失败，请稍后重试', 'bad', 7000);
          } else if (msg.length) {
            PB.toast((addCount || updateCount ? '备注名已导入：' : '已完成：') + msg.join('，'));
          }
          if (typeof onDone === 'function') onDone();
          PB.emit('remarks');
        });
      });
    });
    refresh();
    dialog = ui.modal('批量导入备注名', h('div', { class: 'stack', style: { gap: '10px' } },
      h('p', { class: 'note', style: { margin: 0 } }, '仅批量保存备注名到 remarks.json（上限 5,000 个），默认不加入观察列表。'),
      area,
      h('div', { class: 'remark-import-opts' },
        h('div', { class: 'remark-import-row' }, h('span', { class: 'muted' }, '从文件读取'), file),
        h('div', { class: 'remark-import-row' }, h('span', { class: 'muted' }, '遇到已有备注'), modeSeg),
        watchLabel),
      summary), [cancel, ok], false, function () { return !busy; });
  }

  // ---------- 这一轮的动向(实时) ----------
  function fillLive(cell, position) {
    PB.clear(cell);
    if (!position) { cell.appendChild(h('span', { class: 'muted' }, '–')); return; }
    var net = position.sharesA - position.sharesB;
    cell.appendChild(Math.abs(net) < PB.MICRO ? h('span', { class: 'muted' }, '两边持平') : ui.side(net > 0 ? 0 : 1, (net > 0 ? 'Up ' : 'Down ') + fmt.usd(Math.abs(net), 0) + ' 份'));
    cell.title = '这一轮: 买入 Up ' + fmt.usd(position.buyA) + ' / Down ' + fmt.usd(position.buyB) + ' USDT · 卖出 ' + fmt.usd(position.sellA + position.sellB) + ' · ' + position.fills + ' 笔';
  }
  function stampText(data) {
    if (data === undefined) return '正在连接实时数据…';
    if (!data) return '实时数据暂时连不上, 下面还是刚才的';
    if (data.error) return data.error;
    var round = data.round, offset = PB.meta.utcOffset || 0;
    return round ? '这一轮 ' + fmt.clock(round.start, offset) + '–' + fmt.clock(round.end, offset) + ' · ' + fmt.int(round.accounts) + ' 个地址在交易' : '正在连接实时数据…';
  }
  PB.on('live', function (data) {
    var cells = document.querySelectorAll('[data-live]'), stamp = document.querySelector('[data-live-stamp]');
    if (!cells.length) return;
    if (stamp) {
      stamp.textContent = stampText(data);
      stamp.parentNode.className = 'chip ' + (data && !data.error ? 'ok' : 'bad');       // 收不到实时数据时圆点变红
    }
    Array.prototype.forEach.call(cells, function (cell) { cell.classList.toggle('is-stale', !data); });
    if (!data) return;            // 没连上: 上一次的留着(变淡), 不清成"–" —— 那是"这一轮没有成交"
    var positions = {};
    ((data.round && data.round.positions) || []).forEach(function (position) { positions[position.address.toLowerCase()] = position; });
    Array.prototype.forEach.call(cells, function (cell) { fillLive(cell, positions[cell.dataset.live]); });
  });

  // ---------- 逐轮记录 ----------
  // 汇总(上面的指标、表格)直接用排行榜里的行先画出来; 逐轮记录(当天的迷你曲线、对比曲线)随后再取, 取到了只补那几处
  function roundsOf(range, addresses) {
    if (range.rolling && range.rollingDates && range.rollingWindow) {
      var win = range.rollingWindow;
      return Promise.all(range.rollingDates.map(function (date) {
        return PB.data.day(date).then(function (day) {
          return PB.data.addressDays(addresses, day).then(function (found) { return { day: day, found: found }; });
        });
      })).then(function (perDay) {
        var details = new Map();
        addresses.forEach(function (address) {
          var key = address.toLowerCase(), rounds = [], available = true;
          perDay.forEach(function (part) {
            var records = part.found.get(key);
            if (records === null) { available = false; return; }
            (records || []).forEach(function (record) {
              var joined = calc.join(record, part.day);
              if (joined.start >= win.first && joined.start < win.end) rounds.push(joined);
            });
          });
          rounds.sort(function (a, b) { return a.start - b.start; });
          details.set(key, available ? rounds : null);
        });
        return details;
      });
    }
    return Promise.all(range.days.map(function (day) { return PB.data.addressDays(addresses, day); })).then(function (perDay) {
      var details = new Map();
      addresses.forEach(function (address) {
        var key = address.toLowerCase(), rounds = [], available = true;
        perDay.forEach(function (found, position) {
          var records = found.get(key);
          if (records === null) { available = false; return; }
          (records || []).forEach(function (record) { rounds.push(calc.join(record, range.days[position])); });
        });
        details.set(key, available ? rounds : null);
      });
      return details;
    });
  }

  // 每个地址的逐轮记录按"这几天的数据(range.key) + 地址"记着(正在取的、取到的、没取到的都是一个 Promise):
  // 同时同步缓存已解出的结果(values / errors), 切换「观察列表 / 全部备注」或局部重画时立刻可用, 不闪烁也不重复等待
  var roundJobs = { key: null, map: new Map(), values: new Map(), errors: new Map(), failed: new Set() };
  function roundJobsFor(range) {
    if (roundJobs.key !== range.key) roundJobs = { key: range.key, map: new Map(), values: new Map(), errors: new Map(), failed: new Set() };
    return roundJobs;
  }
  // 近期状态(当天 vs 近 7 天基线)按 range.key + 近 7 天数据签名记住算好的结果、基线 Range 和在途请求, 切页签回来 0ms 复用, 有新数据或失败冷却过后自动刷新
  var MOMENTUM_RETRY_MS = 15000;
  var momentumCache = { key: null, base: null, failedAt: 0, map: new Map(), inflight: null };
  function momentumCacheFor(range) {
    var key = range.key + '|' + PB.dates.list(range.end, 7).map(function (date) {
      var info = PB.dayInfo(date);
      return info ? info.signature : '';
    }).join(',');
    if (momentumCache.key !== key) momentumCache = { key: key, base: null, failedAt: 0, map: new Map(), inflight: null };
    return momentumCache;
  }
  // 这几个地址的逐轮记录: 一个地址一个 Promise; 还没有的一起发一次请求
  function roundsJob(range, entries) {
    var jobs = roundJobsFor(range), need = entries.filter(function (entry) { return !jobs.map.has(entry.key); });
    if (need.length) {
      var batch = roundsOf(range, need.map(function (entry) { return entry.address; }));
      need.forEach(function (entry) {
        var job = batch.then(function (details) {
          var found = details.get(entry.key);
          jobs.values.set(entry.key, found);
          jobs.errors.delete(entry.key);
          return found;
        });
        job.catch(function (error) {
          jobs.failed.add(entry.key);
          jobs.errors.set(entry.key, (error && error.message) || String(error));
        });
        jobs.map.set(entry.key, job);
      });
    }
    return entries.map(function (entry) { return jobs.map.get(entry.key); });
  }
  function forgetFailed(range) {
    var jobs = roundJobsFor(range);
    jobs.failed.forEach(function (key) { jobs.map.delete(key); jobs.errors.delete(key); });
    jobs.failed.clear();
  }

  // ---------- 画 ----------
  // rounds: undefined 还没取到(或没取); null 读不到(只读模式里没存过); 数组是这几天的逐轮记录。error: 上次取的时候出的错
  function buildRows(range) {
    var jobs = roundJobsFor(range), mom = momentumCacheFor(range), ov = severalMarkets() && !PB.meta.snapshot ? overallCacheFor(range) : null;
    return PB.watch.items.map(function (item) {
      var row = range.row(item.address), key = item.address.toLowerCase();
      var standing = row ? range.standing(item.address) : null;
      var cachedRounds = jobs.values.has(key) ? jobs.values.get(key) : undefined;
      var cachedErr = jobs.errors.get(key) || null;
      var cachedMom;
      if (!range.multi && row) {
        if (mom.map.has(key)) cachedMom = mom.map.get(key);
        else if (mom.base) {
          cachedMom = calc.watchMomentum(row, range, mom.base.row(item.address), mom.base);
          mom.map.set(key, cachedMom);
        } else if (mom.failedAt && Date.now() - mom.failedAt < MOMENTUM_RETRY_MS) {
          cachedMom = null;
        }
      }
      var cachedOv = undefined;
      if (ov) {
        if (ov.map) cachedOv = ov.asked.has(key) ? ov.map.get(key) || null : undefined;
        else if (ov.failedAt && Date.now() - ov.failedAt < MOMENTUM_RETRY_MS) cachedOv = null;
      }
      return {
        item: item, address: row ? row[0] : item.address, key: key, row: row,
        rank: standing ? standing.rank : null, standing: standing, rounds: cachedRounds,
        error: cachedErr, momentum: cachedMom, tags: extractTags(item.note), overall: cachedOv
      };
    });
  }
  // 表格里"全站盈亏"一格(跨全部市场汇总): 后台读到 /api/overall 后只换这一格, 不打断备注输入
  function overallCell(entry, range) {
    var cell = h('span', { 'data-overall': entry.key, class: 'watch-ov-cell' });
    var cache = overallCacheFor(range);
    if (entry.overall === undefined || (cache.curPending && entry.row)) {
      cell.appendChild(h('span', { class: 'muted', title: '正在同步全站跨市场汇总（当前市场结算更新中，稍后自动补齐）…' }, cache.curPending ? '整理中…' : '…'));
      return cell;
    }
    if (!entry.overall) {
      if (cache.pending > 0) {
        cell.appendChild(h('span', { class: 'muted', title: '还有 ' + fmt.int(cache.pending) + ' 个市场正在整理，稍后自动补齐…' }, '整理中…'));
      } else {
        cell.appendChild(h('span', { class: 'muted', title: !cache.map ? '全站汇总没读出来，页面下次更新时再试'
          : range.rolling ? '过去 ' + range.rolling + ' 小时全站没有已结算的成交' : '所选自然日区间内全站暂无成交' }, '–'));
      }
      return cell;
    }
    var ov = entry.overall, mList = cache.markets || [];
    var parts = (ov.markets || []).slice(0, 8).map(function (m) {
      var meta = mList[m.index];
      var name = (meta && meta.label) || ('市场#' + m.index);
      return name + ': ' + fmt.signed(m.pnl) + ' (' + fmt.int(m.rounds || 0) + '轮)';
    });
    var more = (ov.markets || []).length > 8 ? ' 等共 ' + ov.markets.length + ' 个市场' : '';
    var spanHint = range.rolling ? '只算过去 ' + range.rolling + ' 小时里收盘的轮次 · ' : '';
    var pendHint = cache.pending > 0 ? ' · 另有 ' + fmt.int(cache.pending) + ' 个市场整理中，稍后自动补齐' : '';
    var tip = spanHint + '全站净盈亏 ' + fmt.signed(ov.pnl) + ' USDT · ' + parts.join(' · ') + more + pendHint +
      (range.rolling ? '（点此查看它在各市场的盈亏）' : '（点此查看全部市场明细）');
    var qParts = [];
    var spanDays = Math.max(1, (range.dates && range.dates.length) || 1);
    if (range.end && range.end !== PB.today()) qParts.push('end=' + range.end);
    if (spanDays !== 1) qParts.push('days=' + spanDays);
    // 汇总页按自然日算, 没有近 24 小时的: 近 24H 去地址页, 那里的"各市场盈亏"是同样的 24 小时, 合计就是这个数
    var href = range.rolling ? '/address/' + entry.address + '?span=' + range.rolling + 'h'
      : '/all/' + entry.address + (qParts.length ? '?' + qParts.join('&') : '');
    var cntText = fmt.int((ov.markets || []).length) + '市' + (cache.pending > 0 ? '·整理中' : '');
    var link = PB.link(href, { class: 'watch-ov-link', title: tip },
      ui.pnl(ov.pnl),
      h('span', { class: 'ov-cnt' + (cache.pending > 0 ? ' is-pending' : '') }, cntText));
    cell.appendChild(link);
    return cell;
  }
  // 表格里"近期状态"一格(当天 vs 近 7 天基线): 后台读到 7 天基线后只换这一格, 不打断备注输入
  function momentumCell(entry) {
    var cell = h('span', { 'data-mom': entry.key });
    if (!entry.row) cell.appendChild(h('span', { class: 'muted' }, '–'));
    else if (entry.momentum === undefined) cell.appendChild(h('span', { class: 'muted', title: '正在对比近 7 天基线…' }, '…'));
    else if (!entry.momentum) cell.appendChild(h('span', { class: 'muted' }, '–'));
    else cell.appendChild(h('span', { class: 'chip watch-mom ' + entry.momentum.state, title: entry.momentum.title }, entry.momentum.label));
    return cell;
  }
  // 表格里"累计盈亏 / 每日盈亏"那一格。当天的要等逐轮记录, 取到以后 fillTrends 照这个再画一遍
  function trendCell(range, entry) {
    var cell = h('span', { 'data-trend': entry.key });
    if (!entry.row) cell.appendChild(h('span', { class: 'muted' }, '–'));
    else if (range.multi) cell.appendChild(PB.charts.spark(range.daily(entry.address), { width: Math.max(40, Math.min(120, range.days.length * 10)) }));
    else if (entry.error) cell.appendChild(h('span', { class: 'muted', title: '逐轮记录没读出来: ' + entry.error }, '–'));
    else if (entry.rounds === undefined) cell.appendChild(h('span', { class: 'muted', title: '正在读取逐轮记录…' }, '…'));
    else if (!entry.rounds) cell.appendChild(h('span', { class: 'muted', title: '只读模式里没有这一天的逐轮记录' }, '–'));
    else {
      var total = 0;
      cell.appendChild(PB.charts.spark([0].concat(entry.rounds.map(function (item) { total += item.pnl; return total; })), { width: 96, kind: 'line' }));
    }
    return cell;
  }

  function columns(range, onCompare, pickOpts) {
    var R = PB.R;
    function metric(key, title, tip, value, cell) {
      return { key: key, title: title, tip: tip, sort: true, value: function (entry) { return entry.row ? value(entry.row) : null; },
        cell: function (entry) { return entry.row ? cell(entry.row, entry) : h('span', { class: 'muted' }, '–'); } };
    }
    function editor(entry, field, placeholder, limit) {
      var input = h('input', { class: 'inline-edit', value: entry.item[field] || '', placeholder: placeholder, maxlength: limit, 'aria-label': placeholder });
      input.addEventListener('change', function () {
        var patch = {};
        patch[field] = input.value.trim();
        PB.watch.update(entry.item.address, patch);
      });
      input.addEventListener('keydown', function (event) { if (event.key === 'Enter') input.blur(); });
      return input;
    }
    // 名字改的是备注名(和地址旁边的菜单、地址页上改的是同一个)
    function nameEditor(entry) {
      var input = h('input', { class: 'inline-edit', value: PB.remarkOf(entry.item.address), placeholder: '起个名字', maxlength: 40, 'aria-label': '备注名' });
      input.addEventListener('change', function () { PB.rename(entry.item.address, input.value); });
      input.addEventListener('keydown', function (event) { if (event.key === 'Enter') input.blur(); });
      return input;
    }
    var list = [
      { key: 'compare', title: '对比', align: 'center', cls: 'center', tip: '勾上的地址会画进上面的对比曲线(最多 ' + SLOTS.length + ' 个)', cell: function (entry) {
        var box = h('input', { type: 'checkbox', 'aria-label': '对比这个地址' });
        box.checked = !!compared(entry.address);
        // 已经勾上的即使这一天没有成交也允许取消, 避免换日期后占满 4 个名额卡死
        box.disabled = !entry.row && !box.checked;
        if (!entry.row && box.checked) box.title = '所选日期没有成交, 点一下取消占用对比名额';
        box.addEventListener('change', function () { if (toggleCompare(entry.address)) onCompare(); else box.checked = false; });
        if (!entry.row) box.addEventListener('change', function () { if (!box.checked) { box.disabled = true; box.title = ''; } });
        return box;
      } },
      { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (entry) {
        // 备注名在旁边那一栏的输入框里, 这里只写和它不一样的平台昵称; 手机上那一栏要横着滑才看得到, 就直接写备注名
        if (PB.narrow()) return ui.address(entry.address);
        var nick = PB.names.get(entry.key) || '';
        return ui.address(entry.address, { name: nick && nick !== PB.remarkOf(entry.address) ? nick : '' });
      } },
      { key: 'label', title: '备注名', align: 'left', cls: 'left', tip: '显示在地址旁边的名字。和地址菜单里、地址页上改的是同一个; 从观察列表移除以后名字还留着', cell: nameEditor },
      metric('pnl', '净盈亏', '所选日期内的净盈亏', function (r) { return r[R.pnl]; }, function (r) { return ui.pnl(r[R.pnl]); }),
      metric('roi', 'ROI', '净盈亏 ÷ 投入(买入花掉的钱): 投进去的钱赚(亏)了百分之几, 和排行榜的 ROI 一样算', function (r) { return range.roi(r); }, function (r) { return ui.roi(r[R.pnl], range.stakeOf(r)); }),
      { key: 'rank', title: '排名', sort: true, tip: '在所选日期的全部地址里排第几: 赚了的写盈利榜上的名次, 亏了的写亏损榜上的名次(从亏得最多的数起), 和排行榜上这两张榜一样; 下面一行是一共多少个地址',
        value: function (entry) { return entry.rank == null ? null : -entry.rank; }, cell: function (entry) { return ui.standing(entry.standing); } },
      metric('rounds', '轮数', '参与并已结算的轮数', function (r) { return r[R.rounds]; }, function (r) { return fmt.int(r[R.rounds]); }),
      metric('winRate', '胜率', '盈利的轮数 ÷ 参与的轮数', calc.winRate, function (r) { return fmt.pct(calc.winRate(r)); }),
      metric('dirRate', '方向胜率', '净方向押对的比例', calc.dirRate, function (r) { return fmt.pct(calc.dirRate(r)); }),
      metric('volume', '成交额', '买入额 + 卖出额', calc.volume, function (r) { return fmt.usd(calc.volume(r)); }),
      { key: 'lean', title: '方向偏好', align: 'left', cls: 'left', cell: function (entry) { return entry.row ? ui.leanBar(entry.row[R.buy_a], entry.row[R.buy_b]) : h('span', { class: 'muted' }, '–'); } },
      { key: 'trend', title: range.multi ? '每日盈亏' : '累计盈亏', align: 'center', cls: 'center', tip: range.multi ? '所选日期里每天的盈亏' : '当天每一轮结算后的累计盈亏', cell: function (entry) {
        return trendCell(range, entry);
      } },
      { key: 'momentum', title: '近期状态', align: 'center', cls: 'center', sort: true,
        tip: range.multi ? '最后一天与整个所选区间对比(升温 / 稳健 / 转弱)' : '当前表现与近 7 天基线对比(升温 / 稳健 / 转弱), 鼠标悬停看具体胜率与 ROI 差异',
        value: function (entry) {
          if (!entry.momentum) return null;
          return entry.momentum.state === 'up' ? 3 : entry.momentum.state === 'flat' ? 2 : entry.momentum.state === 'down' ? 1 : 0;
        },
        cell: function (entry) { return momentumCell(entry); } },
      metric('last', '最后交易', '所选日期内最后一次成交的时间(精确到秒), 悬停看完整时间与距今多久', function (r) { return r[R.last] || null; }, function (r) {
        var ts = r[R.last], expectedDay = !range.multi && !range.rolling && range.dates.length === 1 ? range.dates[0] : null;
        var info = fmt.lastTrade(ts, range.offsetFor(ts), range.multi || range.rolling, expectedDay);
        return h('span', { class: 'nowrap num' + (ts > 0 ? '' : ' muted'), title: info.title || null }, info.text);
      })
    ];
    // 手机上先看净盈亏、ROI 和排名: 备注名那一栏(一个输入框, 占地方)挪到它们后面
    if (PB.narrow()) list.splice(5, 0, list.splice(2, 1)[0]);
    if (severalMarkets() && !PB.meta.snapshot && state.showOverall) {
      var rankPos = -1;
      for (var ri = 0; ri < list.length; ri++) if (list[ri].key === 'rank') { rankPos = ri; break; }
      var overallCol = {
        key: 'overall',
        title: '全站盈亏',
        sort: true,
        tip: (range.rolling ? '过去 ' + range.rolling + ' 小时里' : '所选自然日区间内') + '跨越看板全部市场的合计净盈亏及参与市场数(异步加载，点数值可看各市场明细)',
        value: function (entry) { return entry.overall ? entry.overall.pnl : null; },
        cell: function (entry) { return overallCell(entry, range); }
      };
      if (rankPos >= 0) list.splice(rankPos + 1, 0, overallCol);
      else list.push(overallCol);
    }
    if (PB.meta.online) {
      list.push({ key: 'live', title: '这一轮', align: 'left', cls: 'left', tip: '正在进行的这一轮里的净持仓, 每几秒更新一次', cell: function (entry) {
        var cell = h('span', { dataset: { live: entry.key } });
        var positions = (PB.liveData && PB.liveData.round && PB.liveData.round.positions) || [];
        fillLive(cell, positions.filter(function (position) { return position.address.toLowerCase() === entry.key; })[0]);
        return cell;
      } });
    }
    list.push({ key: 'note', title: '备注', align: 'left', cls: 'left wide', tip: '在备注里写 #标签(如 #聪明钱 #操控号) 可自动生成上方分组筛选胶囊', cell: function (entry) { return editor(entry, 'note', '写点观察或 #标签…', 200); } });
    if (state.batchMode && pickOpts) {
      var allHead = h('input', { type: 'checkbox', 'aria-label': '全选本页地址', title: '全选 / 取消全选本页' });
      allHead.addEventListener('change', function () { pickOpts.togglePage(allHead.checked); });
      pickOpts.setHead(allHead);
      list.unshift({
        key: 'pick', title: allHead, align: 'center', cls: 'center pick-col',
        cell: function (entry, idx) {
          var box = h('input', { type: 'checkbox', 'aria-label': '勾选 ' + (PB.nameOf(entry.address) || fmt.short(entry.address)) });
          box.checked = selected.has(entry.key);
          box.addEventListener('click', function (ev) {
            ev.stopPropagation();
            pickOpts.onToggle(entry.key, idx, box.checked, !!ev.shiftKey);
          });
          return h('label', { class: 'pick-hit' }, box);
        }
      });
    }
    return list;
  }

  function drawCompare(range, rows, retry, onClear) {
    var interval = PB.meta.interval, chosen = [], loading = 0, failed = null, inactive = 0;
    state.compare.forEach(function (entry) {
      var row = rows.filter(function (item) { return item.key === entry.key; })[0];
      if (!row || !row.row) { inactive++; return; }
      if (row.error) { failed = row.error; return; }
      if (row.rounds === undefined) { loading++; return; }
      if (row.rounds && row.rounds.length) chosen.push({ entry: entry, row: row });
    });
    var again = null;
    if (failed) {
      again = h('button', { class: 'btn small', type: 'button', 'data-keep': 'retry' }, '重试');
      again.addEventListener('click', retry);
    }
    var clearIdle = null;
    if (inactive && onClear) {
      clearIdle = h('button', { class: 'btn small', type: 'button' }, '清空无成交的对比项(' + inactive + ')');
      clearIdle.addEventListener('click', onClear);
    }
    if (!chosen.length) {
      if (loading) return ui.card('对比', '累计盈亏曲线', h('div', { class: 'compare-empty', role: 'status' }, '正在读取要对比的 ' + loading + ' 个地址的逐轮记录…'));
      if (failed) return ui.card('对比', '累计盈亏曲线', h('div', { class: 'compare-empty is-err' }, h('span', null, '逐轮记录没读出来：' + failed), again));
      if (inactive) return ui.card('对比', '累计盈亏曲线', h('div', { class: 'compare-empty' }, h('span', null, '已选的 ' + inactive + ' 个对比地址在所选日期没有成交（可在下表取消勾选或清空，最多 ' + SLOTS.length + ' 个）'), clearIdle));
      return ui.card('对比', '累计盈亏曲线', h('div', { class: 'compare-empty' }, h('span', null, '在下表勾选「对比」（最多 ' + SLOTS.length + ' 个）即可叠加展示累计盈亏曲线。')));
    }
    var offset = range.offsetFor(range.days.length ? range.days[range.days.length - 1].first : 0);
    var series = chosen.map(function (pick) {
      var total = 0, points = [[pick.row.rounds[0].start, 0]];
      pick.row.rounds.forEach(function (item) { total += item.pnl; points.push([item.start + interval, total]); });
      return { name: PB.nameOf(pick.row.address) || fmt.short(pick.row.address), cls: SLOTS[pick.entry.slot], points: points };
    });
    var chart = h('div');
    PB.charts.line(chart, {
      label: '累计盈亏对比', height: 260, zero: true, time: { offset: offset }, series: series,
      yFormat: PB.charts.axisMoney, valueFormat: function (value) { return fmt.signed(value); },
      head: function (x) { return fmt.dateTime(x, offset); }
    });
    var pairLink = !PB.meta.snapshot && chosen.length >= 2
      ? PB.link('/versus?mode=pair&a=' + chosen[0].row.address + '&b=' + chosen[1].row.address,
        { class: 'btn small', title: '逐轮比对前两个对比地址的成交时间、方向、作息与集群相似度' },
        '比对 ' + series[0].name + ' vs ' + series[1].name + ' 成交时间 →')
      : null;
    var card = ui.card('对比', '累计盈亏(USDT), 每一轮结算后更新',
      ui.legend(series.map(function (item) { return { cls: 'bg-' + item.cls, label: item.name, line: true }; })), chart,
      inactive && clearIdle ? h('p', { class: 'note' }, '另有 ' + inactive + ' 个已选地址在所选日期没有成交 ', clearIdle) : null,
      loading ? h('p', { class: 'note', role: 'status' }, '还有 ' + loading + ' 个地址的逐轮记录在读, 读到了加进来…') : null,
      failed ? h('p', { class: 'note' }, h('span', { class: 'loss' }, '有地址的逐轮记录没读出来(' + failed + ') '), again) : null);
    if (pairLink) card.querySelector('.card-head').appendChild(h('div', { class: 'map-tools' }, pairLink));
    return card;
  }

  function drawUndo() {
    // 最近一次移除(在哪个页面点的都算)的那几个, 一分钟以内、还没加回来的可以撤销
    var removed = PB.watch.removed;
    if (!removed || Date.now() - removed.at > 60000) return null;
    var gone = removed.items.filter(function (item) { return !PB.watch.has(item.address); });
    if (!gone.length) return null;
    var undo = h('button', { class: 'link', type: 'button' }, '撤销');
    undo.addEventListener('click', function () {
      PB.watch.restore(gone);
    });
    return h('div', { class: 'banner' }, '已从观察列表移除 ' + (gone.length === 1 ? (PB.nameOf(gone[0].address) || fmt.short(gone[0].address)) : gone.length + ' 个地址') +
      (severalMarkets() ? '(观察列表各市场共用, 所有市场都不再观察它; 备注一起删掉了, 备注名还留着)。' : '(备注一起删掉了, 备注名还留着)。'), undo);
  }
  function severalMarkets() { return (PB.meta.markets || []).length > 1; }
  // 看板管着几个市场时: 观察列表、备注名、备注各市场共用一份(在这里移除, 别的市场也不再观察), 下面的盈亏只算正在看的市场
  function sharedNote() {
    return severalMarkets() ? h('p', { class: 'note shared-note' }, '观察名单和备注各市场共用, 以下盈亏只计 ' + PB.marketLabel() + '。') : null;
  }

  function drawRemarkUndo() {
    var cleared = state.clearedRemark;
    if (!cleared || Date.now() - cleared.at > 60000) return null;
    if (cleared.kind === 'remark' && PB.remarkOf(cleared.address)) return null;
    if (cleared.kind === 'note') {
      var watched = PB.watch.get(cleared.address);
      if (!watched || (watched.note || '').trim()) return null;
    }
    var undo = h('button', { class: 'link', type: 'button' }, '撤销');
    undo.addEventListener('click', function () {
      state.clearedRemark = null;
      if (cleared.kind === 'remark') {
        PB.rename(cleared.address, cleared.remark).then(function (saved) { if (saved) PB.toast('备注名已恢复'); });
      } else if (PB.watch.get(cleared.address)) {
        PB.watch.update(cleared.address, { note: cleared.note }).then(function (saved) { if (saved) PB.toast('观察备注已恢复'); });
      }
    });
    var who = cleared.remark || fmt.short(cleared.address);
    return h('div', { class: 'banner' },
      '已清除 ' + who + ' 的' + (cleared.kind === 'remark' ? '备注名' : '观察备注') + '。', undo);
  }

  function drawRemarksTab(root, range, entries, ctx) {
    var R = PB.R;
    var undo = drawRemarkUndo();
    if (undo) root.appendChild(undo);

    if (PB.remarks.pending && !entries.length) {
      root.appendChild(h('div', { class: 'card' }, ui.empty('正在读取备注名…', '读到了就显示全部已备注的地址。')));
      return;
    }
    if (PB.remarks.failed) {
      var retryBtn = h('button', { class: 'btn small', type: 'button' }, '重新读取');
      retryBtn.addEventListener('click', function () {
        retryBtn.disabled = true;
        retryBtn.textContent = '正在读…';
        PB.remarks.reload().catch(function (error) {
          PB.toast('备注名还是没读出来: ' + ((error && error.message) || String(error)), 'bad');
          if (retryBtn.isConnected) { retryBtn.disabled = false; retryBtn.textContent = '重新读取'; }
        });
      });
      root.appendChild(h('div', { class: 'banner' },
        h('strong', { class: 'loss' }, '备注名没读出来'),
        PB.remarks.failed + '（下面只显示已读到的观察备注或本页新改的备注名）', retryBtn));
    }

    var rows = entries.map(function (entry) {
      var row = range.row(entry.address);
      var address = row ? row[0] : entry.address;
      var standing = row ? range.standing(address) : null;
      return {
        key: entry.key,
        address: address,
        remark: entry.remark,
        note: entry.note,
        watched: entry.watched,
        item: entry.item,
        row: row,
        standing: standing,
        rank: standing ? standing.rank : null
      };
    });

    if (!rows.length) {
      var emptyImport = h('button', { class: 'btn primary', type: 'button' }, '批量导入备注…');
      emptyImport.addEventListener('click', function () { openRemarkImport(); });
      root.appendChild(h('div', { class: 'card' }, ui.empty('还没有设置过备注的地址',
        '在上面直接填地址和备注名即可保存，也可以点下方按钮批量导入（默认不加入观察列表）。', emptyImport)));
      return;
    }

    var unwatchedCount = rows.filter(function (entry) { return !entry.watched; }).length;
    var watchedCount = rows.length - unwatchedCount;
    var active = rows.filter(function (entry) { return entry.row; });
    var totalPnl = PB.sum(active, function (entry) { return entry.row[R.pnl]; });
    var winners = active.filter(function (entry) { return entry.row[R.pnl] > 0; }).length;
    var losers = active.filter(function (entry) { return entry.row[R.pnl] < 0; }).length;
    var best = active.filter(function (entry) { return entry.row[R.pnl] > 0; }).sort(function (a, b) { return b.row[R.pnl] - a.row[R.pnl]; })[0];

    var box = h('div', { class: 'stack' });
    root.appendChild(box);
    box.appendChild(h('div', { class: 'kpis' },
      ui.kpi('已备注地址', fmt.int(rows.length), '未观察 ' + fmt.int(unwatchedCount) + ' · 已在观察列表 ' + fmt.int(watchedCount)),
      ui.kpi('所选区间有成交', fmt.int(active.length) + ' / ' + fmt.int(rows.length), '盈利 ' + winners + ' · 亏损 ' + losers),
      ui.kpi('合计净盈亏', fmt.compact(totalPnl, true), range.label(), { tone: ui.tone(totalPnl), title: fmt.signed(totalPnl) + ' USDT' }),
      ui.kpi('赚得最多', best ? fmt.compact(best.row[R.pnl], true) : '–', best ? (PB.nameOf(best.address) || fmt.short(best.address)) : '', { tone: best ? ui.tone(best.row[R.pnl]) : '' })));

    function metricCol(key, title, tip, value, format) {
      return {
        key: key, title: title, tip: tip, sort: true,
        value: function (entry) { return entry.row ? value(entry.row) : null; },
        cell: function (entry) { return entry.row ? format(entry.row) : h('span', { class: 'muted' }, '–'); }
      };
    }

    var cols = [
      { key: 'address', title: '地址', align: 'left', cls: 'left', sticky: true, cell: function (entry) {
        var nick = PB.names.get(entry.key) || '';
        return ui.address(entry.address, { name: nick && nick !== entry.remark ? nick : '' });
      } },
      { key: 'remark', title: '备注名', align: 'left', cls: 'left', sort: true,
        tip: '单独存在 remarks.json 中，显示在全站地址旁；不加入观察列表也能保存',
        value: function (entry) { return entry.remark || ''; },
        cell: function (entry) {
          var input = h('input', { class: 'inline-edit', value: entry.remark, placeholder: '起个名字', maxlength: 40, 'aria-label': '备注名' });
          input.addEventListener('change', function () {
            var next = PB.data.tidyName(input.value);
            if (!next && entry.remark) state.clearedRemark = { address: entry.address, remark: entry.remark, note: '', kind: 'remark', at: Date.now() };
            PB.rename(entry.address, input.value).then(function (saved) {
              if (saved) PB.toast(next ? '备注名已保存' : '备注名已清除');
            });
          });
          input.addEventListener('keydown', function (event) { if (event.key === 'Enter') input.blur(); });
          return input;
        } },
      { key: 'watchNote', title: '观察状态 / 观察备注', align: 'left', cls: 'left wide',
        tip: '已在观察列表的地址可直接编辑观察备注；未加入观察列表的可点右侧按钮一键加入',
        cell: function (entry) {
          if (entry.watched && entry.item) {
            var input = h('input', { class: 'inline-edit', value: entry.item.note || '', placeholder: '写点观察…', maxlength: 200, 'aria-label': '观察备注' });
            input.addEventListener('change', function () { PB.watch.update(entry.item.address, { note: input.value.trim() }); });
            input.addEventListener('keydown', function (event) { if (event.key === 'Enter') input.blur(); });
            return input;
          }
          var join = h('button', { class: 'btn small', type: 'button', title: '加入观察列表，方便追踪实时持仓与对比曲线' }, '+ 加观察');
          join.addEventListener('click', function () {
            join.disabled = true;
            PB.watch.add(entry.address).then(function (saved) {
              if (saved) PB.toast('已加入观察列表');
              else if (join.isConnected) join.disabled = false;
            });
          });
          return h('span', { class: 'remark-state' }, h('span', { class: 'muted' }, '未观察'), join);
        } },
      metricCol('pnl', '净盈亏', '所选日期内的净盈亏', function (r) { return r[R.pnl]; }, function (r) { return ui.pnl(r[R.pnl]); }),
      metricCol('roi', 'ROI', '净盈亏 ÷ 投入(买入花掉的钱)', function (r) { return range.roi(r); }, function (r) { return ui.roi(r[R.pnl], range.stakeOf(r)); }),
      metricCol('rounds', '轮数', '参与并已结算的轮数', function (r) { return r[R.rounds]; }, function (r) { return fmt.int(r[R.rounds]); }),
      metricCol('winRate', '胜率', '盈利的轮数 ÷ 参与的轮数', calc.winRate, function (r) { return fmt.pct(calc.winRate(r)); }),
      metricCol('volume', '成交额', '买入额 + 卖出额', calc.volume, function (r) { return fmt.usd(calc.volume(r)); }),
      metricCol('last', '最后交易', '所选日期内最后一次成交的时间(精确到秒), 悬停看完整时间与距今多久', function (r) { return r[R.last] || null; }, function (r) {
        var ts = r[R.last], expectedDay = !range.multi && !range.rolling && range.dates.length === 1 ? range.dates[0] : null;
        var info = fmt.lastTrade(ts, range.offsetFor(ts), range.multi || range.rolling, expectedDay);
        return h('span', { class: 'nowrap num' + (ts > 0 ? '' : ' muted'), title: info.title || null }, info.text);
      }),
      { key: 'actions', title: '操作', align: 'center', cls: 'center', cell: function (entry) {
        if (entry.remark) {
          var clearName = h('button', { class: 'btn small', type: 'button', title: '清除这个地址的备注名（不影响观察列表）' }, '清备注名');
          clearName.addEventListener('click', function () {
            state.clearedRemark = { address: entry.address, remark: entry.remark, note: '', kind: 'remark', at: Date.now() };
            PB.rename(entry.address, '').then(function (saved) { if (saved) PB.toast('备注名已清除'); });
          });
          return clearName;
        }
        if (entry.watched && (entry.note || '').trim()) {
          var clearNote = h('button', { class: 'btn small', type: 'button', title: '清空这个地址的观察备注（仍保留在观察列表）' }, '清备注');
          clearNote.addEventListener('click', function () {
            state.clearedRemark = { address: entry.address, remark: '', note: entry.note, kind: 'note', at: Date.now() };
            PB.watch.update(entry.address, { note: '' }).then(function (saved) { if (saved) PB.toast('观察备注已清空'); });
          });
          return clearNote;
        }
        return h('span', { class: 'muted' }, '–');
      } }
    ];
    if (PB.narrow()) cols.splice(3, 0, cols.splice(2, 1)[0]);

    var holder = h('div', { class: 'watch-table' }), shown = [];
    function pageRows() { return shown.slice((state.remarkPager.page - 1) * state.remarkPager.size, state.remarkPager.page * state.remarkPager.size); }
    function drawTable() {
      var col = cols.filter(function (item) { return item.key === state.remarkSort; })[0];
      if (!col || !col.value) { state.remarkSort = 'pnl'; col = cols.filter(function (item) { return item.key === 'pnl'; })[0]; }
      var sign = state.remarkDir === 'asc' ? 1 : -1;
      var q = state.remarkQuery.trim().toLowerCase();
      shown = rows.filter(function (entry) {
        if (state.remarkScope === 'unwatched' && entry.watched) return false;
        if (state.remarkScope === 'watched' && !entry.watched) return false;
        if (state.remarkScope === 'active' && !entry.row) return false;
        if (!q) return true;
        return entry.key.indexOf(q) >= 0 ||
          (entry.remark || '').toLowerCase().indexOf(q) >= 0 ||
          (entry.note || '').toLowerCase().indexOf(q) >= 0 ||
          (PB.names.get(entry.key) || '').toLowerCase().indexOf(q) >= 0;
      });
      shown.sort(function (a, b) {
        var x = col.value(a), y = col.value(b);
        if (state.remarkSort === 'remark') {
          var ax = x || '', by = y || '';
          if (!ax && by) return 1;
          if (ax && !by) return -1;
          var cmp = ax.localeCompare(by, 'zh-Hans-CN');
          return cmp ? cmp * sign : a.key.localeCompare(b.key);
        }
        if (x == null) return y == null ? (a.remark || a.key).localeCompare(b.remark || b.key, 'zh-Hans-CN') : 1;
        if (y == null) return -1;
        return x === y ? (a.remark || a.key).localeCompare(b.remark || b.key, 'zh-Hans-CN') : (x < y ? -sign : sign);
      });
      var pages = Math.max(1, Math.ceil(shown.length / state.remarkPager.size));
      if (state.remarkPager.page > pages) state.remarkPager.page = pages;
      var currentPage = pageRows();
      PB.data.wantNames(currentPage.map(function (entry) { return entry.address; }));
      PB.clear(holder).appendChild(shown.length ? ui.table({
        columns: cols, rows: currentPage, sort: { key: state.remarkSort, dir: state.remarkDir }, stickyHead: true,
        onSort: function (key) {
          if (state.remarkSort === key) state.remarkDir = state.remarkDir === 'desc' ? 'asc' : 'desc';
          else { state.remarkSort = key; state.remarkDir = key === 'remark' ? 'asc' : 'desc'; }
          state.remarkPager.page = 1;
          drawTable();
        },
        onRow: function (entry) { PB.go('/address/' + entry.address); }
      }) : ui.empty('没有符合条件的已备注地址', q || state.remarkScope !== 'all' ? '换个搜索词，或切回「全部」查看所有已备注地址。' : ''));
      if (shown.length > state.remarkPager.size) holder.appendChild(ui.pager(shown.length, state.remarkPager, drawTable));
    }

    var scopeSeg = ui.seg([
      { value: 'all', label: '全部 (' + fmt.int(rows.length) + ')' },
      { value: 'unwatched', label: '仅备注/未观察 (' + fmt.int(unwatchedCount) + ')' },
      { value: 'watched', label: '已观察 (' + fmt.int(watchedCount) + ')' },
      { value: 'active', label: '区间有成交 (' + fmt.int(active.length) + ')' }
    ], state.remarkScope, function (value) {
      state.remarkScope = value;
      state.remarkPager.page = 1;
      drawTable();
    }, '筛选已备注地址');
    var search = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '搜地址、备注名、观察备注、昵称', value: state.remarkQuery, 'aria-label': '在全部已备注地址里搜索' });
    search.addEventListener('input', PB.debounce(function () { state.remarkQuery = search.value; state.remarkPager.page = 1; drawTable(); }, 180));
    var csvBtn = h('button', { class: 'btn', type: 'button', title: '把当前筛选出的全部已备注地址导出成 CSV' }, '导出 CSV');
    csvBtn.addEventListener('click', function () {
      var usd = function (value) { return (value / PB.MICRO).toFixed(6); }, ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
      var scopeText = state.remarkScope === 'unwatched' ? '仅备注(未观察)' : state.remarkScope === 'watched' ? '已在观察列表' : state.remarkScope === 'active' ? '所选区间有成交' : '全部已备注地址';
      var info = PB.rangeNotes(range, [
        ['筛选范围', scopeText + (state.remarkQuery.trim() ? ' · 搜索 "' + state.remarkQuery.trim() + '"' : '')],
        ['地址数', shown.length + ' 个'],
        ['注意', '这份表带着你的备注名和观察备注(私人的), 发给别人之前先看一眼']
      ]);
      var spanTag = range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '');
      PB.csv(PB.partialName('predict-remarks-' + PB.fileTag() + spanTag + '.csv', info.partial),
        ['地址', '备注名', '是否观察', '观察备注', '平台昵称', '净盈亏', 'ROI', '轮数', '胜率', '成交额'],
        shown.map(function (entry) {
          var r = entry.row, nick = PB.names.get(entry.key) || '';
          return [entry.address, entry.remark, entry.watched ? '是' : '否', entry.note || '', nick].concat(r
            ? [usd(r[R.pnl]), ratio(range.roi(r)), r[R.rounds], ratio(calc.winRate(r)), usd(calc.volume(r))]
            : ['', '', '', '', '']);
        }), info.notes);
    });

    drawTable();
    box.appendChild(h('section', { class: 'card flush' },
      h('div', { class: 'toolbar' }, scopeSeg, search, h('span', { class: 'spacer' }), csvBtn),
      holder));
  }

  PB.views.watch = {
    title: '观察列表',
    usesRange: true,
    usesRolling: true,
    wantsLive: true,
    keepsParams: true,
    load: function (ctx) {
      return PB.data.spanRange(ctx).then(function (range) {
        var addresses = PB.watch.addresses();
        PB.data.wantNames(addresses);
        state.compare = state.compare.filter(function (entry) { return PB.watch.has(entry.key); });
        if (!state.touched && !state.compare.length) {     // 第一次进来: 默认对比盈亏最多的三个
          addresses.map(function (address) { return range.row(address); }).filter(Boolean)
            .sort(function (a, b) { return Math.abs(b[PB.R.pnl]) - Math.abs(a[PB.R.pnl]); }).slice(0, 3)
            .forEach(function (row, slot) { state.compare.push({ key: row[0].toLowerCase(), slot: slot }); });
        }
        return { range: range };       // 逐轮记录等汇总画出来以后再取(见 draw 里的 fetchRounds)
      });
    },
    draw: function (root, data, ctx) {
      var range = data.range, R = PB.R;
      PB.currentRange = range;
      var mount = h('div', { class: 'watch-root' });
      root.appendChild(mount);
      activeView = { node: mount, ctx: ctx };

      var paramTab = (ctx && ctx.params && ctx.params.tab) === 'remarks' ? 'remarks' : '';
      if (paramTab !== writtenTab) {
        state.tab = paramTab === 'remarks' ? 'remarks' : 'watch';
        writtenTab = paramTab;
      }
      function switchTab(next) {
        if (state.tab === next) return;
        state.tab = next;
        writtenTab = next === 'remarks' ? 'remarks' : '';
        var nextParams = next === 'remarks' ? { tab: 'remarks' } : {};
        if (ctx) ctx.params = nextParams;
        PB.setParams(nextParams);
        ctx.redraw();
      }

      var remarkEntries = PB.remarkEntries ? PB.remarkEntries() : [];
      var remarkOnlyCount = remarkEntries.filter(function (entry) { return !entry.watched; }).length;
      var tabSeg = ui.seg([
        { value: 'watch', label: '观察列表' + (PB.watch.pending ? '' : ' (' + fmt.int(PB.watch.items.length) + ')') },
        { value: 'remarks', label: '全部备注' + (PB.remarks.pending ? '' : ' (' + fmt.int(remarkEntries.length) + ')'), title: '查看全部设置过备注名或观察备注的地址（含未加入观察列表的）' }
      ], state.tab, switchTab, '切换查看观察列表或全部备注');

      var rightControls;
      if (state.tab === 'remarks') {
        var rAddr = h('input', { class: 'input', placeholder: '粘贴地址 (0x…)', 'aria-label': '要起备注名的地址', spellcheck: 'false', style: { width: '260px', 'max-width': '100%' } });
        var rName = h('input', { class: 'input', placeholder: '备注名(最多 40 字)', maxlength: 40, 'aria-label': '备注名', style: { width: '150px' } });
        var rSave = h('button', { class: 'btn primary', type: 'button' }, '保存备注名');
        function saveRemark() {
          var found = (rAddr.value.match(/0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g) || [])[0];
          if (!found) { PB.toast('没有找到有效地址: 地址是 0x 开头、后面 40 位十六进制字符', 'bad', 0, true); return; }
          var text = PB.data.tidyName(rName.value);
          if (!text) { PB.toast('先填一个备注名', 'bad', 0, true); rName.focus(); return; }
          rAddr.blur();
          rName.blur();
          PB.rename(found, text).then(function (saved) {
            if (saved) {
              PB.toast('备注名已保存');
              if (rAddr.isConnected) { rAddr.value = ''; rName.value = ''; }
            } else if (saved === null) {
              PB.toast('这个地址已经是这个备注名了', '', 0, true);
            }
          });
        }
        rSave.addEventListener('click', saveRemark);
        [rAddr, rName].forEach(function (node) { node.addEventListener('keydown', function (event) { if (event.key === 'Enter') saveRemark(); }); });
        var rImport = h('button', { class: 'btn', type: 'button', title: '批量粘贴或从 TXT / CSV / JSON 文件导入备注名（默认不加入观察列表）' }, '批量导入');
        rImport.addEventListener('click', function () { openRemarkImport(); });
        var remarkNameCount = Object.keys(PB.remarks.shown || {}).length;
        var rExport = remarkNameCount ? h('button', { class: 'btn', type: 'button', title: '导出为 remarks.json，可再次批量导入或直接放到数据目录里备份恢复' }, '导出 JSON') : null;
        if (rExport) rExport.addEventListener('click', exportRemarksJson);
        rightControls = h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } }, rAddr, rName, rSave, rImport, rExport);
      } else {
        var input = h('input', { class: 'input', placeholder: '粘贴地址, 可以一次贴多个', 'aria-label': '要添加的地址', spellcheck: 'false', style: { width: '360px', 'max-width': '100%' } });
        var label = h('input', { class: 'input', placeholder: '备注名(可不填)', maxlength: 40, 'aria-label': '备注名', style: { width: '160px' } });
        var add = h('button', { class: 'btn primary', type: 'button' }, '添加');
        function submit() {
          var found = (input.value.match(/0x[0-9a-fA-F]{40}(?![0-9a-fA-F])/g) || []).map(function (address, position) {
            return { address: address, label: position === 0 ? label.value.trim() : '', note: '' };
          });
          if (!found.length) { PB.toast('没有找到地址: 地址是 0x 开头、后面 40 位十六进制字符', 'bad', 0, true); return; }
          addMany(found, function (done) { return done.added ? '已添加 ' + done.added + ' 个地址' : done.named ? '备注名改好了' : '这些地址已经在列表里了'; });
        }
        add.addEventListener('click', submit);
        [input, label].forEach(function (node) { node.addEventListener('keydown', function (event) { if (event.key === 'Enter') submit(); }); });
        var importButton = h('button', { class: 'btn', type: 'button' }, '批量导入');
        importButton.addEventListener('click', openImport);
        var fromTopButton = h('button', {
          class: 'btn', type: 'button',
          title: '按任意市场(如 BTC 5m / 全部 BTC)和自定义时间范围批量提取盈利前 N 名并导入观察列表或导出 CSV'
        }, '从榜单导入 Top N…');
        fromTopButton.addEventListener('click', function () {
          if (!PB.openTopExtractor) return;
          var end = range.dates && range.dates.length ? range.dates[range.dates.length - 1] : PB.today();
          var days = range.dates && range.dates.length > 1 ? range.dates.length : 10;
          PB.openTopExtractor({ scope: (PB.meta && PB.meta.series) || '', end: end, days: days });
        });
        var exportButton = h('button', { class: 'btn', type: 'button', title: '导出成 JSON, 可以再导入, 也可以直接放到启动看板的目录里当 watchlist.json' }, '导出');
        exportButton.addEventListener('click', exportList);
        rightControls = h('div', { class: 'addr-row', style: { 'flex-wrap': 'wrap' } }, input, label, add, fromTopButton, importButton, PB.watch.items.length ? exportButton : null);
      }

      var subText = state.tab === 'remarks'
        ? (PB.remarks.pending ? '正在读取…' : fmt.int(remarkEntries.length) + ' 个已备注地址' + (remarkOnlyCount ? '（其中 ' + fmt.int(remarkOnlyCount) + ' 个未加入观察列表）' : '')) + ' · ' +
          (PB.meta.snapshot ? '改动只保存在这个浏览器里' : '备注名保存在 remarks.json，观察备注保存在 watchlist.json')
        : (PB.watch.pending ? '正在读取…' : fmt.int(PB.watch.items.length) + ' 个地址') + ' · ' +
          (PB.meta.snapshot ? '改动只保存在这个浏览器里' : '保存在本机的 watchlist.json 里') + ' · 在任何地方点地址前面的 ☆ 都可以加进来';

      mount.appendChild(h('div', { class: 'page-head' },
        h('div', null,
          h('div', { class: 'watch-head-row' }, h('h1', null, state.tab === 'remarks' ? '全部备注' : '观察列表'), tabSeg),
          h('div', { class: 'sub' }, subText),
          sharedNote()),
        rightControls));

      if (state.tab === 'remarks') {
        drawRemarksTab(mount, range, remarkEntries, ctx);
        return;
      }

      var undo = drawUndo();
      if (undo) mount.appendChild(undo);

      // 还在读(页面先画出来了): 读到了会发 'watch', 这一页跟着重画
      if (PB.watch.pending) {
        mount.appendChild(h('div', { class: 'card' }, ui.empty('正在读取观察列表…', '读到了就显示; 读到以前先不能添加或移除地址。')));
        return;
      }
      // 打开页面时观察列表没读出来: 不能当它是空的(这时候加地址一存, 看板上存着的列表就被冲掉了), 给一个重新读取
      if (PB.watch.failed) {
        var again = h('button', { class: 'btn primary', type: 'button' }, '重新读取');
        again.addEventListener('click', function () {
          again.disabled = true;
          again.textContent = '正在读…';
          // 读到了会发 'watch', 这一页跟着重画; 没读到就说一声, 按钮恢复
          PB.watch.reload().catch(function (error) {
            PB.toast('还是没读出来: ' + ((error && error.message) || String(error)), 'bad');
            if (again.isConnected) { again.disabled = false; again.textContent = '重新读取'; }
          });
        });
        mount.appendChild(h('div', { class: 'card' }, ui.empty('观察列表没读出来', PB.watch.failed +
          '。看板上存着的列表没有动过; 读出来之前先不能添加或移除地址, 免得把它冲掉。', again)));
        return;
      }

      if (!PB.watch.items.length) {
        var actions = [];
        if (PB.openTopExtractor) {
          var openTop = h('button', { class: 'btn primary', type: 'button' }, '按市场/日期提取 Top N 导入…');
          openTop.addEventListener('click', function () {
            var end = range.dates && range.dates.length ? range.dates[range.dates.length - 1] : PB.today();
            PB.openTopExtractor({ scope: (PB.meta && PB.meta.series) || '', end: end, days: 10 });
          });
          actions.push(openTop);
        }
        if (range.rows.length) {
          var quick = h('button', { class: 'btn', type: 'button' }, '把当前盈利榜前 10 名加进来');
          quick.addEventListener('click', function () {
            addMany(range.rows.slice(0, 10).map(function (row) { return { address: row[0], label: '', note: '' }; }),
              function (done) { return '已添加 ' + done.added + ' 个地址'; });
          });
          actions.push(quick);
        }
        if (remarkEntries.length) {
          var viewRemarks = h('button', { class: 'btn', type: 'button' }, '查看已备注的 ' + fmt.int(remarkEntries.length) + ' 个地址 →');
          viewRemarks.addEventListener('click', function () { switchTab('remarks'); });
          actions.push(viewRemarks);
        }
        mount.appendChild(h('div', { class: 'card' }, ui.empty('还没有观察的地址',
          '在上面粘贴地址, 或者到排行榜里点地址前面的 ☆。加进来以后可以对比它们的盈亏曲线、给它们写备注, 实时监控里也会单独盯着它们。',
          actions.length ? h('div', { class: 'addr-row', style: { 'justify-content': 'center', 'flex-wrap': 'wrap' } }, actions) : null)));
        return;
      }

      var rows = buildRows(range);
      var active = rows.filter(function (entry) { return entry.row; });
      var total = PB.sum(active, function (entry) { return entry.row[R.pnl]; });
      var winners = active.filter(function (entry) { return entry.row[R.pnl] > 0; }).length;
      var best = active.filter(function (entry) { return entry.row[R.pnl] > 0; }).sort(function (a, b) { return b.row[R.pnl] - a.row[R.pnl]; })[0];
      var box = h('div', { class: 'stack' });
      mount.appendChild(box);
      box.appendChild(h('div', { class: 'kpis' },
        ui.kpi('合计净盈亏', fmt.compact(total, true), range.label(), { tone: ui.tone(total), title: fmt.signed(total) + ' USDT' }),
        ui.kpi('有成交的地址', fmt.int(active.length) + ' / ' + fmt.int(rows.length), '盈利 ' + winners + ' · 亏损 ' + active.filter(function (entry) { return entry.row[R.pnl] < 0; }).length),
        ui.kpi('合计成交额', fmt.compact(PB.sum(active, function (entry) { return calc.volume(entry.row); })), '买入额 + 卖出额'),
        ui.kpi('赚得最多', best ? fmt.compact(best.row[R.pnl], true) : '–', best ? (PB.nameOf(best.address) || fmt.short(best.address)) : '', { tone: best ? ui.tone(best.row[R.pnl]) : '' })));
      var compareBox = h('div');
      box.appendChild(compareBox);
      // 对比图是逐轮记录回来以后才画的(不在整页重画里): 画完自己让图表按宽度画出来
      function clearIdleCompare() {
        var activeKeys = new Set(active.map(function (entry) { return entry.key; }));
        state.compare = state.compare.filter(function (entry) { return activeKeys.has(entry.key); });
        state.touched = true;
        drawTable();
        paintCompare();
      }
      function paintCompare() {
        ui.keepFocus(compareBox, function () { PB.clear(compareBox).appendChild(drawCompare(range, rows, retryRounds, clearIdleCompare)); });
        PB.charts.flush();
      }
      // 取逐轮记录: 先取勾了对比的(对比图要), 再取表格这一页上的(当天的迷你曲线; 多天的只要勾了对比的)。
      // 一批 ROUND_BATCH 个、同时三批, 每批回来就先补上那几格(对比的那几个回来了就先画对比图, 不等别的批);
      // 哪一批没取到只是那一批标着出错(可以重试), 别的照常。取过的不再取; 翻到别的页再取那一页的
      function fetchRounds() {
        var wanted = function (entry) { return entry.row && entry.rounds === undefined && !entry.error && !entry.loading; };
        var first = rows.filter(function (entry) { return wanted(entry) && compared(entry.address); });
        var then = range.multi ? [] : pageRows().filter(function (entry) { return wanted(entry) && !compared(entry.address); });
        var want = first.concat(then);
        paintCompare();
        if (!want.length) return;
        want.forEach(function (entry) { entry.loading = true; });
        var batches = [];
        for (var i = 0; i < want.length; i += ROUND_BATCH) batches.push(want.slice(i, i + ROUND_BATCH));
        // 第一批是在这一页挂到页面上之前就发出去的, 所以这里不看 box 在不在页面上(重画时同一个地址不会再发一遍, 见 roundsJob)
        PB.mapLimit(batches, 3, function (batch) {
          return Promise.all(roundsJob(range, batch).map(function (job, index) {
            var entry = batch[index];
            return job.then(function (found) { entry.rounds = found; }, function (error) { entry.error = (error && error.message) || String(error); })
              .then(function () { entry.loading = false; });
          })).then(function () {
            if (!box.isConnected) return;
            fillTrends(batch);
            paintTrendNote();
            if (batch.some(function (entry) { return compared(entry.address); })) paintCompare();
          });
        });
      }
      // 有几批逐轮记录没读出来: 表格上方说一声, "重试"只重新要没读出来的那些
      var trendNote = h('span', { class: 'note loss', role: 'status' });
      function paintTrendNote() {
        var broken = rows.filter(function (entry) { return entry.error; });
        PB.clear(trendNote);
        if (!broken.length || range.multi) return;
        var again = h('button', { class: 'btn small', type: 'button' }, '重试');
        again.addEventListener('click', function () { again.disabled = true; retryRounds(); });
        trendNote.appendChild(document.createTextNode('有 ' + broken.length + ' 个地址的逐轮记录没读出来(' + broken[0].error + '), 迷你曲线先空着 '));
        trendNote.appendChild(again);
      }
      function retryRounds() {
        var again = rows.filter(function (entry) { return entry.error; });
        forgetFailed(range);
        again.forEach(function (entry) { entry.error = null; });
        fetchRounds();
        fillTrends(again);
        paintTrendNote();
      }
      // 只换表格里"累计盈亏"那几格, 不重画整张表(正在填的备注名、备注不受影响)。entries: 只换这几个地址的(默认全部)
      function fillTrends(entries) {
        var byKey = new Map();
        (entries || rows).forEach(function (entry) { byKey.set(entry.key, entry); });
        Array.prototype.forEach.call(holder.querySelectorAll('[data-trend]'), function (cell) {
          var entry = byKey.get(cell.getAttribute('data-trend'));
          if (entry) cell.parentNode.replaceChild(trendCell(range, entry), cell);
        });
      }
      // 近期状态(当前 vs 近 7 天基线): 后台非阻塞加载, 到位后只替换 [data-mom] 单元格不打断输入
      function fillMomentum() {
        var byKey = new Map();
        rows.forEach(function (entry) { byKey.set(entry.key, entry); });
        Array.prototype.forEach.call(holder.querySelectorAll('[data-mom]'), function (cell) {
          var entry = byKey.get(cell.getAttribute('data-mom'));
          if (entry) cell.parentNode.replaceChild(momentumCell(entry), cell);
        });
      }
      function applyMultiMomentum() {
        if (!range.multi || !active.length) return;
        var lastDay = range.days[range.days.length - 1];
        rows.forEach(function (entry) {
          var cur = lastDay ? lastDay.index.get(entry.key) : null;
          entry.momentum = cur && entry.row ? calc.watchMomentum(cur, null, entry.row, range) : null;
        });
      }
      function fetchMomentum() {
        if (!active.length || range.multi) return;
        var mom = momentumCacheFor(range);
        if (mom.base) return;
        if (mom.failedAt && Date.now() - mom.failedAt < MOMENTUM_RETRY_MS) return;
        if (!mom.inflight) {
          mom.failedAt = 0;
          mom.inflight = PB.data.range(range.end, 7).then(function (base) {
            mom.base = base;
            mom.inflight = null;
            return base;
          }, function () {
            mom.failedAt = Date.now();
            mom.inflight = null;
            return null;
          });
        }
        mom.inflight.then(function (base) {
          if (!box.isConnected) return;
          rows.forEach(function (entry) {
            if (!entry.row) return;
            var val = base ? calc.watchMomentum(entry.row, range, base.row(entry.address), base) : null;
            entry.momentum = val;
            if (base) mom.map.set(entry.key, val);
          });
          if (state.sort === 'momentum' && !holder.contains(document.activeElement)) {
            drawTable();
            fetchRounds();
          } else {
            fillMomentum();
          }
        });
      }
      // 跨市场全站盈亏: 后台非阻塞加载 /api/overall, 到位后只替换 [data-overall] 单元格不打断输入
      function fillOverall() {
        var byKey = new Map();
        rows.forEach(function (entry) { byKey.set(entry.key, entry); });
        Array.prototype.forEach.call(holder.querySelectorAll('[data-overall]'), function (cell) {
          var entry = byKey.get(cell.getAttribute('data-overall'));
          if (entry) cell.parentNode.replaceChild(overallCell(entry, range), cell);
        });
      }
      function fetchOverall() {
        if (!severalMarkets() || PB.meta.snapshot || !state.showOverall || !rows.length) return;
        var cache = overallCacheFor(range);
        var includesToday = !!(range.rolling || (range.dates && range.dates.indexOf(PB.today()) >= 0));
        var staleLive = includesToday && cache.fetchedAt > 0 && (Date.now() - cache.fetchedAt > OVERALL_LIVE_TTL_MS);
        function unasked(entry) { return !cache.asked.has(entry.key); }
        if (cache.map && !cache.pending && !staleLive && !rows.some(unasked)) return;
        if (cache.failedAt && Date.now() - cache.failedAt < MOMENTUM_RETRY_MS) return;
        if (!cache.inflight) {
          cache.failedAt = 0;
          var keys = rows.map(function (entry) { return entry.key; });
          var curSettled = !range.rolling && range.days
            ? range.days.reduce(function (sum, d) { return sum + ((d && d.rounds) ? d.rounds.length : 0); }, 0)
            : 0;
          cache.inflight = askOverall(range, keys).then(function (replies) {
            var map = new Map(), mList = [], pending = 0, anyCurPending = false;
            replies.forEach(function (reply) {
              calc.overallRows(reply).forEach(function (r) { map.set(r.address.toLowerCase(), r); });
              mList = reply.markets || [];
              var pendingMarkets = mList.filter(function (m) { return m && m.pending > 0; }).length;
              var curMarket = mList.filter(function (m) { return m && m.series === PB.meta.series; })[0] || null;
              var curBehind = !range.rolling && curMarket && !curMarket.failed && curSettled > 0 && (curMarket.settled || 0) < curSettled;
              var curPending = !!(curMarket && curMarket.pending > 0) || !!curBehind;
              anyCurPending = anyCurPending || curPending;
              pending = Math.max(pending, reply.pending || 0, pendingMarkets, curPending ? 1 : 0);
            });
            if (overallCache === cache) {
              cache.map = map;
              cache.asked = new Set(keys);
              cache.markets = mList;
              cache.pending = pending;
              cache.curPending = anyCurPending;
              cache.fetchedAt = Date.now();
            }
            cache.inflight = null;
            return overallCache === cache ? cache : null;
          }, function () {
            if (overallCache === cache) cache.failedAt = Date.now();
            cache.inflight = null;
            return null;
          });
        }
        cache.inflight.then(function (got) {
          if (!box.isConnected || !got || overallCache !== cache) return;
          // 计时器到点时用现在这一版页面去问(这期间页面重画过的话, 定计时器的那一版已经不在了, 以前就停在"整理中…")
          got.retry = fetchOverall;
          got.retryBox = box;
          rows.forEach(function (entry) {
            entry.overall = got.asked.has(entry.key) ? got.map.get(entry.key) || null : undefined;
          });
          if (state.sort === 'overall' && !holder.contains(document.activeElement)) {
            drawTable();
            fetchRounds();
          } else {
            fillOverall();
          }
          if (got.pending > 0 && got.tries < OVERALL_MAX_TRIES && !got.timer) {
            got.tries++;
            got.timer = setTimeout(function retryOverall() {
              got.timer = null;
              if (overallCache !== got || !got.retryBox || !got.retryBox.isConnected) return;
              if (document.hidden) { got.timer = setTimeout(retryOverall, 2000); return; }
              got.retry();
            }, OVERALL_POLL_MS);
          }
          if (rows.some(unasked)) fetchOverall();        // 正在问的时候又加进来的: 接着问
        });
      }
      // 表格这一页上的(按现在的排序、搜索、标签)
      function pageRows() { return shown.slice((state.pager.page - 1) * state.pager.size, state.pager.page * state.pager.size); }

      // 清理已不在观察列表里的勾选项
      var validKeys = new Set(rows.map(function (entry) { return entry.key; }));
      selected.forEach(function (k) { if (!validKeys.has(k)) selected.delete(k); });

      function collectTagStats() {
        var counts = Object.create(null), labels = Object.create(null), untagged = 0;
        rows.forEach(function (entry) {
          if (!entry.tags.length) { untagged++; return; }
          entry.tags.forEach(function (t) {
            counts[t.key] = (counts[t.key] || 0) + 1;
            if (!labels[t.key]) labels[t.key] = t.label;
          });
        });
        var list = Object.keys(counts).map(function (k) { return { key: k, label: labels[k], count: counts[k] }; });
        list.sort(function (a, b) { return b.count - a.count || a.label.localeCompare(b.label, 'zh-Hans-CN'); });
        return { list: list, untagged: untagged };
      }

      var tagBar = h('div', { class: 'watch-tags-bar' });
      var batchBar = h('div', { class: 'board-batch-bar' });
      var headCheck = null;
      var pickOpts = {
        setHead: function (el) { headCheck = el; },
        onToggle: function (key, idx, checked, shift) {
          var page = pageRows();
          if (shift && lastPickIdx >= 0 && lastPickIdx < page.length && idx >= 0 && idx < page.length) {
            var lo = Math.min(lastPickIdx, idx), hi = Math.max(lastPickIdx, idx);
            for (var i = lo; i <= hi; i++) {
              if (checked) selected.add(page[i].key);
              else selected.delete(page[i].key);
            }
            syncVisibleBoxes();
          } else {
            if (checked) selected.add(key);
            else selected.delete(key);
          }
          lastPickIdx = idx;
          syncHeadCheck();
          paintBatchBar();
        },
        togglePage: function (checked) {
          pageRows().forEach(function (entry) {
            if (checked) selected.add(entry.key);
            else selected.delete(entry.key);
          });
          syncVisibleBoxes();
          syncHeadCheck();
          paintBatchBar();
        }
      };
      function syncVisibleBoxes() {
        var boxes = holder.querySelectorAll('tbody .pick-col input[type="checkbox"]');
        var page = pageRows();
        for (var i = 0; i < boxes.length && i < page.length; i++) boxes[i].checked = selected.has(page[i].key);
      }
      function syncHeadCheck() {
        if (!headCheck) return;
        var page = pageRows();
        if (!page.length) { headCheck.checked = false; headCheck.indeterminate = false; return; }
        var hit = 0;
        page.forEach(function (entry) { if (selected.has(entry.key)) hit++; });
        headCheck.checked = hit === page.length;
        headCheck.indeterminate = hit > 0 && hit < page.length;
      }
      function selectedEntries() {
        return rows.filter(function (entry) { return selected.has(entry.key); });
      }
      function openBatchTagModal(entries) {
        var tagStats = collectTagStats();
        var mode = 'add';
        var input = h('input', {
          class: 'input', maxlength: 24, placeholder: '输入标签名，如 聪明钱 / 操控号 / 尾盘',
          'aria-label': '标签名称', style: { width: '100%' }
        });
        var modeSeg = ui.seg([
          { value: 'add', label: '追加 #标签' },
          { value: 'remove', label: '移除该 #标签' }
        ], mode, function (next) { mode = next; }, '批量标签操作');
        var quickRow = null;
        if (tagStats.list.length) {
          quickRow = h('div', { class: 'watch-tag-picks' },
            h('span', { class: 'muted', style: { 'font-size': '12px' } }, '已有标签：'),
            tagStats.list.slice(0, 12).map(function (t) {
              var b = h('button', { class: 'btn small ghost', type: 'button' }, t.label);
              b.addEventListener('click', function () { input.value = t.label.slice(1); input.focus(); });
              return b;
            }));
        }
        var cancel = h('button', { class: 'btn', type: 'button' }, '取消');
        var ok = h('button', { class: 'btn primary', type: 'button' }, '应用到 ' + entries.length + ' 个地址');
        cancel.addEventListener('click', ui.closeModal);
        function apply() {
          var clean = normalizeTagName(input.value);
          if (!clean) { PB.toast('请输入有效标签名（中英文、数字、下划线或短横线）', 'bad', 0, true); input.focus(); return; }
          ok.disabled = true;
          batchTagWatch(entries.map(function (e) { return e.address; }), clean, mode).then(function (saved) {
            if (saved) {
              ui.closeModal();
              var skipped = mode === 'remove' ? 0 : batchTagWatch.tooLong;
              PB.toast((mode === 'remove' ? '已从 ' : '已为 ') + (entries.length - skipped) + ' 个地址' + (mode === 'remove' ? '移除 #' : '加上 #') + clean +
                (skipped ? '; ' + skipped + ' 个地址的观察备注快满 200 字了, 没加上' : ''), skipped ? 'bad' : '', skipped ? 6000 : 0);
            } else {
              ok.disabled = false;
            }
          });
        }
        ok.addEventListener('click', apply);
        input.addEventListener('keydown', function (ev) { if (ev.key === 'Enter') apply(); });
        ui.modal('批量打 #标签（' + entries.length + ' 个地址）', h('div', { class: 'stack', style: { gap: '10px' } },
          h('p', { class: 'note', style: { margin: 0 } }, '标签会写入观察备注末尾（自动去重），可在观察列表上方一键按分组筛选。'),
          modeSeg, input, quickRow), [cancel, ok]);
        setTimeout(function () { if (input.isConnected) input.focus(); }, 30);
      }
      function paintBatchBar() {
        PB.clear(batchBar);
        if (!state.batchMode) { batchBar.classList.add('hidden'); return; }
        batchBar.classList.remove('hidden');
        var picked = selectedEntries();
        if (!picked.length) {
          var selAllEmpty = h('button', { class: 'btn small', type: 'button' }, '全选当前筛选 (' + fmt.int(shown.length) + ')');
          selAllEmpty.disabled = !shown.length;
          selAllEmpty.addEventListener('click', function () {
            shown.forEach(function (entry) { selected.add(entry.key); });
            syncVisibleBoxes(); syncHeadCheck(); paintBatchBar();
          });
          var exitBtn = h('button', { class: 'btn small ghost', type: 'button' }, '退出批量');
          exitBtn.addEventListener('click', function () {
            state.batchMode = false; selected.clear(); lastPickIdx = -1;
            batchToggleBtn.classList.remove('primary');
            rebuildColsAndDraw();
          });
          batchBar.appendChild(h('span', { class: 'muted' }, '批量管理模式：勾选左侧方框（支持 Shift 连选）进行分组打标签、对比或移除'));
          batchBar.appendChild(h('span', { class: 'spacer' }));
          batchBar.appendChild(selAllEmpty);
          batchBar.appendChild(exitBtn);
          return;
        }
        var selAll = h('button', { class: 'btn small ghost', type: 'button' }, '全选筛选(' + fmt.int(shown.length) + ')');
        selAll.addEventListener('click', function () {
          shown.forEach(function (entry) { selected.add(entry.key); });
          syncVisibleBoxes(); syncHeadCheck(); paintBatchBar();
        });
        var clearSel = h('button', { class: 'btn small ghost', type: 'button' }, '清空');
        clearSel.addEventListener('click', function () {
          selected.clear(); lastPickIdx = -1;
          syncVisibleBoxes(); syncHeadCheck(); paintBatchBar();
        });
        var tagBtn = h('button', { class: 'btn small primary', type: 'button' }, '批量打 #标签…');
        tagBtn.addEventListener('click', function () { openBatchTagModal(picked); });
        var copyBtn = h('button', { class: 'btn small', type: 'button' }, '复制地址');
        copyBtn.addEventListener('click', function () {
          PB.copy(picked.map(function (e) { return e.address; }).join('\n'), '已复制 ' + picked.length + ' 个钱包地址');
        });
        var curveBtn = h('button', {
          class: 'btn small', type: 'button',
          disabled: picked.length > SLOTS.length,
          title: picked.length > SLOTS.length ? '最多同时画 ' + SLOTS.length + ' 条对比曲线' : '把勾选的地址设为上方对比曲线'
        }, '设为对比曲线');
        curveBtn.addEventListener('click', function () {
          state.touched = true;
          state.compare = picked.slice(0, SLOTS.length).map(function (e, i) { return { key: e.key, slot: i }; });
          drawTable();
          fetchRounds();
          PB.toast('已切换对比曲线为这 ' + state.compare.length + ' 个地址');
        });
        var pairBtn = !PB.meta.snapshot ? h('button', {
          class: 'btn small', type: 'button',
          disabled: picked.length !== 2,
          title: picked.length === 2 ? '对比这两个钱包的成交时间与集群相似度' : '勾选恰好 2 个地址即可进入集群对比'
        }, '集群对比 →') : null;
        if (pairBtn) {
          pairBtn.addEventListener('click', function () {
            if (picked.length !== 2) return;
            PB.go('/versus?mode=pair&a=' + picked[0].address + '&b=' + picked[1].address);
          });
        }
        var removeBtn = h('button', { class: 'btn small danger', type: 'button', title: '从观察列表批量移除（移除后 1 分钟内可点上方撤销）' }, '批量移除 (' + picked.length + ')');
        removeBtn.addEventListener('click', function () {
          var addrs = picked.map(function (e) { return e.address; });
          selected.clear();
          lastPickIdx = -1;
          batchRemoveWatch(addrs).then(function (saved) {
            if (saved) PB.toast('已移除 ' + addrs.length + ' 个地址，可点页面上方撤销');
          });
        });
        batchBar.appendChild(h('strong', { class: 'batch-count' }, '已选 ' + fmt.int(picked.length) + ' 个'));
        batchBar.appendChild(selAll);
        batchBar.appendChild(clearSel);
        batchBar.appendChild(h('span', { class: 'spacer' }));
        batchBar.appendChild(tagBtn);
        batchBar.appendChild(copyBtn);
        batchBar.appendChild(curveBtn);
        if (pairBtn) batchBar.appendChild(pairBtn);
        batchBar.appendChild(removeBtn);
      }

      function drawTagsBar() {
        PB.clear(tagBar);
        var stats = collectTagStats();
        var hasActiveTag = state.tag === '__none__'
          ? stats.untagged > 0
          : (state.tag && stats.list.some(function (t) { return t.key === state.tag; }));
        if (state.tag && !hasActiveTag) state.tag = '';
        if (!stats.list.length) {
          tagBar.classList.add('hidden');
          return;
        }
        tagBar.classList.remove('hidden');
        function makePill(val, text) {
          var activePill = state.tag === val;
          var btn = h('button', {
            class: 'watch-tag-pill' + (activePill ? ' on' : ''),
            type: 'button', 'aria-pressed': activePill ? 'true' : 'false'
          }, text);
          btn.addEventListener('click', function () {
            state.tag = activePill && val !== '' ? '' : val;
            state.pager.page = 1;
            drawTagsBar();
            drawTable();
            fetchRounds();
          });
          return btn;
        }
        tagBar.appendChild(h('span', { class: 'watch-tags-label muted' }, '分组'));
        tagBar.appendChild(makePill('', '全部 (' + fmt.int(rows.length) + ')'));
        stats.list.forEach(function (t) {
          tagBar.appendChild(makePill(t.key, t.label + ' (' + fmt.int(t.count) + ')'));
        });
        if (stats.untagged > 0) tagBar.appendChild(makePill('__none__', '未分组 (' + fmt.int(stats.untagged) + ')'));
      }

      var cols = columns(range, fetchRounds, pickOpts), holder = h('div', { class: 'watch-table' }), shown = [];
      function rebuildColsAndDraw() {
        cols = columns(range, fetchRounds, pickOpts);
        drawTable();
        fetchRounds();
        if (state.showOverall) fetchOverall();
      }
      function drawTable() {
        var column = cols.filter(function (item) { return item.key === state.sort; })[0];
        if (!column || !column.value) { state.sort = 'pnl'; column = cols.filter(function (item) { return item.key === 'pnl'; })[0]; }
        var sign = state.dir === 'asc' ? 1 : -1, query = state.query.trim().toLowerCase();
        shown = rows.filter(function (entry) {
          if (state.tag === '__none__') {
            if (entry.tags.length) return false;
          } else if (state.tag) {
            if (!entry.tags.some(function (t) { return t.key === state.tag; })) return false;
          }
          if (!query) return true;
          return entry.key.indexOf(query) >= 0 || PB.nameText(entry.item.address).indexOf(query) >= 0 || (entry.item.note || '').toLowerCase().indexOf(query) >= 0;
        });
        shown.sort(function (a, b) {
          var x = column.value(a), y = column.value(b);
          if (x == null) return y == null ? a.item.addedAt - b.item.addedAt : 1;
          if (y == null) return -1;
          return x === y ? 0 : (x < y ? -sign : sign);
        });
        // 地址多时分页(一页 100 个): 几百个地址一次全画出来, 节点和迷你曲线太多, 勾对比、排序都会卡
        var pages = Math.max(1, Math.ceil(shown.length / state.pager.size));
        if (state.pager.page > pages) state.pager.page = pages;
        PB.clear(holder).appendChild(shown.length ? ui.table({
          columns: cols, rows: pageRows(), sort: { key: state.sort, dir: state.dir }, stickyHead: true,
          onSort: function (key) {
            if (state.sort === key) state.dir = state.dir === 'desc' ? 'asc' : 'desc'; else { state.sort = key; state.dir = 'desc'; }
            state.pager.page = 1;
            drawTable();
            fetchRounds();
          },
          onRow: function (entry) { PB.go('/address/' + entry.address); }
        }) : ui.empty('列表里没有符合的地址'));
        if (shown.length > state.pager.size) holder.appendChild(ui.pager(shown.length, state.pager, function () { drawTable(); fetchRounds(); }));
        syncHeadCheck();
        paintBatchBar();
      }
      var search = h('input', { class: 'input toolbar-search', type: 'search', placeholder: '在列表里找: 地址、名字、备注、#标签', value: state.query, 'aria-label': '在观察列表里搜索' });
      search.addEventListener('input', PB.debounce(function () { state.query = search.value; state.pager.page = 1; drawTable(); fetchRounds(); }, 180));
      var batchToggleBtn = h('button', {
        class: 'btn' + (state.batchMode ? ' primary' : ''), type: 'button',
        'aria-pressed': state.batchMode ? 'true' : 'false',
        title: '开启勾选模式，批量打 #标签、复制、集群对比或移除'
      }, '批量管理');
      batchToggleBtn.addEventListener('click', function () {
        state.batchMode = !state.batchMode;
        if (!state.batchMode) { selected.clear(); lastPickIdx = -1; }
        batchToggleBtn.classList.toggle('primary', state.batchMode);
        batchToggleBtn.setAttribute('aria-pressed', state.batchMode ? 'true' : 'false');
        rebuildColsAndDraw();
      });
      var overallToggleBtn = severalMarkets() && !PB.meta.snapshot ? h('button', {
        class: 'btn' + (state.showOverall ? ' active' : ''), type: 'button',
        'aria-pressed': state.showOverall ? 'true' : 'false',
        title: '显示/隐藏跨全站所有市场的合计净盈亏列'
      }, '跨市场盈亏') : null;
      if (overallToggleBtn) {
        overallToggleBtn.addEventListener('click', function () {
          state.showOverall = !state.showOverall;
          overallToggleBtn.classList.toggle('active', state.showOverall);
          overallToggleBtn.setAttribute('aria-pressed', state.showOverall ? 'true' : 'false');
          rebuildColsAndDraw();
        });
      }
      var csv = h('button', { class: 'btn', type: 'button' }, '导出表格 CSV');
      csv.addEventListener('click', function () {
        var usd = function (value) { return (value / PB.MICRO).toFixed(6); }, ratio = function (value) { return value == null || !isFinite(value) ? '' : value.toFixed(6); };
        var tagNote = state.tag === '__none__' ? ' · 仅未分组' : (state.tag ? ' · 分组 #' + state.tag : '');
        var info = PB.rangeNotes(range, [
          ['地址数', shown.length + ' 个' + (state.query.trim() ? '(按"' + state.query.trim() + '"搜出来的)' : '') + tagNote + '; 所选日期里没成交的那几列空着'],
          ['注意', '这份表带着你的备注名和备注(私人的), 发给别人之前先看一眼']
        ]);
        var spanTag = range.rolling ? range.dates[0] + '-' + range.rolling + 'h' : range.dates[0] + (range.multi ? '_' + range.dates[range.dates.length - 1] : '');
        var ovCache = overallCacheFor(range);
        var includeOv = severalMarkets() && !PB.meta.snapshot && state.showOverall && !!ovCache.map && !ovCache.curPending;
        var header =
          ['地址', '备注名', '备注', '净盈亏', '排名', '轮数', '胜率', '方向胜率', '成交额', '均买价', '挂单占比', '投入', 'ROI'],
          rowsOut = shown.map(function (entry) {
            var r = entry.row;
            var mom = entry.momentum ? entry.momentum.label : '';
            var ov = entry.overall;
            var ovTail = includeOv ? [ov ? usd(ov.pnl) : '', ov ? (ov.markets || []).length : ''] : [];
            return [entry.address, PB.remarkOf(entry.item.address), entry.item.note].concat(r ? [usd(r[R.pnl]), entry.rank, r[R.rounds], ratio(calc.winRate(r)), ratio(calc.dirRate(r)),
              usd(calc.volume(r)), ratio(calc.avgBuy(r)), ratio(calc.makerShare(r)), usd(range.stakeOf(r).invested), ratio(range.roi(r)), mom] : ['', '', '', '', '', '', '', '', '', '', ''], ovTail);
          });
        header.push('近期状态');
        if (includeOv) { header.push('全站净盈亏', '活跃市场数'); }
        PB.csv(PB.partialName('predict-watch-' + PB.fileTag() + spanTag + '.csv', info.partial || (includeOv && ovCache.pending > 0)), header, rowsOut, info.notes);
      });
      applyMultiMomentum();
      drawTagsBar();
      drawTable();
      box.appendChild(h('section', { class: 'card flush' },
        h('div', { class: 'toolbar' }, search,
          PB.meta.online ? h('span', { class: 'chip ok', title: '表格里"这一轮"一列每几秒更新一次' }, h('span', { class: 'pulse' }), h('span', { dataset: { liveStamp: '1' } }, stampText(PB.liveData))) : null,
          trendNote, h('span', { class: 'spacer' }), overallToggleBtn, batchToggleBtn, csv),
        tagBar,
        batchBar,
        holder));
      fetchRounds();
      fetchMomentum();
      fetchOverall();
    }
  };
})();
