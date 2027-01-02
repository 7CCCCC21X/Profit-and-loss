// "全部市场"页的边角: 网慢、没取到、等的时候又有别的事、导出、看板还在整理、正在打字时结算。只看新版。
// 用法: node edge.js <pc|phone> <新版端口> <截图放哪> <缓存目录> [--only=正则]
'use strict';
const fs = require('fs'), path = require('path'), kit = require('./kit.js');
const { flags, rest: [kind, port, shots, folder] } = kit.args(), phone = kind === 'phone';
const { check, finish } = kit.checker('边角(' + kind + ')');

const SEARCH = '在榜单里搜地址、备注名、昵称';
const isWhole = (url) => /[?&]since=/.test(url);                     // 取整份的(只取变了的也是它)
const isVolume = (url) => url.includes('sort=volume');
const count = (number) => number.toLocaleString('en-US');
// 对照用的整份: 每次比的时候现取
const everyone = () => kit.json(port, '/api/overall?hours=24').then((reply) => reply.rows);

let browser;
// 每一组都开新的页面(手上什么都没有)。one.rules 里的规矩管着 /api/overall: {test, delay 晚多少毫秒 | fail 断掉 | change 改回答(url 先改网址)};
// 一开始就要有的直接写在这里, 后来再加、再撤的改 one.rules
const fresh = async (...rules) => {
  const one = await kit.open(browser, port, kind);
  one.rules = rules;
  await one.page.route('**/api/overall?**', async (route) => {
    const url = route.request().url(), rule = one.rules.find((item) => item.test(url));
    if (rule && rule.fail) return route.abort();
    if (rule && rule.change) {
      const reply = await route.fetch({ url: rule.url ? rule.url(url) : url });
      return route.fulfill({ response: reply, json: rule.change(await reply.json()) });
    }
    if (rule && rule.delay) await kit.wait(rule.delay);
    return route.continue().catch(() => {});                         // 等的时候页面关了
  });
  await one.page.goto(one.base + '/#/all?span=24h');
  return one;
};
// 现在页面上是什么样
const view = (one) => one.page.evaluate(() => {
  const text = (selector) => { const node = document.querySelector(selector); return node ? node.innerText.replace(/\s+/g, ' ').trim() : null; };
  const board = document.querySelector('.all-board'), exporting = [...document.querySelectorAll('.map-tools button')].find((node) => /导出/.test(node.innerText));
  return {
    title: board && board.closest('.card').querySelector('.card-head h2').innerText,
    rows: document.querySelectorAll('.all-board tbody tr').length,
    first: (text('.all-board tbody tr') || '').replace(' 待查', ''),
    dim: !!document.querySelector('.is-waiting'),
    note: text('.list-wait'),                                        // 榜单上面那句"正在取…"、"没取到…"
    banner: text('.banner.coverage'),
    top: text('.all-top-card .note'),                                // 合计上面那句"看板正在整理…"
    kpi: text('.kpi'),
    settled: (document.querySelector('#view').innerText.match(/已结算的\s*([\d,]+)/) || [])[1],
    count: text('.pager span'),
    pressed: [...document.querySelectorAll('.all-board-bar .seg [aria-pressed=true]')].map((node) => node.innerText),
    typed: (document.querySelector('.all-board-bar input[type=search]') || {}).value,
    focus: document.activeElement.getAttribute('aria-label') || document.activeElement.tagName,
    exportText: exporting && exporting.innerText,
    exportOff: exporting && exporting.disabled
  };
});
// 等到页面上是这样; 一直等不到就把最后的样子交回去, 由 check 去说哪里不对
const until = async (one, test, limit) => {
  for (const end = Date.now() + (limit || 12000); ;) {
    const seen = await view(one).catch(() => null);
    if (seen && (test(seen) || Date.now() > end)) return seen;
    await kit.wait(60);
  }
};
const drawn = (one) => until(one, (seen) => seen.rows === 50);
const button = (one, selector, text) => one.page.locator(selector, { hasText: text }).first();
const bar = (one, text) => button(one, '.all-board-bar .seg button', text).click();
const emit = (one, ...names) => one.page.evaluate((list) => list.forEach((name) => window.PB.emit(name)), names);
const settledNow = (one) => one.page.evaluate(() => window.PB.emit('status', [window.PB.today()]));
const go = (one, hash) => one.page.evaluate((to) => window.PB.go(to), hash);
const screenshot = (one, name) => one.page.screenshot({ path: path.join(shots, kind + '_' + name + '.png') });
const has = (text, want) => (text || '').includes(want);
// 看板还没算完时的回答: 有几个市场标着还在算, 没有版本号
const unfinished = (markets, accounts) => (reply) => {
  delete reply.version;
  reply.pending = markets.length;
  for (const at of markets) Object.assign(reply.markets[at], { pending: 1, up: 0 });
  if (reply.brief) reply.brief.accounts = accounts;
  return reply;
};
const withoutSince = (url) => url.replace(/&since=[^&]*/, '');

const groups = {
  async '网慢: 搜索要等整份'() {
    const one = await fresh({ test: isWhole, delay: 2500 });
    const before = await drawn(one);
    check('整份还没到就画好了 50 行, 没写"正在取"', before.rows === 50 && !before.note && !before.dim, before);
    await one.page.getByLabel(SEARCH).fill('0xab');
    const wait = await until(one, (seen) => seen.note);
    check('等的时候写明在取全部地址, 原来的行还在(淡着)', /正在取全部 [\d,]+ 个地址, 到了就按现在的条件排/.test(wait.note) && wait.dim && wait.rows === 50, wait);
    check('等的时候标题还是原来的', wait.title === before.title, [wait.title, before.title]);
    await one.page.locator('.all-board').scrollIntoViewIfNeeded();
    await screenshot(one, 'wait');
    const after = await until(one, (seen) => !seen.note && !seen.dim && seen.first !== before.first);
    const wanted = (await everyone()).filter((row) => row[0].toLowerCase().includes('0xab')).length;
    check('到了以后是搜出来的', has(after.count, '共 ' + count(wanted) + ' 条'), [after.count, wanted]);
    check('焦点和打的字还在搜索框里', after.focus === SEARCH && after.typed === '0xab', [after.focus, after.typed]);
    check('导出按钮写着筛出来几个', after.exportText === '导出筛选结果(' + count(wanted) + ')' && !after.exportOff, [after.exportText, after.exportOff]);
    return one;
  },

  async '整份没取到: 写明、能重试'() {
    const one = await fresh({ test: isWhole, fail: true });
    await drawn(one);
    await bar(one, '玩了 2 个市场以上');
    const failed = await until(one, (seen) => /没取到/.test(seen.note));
    check('没取到写明原因和重试', /没取到全部地址: .+重试/.test(failed.note), failed.note);
    await screenshot(one, 'failed');
    one.rules.length = 0;
    await button(one, '.list-wait button', '重试').click();
    const after = await until(one, (seen) => !seen.note && !seen.dim);
    const several = (await everyone()).filter((row) => row[9].length > 1).length;
    check('重试以后是筛出来的', has(after.count, '共 ' + count(several) + ' 条'), [after.count, several]);
    return one;
  },

  async '换排法时没取到: 原来的留着、写明、能重试'() {
    const one = await fresh({ test: isWhole, fail: true });
    const before = await drawn(one);
    one.rules.push({ test: isVolume, fail: true });
    await bar(one, '按成交额');
    const failed = await until(one, (seen) => seen.banner);
    check('横幅写明没刷新成功, 留着的是换之前的', /没刷新成功/.test(failed.banner) && /刚选的范围或排法没取到\(.+\), 先留着换之前的/.test(failed.banner), failed.banner);
    await emit(one, 'names', 'flags');                               // 中间名字、标记到了
    await kit.wait(900);
    const still = await view(one);
    check('行还是原来的、淡着, 标题也没换(中间名字到了也一样)', [failed, still].every((seen) => seen.first === before.first && seen.rows === 50 && seen.dim && seen.title === before.title && seen.banner), still);
    await screenshot(one, 'kept');
    check('榜单上也写着, 能重试(手机上看不到横幅)', /刚选的范围或排法没取到\(.+\), 先留着换之前的 ?重试/.test(still.note), still.note);
    await bar(one, '按总盈亏');
    const back = await view(one);
    check('换回原来的排法马上就好', !back.dim && !back.note && back.first === before.first && back.title === before.title, back);
    await bar(one, '按成交额');
    const again = await until(one, (seen) => seen.note);
    check('再换过去还是写着, 只有一句', /先留着换之前的/.test(again.note) && await one.page.locator('.list-wait').count() === 1, again.note);
    one.rules.length = 0;
    await button(one, phone ? '.list-wait button' : '.banner.coverage button', '重试').click({ timeout: 4000 });
    const after = await until(one, (seen) => !seen.banner && !seen.dim);
    check('重试以后按成交额排好了', !after.note && /成交额最大/.test(after.title) && after.first !== before.first && after.pressed.includes('按成交额'), after);
    return one;
  },

  async '换排法时网慢, 名字正好到了: 原来的行不闪掉, 也不多要一遍'() {
    const one = await fresh({ test: isWhole, fail: true });
    const before = await drawn(one);
    one.rules.push({ test: isVolume, delay: 1500 });
    await kit.settle(one);
    kit.taken(one);
    await bar(one, '按成交额');
    await kit.wait(200);
    await emit(one, 'names', 'flags', 'watch');
    await kit.wait(800);
    const wait = await view(one);
    check('等的时候原来的行、标题都在, 淡着', wait.rows === 50 && wait.first === before.first && wait.title === before.title && wait.dim, wait);
    const after = await until(one, (seen) => /成交额最大/.test(seen.title) && !seen.dim);
    check('到了就换上', after.rows === 50 && after.first !== before.first, after);
    const asked = kit.taken(one).list.filter((item) => isVolume(item.url) && !isWhole(item.url)).length;
    check('按成交额的只要了一遍', asked === 1, asked);
    return one;
  },

  async '换周期时没取到: 横幅写明, 名字到了也不乱, 重试就好'() {
    const one = await fresh({ test: isWhole, fail: true });
    const before = await drawn(one);
    one.rules.push({ test: (url) => url.includes('interval=900'), fail: true });
    await button(one, '.all-filters .seg button', '15m').click();
    const failed = await until(one, (seen) => seen.banner);
    await emit(one, 'names', 'flags');
    await kit.wait(900);
    const still = await view(one);
    check('横幅写明留着的是换之前的, 数字也是换之前的', [failed, still].every((seen) => /刚选的范围或排法没取到\(.+\), 先留着换之前的/.test(seen.banner) && seen.kpi === before.kpi && seen.first === before.first && seen.settled === before.settled), still);
    one.rules.length = 0;
    await button(one, '.banner.coverage button', '重试').click({ timeout: 4000 });
    const after = await until(one, (seen) => !seen.banner && seen.settled !== before.settled);
    check('重试以后是 15 分钟的', !after.banner && /15/.test(after.title) && after.kpi !== before.kpi, after);
    return one;
  },

  async '刚打开就按轮数筛'() {
    const one = await fresh({ test: isWhole, delay: 2000 });
    const before = await drawn(one), said = () => one.page.locator('.rounds-foot .rounds-count').innerText({ timeout: 3000 }).catch(() => '(小框没了)');
    await one.page.locator('.all-board-bar .rounds-anchor button').first().click();
    await button(one, '.rounds-pop .rounds-pill', '≥50').click();
    const wait = await view(one), first = await said();
    check('小框里先写正在取', /正在取全部 [\d,]+ 个地址/.test(first), first);
    check('榜单淡着, 写明在取', wait.dim && /正在取全部/.test(wait.note) && wait.first === before.first, wait);
    const after = await until(one, (seen) => !seen.note && !seen.dim), rows = await everyone();
    const wanted = rows.filter((row) => row[3] >= 50).length, then = await said();
    check('到了以后小框还开着, 写着符合几个', then === '符合 ' + count(wanted) + ' / ' + count(rows.length) + ' 个地址', [then, wanted]);
    check('榜单是筛出来的', has(after.count, '共 ' + count(wanted) + ' 条') && after.exportText === '导出筛选结果(' + count(wanted) + ')', [after.count, after.exportText, wanted]);
    await screenshot(one, 'rounds');
    return one;
  },

  async '留着搜索词离开再回来'() {
    const one = await fresh();
    await drawn(one);
    await kit.settle(one);
    await one.page.getByLabel(SEARCH).fill('0xab');
    await until(one, (seen) => /0xab/i.test(seen.first));
    await kit.settle(one);
    await go(one, '/watch');
    await kit.wait(400);
    // 换成手上没有整份的一段, 网也慢
    one.rules.push({ test: isWhole, delay: 1800 });
    await one.page.evaluate(() => window.PB.go('/all?end=' + window.PB.dates.add(window.PB.today(), -2)));
    const wait = await until(one, (seen) => seen.note);
    check('等整份的时候先淡着画出前几名, 写明在取', wait.rows === 50 && wait.dim && /正在取全部/.test(wait.note), wait);
    const after = await until(one, (seen) => !seen.note && !seen.dim && seen.rows > 0);
    check('到了以后是搜出来的, 搜索词还在', after.typed === '0xab' && /0xab/i.test(after.first) && /导出筛选结果/.test(after.exportText), after);
    return one;
  },

  async '网慢时导出: 等到了才下载, 中间页面重画也不丢'() {
    const one = await fresh({ test: isWhole, delay: 2500 });
    await drawn(one);
    const coming = one.page.waitForEvent('download', { timeout: 15000 });
    await button(one, '.map-tools button', '导出').click();
    check('点了导出先等着, 按钮按不了第二次', (await view(one)).exportOff === true);
    check('提示正在取', await one.page.evaluate(() => document.body.innerText.includes('正在取全部地址, 到了就下载')));
    await emit(one, 'names');                                        // 整页重画一遍, 原来那个按钮没了
    await kit.wait(700);
    const lines = fs.readFileSync(await (await coming).path(), 'utf8').split('\n').filter((line) => /0x[0-9a-fA-F]{40}/.test(line)).length, all = (await everyone()).length;
    check('下载的是全部地址, 不是前 100 名', lines === all, [lines, all]);
    check('下载完按钮又能按了', (await until(one, (seen) => !seen.exportOff)).exportOff === false);
    return one;
  },

  async '导出没取到: 写明'() {
    const one = await fresh({ test: isWhole, fail: true });
    await drawn(one);
    await button(one, '.map-tools button', '导出').click();
    let said = false;
    for (const end = Date.now() + 6000; !said && Date.now() < end; await kit.wait(60)) said = await one.page.evaluate(() => document.body.innerText.includes('没导出成'));
    check('提示没导出成', said);
    check('按钮又能按了', (await view(one)).exportOff === false);
    return one;
  },

  async '刚开、看板还在算: 一点点补上'() {
    const cut = unfinished([3, 4], 9);
    const one = await fresh({ test: () => true, url: withoutSince, change: (reply) => { reply.rows.length = 9; return cut(reply); } });
    const wait = await until(one, (seen) => /正在整理/.test(seen.top));
    check('写明还有几个市场在整理', /还有 2 个市场的数据看板正在整理, 好了自动补上/.test(wait.top), wait.top);
    await kit.wait(1500);
    one.rules.length = 0;
    const after = await until(one, (seen) => !seen.top);
    check('好了自己换上', !after.top && after.rows === 50 && has(after.kpi, count((await everyone()).length)), after);
    return one;
  },

  async '开着时看板还在算: 先画着上一份'() {
    const one = await fresh(), before = await drawn(one);
    await kit.settle(one);
    one.rules.push({ test: () => true, url: withoutSince, change: unfinished([0, 1], 7) });
    await settledNow(one);
    const wait = await until(one, (seen) => seen.top);
    check('写明下面先是几点的数', /刚收盘的几轮看板正在整理\(还有 2 个市场\), 好了自动换上; 下面先是 \d\d:\d\d 的数/.test(wait.top), wait.top);
    check('数字还是上一份齐的', wait.kpi === before.kpi && wait.first === before.first, [wait.kpi, before.kpi]);
    await screenshot(one, 'behind');
    one.rules.length = 0;
    const after = await until(one, (seen) => !seen.top);
    check('算完了自己换上', !after.top && after.rows === 50 && after.kpi === before.kpi, after);
    return one;
  },

  async '一直算不完: 等十来秒就先用没齐的'() {
    const one = await fresh();
    await drawn(one);
    await kit.settle(one);
    one.rules.push({ test: () => true, url: withoutSince, change: unfinished([0], 7) });
    await settledNow(one);
    const held = await until(one, (seen) => seen.top), later = await until(one, (seen) => / 7 /.test(seen.kpi), 20000);
    check('先画着上一份, 后来换成没齐的并写明', /下面先是/.test(held.top) && / 7 /.test(later.kpi) && /还有 1 个市场的数据看板正在整理/.test(later.top), [held.top, later.kpi, later.top]);
    return one;
  },

  async '来回切换、中途离开'() {
    const one = await fresh({ test: isWhole, delay: 900 });
    const before = await drawn(one);
    for (const text of ['近 7 天', '近 24H', '近 3 天', '近 24H']) { await button(one, '.rangebar button', text).click(); await kit.wait(150); }
    await kit.settle(one);
    await kit.wait(1200);
    const after = await until(one, (seen) => seen.rows === 50 && !seen.dim);
    check('最后停在近 24H, 数字对', after.kpi === before.kpi && after.first === before.first, [after.kpi, before.kpi]);
    await go(one, '/watch');
    await kit.wait(300);
    await go(one, '/all?span=24h');
    await kit.settle(one);
    check('离开再回来还对', (await view(one)).kpi === before.kpi);
    return one;
  }
};
// 这一组要放新的一批进去, 别的组都做完了再单独跑
const last = {
  async '正在打字时又结算了'() {
    const one = await fresh();
    await drawn(one);
    await kit.settle(one);
    await one.page.getByLabel(SEARCH).fill('0xa');
    await kit.settle(one);
    const typed = await view(one);
    kit.taken(one);
    check('又结算了一批', kit.tick([folder]) > 0);
    await kit.wait(11000);
    const during = await view(one);
    check('打着字的时候不动', during.typed === '0xa' && during.focus === SEARCH && during.settled === typed.settled, during);
    await one.page.evaluate(() => document.activeElement.blur());
    const after = await until(one, (seen) => seen.settled !== typed.settled, 15000);
    await kit.settle(one);
    check('焦点离开就换上新的, 搜的还在', after.settled !== typed.settled && (await view(one)).typed === '0xa', [after.settled, typed.settled]);
    const moved = kit.taken(one);
    check('只下载了变了的', moved.size < 200000 && moved.list.some((item) => /since=[0-9a-f]+\.\d+/.test(item.url)), moved.list);
    return one;
  }
};

kit.run(async () => {
  fs.mkdirSync(shots, { recursive: true });
  browser = await kit.launch();
  const errors = [];
  const play = async (name, work) => {
    try {
      const one = await work();
      errors.push(...one.errors.filter((text) => !/ERR_FAILED|fetch|连不上|没连上/i.test(text)).map((text) => name + ': ' + text));      // 我们自己断掉的不算
      await one.context.close();
    } catch (error) { check(name + ': 没跑完', false, String(error.message || error).split('\n')[0]); }
  };
  const some = Object.entries(groups).filter(([name]) => kit.wanted(flags.only, name));
  for (let at = 0; at < some.length; at += 3) {                      // 三组三组一起跑
    await kit.steady(30);
    await Promise.all(some.slice(at, at + 3).map(([name, work]) => play(name, work)));
  }
  for (const [name, work] of Object.entries(last).filter(([name]) => kit.wanted(flags.only, name))) { await kit.steady(30); await play(name, work); }
  check('页面没有报错', !errors.length, errors.slice(0, 4));
  await browser.close();
  finish();
});
