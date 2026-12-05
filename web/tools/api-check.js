/*
 * Predict API 用户批量查询 —— 在 predict.fun 的页面上运行: 按 F12 打开控制台, 粘贴这段代码, 回车。
 *
 * 它只做一件事: 向 predict.fun 网站自己的查询接口问一批地址是不是"API 用户"(开通了程序化下单的账户),
 * 把结果列在弹出的窗口里, 供你复制或下载, 再导入看板。
 *   - 请求只发往 https://graphql.predict.fun/graphql, 内容只有要查的地址;
 *   - 不带登录信息(credentials: 'omit'), 不读页面上的任何内容, 不碰钱包;
 *   - 同时最多 2 个请求, 每个请求前先歇 0.3 秒; 连续查不成会自己停下, 不硬闯。
 * 查询不需要登录: 请在无痕窗口里打开 predict.fun 再运行, 不要在登录着 Predict、连着钱包的标签页里运行。
 * 只运行从你自己部署的(或者你完全信任的人部署的)、用 https 打开的看板复制来的这段代码;
 * 别人发来的、来历不明的代码不要粘到控制台里。
 */
(() => {
  // 重复运行时, 关闭旧窗口并停止旧查询
  window.__predictApiWindow?.destroy();

  // 看板生成这段代码时, 把待查的地址填在这里; 也可以打开窗口以后自己粘贴
  const PRESET = [/*@ADDRESSES@*/];

  const EP = 'https://graphql.predict.fun/graphql';
  const Q_ACC = 'query GetPredictAccount($address: Address!) { account(address: $address) { address name } }';
  const Q_API = 'query GetIsApiUser($address: Address!) { isApiUser(address: $address) }';
  // 同时几个请求、每个请求前歇多久、一个请求最多试几次、等多久算超时
  const WORKERS = 2;
  const PAUSE_MS = 300;
  const ATTEMPTS = 3;
  const TIMEOUT_MS = 15000;
  // 连续这么多个地址没查成(被拒绝、限流、断网)就自动停下
  const MAX_STRIKES = 5;
  // 表格里最多列出多少行: 一次查几万个地址时, 全列出来页面会很卡; 结果照样全在 CSV 里
  const MAX_ROWS = 500;
  // 从文件读入: 文件最大多少字节
  const MAX_FILE = 50 * 1024 * 1024;

  // ---- 纯函数开始: 这一段不碰页面, 看板的测试会单独拿出来核对 ----
  const ADDR_RE = /^0x[a-fA-F0-9]{40}$/;
  const COLS = ['地址', '用户名', 'API用户', '主页链接', '错误信息'];
  // 有了明确结果的三种写法; 别的(错误、已停止……)都算没查成, 下次还要再查
  const ANSWERS = ['是', '否', '未找到'];

  // 把粘贴进来的文字拆成地址: 空白、逗号、分号、竖线都算分隔, 重复的只留第一个
  function splitAddresses(text) {
    const seen = new Set();
    return String(text || '')
      .split(/[\s,，;；|]+/)
      .filter(Boolean)
      .filter((item) => {
        const key = item.toLowerCase();
        if (seen.has(key)) return false;
        seen.add(key);
        return true;
      });
  }

  // 从文件里挑出地址(看板导出的 TXT、CSV 都行): 只认 0x 加 40 位十六进制、前后不再连着字母数字的, 重复的只留第一个
  function pickAddresses(text) {
    const seen = new Set();
    return (String(text || '').match(/\b0x[a-fA-F0-9]{40}\b/g) || []).filter((item) => {
      const key = item.toLowerCase();
      if (seen.has(key)) return false;
      seen.add(key);
      return true;
    });
  }

  // 查这么多个地址大约要多久: 同时 2 个请求、每个请求前歇 0.3 秒、一个地址问两次, 算下来每个约 0.6 秒
  function roughly(seconds) {
    const minutes = Math.ceil(seconds / 60);
    if (minutes <= 1) return '一分钟左右';
    if (minutes < 60) return `大约 ${minutes} 分钟`;
    const hours = Math.floor(minutes / 60);
    return `大约 ${hours} 小时` + (minutes % 60 ? ` ${minutes % 60} 分钟` : '');
  }

  // 结果写成 CSV: 带 BOM, Excel 能直接打开; 看板的"导入查询结果"认的就是这个格式
  function toCsv(rows) {
    const escape = (value) => {
      // 一行就是一个地址: 用户名里万一有换行, 换成空格
      let text = String(value ?? '').replace(/[\r\n]+/g, ' ');
      // 可能被表格软件当成公式的内容, 按文本导出
      if (/^[=+\-@\t]/.test(text)) text = "'" + text;
      return '"' + text.replace(/"/g, '""') + '"';
    };
    return '\uFEFF' + [COLS, ...rows.map((row) => COLS.map((key) => row[key]))]
      .map((cells) => cells.map(escape).join(','))
      .join('\r\n');
  }
  // ---- 纯函数结束 ----

  // ---------- 窗口 ----------
  // 页面元素都用 createElement 一个个建, 文字一律走 textContent: 查回来的用户名不会被当成 HTML
  function el(tag, props, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(props || {})) {
      if (key === 'text') node.textContent = value;
      else if (key in node) node[key] = value;
      else node.setAttribute(key, value);
    }
    node.append(...children);
    return node;
  }

  const STYLE = `
    :host { all: initial; }
    * { box-sizing: border-box; }
    dialog {
      width: 1000px; max-width: 94vw; max-height: 92vh; overflow: auto; margin: auto;
      border: 1px solid #334155; border-radius: 16px; padding: 24px;
      background: #0f172a; color: #e2e8f0; font: 14px/1.5 system-ui, sans-serif; color-scheme: dark;
    }
    dialog::backdrop { background: #0009; }
    header { display: flex; justify-content: space-between; align-items: center; gap: 16px; }
    h2 { font-size: 21px; margin: 0; }
    p { color: #94a3b8; margin: 10px 0; }
    textarea {
      display: block; width: 100%; height: 150px; resize: vertical;
      border: 1px solid #475569; border-radius: 8px; background: #020617; color: #e2e8f0;
      padding: 12px; font: 13px/1.6 monospace;
    }
    button {
      border: 1px solid #475569; border-radius: 8px; background: #1e293b; color: #e2e8f0;
      padding: 9px 14px; font: inherit; cursor: pointer;
    }
    button:disabled { opacity: .4; cursor: default; }
    button:focus-visible, textarea:focus-visible { outline: 2px solid #60a5fa; outline-offset: 2px; }
    button.primary { background: #2563eb; border-color: #2563eb; color: white; }
    .actions { display: flex; flex-wrap: wrap; gap: 8px; margin: 14px 0; }
    progress { width: 100%; height: 8px; accent-color: #3b82f6; }
    #status { margin: 12px 0 4px; }
    #notice { min-height: 21px; margin: 4px 0; color: #93c5fd; }
    .table { overflow: auto; max-height: 36vh; margin-top: 8px; border: 1px solid #334155; border-radius: 8px; }
    #more { font-size: 12px; margin: 6px 0 0; }
    #more:empty { display: none; }
    table { border-collapse: collapse; width: 100%; font-size: 12px; }
    th, td { text-align: left; padding: 10px; border-bottom: 1px solid #334155; vertical-align: top; }
    th { position: sticky; top: 0; background: #1e293b; white-space: nowrap; }
    td:first-child { font-family: monospace; white-space: nowrap; }
    td:last-child { min-width: 130px; overflow-wrap: anywhere; }
    a { color: #60a5fa; white-space: nowrap; }
  `;

  const ui = {
    close: el('button', { id: 'close', type: 'button', text: '关闭', 'aria-label': '关闭窗口' }),
    hint: el('p', { id: 'hint', text: '粘贴地址, 一行一个; 也支持空格、逗号或分号分隔, 重复的地址自动去掉。看板导出的地址文件点"从文件读入"。' }),
    input: el('textarea', {
      id: 'input', spellcheck: false, placeholder: '在这里粘贴地址, 一行一个…',
      'aria-label': '需要查询的地址', 'aria-describedby': 'hint'
    }),
    open: el('button', { id: 'open', type: 'button', text: '从文件读入…' }),
    file: el('input', { id: 'file', type: 'file', accept: '.txt,.csv,text/plain,text/csv', hidden: true, 'aria-label': '选择地址文件' }),
    start: el('button', { id: 'start', type: 'button', className: 'primary', text: '开始查询' }),
    stop: el('button', { id: 'stop', type: 'button', text: '停止', disabled: true }),
    copy: el('button', { id: 'copy', type: 'button', text: '复制 CSV', disabled: true }),
    download: el('button', { id: 'download', type: 'button', text: '下载 CSV', disabled: true }),
    progress: el('progress', { id: 'progress', value: 0, max: 1, 'aria-label': '查询进度' }),
    status: el('div', { id: 'status', role: 'status', text: '等待输入地址' }),
    notice: el('div', { id: 'notice', role: 'status' }),
    rows: el('tbody', { id: 'rows' }),
    more: el('p', { id: 'more' })
  };
  const dialog = el('dialog', { 'aria-labelledby': 'title' },
    el('header', null, el('h2', { id: 'title', text: 'Predict API 用户批量查询' }), ui.close),
    ui.hint,
    ui.input,
    el('div', { className: 'actions' }, ui.open, ui.file, ui.start, ui.stop, ui.copy, ui.download),
    ui.progress,
    ui.status,
    ui.notice,
    el('div', { className: 'table' },
      el('table', null,
        el('thead', null, el('tr', null, ...['地址', '用户名', 'API 用户', '主页', '错误信息'].map((name) => el('th', { text: name })))),
        ui.rows)),
    ui.more);

  const host = document.createElement('div');
  document.documentElement.appendChild(host);
  const root = host.attachShadow({ mode: 'open' });
  root.append(el('style', { text: STYLE }), dialog);

  let batch = null;
  let closed = false;
  let results = [];
  let cells = [];
  // 这次打开窗口以来已经有了明确结果的地址(小写) -> 那一行; 再点"开始查询"时不重复去问
  const answered = new Map();

  function destroy() {
    closed = true;
    batch?.abort();
    dialog.close();
    host.remove();
    if (window.__predictApiWindow?.destroy === destroy) {
      delete window.__predictApiWindow;
    }
  }
  window.__predictApiWindow = { destroy };

  ui.close.onclick = destroy;
  ui.stop.onclick = () => {
    batch?.abort();
    ui.stop.disabled = true;
  };
  dialog.addEventListener('cancel', (event) => {
    event.preventDefault();
    destroy();
  });

  // ---------- 查询 ----------
  // 可以随时取消的等待
  function pause(ms, signal) {
    return new Promise((resolve, reject) => {
      if (signal.aborted) {
        return reject(new DOMException('已停止', 'AbortError'));
      }
      const cancel = () => {
        clearTimeout(timer);
        reject(new DOMException('已停止', 'AbortError'));
      };
      const timer = setTimeout(() => {
        signal.removeEventListener('abort', cancel);
        resolve();
      }, ms);
      signal.addEventListener('abort', cancel, { once: true });
    });
  }

  // 问一次接口: 每次请求前先歇一下; 限流、服务端出错、超时、断网时等一等再试, 最多试 ATTEMPTS 次
  async function gql(query, address, operationName, signal) {
    for (let attempt = 0; attempt < ATTEMPTS; attempt++) {
      await pause(PAUSE_MS, signal);
      const request = new AbortController();
      const cancel = () => request.abort();
      signal.addEventListener('abort', cancel, { once: true });
      const timer = setTimeout(cancel, TIMEOUT_MS);
      let retryable = false;
      let delay = 1000 * 2 ** attempt;
      try {
        if (signal.aborted) {
          throw new DOMException('已停止', 'AbortError');
        }
        const res = await fetch(EP, {
          method: 'POST',
          credentials: 'omit',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ query, variables: { address }, operationName }),
          signal: request.signal
        });
        retryable = res.status === 429 || (res.status >= 500 && res.status < 600);
        const after = res.headers.get('Retry-After');
        if (after) {
          const ms = Number.isFinite(Number(after)) ? Number(after) * 1000 : Date.parse(after) - Date.now();
          if (Number.isFinite(ms)) {
            delay = Math.min(Math.max(delay, ms), 60000);
          }
        }
        const body = await res.text();
        let json;
        try {
          json = JSON.parse(body);
        } catch {
          throw new Error(`HTTP ${res.status}: 返回的不是 JSON`);
        }
        const errors = Array.isArray(json?.errors) ? json.errors : [];
        retryable ||= errors.some((item) =>
          /RATE[\s_-]*LIMIT|TOO[\s_-]*MANY[\s_-]*REQUESTS/i.test(`${item?.message || ''} ${item?.extensions?.code || ''}`));
        if (!res.ok || errors.length) {
          throw new Error(`HTTP ${res.status}: ${errors.map((item) => item?.message).join('; ') || '请求失败'}`);
        }
        if (!json?.data) {
          throw new Error('接口没有返回 data');
        }
        return json.data;
      } catch (error) {
        if (signal.aborted) throw error;
        retryable ||= error.name === 'AbortError' || error instanceof TypeError;
        if (!retryable || attempt === ATTEMPTS - 1) throw error;
      } finally {
        clearTimeout(timer);
        signal.removeEventListener('abort', cancel);
      }
      await pause(delay, signal);
    }
  }

  // 查一个地址: 先看它在 Predict 上有没有账户, 有的话再问是不是 API 用户
  async function lookup(address, signal) {
    const row = { 地址: address, 用户名: '', API用户: '未知', 主页链接: '', 错误信息: '' };
    if (!ADDR_RE.test(address)) {
      return { ...row, API用户: '格式错误', 错误信息: '应当是 0x 开头、共 42 位的地址' };
    }
    row.主页链接 = 'https://predict.fun/zh-cn/portfolio/' + address;
    try {
      const account = (await gql(Q_ACC, address, 'GetPredictAccount', signal)).account;
      if (!account?.address) {
        return { ...row, API用户: '未找到', 错误信息: '接口没有返回这个地址的账户' };
      }
      row.用户名 = String(account.name || '');
      row.主页链接 = 'https://predict.fun/zh-cn/portfolio/' + encodeURIComponent(account.name || account.address);
      const answer = await gql(Q_API, account.address, 'GetIsApiUser', signal);
      row.API用户 = answer.isApiUser === true ? '是' : answer.isApiUser === false ? '否' : '未知';
      if (row.API用户 === '未知') {
        row.错误信息 = '接口没有返回明确的 true / false';
      }
    } catch (error) {
      row.API用户 = signal.aborted ? '已停止' : '错误';
      row.错误信息 = signal.aborted ? '' : error.name === 'AbortError' ? '请求超时(15 秒)' : String(error.message || error);
    }
    return row;
  }

  // 更新表格里的一行(只列出了前 MAX_ROWS 行: 后面的不在表格里, 结果照样记着)
  function render(index) {
    const row = results[index];
    if (!cells[index]) return;
    cells[index].forEach((cell, column) => {
      cell.textContent = column === 3 ? '' : String(row[COLS[column]] ?? '');
      if (column === 3 && row.主页链接) {
        cell.appendChild(el('a', { href: row.主页链接, target: '_blank', rel: 'noopener noreferrer', text: '打开' }));
      }
    });
    cells[index][2].style.color = row.API用户 === '是' ? '#4ade80' : row.API用户 === '否' ? '#94a3b8' : '#fbbf24';
  }

  ui.start.onclick = async () => {
    if (batch) return;
    const items = splitAddresses(ui.input.value);
    if (!items.length) {
      ui.notice.textContent = '请先粘贴地址。';
      ui.input.focus();
      return;
    }

    batch = new AbortController();
    const signal = batch.signal;
    ui.input.disabled = true;
    ui.open.disabled = true;
    ui.start.disabled = true;
    ui.copy.disabled = true;
    ui.download.disabled = true;
    ui.stop.disabled = false;
    ui.notice.textContent = '';
    ui.progress.max = items.length;
    ui.progress.value = 0;
    ui.rows.replaceChildren();

    // 上一次已经查到的直接沿用, 不再去问
    results = items.map((address) => answered.get(address.toLowerCase())
      || { 地址: address, 用户名: '', API用户: '等待查询', 主页链接: '', 错误信息: '' });
    cells = results.map((row, index) => {
      if (index >= MAX_ROWS) return null;
      const tds = COLS.map(() => el('td'));
      ui.rows.appendChild(el('tr', null, ...tds));
      return tds;
    });
    ui.more.textContent = items.length > MAX_ROWS
      ? `表格里只列出前 ${MAX_ROWS} 个地址; 全部 ${items.length} 个的结果都会写进 CSV(进度看上面的进度条)。` : '';
    results.forEach((row, index) => render(index));
    const todo = items.map((address, index) => index).filter((index) => results[index].API用户 === '等待查询');
    const reused = items.length - todo.length;

    let next = 0;
    let done = reused;
    let strikes = 0;
    let gaveUp = false;
    const began = Date.now();
    const progress = () => {
      ui.progress.value = done;
      // 还要多久: 查过 10 个以后按实际的快慢估, 之前按每个约 0.6 秒估
      const finished = done - reused;
      const each = finished >= 10 ? (Date.now() - began) / 1000 / finished : 0.6;
      const left = items.length - done;
      ui.status.textContent = `查询中: ${done} / ${items.length}` + (reused ? `(其中 ${reused} 个之前已经查到)` : '')
        + (left > 20 ? `; 还要${roughly(left * each)}` : '');
    };
    progress();
    if (todo.length > 2000) {
      ui.notice.textContent = `这次要查 ${todo.length} 个, ${roughly(todo.length * 0.6)}: 窗口要一直开着。`
        + '可以随时点"停止", 先下载 CSV 导入看板, 再点"开始查询"接着查(查到的不会重查)。';
    }

    async function worker() {
      while (!signal.aborted && next < todo.length) {
        const index = todo[next++];
        results[index].API用户 = '查询中';
        render(index);
        const row = await lookup(items[index], signal);
        if (signal.aborted || closed) break;
        results[index] = row;
        render(index);
        done++;
        progress();
        if (ANSWERS.includes(row.API用户)) {
          strikes = 0;
          answered.set(items[index].toLowerCase(), row);
        } else if (row.API用户 === '错误') {
          strikes++;
          if (strikes >= MAX_STRIKES) {       // 接口不让查或者一直在限流: 停手, 不硬闯
            gaveUp = true;
            batch.abort();
          }
        }
      }
    }

    try {
      await Promise.all(Array.from({ length: Math.min(WORKERS, todo.length) }, () => worker()));
    } finally {
      if (!closed) {
        results.forEach((row, index) => {
          if (row.API用户 === '等待查询' || row.API用户 === '查询中') {
            row.API用户 = '已停止';
            render(index);
          }
        });
        const count = (word) => results.filter((row) => row.API用户 === word).length;
        const missed = results.length - count('是') - count('否') - count('未找到');
        ui.status.textContent = `${signal.aborted ? '已停止' : '查询完成'}: ${done} / ${items.length}; `
          + `API 是 ${count('是')} 个, 否 ${count('否')} 个`
          + (count('未找到') ? `, 查不到账户 ${count('未找到')} 个` : '')
          + (missed ? `, 没查成 ${missed} 个` : '');
        ui.notice.textContent = gaveUp
          ? `连续 ${MAX_STRIKES} 个地址没查成, 已自动停止: predict.fun 可能暂时不让查, 或者在限流。过十几分钟再点"开始查询", 已经查到的不会重查。`
          : missed
            ? '有没查成的: 再点一次"开始查询"只会补查它们。查到的可以先点"复制 CSV"导入看板。'
            : '查完了: 点"复制 CSV", 回到看板, 在"导入查询结果"里粘贴。';
        ui.input.disabled = false;
        ui.open.disabled = false;
        ui.start.disabled = false;
        ui.copy.disabled = false;
        ui.download.disabled = false;
        ui.stop.disabled = true;
        // 把下一步该点的按钮标出来: 查到了就去复制, 还有没查成的就再查一次
        const got = results.length - missed;
        ui.copy.className = got ? 'primary' : '';
        ui.start.className = got && !missed ? '' : 'primary';
        if (!root.activeElement) (got ? ui.copy : ui.start).focus();
        window.predictBatchResults = results;
        window.predictBatchCSV = toCsv(results);
      }
      batch = null;
    }
  };

  ui.copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(toCsv(results));
      ui.notice.textContent = 'CSV 已复制: 回到看板, 在"导入查询结果"里粘贴(也可以直接粘贴到 Excel)。';
    } catch {
      ui.notice.textContent = '没复制成, 请点"下载 CSV", 再到看板的"导入查询结果"里选这个文件。';
    }
  };

  ui.download.onclick = () => {
    const url = URL.createObjectURL(new Blob([toCsv(results)], { type: 'text/csv;charset=utf-8' }));
    const link = el('a', { href: url, download: 'predict-api-users.csv' });
    dialog.appendChild(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    ui.notice.textContent = '已经开始下载 CSV: 到看板的"导入查询结果"里选这个文件。';
  };

  // 从文件读入(看板"导出全部地址"下载的 TXT, 或者别的列着地址的 TXT、CSV): 只挑出地址, 填进上面的框
  ui.open.onclick = () => ui.file.click();
  ui.file.onchange = () => {
    const picked = ui.file.files && ui.file.files[0];
    ui.file.value = '';
    if (!picked || batch) return;
    if (picked.size > MAX_FILE) {
      ui.notice.textContent = `文件太大了(超过 ${MAX_FILE / 1024 / 1024} MB)。`;
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      const found = pickAddresses(reader.result);
      if (!found.length) {
        ui.notice.textContent = `"${picked.name}" 里没有找到地址(要 0x 开头、后面 40 位十六进制)。`;
        return;
      }
      ui.input.value = found.join('\n');
      ui.notice.textContent = '';
      ui.status.textContent = `从 "${picked.name}" 读入 ${found.length} 个地址, 查完${roughly(found.length * 0.6)}。点"开始查询"`;
      ui.start.focus();
    };
    reader.onerror = () => { ui.notice.textContent = '读不了这个文件。'; };
    reader.readAsText(picked);
  };

  if (PRESET.length) {
    ui.input.value = PRESET.join('\n');
    ui.status.textContent = `已经填好看板里待查的 ${PRESET.length} 个地址, 点"开始查询"`;
  }
  dialog.showModal();
  (PRESET.length ? ui.start : ui.input).focus();
})();
