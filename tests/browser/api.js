// 接口: 旧版、新版读同一份数据, 同一个问题的回答应当逐字节一样。
// 新版多出来的字段可以(会写出来是哪几个); 旧版有的, 一个数都不能变(只有下面 OWN 里那几样不比)。不开浏览器, 几秒钟就好, 先跑它。
// 用法: node api.js <旧版端口> <新版端口> [--only=正则]
'use strict';
const kit = require('./kit.js');
const { flags, rest: [oldPort, newPort] } = kit.args();
const { check, finish } = kit.checker('接口');

const day = (back) => new Date(Date.now() + 8 * 3600000 - back * 86400000).toISOString().slice(0, 10);
const ask = async (port, url) => {
  for (let at = 0; ; at++) {
    const reply = await fetch(`http://127.0.0.1:${port}${url}`), text = await reply.text(), body = JSON.parse(text);
    if (!body.pending || at > 100) return { code: reply.status, text, body };       // 有市场还在算: 过一会儿再问
    await kit.wait(300);
  }
};
// 看板刚开时, 异常监控先把地址扫一遍, 一个一个记成"已追踪", 要几秒: 没扫完就比, 两边会各记到一半
const scanned = async (port) => {
  for (let at = 0; at < 60; at++) {
    const { summary } = await kit.json(port, '/api/anomalies');
    if (summary.tracked >= summary.active) return;
    await kit.wait(300);
  }
};
// 这几样是看板自己的(几点问的、几点扫的、扫的时候先碰到谁), 两边差一秒是常事: 不比
const OWN = /^回答\.(now|alerts|config\.(lastSyncAt|lastAlertAt|alertsSent))$/;
const brief = (value) => value === undefined ? '没有' : Array.isArray(value) ? value.length + ' 项' : JSON.stringify(value).slice(0, 80);
// 旧版有的、新版不一样的第一处(都一样就是 null); 新版多的字段记在 extra 里
const changed = (old, now, where, extra) => {
  if (OWN.test(where)) return null;
  if (!old || typeof old !== 'object') return Object.is(old, now) ? null : `${where}: 旧 ${brief(old)}, 新 ${brief(now)}`;
  if (!now || Array.isArray(old) !== Array.isArray(now) || (Array.isArray(old) && old.length !== now.length)) return `${where}: 旧 ${brief(old)}, 新 ${brief(now)}`;
  if (!Array.isArray(old)) for (const key of Object.keys(now)) if (!(key in old)) extra.add(key);
  for (const key of Object.keys(old)) {
    const found = changed(old[key], now[key], where + (Array.isArray(old) ? '[' + key + ']' : '.' + key), extra);
    if (found) return found;
  }
  return null;
};

kit.run(async () => {
  await kit.steady(25);
  const everyone = (await ask(oldPort, '/api/overall?hours=24')).body.rows, one = everyone[20][0], two = everyone[40][0];
  const start = Math.floor((Date.now() / 1000 - 3 * 3600) / 300) * 300, today = day(0), yesterday = day(1);
  const urls = [
    '/api/overall?hours=24', `/api/overall?end=${today}&days=1`, `/api/overall?end=${yesterday}&days=1`, `/api/overall?end=${today}&days=3`, `/api/overall?end=${today}&days=7`,
    `/api/overall?hours=24&address=${one}`, `/api/overall?hours=24&address=${one},${two}`, `/api/overall?end=${today}&days=7&address=${one}`,
    '/api/recent?hours=24', '/api/recent?hours=24&series=eth-updown-15m', '/api/recent?hours=24&series=btc-updown-1d',
    `/api/day?date=${today}`, `/api/day?date=${yesterday}`, `/api/day?date=${yesterday}&top=300`, `/api/day?date=${yesterday}&series=spy-updown-15m`,
    '/api/rounds?hours=24', `/api/rounds?end=${today}&days=3`, `/api/totals?end=${today}&days=30`, `/api/totals?end=${today}&days=7&series=eth-updown-5m`, `/api/round?start=${start}`,
    `/api/address?address=${one}&date=${yesterday}`, `/api/address?address=${one},${two}&date=${yesterday}&series=btc-updown-15m`, `/api/activity?address=${one}`,
    '/api/addresses?days=7', `/api/dailytop?end=${today}&days=3&top=20`, `/api/cohorts?address=${one}&end=${today}&days=7`, `/api/pair?a=${one}&b=${two}&end=${today}&days=7`,
    `/api/correlate?end=${today}&days=7&address=${one}`, `/api/copycheck?address=${one}&end=${today}&days=7`, `/api/roundclusters?start=${start}`, '/api/anomalies'
  ];
  for (const url of urls) {
    const name = url.replaceAll(one, '甲').replaceAll(two, '乙');
    if (!kit.wanted(flags.only, name)) continue;
    try {
      if (url === '/api/anomalies') await Promise.all([oldPort, newPort].map(scanned));
      const [old, now] = await Promise.all([ask(oldPort, url), ask(newPort, url)]), extra = new Set();
      const problem = old.code !== now.code ? `旧版应答 ${old.code}, 新版 ${now.code}` : old.text === now.text ? null : changed(old.body, now.body, '回答', extra);
      check(`${name}  ${kit.size(now.text.length)}${extra.size ? '  新版多了: ' + [...extra].join('、') : ''}`, old.code === 200 && !problem, problem || (old.code === 200 ? null : old.text.slice(0, 200)));
    } catch (error) { check(name, false, String(error.message || error)); }
  }
  finish();
});
