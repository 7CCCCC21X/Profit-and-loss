// 浏览器检查共用的: 开看板、开页面、数下载了多少、等页面静下来、把页面上的字读出来、记结果
'use strict';
const { execFileSync, spawn } = require('child_process');
const fs = require('fs'), net = require('net'), path = require('path');

const LAB = path.join(__dirname, 'lab.py');
const WINDOW = 300;                // 近 24 小时的窗口每 5 分钟往前挪一格

// Playwright: 装在全局的也认
const { chromium, devices } = (() => {
  try { return require('playwright'); } catch (error) { /* 再到全局的目录里找 */ }
  try { return require(path.join(execFileSync('npm', ['root', '-g']).toString().trim(), 'playwright')); } catch (error) {
    console.error('没有 Playwright。先装上: npm install -g playwright && npx playwright install chromium');
    process.exit(2);
  }
})();

const kit = module.exports = {};
kit.wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
kit.launch = () => chromium.launch();

// 命令行: --名字=值 归到 flags, 别的按顺序放在 rest
kit.args = (argv) => {
  const flags = {}, rest = [];
  for (const text of argv || process.argv.slice(2)) {
    const found = /^--([a-z]+)(?:=(.*))?$/.exec(text);
    if (found) flags[found[1]] = found[2] === undefined ? true : found[2]; else rest.push(text);
  }
  return { flags, rest };
};
// --only=正则: 只做名字对得上的
kit.wanted = (only, name) => typeof only !== 'string' || new RegExp(only).test(name);

// ---------- 看板和数据 ----------

kit.lab = (...args) => execFileSync('python3', [LAB].concat(args)).toString().trim();
// 往这几份缓存里放下一批刚结算的, 返回放了几轮
kit.tick = (folders) => +kit.lab('tick', ...folders);

kit.freePort = () => new Promise((resolve, reject) => {
  const server = net.createServer().on('error', reject);
  server.listen(0, '127.0.0.1', () => { const { port } = server.address(); server.close(() => resolve(port)); });
});

const running = new Set();
const stopAll = () => running.forEach((child) => child.kill());
process.on('exit', stopAll);
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(signal, () => process.exit(130));

// 开一个看板, 等它能应答。平常是离线的, folder 里要有 lab.py 编的缓存; 观察列表、日志也都落在那里面。
// 给了 api(假接口的端口, 见 fake.js)就连着它, 缓存从空的开始; 别的接口一概不问。
// 环境变量只带这几个: 真的 API Key、Telegram 设置不该进到检查用的看板里
kit.board = async (program, folder, port, extra, api) => {
  const env = { PREDICT_BINANCE_KLINE: '0' };
  for (const name of ['PATH', 'HOME', 'LANG']) if (process.env[name]) env[name] = process.env[name];
  const log = fs.openSync(path.join(folder, 'board.log'), 'a');
  const from = api ? ['--base-url', 'http://127.0.0.1:' + api, '--series', 'btc-updown-5m'] : ['--offline', '--series', kit.lab('series')];
  const args = ['web', '--no-api-check', '--port', String(port), '--cache-dir', folder].concat(from, extra || []);
  const child = spawn(program, args, { cwd: folder, env, stdio: ['ignore', log, log] });
  const gone = new Promise((resolve) => child.once('exit', resolve));
  running.add(child);
  child.once('exit', () => running.delete(child));
  fs.closeSync(log);
  for (let at = 0; ; at++) {
    if (await fetch(`http://127.0.0.1:${port}/healthz`).then((reply) => reply.ok, () => false)) break;
    if (at > 150 || child.exitCode !== null) throw new Error('看板没开起来, 见 ' + path.join(folder, 'board.log'));
    await kit.wait(100);
  }
  return { port, folder, stop: () => { child.kill(); return gone; } };
};

kit.json = (port, url) => fetch(`http://127.0.0.1:${port}${url}`).then((reply) => reply.json());

// 离下一个 5 分钟还剩不到这么多秒, 就等它过去: 近 24 小时的窗口在那一下往前挪, 两边可能一先一后
kit.steady = async (seconds) => {
  const left = WINDOW - Date.now() / 1000 % WINDOW;
  if (left > seconds) return;
  if (left > 15) console.log(`(等过这个 5 分钟再开始, 还要 ${Math.ceil(left)} 秒)`);
  await kit.wait((left + 1) * 1000);
};

// ---------- 页面 ----------

// 开一个页面(kind: pc 或 phone), 顺便记着 /api/overall 各下载了多少(压缩后的字节)、页面报了什么错
kit.open = async (browser, port, kind) => {
  const look = kind === 'phone' ? { ...devices['iPhone 13'] } : { viewport: { width: 1440, height: 900 } };
  const context = await browser.newContext(Object.assign(look, { acceptDownloads: true }));
  const page = await context.newPage(), cdp = await context.newCDPSession(page);
  const one = { page, context, base: 'http://127.0.0.1:' + port, net: { list: [], open: new Map() }, errors: [] };
  const over = (event, size) => {
    const item = one.net.open.get(event.requestId);
    if (!item) return;
    one.net.open.delete(event.requestId);
    one.net.list.push(Object.assign(item, { size, took: Date.now() - item.at }));
  };
  await cdp.send('Network.enable');
  cdp.on('Network.requestWillBeSent', (event) => {
    if (event.request.url.includes('/api/overall')) one.net.open.set(event.requestId, { url: event.request.url.replace(/^.*\/api\/overall/, ''), at: Date.now() });
  });
  cdp.on('Network.loadingFinished', (event) => over(event, event.encodedDataLength));
  cdp.on('Network.loadingFailed', (event) => over(event, 0));
  page.on('pageerror', (error) => one.errors.push(String(error)));
  page.on('console', (message) => { if (message.type() === 'error' && !/Failed to load resource|favicon/.test(message.text())) one.errors.push(message.text()); });
  return one;
};

// 等"全部市场"页静下来: 没有在取的, 没有淡着的、转着的, 看板也整理完了
kit.settle = async (one, limit) => {
  const end = Date.now() + (limit || 30000);
  for (let still = 0; still < 3;) {
    const busy = one.net.open.size || await one.page.evaluate(() => {
      const view = document.querySelector('#view'), top = document.querySelector('.all-top-card');
      return !view || !view.children.length || !!document.querySelector('#view.is-loading, .is-waiting') || /正在整理/.test(top ? top.innerText : '');
    });
    still = busy ? 0 : still + 1;
    if (Date.now() > end) throw new Error('一直没静下来: ' + JSON.stringify([...one.net.open.values()]));
    await kit.wait(50);
  }
};

// 整页的字, 一行一行的
kit.read = (one) => one.page.evaluate(() => document.querySelector('#view').innerText.split('\n').map((line) => line.replace(/\s+/g, ' ').trim()).filter(Boolean));

// 从上次问到现在下载了多少
kit.taken = (one) => {
  const list = one.net.list.splice(0);
  return { count: list.length, size: list.reduce((sum, item) => sum + item.size, 0), list };
};

kit.size = (bytes) => bytes >= 1e6 ? (bytes / 1e6).toFixed(2) + ' MB' : (bytes / 1000).toFixed(1) + ' KB';

// 两份字哪里不一样(一样就是 null)。一处一处都列出来(最多 6 处): 有意改了一处时, 看得出别处是不是也跟着变了
kit.differ = (old, now) => {
  let head = 0, tail = 0;
  while (head < old.length && head < now.length && old[head] === now[head]) head++;
  if (head === old.length && head === now.length) return null;
  while (tail < Math.min(old.length, now.length) - head && old[old.length - 1 - tail] === now[now.length - 1 - tail]) tail++;
  const a = old.slice(head, old.length - tail), b = now.slice(head, now.length - tail), places = [];
  if (a.length * b.length > 4e6) places.push([head, a, b]);             // 导出的整份有一万多行: 只说从哪到哪
  else {
    // same[i][j]: a 从 i 起、b 从 j 起, 最多有几行一样(按先后)
    const same = Array.from({ length: a.length + 1 }, () => new Uint16Array(b.length + 1)), equal = (i, j) => i < a.length && j < b.length && a[i] === b[j];
    for (let i = a.length - 1; i >= 0; i--) for (let j = b.length - 1; j >= 0; j--) same[i][j] = a[i] === b[j] ? same[i + 1][j + 1] + 1 : Math.max(same[i + 1][j], same[i][j + 1]);
    for (let i = 0, j = 0; i < a.length || j < b.length;) {
      if (equal(i, j)) { i++; j++; continue; }
      const from = [i, j];
      while (!equal(i, j) && (i < a.length || j < b.length)) if (j >= b.length || (i < a.length && same[i + 1][j] >= same[i][j + 1])) i++; else j++;
      places.push([head + from[1], a.slice(from[0], i), b.slice(from[1], j)]);
    }
  }
  const show = (lines) => lines.length ? `(${lines.length} 行) ` + lines.slice(0, 3).join(' ¦ ').slice(0, 200) + (lines.length > 3 ? ' …' : '') : '(没有)';
  return `${places.length} 处不一样` + places.slice(0, 6).map(([at, was, is]) => `\n      第 ${at + 1} 行\n        旧 ${show(was)}\n        新 ${show(is)}`).join('') + (places.length > 6 ? `\n      还有 ${places.length - 6} 处` : '');
};

// ---------- 记结果 ----------

// check(名字, 对不对, 不对时写出来的东西); finish() 写一行合计, 有没过的就以 1 退出
kit.checker = (title) => {
  let done = 0, bad = 0;
  return {
    check: (name, ok, more) => {
      done++;
      if (!ok) bad++;
      const text = ok || more === undefined || more === null ? '' : '\n      ' + (typeof more === 'string' ? more : JSON.stringify(more)).slice(0, 2400);
      console.log((ok ? '✓ ' : '✗ ') + name + text);
      return ok;
    },
    finish: (note) => {
      console.log(`${title}: ${done} 项, 没过 ${bad} 项${note ? '; ' + note : ''}`);
      process.exit(bad || !done ? 1 : 0);
    }
  };
};
// 脚本自己出错(不是哪一项没过)
kit.run = (main) => main().catch((error) => { console.error(error); process.exit(2); });
