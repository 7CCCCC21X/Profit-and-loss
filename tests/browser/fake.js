// 假的 Predict 接口: 只开在本机, 轮次、地址、成交、盘口全是编的。
// "实时监控"和"对手方"要有接口才有内容, 看板用 --base-url 指到这里就行, 不碰真接口、不用 Key。
// 同一轮永远编出同样的成交(从市场和开始时间算出来), 所以问几次、谁来问都一样; 正在进行的那一轮只给已经"发生"了的。
'use strict';
const http = require('http');

const SPAN = { '5m': 300, '15m': 900, '30m': 1800, '1h': 3600, '4h': 14400, '1d': 86400 };
const SETTLE = 6;                  // 收盘后几秒出结果
const PRE = 900;                   // 最早在开盘前几秒就有人成交
const fake = module.exports = {};

// 种子(一段字)-> 一直能往下要的随机数(0 到 1)
const dice = (text) => {
  let hash = 2166136261;
  for (const letter of text) hash = Math.imul(hash ^ letter.charCodeAt(0), 16777619);
  return () => {
    hash = (hash + 0x6d2b79f5) | 0;
    let value = Math.imul(hash ^ (hash >>> 15), 1 | hash);
    value = (value + Math.imul(value ^ (value >>> 7), 61 | value)) ^ value;
    return ((value ^ (value >>> 14)) >>> 0) / 4294967296;
  };
};
const person = (name) => { const roll = dice('谁 ' + name); return '0x' + Array.from({ length: 40 }, () => Math.floor(roll() * 16).toString(16)).join(''); };
const many = (name, count) => Array.from({ length: count }, (_, at) => person(name + at));
const pick = (roll, list) => list[Math.floor(roll() * list.length)];
const cents = (value) => Math.round(value * 100) / 100;
// 钱、份数、价格在接口里都是 18 位小数的整数
const wei = (value) => (BigInt(Math.round(value * 1e6)) * 10n ** 12n).toString();

// 主角: 它和各种对手的往来都有, 对手方页拿它看
const people = fake.people = {
  hero: person('主角'),
  makers: many('做市', 6),         // 几乎每一轮都在挂单
  fish: many('总输给主角', 7),
  sharks: many('总赢主角', 7),
  mirrors: many('来回对做', 6),
  crowd: many('路人', 260)
};
const names = new Map([[people.hero, '编的主角'], [people.makers[0], '编的做市'], [people.sharks[0], '编的对手']]);

const split = (slug) => {
  const found = /^(.+-updown-(\w+))-(\d+)$/.exec(slug);
  return found && SPAN[found[2]] ? { series: found[1], interval: SPAN[found[2]], start: +found[3] } : null;
};
const marketId = (series, start) => start / 60 * 1000 + [...series].reduce((sum, letter) => (sum * 31 + letter.charCodeAt(0)) % 997, 7);
const marketOf = new Map();        // 市场编号 -> 哪一轮(问盘口用)

const rounds = new Map();
// 一整轮: 谁赢、每一刻的价格、全部成交(按时间)
const roundOf = ({ series, interval, start }) => {
  const key = series + start;
  if (rounds.has(key)) return rounds.get(key);
  const roll = dice(key), luck = roll(), win = luck < 0.02 ? 2 : luck < 0.51 ? 0 : 1, wave = roll() * 6, goal = win === 0 ? 0.96 : win === 1 ? 0.04 : 0.5;
  const priceAt = (second) => {
    const part = Math.max(0, Math.min(1, second / interval));
    return cents(Math.max(0.02, Math.min(0.98, 0.5 + (goal - 0.5) * part ** 1.4 + 0.07 * Math.sin(wave + part * 17) * (1 - part))));
  };
  const events = [], held = new Map();
  // 一笔成交: taker 在第 second 秒主动买(或者卖)side 这边; makers 是 [地址, 份数] 的单子
  const trade = (second, taker, side, makers, selling) => {
    const price = side === 0 ? priceAt(second) : cents(1 - priceAt(second)), amount = makers.reduce((sum, [, size]) => sum + size, 0);
    const own = (who) => { if (!held.has(who)) held.set(who, [0, 0]); return held.get(who); };
    own(taker)[side] += selling ? -amount : amount;
    // 主动买的, 一半是别人卖给它, 一半是别人同时买了另一边(平台当场铸一对); 手上没有的不能卖
    const legs = makers.map(([who, size]) => {
      const mine = own(who);
      if (selling) { mine[side] += size; return { who, size, side, price, buying: true }; }
      if (mine[side] >= size) { mine[side] -= size; return { who, size, side, price, buying: false }; }
      mine[1 - side] += size;
      return { who, size, side: 1 - side, price: cents(1 - price), buying: true };
    });
    const fee = 0.02 * Math.min(price, 1 - price) * amount;
    events.push({ second, taker: { who: taker, size: amount, side, price, buying: !selling, fee: selling ? fee : fee / price }, legs });
  };
  const moment = () => Math.round((roll() < 0.12 ? -PRE * roll() ** 2 : interval * roll()) * 1000) / 1000, size = () => Math.ceil(4 + 90 * roll() ** 3);
  const sure = win === 2 ? 0 : win;
  for (let count = 70 + Math.floor(roll() * 50); count > 0; count--) {
    const makers = Array.from({ length: 1 + Math.floor(roll() * 2.4) }, () => [roll() < 0.75 ? pick(roll, people.makers) : pick(roll, people.crowd), size()]);
    trade(moment(), pick(roll, people.crowd), roll() < 0.5 ? 0 : 1, makers);
  }
  if (roll() < 0.8) {
    const { hero } = people;
    for (const maker of people.makers) if (roll() < 0.85) trade(moment(), hero, roll() < 0.5 ? 0 : 1, [[maker, size()]]);
    for (const who of people.fish) if (roll() < 0.3) trade(moment(), hero, roll() < 0.93 ? sure : 1 - sure, [[who, 10 + size()]]);
    for (const who of people.sharks) if (roll() < 0.28) trade(moment(), who, roll() < 0.92 ? sure : 1 - sure, [[hero, 8 + size()]]);
    for (const who of people.mirrors) {
      if (roll() >= 0.3) continue;
      const second = interval * roll() * 0.9, amount = 120 + size();        // 买一笔, 马上照原价卖回去
      trade(second, hero, 0, [[who, amount]]);
      trade(second + 0.4, hero, 0, [[who, amount]], true);
    }
  }
  events.sort((a, b) => a.second - b.second);
  const whole = { series, interval, start, win, priceAt, events, id: marketId(series, start) };
  rounds.set(key, whole);
  marketOf.set(String(whole.id), whole);
  return whole;
};

const market = (round, now) => {
  const over = now >= round.start + round.interval + SETTLE, state = (side) => !over ? null : round.win === 2 || round.win === side ? 'WON' : 'LOST';
  return {
    id: round.id, title: `${round.series} ${round.start}`, status: over ? 'RESOLVED' : 'REGISTERED', tradingStatus: 'OPEN', decimalPrecision: 2, feeRateBps: 200,
    categorySlug: `${round.series}-${round.start}`, seriesSlug: round.series,
    outcomes: [{ name: 'Up', indexSet: 1, status: state(0) }, { name: 'Down', indexSet: 2, status: state(1) }],
    variantData: { startPrice: 88000 + round.start % 977, endPrice: over ? 88000 + round.start % 977 + (round.win === 2 ? 0 : round.win ? -35.5 : 41.25) : null }
  };
};
const category = (round, now) => ({
  id: round.id, slug: `${round.series}-${round.start}`, status: 'OPEN', protocol: 'LEGACY', startsAt: new Date(round.start * 1000).toISOString(),
  endsAt: new Date((round.start + round.interval) * 1000).toISOString(), tags: [{ makerRebateBps: 2000 }], markets: [market(round, now)]
});
const leg = (one, hash) => ({
  quoteType: one.buying ? 'Bid' : 'Ask', amount: wei(one.size), price: wei(one.price), signer: one.who, hash,
  outcome: { name: one.side ? 'Down' : 'Up', indexSet: one.side + 1, status: null }, fee: { amount: wei(one.fee || 0), type: one.buying ? 'SHARES' : 'COLLATERAL' }
});
const match = (round, event, at, shown) => {
  const id = `${round.id}-${at}`, taker = leg(event.taker, '0xtaker' + id);
  return {
    market: shown, amountFilled: taker.amount, priceExecuted: taker.price, taker, makers: event.legs.map((one, index) => leg(one, `0xmaker${id}-${index}`)),
    transactionHash: '0xtx' + id, settlementId: id, executedAt: new Date((round.start + event.second) * 1000).toISOString()
  };
};

// 开一个假接口。hours: 有多少小时的历史(再早的轮次当作没有)。返回 { port, asked 各类请求问了几次, stop }
fake.start = (port, hours) => {
  const birth = Math.floor(Date.now() / 1000) - (hours || 30) * 3600, asked = {};
  const answer = (url) => {
    const now = Date.now() / 1000, path = url.pathname.replace(/^\/v1/, ''), ask = (name) => url.searchParams.get(name), first = +ask('first') || 20;
    const known = (slug) => { const found = split(slug); return found && found.start >= birth && found.start < now + 2 * 86400 ? roundOf(found) : null; };
    let found;
    if ((found = /^\/series\/([^/]+)$/.exec(path))) {
      const interval = SPAN[found[1].split('-').pop()];
      return interval ? { slug: found[1], intervalSeconds: interval } : null;
    }
    if ((found = /^\/series\/([^/]+)\/rounds$/.exec(path))) {
      const interval = SPAN[found[1].split('-').pop()], current = Math.floor(now / interval) * interval, back = ask('status') === 'ENDED' ? 1 : 0;
      return Array.from({ length: Math.min(first, 20) }, (_, at) => category(roundOf({ series: found[1], interval, start: current - (at + back) * interval }), now));
    }
    if ((found = /^\/categories\/([^/]+)$/.exec(path))) { const round = known(found[1]); return round && category(round, now); }
    if ((found = /^\/markets\/(\d+)\/orderbook$/.exec(path))) {
      const round = marketOf.get(found[1]);
      if (!round) return null;
      const center = round.priceAt(now - round.start), roll = dice(`盘口 ${round.id} ${Math.floor(now)}`);
      const side = (step) => Array.from({ length: 30 }, (_, at) => [cents(center + step * (at + 1)), Math.round(20 + 900 * roll() ** 2)]).filter(([price]) => price > 0 && price < 1);
      return { marketId: round.id, updateTimestampMs: Date.now() - 200, bids: side(-0.01), asks: side(0.01) };
    }
    if ((found = /^\/account\/(0x\w+)$/.exec(path))) return { address: found[1], name: names.get(found[1].toLowerCase()) || null };
    if (path === '/orders/matches') {
      const who = (ask('signerAddress') || '').toLowerCase(), after = +ask('executedAfter') || 0, before = +ask('executedBefore') || Infinity, slug = ask('categoryId');
      const list = [], take = (round) => {
        if (!round) return;
        const shown = market(round, now);
        round.events.forEach((event, at) => {
          const ms = Math.round((round.start + event.second) * 1000);
          if (ms > now * 1000 || ms <= after || ms >= before || (who && event.taker.who !== who && !event.legs.some((one) => one.who === who))) return;
          list.push([ms, () => match(round, event, at, shown)]);
        });
      };
      if (slug) take(known(slug));
      // 只问一个地址的(查它第一次交易是什么时候): 从新到旧一轮一轮翻, 够了就停
      else for (let start = Math.floor(Math.min(now + 300, before / 1000) / 300) * 300; start >= Math.max(birth, after / 1000 - 300) && list.length < first; start -= 300) take(roundOf({ series: 'btc-updown-5m', interval: 300, start }));
      list.sort((a, b) => b[0] - a[0]);
      const from = +ask('after') || 0, page = list.slice(from, from + first);
      return { page: page.map(([, make]) => make()), cursor: from + first < list.length ? String(from + first) : null };
    }
    return null;
  };
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1'), kind = url.pathname.replace(/^\/v1/, '').replace(/0x\w+|\d{5,}|[a-z]+-updown-\w+/g, '*');
    asked[kind] = (asked[kind] || 0) + 1;
    let data;
    try { data = answer(url); } catch (error) { console.error('假接口出错了', url.href, error); response.statusCode = 500; response.end('{}'); return; }
    response.setHeader('content-type', 'application/json');
    if (!data) { response.statusCode = 404; response.end(JSON.stringify({ success: false, message: 'not found' })); return; }
    response.end(JSON.stringify(data.page ? { success: true, data: data.page, cursor: data.cursor } : { success: true, data, cursor: null }));
  });
  return new Promise((resolve, reject) => {
    server.on('error', reject);
    server.listen(port || 0, '127.0.0.1', () => resolve({ port: server.address().port, asked, stop: () => new Promise((done) => { server.closeAllConnections(); server.close(done); }) }));
  });
};

// 直接跑就一直开着: node fake.js [端口]
if (require.main === module) fake.start(+process.argv[2] || 0).then(({ port }) => console.log('http://127.0.0.1:' + port));
