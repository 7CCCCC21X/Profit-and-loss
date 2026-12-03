# -*- coding: utf-8 -*-
"""predict_rank.py 的单元测试。全部使用虚构的地址和数据, 不访问网络。

运行:  python3 -m unittest discover -s tests -v
"""

import contextlib
import csv
import datetime as dt
import io
import json
import os
import sqlite3
import sys
import tempfile
import threading
import unittest
from decimal import Decimal as D

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.dirname(HERE))

import predict_pnl as pp  # noqa: E402
import predict_rank as pr  # noqa: E402
from test_predict_pnl import (  # noqa: E402
    CST, DOWN, ME, ME2, MIDNIGHT, OTHER, OTHER2, SERIES, UP, UTC, leg, make_market, make_match, taker_buy,
)

RATE = D("0.25")


def usd(value) -> int:
    return pr.micro(D(str(value)))


def slug_of(start: int) -> str:
    return f"{SERIES}-{start}"


def rec(pnl=0, **fields):
    """按字段名拼一条缓存记录(pr.FIELDS 的顺序), 没给的字段都是 0。"""
    values = [0] * len(pr.FIELDS)
    values[0] = pnl
    for name, value in fields.items():
        values[pr.F[name]] = value
    return values


def named(values, fields=pr.FIELDS):
    """把一条记录变回 {字段名: 数值}, 只留非零的, 断言时一眼能看出差在哪。"""
    return {name: value for name, value in zip(fields, values) if value}


def simple_round(start, winner="Up", market_id=1):
    """ME 吃单买 100 份 Up @0.50(手续费 2 份), 对手 OTHER 挂单卖出。"""
    return [taker_buy(make_market(market_id, start, winner), ME, UP, 100, "0.5")]


class FakeApi:
    """按 predict_rank 用到的接口伪造的客户端(线程安全)。"""

    def __init__(self, rounds=None, categories=None, names=None, interval=300, rebate_bps=2500, fail=None, books=None):
        self.rounds = rounds or {}            # slug -> 成交事件列表
        self.categories = categories or {}    # slug -> 分类(没有成交的轮次用)
        self.books = books or {}              # 市场 id -> 订单簿(接口 data 里的内容)
        self.names = names or {}
        self.interval = interval
        self.rebate_bps = rebate_bps
        self.fail = fail or {}                # slug -> 要抛出的 HTTP 状态码
        self.calls = []
        self.lock = threading.Lock()

    def count(self, prefix):
        return sum(1 for path, _ in self.calls if path.startswith(prefix))

    def get(self, path, params=None):
        with self.lock:
            self.calls.append((path, dict(params or {})))
        if path == f"/series/{SERIES}":
            return {"data": {"intervalSeconds": self.interval, "slug": SERIES}}
        if path == f"/series/{SERIES}/rounds":
            return {"data": [{"slug": slug_of(MIDNIGHT), "tags": [{"makerRebateBps": self.rebate_bps}, {"name": "x"}]}]}
        if path.startswith("/series/"):
            raise pp.ApiError(404, "series not found")
        if path.startswith("/categories/"):
            slug = path.rsplit("/", 1)[1]
            if slug in self.categories:
                return {"data": self.categories[slug]}
            raise pp.ApiError(404, "category not found")
        if path.startswith("/account/"):
            address = path.rsplit("/", 1)[1]
            if address in self.names:
                return {"data": {"address": address, "name": self.names[address]}}
            raise pp.ApiError(404, "account not found")
        if path.startswith("/markets/") and path.endswith("/orderbook"):
            market_id = int(path.split("/")[2])
            if market_id in self.fail:
                raise pp.ApiError(self.fail[market_id], "boom")
            if market_id in self.books:
                return {"data": self.books[market_id]}
            raise pp.ApiError(404, "market not found")
        raise AssertionError(f"unexpected request {path}")

    def paginate(self, path, params=None, page_size=150, on_page=None):
        with self.lock:
            self.calls.append((path, dict(params or {})))
        assert path == "/orders/matches", path
        slug = params["categoryId"]
        if slug in self.fail:
            raise pp.ApiError(self.fail[slug], "boom")
        events = list(self.rounds.get(slug, []))
        signer = str(params.get("signerAddress") or "").lower()
        if signer:                            # 真的接口: 这个地址当吃单方或挂单方的成交都算
            events = [event for event in events
                      if signer in [str(part.get("signer")).lower() for part in [event["taker"]] + list(event.get("makers") or [])]]
        return iter(events)


class SettleTests(unittest.TestCase):
    def fetch(self, events, start=MIDNIGHT, **kwargs):
        api = FakeApi(rounds={slug_of(start): events}, **kwargs)
        return pr.fetch_round(api, SERIES, start, RATE)

    def test_every_signer_gets_its_own_pnl(self):
        market = make_market(7, MIDNIGHT, "Up")
        events = [   # 两笔都在开盘后第 60 秒成交
            taker_buy(market, ME, UP, 100, "0.5"),                                       # 对手 OTHER 卖出
            make_match(market, leg(ME2, "buy", UP, 100, "0.6", D("0.02") * D("0.4") * 100 / D("0.6")),
                       [leg(OTHER2, "buy", DOWN, 100, "0.4")]),                          # 互补撮合
        ]
        result = self.fetch(events)
        self.assertEqual((result.state, result.result, result.market_id, result.events), (pr.SETTLED, "Up", 7, 2))
        self.assertEqual(set(result.stats), {ME, OTHER, ME2, OTHER2})
        self.assertEqual(result.slug, slug_of(MIDNIGHT))
        # ME: 花 50 买到 98 份 Up, Up 胜 -> +48; 手续费 2 份 × 0.5 = 1; 第 60 秒入场, 落在第 2 段
        self.assertEqual(named(result.stats[ME]), named(rec(
            usd(48), fees=usd(1), fills=1, buy_a=usd(50), buy_shares_a=usd(100), t_first=60, t_last=60, buy_p2=usd(50))))
        # OTHER: 收 50, 欠 100 份 Up(结算 -100), 外加 0.5 份 Up 返佣 -> -49.5; 全部是挂单卖出
        self.assertEqual(named(result.stats[OTHER]), named(rec(
            usd("-49.5"), maker_volume=usd(50), rebates=usd("0.25"), fills=1,
            sell_a=usd(50), sell_shares_a=usd(100), t_first=60, t_last=60)))
        # ME2: 花 60 买 100 份 Up, 手续费 1.333333 份 -> 100 - 1.333333 - 60
        self.assertEqual(named(result.stats[ME2]), named(rec(
            usd("38.666667"), fees=usd("0.8"), fills=1, buy_a=usd(60), buy_shares_a=usd(100),
            t_first=60, t_last=60, buy_p2=usd(60))))
        # OTHER2: 花 40 买的 Down 归零, 拿到 0.333333 份 Up 返佣; 互补撮合里挂单方也是买入(方向 b)
        self.assertEqual(named(result.stats[OTHER2]), named(rec(
            usd("-39.666667"), maker_volume=usd(40), rebates=usd("0.2"), fills=1,
            buy_b=usd(40), buy_shares_b=usd(100), t_first=60, t_last=60, buy_p2=usd(40))))
        for values in result.stats.values():
            self.assertEqual(len(values), len(pr.FIELDS))
        self.assertEqual(pr.record_volume(result.stats[ME]), usd(50))
        self.assertEqual((pr.record_buy(result.stats[OTHER]), pr.record_sell(result.stats[OTHER])), (0, usd(50)))

    def test_round_meta(self):
        market = make_market(7, MIDNIGHT, "Up")
        events = [
            taker_buy(market, ME, UP, 100, "0.5"),
            make_match(market, leg(ME2, "buy", UP, 100, "0.6", D("0.02") * D("0.4") * 100 / D("0.6")),
                       [leg(OTHER2, "buy", DOWN, 100, "0.4")]),
        ]
        meta = self.fetch(events).meta
        self.assertEqual(meta, {
            "outcomes": ["Up", "Down"],
            "win": 0,                                   # 方向 a(Up) 胜
            "startPrice": 100000.5,
            "endPrice": 100100.5,
            "volume": usd(110),                         # 每笔成交只按吃单一侧计一次: 50 + 60
            "fees": usd("1.8"),
            "buy": [usd(110), usd(40)],                 # 全场买 Up 花了 110, 买 Down 花了 40
            "shares": [usd(200), usd(100)],
            # 两笔都在第 60 秒: 落在第 3 格(60~90 秒), 200 份的均价 (0.5 × 100 + 0.6 × 100) / 200
            "path": [None, None, None, 0.55] + [None] * 7,
            "flow": [0, 0, 0, usd(110)] + [0] * 7,
            "best": [ME, usd(48)],
            "worst": [OTHER, usd("-49.5")],
        })
        self.assertEqual(self.fetch(simple_round(MIDNIGHT, "Down")).meta["win"], 1)
        self.assertEqual(self.fetch(simple_round(MIDNIGHT, "tie")).meta["win"], 2)
        # 没有成交的轮次: 没有最佳/最差地址, 金额都是 0
        slug = slug_of(MIDNIGHT)
        quiet = self.fetch([], categories={slug: {"slug": slug, "markets": [make_market(9, MIDNIGHT, "Down")]}}).meta
        self.assertEqual((quiet["win"], quiet["volume"], quiet["buy"], "best" in quiet), (1, 0, [0, 0], False))
        self.assertEqual((quiet["path"], quiet["flow"]), ([None] * pr.PATH_BUCKETS, [0] * pr.PATH_BUCKETS))

    def test_price_path_is_quoted_for_the_first_side(self):
        market = make_market(7, MIDNIGHT, "Up")
        events = [
            taker_buy(market, ME, DOWN, 100, "0.3", at="2026-12-02T16:04:45.000Z"),      # 买 Down @0.30 = Up 0.70
            make_match(market, leg(ME2, "sell", UP, 50, "0.8", "0.2"), [leg(OTHER, "buy", UP, 50, "0.8")],
                       at="2026-12-02T16:04:50.000Z"),                                   # 卖 Up @0.80
            taker_buy(market, ME, UP, 10, "0.5", at="2026-12-02T15:59:00.000Z"),         # 开盘前
        ]
        meta = self.fetch(events).meta
        self.assertEqual(meta["path"], [0.5] + [None] * 9 + [round((0.7 * 100 + 0.8 * 50) / 150, 4)])
        self.assertEqual(meta["flow"], [usd(5)] + [0] * 9 + [usd(30) + usd(40)])

    def test_buying_and_selling_within_a_round(self):
        market = make_market(7, MIDNIGHT, "Down")
        events = [   # 成交按时间倒序: ME 先以 0.50 买入 100 份 Up, 到期前以 0.60 卖掉其中 98 份(手里就这么多)
            make_match(market, leg(ME, "sell", UP, 98, "0.6", D("0.02") * D("0.4") * 98),
                       [leg(OTHER2, "buy", UP, 98, "0.6")], at="2026-12-02T16:04:30.000Z"),
            taker_buy(market, ME, UP, 100, "0.5", at="2026-12-02T16:00:10.000Z"),
        ]
        result = self.fetch(events)
        me = dict(zip(pr.FIELDS, result.stats[ME]))
        # 买入花 50; 卖出成交 58.8, 扣 0.784 USDT 手续费; 到期时已清仓, Up 输了也不影响
        self.assertEqual((me["buy_a"], me["sell_a"], me["buy_b"], me["sell_b"]), (usd(50), usd("58.8"), 0, 0))
        self.assertEqual((me["buy_shares_a"], me["sell_shares_a"]), (usd(100), usd(98)))
        self.assertEqual(me["pnl"], usd("58.8") - usd("0.784") - usd(50))
        self.assertEqual((me["fees"], me["fills"], me["maker_volume"]), (usd(1) + usd("0.784"), 2, 0))
        self.assertEqual(pr.record_volume(result.stats[ME]), usd("108.8"))        # 成交额 = 买入额 + 卖出额
        self.assertEqual((me["t_first"], me["t_last"]), (10, 270))                # 第 10 秒买, 第 270 秒卖
        self.assertEqual((me["buy_p1"], me["buy_p5"]), (usd(50), 0))              # 时间分布只统计买入
        self.assertEqual(named(result.stats[OTHER]), named(rec(
            usd(50), maker_volume=usd(50), rebates=usd("0.25"), fills=1,          # 只卖出; Up 输了, 白赚 50
            sell_a=usd(50), sell_shares_a=usd(100), t_first=10, t_last=10)))      # (返佣发的 0.5 份 Up 也归零了)
        other2 = dict(zip(pr.FIELDS, result.stats[OTHER2]))
        self.assertEqual((other2["buy_a"], other2["buy_shares_a"], other2["sell_a"], other2["buy_p5"]),
                         (usd("58.8"), usd(98), 0, usd("58.8")))                  # 只买入, 最后一分钟进的场

    def test_entry_time_phases(self):
        self.assertEqual([pr.phase_of(offset, 300) for offset in (-3600, -0.5, 0, 59.9, 60, 179, 240, 299.9, 300, 302)],
                         [0, 0, 1, 1, 2, 3, 5, 5, 5, 5])
        self.assertEqual([pr.phase_of(offset, 900) for offset in (0, 179, 180, 899, 2000)], [1, 1, 2, 5, 5])
        market = make_market(7, MIDNIGHT, "Up")
        events = [
            taker_buy(market, ME, UP, 10, "0.5", at="2026-12-02T15:50:00.000Z"),      # 开盘前 600 秒
            taker_buy(market, ME, DOWN, 10, "0.4", at="2026-12-02T16:02:05.500Z"),    # 第 125.5 秒 -> 第 3 段
            taker_buy(market, ME, UP, 20, "0.5", at="2026-12-02T16:05:01Z"),          # 收盘后 1 秒入账 -> 最后一段
        ]
        me = dict(zip(pr.FIELDS, self.fetch(events).stats[ME]))
        self.assertEqual((me["t_first"], me["t_last"]), (-600, 301))
        self.assertEqual([me[name] for name in ("buy_pre", "buy_p1", "buy_p2", "buy_p3", "buy_p4", "buy_p5")],
                         [usd(5), 0, 0, usd(4), 0, usd(10)])
        self.assertEqual((me["buy_a"], me["buy_b"], me["buy_shares_b"]), (usd(15), usd(4), usd(10)))
        self.assertEqual(pr.event_seconds("2026-12-02T16:00:00.250Z"), MIDNIGHT + 0.25)
        self.assertEqual(pr.event_seconds("2026-12-02T16:00:00+00:00"), MIDNIGHT)   # 其他写法走慢的那条路

    def test_market_wide_pnl_is_minus_the_fees_kept_by_the_platform(self):
        market = make_market(7, MIDNIGHT, "Down")
        events = [
            taker_buy(market, ME, DOWN, 100, "0.5"),                                     # 平台留 2 - 0.5 份 Down
            make_match(market, leg(ME2, "sell", UP, 100, "0.3", "0.6"), [leg(OTHER, "buy", UP, 100, "0.3")]),
            make_match(market, leg(OTHER2, "buy", UP, 50, "0.2", 1), [leg(ME, "buy", DOWN, 50, "0.8")]),
        ]
        result = self.fetch(events)
        total = sum(values[0] for values in result.stats.values())
        # Down 胜: 第一笔平台留下 1.5 份 Down(值 1.5); 第二笔留下 0.6 - 0.15 USDT; 第三笔留下的 Up 份额归零
        self.assertEqual(total, usd("-1.5") + usd("-0.45"))

    def test_tie_and_no_rebate(self):
        api = FakeApi(rounds={slug_of(MIDNIGHT): simple_round(MIDNIGHT, "tie")})
        result = pr.fetch_round(api, SERIES, MIDNIGHT, D(0))
        self.assertEqual(result.result, pp.TIE_LABEL)
        self.assertEqual(result.stats[ME][0], usd(-1))          # 98 份 × 0.5 - 50
        self.assertEqual(named(result.stats[OTHER]), named(rec(      # 收 50, 欠 100 份 × 0.5 -> 不赚不亏
            0, maker_volume=usd(50), fills=1, sell_a=usd(50), sell_shares_a=usd(100), t_first=60, t_last=60)))

    def test_only_the_newest_snapshot_decides_whether_a_round_is_settled(self):
        # 成交按时间倒序返回: 第一条带的快照最新。最新快照未结算 -> 这一轮还不能算
        events = [taker_buy(make_market(7, MIDNIGHT), ME, UP, 10, "0.5"),
                  taker_buy(make_market(7, MIDNIGHT, "Up"), ME, UP, 10, "0.5")]
        result = self.fetch(events)
        self.assertEqual((result.state, result.stats, result.events, result.market_id), (pr.OPEN, {}, 2, 7))
        # 反过来: 最新快照已结算, 旧快照未结算 -> 已结算
        self.assertEqual(self.fetch(events[::-1]).state, pr.SETTLED)

    def test_duplicate_events_are_counted_once(self):
        events = simple_round(MIDNIGHT)
        result = self.fetch(events + json.loads(json.dumps(events)))
        self.assertEqual(result.events, 1)
        self.assertEqual(result.stats[ME][pr.F["fills"]], 1)

    def test_round_with_two_markets_is_rejected(self):
        events = [taker_buy(make_market(7, MIDNIGHT, "Up"), ME, UP, 10, "0.5"),
                  taker_buy(make_market(8, MIDNIGHT, "Up"), ME, UP, 10, "0.5")]
        with self.assertRaisesRegex(ValueError, "不止一个市场"):
            self.fetch(events)

    def test_round_without_trades(self):
        slug = slug_of(MIDNIGHT)
        self.assertEqual(self.fetch([]).state, pr.MISSING)                                        # 分类不存在
        resolved = self.fetch([], categories={slug: {"slug": slug, "markets": [make_market(9, MIDNIGHT, "Down")]}})
        self.assertEqual((resolved.state, resolved.result, resolved.market_id, resolved.stats),
                         (pr.SETTLED, "Down", 9, {}))
        pending = self.fetch([], categories={slug: {"slug": slug, "markets": [make_market(9, MIDNIGHT)]}})
        self.assertEqual(pending.state, pr.OPEN)
        self.assertEqual(self.fetch([], categories={slug: {"slug": slug, "markets": []}}).state, pr.MISSING)

    def test_errors_and_cancellation(self):
        api = FakeApi(fail={slug_of(MIDNIGHT): 500})
        with self.assertRaises(pp.ApiError):
            pr.fetch_round(api, SERIES, MIDNIGHT, RATE)
        stop = threading.Event()
        stop.set()
        api = FakeApi(rounds={slug_of(MIDNIGHT): simple_round(MIDNIGHT)})
        with self.assertRaises(pr.Cancelled):
            pr.fetch_round(api, SERIES, MIDNIGHT, RATE, stop)


# --------------------------------------------------------------------------- #
# 对手方
# --------------------------------------------------------------------------- #
PAIR = pr.P


def pair_events(market):
    """ME 的四笔成交(外加一笔和它无关的), 都在开盘后第 60 ~ 100 秒。"""
    at = lambda second: dt.datetime.fromtimestamp(MIDNIGHT + second, UTC).strftime("%Y-%m-%dT%H:%M:%S.000Z")  # noqa: E731
    return [
        taker_buy(market, ME, UP, 100, "0.5", at=at(60)),                                            # 吃 OTHER 的卖单
        make_match(market, leg(ME, "buy", UP, 100, "0.6", "1.2"), [leg(OTHER2, "buy", DOWN, 100, "0.4")], at=at(70)),   # 互补撮合
        make_match(market, leg(ME, "sell", UP, 30, "0.7", "0.1"),                                    # 一笔吃到两个人的买单
                   [leg(OTHER, "buy", UP, 10, "0.72"), leg(OTHER2, "buy", UP, 20, "0.69")], at=at(80)),
        make_match(market, leg(ME2, "buy", DOWN, 40, "0.25", "0.5"), [leg(ME, "sell", DOWN, 40, "0.25")], at=at(100)),  # ME 的挂单被 ME2 吃掉
        taker_buy(market, ME2, UP, 5, "0.5", maker=OTHER2, at=at(90)),                               # 和 ME 无关
    ]


class PairTests(unittest.TestCase):
    def book(self, address=ME, market=None):
        book = pr.PairBook(address, MIDNIGHT)
        for event in pair_events(market or make_market(7, MIDNIGHT, "Up")):
            book.add(event)
        return book

    def test_each_fill_is_booked_against_the_other_party(self):
        rows = self.book().rows({UP: D(1), DOWN: D(0)})                # Up 赢了
        self.assertEqual(set(rows), {OTHER, OTHER2, ME2})
        # OTHER: 买它 100 份 @0.5(+50), 又卖给它 10 份 @0.72(7.2 - 10 = -2.8)
        self.assertEqual(rows[OTHER], [2, usd("57.2"), 0, usd(50), usd(110), usd("47.2"), 60, 80])
        # OTHER2: 互补撮合 ME 按 1 - 0.4 = 0.6 买到 100 份(+40); 卖给它 20 份 @0.69(13.8 - 20 = -6.2)
        self.assertEqual(rows[OTHER2], [2, usd("73.8"), 0, usd(60), usd(120), usd("33.8"), 70, 80])
        # ME2 吃掉了 ME 挂的卖单: 对 ME 来说是挂单成交, 卖出 40 份 Down @0.25, Down 最后不值钱 = 净赚 10
        self.assertEqual(rows[ME2], [1, 0, usd(10), 0, usd(40), usd(10), 100, 100])

    def test_the_two_sides_of_a_fill_add_up_to_zero(self):
        payouts = {UP: D(1), DOWN: D(0)}
        mine = self.book(ME).rows(payouts)
        for other in (OTHER, OTHER2, ME2):
            theirs = self.book(other).rows(payouts)[ME]
            self.assertEqual(theirs[PAIR["edge"]], -mine[other][PAIR["edge"]], other)
            self.assertEqual((theirs[PAIR["fills"]], theirs[PAIR["shares"]]), (mine[other][PAIR["fills"]], mine[other][PAIR["shares"]]))
        # 对手那边看: 挂单金额就是我的吃单金额 —— 互补撮合除外, 两边各付各的(0.6 和 0.4)
        self.assertEqual(self.book(OTHER).rows(payouts)[ME][PAIR["maker_usd"]], usd("57.2"))
        self.assertEqual(self.book(OTHER2).rows(payouts)[ME][PAIR["maker_usd"]], usd(40) + usd("13.8"))
        self.assertEqual(self.book(OTHER2).rows(payouts)[ME][PAIR["buy_usd"]], usd(40) + usd("13.8"))

    def test_result_decides_who_won(self):
        down = self.book().rows({UP: D(0), DOWN: D(1)})                # 换成 Down 赢
        self.assertEqual(down[OTHER][PAIR["edge"]], usd("-50") + usd("7.2"))
        self.assertEqual(down[ME2][PAIR["edge"]], usd(10) - usd(40))
        tie = self.book().rows({UP: D("0.5"), DOWN: D("0.5")})
        self.assertEqual(tie[OTHER][PAIR["edge"]], usd(0) + usd("2.2"))  # 买的 100 份值 50 = 不赚不亏; 卖的 10 份多收 2.2
        unsettled = self.book().rows(None)
        self.assertEqual({row[PAIR["edge"]] for row in unsettled.values()}, {0})
        self.assertEqual(unsettled[OTHER][:PAIR["edge"]], down[OTHER][:PAIR["edge"]])   # 别的数字和结算无关

    def test_repeats_strangers_and_self_trades(self):
        market = make_market(7, MIDNIGHT, "Up")
        book = pr.PairBook(ME.upper().replace("0X", "0x"), MIDNIGHT)   # 地址不区分大小写
        event = taker_buy(market, ME, UP, 100, "0.5")
        self.assertTrue(book.add(event))
        self.assertFalse(book.add(dict(event)))                         # 翻页时重复出现的同一条: 不重复记
        self.assertTrue(book.add(taker_buy(market, ME2, UP, 5, "0.5", maker=OTHER2)))   # 和它无关: 什么都不记
        self.assertEqual(list(book.rows(None)), [OTHER])
        wash = make_match(market, leg(ME, "buy", UP, 10, "0.5"), [leg(ME, "sell", UP, 10, "0.5")])
        book.add(wash)                                                  # 吃到自己的挂单: 两条腿都记在"自己"名下
        mine = book.rows({UP: D(1), DOWN: D(0)})[ME]
        self.assertEqual(mine[:6], [2, usd(5), usd(5), usd(5), usd(20), 0])
        broken = make_match(market, leg(ME, "buy", UP, 10, "0.5"), [dict(leg(OTHER2, "sell", UP, 10, "0.5"), signer=None)])
        book.add(broken)                                                # 缺了对手地址的腿: 跳过, 不报错
        self.assertEqual(sorted(book.rows(None)), sorted([OTHER, ME]))

    def test_fetch_asks_only_for_this_address_and_recomputes_its_record(self):
        market = make_market(7, MIDNIGHT, "Up")
        api = FakeApi(rounds={slug_of(MIDNIGHT): pair_events(market)})
        whole = pr.fetch_round(api, SERIES, MIDNIGHT, RATE)
        result = pr.fetch_pairs(api, SERIES, MIDNIGHT, ME)
        self.assertEqual(api.calls[-1], ("/orders/matches", {"categoryId": slug_of(MIDNIGHT), "signerAddress": ME}))
        self.assertEqual((result.start, result.address, result.events, result.settled), (MIDNIGHT, ME, 4, True))
        self.assertEqual(sorted(result.pairs), sorted([OTHER, OTHER2, ME2]))
        self.assertTrue(pr.same_trades(result.record, whole.stats[ME]))        # 和拉整轮时算的是同一批成交
        self.assertFalse(pr.same_trades(result.record, whole.stats[ME2]))
        self.assertFalse(pr.same_trades(None, whole.stats[ME]))
        self.assertFalse(pr.same_trades(result.record, None))
        # 对所有对手的输赢, 扣掉手续费(份额按结算价折算)、加上返佣, 就是这一轮的净盈亏
        edge = sum(row[PAIR["edge"]] for row in result.pairs.values())
        fees = usd(2) + usd("1.2") + usd("0.1")                                 # 两笔买入各扣 2 份、1.2 份 Up(Up 赢, 每份值 1), 卖出扣 0.1 USDT
        rebate = 0                                                              # ME2 那笔的返佣发的是 Down 份额, Up 赢了以后一文不值
        self.assertAlmostEqual(edge - fees + rebate, whole.stats[ME][pr.F["pnl"]], delta=2)

        unsettled = FakeApi(rounds={slug_of(MIDNIGHT): pair_events(make_market(7, MIDNIGHT, None))})
        pending = pr.fetch_pairs(unsettled, SERIES, MIDNIGHT, ME)
        self.assertEqual((pending.settled, {row[PAIR["edge"]] for row in pending.pairs.values()}), (False, {0}))
        nobody = pr.fetch_pairs(api, SERIES, MIDNIGHT, "0x" + "77" * 20)
        self.assertEqual((nobody.pairs, nobody.events, nobody.record, nobody.settled), ({}, 0, None, False))
        stop = threading.Event()
        stop.set()
        with self.assertRaises(pr.Cancelled):
            pr.fetch_pairs(api, SERIES, MIDNIGHT, ME, stop=stop)


class CacheTests(unittest.TestCase):
    def setUp(self):
        self.cache = pr.Cache(":memory:")
        self.addCleanup(self.cache.close)

    def test_pairs_are_kept_per_address_and_round(self):
        first = {OTHER: [2, 57200000, 0, 50000000, 110000000, 47200000, 60, 80]}
        self.cache.save_pairs(SERIES, ME, MIDNIGHT, first, True, 4, 1000)
        self.cache.save_pairs(SERIES, ME, MIDNIGHT + 300, {}, False, 0, 1000)       # 对不上的也存, 只是标出来
        self.cache.save_pairs(SERIES, ME2, MIDNIGHT, {ME: [1] * 8}, True, 1, 1000)
        self.cache.save_pairs("other-series", ME, MIDNIGHT + 600, {OTHER: [1] * 8}, True, 1, 1000)
        starts = [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600]
        self.assertEqual(self.cache.get_pairs(SERIES, ME.upper().replace("0X", "0x"), starts),
                         {MIDNIGHT: (True, first), MIDNIGHT + 300: (False, {})})
        self.assertEqual(self.cache.get_pairs(SERIES, ME, [MIDNIGHT, MIDNIGHT + 600]), {MIDNIGHT: (True, first)})   # 只要问到的那些
        self.assertEqual(self.cache.get_pairs(SERIES, OTHER, starts), {})
        self.assertEqual(self.cache.get_pairs(SERIES, ME, []), {})
        self.cache.save_pairs(SERIES, ME, MIDNIGHT, {}, True, 0, 2000)               # 重新拉的盖掉旧的
        self.assertEqual(self.cache.get_pairs(SERIES, ME, [MIDNIGHT]), {MIDNIGHT: (True, {})})
        original = pr.PAIR_VERSION
        self.addCleanup(setattr, pr, "PAIR_VERSION", original)
        pr.PAIR_VERSION = original + 1                                               # 算法改了: 旧的不再用
        self.assertEqual(self.cache.get_pairs(SERIES, ME, starts), {})

    def test_api_user_flags(self):
        self.assertEqual(self.cache.get_flags(), {})
        self.cache.save_flags({ME: 1, OTHER.upper().replace("0X", "0x"): 0}, "auto", 1000)
        self.cache.save_flags({ME2: 2}, "import", 2000.9)
        self.assertEqual(self.cache.get_flags(), {ME.lower(): (1, "auto", 1000), OTHER.lower(): (0, "auto", 1000), ME2.lower(): (2, "import", 2000)})
        self.assertEqual(self.cache.get_flags([ME.upper().replace("0X", "0x"), OTHER2]), {ME.lower(): (1, "auto", 1000)})
        self.assertEqual(self.cache.get_flags([]), {})
        self.cache.save_flags({ME: 0}, "browser", 3000)                              # 后查到的盖掉先前的
        self.assertEqual(self.cache.get_flags([ME]), {ME.lower(): (0, "browser", 3000)})
        many = {"0x" + format(index, "040x"): index % 2 for index in range(1, 1001)}  # 一次问很多个地址也行
        self.cache.save_flags(many, "import", 4000)
        found = self.cache.get_flags(list(many) + [ME])
        self.assertEqual((len(found), found["0x" + format(7, "040x")]), (1001, (1, "import", 4000)))

    def test_round_trip(self):
        result = pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 3,
                                {ME: rec(1, fees=4, fills=6, buy_a=2), OTHER: rec(-1, maker_volume=2, sell_b=2)},
                                {"win": 0, "outcomes": ["Up", "Down"], "startPrice": 100000.5, "best": [ME, 1]})
        self.cache.save_round(result, 1000)
        self.cache.save_round(pr.RoundResult(SERIES, MIDNIGHT + 300, pr.MISSING), 1000)
        self.cache.save_round(pr.RoundResult("other-series", MIDNIGHT + 600, pr.SETTLED, 8, "Down", 1, {}), 1000)
        starts = [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600]
        loaded = self.cache.load_rounds(SERIES, starts)
        self.assertEqual(sorted(loaded), [MIDNIGHT, MIDNIGHT + 300])
        self.assertEqual(loaded[MIDNIGHT], result)
        self.assertEqual(loaded[MIDNIGHT + 300].state, pr.MISSING)
        self.assertEqual(self.cache.cached_starts(SERIES, starts), {MIDNIGHT, MIDNIGHT + 300})
        self.assertEqual(self.cache.load_rounds(SERIES, []), {})
        self.assertEqual(self.cache.cached_starts(SERIES, []), set())
        # 只返回要的那些开始时间, 即使范围内还有别的
        self.assertEqual(sorted(self.cache.load_rounds(SERIES, [MIDNIGHT, MIDNIGHT + 600])), [MIDNIGHT])
        # 只取某个地址的记录: 不区分大小写, 不用解析整轮
        blob = self.cache.raw_rounds(SERIES, [MIDNIGHT])[0][-1]
        self.assertEqual(pr.find_record(blob, ME.upper().replace("0X", "0x")), result.stats[ME])
        self.assertEqual(pr.find_record(blob, OTHER), result.stats[OTHER])
        self.assertIsNone(pr.find_record(blob, ME2))
        self.assertEqual(pr.find_records(blob, [OTHER.upper().replace("0X", "0x"), ME2, ME]),
                         {OTHER.lower(): result.stats[OTHER], ME.lower(): result.stats[ME]})
        self.assertEqual(pr.decode_stats(blob), result.stats)
        self.assertEqual(pr.decode_stats(None), {})
        # 不要明细时不读那一大块数据
        rows = self.cache.raw_rounds(SERIES, starts, with_data=False)
        self.assertEqual([(row[0], row[1], row[5], row[7]) for row in rows],
                         [(MIDNIGHT, pr.SETTLED, 2, None), (MIDNIGHT + 300, pr.MISSING, 0, None)])
        self.assertEqual(json.loads(rows[0][6])["best"], [ME, 1])
        # 一段时间里的概况: 已结算 1 轮、确认不存在 1 轮、最近写入时间; 别的系列不算
        settled, missing, newest, serial = self.cache.span_stats(SERIES, MIDNIGHT, MIDNIGHT + 600)
        self.assertEqual((settled, missing, newest), (1, 1, 1000))
        self.assertEqual(self.cache.span_stats(SERIES, MIDNIGHT + 900, MIDNIGHT + 1200), (0, 0, 0, 0))
        # 逐轮的写入标记: 同一轮重新写入一次, 序号就变大一次(看板靠它发现"这一轮被重拉过")
        stamps = self.cache.round_stamps(SERIES, MIDNIGHT, MIDNIGHT + 600)
        self.assertEqual({start: stamp[1:] for start, stamp in stamps.items()},
                         {MIDNIGHT: (pr.SETTLED, 1000), MIDNIGHT + 300: (pr.MISSING, 1000)})
        self.assertEqual(serial, max(stamp[0] for stamp in stamps.values()))
        self.assertEqual(self.cache.round_stamps(SERIES, MIDNIGHT + 900, MIDNIGHT + 1200), {})
        self.assertEqual(self.cache.round_stamps("nothing", MIDNIGHT, MIDNIGHT + 600), {})
        self.cache.save_round(result, 1000)                      # 内容、时间都一样, 但确实又写了一次
        again = self.cache.round_stamps(SERIES, MIDNIGHT, MIDNIGHT + 600)
        self.assertGreater(again[MIDNIGHT][0], serial)
        self.assertEqual(again[MIDNIGHT + 300], stamps[MIDNIGHT + 300])
        self.assertEqual(self.cache.span_stats(SERIES, MIDNIGHT, MIDNIGHT + 600), (1, 1, 1000, again[MIDNIGHT][0]))
        self.assertEqual(self.cache.settled_span(SERIES), (MIDNIGHT, MIDNIGHT))
        self.assertIsNone(self.cache.settled_span("nothing"))
        self.cache.delete_rounds(SERIES, [MIDNIGHT])
        self.assertEqual(self.cache.cached_starts(SERIES, starts), {MIDNIGHT + 300})

    def test_day_summaries(self):
        self.assertIsNone(self.cache.get_day(SERIES, MIDNIGHT, MIDNIGHT + 300))
        self.cache.save_day(SERIES, MIDNIGHT, MIDNIGHT + 300, "sig-1", b"payload")
        self.cache.save_day(SERIES, MIDNIGHT, MIDNIGHT + 300, "sig-2", b"newer")
        self.assertEqual(self.cache.get_day(SERIES, MIDNIGHT, MIDNIGHT + 300), ("sig-2", b"newer"))
        self.assertIsNone(self.cache.get_day(SERIES, MIDNIGHT, MIDNIGHT + 600))

    def test_saving_again_replaces_and_old_versions_are_ignored(self):
        self.cache.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 1, {ME: rec(1, fills=1)}), 1)
        self.cache.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 2, {ME: rec(2, fills=2)}), 2)
        self.assertEqual(self.cache.load_rounds(SERIES, [MIDNIGHT])[MIDNIGHT].events, 2)
        self.cache.db.execute("UPDATE rounds SET version = ?", (pr.CACHE_VERSION + 1,))
        self.assertEqual(self.cache.load_rounds(SERIES, [MIDNIGHT]), {})
        self.assertEqual(self.cache.cached_starts(SERIES, [MIDNIGHT]), set())

    def test_series_info_and_names(self):
        self.assertIsNone(self.cache.get_series_info(SERIES))
        self.cache.save_series_info(SERIES, 300, 0, 2500, 1234.5)
        self.assertEqual(self.cache.get_series_info(SERIES), (300, 0, 2500, 1234))
        self.cache.save_names({ME: "alice", OTHER: ""}, 1000)
        self.assertEqual(self.cache.get_names([ME.upper().replace("0X", "0x"), OTHER, ME2], 2000),
                         {ME.lower(): "alice", OTHER.lower(): ""})
        self.assertEqual(self.cache.get_names([ME], 1000 + pr.NAME_TTL + 1), {})       # 过期
        self.assertEqual(self.cache.all_names(), {ME.lower(): "alice"})                # 过期的也给, 没有昵称的不给

    def test_file_cache_persists(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "nested", "rank.sqlite3")
            first = pr.Cache(path)
            stats = {ME: rec(5, fills=1, buy_a=1)}
            first.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 1, stats, {"win": 0}), 1)
            first.save_round(pr.RoundResult(SERIES, MIDNIGHT + 300, pr.SETTLED, 8, "Up", 1, stats), 1)
            first.db.execute("UPDATE rounds SET version = ? WHERE start = ?", (pr.CACHE_VERSION - 1, MIDNIGHT + 300))
            first.db.commit()
            first.close()
            second = pr.Cache(path)
            self.assertEqual(second.load_rounds(SERIES, [MIDNIGHT])[MIDNIGHT].stats, stats)
            self.assertEqual(second.load_rounds(SERIES, [MIDNIGHT])[MIDNIGHT].meta, {"win": 0})
            # 旧版本算的轮次缺字段, 打开缓存时直接清掉, 之后会重新拉取
            self.assertEqual(second.db.execute("SELECT start FROM rounds").fetchall(), [(MIDNIGHT,)])
            second.close()

    def test_cache_written_by_an_early_version_is_rebuilt(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "rank.sqlite3")
            old = sqlite3.connect(path)   # 早期版本的表没有 meta 这一列
            old.execute("CREATE TABLE rounds (series TEXT NOT NULL, start INTEGER NOT NULL, version INTEGER NOT NULL,"
                        " state TEXT NOT NULL, market_id INTEGER, result TEXT NOT NULL, events INTEGER NOT NULL,"
                        " accounts INTEGER NOT NULL, fetched_at INTEGER NOT NULL, data BLOB NOT NULL,"
                        " PRIMARY KEY (series, start))")
            old.execute("INSERT INTO rounds VALUES (?, ?, 2, 'settled', 7, 'Up', 1, 1, 1, ?)", (SERIES, MIDNIGHT, b"x"))
            old.commit()
            old.close()
            cache = pr.Cache(path)
            self.assertEqual(cache.cached_starts(SERIES, [MIDNIGHT]), set())
            cache.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 1, {ME: rec(5)}, {"win": 0}), 1)
            self.assertEqual(cache.load_rounds(SERIES, [MIDNIGHT])[MIDNIGHT].meta, {"win": 0})
            cache.close()

    def test_cache_can_be_shared_between_threads(self):
        errors = []

        def work(offset):
            try:
                for index in range(20):
                    start = MIDNIGHT + (offset * 20 + index) * 300
                    self.cache.save_round(pr.RoundResult(SERIES, start, pr.SETTLED, 7, "Up", 1, {ME: rec(1)}), 1)
                    self.cache.cached_starts(SERIES, [start])
                    self.cache.save_names({ME: "alice"}, 1)
            except Exception as exc:  # noqa: BLE001
                errors.append(exc)

        threads = [threading.Thread(target=work, args=(offset,)) for offset in range(6)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        self.assertEqual(errors, [])
        starts = [MIDNIGHT + index * 300 for index in range(120)]
        self.assertEqual(len(self.cache.cached_starts(SERIES, starts)), 120)


class ThrottleTests(unittest.TestCase):
    def setUp(self):
        self.now = 100.0
        self.sleeps = []

        def sleep(seconds):
            self.sleeps.append(round(seconds, 3))
            self.now += seconds

        self.throttle = pr.Throttle(reserve=5, clock=lambda: self.now, sleep=sleep)

    ORDERS = "https://api.example.invalid/v1/orders/matches?first=150"
    OTHER_URL = "https://api.example.invalid/v1/account/0xabc"

    def test_waits_for_the_next_window_when_budget_is_low(self):
        self.throttle.before(self.ORDERS)
        self.assertEqual(self.sleeps, [])
        self.throttle.after(self.ORDERS, 200, {"ratelimit-remaining": "400", "ratelimit-reset": "30"})
        self.throttle.before(self.ORDERS)
        self.assertEqual(self.sleeps, [])
        self.throttle.after(self.ORDERS, 200, {"ratelimit-remaining": "5", "ratelimit-reset": "30"})
        self.throttle.before(self.OTHER_URL)              # 其他接口的额度是另算的
        self.assertEqual(self.sleeps, [])
        self.throttle.before(self.ORDERS)
        self.assertEqual(self.sleeps, [30.5])
        self.throttle.before(self.ORDERS)                 # 窗口已过, 不再等
        self.assertEqual(self.sleeps, [30.5])

    def test_429_and_missing_headers(self):
        self.throttle.after(self.OTHER_URL, 429, {})      # 没有头信息时保守地等 5 秒
        self.throttle.before(self.OTHER_URL)
        self.assertEqual(self.sleeps, [5.5])
        self.throttle.after(self.OTHER_URL, 200, {})      # 正常响应没有头信息 -> 不限速
        self.throttle.after(self.OTHER_URL, 200, {"ratelimit-remaining": "abc"})
        self.throttle.before(self.OTHER_URL)
        self.assertEqual(self.sleeps, [5.5])

    def test_wrap(self):
        seen = []

        def transport(url, headers, timeout):
            seen.append(url)
            return 200, {"ratelimit-remaining": "0", "ratelimit-reset": "2"}, b"{}"

        wrapped = self.throttle.wrap(transport)
        self.assertEqual(wrapped(self.ORDERS, {}, 5)[0], 200)
        wrapped(self.ORDERS, {}, 5)
        self.assertEqual(seen, [self.ORDERS, self.ORDERS])
        self.assertEqual(self.sleeps, [2.5])


class RankingTests(unittest.TestCase):
    def test_aggregate_and_rank(self):
        results = [
            pr.RoundResult(SERIES, 1, pr.SETTLED, stats={
                ME: rec(usd(10), maker_volume=usd(40), fees=usd(2), rebates=usd(1), fills=3,
                        buy_a=usd(70), sell_b=usd(30)),
                OTHER: rec(usd(-12), maker_volume=usd(60), fills=3, buy_b=usd(100))}),
            pr.RoundResult(SERIES, 2, pr.SETTLED, stats={
                ME.upper().replace("0X", "0x"): rec(usd(-4), fees=usd(1), fills=1, buy_b=usd(10), sell_a=usd(40)),
                ME2: rec(usd(6), fills=1, buy_a=usd(20)),
                OTHER2: rec(0, fills=1, sell_a=usd(5))}),
            pr.RoundResult(SERIES, 3, pr.OPEN, stats={ME: rec(usd(999), fills=1)}),     # 未结算的不计
        ]
        traders = pr.aggregate(results)
        me = traders[ME.lower()]
        self.assertEqual((me.pnl, me.volume, me.maker_volume, me.fees, me.rebates, me.fills),
                         (usd(6), usd(150), usd(40), usd(3), usd(1), 4))
        self.assertEqual((me.buy, me.sell), (usd(80), usd(70)))
        self.assertEqual((me.rounds, me.wins, me.losses), (2, 1, 1))
        self.assertEqual(me.win_rate, D("0.5"))
        self.assertEqual(me.margin, D(6) / 150)
        self.assertEqual(me.maker_share, D(40) / 150)
        self.assertEqual(me.address, ME)                 # 用第一次见到的写法
        ranking = pr.rank_traders(traders)
        # 盈亏相同(ME 与 ME2 都是 +6)时成交额大的在前
        self.assertEqual([t.address for t in ranking], [ME, ME2, OTHER2, OTHER])
        empty = pr.Trader("0x")
        self.assertIsNone(empty.win_rate)
        self.assertIsNone(empty.margin)
        self.assertIsNone(empty.maker_share)

    def test_sum_rounds_keeps_what_the_dashboard_needs(self):
        up = {"win": 0}
        down = {"win": 1}
        results = [
            # 第 1 轮 Up 胜: ME 净买 Up(押对), OTHER 净买 Down(押错), ME2 两边一样多(没有方向)
            pr.RoundResult(SERIES, 1, pr.SETTLED, meta=up, stats={
                ME: rec(usd(30), fills=2, buy_a=usd(50), buy_shares_a=usd(100), buy_pre=usd(10), buy_p1=usd(40)),
                OTHER: rec(usd(-20), buy_b=usd(20), buy_shares_b=usd(50), buy_p5=usd(20)),
                ME2: rec(usd(1), buy_a=usd(5), buy_shares_a=usd(10), buy_b=usd(5), buy_shares_b=usd(10))}),
            # 第 2 轮 Down 胜: ME 买了 Up 又全卖了再买 Down(净方向 Down, 押对); OTHER 卖出 Up(相当于看跌, 押对)
            pr.RoundResult(SERIES, 2, pr.SETTLED, meta=down, stats={
                ME: rec(usd(-5), buy_a=usd(10), buy_shares_a=usd(20), sell_a=usd(8), sell_shares_a=usd(20),
                        buy_b=usd(3), buy_shares_b=usd(6)),
                OTHER: rec(usd(7), sell_a=usd(7), sell_shares_a=usd(10))}),
            # 第 3 轮平局: 不计入方向胜率
            pr.RoundResult(SERIES, 3, pr.SETTLED, meta={"win": 2}, stats={ME: rec(0, buy_a=usd(1), buy_shares_a=usd(2))}),
        ]
        totals, spelling = pr.sum_rounds(results)
        me = dict(zip(pr.SUM_FIELDS, totals[ME.lower()]))
        self.assertEqual((me["pnl"], me["rounds"], me["wins"], me["losses"], me["gain"]), (usd(25), 3, 1, 1, usd(30)))
        self.assertEqual((me["dir_rounds"], me["dir_wins"]), (2, 2))
        self.assertEqual((me["buy_a"], me["buy_shares_a"], me["sell_a"], me["buy_b"]), (usd(61), usd(122), usd(8), usd(3)))
        self.assertEqual((me["buy_pre"], me["buy_p1"], me["fills"]), (usd(10), usd(40), 2))
        other = dict(zip(pr.SUM_FIELDS, totals[OTHER.lower()]))
        self.assertEqual((other["dir_rounds"], other["dir_wins"], other["gain"], other["pnl"]), (2, 1, usd(7), usd(-13)))
        me2 = dict(zip(pr.SUM_FIELDS, totals[ME2.lower()]))
        self.assertEqual((me2["dir_rounds"], me2["rounds"]), (0, 1))
        self.assertEqual(spelling[ME.lower()], ME)
        self.assertEqual((pr.total_buy(totals[ME.lower()]), pr.total_sell(totals[ME.lower()])), (usd(64), usd(8)))
        # 接着往已有的合计里加(看板增量更新用), 以及两份合计相加(多天合并用)
        more = [pr.RoundResult(SERIES, 4, pr.SETTLED, meta=up, stats={ME: rec(usd(5), buy_a=usd(5), buy_shares_a=usd(9))})]
        pr.sum_rounds(more, totals, spelling)
        self.assertEqual(totals[ME.lower()][pr.S["pnl"]], usd(30))
        self.assertEqual(totals[ME.lower()][pr.S["dir_wins"]], 3)
        merged = list(totals[ME.lower()])
        pr.merge_totals(merged, totals[OTHER.lower()])
        self.assertEqual((merged[pr.S["pnl"]], merged[pr.S["rounds"]]), (usd(17), 6))
        self.assertEqual(pr.exposure(rec(0, buy_shares_a=5, sell_shares_a=7, buy_shares_b=1)), -3)

    def test_day_slots(self):
        slots = pr.day_slots(dt.date(2026, 12, 3), CST, 300)
        self.assertEqual(len(slots), 288)
        self.assertEqual((slots[0], slots[-1]), (MIDNIGHT, MIDNIGHT + 86400 - 300))
        self.assertEqual(pr.day_slots(dt.date(2026, 12, 2), UTC, 3600)[0] % 3600, 0)
        # 轮次不在整点对齐的系列
        shifted = pr.day_slots(dt.date(2026, 12, 3), CST, 900, offset=120)
        self.assertEqual(len(shifted), 96)
        self.assertTrue(all(start % 900 == 120 for start in shifted))
        self.assertGreaterEqual(shifted[0], MIDNIGHT)
        self.assertLess(shifted[0], MIDNIGHT + 900)

    def test_day_slots_on_daylight_saving_days(self):
        try:
            new_york = pp.resolve_tz("America/New_York")
            new_york.utcoffset(dt.datetime(2026, 3, 8))
        except Exception:
            self.skipTest("系统没有时区数据")
        self.assertEqual(len(pr.day_slots(dt.date(2026, 3, 8), new_york, 300)), 23 * 12)    # 夏令时开始, 少一小时
        self.assertEqual(len(pr.day_slots(dt.date(2026, 11, 1), new_york, 300)), 25 * 12)   # 夏令时结束, 多一小时

    def test_parse_day(self):
        today = dt.date(2026, 12, 3)
        for text, expected in (("today", today), ("今天", today), ("Yesterday", dt.date(2026, 12, 2)),
                               ("昨天", dt.date(2026, 12, 2)), ("前天", dt.date(2026, 12, 1)),
                               ("-7", dt.date(2026, 11, 26)), (" 2026-11-30 ", dt.date(2026, 11, 30))):
            self.assertEqual(pr.parse_day(text, today), expected, text)
        with self.assertRaises(ValueError):
            pr.parse_day("tomorrow", today)

    def test_load_series_info(self):
        self.assertEqual(pr.load_series_info(FakeApi(), SERIES), (300, 0, 2500))
        self.assertEqual(pr.load_series_info(FakeApi(interval=7 * 60, rebate_bps=0), SERIES), (420, MIDNIGHT % 420, 0))
        with self.assertRaises(ValueError):
            pr.load_series_info(FakeApi(), "missing")
        with self.assertRaises(ValueError):
            pr.load_series_info(FakeApi(interval=0), SERIES)


class RunTests(unittest.TestCase):
    NOW = dt.datetime.fromtimestamp(MIDNIGHT + 20 * 60, UTC)       # 北京时间 12-03 00:20

    def setUp(self):
        self.cache = pr.Cache(":memory:")
        self.addCleanup(self.cache.close)

    def run_cli(self, argv, api, now=None):
        args = pr.build_parser().parse_args(argv + ["--tz", "UTC+8"])
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pr.run(args, client=api, now=now or self.NOW, cache=self.cache)
        return code, out.getvalue(), err.getvalue()

    def today_api(self, **kwargs):
        """00:20 时: 00:00 和 00:05 两轮已结算, 00:10 那轮结束了但还没结算, 00:15 那轮还没结束。"""
        rounds = {
            slug_of(MIDNIGHT): simple_round(MIDNIGHT, "Up", 1),                                      # ME +48
            slug_of(MIDNIGHT + 300): [taker_buy(make_market(2, MIDNIGHT + 300, "Down"), ME, UP, 100, "0.5"),
                                      taker_buy(make_market(2, MIDNIGHT + 300, "Down"), ME2, DOWN, 10, "0.5",
                                                maker=OTHER2)],                                      # ME -50, ME2 +4.8
            slug_of(MIDNIGHT + 600): simple_round(MIDNIGHT + 600, None, 3),
            slug_of(MIDNIGHT + 900): simple_round(MIDNIGHT + 900, "Up", 4),                          # 不该被请求
        }
        return FakeApi(rounds=rounds, names={ME: "alice", OTHER: "bob"}, **kwargs)

    def test_today_ranking_and_cache_reuse(self):
        api = self.today_api()
        code, out, err = self.run_cli(["--losers", "-a", f"{ME},{'0x' + 'ee' * 20}"], api)
        self.assertEqual(code, 0)
        self.assertEqual(sorted(params["categoryId"] for path, params in api.calls if path == "/orders/matches"),
                         [slug_of(MIDNIGHT), slug_of(MIDNIGHT + 300), slug_of(MIDNIGHT + 600)])
        self.assertIn("日期: 2026-12-03", out)
        self.assertIn("已结算 2 / 288 轮(统计到 12-03 00:05 开始的那一轮)", out)
        self.assertIn("参与地址 4 个: 盈利 2 / 亏损 2", out)
        self.assertIn("市场成交额 105.00", out)
        self.assertIn("[注意] 有 286 轮还没结束或尚未结算, 未计入", out)
        self.assertIn("需要拉取 3 轮(已缓存 0 轮)", err)
        lines = out.split("\n")
        top = lines[lines.index("盈利榜 Top 4") + 3:lines.index("盈利榜 Top 4") + 7]
        # ME2: 花 5 买到 9.8 份 Down, Down 胜 -> +4.8
        # OTHER: 第一轮 -49.5; 第二轮收 50, 欠的 100 份 Up 和返佣的 0.5 份 Up 都归零 -> +50
        # ME: +48 - 50;  OTHER2: 收 5, 欠 10 份 Down(-10), 返佣 0.05 份 Down -> -4.95
        self.assertEqual([line.split()[1] for line in top], [ME2, OTHER, ME, OTHER2])
        self.assertEqual([line.split()[2] for line in top], ["-", "bob", "alice", "-"])
        self.assertEqual([line.split()[3] for line in top], ["+4.80", "+0.50", "-2.00", "-4.95"])
        header = lines[lines.index("盈利榜 Top 4") + 1].split()
        self.assertEqual(header[6:9], ["成交额", "买入额", "卖出额"])
        # 成交额 / 买入额 / 卖出额: ME2 只买了 5; OTHER 两轮各挂单卖出 50; ME 两轮各买 50; OTHER2 挂单卖出 5
        self.assertEqual([line.split()[6:9] for line in top],
                         [["5.00", "5.00", "0.00"], ["100.00", "0.00", "100.00"],
                          ["100.00", "100.00", "0.00"], ["5.00", "0.00", "5.00"]])
        self.assertIn("亏损榜 Top 2", out)
        self.assertIn("指定地址", out)
        self.assertIn(f"{'0x' + 'ee' * 20}: 所选日期在已结算的轮次里没有成交", out)

        # 第二次运行: 已结算的两轮直接读缓存, 只重新拉还没结算的那一轮; 昵称也不再查
        api2 = self.today_api()
        code, out2, err2 = self.run_cli(["--losers", "-a", ME], api2)
        self.assertEqual([params["categoryId"] for path, params in api2.calls if path == "/orders/matches"],
                         [slug_of(MIDNIGHT + 600)])
        self.assertEqual(api2.count("/series/"), 0)
        self.assertEqual(api2.count("/account/"), 0)
        self.assertIn("需要拉取 1 轮(已缓存 2 轮)", err2)
        self.assertIn("+4.80", out2)
        self.assertIn("alice", out2)

    def test_later_run_picks_up_newly_settled_rounds(self):
        self.run_cli([], self.today_api())
        api = self.today_api()
        api.rounds[slug_of(MIDNIGHT + 600)] = simple_round(MIDNIGHT + 600, "Up", 3)      # 现在结算了
        later = dt.datetime.fromtimestamp(MIDNIGHT + 26 * 60, UTC)
        _, out, _ = self.run_cli([], api, now=later)
        self.assertIn("已结算 4 / 288 轮", out)
        fetched = sorted(params["categoryId"] for path, params in api.calls if path == "/orders/matches")
        self.assertEqual(fetched, [slug_of(MIDNIGHT + 600), slug_of(MIDNIGHT + 900)])

    def test_yesterday_missing_rounds_are_remembered(self):
        api = FakeApi(rounds={slug_of(MIDNIGHT - 86400): simple_round(MIDNIGHT - 86400)})
        _, out, _ = self.run_cli(["--date", "yesterday", "--workers", "4"], api)
        self.assertEqual(api.count("/orders/matches"), 288)
        self.assertIn("日期: 2026-12-02", out)
        self.assertIn("已结算 1 / 1 轮", out)                 # 其余 287 个时间点没有轮次, 不算在总数里
        self.assertNotIn("[注意]", out)
        api2 = FakeApi()
        _, out2, _ = self.run_cli(["--date", "昨天"], api2)
        # 结束超过 1 小时还查不到的轮次已记入缓存; 只有最近 1 小时内的 8 个时间点会再查一次
        self.assertEqual(api2.count("/orders/matches"), 8)
        self.assertIn("已结算 1 / 1 轮", out2)

    def test_multi_day_board(self):
        api = FakeApi(rounds={slug_of(MIDNIGHT - 86400): simple_round(MIDNIGHT - 86400),
                              slug_of(MIDNIGHT): simple_round(MIDNIGHT)})
        _, out, _ = self.run_cli(["--days", "2", "--json", "--quiet"], api)
        data = json.loads(out)
        self.assertEqual(data["days"], ["2026-12-02", "2026-12-03"])
        self.assertEqual(data["settledRounds"], 2)
        self.assertEqual(data["ranking"][0]["address"], ME)
        self.assertEqual(data["ranking"][0]["pnl"], 96.0)
        self.assertEqual(data["ranking"][0]["rounds"], 2)

    def test_json_and_csv(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "rank.csv")
            _, out, _ = self.run_cli(["--json", "--top", "2", "--csv", path, "--quiet"], self.today_api())
            data = json.loads(out)
            self.assertEqual((data["accounts"], data["settledRounds"], data["totalRounds"]), (4, 2, 288))
            self.assertEqual(len(data["ranking"]), 2)
            self.assertEqual((data["ranking"][0]["address"], data["ranking"][0]["pnl"]), (ME2, 4.8))
            self.assertIsNone(data["ranking"][0]["name"])          # 查不到昵称
            self.assertEqual(data["marketVolume"], 105.0)
            self.assertEqual((data["ranking"][0]["buyVolume"], data["ranking"][0]["sellVolume"]), (5.0, 0.0))
            with open(path, encoding="utf-8-sig", newline="") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual([row["address"] for row in rows], [ME2, OTHER, ME, OTHER2])     # CSV 里是全部地址
            self.assertEqual([row["name"] for row in rows], ["", "bob", "", ""])           # 昵称只查榜上显示的那几个
            self.assertEqual(rows[2]["pnl"], "-2.0")
            self.assertEqual(rows[2]["rounds"], "2")
            self.assertEqual((rows[1]["volume"], rows[1]["buyVolume"], rows[1]["sellVolume"]), ("100.0", "0.0", "100.0"))
        _, out, _ = self.run_cli(["--json", "--all", "--top", "1", "--quiet"], self.today_api())
        self.assertEqual(len(json.loads(out)["ranking"]), 4)

    def test_offline_mode(self):
        with self.assertRaises(ValueError):
            self.run_cli(["--offline"], None)                      # 缓存里连系列信息都没有
        self.run_cli(["--quiet"], self.today_api())
        api = FakeApi()
        _, out, _ = self.run_cli(["--offline"], api)
        self.assertEqual(api.calls, [])
        self.assertIn("已结算 2 / 288 轮", out)
        self.assertIn("[注意] 有 1 轮不在缓存里(离线模式), 未计入", out)

    def test_cached_day_needs_no_api_key(self):
        yesterday = MIDNIGHT - 86400
        for start in pr.day_slots(dt.date(2026, 12, 2), CST, 300):
            state = pr.SETTLED if start == yesterday else pr.MISSING
            stats = {ME: rec(usd(48), fees=usd(1), fills=1, buy_a=usd(50))} if start == yesterday else {}
            self.cache.save_round(pr.RoundResult(SERIES, start, state, 1, "Up", 1, stats), 1)
        self.cache.save_series_info(SERIES, 300, 0, 2500, self.NOW.timestamp())
        saved = os.environ.pop("PREDICT_API_KEY", None)
        try:
            code, out, _ = self.run_cli(["--date", "yesterday"], None)
            self.assertEqual(code, 0)
            self.assertIn("+48.00", out)
            with self.assertRaises(ValueError) as caught:          # 今天还有没缓存的轮次, 就必须有 Key 了
                self.run_cli([], None)
            self.assertIn("PREDICT_API_KEY", str(caught.exception))
        finally:
            if saved is not None:
                os.environ["PREDICT_API_KEY"] = saved

    def test_sync_rounds_reports_progress_and_can_be_stopped(self):
        api = self.today_api(fail={slug_of(MIDNIGHT + 900): 500})
        starts = [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600, MIDNIGHT + 900, MIDNIGHT + 1200]
        seen = []
        report = pr.sync_rounds(self.cache, api, SERIES, starts, 300, RATE, MIDNIGHT + 1700, workers=2,
                                progress=lambda done, total: seen.append((done, total)))
        # 两轮已结算, 一轮没结算, 一轮拉取失败, 最后一轮查不到(结束还不到 1 小时, 先不记为不存在)
        self.assertEqual((report.fetched, report.open, report.failed, report.absent), (2, 1, 1, 1))
        self.assertEqual(seen, [(index, 5) for index in range(1, 6)])
        self.assertEqual(self.cache.cached_starts(SERIES, starts), {MIDNIGHT, MIDNIGHT + 300})
        self.assertEqual(self.cache.load_rounds(SERIES, [MIDNIGHT])[MIDNIGHT].meta["win"], 0)
        self.assertEqual(pr.sync_rounds(self.cache, api, SERIES, [], 300, RATE, 0).fetched, 0)
        # 结束超过 1 小时还查不到 -> 记为不存在
        pr.sync_rounds(self.cache, self.today_api(), SERIES, [MIDNIGHT + 1200], 300, RATE, MIDNIGHT + 1500 + 3600)
        self.assertEqual(self.cache.load_rounds(SERIES, [MIDNIGHT + 1200])[MIDNIGHT + 1200].state, pr.MISSING)
        stop = threading.Event()
        stop.set()
        with self.assertRaises(pr.Cancelled):
            pr.sync_rounds(pr.Cache(":memory:"), self.today_api(), SERIES, starts, 300, RATE, MIDNIGHT + 1700, stop=stop)

    def test_refresh_refetches_everything(self):
        self.run_cli(["--quiet"], self.today_api())
        api = self.today_api()
        api.rounds[slug_of(MIDNIGHT)] = [taker_buy(make_market(1, MIDNIGHT, "Up"), ME, UP, 200, "0.5")]
        _, out, _ = self.run_cli(["--refresh", "--json", "--all", "--quiet"], api)
        self.assertEqual(api.count("/orders/matches"), 3)
        self.assertEqual(api.count("/series/"), 2)
        ranking = {row["address"]: row["pnl"] for row in json.loads(out)["ranking"]}
        self.assertEqual(ranking[ME], 46.0)                        # 196 - 100 - 50

    def test_failed_round_is_reported_and_retried_next_time(self):
        api = self.today_api(fail={slug_of(MIDNIGHT + 300): 500})
        _, out, err = self.run_cli([], api)
        self.assertIn("已结算 1 / 288 轮", out)
        self.assertIn("[注意] 有 1 轮拉取失败, 未计入, 重新运行会再试", out)
        self.assertIn("拉取失败", err)
        _, out, _ = self.run_cli([], self.today_api())
        self.assertIn("已结算 2 / 288 轮", out)

    def test_auth_error_aborts(self):
        api = self.today_api(fail={slug_of(MIDNIGHT): 401})
        with self.assertRaises(pp.ApiError) as caught:
            self.run_cli([], api)
        self.assertEqual(caught.exception.status, 401)

    def test_no_names_option_and_rebate_override(self):
        api = self.today_api()
        _, out, _ = self.run_cli(["--no-names", "--maker-rebate-bps", "0", "--json", "--all", "--quiet"], api)
        self.assertEqual(api.count("/account/"), 0)
        ranking = {row["address"]: row for row in json.loads(out)["ranking"]}
        self.assertEqual(ranking[OTHER]["pnl"], 0.0)               # 没有返佣: -50 + 50
        self.assertEqual(ranking[OTHER]["rebates"], 0.0)
        self.assertIsNone(ranking[OTHER]["name"])

    def test_empty_day_and_argument_errors(self):
        _, out, _ = self.run_cli(["--date", "2026-12-04"], FakeApi())      # 明天: 一轮都没开始
        self.assertIn("所选日期还没有已结算的轮次。", out)
        for argv in (["--days", "0"], ["--top", "0"], ["--workers", "0"], ["--series", "a,b"],
                     ["--date", "someday"], ["-a", "0x12"], ["--series", "missing", "--refresh"]):
            with self.assertRaises(ValueError, msg=str(argv)):
                self.run_cli(argv, FakeApi())

    def test_main_reports_errors(self):
        saved = os.environ.pop("PREDICT_API_KEY", None)
        cwd = os.getcwd()
        err = io.StringIO()
        try:
            with tempfile.TemporaryDirectory() as folder:
                os.chdir(folder)                                   # 避免读到真实的 .env
                with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                    code = pr.main(["--cache-dir", os.path.join(folder, "c")])
                self.assertTrue(os.path.exists(os.path.join(folder, "c", "predict_rank.sqlite3")))
        finally:
            os.chdir(cwd)
            if saved is not None:
                os.environ["PREDICT_API_KEY"] = saved
        self.assertEqual(code, 2)
        self.assertIn("PREDICT_API_KEY", err.getvalue())


if __name__ == "__main__":
    unittest.main()
