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


def simple_round(start, winner="Up", market_id=1):
    """ME 吃单买 100 份 Up @0.50(手续费 2 份), 对手 OTHER 挂单卖出。"""
    return [taker_buy(make_market(market_id, start, winner), ME, UP, 100, "0.5")]


class FakeApi:
    """按 predict_rank 用到的接口伪造的客户端(线程安全)。"""

    def __init__(self, rounds=None, categories=None, names=None, interval=300, rebate_bps=2500, fail=None):
        self.rounds = rounds or {}            # slug -> 成交事件列表
        self.categories = categories or {}    # slug -> 分类(没有成交的轮次用)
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
        raise AssertionError(f"unexpected request {path}")

    def paginate(self, path, params=None, page_size=150, on_page=None):
        with self.lock:
            self.calls.append((path, dict(params or {})))
        assert path == "/orders/matches", path
        slug = params["categoryId"]
        if slug in self.fail:
            raise pp.ApiError(self.fail[slug], "boom")
        return iter(list(self.rounds.get(slug, [])))


class SettleTests(unittest.TestCase):
    def fetch(self, events, start=MIDNIGHT, **kwargs):
        api = FakeApi(rounds={slug_of(start): events}, **kwargs)
        return pr.fetch_round(api, SERIES, start, RATE)

    def test_every_signer_gets_its_own_pnl(self):
        market = make_market(7, MIDNIGHT, "Up")
        events = [
            taker_buy(market, ME, UP, 100, "0.5"),                                       # 对手 OTHER 卖出
            make_match(market, leg(ME2, "buy", UP, 100, "0.6", D("0.02") * D("0.4") * 100 / D("0.6")),
                       [leg(OTHER2, "buy", DOWN, 100, "0.4")]),                          # 互补撮合
        ]
        result = self.fetch(events)
        self.assertEqual((result.state, result.result, result.market_id, result.events), (pr.SETTLED, "Up", 7, 2))
        self.assertEqual(set(result.stats), {ME, OTHER, ME2, OTHER2})
        self.assertEqual(result.slug, slug_of(MIDNIGHT))
        # 每个地址的数据依次是: 盈亏, 成交额, 挂单成交额, 手续费, 返佣, 成交笔数, 买入额, 卖出额
        # ME: 花 50 买到 98 份 Up, Up 胜 -> +48; 成交额 50 全是买入, 手续费 2 份 × 0.5 = 1
        self.assertEqual(result.stats[ME], [usd(48), usd(50), 0, usd(1), 0, 1, usd(50), 0])
        # OTHER: 收 50, 欠 100 份 Up(结算 -100), 外加 0.5 份 Up 返佣 -> -49.5; 全部是挂单卖出
        self.assertEqual(result.stats[OTHER], [usd("-49.5"), usd(50), usd(50), 0, usd("0.25"), 1, 0, usd(50)])
        # ME2: 花 60 买 100 份 Up, 手续费 1.333333 份 -> 100 - 1.333333 - 60
        self.assertEqual(result.stats[ME2][0], usd("38.666667"))
        self.assertEqual(result.stats[ME2][6:], [usd(60), 0])
        # OTHER2: 花 40 买的 Down 归零, 拿到 0.333333 份 Up 返佣; 互补撮合里挂单方也是买入
        self.assertEqual(result.stats[OTHER2][0], usd("-39.666667"))
        self.assertEqual(result.stats[OTHER2][2], usd(40))
        self.assertEqual(result.stats[OTHER2][6:], [usd(40), 0])

    def test_buying_and_selling_within_a_round(self):
        market = make_market(7, MIDNIGHT, "Down")
        events = [   # 成交按时间倒序: ME 先以 0.50 买入 100 份 Up, 到期前以 0.60 卖掉其中 98 份(手里就这么多)
            make_match(market, leg(ME, "sell", UP, 98, "0.6", D("0.02") * D("0.4") * 98),
                       [leg(OTHER2, "buy", UP, 98, "0.6")]),
            taker_buy(market, ME, UP, 100, "0.5"),
        ]
        result = self.fetch(events)
        pnl, volume, maker_volume, fees, rebates, fills, buy, sell = result.stats[ME]
        # 买入花 50; 卖出成交 58.8, 扣 0.784 USDT 手续费; 到期时已清仓, Up 输了也不影响
        self.assertEqual((buy, sell, volume), (usd(50), usd("58.8"), usd("108.8")))
        self.assertEqual(pnl, usd("58.8") - usd("0.784") - usd(50))
        self.assertEqual((fees, fills, maker_volume), (usd(1) + usd("0.784"), 2, 0))
        self.assertEqual(result.stats[OTHER][6:], [0, usd(50)])           # 只卖出
        self.assertEqual(result.stats[OTHER2][6:], [usd("58.8"), 0])      # 只买入
        for values in result.stats.values():
            self.assertEqual(values[6] + values[7], values[1])            # 买入额 + 卖出额 = 成交额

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
        self.assertEqual(result.stats[OTHER], [0, usd(50), usd(50), 0, 0, 1, 0, usd(50)])   # 收 50, 欠 100 份 × 0.5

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
        self.assertEqual(result.stats[ME][5], 1)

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


class CacheTests(unittest.TestCase):
    def setUp(self):
        self.cache = pr.Cache(":memory:")
        self.addCleanup(self.cache.close)

    def test_round_trip(self):
        result = pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 3, {ME: [1, 2, 3, 4, 5, 6, 2, 0], OTHER: [-1, 2, 2, 0, 0, 1, 0, 2]})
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
        self.cache.delete_rounds(SERIES, [MIDNIGHT])
        self.assertEqual(self.cache.cached_starts(SERIES, starts), {MIDNIGHT + 300})

    def test_saving_again_replaces_and_old_versions_are_ignored(self):
        self.cache.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 1, {ME: [1, 1, 1, 1, 1, 1, 1, 0]}), 1)
        self.cache.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 2, {ME: [2, 2, 2, 2, 2, 2, 2, 0]}), 2)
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

    def test_file_cache_persists(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "nested", "rank.sqlite3")
            first = pr.Cache(path)
            stats = {ME: [5, 1, 0, 0, 0, 1, 1, 0]}
            first.save_round(pr.RoundResult(SERIES, MIDNIGHT, pr.SETTLED, 7, "Up", 1, stats), 1)
            first.save_round(pr.RoundResult(SERIES, MIDNIGHT + 300, pr.SETTLED, 8, "Up", 1, stats), 1)
            first.db.execute("UPDATE rounds SET version = ? WHERE start = ?", (pr.CACHE_VERSION - 1, MIDNIGHT + 300))
            first.db.commit()
            first.close()
            second = pr.Cache(path)
            self.assertEqual(second.load_rounds(SERIES, [MIDNIGHT])[MIDNIGHT].stats, stats)
            # 旧版本算的轮次缺字段, 打开缓存时直接清掉, 之后会重新拉取
            self.assertEqual(second.db.execute("SELECT start FROM rounds").fetchall(), [(MIDNIGHT,)])
            second.close()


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
                ME: [usd(10), usd(100), usd(40), usd(2), usd(1), 3, usd(70), usd(30)],
                OTHER: [usd(-12), usd(100), usd(60), 0, 0, 3, usd(100), 0]}),
            pr.RoundResult(SERIES, 2, pr.SETTLED, stats={
                ME.upper().replace("0X", "0x"): [usd(-4), usd(50), 0, usd(1), 0, 1, usd(10), usd(40)],
                ME2: [usd(6), usd(20), 0, 0, 0, 1, usd(20), 0],
                OTHER2: [0, usd(5), 0, 0, 0, 1, 0, usd(5)]}),
            pr.RoundResult(SERIES, 3, pr.OPEN, stats={ME: [usd(999), 0, 0, 0, 0, 1, 0, 0]}),     # 未结算的不计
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
        ranking = pr.rank_traders(traders)
        # 盈亏相同(ME 与 ME2 都是 +6)时成交额大的在前
        self.assertEqual([t.address for t in ranking], [ME, ME2, OTHER2, OTHER])
        empty = pr.Trader("0x")
        self.assertIsNone(empty.win_rate)
        self.assertIsNone(empty.margin)
        self.assertIsNone(empty.maker_share)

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
            stats = {ME: [usd(48), usd(50), 0, usd(1), 0, 1, usd(50), 0]} if start == yesterday else {}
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
