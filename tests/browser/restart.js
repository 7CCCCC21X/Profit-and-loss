// 页面开着, 看板换掉(重启 / 退回旧版 / 再换成新版): 每次换完又结算了一批, 页面都要自己跟上, 和重新打开的一样。
// 用法: node restart.js <新版程序> <旧版程序> <缓存目录>
'use strict';
const kit = require('./kit.js');
const { rest: [program, older, folder] } = kit.args();
const { check, finish } = kit.checker('重启和退回');
const settled = (one) => one.page.evaluate(() => (document.querySelector('#view').innerText.match(/已结算的\s*([\d,]+)/) || [])[1]);

kit.run(async () => {
  const port = await kit.freePort(), browser = await kit.launch();
  let board = await kit.board(program, folder, port);
  await kit.steady(20);
  const one = await kit.open(browser, port, 'pc');
  await one.page.goto(one.base + '/#/all?span=24h');
  await kit.settle(one, 60000);
  for (const [name, which] of [['重启', program], ['退回旧版', older], ['又换成新版', program]]) {
    await kit.steady(30);
    const before = await settled(one);
    await board.stop();
    board = await kit.board(which, folder, port);
    const put = kit.tick([folder]);
    kit.taken(one);
    for (const end = Date.now() + 40000; await settled(one) === before && Date.now() < end;) await kit.wait(200);
    await kit.wait(600);
    await kit.settle(one);
    const moved = kit.taken(one), after = await settled(one);
    // 对照: 另开一个干净的页面
    const other = await kit.open(browser, port, 'pc');
    await other.page.goto(other.base + '/#/all?span=24h');
    await kit.settle(other);
    await kit.wait(600);
    await kit.settle(other);
    const problem = kit.differ(await kit.read(other), await kit.read(one));
    check(`${name}, 又结算 ${put} 轮: 页面自己跟上了(下载 ${moved.list.map((item) => kit.size(item.size)).join(' + ')})`, put > 0 && after !== before, { 之前: before, 之后: after });
    check(`${name}: 和重新打开的一样`, !problem, problem);
    await other.context.close();
  }
  await browser.close();
  await board.stop();
  finish();
});
