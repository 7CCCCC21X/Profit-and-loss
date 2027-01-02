// 排版和操作: 要紧的是不是第一屏就看得到、按钮够不够得着、长的有没有收着、搜索认不认得各种写法。只看新版。
// "实时监控""对手方"要连着接口才有内容, 用另一个连着假接口(fake.js)的看板。
// 用法: node layout.js <pc|phone> <离线看板的端口> <连着假接口的看板的端口> <截图放哪> [--only=正则]
'use strict';
const fs = require('fs'), path = require('path'), kit = require('./kit.js'), { people } = require('./fake.js');
const { flags, rest: [kind, offline, online, shots] } = kit.args(), phone = kind === 'phone';
const { check, finish } = kit.checker('排版和操作(' + kind + ')');

const short = (address) => address.slice(0, 6) + '…' + address.slice(-4);
const plain = (text) => text.replace(/\s+/g, ' ').trim();
let browser;
const open = async (port, hash, selector) => {
  const one = await kit.open(browser, port, kind);
  one.page.setDefaultTimeout(8000);
  await one.page.goto(one.base + '/#' + hash);
  await one.page.waitForSelector(selector || '#view table', { timeout: 25000 });
  return one;
};
// 等到 look 交回来的东西过得了 test; 一直过不了就把最后的样子交回去, 由 check 去说哪里不对
const until = async (look, test, limit) => {
  for (const end = Date.now() + (limit || 6000); ;) {
    const seen = await look().catch(() => null);
    if ((seen !== null && test(seen)) || Date.now() > end) return seen;
    await kit.wait(60);
  }
};
const screenshot = (one, name) => one.page.screenshot({ path: path.join(shots, kind + '_' + name + '.png') });
// 在开着的页面里换到另一页, 等旧的那页真的换走了(不等的话, 量到的是还没换走的那一页)
const visit = async (one, hash) => {
  await one.page.evaluate(() => { for (const node of document.querySelectorAll('#view > *')) node.dataset.old = '1'; });
  await one.page.goto(one.base + '/#' + hash);
  await one.page.waitForFunction(() => document.querySelector('#view > *') && !document.querySelector('#view > [data-old]'));
};
// 页面上的一块在哪(相对这一屏的顶上), 看不见的是 null
const spot = (one, selector) => one.page.evaluate((css) => {
  const node = document.querySelector(css), box = node && node.getBoundingClientRect();
  return box && box.height ? { top: Math.round(box.top), bottom: Math.round(box.bottom), left: Math.round(box.left), right: Math.round(box.right), height: Math.round(box.height) } : null;
}, selector);
const screen = (one) => one.page.evaluate(() => ({ width: innerWidth, height: innerHeight, wider: document.documentElement.scrollWidth - innerWidth }));

const groups = {
  async '搜索'() {
    const one = await open(offline, '/'), { page } = one, box = page.locator('.top-tools input[type=search]').first();
    const [a, b] = (await kit.json(offline, '/api/recent?hours=24')).rows.slice(3, 5).map((row) => row[0].toLowerCase());
    const yesterday = await page.evaluate(() => PB.dates.add(PB.today(), -1)), quarter = Math.floor(Date.now() / 900000) * 900 - 7200;
    const offers = () => page.evaluate(() => [...document.querySelectorAll('.search-results [role=option], .search-results .empty, .search-results .search-foot')].map((node) => node.innerText.replace(/\s+/g, ' ').trim()));
    const where = () => page.evaluate(() => location.search + location.hash);
    const type = async (text, test) => { await box.click(); await box.fill(text); return until(offers, (list) => list.length && test(list)); };
    // [名字, 框里写什么, 第一个候选里有什么, 回车以后网址里有什么]
    for (const [name, text, first, to] of [
      ['Predict 主页链接', 'https://predict.fun/zh-cn/portfolio/' + a, short(a), '#/address/' + a],
      ['页面上的短写', short(b), short(b), '#/address/' + b],
      ['短写, 三个点', b.slice(0, 6) + '...' + b.slice(-4), short(b), '#/address/' + b],
      ['贴两个地址', a + ' ' + b, '集群对比', '#/versus?mode=pair&a=' + a + '&b=' + b],
      ['日期', yesterday, '这一页看这天', 'end=' + yesterday],
      ['昨天的一个时间', '昨天 10:35', '10:35–10:40', '#/round/'],
      ['别的市场的场次链接', 'https://predict.fun/zh-cn/market/btc-updown-15m-' + quarter, 'BTC 15 分钟', '?market=btc-updown-15m#/round/' + quarter]
    ]) {
      await page.goto(one.base + '/#/board');
      await page.waitForSelector('#view table');
      const list = await type(text, (found) => found[0].includes(first));
      check(`搜${name}: 第一个就是`, list[0].includes(first), list);
      await box.press('Enter');
      const now = await until(where, (url) => url.includes(to));
      check(`搜${name}: 回车就到`, now.includes(to), now);
    }
    await page.goto(one.base + '/#/board');
    await page.waitForSelector('#view table');
    const five = (await type('5m', (list) => /分钟/.test(list[0]))).filter((text) => /^市场/.test(text));
    check('搜 5m: 只有 5 分钟的市场, 正在看的在前', five.length === 3 && five.every((text) => / 5 分钟/.test(text)) && /当前市场/.test(five[0]), five);
    const hash = await type('0x' + 'ab'.repeat(32), (list) => /哈希/.test(list[0]));
    check('贴了交易哈希: 写明不是地址', /交易的哈希/.test(hash[0]), hash);
    const many = await type('0xa', (list) => list.length > 5);
    check('对得上的太多: 写着还有几个', /还有 [\d,]+ 个地址对得上/.test(many[many.length - 1]), many);
    await screenshot(one, '搜索');
    // 键盘弹出来, 看得见的只剩一小截
    await page.setViewportSize({ width: page.viewportSize().width, height: 340 });
    const fitted = await until(() => page.evaluate(() => { const list = document.querySelector('.search-results'), box = list.getBoundingClientRect(); return { bottom: Math.round(box.bottom), hidden: list.scrollHeight - list.clientHeight }; }), (seen) => seen.bottom <= 340);
    check('屏幕矮了(键盘弹出来): 候选框还在看得见的地方, 多的在框里滚', fitted.bottom <= 340 && fitted.hidden > 20, fitted);
    // 框里的提示字: 各种宽度都写得下, 不露半截
    const cut = [];
    for (const width of phone ? [320, 360, 390, 430] : [820, 1100, 1280, 1366, 1440, 1920]) {
      await page.setViewportSize({ width, height: 800 });
      await page.reload();
      await box.waitFor();
      const hint = await box.evaluate((node) => {
        const style = getComputedStyle(node), pen = document.createElement('canvas').getContext('2d');
        pen.font = style.font;
        return { text: node.placeholder, need: Math.ceil(pen.measureText(node.placeholder).width), room: Math.floor(node.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)) };
      });
      if (hint.need > hint.room) cut.push([width, hint]);
    }
    check('框里的提示字每种宽度都写得下', !cut.length, cut);
    return one;
  },

  async '表格上面的搜索框'() {
    const one = await open(offline, '/'), { page } = one;
    const round = await page.evaluate(() => Math.floor(PB.now() / 300) * 300 - 5400), full = {};
    for (const row of (await kit.json(offline, '/api/overall?hours=24')).rows) full[short(row[0])] = row[0];
    for (const [name, hash] of [['排行榜', '/board'], ['全部市场', '/all'], ['观察列表', '/watch'], ['全部备注', '/watch?tab=remarks'], ['单轮', '/round/' + round]]) {
      await visit(one, hash);
      const input = page.locator('#view input[type=search]').first();
      await input.waitFor();
      // 搜索框所在那张卡片里的表: 几行, 每行是谁; 空的时候写着什么
      const rows = () => input.evaluate((node) => {
        const card = node.closest('.card') || document.querySelector('#view');
        return { list: [...card.querySelectorAll('table.tbl tbody tr')].map((row) => row.querySelector('.hex')).filter(Boolean).map((hex) => hex.innerText.trim()), text: card.innerText.slice(0, 4000) };
      });
      const before = await until(rows, (seen) => seen.list.length > 1, 12000), who = before.list[before.list.length - 1] || '';
      check(name + ': 有好几行', before.list.length > 1 && !!full[who], [before.list.length, who, before.text.slice(0, 300)]);
      await input.fill(who);
      const found = await until(rows, (seen) => seen.list.length === 1);
      check(name + ': 填短写, 只剩它', found.list.length === 1 && found.list[0] === who, [who, found.list]);
      await input.fill('https://predict.fun/zh-cn/portfolio/' + full[who]);
      await kit.wait(500);
      const linked = await until(rows, (seen) => seen.list.length === 1);
      check(name + ': 填主页链接, 一样', linked.list.length === 1 && linked.list[0] === who, linked.list);
      await input.fill('0x1234…0000');
      const none = await until(rows, (seen) => !seen.list.length && /没有/.test(seen.text));
      check(name + ': 没有的, 写明白', !none.list.length && /没有/.test(none.text), none);
      await input.fill('');
      const back = await until(rows, (seen) => seen.list.length === before.list.length);
      check(name + ': 清空就恢复', back.list.length === before.list.length, [before.list.length, back.list.length]);
    }
    return one;
  },

  async 'Top N 弹窗'() {
    const one = await open(offline, '/all'), { page } = one;
    let hold = 0;
    await page.route('**/api/dailytop*', async (route) => { if (hold) await kit.wait(hold); return route.continue().catch(() => {}); });
    if (!phone) await page.setViewportSize({ width: 1366, height: 650 });          // 矮的笔记本
    await page.locator('#view button', { hasText: '按日 Top N 提取' }).first().click();
    const look = () => page.evaluate(() => {
      const shown = (node) => node && node.offsetWidth > 0, box = (node) => node.getBoundingClientRect(), dialog = document.querySelector('.modal');
      const slot = dialog.querySelector('.topn-table-slot'), foot = dialog.querySelector('.actions'), rows = [...slot.querySelectorAll('tbody tr')];
      const buttons = [...foot.querySelectorAll('button')].filter(shown), top = Math.max(0, box(slot).top), bottom = Math.min(box(slot).bottom, box(foot).top, innerHeight);
      return {
        rows: rows.length, seen: rows.filter((row) => box(row).top >= top - 1 && box(row).bottom <= bottom + 1).length,
        buttons: buttons.map((node) => node.innerText + (node.disabled ? '(点不了)' : '')), offScreen: buttons.filter((node) => box(node).bottom > innerHeight || box(node).top < 0).length,
        off: buttons.filter((node) => node.disabled).length, form: shown(dialog.querySelector('.topn-controls')), line: shown(dialog.querySelector('.topn-cond')),
        stale: shown(dialog.querySelector('.topn-stale')), dim: slot.classList.contains('is-loading'), wider: dialog.scrollWidth - dialog.clientWidth
      };
    });
    const first = await until(look, (seen) => seen.rows > 5 && !seen.dim, 20000);
    check('打开就看得到前几名', first.rows > 5 && first.seen >= 3, first);
    check('底下的按钮都在屏幕里, 弹窗不用横着滑', first.buttons.length >= 4 && !first.offScreen && first.wider <= 1, first);
    if (phone) check('手机上条件收成一行', first.line && !first.form, first);
    await screenshot(one, 'TopN');
    const press = (text) => page.locator('.modal button').filter({ hasText: new RegExp('^' + text) }).filter({ visible: true }).first().click();
    if (phone) await press('改条件');
    await page.locator('.topn-controls select').nth(2).selectOption('no_api');
    const changed = await until(look, (seen) => seen.stale);
    check('改了条件还没提取: 写明下面还是改之前的', changed.stale && changed.rows === first.rows, changed);
    hold = 1200;
    await press('提取预览');
    const wait = await until(look, (seen) => seen.dim, 1000);
    check('提取的时候表变淡、底下的按钮点不了', wait.dim && wait.off >= 3 && wait.rows === first.rows, wait);
    const done = await until(look, (seen) => !seen.dim && !seen.stale);
    check('提取完恢复' + (phone ? ', 条件又收起来' : ''), !done.dim && !done.stale && done.rows > 0 && (!phone || !done.form), done);
    hold = 0;
    await press('关闭');
    check('关得掉', await until(() => page.locator('.modal').count(), (count) => count === 0) === 0);
    return one;
  },

  async '异常盈利榜'() {
    const one = await open(offline, '/anomalies'), { page } = one;
    const look = () => page.evaluate(() => {
      const table = document.querySelector('#view table.tbl'), rows = [...table.tBodies[0].rows], wrap = table.closest('.table-wrap');
      const tops = rows.map((row) => row.getBoundingClientRect()), edge = wrap.getBoundingClientRect().right;
      return {
        rows: rows.length, seen: tops.filter((box) => box.bottom <= innerHeight).length, height: Math.round(Math.max(...tops.slice(0, 10).map((box) => box.height))),
        cut: [...table.tHead.rows[0].cells].filter((cell) => cell.getBoundingClientRect().right > edge + 1).map((cell) => cell.innerText.trim()), tags: table.querySelectorAll('.tag.wait').length
      };
    });
    const seen = await until(look, (now) => now.rows > 8 && now.tags > 0, 15000);
    check('第一屏看得到好几个钱包', seen.seen >= (phone ? 2 : 8), seen);
    check('一个钱包只占一行', seen.height <= (phone ? 64 : 52), seen);
    check(phone ? '钱包、净利润、胜率不用横着滑就看得到' : '1440 宽的电脑上每一列都看得全', !seen.cut.some((name) => !phone || /钱包|净利润|胜率/.test(name)), seen);
    await screenshot(one, '异常盈利榜');
    return one;
  },

  async '钱包研究'() {
    const one = await open(offline, '/research', '.res-tabs-list [role=tab]');
    const tabs = await one.page.evaluate(() => [...document.querySelectorAll('.res-tabs-list [role=tab]')].map((node) => { const box = node.getBoundingClientRect(); return { text: node.innerText.trim(), shown: box.height > 0 && box.left >= 0 && box.right <= innerWidth && box.bottom <= innerHeight }; }));
    check('六个页签第一屏都看得见', tabs.length === 6 && tabs.every((tab) => tab.shown), tabs);
    return one;
  },

  async '策略页的联动'() {
    const one = await open(offline, '/strategy', '#view .card');
    const look = () => one.page.evaluate(() => {
      const card = [...document.querySelectorAll('#view .card')].find((node) => /同周期市场联动/.test(node.querySelector('h2, h3') ? node.querySelector('h2, h3').innerText : ''));
      return { rows: card.querySelectorAll('tbody tr').length, painted: card.querySelectorAll('.gain, .loss, .bg-gain, .bg-loss').length, words: [...card.querySelectorAll('tbody tr td:nth-child(3)')].map((cell) => cell.innerText.replace(/\s+/g, ' ').trim()) };
    });
    const seen = await until(look, (now) => now.rows > 0, 20000);
    check('同向率用字写着怎么看, 不涂赚亏的红绿', seen && seen.rows > 0 && !seen.painted && seen.words.every((text) => /抛硬币|同向|反向|看不出来/.test(text)), seen);
    return one;
  },

  async '地址页的各市场盈亏'() {
    const [row] = (await kit.json(offline, '/api/overall?hours=24')).rows.slice().sort((a, b) => b[9].length - a[9].length);
    const one = await open(offline, '/address/' + row[0] + '?span=24h', '#view .card');
    const look = () => one.page.evaluate(() => {
      const card = [...document.querySelectorAll('#view .card')].find((node) => node.querySelector('h2') && /^各市场盈亏/.test(node.querySelector('h2').innerText)), text = card.innerText;
      const names = PB.meta.markets.map((market) => market.label), toggle = [...card.querySelectorAll('button')].find((node) => /展开全部|只看前/.test(node.innerText));
      return { rows: card.querySelectorAll('tbody tr').length, twice: names.filter((name) => text.split(name).length > 2), toggle: toggle ? toggle.innerText : null, waiting: /整理|正在/.test(text) };
    });
    const some = await until(look, (now) => now.rows > 3 && !now.waiting, 20000);
    check('一个市场只列一遍', some && some.rows > 3 && !some.twice.length, some);
    check(`市场多(${row[9].length} 个)的先列赚亏最大的几个`, some.rows <= 10 && /展开全部/.test(some.toggle || ''), some);
    await one.page.locator('#view button', { hasText: '展开全部' }).first().click();
    const all = await until(look, (now) => now.rows === row[9].length);
    check('点了就全列出来', all.rows === row[9].length && !all.twice.length, [all, row[9].length]);
    return one;
  },

  async '实时监控'() {
    const one = await open(online, '/live', '.live-book tbody tr, .live-book .book-row, .live-book');
    const parts = ['live-chart', 'live-flows', 'live-who', 'live-book', 'live-fills'];
    await until(() => one.page.evaluate(() => document.querySelector('.live-fills').innerText.length), (length) => length > 200, 20000);
    const tops = {};
    for (const name of parts) tops[name] = await spot(one, '.' + name);
    const order = parts.slice().sort((a, b) => tops[a].top - tops[b].top);
    if (phone) {
      check('先看要紧的: 走势 → 钱往哪边走 → 观察的地址 → 订单簿 → 成交', order.join() === parts.join(), order);
      const jumps = await spot(one, '.live-jumps');
      check('顶上有一排跳转, 第一屏就看得到', jumps && jumps.bottom <= (await screen(one)).height, jumps);
      check('订单簿不超过一屏半', tops['live-book'].height <= 1000, tops['live-book']);
    } else {
      check('电脑上订单簿在右边最上面', tops['live-book'].left > tops['live-chart'].right - 2 && Math.abs(tops['live-book'].top - tops['live-chart'].top) < 4, tops);
      check('电脑上没有那一排跳转', !(await spot(one, '.live-jumps')));
    }
    await screenshot(one, '实时监控');
    return one;
  },

  async '对手方 值得注意的往来'() {
    const one = await open(online, '/versus/' + people.hero, '#view .card'), { page } = one;
    const look = () => page.evaluate(() => [...document.querySelectorAll('.notable-group')].map((group) => ({
      key: group.dataset.group, rows: group.querySelectorAll('.notable-row').length, button: group.querySelector('button[aria-expanded]') ? group.querySelector('button[aria-expanded]').innerText.trim() : null
    })));
    const few = phone ? 2 : 3, before = await until(look, (list) => list.some((group) => group.button), 30000);
    check('先列几个, 多的收着', before && before.some((group) => group.button) && before.every((group) => group.rows <= few + 2 && (!group.button || group.rows === few)), before);
    const target = before.find((group) => group.button), height = (await spot(one, '.notable')).height;
    check('整张卡片不超过两屏', height <= 2 * (await screen(one)).height, height);
    await screenshot(one, '对手方');
    const toggle = () => page.locator(`.notable-group[data-group="${target.key}"] button[aria-expanded]`).first().click(), now = (list) => list.find((group) => group.key === target.key);
    await toggle();
    const opened = now(await until(look, (list) => now(list).rows > few));
    check('点了在原地展开', opened.rows > few && /收起/.test(opened.button), [target, opened]);
    await page.evaluate(() => PB.emit('names'));
    await kit.wait(900);
    check('页面重画时不收起来', now(await look()).rows === opened.rows, now(await look()));
    await toggle();
    check('再点收起来', now(await until(look, (list) => now(list).rows === few)).rows === few);
    return one;
  }
};

kit.run(async () => {
  fs.mkdirSync(shots, { recursive: true });
  browser = await kit.launch();
  const some = Object.entries(groups).filter(([name]) => kit.wanted(flags.only, name));
  const play = async ([name, work]) => {
    try {
      const one = await work(), now = await screen(one);
      check(name + ': 页面不比屏幕宽、没有报错', now.wider <= 0 && !one.errors.length, [now, one.errors.slice(0, 3)]);
      await one.context.close();
    } catch (error) { check(name + ': 没跑完', false, plain(String(error.message || error)).slice(0, 300)); }
  };
  for (let at = 0; at < some.length; at += 3) await Promise.all(some.slice(at, at + 3).map(play));                // 三组三组一起跑
  await browser.close();
  finish();
});
