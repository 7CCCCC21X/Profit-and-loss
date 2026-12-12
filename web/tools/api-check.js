/*
 * Predict API 用户批量查询 —— 在 predict.fun 的页面上运行: 按 F12 打开控制台, 粘贴这段代码, 回车。
 *
 * 它只做一件事: 向 predict.fun 网站自己的查询接口问一批地址是不是"API 用户"(开通了程序化下单的账户),
 * 把结果列在弹出的窗口里, 供你复制或下载, 再导入看板。
 *   - 请求只发往 https://graphql.predict.fun/graphql, 内容只有要查的地址;
 *   - 不带登录信息(credentials: 'omit'), 不读页面上的任何内容, 不碰钱包;
 *   - 每个地址一般只问一次; 默认同时 3 个请求、每个请求前先歇 0.2 秒(窗口里可以换成"稳妥"、"快", 或者自己填);
 *     被限流时自动放慢、之后顺利了再慢慢恢复, 连续查不成会自己停下, 不硬闯。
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
  // 一个请求最多试几次、等多久算超时。被限流的多试几次(中间等 1、2、4、8、16 秒; 接口说要等更久的照它说的, 一次最多一分钟),
  // 免得一阵限流就把一串地址算成"没查成"
  const ATTEMPTS = 3;
  const LIMITED_ATTEMPTS = 6;
  const TIMEOUT_MS = 15000;
  // 连续这么多个地址没查成(被拒绝、限流、断网)就自动停下
  const MAX_STRIKES = 5;
  // 表格里最多列出多少行: 一次查几万个地址时, 全列出来页面会很卡; 结果照样全在 CSV 里
  const MAX_ROWS = 500;
  // 从文件读入: 文件最大多少字节
  const MAX_FILE = 50 * 1024 * 1024;

  // ---- 纯函数开始: 这一段不碰页面, 看板的测试会单独拿出来核对 ----
  // 速度档: 同时几个请求、每个请求前歇多久(毫秒)。"稳妥"和看板服务自己查的时候一样;
  // 被限流时会在这个基础上自动放慢, 之后一直顺利再慢慢恢复(见 slowDown、speedUp)
  const SPEEDS = {
    safe: { label: '稳妥', workers: 2, pause: 300 },
    normal: { label: '正常', workers: 3, pause: 200 },
    fast: { label: '快', workers: 4, pause: 120 }
  };
  // 自定义速度能填的范围: 同时几个请求、每个请求前歇多少毫秒(超出范围的按边上的算)。太快容易被 predict.fun 限流甚至暂时拒绝
  const CUSTOM = { workers: [1, 8], pause: [50, 5000] };
  // 被限流以后, 一直顺利问完这么多个请求, 就往回快一步
  const RECOVER = 30;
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

  // 查一个地址大约要几秒(估预计时间用): 每个请求先歇 pause 毫秒、接口回答按 0.3 秒算; 只问"是不是 API 用户"是一个请求,
  // 连账户和用户名一起查是两个; 同时 workers 个
  function secondsEach(speed, names) {
    return (speed.pause / 1000 + 0.3) * (names ? 2 : 1) / speed.workers;
  }

  // 自定义的速度: 填的数取整、按 CUSTOM 的范围收拢; 空的、不是数的用"正常"那一档的数
  function customSpeed(workers, pause) {
    const pick = (text, [low, high], fallback) => {
      const value = Number(String(text ?? '').trim());
      return String(text ?? '').trim() !== '' && Number.isFinite(value) ? Math.min(high, Math.max(low, Math.round(value))) : fallback;
    };
    return { label: '自定义', workers: pick(workers, CUSTOM.workers, SPEEDS.normal.workers), pause: pick(pause, CUSTOM.pause, SPEEDS.normal.pause) };
  }

  // 一段时间写成"大约几分钟 / 几小时"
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
    .options { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 16px; margin: -4px 0 12px; color: #94a3b8; }
    select { border: 1px solid #475569; border-radius: 8px; background: #1e293b; color: #e2e8f0; padding: 7px 10px; font: inherit; }
    select:disabled, input:disabled + span { opacity: .5; }
    label.check { display: inline-flex; align-items: center; gap: 6px; cursor: pointer; }
    .custom { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 6px 12px; }
    .custom .unit { display: inline-flex; align-items: center; gap: 6px; white-space: nowrap; }
    .custom[hidden] { display: none; }
    .custom input { width: 72px; border: 1px solid #475569; border-radius: 8px; background: #020617; color: #e2e8f0; padding: 6px 8px; font: inherit; }
    .custom input:focus-visible, select:focus-visible { outline: 2px solid #60a5fa; outline-offset: 2px; }
    .custom input:disabled { opacity: .5; }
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
    copy: el('button', { id: 'copy', type: 'button', text: '复制 CSV', disabled: true, title: '查询中也可以点: 复制到现在为止查到的结果' }),
    download: el('button', { id: 'download', type: 'button', text: '下载 CSV', disabled: true, title: '查询中也可以点: 下载到现在为止查到的结果' }),
    speed: el('select', { id: 'speed', 'aria-label': '查询速度', title: '越快越容易被 predict.fun 限流; 被限流时会自动放慢' },
      ...Object.entries(SPEEDS).map(([key, speed]) => el('option', { value: key, text: `${speed.label}(同时 ${speed.workers} 个)`, selected: key === 'normal' })),
      el('option', { value: 'custom', text: '自定义…' })),
    workers: el('input', { id: 'workers', type: 'number', min: CUSTOM.workers[0], max: CUSTOM.workers[1], step: 1, value: SPEEDS.fast.workers, 'aria-label': '同时几个请求' }),
    gap: el('input', { id: 'gap', type: 'number', min: CUSTOM.pause[0], max: CUSTOM.pause[1], step: 10, value: SPEEDS.fast.pause, 'aria-label': '每个请求前歇多少毫秒' }),
    rate: el('span', { id: 'rate' }),
    names: el('input', { id: 'names', type: 'checkbox' }),
    progress: el('progress', { id: 'progress', value: 0, max: 1, 'aria-label': '查询进度' }),
    status: el('div', { id: 'status', role: 'status', text: '等待输入地址' }),
    notice: el('div', { id: 'notice', role: 'status' }),
    rows: el('tbody', { id: 'rows' }),
    more: el('p', { id: 'more' })
  };
  // 选了"自定义"才露出来: 同时几个、每个请求前歇多少毫秒, 后面写着大约每秒几个请求
  ui.custom = el('span', { className: 'custom', id: 'custom', hidden: true, title: `同时 ${CUSTOM.workers[0]} ~ ${CUSTOM.workers[1]} 个, 每个请求前歇 ${CUSTOM.pause[0]} ~ ${CUSTOM.pause[1]} 毫秒; 太快容易被限流, 被限流时会自动放慢` },
    el('span', { className: 'unit' }, el('span', { text: '同时' }), ui.workers, el('span', { text: '个' })),
    el('span', { className: 'unit' }, el('span', { text: '每个请求前歇' }), ui.gap, el('span', { text: '毫秒' })), ui.rate);
  const dialog = el('dialog', { 'aria-labelledby': 'title' },
    el('header', null, el('h2', { id: 'title', text: 'Predict API 用户批量查询' }), ui.close),
    ui.hint,
    ui.input,
    el('div', { className: 'actions' }, ui.open, ui.file, ui.start, ui.stop, ui.copy, ui.download),
    el('div', { className: 'options' }, el('label', { htmlFor: 'speed', text: '速度' }), ui.speed, ui.custom,
      el('label', { className: 'check', title: '默认每个地址只问一次"是不是 API 用户"; 勾上以后先查账户和用户名再问, 能分出"查不到账户", 但要慢一倍' },
        ui.names, el('span', { text: '也查账户和用户名(慢一倍)' }))),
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
  // 这一次查询选的速度(target)和现在在用的(speedNow: 被限流时 workers 往下降、pause 往上加, 之后慢慢恢复);
  // 被限流以后所有请求都等到什么时候(毫秒)、被限流了几回、上一回是什么时候、从那以后顺利问完了几个
  let target = null;
  let speedNow = null;
  let coolUntil = 0;
  let slowed = 0;
  let lastSlow = 0;
  let calm = 0;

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

  // 被限流(429)或者服务端忙不过来(503): 所有请求一起等一等, 同时的请求少开一个(最少 1 个), 每个请求前多歇一点
  // (最多歇到 1 秒; 自定义的本来就歇得更久的不动)。几个请求一起被拒(同一阵限流)只算一回: 3 秒以内的不再往下降
  function slowDown(delay) {
    coolUntil = Math.max(coolUntil, Date.now() + delay);
    calm = 0;
    if (!speedNow || Date.now() - lastSlow < 3000) return;
    lastSlow = Date.now();
    slowed++;
    if (speedNow.workers > 1) speedNow.workers--;
    speedNow.pause = Math.min(Math.max(1000, target.pause), Math.round(speedNow.pause * 1.5));
  }
  // 顺利问完一个: 放慢过的话, 每顺利 RECOVER 个往回快一步(先把多歇的时间减回来, 再多开一个), 直到回到选的速度
  function speedUp() {
    if (!speedNow || !target) return;
    calm++;
    if (calm < RECOVER || Date.now() < coolUntil) return;
    calm = 0;
    if (speedNow.pause > target.pause) speedNow.pause = Math.max(target.pause, Math.round(speedNow.pause / 1.5));
    else if (speedNow.workers < target.workers) speedNow.workers++;
  }

  // 问一次接口: 每次请求前先歇一下(被限流过的话等到限流过去); 服务端出错、超时、断网时等一等再试, 最多试 ATTEMPTS 次,
  // 被限流的最多试 LIMITED_ATTEMPTS 次; 顺利答了就告诉 speedUp, 放慢过的好慢慢恢复。
  // 接口好好答了但说这个地址有问题(没有限流, 只是报错)时, 抛出的错误带着 graphql: true
  async function gql(query, address, operationName, signal) {
    for (let attempt = 0; ; attempt++) {
      await pause((speedNow ? speedNow.pause : SPEEDS.safe.pause) + Math.max(0, coolUntil - Date.now()), signal);
      const request = new AbortController();
      const cancel = () => request.abort();
      signal.addEventListener('abort', cancel, { once: true });
      const timer = setTimeout(cancel, TIMEOUT_MS);
      let retryable = false;
      let limited = false;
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
        const busy = res.status === 429 || res.status === 503;
        retryable = busy || (res.status >= 500 && res.status < 600);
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
        const throttled = errors.some((item) =>
          /RATE[\s_-]*LIMIT|TOO[\s_-]*MANY[\s_-]*REQUESTS/i.test(`${item?.message || ''} ${item?.extensions?.code || ''}`));
        retryable ||= throttled;
        limited = busy || throttled;
        if (limited) slowDown(delay);
        if (!res.ok || errors.length) {
          const failure = new Error(`HTTP ${res.status}: ${errors.map((item) => item?.message).join('; ') || '请求失败'}`);
          failure.graphql = res.ok && !throttled;
          throw failure;
        }
        if (!json?.data) {
          throw new Error('接口没有返回 data');
        }
        speedUp();
        return json.data;
      } catch (error) {
        if (signal.aborted) throw error;
        retryable ||= error.name === 'AbortError' || error instanceof TypeError;
        if (!retryable || attempt + 1 >= (limited ? LIMITED_ATTEMPTS : ATTEMPTS)) throw error;
      } finally {
        clearTimeout(timer);
        signal.removeEventListener('abort', cancel);
      }
      await pause(delay, signal);
    }
  }

  // 查一个地址。默认只问一次"是不是 API 用户"; 接口说这个地址有问题、或者没给出 true / false 时, 再查一下它有没有账户
  // (没有 = 查不到账户)。names 为真时(或者地址是全小写的手抄写法时): 先查账户和用户名, 有账户再按接口那边的写法问是不是 API 用户
  async function lookup(address, signal, names) {
    const row = { 地址: address, 用户名: '', API用户: '未知', 主页链接: '', 错误信息: '' };
    if (!ADDR_RE.test(address)) {
      return { ...row, API用户: '格式错误', 错误信息: '应当是 0x 开头、共 42 位的地址' };
    }
    row.主页链接 = 'https://predict.fun/zh-cn/portfolio/' + address;
    const named = (account) => {
      row.用户名 = String(account.name || '');
      row.主页链接 = 'https://predict.fun/zh-cn/portfolio/' + encodeURIComponent(account.name || account.address);
    };
    const judge = (answer) => {
      row.API用户 = answer.isApiUser === true ? '是' : answer.isApiUser === false ? '否' : '未知';
      if (row.API用户 === '未知') {
        row.错误信息 = '接口没有返回明确的 true / false';
      }
      return row;
    };
    try {
      if (!names && address !== address.toLowerCase()) {
        let refused = null;
        try {
          const answer = await gql(Q_API, address, 'GetIsApiUser', signal);
          if (answer.isApiUser === true || answer.isApiUser === false) return judge(answer);
        } catch (error) {
          if (signal.aborted || !error.graphql) throw error;
          refused = error;        // 接口答了, 但说这个地址不行: 多半是没有这个账户, 下面查一下
        }
        const account = (await gql(Q_ACC, address, 'GetPredictAccount', signal)).account;
        if (!account?.address) {
          return { ...row, API用户: '未找到', 错误信息: '接口没有返回这个地址的账户' };
        }
        named(account);
        if (refused) throw refused;
        return judge(await gql(Q_API, account.address, 'GetIsApiUser', signal));
      }
      const account = (await gql(Q_ACC, address, 'GetPredictAccount', signal)).account;
      if (!account?.address) {
        return { ...row, API用户: '未找到', 错误信息: '接口没有返回这个地址的账户' };
      }
      named(account);
      judge(await gql(Q_API, account.address, 'GetIsApiUser', signal));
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
    const names = ui.names.checked;
    target = chosenSpeed();
    speedNow = { ...target };
    lastSlow = 0;
    calm = 0;
    const label = target.label;
    if (ui.speed.value === 'custom') {          // 超出范围的按收拢以后的数填回去, 看得见实际用的是多少
      ui.workers.value = target.workers;
      ui.gap.value = target.pause;
    }
    coolUntil = 0;
    slowed = 0;
    ui.input.disabled = true;
    ui.open.disabled = true;
    ui.start.disabled = true;
    ui.speed.disabled = true;
    ui.workers.disabled = true;
    ui.gap.disabled = true;
    ui.names.disabled = true;
    // 查询中也能复制 / 下载到现在为止查到的(没查到的那几行导入时自动跳过)
    ui.copy.disabled = false;
    ui.download.disabled = false;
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
      // 还要多久: 查过 10 个以后按实际的快慢估, 之前按这一档估
      const finished = done - reused;
      const each = finished >= 10 ? (Date.now() - began) / 1000 / finished : secondsEach(speedNow, names);
      const left = items.length - done;
      const wait = Math.ceil((coolUntil - Date.now()) / 1000);
      ui.status.textContent = `查询中: ${done} / ${items.length}` + (reused ? `(其中 ${reused} 个之前已经查到)` : '')
        + (left > 20 ? `; 还要${roughly(left * each)}` : '')
        + ` · ${label}, 同时 ${speedNow.workers} 个`
        + (!slowed ? '' : wait > 0 ? `(被限流 ${slowed} 次: 先等 ${wait} 秒再接着查)`
          : speedNow.workers < target.workers || speedNow.pause > target.pause
            ? `(被限流 ${slowed} 次, 正在放慢, 顺利的话会慢慢恢复)` : `(被限流过 ${slowed} 次, 已经恢复)`);
    };
    progress();
    // 没有地址查完的时候(比如被限流了在等)状态栏也每秒更新一次, 看得出没有卡住
    const ticker = setInterval(progress, 1000);
    if (todo.length > 2000) {
      ui.notice.textContent = `这次要查 ${todo.length} 个, ${roughly(todo.length * secondsEach(speedNow, names))}: 窗口要一直开着。`
        + '查询中随时可以点"下载 CSV"把查到的先导入看板; 也可以点"停止", 再点"开始查询"接着查(查到的不会重查)。';
    }

    // 每个 worker 一直领下一个地址来查; 被限流以后 speedNow.workers 变少, 多出来的 worker 先歇着, 恢复了再接着领
    async function worker(id) {
      while (!signal.aborted && next < todo.length) {
        if (id >= speedNow.workers) {
          try {
            await pause(300, signal);
          } catch {
            break;
          }
          continue;
        }
        const index = todo[next++];
        results[index].API用户 = '查询中';
        render(index);
        const row = await lookup(items[index], signal, names);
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
      await Promise.all(Array.from({ length: Math.min(target.workers, todo.length) }, (_, id) => worker(id)));
    } finally {
      clearInterval(ticker);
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
        ui.notice.textContent = (gaveUp
          ? `连续 ${MAX_STRIKES} 个地址没查成, 已自动停止: predict.fun 可能暂时不让查, 或者在限流。过十几分钟再点"开始查询", 已经查到的不会重查。`
          : missed
            ? '有没查成的: 再点一次"开始查询"只会补查它们。查到的可以先点"复制 CSV"导入看板。'
            : '查完了: 点"复制 CSV", 回到看板, 在"导入查询结果"里粘贴。')
          + (slowed ? ` 这次被限流了 ${slowed} 次(每次都自动放慢、之后慢慢恢复); 被限流得多的话, 下次可以把速度换慢一档。` : '');
        ui.input.disabled = false;
        ui.open.disabled = false;
        ui.start.disabled = false;
        ui.speed.disabled = false;
        ui.workers.disabled = false;
        ui.gap.disabled = false;
        ui.names.disabled = false;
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
      ui.notice.textContent = (batch ? 'CSV 已复制(到现在为止查到的, 查询还在继续): ' : 'CSV 已复制: ')
        + '回到看板, 在"导入查询结果"里粘贴(也可以直接粘贴到 Excel)。';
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
    ui.notice.textContent = (batch ? '已经开始下载到现在为止查到的(查询还在继续): ' : '已经开始下载 CSV: ')
      + '到看板的"导入查询结果"里选这个文件。';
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
      source = `从 "${picked.name}" 读入 ${found.length} 个地址`;
      describe();
      ui.start.focus();
    };
    reader.onerror = () => { ui.notice.textContent = '读不了这个文件。'; };
    reader.readAsText(picked);
  };

  // 还没开始查的时候: 写着有多少个地址、按现在选的速度大约要多久(换速度、勾不勾用户名都会重写)
  let source = '';
  // 现在选的速度(自定义的按填的数, 收拢到范围里)
  function chosenSpeed() {
    return ui.speed.value === 'custom' ? customSpeed(ui.workers.value, ui.gap.value) : { ...(SPEEDS[ui.speed.value] || SPEEDS.normal) };
  }
  function describe() {
    const custom = ui.speed.value === 'custom';
    ui.custom.hidden = !custom;
    const speed = chosenSpeed();
    // 自定义时写着大约每秒几个请求(接口回答按 0.3 秒算)
    ui.rate.textContent = custom ? `(大约每秒 ${(speed.workers / (speed.pause / 1000 + 0.3)).toFixed(1)} 个请求)` : '';
    if (batch) return;
    const count = splitAddresses(ui.input.value).length;
    if (!count) return;
    const name = custom ? `自定义(同时 ${speed.workers} 个、歇 ${speed.pause} 毫秒)` : speed.label;
    ui.status.textContent = `${source || `${count} 个地址`}, 按"${name}"查完${roughly(count * secondsEach(speed, ui.names.checked))}。点"开始查询"`;
  }
  ui.speed.onchange = describe;
  ui.names.onchange = describe;
  ui.workers.oninput = describe;
  ui.gap.oninput = describe;
  ui.input.oninput = () => { source = ''; describe(); };

  if (PRESET.length) {
    ui.input.value = PRESET.join('\n');
    source = `已经填好看板里待查的 ${PRESET.length} 个地址`;
    describe();
  }
  dialog.showModal();
  (PRESET.length ? ui.start : ui.input).focus();
})();
