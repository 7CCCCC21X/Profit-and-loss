# -*- coding: utf-8 -*-
"""predict_web.py 的单元测试。全部使用虚构的地址和数据, 不访问外网(网页服务只在本机回环地址上起)。

运行:  python3 -m unittest discover -s tests -v
"""

import base64
import datetime as dt
import gzip
import http.client
import json
import os
import shutil
import subprocess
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
import predict_web as pw  # noqa: E402
from test_predict_pnl import (  # noqa: E402
    CST, DOWN, ME, ME2, MIDNIGHT, OTHER, OTHER2, SERIES, UP, UTC, leg, make_market, make_match, taker_buy,
)
from test_predict_rank import RATE, FakeApi, slug_of, usd  # noqa: E402

DAY = dt.date(2026, 12, 3)          # MIDNIGHT 是北京时间这一天的 00:00
STRANGER = "0x" + "e5" * 20
ROW = {name: index for index, name in enumerate(pw.ROW_FIELDS)}
ROUND = {name: index for index, name in enumerate(pw.ROUND_FIELDS)}
RECORD = {name: index for index, name in enumerate(pw.RECORD_FIELDS)}


def iso(moment: float) -> str:
    return dt.datetime.fromtimestamp(moment, UTC).strftime("%Y-%m-%dT%H:%M:%S.000Z")


class Clock:
    def __init__(self, now: float) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


def round_events(start, winner="Up", buyer=ME, outcome=UP, shares=100, price="0.5", market_id=None, second=60):
    """一轮里只有一笔成交: buyer 吃单买入, 对手 OTHER 挂单卖出。"""
    market = make_market(market_id or 1000 + (start - MIDNIGHT) // 300, start, winner)
    return [taker_buy(market, buyer, outcome, shares, price, at=iso(start + second))]


def settle(cache, start, events=None, interval=300, **kwargs):
    """像真的拉取那样把一轮算出来存进缓存。"""
    events = round_events(start, **kwargs) if events is None else events
    result = pr.fetch_round(FakeApi(rounds={slug_of(start): events}), SERIES, start, RATE, interval=interval)
    cache.save_round(result, start + interval + 60)
    return result


class WebCase(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.mkdtemp(prefix="predict-web-test-")
        self.addCleanup(shutil.rmtree, self.folder, ignore_errors=True)
        self.cache = pr.Cache(os.path.join(self.folder, "cache.sqlite3"))
        self.addCleanup(self.cache.close)
        self.clock = Clock(MIDNIGHT + 12 * 3600)        # 北京时间 12 月 3 日中午

    def engine(self, interval=300):
        return pw.Engine(self.cache, SERIES, CST, interval, 0, self.clock)

    def day(self, engine=None, day=DAY):
        return (engine or self.engine()).day_data(day)


# --------------------------------------------------------------------------- #
# 数据
# --------------------------------------------------------------------------- #
class EngineTests(WebCase):
    def test_day_payload_has_every_address_and_round(self):
        settle(self.cache, MIDNIGHT, winner="Up")                    # ME 买 Up 赢了
        settle(self.cache, MIDNIGHT + 300, winner="Down")            # ME 买 Up 输了
        settle(self.cache, MIDNIGHT + 600, winner="Up", buyer=ME2, outcome=DOWN, price="0.4")
        data = self.day()
        self.assertEqual((data["date"], data["utcOffset"], data["interval"], data["first"], data["slots"]),
                         ("2026-12-03", 8 * 3600, 300, MIDNIGHT, 288))
        self.assertEqual((data["settled"], data["missing"], data["complete"]), (3, [], False))
        self.assertEqual(tuple(data["fields"]), pw.ROW_FIELDS)
        self.assertEqual(tuple(data["roundFields"]), pw.ROUND_FIELDS)

        rows = {row[0]: row for row in data["rows"]}
        self.assertEqual(set(rows), {ME, ME2, OTHER})
        me = rows[ME]
        self.assertEqual(me[ROW["pnl"]], usd(48) - usd(50))           # 一轮 +48, 一轮 -50
        self.assertEqual((me[ROW["rounds"]], me[ROW["wins"]], me[ROW["losses"]]), (2, 1, 1))
        self.assertEqual((me[ROW["dir_rounds"]], me[ROW["dir_wins"]]), (2, 1))
        self.assertEqual(me[ROW["gain"]], usd(48))
        self.assertEqual((me[ROW["buy_a"]], me[ROW["buy_shares_a"]]), (usd(100), usd(200)))
        self.assertEqual(me[ROW["buy_p2"]], usd(100))                 # 都是开盘后第 60 秒买的 = 第 2 段
        self.assertEqual(me[ROW["last"]], MIDNIGHT + 300)
        self.assertEqual(rows[ME2][ROW["buy_b"]], usd(40))
        # 排序: 净盈亏从高到低
        self.assertEqual([row[ROW["pnl"]] for row in data["rows"]], sorted((row[ROW["pnl"]] for row in data["rows"]), reverse=True))

        rounds = {row[0]: row for row in data["rounds"]}
        self.assertEqual(sorted(rounds), [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600])
        first = rounds[MIDNIGHT]
        self.assertEqual((first[ROUND["win"]], first[ROUND["startPrice"]], first[ROUND["endPrice"]]), (0, 100000.5, 100100.5))
        self.assertEqual((first[ROUND["volume"]], first[ROUND["accounts"]], first[ROUND["events"]]), (usd(50), 2, 1))
        self.assertEqual((first[ROUND["best"]], first[ROUND["bestPnl"]]), (ME, usd(48)))
        self.assertEqual(first[ROUND["worst"]], OTHER)
        self.assertEqual(len(first[ROUND["path"]]), pr.PATH_BUCKETS)
        self.assertEqual(first[ROUND["path"]][3], 0.5)                # 第 60 秒落在十等分的第 3 格
        self.assertEqual(rounds[MIDNIGHT + 300][ROUND["win"]], 1)

    def test_new_rounds_are_added_without_recounting_the_day(self):
        engine = self.engine()
        settle(self.cache, MIDNIGHT)
        first_signature, _ = engine.day_payload(DAY)
        seen = []
        original = self.cache.raw_rounds
        self.cache.raw_rounds = lambda series, starts, with_data=True: (seen.append(list(starts)) if with_data else None) or original(series, starts, with_data)
        self.assertEqual(engine.day_payload(DAY)[0], first_signature)      # 没有新数据: 直接用上次的结果
        self.assertEqual(seen, [])

        settle(self.cache, MIDNIGHT + 300)
        signature, payload = engine.day_payload(DAY)
        self.assertNotEqual(signature, first_signature)
        self.assertEqual(seen, [[MIDNIGHT + 300]])                          # 只读了新结算的那一轮
        data = json.loads(gzip.decompress(payload))
        self.assertEqual(data["settled"], 2)
        self.assertEqual({row[0]: row[ROW["rounds"]] for row in data["rows"]}, {ME: 2, OTHER: 2})

    def test_complete_day_is_stored_and_served_from_the_cache(self):
        engine = self.engine(interval=3600)                                 # 一小时一轮, 一天 24 轮
        starts = [MIDNIGHT + hour * 3600 for hour in range(24)]
        for start in starts[:-1]:
            settle(self.cache, start, interval=3600)
        self.assertFalse(engine.day_data(DAY)["complete"])
        self.assertIsNone(self.cache.get_day(SERIES, starts[0], starts[-1]))
        missing = pr.RoundResult(SERIES, starts[-1], pr.MISSING)            # 最后一轮没开出来
        self.cache.save_round(missing, starts[-1] + 7200)

        signature, payload = engine.day_payload(DAY)
        data = json.loads(gzip.decompress(payload))
        self.assertEqual((data["settled"], data["missing"], data["complete"]), (23, [starts[-1]], True))
        self.assertEqual(self.cache.get_day(SERIES, starts[0], starts[-1]), (signature, payload))
        self.assertTrue(engine.day_info(DAY)["complete"])

        fresh = self.engine(interval=3600)                                  # 重启以后: 不用再算
        fresh._render_day = lambda *args: self.fail("收齐的日期不应当重算")
        self.assertEqual(fresh.day_payload(DAY), (signature, payload))

        self.cache.delete_rounds(SERIES, [starts[0]])                       # 缓存变了: 存下来的汇总作废
        again = self.engine(interval=3600).day_data(DAY)
        self.assertEqual((again["settled"], again["complete"]), (22, False))

    def test_rounds_fetched_again_replace_what_was_counted(self):
        engine = self.engine()
        settle(self.cache, MIDNIGHT, winner="Up")
        self.cache.save_round(pr.RoundResult(SERIES, MIDNIGHT + 300, pr.MISSING), MIDNIGHT + 4000)   # 当时没查到这一轮
        before = engine.day_data(DAY)
        self.assertEqual((before["settled"], before["missing"]), (1, [MIDNIGHT + 300]))
        self.assertEqual(engine.address_days(DAY, [ME])[ME.lower()][0][RECORD["pnl"]], usd(48))

        settle(self.cache, MIDNIGHT + 300, winner="Up")              # 后来查到了(比如另开窗口跑了 --refresh)
        settle(self.cache, MIDNIGHT, winner="Down")                  # 第一轮重拉以后结果也不一样了
        after = engine.day_data(DAY)
        self.assertNotEqual(after["signature"], before["signature"])
        self.assertEqual(after["signature"], engine.day_info(DAY)["signature"])
        self.assertEqual((after["settled"], after["missing"]), (2, []))
        me = {row[0]: row for row in after["rows"]}[ME]
        self.assertEqual((me[ROW["pnl"]], me[ROW["rounds"]]), (usd(48) - usd(50), 2))     # 没有把旧的那份也算进去
        self.assertEqual([row[RECORD["pnl"]] for row in engine.address_days(DAY, [ME])[ME.lower()]], [-usd(50), usd(48)])
        self.assertEqual(after, self.engine().day_data(DAY))         # 和重启后从头算的一样

    def test_day_without_data_is_empty_not_an_error(self):
        data = self.day(day=dt.date(2026, 11, 20))
        self.assertEqual((data["settled"], data["rows"], data["rounds"], data["complete"]), (0, [], [], False))

    def test_day_info_counts_rounds_that_have_ended(self):
        engine = self.engine()
        settle(self.cache, MIDNIGHT)
        info = engine.day_info(DAY)
        self.assertEqual((info["total"], info["settled"], info["missing"], info["ended"], info["complete"]), (288, 1, 0, 144, False))
        self.clock.now = MIDNIGHT + 299
        self.assertEqual(engine.day_info(DAY)["ended"], 0)
        self.clock.now = MIDNIGHT + 300
        self.assertEqual(engine.day_info(DAY)["ended"], 1)
        self.assertEqual(engine.round_start(MIDNIGHT + 299), MIDNIGHT)
        self.assertEqual(engine.round_start(MIDNIGHT + 300), MIDNIGHT + 300)

    def test_available_days_run_from_the_first_cached_day_to_today(self):
        engine = self.engine()
        self.assertEqual(engine.available_days(), [DAY])
        settle(self.cache, MIDNIGHT - 2 * 86400)
        self.assertEqual(engine.available_days(), [DAY - dt.timedelta(days=2), DAY - dt.timedelta(days=1), DAY])
        self.assertEqual(engine.available_days(limit=2), [DAY - dt.timedelta(days=1), DAY])

    def test_address_days_lists_each_round_and_picks_up_new_ones(self):
        engine = self.engine()
        settle(self.cache, MIDNIGHT, winner="Up")
        settle(self.cache, MIDNIGHT + 600, winner="Down")
        settle(self.cache, MIDNIGHT + 900, buyer=ME2)
        found = engine.address_days(DAY, [ME.upper().replace("0X", "0x"), STRANGER])
        self.assertEqual(set(found), {ME.lower(), STRANGER.lower()})
        self.assertEqual(found[STRANGER.lower()], [])
        rows = found[ME.lower()]
        self.assertEqual([row[RECORD["start"]] for row in rows], [MIDNIGHT, MIDNIGHT + 600])
        self.assertEqual([row[RECORD["pnl"]] for row in rows], [usd(48), -usd(50)])
        self.assertEqual((rows[0][RECORD["t_first"]], rows[0][RECORD["buy_p2"]]), (60, usd(50)))
        self.assertEqual(len(rows[0]), len(pw.RECORD_FIELDS))

        seen = []
        original = self.cache.raw_rounds
        self.cache.raw_rounds = lambda series, starts, with_data=True: (seen.append(list(starts)) if with_data else None) or original(series, starts, with_data)
        self.assertEqual(engine.address_days(DAY, [ME])[ME.lower()], rows)
        self.assertEqual(seen, [])                                          # 查过的轮次不再读

        settle(self.cache, MIDNIGHT + 1200)
        again = engine.address_days(DAY, [ME])[ME.lower()]
        self.assertEqual([row[0] for row in again], [MIDNIGHT, MIDNIGHT + 600, MIDNIGHT + 1200])
        self.assertEqual(seen, [[MIDNIGHT + 1200]])

    def test_address_days_recovers_when_the_cache_was_cleared(self):
        engine = self.engine()
        settle(self.cache, MIDNIGHT)
        settle(self.cache, MIDNIGHT + 300)
        self.assertEqual(len(engine.address_days(DAY, [ME])[ME.lower()]), 2)
        self.cache.delete_rounds(SERIES, [MIDNIGHT])
        self.assertEqual([row[0] for row in engine.address_days(DAY, [ME])[ME.lower()]], [MIDNIGHT + 300])

    def test_round_detail(self):
        engine = self.engine()
        settle(self.cache, MIDNIGHT, winner="Down")
        detail = engine.round_detail(MIDNIGHT)
        self.assertEqual((detail["start"], detail["date"], detail["utcOffset"], detail["result"]), (MIDNIGHT, "2026-12-03", 28800, "Down"))
        self.assertEqual(tuple(detail["fields"]), ("address",) + pr.FIELDS)
        self.assertEqual([row[0] for row in detail["rows"]], [OTHER, ME])           # 按盈亏从高到低
        self.assertEqual(detail["rows"][1][1], -usd(50))
        self.assertEqual(detail["meta"]["win"], 1)
        self.assertFalse(detail["partial"])
        self.assertEqual(engine.round_win(MIDNIGHT), 1)
        self.assertIsNone(engine.round_win(MIDNIGHT + 300))
        with self.assertRaises(pw.NotFound):
            engine.round_detail(MIDNIGHT + 300)

    def test_top_addresses_are_the_recent_winners(self):
        engine = self.engine()
        for index in range(3):                                              # ME 赢三轮, ME2 只赢一轮
            settle(self.cache, MIDNIGHT + index * 300)
        settle(self.cache, MIDNIGHT + 900, buyer=ME2)
        settle(self.cache, MIDNIGHT - 86400)                                # 昨天 ME 还赢了一轮
        days = [DAY - dt.timedelta(days=1), DAY]
        top = engine.top_addresses(days, count=5, min_rounds=3)
        self.assertEqual(top, [{"address": ME, "pnl": usd(48) * 4, "rounds": 4}])   # 轮数不够的、亏钱的都不算
        self.assertEqual([item["address"] for item in engine.top_addresses(days, count=5, min_rounds=1)], [ME, ME2])
        self.assertEqual(engine.top_addresses(days, count=1, min_rounds=1)[0]["address"], ME)


# --------------------------------------------------------------------------- #
# 观察列表
# --------------------------------------------------------------------------- #
class WatchlistTests(WebCase):
    def test_items_are_cleaned_and_saved(self):
        path = os.path.join(self.folder, "sub", "watchlist.json")
        watch = pw.Watchlist(path)
        self.assertEqual(watch.get(), [])
        saved = watch.replace([
            {"address": ME, "label": "  做市   商 A ", "note": " 尾盘才进 \n", "addedAt": 123, "extra": "丢掉"},
            {"address": ME.upper().replace("0X", "0x"), "label": "重复的"},
            {"address": ME2, "label": "x" * 100, "note": "y" * 500, "addedAt": "不是数字"},
        ])
        self.assertEqual(saved, [
            {"address": ME, "label": "做市 商 A", "note": "尾盘才进", "addedAt": 123},
            {"address": ME2, "label": "x" * 40, "note": "y" * 200, "addedAt": 0},
        ])
        self.assertEqual(watch.addresses(), [ME, ME2])
        self.assertEqual(pw.Watchlist(path).get(), saved)                    # 重启以后还在
        self.assertEqual(os.listdir(os.path.dirname(path)), ["watchlist.json"])   # 没有留下临时文件

    def test_bad_lists_are_rejected_and_nothing_changes(self):
        watch = pw.Watchlist(os.path.join(self.folder, "watchlist.json"))
        watch.replace([{"address": ME}])
        for bad in (None, "x", [1], [{"address": "0x123"}], [{"address": ME + "00"}], [{}],
                    [{"address": "0x" + format(index, "040x")} for index in range(pw.MAX_WATCH + 1)]):
            with self.assertRaises(pw.BadRequest):
                watch.replace(bad)
        self.assertEqual(watch.addresses(), [ME])

    def test_unreadable_file_is_reported(self):
        path = os.path.join(self.folder, "watchlist.json")
        for text in ("{不是 JSON", '"just a string"', '[{"address": "0x12"}]', '{"items": {"a": 1}}'):
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
            with self.assertRaises(ValueError) as caught:
                pw.Watchlist(path)
            self.assertIn(path, str(caught.exception))

    def test_hand_written_files_are_accepted(self):
        path = os.path.join(self.folder, "watchlist.json")
        for text in (json.dumps([{"address": ME, "label": "手写的"}]), json.dumps({"items": [{"address": ME, "label": "手写的"}]})):
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
            self.assertEqual(pw.Watchlist(path).get(), [{"address": ME, "label": "手写的", "note": "", "addedAt": 0}])
        for text in ("null", "{}", "[]"):
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
            self.assertEqual(pw.Watchlist(path).get(), [])

    def test_failed_write_changes_nothing(self):
        path = os.path.join(self.folder, "watchlist.json")
        watch = pw.Watchlist(path)
        watch.replace([{"address": ME}])
        original = pw.os.replace
        pw.os.replace = lambda source, target: (_ for _ in ()).throw(OSError("磁盘满了"))
        self.addCleanup(setattr, pw.os, "replace", original)
        with self.assertRaises(OSError):
            watch.replace([{"address": ME2}])
        pw.os.replace = original
        self.assertEqual(watch.addresses(), [ME])                              # 内存里的没变
        self.assertEqual(pw.Watchlist(path).addresses(), [ME])                 # 文件也没变
        self.assertEqual(os.listdir(self.folder).count("watchlist.json"), 1)
        self.assertFalse([name for name in os.listdir(self.folder) if name.endswith(".tmp")])   # 临时文件清掉了

    def test_memory_only_list(self):
        watch = pw.Watchlist(None)
        watch.replace([{"address": ME}])
        self.assertEqual(watch.addresses(), [ME])


# --------------------------------------------------------------------------- #
# 后台同步
# --------------------------------------------------------------------------- #
class SyncerTests(WebCase):
    def syncer(self, api, **kwargs):
        return pw.Syncer(self.engine(), api, RATE, workers=2, **kwargs)

    def test_auto_sync_fetches_rounds_that_ended(self):
        self.clock.now = MIDNIGHT + 2 * 300 + pw.WEB_MARGIN       # 两轮已经结束并过了等待时间, 第三轮还在进行
        api = FakeApi(rounds={slug_of(MIDNIGHT): round_events(MIDNIGHT), slug_of(MIDNIGHT + 300): round_events(MIDNIGHT + 300),
                              slug_of(MIDNIGHT + 600): round_events(MIDNIGHT + 600)})
        syncer = self.syncer(api, auto_days=0)
        self.assertEqual(syncer.pending(DAY), [MIDNIGHT, MIDNIGHT + 300])
        self.assertTrue(syncer.step())
        self.assertEqual(self.cache.cached_starts(SERIES, [MIDNIGHT, MIDNIGHT + 300, MIDNIGHT + 600]), {MIDNIGHT, MIDNIGHT + 300})
        job = syncer.status()["jobs"][-1]
        self.assertEqual((job["date"], job["kind"], job["state"], job["total"], job["done"], job["fetched"], job["failed"]),
                         ("2026-12-03", "auto", "done", 2, 2, 2, 0))
        self.assertFalse(syncer.step())                           # 没有新的了
        self.assertEqual(len(syncer.status()["jobs"]), 1)

    def test_yesterday_is_backfilled_only_when_asked(self):
        self.clock.now = MIDNIGHT + pw.WEB_MARGIN + 5             # 今天第一轮刚开始; 昨天的 288 轮都结束了
        api = FakeApi()
        self.assertFalse(self.syncer(api, auto_days=0).step())
        self.assertEqual(api.calls, [])
        self.assertFalse(self.syncer(api, auto_days=-1).step())
        self.assertTrue(self.syncer(api, auto_days=1).step())     # 昨天的都查不到(还没到认定不存在的时限)
        self.assertEqual(api.count("/orders/matches"), 288)

    def test_unsettled_round_is_retried_after_a_pause(self):
        self.clock.now = MIDNIGHT + 300 + pw.WEB_MARGIN
        market = make_market(7, MIDNIGHT, None)                   # 结束了但平台还没结算
        api = FakeApi(rounds={slug_of(MIDNIGHT): [taker_buy(market, ME, UP, 100, "0.5")]})
        syncer = self.syncer(api, auto_days=0)
        self.assertTrue(syncer.step())
        self.assertEqual(self.cache.cached_starts(SERIES, [MIDNIGHT]), set())
        self.assertFalse(syncer.step())                           # 刚试过, 先等等
        self.assertEqual(api.count("/orders/matches"), 1)
        self.assertEqual(syncer.pending(DAY, patient=False), [MIDNIGHT])

        api.rounds[slug_of(MIDNIGHT)] = round_events(MIDNIGHT)    # 平台结算了
        self.clock.now += pw.RETRY_SOON + 1
        self.assertTrue(syncer.step())
        self.assertEqual(self.cache.cached_starts(SERIES, [MIDNIGHT]), {MIDNIGHT})

    def test_bad_api_key_stops_auto_sync_until_the_user_retries(self):
        self.clock.now = MIDNIGHT + 300 + pw.WEB_MARGIN
        api = FakeApi(rounds={slug_of(MIDNIGHT): round_events(MIDNIGHT)}, fail={slug_of(MIDNIGHT): 401})
        logs = []
        syncer = self.syncer(api, auto_days=0, log=logs.append)
        self.assertTrue(syncer.step())
        status = syncer.status()
        self.assertEqual(status["jobs"][-1]["state"], "error")
        self.assertEqual(status["blocked"], "boom")               # 假接口的报错文字; 真接口是"HTTP 401: API Key 无效…"
        self.assertTrue(any("boom" in line for line in logs))
        self.assertFalse(syncer.step())                           # Key 有问题: 不再自动重试, 免得刷屏
        self.assertEqual(api.count("/orders/matches"), 1)

        api.fail.clear()                                          # 用户换好了 Key, 点"拉取数据"
        job = syncer.request(DAY)
        self.assertEqual((job["kind"], job["state"]), ("manual", "queued"))
        self.assertIsNone(syncer.status()["blocked"])
        self.assertTrue(syncer.step())
        self.assertEqual(self.cache.cached_starts(SERIES, [MIDNIGHT]), {MIDNIGHT})

    def test_other_errors_count_as_failed_rounds(self):
        self.clock.now = MIDNIGHT + 300 + pw.WEB_MARGIN
        api = FakeApi(fail={slug_of(MIDNIGHT): 500})
        syncer = self.syncer(api, auto_days=0)
        self.assertTrue(syncer.step())
        job = syncer.status()["jobs"][-1]
        self.assertEqual((job["state"], job["failed"], job["fetched"]), ("done", 1, 0))
        self.assertIsNone(syncer.status()["blocked"])

    def test_manual_requests(self):
        syncer = self.syncer(FakeApi(), auto_days=-1)
        with self.assertRaises(pw.BadRequest):
            syncer.request(DAY + dt.timedelta(days=1))
        first = syncer.request(DAY)
        self.assertEqual(syncer.request(DAY)["id"], first["id"])  # 同一天已经在排队: 不重复排
        other = syncer.request(DAY - dt.timedelta(days=1))
        self.assertNotEqual(other["id"], first["id"])
        self.assertEqual([job["state"] for job in syncer.status()["jobs"]], ["queued", "queued"])

    def test_thread_can_be_stopped(self):
        syncer = self.syncer(FakeApi(), auto_days=-1, pause=30)
        syncer.start()
        syncer.stop()
        syncer.join(5)
        self.assertFalse(syncer.is_alive())


# --------------------------------------------------------------------------- #
# 实时监控
# --------------------------------------------------------------------------- #
class LiveTests(WebCase):
    def setUp(self):
        super().setUp()
        self.clock.now = MIDNIGHT + 100                           # 第一轮进行到第 100 秒
        self.market = make_market(1, MIDNIGHT, None)
        self.api = FakeApi(rounds={slug_of(MIDNIGHT): []})
        self.tracker = pw.LiveTracker(self.engine(), self.api, RATE)

    def push(self, *events):
        self.api.rounds[slug_of(MIDNIGHT)][:0] = list(reversed(events))     # 接口是新的在前

    def test_positions_flows_and_fills_of_the_running_round(self):
        self.push(
            taker_buy(self.market, ME, UP, 100, "0.5", at=iso(MIDNIGHT + 10)),                 # 观察的地址买 Up
            taker_buy(self.market, STRANGER, DOWN, 1500, "0.4", maker=OTHER2, at=iso(MIDNIGHT + 20)),   # 路人的大单
            taker_buy(self.market, ME2, DOWN, 10, "0.4", maker=OTHER2, at=iso(MIDNIGHT + 30)),          # 路人的小单
        )
        self.tracker.poll()
        view = self.tracker.view([ME], [{"address": OTHER2, "pnl": 5, "rounds": 3}])
        self.assertEqual((view["enabled"], view["interval"], view["error"], view["prev"]), (True, 300, None, None))
        info = view["round"]
        self.assertEqual((info["start"], info["end"], info["primed"], info["win"]), (MIDNIGHT, MIDNIGHT + 300, True, None))
        self.assertEqual((info["events"], info["accounts"], info["startPrice"], info["endPrice"]), (3, 5, 100000.5, None))
        self.assertEqual(info["outcomes"], ["Up", "Down"])
        self.assertEqual(info["price"], 0.6)                       # 最近的成交是 Down @0.4, 折成 Up 的价格
        self.assertEqual(info["path"], [[10, 0.5], [20, 0.6], [30, 0.6]])
        self.assertEqual(info["volume"], usd(50) + usd(600) + usd(4))

        positions = {item["address"]: item for item in info["positions"]}
        self.assertEqual(set(positions), {ME, OTHER2})             # 只列观察的和聪明钱
        mine = positions[ME]
        self.assertEqual((mine["group"], mine["sharesA"], mine["sharesB"], mine["cash"]), ("watch", usd(98), 0, -usd(50)))
        self.assertEqual((mine["buyA"], mine["buySharesA"], mine["fills"], mine["first"], mine["last"]), (usd(50), usd(100), 1, 10, 10))
        smart = positions[OTHER2]
        self.assertEqual((smart["group"], smart["sellB"], smart["fills"]), ("smart", usd(604), 2))
        self.assertLess(smart["sharesB"], 0)                       # 它是卖出 Down 的一方

        self.assertEqual(info["flow"]["watch"], [usd(50), 0, 0, 0])
        self.assertEqual(info["flow"]["smart"], [0, 0, 0, usd(604)])
        self.assertEqual(info["flow"]["all"], [usd(50), usd(604), usd(50), usd(604)])
        self.assertEqual(info["taker"], [usd(50), usd(604), 0, 0])

        fills = [(item["address"], item["group"], item["side"], item["buy"], item["usd"], item["maker"]) for item in info["fills"]]
        self.assertEqual(fills, [                                   # 新的在前: 观察的、聪明钱的, 以及路人的大单
            (OTHER2, "smart", 1, False, usd(4), True),
            (OTHER2, "smart", 1, False, usd(600), True),
            (STRANGER, None, 1, True, usd(600), False),
            (ME, "watch", 0, True, usd(50), False),
        ])
        self.assertEqual(info["fills"][-1]["t"], 10)
        self.assertEqual(info["fills"][-1]["price"], 0.5)
        self.assertEqual(info["fills"][-1]["shares"], usd(100))

    def test_selling_before_the_round_ends(self):
        self.push(
            taker_buy(self.market, ME, UP, 100, "0.5", at=iso(MIDNIGHT + 10)),          # 到手 98 份(手续费 2 份)
            # 第 50 秒把 40 份 Up 按 0.6 卖给 OTHER2 的买单: 吃单卖出, 手续费 0.02 × 0.4 × 40 = 0.32 USDT
            make_match(self.market, leg(ME, "sell", UP, 40, "0.6", "0.32"), [leg(OTHER2, "buy", UP, 40, "0.6")], at=iso(MIDNIGHT + 50)),
        )
        self.tracker.poll()
        info = self.tracker.view([ME, OTHER2], [])["round"]
        positions = {item["address"]: item for item in info["positions"]}
        mine = positions[ME]
        self.assertEqual((mine["sharesA"], mine["sharesB"], mine["buyA"], mine["sellA"], mine["fills"]), (usd(58), 0, usd(50), usd(24), 2))
        self.assertEqual(mine["cash"], usd(24) - usd("0.32") - usd(50))       # 页面上"若 Up 赢" = 现金流 + 手里的 Up 份额
        self.assertEqual((mine["first"], mine["last"]), (10, 50))
        other = positions[OTHER2]                                             # 挂单买入: 返佣是吃单手续费的 25%, 以 USDT 返
        self.assertEqual((other["sharesA"], other["buyA"], other["cash"]), (usd(40), usd(24), usd("0.08") - usd(24)))
        self.assertEqual(info["taker"], [usd(50), 0, usd(24), 0])              # 主动买 Up 50, 主动卖 Up 24
        self.assertEqual(info["flow"]["watch"], [usd(74), 0, usd(24), 0])
        self.assertEqual(info["volume"], usd(74))
        self.assertEqual((info["price"], info["path"]), (0.6, [[10, 0.5], [50, 0.6]]))
        self.assertEqual([(item["address"], item["buy"], item["maker"], item["usd"]) for item in info["fills"]],
                         [(OTHER2, True, True, usd(24)), (ME, False, False, usd(24)), (ME, True, False, usd(50))])

    def test_later_polls_only_ask_for_new_trades_and_never_double_count(self):
        self.push(taker_buy(self.market, ME, UP, 100, "0.5", at=iso(MIDNIGHT + 10)))
        self.tracker.poll()
        self.push(taker_buy(self.market, ME, UP, 50, "0.6", at=iso(MIDNIGHT + 40)))
        self.tracker.poll()                                        # 假接口每次都把全部成交返回, 重复的应当被去掉
        self.tracker.poll()
        requests = [params for path, params in self.api.calls if path == "/orders/matches"]
        self.assertNotIn("executedAfter", requests[0])
        self.assertEqual(requests[1]["executedAfter"], (MIDNIGHT + 10) * 1000 - 2000)
        self.assertEqual(requests[2]["executedAfter"], (MIDNIGHT + 40) * 1000 - 2000)
        info = self.tracker.view([ME], [])["round"]
        self.assertEqual((info["events"], info["positions"][0]["fills"], info["positions"][0]["buyA"]), (2, 2, usd(80)))
        self.assertEqual(len(info["fills"]), 2)

    def test_previous_round_is_kept_and_gets_its_result(self):
        self.push(taker_buy(self.market, ME, UP, 100, "0.5", at=iso(MIDNIGHT + 10)))
        self.tracker.poll()
        self.clock.now = MIDNIGHT + 300 + 20                       # 下一轮开始了
        self.api.rounds[slug_of(MIDNIGHT + 300)] = []
        self.push(taker_buy(self.market, ME, UP, 10, "0.9", at=iso(MIDNIGHT + 299)))   # 收盘前最后一笔, 上次没拉到
        self.tracker.poll()
        view = self.tracker.view([ME], [])
        self.assertEqual(view["round"]["start"], MIDNIGHT + 300)
        self.assertEqual(view["round"]["positions"], [])
        previous = view["prev"]
        self.assertEqual((previous["start"], previous["win"], previous["positions"][0]["fills"]), (MIDNIGHT, None, 2))
        self.assertEqual((previous["fills"], previous["path"]), ([], []))   # 上一轮只带持仓, 不带逐笔

        settle(self.cache, MIDNIGHT, winner="Down")                 # 后台同步把上一轮结算进了缓存
        self.assertEqual(self.tracker.view([ME], [])["prev"]["win"], 1)

        self.clock.now = MIDNIGHT + 900 + 5                        # 隔了一轮才回来: 不把更早的那轮当成"上一轮"
        self.api.rounds[slug_of(MIDNIGHT + 900)] = []
        self.tracker.poll()
        self.assertIsNone(self.tracker.view([ME], [])["prev"])

    def test_settled_market_reports_the_winner(self):
        self.push(taker_buy(make_market(1, MIDNIGHT, "Up"), ME, UP, 100, "0.5", at=iso(MIDNIGHT + 10)))
        self.tracker.poll()
        info = self.tracker.view([ME], [])["round"]
        self.assertEqual((info["win"], info["endPrice"]), (0, 100100.5))

    def test_tracker_only_polls_while_a_page_is_watching(self):
        tracker = pw.LiveTracker(self.engine(), self.api, RATE, pause=0.01, linger=30)
        tracker.start()
        self.addCleanup(tracker.stop)
        tracker.halt.wait(0.1)
        self.assertEqual(self.api.calls, [])                       # 没有页面在看: 不请求接口
        tracker.touch()
        for _ in range(200):
            if self.api.calls:
                break
            tracker.halt.wait(0.01)
        self.assertTrue(self.api.calls)
        tracker.stop()
        tracker.join(5)
        self.assertFalse(tracker.is_alive())

    def test_api_errors_are_shown_not_raised(self):
        self.api.fail[slug_of(MIDNIGHT)] = 502
        tracker = pw.LiveTracker(self.engine(), self.api, RATE, pause=0.01)
        tracker.touch()
        tracker.start()
        self.addCleanup(tracker.stop)
        for _ in range(200):
            if tracker.error:
                break
            tracker.halt.wait(0.01)
        self.assertIn("boom", tracker.error)
        self.assertIn("boom", tracker.view([], [])["error"])


# --------------------------------------------------------------------------- #
# 网页服务
# --------------------------------------------------------------------------- #
class HttpCase(WebCase):
    def setUp(self):
        super().setUp()
        settle(self.cache, MIDNIGHT, winner="Up")
        settle(self.cache, MIDNIGHT + 300, winner="Down")
        self.watch_path = os.path.join(self.folder, "watchlist.json")
        self.app = self.make_app()
        self.server = pw.Server(("127.0.0.1", 0), self.app)
        self.port = self.server.server_address[1]
        thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def make_app(self, client=None):
        return pw.App(self.engine(), pw.Watchlist(self.watch_path), client, RATE, workers=2, auto_days=-1, log=lambda message: None)

    def request(self, method, path, body=None, headers=None, host=None):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            connection.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
            connection.putheader("Host", host or f"127.0.0.1:{self.port}")
            payload = None
            if body is not None:
                payload = body if isinstance(body, bytes) else json.dumps(body).encode("utf-8")
                connection.putheader("Content-Length", str(len(payload)))
            for name, value in (headers or {}).items():
                connection.putheader(name, value)
            connection.endheaders(payload)
            response = connection.getresponse()
            return response.status, dict(response.getheaders()), response.read()
        finally:
            connection.close()

    def get_json(self, path, expect=200, **kwargs):
        status, headers, body = self.request("GET", path, **kwargs)
        self.assertEqual(status, expect, body[:200])
        self.assertTrue(headers["Content-Type"].startswith("application/json"))
        return json.loads(body)

    def post_json(self, path, body, expect=200, headers=None, **kwargs):
        merged = {"Content-Type": "application/json"}
        merged.update(headers or {})
        status, _, raw = self.request("POST", path, body=body, headers=merged, **kwargs)
        self.assertEqual(status, expect, raw[:200])
        return json.loads(raw)


class HttpTests(HttpCase):
    def test_page_and_assets(self):
        status, headers, body = self.request("GET", "/")
        self.assertEqual(status, 200)
        self.assertEqual(headers["Content-Type"], "text/html; charset=utf-8")
        self.assertIn("script-src 'self'", headers["Content-Security-Policy"])
        self.assertEqual((headers["X-Content-Type-Options"], headers["X-Frame-Options"], headers["Cache-Control"]), ("nosniff", "DENY", "no-store"))
        page = body.decode("utf-8")
        assets = pw.SCRIPT_RE.findall(page) + pw.LINK_RE.findall(page)
        self.assertGreater(len(assets), 5)
        for name in assets:                                         # 页面引用的每个文件都能取到
            status, headers, body = self.request("GET", "/" + name)
            self.assertEqual(status, 200, name)
            self.assertTrue(body)
            expected = "text/css" if name.endswith(".css") else "text/javascript"
            self.assertTrue(headers["Content-Type"].startswith(expected), name)
        self.assertEqual(self.request("HEAD", "/")[2], b"")

    def test_files_outside_the_web_folder_are_not_served(self):
        for path in ("/../predict_web.py", "/js/../../predict_web.py", "/%2e%2e/predict_web.py", "/js/%2e%2e/%2e%2e/README.md",
                     "/..%2fpredict_web.py", "/predict_web.py", "/js/app.js.bak", "/js/", "/js", "/nothing.js", "/.env",
                     "//etc/passwd", "/js/sub/app.js", "/index.html%00.js"):
            status, headers, body = self.request("GET", path)
            self.assertEqual(status, 404, path)
            self.assertNotIn(b"import ", body, path)
            self.assertIn("error", json.loads(body), path)

    def test_data_endpoints(self):
        meta = self.get_json("/api/meta")
        self.assertEqual((meta["series"], meta["interval"], meta["today"], meta["utcOffset"], meta["online"], meta["snapshot"]),
                         (SERIES, 300, "2026-12-03", 28800, False, False))
        self.assertEqual((tuple(meta["fields"]), tuple(meta["recordFields"]), tuple(meta["roundFields"])),
                         (pw.ROW_FIELDS, pw.RECORD_FIELDS, pw.ROUND_FIELDS))

        status = self.get_json("/api/status")
        self.assertEqual(status["today"], "2026-12-03")
        self.assertEqual([(info["date"], info["settled"]) for info in status["days"]], [("2026-12-03", 2)])
        self.assertEqual(status["sync"], {"enabled": False, "blocked": None, "jobs": []})

        day = self.get_json("/api/day?date=2026-12-03")
        self.assertEqual((day["settled"], len(day["rows"])), (2, 2))
        self.assertEqual(day["signature"], status["days"][0]["signature"])

        found = self.get_json(f"/api/address?date=2026-12-03&address={ME},{STRANGER}")
        self.assertEqual((found["date"], tuple(found["fields"])), ("2026-12-03", pw.RECORD_FIELDS))
        self.assertEqual([row[0] for row in found["addresses"][ME.lower()]], [MIDNIGHT, MIDNIGHT + 300])
        self.assertEqual(found["addresses"][STRANGER.lower()], [])

        detail = self.get_json(f"/api/round?start={MIDNIGHT}")
        self.assertEqual((detail["result"], len(detail["rows"])), ("Up", 2))
        self.assertEqual(self.get_json("/api/names"), {"names": {}})
        self.assertEqual(self.get_json("/api/live")["enabled"], False)

    def test_large_answers_are_compressed_only_when_the_browser_accepts_it(self):
        status, headers, body = self.request("GET", "/api/day?date=2026-12-03", headers={"Accept-Encoding": "gzip, deflate"})
        self.assertEqual((status, headers.get("Content-Encoding")), (200, "gzip"))
        packed = json.loads(gzip.decompress(body))
        status, headers, body = self.request("GET", "/api/day?date=2026-12-03")
        self.assertNotIn("Content-Encoding", headers)
        self.assertEqual(json.loads(body), packed)
        self.assertEqual(int(headers["Content-Length"]), len(body))

    def test_bad_requests_get_a_plain_explanation(self):
        cases = [
            ("/api/day", 400), ("/api/day?date=2026-13-40", 400), ("/api/day?date=12/03/2026", 400), ("/api/day?date=2099-01-01", 400),
            ("/api/day?date=0001-01-01", 400), ("/api/day?date=9999-12-31", 400), ("/api/snapshot?end=0001-01-02&days=3", 400),
            ("/api/round?start=-5", 400), ("/api/round?start=99999999999999999999999", 400), ("/api/round?start=1e9", 400),
            ("/api/address?date=2026-12-03", 400), ("/api/address?date=2026-12-03&address=0x123", 400),
            ("/api/address?date=2026-12-03&address=" + ",".join("0x" + format(index, "040x") for index in range(pw.MAX_ADDRESSES + 1)), 400),
            ("/api/round", 400), ("/api/round?start=abc", 400), (f"/api/round?start={MIDNIGHT + 600}", 404),
            ("/api/snapshot?days=0", 400), ("/api/snapshot?days=99", 400), ("/api/snapshot?end=nope", 400),
            ("/api/nothing", 404), ("/api/", 404), ("/api/day/extra", 404), ("/api/__class__", 404),
        ]
        for path, expected in cases:
            answer = self.get_json(path, expect=expected)
            self.assertTrue(answer["error"], path)
            self.assertNotIn("Traceback", answer["error"], path)
        status, _, body = self.request("POST", "/api/day", body={}, headers={"Content-Type": "application/json"})
        self.assertEqual(status, 404)
        status, _, body = self.request("POST", "/index.html", body={}, headers={"Content-Type": "application/json"})
        self.assertEqual(status, 404)

    def test_requests_for_another_host_are_refused(self):
        for host in ("evil.example", f"evil.example:{self.port}", "127.0.0.1:1", ""):
            status, _, body = self.request("GET", "/api/meta", host=host or " ")
            self.assertEqual(status, 403, host)
            status, _, body = self.request("GET", "/", host=host or " ")
            self.assertEqual(status, 403, host)
        for host in (f"localhost:{self.port}", f"LOCALHOST:{self.port}", f"[::1]:{self.port}"):
            self.assertEqual(self.request("GET", "/api/meta", host=host)[0], 200, host)

    def test_watchlist_can_be_saved_from_the_page_only(self):
        origin = f"http://127.0.0.1:{self.port}"
        items = [{"address": ME, "label": "做市商", "note": "", "addedAt": 5}]
        saved = self.post_json("/api/watchlist", {"items": items}, headers={"Origin": origin})
        self.assertEqual(saved, {"items": items})
        self.assertEqual(self.get_json("/api/watchlist"), {"items": items})
        with open(self.watch_path, encoding="utf-8") as handle:
            self.assertEqual(json.load(handle), {"items": items})

        # 别的网站: 表单发不出 application/json, 脚本发的请求带着它自己的来源
        refused = [
            ({"Content-Type": "text/plain"}, 400), ({"Content-Type": "application/x-www-form-urlencoded"}, 400), ({"Content-Type": ""}, 400),
            ({"Content-Type": "application/json", "Origin": "http://evil.example"}, 403),
            ({"Content-Type": "application/json", "Origin": f"https://127.0.0.1:{self.port}"}, 403),
            ({"Content-Type": "application/json", "Origin": "null"}, 403),
        ]
        for headers, expected in refused:
            status, _, body = self.request("POST", "/api/watchlist", body={"items": []}, headers=headers)
            self.assertEqual(status, expected, headers)
        for body in (b"{broken", b"[]", json.dumps({"items": [{"address": "nope"}]}).encode(), json.dumps({"items": "x"}).encode()):
            status, _, _ = self.request("POST", "/api/watchlist", body=body, headers={"Content-Type": "application/json"})
            self.assertEqual(status, 400, body)
        status, _, _ = self.request("POST", "/api/watchlist", body=b"x" * (pw.MAX_BODY + 1), headers={"Content-Type": "application/json"})
        self.assertEqual(status, 400)
        self.assertEqual(self.get_json("/api/watchlist"), {"items": items})        # 这些请求一个都没生效

    def test_refused_post_does_not_leave_its_body_on_the_connection(self):
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        self.addCleanup(connection.close)
        host = {"Host": f"127.0.0.1:{self.port}"}
        body = json.dumps({"items": [{"address": ME}]})
        connection.request("POST", "/api/watchlist", body=body, headers=dict(host, **{"Content-Type": "application/json"}))
        response = connection.getresponse()
        self.assertEqual((response.status, response.getheader("Connection")), (200, None))
        response.read()
        connection.request("GET", "/api/watchlist", headers=host)   # 同一条连接接着用
        response = connection.getresponse()
        self.assertEqual(json.loads(response.read())["items"][0]["address"], ME)

        # 被拒绝的请求没有读请求体: 服务端必须断开, 不能把剩下的字节当成下一个请求
        connection.request("POST", "/api/watchlist", body="GET /api/meta HTTP/1.1\r\nHost: x\r\n\r\n",
                           headers=dict(host, **{"Content-Type": "text/plain"}))
        response = connection.getresponse()
        self.assertEqual((response.status, response.getheader("Connection")), (400, "close"))
        response.read()
        connection.close()
        for headers in ({"Transfer-Encoding": "chunked"}, {"Content-Length": "-5"}, {"Content-Length": "abc"}, {}):
            status, answer, _ = self.request("POST", "/api/watchlist", headers=dict({"Content-Type": "application/json"}, **headers))
            self.assertEqual(status, 400, headers)
        self.assertEqual(self.request("GET", "/api/meta", body=b"stray")[1].get("Connection"), "close")
        self.assertEqual(self.get_json("/api/watchlist")["items"][0]["address"], ME)

    def test_offline_board_cannot_sync_or_look_up_names(self):
        answer = self.post_json("/api/sync", {"date": "2026-12-03"}, expect=400)
        self.assertIn("API Key", answer["error"])
        self.cache.save_names({ME: "阿猫"}, self.clock.now)
        self.assertEqual(self.post_json("/api/names", {"addresses": [ME, ME2]}), {"names": {ME.lower(): "阿猫"}})
        self.post_json("/api/names", {"addresses": ["不是地址"]}, expect=400)

    def test_internal_errors_are_logged_not_leaked(self):
        logs = []
        self.app.log = logs.append
        self.app.meta = lambda: 1 / 0
        answer = self.get_json("/api/meta", expect=500)
        self.assertNotIn("division", json.dumps(answer, ensure_ascii=False))
        self.assertTrue(any("ZeroDivisionError" in line for line in logs))


class OnlineHttpTests(HttpCase):
    """有接口可用的时候: 拉取数据、查昵称、实时监控。"""

    def make_app(self, client=None):
        self.api = FakeApi(rounds={slug_of(MIDNIGHT + 600): round_events(MIDNIGHT + 600, buyer=ME2)}, names={ME: "阿猫"})
        return super().make_app(self.api)

    def test_sync_names_and_live(self):
        self.assertTrue(self.get_json("/api/meta")["online"])
        job = self.post_json("/api/sync", {"date": "2026-12-03"})["job"]
        self.assertEqual((job["date"], job["kind"], job["state"]), ("2026-12-03", "manual", "queued"))
        self.post_json("/api/sync", {"date": "2026-12-09"}, expect=400)
        self.post_json("/api/sync", {"date": "昨天"}, expect=400)
        self.assertTrue(self.app.syncer.step())                    # 测试里手动走一步(真的服务里是后台线程在走)
        self.app.status_cache = (0.0, None)
        status = self.get_json("/api/status")
        self.assertEqual(status["days"][-1]["settled"], 3)
        self.assertEqual(status["sync"]["jobs"][-1]["state"], "done")

        names = self.post_json("/api/names", {"addresses": [ME, ME2]})["names"]
        self.assertEqual(names, {ME.lower(): "阿猫", ME2.lower(): ""})
        self.assertEqual(self.api.count("/account/"), 2)
        self.post_json("/api/names", {"addresses": [ME, ME2]})
        self.assertEqual(self.api.count("/account/"), 2)           # 查过的记在缓存里

        self.clock.now = MIDNIGHT + 12 * 3600 + 30
        current = self.engine().round_start(self.clock.now)
        self.api.rounds[slug_of(current)] = [taker_buy(make_market(9, current, None), ME, UP, 100, "0.5", at=iso(current + 5))]
        self.post_json("/api/watchlist", {"items": [{"address": ME}]})
        self.assertIsNone(self.get_json("/api/live")["round"])     # 页面第一次来问: 后台还没开始拉
        self.app.live.poll()
        live = self.get_json("/api/live")
        self.assertEqual((live["round"]["start"], live["round"]["positions"][0]["address"]), (current, ME))
        self.assertEqual(live["smart"], [])                        # 还没有谁赚够三轮

        for index in range(3, 6):                                  # ME2 连赢三轮: 进了聪明钱名单, 它这一轮的单子也会被列出来
            settle(self.cache, MIDNIGHT + index * 300, buyer=ME2)
        self.api.rounds[slug_of(current)].insert(0, taker_buy(make_market(9, current, None), ME2, DOWN, 10, "0.4", at=iso(current + 9)))
        self.app.live.poll()
        live = self.get_json("/api/live")
        self.assertEqual([(item["address"], item["rounds"]) for item in live["smart"]], [(ME2, 4)])
        self.assertEqual({item["address"]: item["group"] for item in live["round"]["positions"]}, {ME: "watch", ME2: "smart"})


# --------------------------------------------------------------------------- #
# 离线快照
# --------------------------------------------------------------------------- #
def unpack(text):
    return json.loads(gzip.decompress(base64.b64decode(text)))


def embedded(page):
    marker = '<script type="application/json" id="snapshot-data">'
    start = page.index(marker) + len(marker)
    return page[start:page.index("</script>", start)]


class SnapshotTests(HttpCase):
    def test_snapshot_is_one_self_contained_page(self):
        self.app.watchlist.replace([{"address": STRANGER, "label": "关注但没成交", "note": "备注"}])
        self.cache.save_names({ME: "阿猫", STRANGER: "路人"}, self.clock.now)
        status, headers, body = self.request("GET", "/api/snapshot?end=2026-12-03&days=2")
        self.assertEqual(status, 200)
        self.assertEqual(headers["Content-Disposition"], 'attachment; filename="predict-board-2026-12-03.html"')
        page = body.decode("utf-8")
        self.assertEqual(pw.SCRIPT_RE.findall(page) + pw.LINK_RE.findall(page), [])      # 脚本和样式都内嵌了
        self.assertNotIn(' src="', page)
        self.assertIn("default-src 'none'", page)
        self.assertLess(page.index("Content-Security-Policy"), page.index("<script"))
        self.assertIn("PB.inflateRaw", page)

        data = json.loads(embedded(page))
        self.assertEqual((data["meta"]["snapshot"], data["meta"]["online"], data["meta"]["generatedAt"]), (True, False, self.clock.now))
        self.assertEqual([info["date"] for info in data["status"]["days"]], ["2026-12-02", "2026-12-03"])
        self.assertEqual(sorted(data["days"]), ["2026-12-02", "2026-12-03"])
        self.assertEqual(unpack(data["days"]["2026-12-03"]), self.day())
        self.assertEqual(unpack(data["days"]["2026-12-02"])["rows"], [])
        details = unpack(data["details"])
        self.assertEqual(details["2026-12-02"], {})
        self.assertEqual(details["2026-12-03"], self.engine().address_days(DAY, [ME, OTHER]))
        self.assertEqual(data["detailAddresses"], sorted([ME.lower(), OTHER.lower(), STRANGER.lower()]))
        self.assertEqual(data["names"], {ME.lower(): "阿猫"})       # 只带榜上有的地址的昵称
        self.assertEqual(data["watchlist"][0]["label"], "关注但没成交")

    def test_snapshot_options(self):
        self.app.watchlist.replace([{"address": STRANGER, "label": "私人备注"}])
        page = self.app.snapshot([DAY], detail_top=0, with_watchlist=False)
        data = json.loads(embedded(page))
        self.assertEqual((data["watchlist"], data["detailAddresses"]), ([], []))
        self.assertEqual(unpack(data["details"]), {"2026-12-03": {}})
        self.assertNotIn("私人备注", page)

        for index in range(2, 8):                                   # 六个地址各赚各的, 只要两头各一个的明细
            settle(self.cache, MIDNIGHT + index * 300, buyer="0x" + format(index, "040x"), shares=100 * index)
        rows = self.day()["rows"]
        self.assertEqual(len(rows), 8)
        data = json.loads(embedded(self.app.snapshot([DAY], detail_top=1, with_watchlist=False)))
        self.assertEqual(data["detailAddresses"], sorted([rows[0][0].lower(), rows[-1][0].lower()]))
        data = json.loads(embedded(self.app.snapshot([DAY], detail_top=5, with_watchlist=False)))
        self.assertEqual(len(data["detailAddresses"]), 8)           # 不够两头各五个: 全部带上, 不重复
        with self.assertRaises(pw.BadRequest):
            self.app.snapshot([])

    def test_text_from_the_platform_cannot_break_out_of_the_page(self):
        evil = '</script><script>alert(1)</script><!--'
        self.cache.save_names({ME: evil}, self.clock.now)
        self.app.watchlist.replace([{"address": ME, "label": "</script><img src=x>", "note": evil}])
        page = self.app.snapshot([DAY])
        blob = embedded(page)
        self.assertNotIn("<", blob)                                 # 数据里的尖括号全部转义了
        self.assertEqual(json.loads(blob)["names"][ME.lower()], evil)
        self.assertEqual(page.count("alert(1)"), 2)                 # 昵称和备注各一次, 都在数据里、都转义过
        self.assertNotIn("<script>alert(1)", page)
        self.assertNotIn("<img src=x>", page)

    def test_missing_asset_is_reported(self):
        empty = os.path.join(self.folder, "web")
        os.makedirs(empty)
        self.app.web_dir = empty
        with self.assertRaises(pw.NotFound):
            self.app.snapshot([DAY])
        self.assertEqual(self.request("GET", "/")[0], 404)


@unittest.skipUnless(shutil.which("node"), "没有安装 Node.js, 跳过页面脚本的测试")
class PageScriptTests(unittest.TestCase):
    """页面里自带的解压代码要能读出 Python 这边压缩的数据(快照靠它)。"""

    def run_node(self, script, payload):
        completed = subprocess.run(["node", "-e", script], input=json.dumps(payload).encode("utf-8"),
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=120, check=False)
        self.assertEqual(completed.returncode, 0, completed.stderr.decode("utf-8", "replace")[-2000:])
        return json.loads(completed.stdout)

    def test_snapshot_data_can_be_unpacked_in_the_page(self):
        import random
        randomness = random.Random(7)
        samples = [
            {"empty": []},
            "只有一个字符串",
            {"text": "盈亏看板 " * 300, "numbers": list(range(2000))},
            [[format(randomness.getrandbits(160), "040x"), randomness.randint(-10 ** 12, 10 ** 12), randomness.random() < 0.5, None]
             for _ in range(6000)],
        ]
        incompressible = base64.b64encode(bytes(randomness.getrandbits(8) for _ in range(90000))).decode("ascii")
        samples.append({"blob": incompressible})
        packed = [pw.pack(sample) for sample in samples]
        stored = base64.b64encode(gzip.compress(json.dumps(samples[1]).encode("utf-8"), 0)).decode("ascii")   # 不压缩的块
        inflate = os.path.join(pw.WEB_DIR, "js", "inflate.js")
        script = (
            "global.window = global;"
            f"require({json.dumps(inflate)});"
            "const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));"
            "process.stdout.write(JSON.stringify(input.map((text) => window.PB.unpack(text))));"
        )
        self.assertEqual(self.run_node(script, packed + [stored]), samples + [samples[1]])


# --------------------------------------------------------------------------- #
# 命令行
# --------------------------------------------------------------------------- #
class CliTests(WebCase):
    def args(self, *extra):
        return pw.build_parser().parse_args(["--cache-dir", self.folder, "--watchlist", os.path.join(self.folder, "w.json"), *extra])

    def test_defaults_keep_the_board_on_this_machine(self):
        args = pw.build_parser().parse_args([])
        self.assertEqual((args.host, args.port, args.backfill, args.offline, args.days), ("127.0.0.1", 8787, 1, False, 1))
        self.assertTrue(pw.is_loopback("127.0.0.1") and pw.is_loopback("localhost") and pw.is_loopback("::1"))
        self.assertFalse(pw.is_loopback("0.0.0.0") or pw.is_loopback("192.168.1.5") or pw.is_loopback("example.com"))
        app = pw.App(self.engine(), pw.Watchlist(None))
        for host in ("0.0.0.0",):
            server = pw.Server((host, 0), app)
            self.addCleanup(server.server_close)
            self.assertIsNone(server.allowed_hosts)                  # 对外监听时不限制 Host(启动时会提醒风险)

    def test_app_from_arguments(self):
        api = FakeApi(interval=300, rebate_bps=2500)
        app = pw.make_app(self.args("--tz", "UTC+8", "--backfill", "0"), self.cache, api, self.clock)
        self.assertEqual((app.engine.interval, app.engine.offset, app.engine.series), (300, 0, SERIES))
        self.assertEqual((app.syncer.rebate_rate, app.syncer.auto_days), (D("0.25"), 0))
        self.assertTrue(app.meta()["online"])
        self.assertEqual(app.meta()["timezone"], pp.tz_label(pp.resolve_tz("UTC+8")))

        offline = pw.make_app(self.args("--offline", "--maker-rebate-bps", "1000"), self.cache, None, self.clock)   # 系列信息已经在缓存里
        self.assertIsNone(offline.syncer)
        self.assertIsNone(offline.live)
        self.assertFalse(offline.meta()["online"])
        for bad in (["--series", "a,b"], ["--workers", "0"], ["--tz", "Mars/Olympus"]):
            with self.assertRaises(ValueError):
                pw.make_app(self.args(*bad), self.cache, api, self.clock)

    def test_port_in_use_is_explained(self):
        import socket
        busy = socket.socket()
        self.addCleanup(busy.close)
        busy.bind(("127.0.0.1", 0))
        busy.listen(1)
        port = busy.getsockname()[1]
        saved = os.environ.get("PREDICT_API_KEY")
        os.environ["PREDICT_API_KEY"] = "test-key"
        self.addCleanup(lambda: os.environ.pop("PREDICT_API_KEY", None) if saved is None else os.environ.update({"PREDICT_API_KEY": saved}))
        cache = pr.Cache(os.path.join(self.folder, "predict_rank.sqlite3"))   # run() 自己打开的就是这个文件
        cache.save_series_info(SERIES, 300, 0, 2500, 4102444800)             # 很久以后才过期: 不会去请求接口
        cache.close()
        with self.assertRaises(ValueError) as caught:
            pw.run(self.args("--port", str(port), "--backfill", "-1"))
        self.assertIn(f"--port {port + 1}", str(caught.exception))

    def test_first_run_without_a_key_says_what_is_missing(self):
        saved = os.environ.pop("PREDICT_API_KEY", None)
        self.addCleanup(lambda: os.environ.update({"PREDICT_API_KEY": saved}) if saved is not None else None)
        with self.assertRaises(ValueError) as caught:
            pw.make_app(self.args(), self.cache, None, self.clock)
        self.assertIn("PREDICT_API_KEY", str(caught.exception))
        with self.assertRaises(ValueError) as caught:
            pw.make_app(self.args("--offline"), self.cache, None, self.clock)
        self.assertIn("联网", str(caught.exception))

    def test_export_writes_a_snapshot_after_fetching_what_is_missing(self):
        self.clock.now = MIDNIGHT + 2 * 300 + pw.WEB_MARGIN         # 两轮已经结束, 也过了等结算的时间
        api = FakeApi(rounds={slug_of(MIDNIGHT): round_events(MIDNIGHT), slug_of(MIDNIGHT + 300): round_events(MIDNIGHT + 300, winner="Down")})
        target = os.path.join(self.folder, "快照.html")
        logs = []
        app = pw.make_app(self.args("--export", target, "--date", "2026-12-03", "--backfill", "-1"), self.cache, api, self.clock)
        self.assertEqual(pw.export_snapshot(self.args("--export", target, "--date", "2026-12-03"), app, logs.append), 0)
        with open(target, encoding="utf-8") as handle:
            data = json.loads(embedded(handle.read()))
        self.assertEqual(unpack(data["days"]["2026-12-03"])["settled"], 2)
        self.assertTrue(any("快照已写入" in line for line in logs))
        for bad in ("0", "15"):
            with self.assertRaises(ValueError):
                pw.export_snapshot(self.args("--export", target, "--days", bad), app, logs.append)


if __name__ == "__main__":
    unittest.main()
