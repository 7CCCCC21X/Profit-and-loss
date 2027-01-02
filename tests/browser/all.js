// "全部市场"页: 同一份数据上, 旧版和新版做一样的操作, 每一步都把整页的字(或者导出的 CSV)拿来比。
// 用法: node all.js <pc|phone> <旧版端口> <新版端口> [--only=正则]
'use strict';
const fs = require('fs'), kit = require('./kit.js');
const { flags, rest: [kind, oldPort, newPort] } = kit.args(), phone = kind === 'phone';
const { check, finish } = kit.checker('全部市场(' + kind + ')');

// ---------- 动作: 都是 (one) => 在这一个页面上做什么 ----------
const click = (selector, text) => (one) => one.page.locator(selector, text ? { hasText: text } : {}).first().click();
const bar = (text) => click('.all-board-bar .seg button', text);             // 榜单上面的按钮: 怎么排、看哪些地址
const filter = (text) => click('.all-filters .seg button', text);            // 周期、大类
const range = (text) => click('.rangebar button', text);                     // 统计范围
const head = (key) => click(`.all-board [data-keep="sort-${key}"], .all-board th[data-key="${key}"]`);
const pager = (key) => click(`.all-board [data-pager="${key}"]`);
const least = (value) => (one) => one.page.getByLabel('成交额至少多少才排进来').selectOption(String(value));
const only = (index) => (one) => one.page.getByLabel('只看玩过某个市场的地址').selectOption({ index });
const search = (text) => async (one) => { await one.page.getByLabel('在榜单里搜地址、备注名、昵称').fill(text); await kit.wait(260); };
const jump = (page) => async (one) => { await one.page.locator('.all-board [data-pager="jump"]').fill(String(page)); await one.page.keyboard.press('Enter'); };
const perPage = (size) => (one) => one.page.locator('.all-board [data-pager="size"]').selectOption(String(size));
const resetFilters = click('.all-filters > button', '重置范围');
// 轮数范围的小框: 没开着就先点开
const rounds = (selector, text) => async (one) => {
  if (!await one.page.locator('.rounds-pop').count()) await click('.all-board-bar .rounds-anchor button')(one);
  await click(selector, text)(one);
  await kit.wait(200);
};
const someone = async (one) => { await one.page.locator('.finder input').first().fill(one.someone); await click('.finder button')(one); };
const both = (...list) => async (one) => { for (const work of list) await work(one); };

// ---------- 看什么 ----------
const popup = async (one) => [await one.page.locator('.rounds-foot .rounds-count').innerText()];
const csv = async (one) => {
  const button = one.page.locator('.card', { has: one.page.locator('.all-board') }).locator('.map-tools button', { hasText: '导出' });
  const [file] = await Promise.all([one.page.waitForEvent('download', { timeout: 30000 }), button.click()]);
  await kit.settle(one);
  const lines = fs.readFileSync(await file.path(), 'utf8').split('\n').filter((line) => !line.includes('导出时间'));
  return [file.suggestedFilename()].concat(lines);
};

// 每一步: [名字, 动作, 看什么(不写就是整页的字)]; 手机上没有的列不点
const steps = [
  ['打开', null],
  ['按成交额', bar('按成交额')],
  ['按 ROI', bar('按 ROI')],
  ['ROI 不设门槛', least(0)],
  ['门槛 1 万', least(10000)],
  ['回到按总盈亏(手动选的门槛留着)', bar('按总盈亏')],
  ['门槛不限', least(0)],
  phone ? ['总盈亏倒过来', head('pnl')] : ['ROI 从低到高', head('roi')],
  phone ? ['总盈亏再倒回来', head('pnl')] : ['ROI 倒过来', head('roi')],
  !phone && ['成交额', head('volume')],
  !phone && ['成交额倒过来', head('volume')],
  ['按总盈亏', bar('按总盈亏')],
  ['5m', filter('5m')],
  ['5m 第 2 页', pager('next')],
  ['15m', filter('15m')],
  ['15m 加密', filter('加密')],
  ['15m 黄金原油', filter('黄金')],
  ['日盘 黄金原油(没有市场)', filter('日盘')],
  ['卡片里的重置范围', click('.empty button', '重置范围')],
  ['美股', filter('美股')],
  ['重置', resetFilters],
  ['第 2 页', pager('next')],
  ['第 3 页', pager('next')],
  ['第 12 页', jump(12)],
  ['第 40 页', jump(40)],
  ['每页 200', perPage(200)],
  ['每页 50', perPage(50)],
  ['搜 0xab', search('0xab')],
  ['搜不到', search('zzzz')],
  ['清掉搜索', search('')],
  ['玩了 2 个市场以上', bar('玩了 2 个市场以上')],
  ['观察列表', bar('观察列表')],
  ['已备注', bar('已备注')],
  ['全部地址', bar('全部地址')],
  ['只看第 3 个市场', only(3)],
  ['所有市场', only(0)],
  ['轮数至少 50', rounds('.rounds-pop .rounds-pill', '≥50')],
  ['小框里写着几个', null, popup],
  ['最多 100 轮', rounds('.rounds-pop .rounds-pill', '≤100')],
  ['小框里又写着几个', null, popup],
  ['导出(轮数范围)', null, csv],
  ['轮数不限', rounds('.rounds-foot button', '重置')],
  ['收起小框', (one) => one.page.keyboard.press('Escape')],
  !phone && ['按胜率', head('rate')],
  !phone && ['按市场数', head('markets')],
  !phone && ['按轮数', head('rounds')],
  !phone && ['按最后交易', head('last')],
  ['导出(缺省的排法)', bar('按总盈亏'), csv],
  ['导出(搜索 + 门槛)', both(least(1000), search('0x1')), csv],
  ['清掉条件', both(search(''), least(0))],
  ['看一个地址', someone],
  ['这个地址 15m', filter('15m')],
  ['这个地址 亚洲', filter('亚洲')],
  ['这个地址 重置', resetFilters],
  ['收起这个地址', click('a', '收起')],
  ['近 7 天', range('近 7 天')],
  ['近 7 天按成交额', bar('按成交额')],
  ['昨天', range('昨天')],
  ['近 3 天', range('近 3 天')],
  ['今天', range('今天')],
  ['近 24H', range('近 24H')]
].filter(Boolean);

kit.run(async () => {
  await kit.steady(50);
  const browser = await kit.launch(), pair = [await kit.open(browser, oldPort, kind), await kit.open(browser, newPort, kind)], sums = [0, 0];
  await Promise.all(pair.map((one) => one.page.goto(one.base + '/#/all?span=24h')));
  await Promise.all(pair.map((one) => kit.settle(one, 60000)));
  const everyone = (await kit.json(oldPort, '/api/overall?hours=24')).rows;
  for (const one of pair) one.someone = everyone[1234][0];
  for (const [name, work, look] of steps.filter(([name]) => name === '打开' || kit.wanted(flags.only, name))) {
    let problem, lines = 0;
    try {
      if (work) await Promise.all(pair.map(async (one) => { await work(one); await kit.wait(40); await kit.settle(one); }));
      const [old, now] = await Promise.all(pair.map(look || kit.read));
      lines = now.length;
      problem = kit.differ(old, now);
    } catch (error) { problem = '没做成: ' + String(error.message || error).split('\n').slice(0, 3).join(' / '); }
    const moved = pair.map(kit.taken);
    moved.forEach((item, index) => { sums[index] += item.size; });
    check(`${name}  ${lines} 行  下载: 旧 ${moved[0].count} 次 ${kit.size(moved[0].size)}, 新 ${moved[1].count} 次 ${kit.size(moved[1].size)}`, !problem, problem);
  }
  check('新版页面没有报错', !pair[1].errors.length, pair[1].errors.slice(0, 3));
  await browser.close();
  finish(`一共下载 旧 ${kit.size(sums[0])}, 新 ${kit.size(sums[1])}`);
});
