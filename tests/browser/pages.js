// 别的页面: 同一份数据, 旧版、新版各打开一遍, 整页的字应当一样, 新版不能有报错。
// 有意改了哪一页的字, 这里就会列出来: 看一眼是不是只有想改的那几处。
// 用法: node pages.js <pc|phone> <旧版端口> <新版端口> [--only=正则]
'use strict';
const kit = require('./kit.js');
const { flags, rest: [kind, oldPort, newPort] } = kit.args(), phone = kind === 'phone';
const { check, finish } = kit.checker('别的页面(' + kind + ')');

// 数着在途的接口请求(一直开着的长连接不算)
const counting = (one) => {
  one.busy = 0;
  const counted = (request) => /\/api\//.test(request.url()) && !/stream|events/.test(request.url());
  one.page.on('request', (request) => { if (counted(request)) one.busy++; });
  for (const over of ['requestfinished', 'requestfailed']) one.page.on(over, (request) => { if (counted(request)) one.busy--; });
};
// 这几页各有各的写法, 用通用的办法等: 没有在途的请求, 页面不在加载, 字有一阵没变了
const quiet = async (one) => {
  const end = Date.now() + 20000;
  for (let last = '', same = 0; same < 4;) {
    if (Date.now() > end) throw new Error('一直没静下来');
    await kit.wait(150);
    const now = await one.page.evaluate(() => {
      const view = document.querySelector('#view');
      return view && !view.classList.contains('is-loading') ? view.innerText.length + '|' + view.querySelectorAll('*').length : '';
    }).catch(() => '');
    same = now && now === last && !one.busy ? same + 1 : 0;
    last = now;
  }
};

kit.run(async () => {
  await kit.steady(50);
  const browser = await kit.launch(), pair = [await kit.open(browser, oldPort, kind), await kit.open(browser, newPort, kind)];
  pair.forEach(counting);
  const top = (await kit.json(oldPort, '/api/recent?hours=24')).rows, address = top[6][0];
  const yesterday = new Date(Date.now() + 8 * 3600000 - 86400000).toISOString().slice(0, 10);
  const compare = async (name, work, look) => {
    if (!kit.wanted(flags.only, name)) return;
    let problem, lines = 0;
    try {
      await Promise.all(pair.map(async (one) => { await work(one); await quiet(one); }));
      const [old, now] = await Promise.all(pair.map(look || kit.read));
      lines = now.length;
      problem = kit.differ(old, now);
    } catch (error) { problem = '没做成: ' + String(error.message || error).split('\n').slice(0, 3).join(' / '); }
    check(`${name}  ${lines} 行`, !problem, problem);
  };
  const visit = (name, hash) => compare(name, (one) => one.page.goto(one.base + '/#' + hash));

  await visit('排行榜', '/board');
  await visit('排行榜 近 24H', '/board?span=24h');
  await visit('排行榜 近 7 天', '/board?days=7');
  await visit('排行榜 昨天', '/board?end=' + yesterday);
  await visit('地址页', '/address/' + address);
  await visit('地址页 近 24H', '/address/' + address + '?span=24h');
  await visit('地址页 近 7 天', '/address/' + address + '?days=7');
  await visit('观察列表', '/watch');
  await visit('观察列表 近 24H', '/watch?span=24h');
  await visit('轮次复盘', '/rounds');
  await visit('轮次复盘 昨天', '/rounds?end=' + yesterday);
  await visit('对手方', '/versus/' + address);
  await visit('策略', '/strategy');
  // 策略页的范围不在网址里, 要点按钮
  await compare('策略 近 24H', ({ page }) => page.locator('#view button', { hasText: '近 24H' }).first().click({ timeout: 4000 }));
  await visit('钱包研究', '/research');
  // 排行榜上点几下: 轮数范围的小框、搜索
  await visit('排行榜 点之前', '/board?span=24h');
  await compare('排行榜 轮数至少 50', async ({ page }) => {
    if (phone) { await page.locator('.filters-toggle').click({ timeout: 4000 }); await kit.wait(200); }
    await page.locator('.rounds-anchor button').first().click({ timeout: 4000 });
    await page.locator('.rounds-pop .rounds-pill', { hasText: '≥50' }).first().click({ timeout: 4000 });
    await kit.wait(600);
  });
  await compare('排行榜 小框里写着几个', async () => {}, async ({ page }) => [await page.locator('.rounds-foot .rounds-count').innerText({ timeout: 4000 })]);
  await compare('排行榜 收起小框', ({ page }) => page.keyboard.press('Escape'));
  await compare('排行榜 搜索', async ({ page }) => { await page.locator('#view input[type=search]').first().fill('0xa', { timeout: 4000 }); await kit.wait(500); });
  await compare('排行榜 清掉搜索', async ({ page }) => { await page.locator('#view input[type=search]').first().fill('', { timeout: 4000 }); await kit.wait(500); });

  check('新版页面没有报错', !pair[1].errors.length, pair[1].errors.slice(0, 3));
  await browser.close();
  finish();
});
