// "全部市场"页开着不动, 一批一批地结算: 旧版、新版(电脑和手机)都应当自己换上, 整页的字一样;
// 新版每次只该下载变了的那一点, 又去下载整份就算没过。
// 用法: node settling.js <旧版端口> <新版端口> <几批> <旧版、新版的缓存目录>
'use strict';
const kit = require('./kit.js');
const { rest: [oldPort, newPort, batches, ...folders] } = kit.args();
const { check, finish } = kit.checker('开着等结算');
const LIGHT = 0.15;                // 下载量超过整份的这么多, 就不算"只取变了的"

const click = (selector, text) => ({ page }) => page.locator(selector, text ? { hasText: text } : {}).first().click();
const bar = (text) => click('.all-board-bar .seg button', text), filter = (text) => click('.all-filters .seg button', text);
const reset = click('.all-filters > button', '重置范围'), next = click('.all-board [data-pager="next"]');
const jump = (to) => async ({ page }) => { await page.locator('.all-board [data-pager="jump"]').fill(String(to)); await page.keyboard.press('Enter'); };
// 第几批之前先做什么(两边一样): 换着排法、页、范围, 手机上还有要用整份的
const before = {
  pc: [null, null, bar('按成交额'), next, filter('15m'), filter('加密'), reset, jump(5)],
  phone: [null, null, bar('按成交额'), next, filter('15m'), bar('玩了 2 个市场以上'), bar('全部地址'), reset]
};
const kinds = ['pc', 'phone'];

kit.run(async () => {
  await kit.steady(20);
  const browser = await kit.launch(), pairs = {};
  for (const kind of kinds) pairs[kind] = [await kit.open(browser, oldPort, kind), await kit.open(browser, newPort, kind)];
  const every = Object.values(pairs).flat();
  await Promise.all(every.map((one) => one.page.goto(one.base + '/#/all?span=24h')));
  await Promise.all(every.map((one) => kit.settle(one, 60000)));
  // 整份压缩以后有多大: 新版的下载量和它比
  const whole = (await fetch(`http://127.0.0.1:${newPort}/api/overall?hours=24`, { headers: { 'accept-encoding': 'gzip' } })).headers.get('content-length');
  const limit = LIGHT * whole;
  for (const kind of kinds) {
    // 打开: 头一份只该是前几名; 电脑上随后在后台取整份, 手机上用到才取
    const [old, now] = pairs[kind].map(kit.taken), first = now.list.length ? now.list[0].size : 0;
    check(`${kind} 打开: 旧 ${kit.size(old.size)}, 新 ${kit.size(now.size)}(头一份 ${kit.size(first)})`, first > 0 && first < limit && (kind === 'pc' || now.size < limit), { 整份: whole, 下载: now.list });
  }
  for (let at = 0; at < +batches; at++) {
    await kit.steady(20);
    for (const kind of kinds) if (before[kind][at]) await Promise.all(pairs[kind].map(before[kind][at]));
    await Promise.all(every.map((one) => kit.settle(one)));
    every.forEach(kit.taken);
    const put = kit.tick(folders), began = Date.now();
    check(`第 ${at + 1} 批: 放了 ${put} 轮`, put > 0);
    if (!put) break;
    // 看板过几秒才看见新的一批, 页面再来取: 等四个页面都取过、都静下来
    await Promise.all(every.map(async (one, index) => {
      while (!one.net.list.length) { if (Date.now() - began > 25000) throw new Error(`第 ${at + 1} 批以后, 第 ${index + 1} 个页面一直没来取`); await kit.wait(150); }
      await kit.wait(700);
      await kit.settle(one);
    }));
    for (const kind of kinds) {
      const [old, now] = await Promise.all(pairs[kind].map(kit.read)), moved = pairs[kind].map(kit.taken), problem = kit.differ(old, now);
      check(`第 ${at + 1} 批 ${kind}: 和旧版一样`, !problem, problem);
      check(`第 ${at + 1} 批 ${kind}: 下载 旧 ${kit.size(moved[0].size)}, 新 ${kit.size(moved[1].size)}`, moved[1].size < limit, moved[1].list);
    }
  }
  const errors = kinds.flatMap((kind) => pairs[kind][1].errors);
  check('新版页面没有报错', !errors.length, errors.slice(0, 3));
  await browser.close();
  finish(`整份是 ${kit.size(+whole)}`);
});
