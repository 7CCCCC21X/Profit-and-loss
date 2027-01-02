"""浏览器检查用的数据: 编造 29 个市场、一万六千多个地址最近 8 天的成交, 写成看板的缓存。不联网, 没有一个真地址。

  lab.py make <predict 程序> <目录> [扣住最近多少分钟]
        生成 <目录>/predict_rank.sqlite3。最近这段时间的、还有往后 6 个小时的轮次先放在旁边的 later.sqlite3 里,
        由 tick 放进去, 当作刚结算的。表是让程序自己建的, 所以换了版本也对得上。
        观察列表、备注名也各编几个(watchlist.json、remarks.json)
  lab.py tick <目录>...
        放下一批(同一个时刻收盘的, 而且确实已经收盘了), 打印放了几轮; 没有能放的就是 0
  lab.py series
        这 29 个市场, 逗号隔开(开看板时给 --series)

同一个时刻跑两遍, 数据是一样的(随机数的种子只和市场、开盘时间有关)。make 要 numpy。"""
import hashlib, json, math, multiprocessing, os, sqlite3, subprocess, sys, time, zlib

if sys.argv[1:2] == ["make"]:
    try:
        import numpy as np
    except ImportError:
        raise SystemExit("编数据要用 numpy。先装上: pip install numpy")

MARKETS = ("btc-updown-5m btc-updown-15m eth-updown-5m eth-updown-15m bnb-updown-5m bnb-updown-15m btc-updown-1h eth-updown-1h bnb-updown-1h "
           "btc-updown-1d eth-updown-1d bnb-updown-1d xau-updown-15m cl-updown-15m unitree-updown-15m skhynix-updown-15m zhipu-updown-15m "
           "nvda-updown-15m msft-updown-15m googl-updown-15m meta-updown-15m amzn-updown-15m avgo-updown-15m mu-updown-15m sndk-updown-15m "
           "tsm-updown-15m spcx-updown-15m qqq-updown-15m spy-updown-15m").split()
SPANS = {"5m": 300, "15m": 900, "1h": 3600, "1d": 86400}
# 一轮有几笔成交(按吃单的数); 没写的(美股这些)都是 9 笔
DEALS = {"btc-updown-5m": 420, "eth-updown-5m": 90, "bnb-updown-5m": 45, "btc-updown-15m": 150, "eth-updown-15m": 45, "bnb-updown-15m": 30,
         "btc-updown-1h": 150, "eth-updown-1h": 60, "bnb-updown-1h": 40, "btc-updown-1d": 420, "eth-updown-1d": 160, "bnb-updown-1d": 90}
PRICE = {"btc": 50000, "eth": 2000, "bnb": 600, "xau": 4000, "cl": 70}      # 大概的价钱, 没写的都是 300
PEOPLE = 16500
DAYS = 8                    # 往前编几天
BUSY = 60 * 3600            # 最近两天半人多, 更早的少(省时间、省地方)
AHEAD = 6 * 3600            # 往后备好几个小时的
LAG = 8                     # 收盘多少秒以后才算拉到
WATCHED = (0, 3, 12, 40, 90, 200, 700, 2500, 9000)       # 关注的是这几个人(号越小越常来), 备注名给前 5 个和另外 2 个
NAMED = WATCHED[:5] + (7, 150)
MICRO = 1_000_000
INSERT = "insert or replace into rounds values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"


def interval_of(series):
    return SPANS[series.rsplit("-", 1)[1]]


def offset_of(series):
    """日盘是 17:00(UTC)换的, 别的都从整点算。"""
    return 61200 if series.endswith("-1d") else 0


def crowd(index):
    """这个市场的人各有多爱玩: 把全站的人打乱一部分先后, 常来的那些几个市场都来。"""
    rng = np.random.default_rng(1000 + index)
    rank = np.arange(PEOPLE, dtype=float)
    rank = rank * np.exp(rng.normal(0, 1.3 if index < 12 else 3.4, PEOPLE))
    weight = 1.0 / (rank + 30.0) ** 1.12
    return np.cumsum(weight) / weight.sum()


def one_round(series, index, start, crowds, names, scale):
    """编一轮: 先编成交, 再按人归总成缓存里的那一行(21 项各是什么见 src/rounds.rs 的 FIELDS)。金额都是百万分之一 USDT 的整数。"""
    rng = np.random.default_rng([7, index, start])
    interval = interval_of(series)
    count = max(3, int(DEALS.get(series, 9) * scale * math.exp(rng.normal(0, 0.25))))
    takers = np.searchsorted(crowds, rng.random(count))
    makers = np.searchsorted(crowds, rng.random(count) ** 1.6)            # 挂单的更集中在少数人
    draw = rng.random()
    tie = draw < 0.02 or (start // interval) % 211 < 2                    # 平局: 零星的, 还有连着两轮的
    win = 2 if tie else int(rng.random() < 0.5)
    side = rng.integers(0, 2, count)
    when = np.where(rng.random(count) < 0.12, rng.uniform(-240, 0, count), rng.uniform(0, interval, count)).astype(np.int64)     # 一成多在开盘前
    lean = np.clip(when / interval, 0, 1) * (0.0 if tie else 0.38)        # 越到后面, 赢的那边越贵
    price = np.clip(0.5 + np.where(side == win, 1, -1) * lean * rng.random(count) + rng.normal(0, 0.05, count), 0.03, 0.97)
    price = np.round(price * 100).astype(np.int64) * 10_000
    shares = np.round(np.exp(rng.normal(3.2, 1.1, count)) * 100).astype(np.int64) * 10_000
    usd = shares * price // MICRO
    mint = rng.random(count) < 0.72                                       # 对手买的是另一个方向; 不然就是卖同一个方向
    other = shares - usd
    fee = np.minimum(usd, other) // 50
    rebate = fee // 5
    people, seat = np.unique(np.concatenate([takers, makers]), return_inverse=True)
    zero = np.zeros(count, dtype=np.int64)

    def total(taker, maker):
        return np.bincount(seat, weights=np.concatenate([taker, maker]).astype(float), minlength=len(people)).astype(np.int64)

    a, b = side == 0, side == 1
    buy_a = total(np.where(a, usd, zero), np.where(mint & b, other, zero))
    buy_shares_a = total(np.where(a, shares, zero), np.where(mint & b, shares, zero))
    buy_b = total(np.where(b, usd, zero), np.where(mint & a, other, zero))
    buy_shares_b = total(np.where(b, shares, zero), np.where(mint & a, shares, zero))
    sell_a = total(zero, np.where(~mint & a, usd, zero))
    sell_shares_a = total(zero, np.where(~mint & a, shares, zero))
    sell_b = total(zero, np.where(~mint & b, usd, zero))
    sell_shares_b = total(zero, np.where(~mint & b, shares, zero))
    maker_volume, fees, rebates = total(zero, np.where(mint, other, usd)), total(fee, zero), total(zero, rebate)
    fills = total(np.ones(count), np.ones(count))
    worth_a, worth_b = (MICRO // 2, MICRO // 2) if tie else ((MICRO, 0) if win == 0 else (0, MICRO))
    worth = (buy_shares_a - sell_shares_a) * worth_a // MICRO + (buy_shares_b - sell_shares_b) * worth_b // MICRO
    pnl = worth + sell_a + sell_b - buy_a - buy_b - fees + rebates
    both = np.concatenate([when, when])
    first, last = np.full(len(people), 1 << 40), np.full(len(people), -(1 << 40))
    np.minimum.at(first, seat, both)
    np.maximum.at(last, seat, both)
    # 买入额按时段分: 开盘前、这一轮的五等分
    phase = np.where(when < 0, 0, np.minimum(5, when * 5 // interval + 1))
    phase, spent = np.concatenate([phase, phase]), np.concatenate([usd, np.where(mint, other, zero)])
    parts = [np.bincount(seat, weights=np.where(phase == at, spent, 0).astype(float), minlength=len(people)).astype(np.int64) for at in range(6)]
    table = np.stack([pnl, maker_volume, fees, rebates, fills, buy_a, buy_shares_a, sell_a, sell_shares_a, buy_b, buy_shares_b, sell_b, sell_shares_b,
                      first, last, *parts], axis=1)
    # 这一轮的走势: 开盘前一格、盘中十格, 各格的均价和成交额
    bucket = np.where(when < 0, 0, np.minimum(10, when * 10 // interval + 1))
    up_price = np.where(a, price, MICRO - price)
    path, flow = [], []
    for at in range(11):
        here = bucket == at
        sold = int(shares[here].sum())
        path.append(round(float((up_price[here] * shares[here]).sum() / sold / MICRO), 4) if sold else None)
        flow.append(int(usd[here].sum()))
    base = PRICE.get(series.split("-")[0], 300) * (1 + 0.02 * math.sin(start / 30000 + index))
    move = 0.0 if tie else base * 0.0006 * (abs(rng.normal()) + 0.02) * (1 if win == 0 else -1)
    best, worst = int(np.argmax(pnl)), int(np.argmin(pnl))
    meta = {"outcomes": ["Up", "Down"], "win": win, "startPrice": round(base, 2), "endPrice": round(base + move, 2), "volume": int(usd.sum()), "fees": int(fees.sum()),
            "buy": [int(buy_a.sum()), int(buy_b.sum())], "shares": [int(buy_shares_a.sum()), int(buy_shares_b.sum())], "path": path, "flow": flow,
            "best": [names[people[best]], int(pnl[best])], "worst": [names[people[worst]], int(pnl[worst])]}
    stats = json.dumps(dict(zip([names[at] for at in people], table.tolist())), separators=(",", ":"))
    return (series, start, 3, "settled", 100_000_000 + index * 1_000_000 + start // 300 % 1_000_000, ["Up", "Down", "平局"][win], count, len(people),
            start + interval + 20, zlib.compress(stats.encode(), 6), json.dumps(meta, separators=(",", ":"), ensure_ascii=False))


def wallet(number):
    return "0x" + hashlib.sha256(b"made-up lab wallet %d" % number).hexdigest()[:40]


NAMES = None


def work(job):
    """一个进程做一段: 一个市场的几十到几百轮。"""
    global NAMES
    index, starts, now = job
    if NAMES is None:
        NAMES = [wallet(number) for number in range(PEOPLE)]
    crowds = crowd(index)
    return [one_round(MARKETS[index], index, start, crowds, NAMES, 0.12 if now - start > BUSY else 1.0) for start in starts]


def make(program, folder, hold):
    began, now = time.time(), int(time.time())
    os.makedirs(folder)
    path = os.path.join(folder, "predict_rank.sqlite3")
    # 表让程序自己建: 空着启动一次就停。环境变量一概不带, 免得把真的 API Key、Telegram 设置带进来
    env = {name: os.environ[name] for name in ("PATH", "HOME", "LANG") if name in os.environ}
    child = subprocess.Popen([os.path.abspath(program), "web", "--offline", "--no-api-check", "--port", "0", "--series", MARKETS[0], "--cache-dir", os.path.abspath(folder)],
                             cwd=folder, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(200):
            time.sleep(0.05)
            if os.path.exists(path) and ready(path):
                break
        else:
            raise SystemExit("看板没把缓存的表建出来")
    finally:
        child.terminate()
        child.wait()
    with open(os.path.join(folder, "watchlist.json"), "w", encoding="utf-8") as file:
        json.dump({"items": [{"address": wallet(number), "label": "", "note": f"编造的第 {number} 号", "addedAt": now - 86400} for number in WATCHED]}, file, ensure_ascii=False)
    with open(os.path.join(folder, "remarks.json"), "w", encoding="utf-8") as file:
        json.dump({"names": {wallet(number): f"编的 {number} 号" for number in NAMED}}, file, ensure_ascii=False)
    db = sqlite3.connect(path)
    db.executemany("insert or replace into series_info values (?, ?, ?, 2000, ?)", [(name, interval_of(name), offset_of(name), now) for name in MARKETS])
    jobs = []
    for index, name in enumerate(MARKETS):
        interval, offset = interval_of(name), offset_of(name)
        starts = list(range((now - DAYS * 86400 - offset) // interval * interval + offset, now + AHEAD, interval))
        size = {300: 110, 900: 260, 3600: 400, 86400: 50}[interval]
        jobs += [(index, starts[at:at + size], now) for at in range(0, len(starts), size)]
    later = sqlite3.connect(os.path.join(folder, "later.sqlite3"))
    later.execute(db.execute("select sql from sqlite_master where name = 'rounds'").fetchone()[0])
    put = kept = 0
    with multiprocessing.Pool() as pool:
        for rows in pool.imap_unordered(work, jobs):
            closed = [row for row in rows if row[1] + interval_of(row[0]) + LAG <= now - hold * 60]
            db.executemany(INSERT, closed)
            later.executemany(INSERT, rows[len(closed):])
            put, kept = put + len(closed), kept + len(rows) - len(closed)
    db.commit()
    later.commit()
    rounds, lines = db.execute("select count(*), sum(accounts) from rounds where start >= ?", (now - 86400,)).fetchone()
    db.execute("pragma wal_checkpoint(truncate)")
    db.close()
    later.close()
    print(f"编了 {put} 轮, 另外 {kept} 轮等着放; 近 24 小时 {rounds} 轮、{lines} 行; {os.path.getsize(path) / 1e6:.0f} MB, 用了 {time.time() - began:.0f} 秒")


def ready(path):
    """程序把要用的两张表都建好了没有。"""
    db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        return db.execute("select count(*) from sqlite_master where name in ('rounds', 'series_info')").fetchone()[0] == 2
    except sqlite3.Error:
        return False
    finally:
        db.close()


def tick(folders):
    later = sqlite3.connect("file:" + os.path.join(folders[0], "later.sqlite3") + "?mode=ro", uri=True)
    targets = [sqlite3.connect(os.path.join(folder, "predict_rank.sqlite3"), timeout=30) for folder in folders]
    have = set(targets[0].execute("select series, start from rounds where start > ?", (time.time() - 3 * 86400,)))
    waiting = sorted((start + interval_of(series), series, start) for series, start in later.execute("select series, start from rounds") if (series, start) not in have)
    if not waiting or waiting[0][0] + LAG > time.time():
        return 0
    rows = [later.execute("select * from rounds where series = ? and start = ?", (series, start)).fetchone() for end, series, start in waiting if end == waiting[0][0]]
    for target in targets:
        target.executemany(INSERT, rows)
        target.commit()
    return len(rows)


if __name__ == "__main__":
    what, rest = (sys.argv[1:2] or [""])[0], sys.argv[2:]
    if what == "make" and len(rest) in (2, 3):
        make(rest[0], rest[1], int(rest[2]) if len(rest) == 3 else 0)
    elif what == "tick" and rest:
        print(tick(rest))
    elif what == "series":
        print(",".join(MARKETS))
    else:
        raise SystemExit(__doc__)
