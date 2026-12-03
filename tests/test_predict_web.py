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
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
from unittest import mock
from decimal import Decimal as D

try:
    import fcntl
except ImportError:      # Windows 上没有
    fcntl = None

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.path.insert(0, os.path.dirname(HERE))

import predict_pnl as pp  # noqa: E402
import predict_rank as pr  # noqa: E402
import predict_web as pw  # noqa: E402
from test_predict_pnl import (  # noqa: E402
    CST, DOWN, ME, ME2, MIDNIGHT, OTHER, OTHER2, SERIES, UP, UTC, leg, make_market, make_match, taker_buy,
)
from test_predict_rank import PAIR, RATE, FakeApi, pair_events, slug_of, usd  # noqa: E402

DAY = dt.date(2026, 12, 3)          # MIDNIGHT 是北京时间这一天的 00:00
STRANGER = "0x" + "e5" * 20
ROW = {name: index for index, name in enumerate(pw.ROW_FIELDS)}
ROUND = {name: index for index, name in enumerate(pw.ROUND_FIELDS)}
RECORD = {name: index for index, name in enumerate(pw.RECORD_FIELDS)}
VERSUS = {name: index for index, name in enumerate(pw.VERSUS_FIELDS)}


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
        self.assertEqual(info["priceAt"], MIDNIGHT + 30)           # 页面会标出这个价格是多久以前的成交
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

    def test_fills_say_who_was_on_the_other_side(self):
        self.push(
            # ME 一笔吃到两个人的卖单: 对手记被吃得最多的那一个, 另外说明一共几个
            make_match(self.market, leg(ME, "buy", UP, 30, "0.5", "0.6"),
                       [leg(OTHER, "sell", UP, 10, "0.5"), leg(OTHER2, "sell", UP, 20, "0.5")], at=iso(MIDNIGHT + 10)),
            taker_buy(self.market, STRANGER, DOWN, 10, "0.4", maker=ME, at=iso(MIDNIGHT + 20)),      # ME 的挂单被路人吃掉
            make_match(self.market, leg(ME, "buy", UP, 5, "0.5"), [leg(ME, "sell", UP, 5, "0.5")], at=iso(MIDNIGHT + 30)),   # 吃到自己的挂单
        )
        self.tracker.poll()
        fills = self.tracker.view([ME, OTHER], [])["round"]["fills"]
        self.assertEqual([(item["t"], item["address"], item["maker"], item["peer"], item["peers"]) for item in fills], [
            (30, ME, True, ME, 1),
            (30, ME, False, ME, 1),
            (20, ME, True, STRANGER, 1),          # 挂单成交: 对手就是吃单的那个人
            (10, OTHER, True, ME, 1),
            (10, ME, False, OTHER2, 2),
        ])

    def test_next_round_is_loaded_shortly_before_it_starts(self):
        upcoming = MIDNIGHT + 300
        early = taker_buy(make_market(2, upcoming, None), ME, UP, 100, "0.5", at=iso(upcoming - 15))   # 开盘前就有成交
        self.api.rounds[slug_of(upcoming)] = [early]
        self.tracker.poll()                                        # 离收盘还远: 只拉这一轮
        self.assertEqual([params["categoryId"] for _, params in self.api.calls], [slug_of(MIDNIGHT)])

        self.clock.now = upcoming - pw.LIVE_AHEAD                  # 快收盘了: 顺便把下一轮盘前的成交拉好
        self.tracker.poll()
        self.tracker.poll()
        asked = [params for _, params in self.api.calls if params["categoryId"] == slug_of(upcoming)]
        self.assertEqual(len(asked), 2)
        self.assertNotIn("executedAfter", asked[0])
        self.assertEqual(asked[1]["executedAfter"], (upcoming - 15) * 1000 - 2000)
        self.assertEqual(self.tracker.view([ME], [])["round"]["start"], MIDNIGHT)       # 页面上还是这一轮

        self.clock.now = upcoming + 1                              # 换轮: 预先拉好的直接接上, 不用从头拉
        del self.api.calls[:]
        self.tracker.poll()
        view = self.tracker.view([ME], [])
        self.assertEqual((view["round"]["start"], view["round"]["primed"], view["round"]["events"]), (upcoming, True, 1))
        self.assertEqual(view["round"]["positions"][0]["first"], -15)
        self.assertEqual(view["prev"]["start"], MIDNIGHT)
        self.assertEqual(self.api.calls, [("/orders/matches", {"categoryId": slug_of(upcoming), "executedAfter": (upcoming - 15) * 1000 - 2000})])
        self.assertIsNone(self.tracker.upcoming)

    def test_a_failed_look_ahead_does_not_disturb_the_running_round(self):
        upcoming = MIDNIGHT + 300
        self.api.fail[slug_of(upcoming)] = 502
        self.push(taker_buy(self.market, ME, UP, 100, "0.5", at=iso(MIDNIGHT + 10)))
        self.clock.now = upcoming - 5
        self.tracker.poll()                                        # 下一轮没拉成: 不报错, 这一轮照常
        self.assertEqual(self.tracker.view([ME], [])["round"]["events"], 1)
        self.api.fail.clear()
        self.api.rounds[slug_of(upcoming)] = []
        self.clock.now = upcoming + 1
        self.tracker.poll()
        info = self.tracker.view([ME], [])["round"]
        self.assertEqual((info["start"], info["primed"], info["events"]), (upcoming, True, 0))
        self.assertEqual((info["price"], info["priceAt"]), (None, None))


# --------------------------------------------------------------------------- #
# 订单簿
# --------------------------------------------------------------------------- #
class BookTests(WebCase):
    def setUp(self):
        super().setUp()
        self.clock.now = MIDNIGHT + 100                           # 第一轮进行到第 100 秒
        self.api = FakeApi(
            categories={slug_of(MIDNIGHT): {"markets": [make_market(41, MIDNIGHT, None)]}},
            books={41: {"marketId": 41, "updateTimestampMs": (MIDNIGHT + 99) * 1000 + 500, "lastOrderSettled": None,
                        "bids": [[0.48, 100], [0.5, 20.129], [0.49, 5]],
                        "asks": [[0.55, 7], [0.52, 30], [0.53, 1]]}},
        )
        self.tracker = pw.BookTracker(self.engine(), self.api)

    def test_levels_are_cleaned_and_put_best_first(self):
        raw = [[0.48, 100], ["0.5", "20.129"], [0.49, 5], [0, 5], [1, 5], [1.2, 5], [0.3, 0], [0.3, -4], ["x", 1], [0.4],
               None, "ab", [0.123456, 1e16], [0.2, "inf"], [float("nan"), 3], [0.123456, 7]]
        self.assertEqual(pw.book_levels(raw, True), [[0.5, 20.13], [0.49, 5.0], [0.48, 100.0], [0.1235, 7.0]])
        self.assertEqual(pw.book_levels(raw, False), [[0.1235, 7.0], [0.48, 100.0], [0.49, 5.0], [0.5, 20.13]])
        for junk in (None, {}, "text", 5):
            self.assertEqual(pw.book_levels(junk, True), [])
        many = [[round(0.001 * step, 3), 1] for step in range(1, 400)]
        self.assertEqual(len(pw.book_levels(many, False)), pw.BOOK_LEVELS)
        self.assertEqual(pw.book_levels(many, True)[0], [0.399, 1.0])     # 太深的档位丢掉, 留下的是靠近盘口的

    def test_book_of_the_running_round(self):
        self.assertIsNone(self.tracker.view(0)["book"])
        self.tracker.poll()
        self.assertEqual(self.api.calls, [])                       # 没有页面在看: 不请求接口
        self.tracker.touch(0)
        self.tracker.poll()
        view = self.tracker.view(0)
        self.assertEqual((view["enabled"], view["now"], view["ahead"], view["start"], view["end"], view["marketId"], view["error"]),
                         (True, MIDNIGHT + 100, 0, MIDNIGHT, MIDNIGHT + 300, 41, None))
        self.assertEqual((view["title"], view["outcomes"]), ("BTC Up or Down", ["Up", "Down"]))
        self.assertEqual(view["book"], {
            "bids": [[0.5, 20.13], [0.49, 5.0], [0.48, 100.0]],    # 买盘: 出价最高的在前
            "asks": [[0.52, 30.0], [0.53, 1.0], [0.55, 7.0]],      # 卖盘: 要价最低的在前
            "updatedAt": MIDNIGHT + 99.5, "fetchedAt": MIDNIGHT + 100,
        })
        self.tracker.poll()
        self.tracker.poll()
        self.assertEqual(self.api.count("/categories/"), 1)        # 这一轮是哪个市场只查一次
        self.assertEqual(self.api.count("/markets/41/orderbook"), 3)

        self.clock.now += pw.BOOK_LINGER + 1                       # 页面不看了: 停止轮询
        self.tracker.poll()
        self.assertEqual(self.api.count("/markets/41/orderbook"), 3)

    def test_next_round_and_markets_that_do_not_exist_yet(self):
        self.tracker.touch(1)
        self.tracker.poll()
        view = self.tracker.view(1)
        self.assertEqual((view["ahead"], view["start"], view["marketId"], view["book"], view["outcomes"]), (1, MIDNIGHT + 300, None, None, []))
        self.assertIn("还没有建出来", view["error"])
        self.tracker.poll()
        self.assertEqual(self.api.count("/categories/"), 1)        # 刚查过还没有: 过几秒再查, 不是每秒都查
        self.assertIsNone(self.tracker.view(0)["error"])           # 这一轮没人问, 也就没有它的事

        self.api.categories[slug_of(MIDNIGHT + 300)] = {"markets": [make_market(42, MIDNIGHT + 300, None)]}
        self.api.books[42] = {"bids": [[0.5, 10]], "asks": [], "updateTimestampMs": None}
        self.clock.now += 5
        self.tracker.poll()
        view = self.tracker.view(1)
        self.assertEqual((view["marketId"], view["error"]), (42, None))
        self.assertEqual((view["book"]["bids"], view["book"]["asks"], view["book"]["updatedAt"]), ([[0.5, 10.0]], [], None))
        self.assertEqual(self.api.count("/markets/41/orderbook"), 0)

        self.clock.now = MIDNIGHT + 300 + 2                        # 换轮: 刚才的"下一轮"成了"这一轮", 拉好的盘口接着用
        self.assertEqual(self.tracker.view(0)["book"]["bids"], [[0.5, 10.0]])

    def test_old_rounds_are_dropped(self):
        self.tracker.touch(0)
        self.tracker.poll()
        self.assertEqual((sorted(self.tracker.books), sorted(self.tracker.markets)), ([MIDNIGHT], [MIDNIGHT]))
        self.clock.now = MIDNIGHT + 300 + 2
        self.tracker.touch(0)
        self.tracker.poll()                                        # 新一轮的市场还没建出来
        self.assertEqual((self.tracker.books, sorted(self.tracker.markets), sorted(self.tracker.errors)),
                         ({}, [MIDNIGHT + 300], [MIDNIGHT + 300]))

    def test_errors_are_shown_next_to_the_last_good_book(self):
        self.api.fail[41] = 502
        self.tracker.touch(0)
        self.tracker.poll()
        began = time.monotonic()
        view = self.tracker.view(0, wait=30)                       # 已经知道出错了: 不用等
        self.assertLess(time.monotonic() - began, 5)
        self.assertEqual((view["book"], view["marketId"]), (None, 41))
        self.assertIn("boom", view["error"])

        self.api.fail.clear()
        self.tracker.poll()
        view = self.tracker.view(0)
        self.assertEqual((view["error"], len(view["book"]["bids"])), (None, 3))
        self.api.fail[41] = 500                                    # 之后又出错: 留着上一份盘口, 同时把错误告诉页面
        self.clock.now += 1
        self.tracker.poll()
        view = self.tracker.view(0)
        self.assertIn("boom", view["error"])
        self.assertEqual((len(view["book"]["bids"]), view["book"]["fetchedAt"]), (3, MIDNIGHT + 100))

    def test_market_lookup_errors_are_shown_too(self):
        original = self.api.get

        def broken(path, params=None):
            if path.startswith("/categories/"):
                raise pp.ApiError(500, "分类接口坏了")
            return original(path, params)

        self.api.get = broken
        self.tracker.touch(0)
        self.tracker.poll()
        self.assertEqual(self.tracker.view(0)["error"], "分类接口坏了")
        self.api.get = original
        self.tracker.poll()
        self.assertIsNone(self.tracker.view(0)["error"])

    def test_first_request_wakes_the_thread_and_waits_for_the_first_book(self):
        tracker = pw.BookTracker(self.engine(), self.api, pause=30)      # 30 秒才轮一次: 很快就有盘口只可能是被叫醒的
        tracker.start()
        self.addCleanup(tracker.stop)
        tracker.halt.wait(0.1)
        self.assertEqual(self.api.calls, [])
        began = time.monotonic()
        self.assertIsNone(tracker.view(0, wait=0.2)["book"])       # 没人说要看: 等一小会儿就回话, 不会一直等
        self.assertGreaterEqual(time.monotonic() - began, 0.15)
        tracker.touch(0)
        view = tracker.view(0, wait=10)
        self.assertEqual(view["book"]["asks"][0], [0.52, 30.0])
        tracker.stop()
        tracker.join(5)
        self.assertFalse(tracker.is_alive())


# --------------------------------------------------------------------------- #
# 对手方
# --------------------------------------------------------------------------- #
class VersusTests(WebCase):
    def setUp(self):
        super().setUp()
        self.events = {}
        self.api = FakeApi()
        self.add_round(MIDNIGHT, pair_events(make_market(7, MIDNIGHT, "Up")))          # ME 和 OTHER、OTHER2、ME2 都成交过
        self.add_round(MIDNIGHT + 300, round_events(MIDNIGHT + 300, winner="Down"))    # ME 买了 OTHER 的 100 份 Up, 结果 Down 赢

    def add_round(self, start, events):
        """排行榜的缓存里有这一轮, 接口也查得到这一轮的成交。"""
        self.events[start] = events
        settle(self.cache, start, events)
        self.api.rounds[slug_of(start)] = events

    def versus(self, client="fake", **kwargs):
        self.logs = []
        versus = pw.Versus(self.engine(), self.api if client == "fake" else client, workers=2, log=self.logs.append,
                           **dict({"wait": 10}, **kwargs))
        self.addCleanup(versus.stop)
        return versus

    def test_counterparties_of_a_day(self):
        versus = self.versus()
        info = versus.day(DAY, ME)
        self.assertEqual((info["date"], info["address"], info["online"]), ("2026-12-03", ME, True))
        self.assertEqual((info["rounds"], info["done"], info["pending"], info["failed"], info["mismatch"], info["error"]),
                         (2, 2, 0, 0, 0, None))
        self.assertEqual(tuple(info["fields"]), pw.VERSUS_FIELDS)
        self.assertEqual(info["rows"], [                            # 成交额大的在前
            # 地址, 遇到几轮, 成交几笔, ME 吃单额, ME 挂单额, ME 买入额, 份数, ME 的输赢, 最近一笔的时间
            [OTHER, 2, 3, usd("107.2"), 0, usd(100), usd(210), usd("47.2") - usd(50), MIDNIGHT + 360],
            [OTHER2, 1, 2, usd("73.8"), 0, usd(60), usd(120), usd("33.8"), MIDNIGHT + 80],
            [ME2, 1, 1, 0, usd(10), 0, usd(40), usd(10), MIDNIGHT + 100],
        ])
        # 这些轮次里这个地址自己的合计(页面拿它和上面的数字对账)
        mine = {row[0]: row for row in self.day()["rows"]}[ME]
        self.assertEqual(info["covered"]["volume"], usd(141) + usd(50))
        self.assertEqual(info["covered"]["volume"], sum(row[VERSUS["taker_usd"]] + row[VERSUS["maker_usd"]] for row in info["rows"]))
        self.assertEqual((info["covered"]["pnl"], info["covered"]["fees"], info["covered"]["rebates"]),
                         (mine[ROW["pnl"]], mine[ROW["fees"]], mine[ROW["rebates"]]))
        self.assertEqual([params.get("signerAddress") for _, params in self.api.calls], [ME, ME])   # 只要它自己的成交

        again = versus.day(DAY, ME.upper().replace("0X", "0x"))     # 地址大小写无所谓; 拉过的轮次不再请求接口
        self.assertEqual((again["rows"], again["done"]), (info["rows"], 2))
        self.assertEqual(self.versus().day(DAY, ME)["rows"], info["rows"])        # 重启以后也是直接读缓存
        self.assertEqual(self.api.count("/orders/matches"), 2)

    def test_one_counterparty_round_by_round(self):
        versus = self.versus()
        info = versus.day(DAY, ME, peer=OTHER.upper().replace("0X", "0x"))
        self.assertEqual((info["peer"], tuple(info["fields"]), info["done"]), (OTHER.upper().replace("0X", "0x"), pw.MEETING_FIELDS, 2))
        self.assertEqual(info["rows"], [
            [MIDNIGHT, 2, usd("57.2"), 0, usd(50), usd(110), usd("47.2"), 60, 80],
            [MIDNIGHT + 300, 1, usd(50), 0, usd(50), usd(100), -usd(50), 60, 60],
        ])
        self.assertEqual(versus.day(DAY, ME, peer=ME2)["rows"], [[MIDNIGHT, 1, 0, usd(10), 0, usd(40), usd(10), 100, 100]])
        self.assertEqual(versus.day(DAY, ME, peer=STRANGER)["rows"], [])
        # 从对手那边看同一天: 输赢正好相反
        theirs = versus.day(DAY, OTHER, peer=ME)["rows"]
        self.assertEqual([row[1 + PAIR["edge"]] for row in theirs], [-usd("47.2"), usd(50)])

    def test_address_without_trades(self):
        info = self.versus().day(DAY, STRANGER)
        self.assertEqual((info["rounds"], info["done"], info["pending"], info["failed"], info["rows"], info["error"]), (0, 0, 0, 0, [], None))
        self.assertEqual(info["covered"], {"volume": 0, "pnl": 0, "fees": 0, "rebates": 0})
        other_day = self.versus().day(DAY - dt.timedelta(days=1), ME)
        self.assertEqual((other_day["rounds"], other_day["rows"]), (0, []))
        self.assertEqual(self.api.calls, [])

    def test_rounds_are_fetched_a_batch_at_a_time(self):
        self.add_round(MIDNIGHT + 600, round_events(MIDNIGHT + 600, winner="Up"))
        versus = self.versus(batch=1)
        first = versus.day(DAY, ME, brief=True)                    # 页面只是来看进度的: 没拉完就不带明细
        self.assertEqual((first["rounds"], first["done"], first["pending"], first["failed"], first["rows"]), (3, 1, 2, 0, None))
        self.assertEqual(first["covered"]["volume"], usd(141))
        second = versus.day(DAY, ME)                               # 要明细: 先给已经拉到的
        self.assertEqual((second["done"], second["pending"]), (2, 1))
        self.assertEqual([row[:2] for row in second["rows"]], [[OTHER, 2], [OTHER2, 1], [ME2, 1]])
        third = versus.day(DAY, ME, brief=True)
        self.assertEqual((third["done"], third["pending"], third["error"]), (3, 0, None))
        self.assertEqual(third["rows"][0][:3], [OTHER, 3, 4])      # 拉完了: 只问进度也带上明细
        self.assertEqual(self.api.count("/orders/matches"), 3)

    def test_offline_board_only_shows_what_was_fetched_before(self):
        offline = self.versus(client=None)
        info = offline.day(DAY, ME)
        self.assertEqual((info["online"], info["rounds"], info["done"], info["pending"], info["failed"], info["rows"], info["error"]),
                         (False, 2, 0, 0, 2, [], None))
        self.versus().day(DAY, ME)                                 # 联网的时候查过一次
        info = self.versus(client=None).day(DAY, ME)
        self.assertEqual((info["online"], info["done"], info["failed"], len(info["rows"])), (False, 2, 0, 3))
        offline.stop()                                             # 没有线程池也能正常关掉

    def test_failed_rounds_are_reported_and_retried_later(self):
        self.api.fail[slug_of(MIDNIGHT)] = 500
        versus = self.versus()
        info = versus.day(DAY, ME)
        self.assertEqual((info["done"], info["pending"], info["failed"], info["error"]), (1, 0, 1, "boom"))
        self.assertEqual([row[:2] for row in info["rows"]], [[OTHER, 1]])       # 拉到的那一轮照样给
        versus.day(DAY, ME)
        self.assertEqual(self.api.count("/orders/matches"), 2)     # 刚失败过: 先不重试

        self.api.fail.clear()
        self.clock.now += pw.VERSUS_RETRY + 1
        info = versus.day(DAY, ME)
        self.assertEqual((info["done"], info["pending"], info["failed"], info["error"]), (2, 0, 0, None))
        self.assertEqual(self.api.count("/orders/matches"), 3)

    def test_rejected_api_key_stops_the_fetching(self):
        self.api.fail.update({slug_of(MIDNIGHT): 401, slug_of(MIDNIGHT + 300): 401})
        versus = self.versus()
        info = versus.day(DAY, ME, brief=True)
        self.assertEqual((info["done"], info["pending"], info["failed"], info["error"], info["rows"]), (0, 0, 2, "boom", []))
        self.api.fail.clear()
        self.clock.now += pw.VERSUS_RETRY + 1
        versus.day(DAY, ME)
        versus.day(DAY, OTHER)
        self.assertEqual(self.api.count("/orders/matches"), 2)     # Key 不被接受: 不再一轮轮去试(重启看板后才会再试)

    def test_unsettled_answers_and_crashes_are_failures_not_data(self):
        unsettled = pair_events(make_market(7, MIDNIGHT, None))    # 接口这时说这一轮还没结算: 输赢算不出来, 不能存
        self.api.rounds[slug_of(MIDNIGHT)] = unsettled
        versus = self.versus()
        info = versus.day(DAY, ME)
        self.assertEqual((info["done"], info["failed"]), (1, 1))
        self.assertIn("还没有结算", info["error"])
        self.assertEqual(sorted(self.cache.get_pairs(SERIES, ME, [MIDNIGHT, MIDNIGHT + 300])), [MIDNIGHT + 300])

        self.api.rounds[slug_of(MIDNIGHT)] = []                    # 接口什么都没返回: 也不能当成"这一轮没有对手"
        self.clock.now += pw.VERSUS_RETRY + 1
        info = versus.day(DAY, ME)
        self.assertEqual((info["done"], info["failed"]), (1, 1))
        self.assertIn("没有返回", info["error"])

        self.api.paginate = lambda *args, **kwargs: (_ for _ in ()).throw(RuntimeError("意料之外"))
        crashed = self.versus()
        info = crashed.day(DAY, OTHER2)
        self.assertEqual((info["rounds"], info["done"], info["failed"]), (1, 0, 1))
        self.assertIn("处理出错", info["error"])
        self.assertTrue(any("RuntimeError" in line for line in self.logs))      # 详情记在运行窗口里

    def test_trades_that_no_longer_match_the_board_are_flagged(self):
        late = taker_buy(make_market(1001, MIDNIGHT + 300, "Down"), ME, DOWN, 10, "0.4", maker=OTHER2, at=iso(MIDNIGHT + 390))
        self.api.rounds[slug_of(MIDNIGHT + 300)] = self.events[MIDNIGHT + 300] + [late]     # 排行榜缓存这一轮时还没有这一笔
        info = self.versus().day(DAY, ME)
        self.assertEqual((info["done"], info["mismatch"], info["error"]), (2, 1, None))
        self.assertEqual({row[0]: row[1] for row in info["rows"]}, {OTHER: 2, OTHER2: 2, ME2: 1})

    def test_stopping_cancels_the_rest(self):
        versus = self.versus()
        versus.stop()
        info = versus.day(DAY, ME)                                 # 正在退出: 不再去拉, 也不报错
        self.assertEqual((info["done"], info["rows"]), (0, []))
        self.assertEqual(self.api.calls, [])


# --------------------------------------------------------------------------- #
# 是不是 API 用户
# --------------------------------------------------------------------------- #
class FakeGraph:
    """假的 predict.fun 网站接口: 记下每个请求; 先按 script 里排好的回答, 排完了按 users 回答。"""

    def __init__(self, users=None):
        self.users = dict(users or {})    # 小写地址 -> True / False; 不在里面 = 平台上没有这个账户
        self.script = []                  # (状态码, 响应头, 响应体), 或者要抛出的异常
        self.calls = []                   # (operationName, 地址)
        self.requests = []                # (url, 请求体, 请求头, 超时)
        self.lock = threading.Lock()

    @staticmethod
    def canonical(address):
        """平台返回的地址写法(和页面上问的不一定一样)。"""
        return "0x" + address[2:].upper()

    @staticmethod
    def answer(data, status=200, headers=None):
        return status, dict(headers or {"content-type": "application/json"}), json.dumps(data).encode("utf-8")

    def __call__(self, url, body, headers, timeout):
        request = json.loads(body)
        address = request["variables"]["address"]
        with self.lock:
            self.calls.append((request["operationName"], address))
            self.requests.append((url, request, dict(headers), timeout))
            canned = self.script.pop(0) if self.script else None
        if isinstance(canned, BaseException):
            raise canned
        if canned is not None:
            return canned
        if request["operationName"] == "GetPredictAccount":
            known = address.lower() in self.users
            return self.answer({"data": {"account": {"address": self.canonical(address), "name": "某人"} if known else None}})
        return self.answer({"data": {"isApiUser": self.users[address.lower()]}})


class ApiUserTests(WebCase):
    def flags(self, graph, **kwargs):
        self.logs = []
        flags = pw.ApiUsers(self.cache, self.clock, transport=graph, log=self.logs.append, **dict({"pause": 0}, **kwargs))
        self.addCleanup(flags.stop)
        return flags

    @staticmethod
    def quiet(flags):
        """不真的等: 把每次想歇几秒记下来。"""
        naps = []
        flags._nap = naps.append
        return naps

    def wait_for(self, check, seconds=10):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if check():
                return
            time.sleep(0.01)
        self.fail("等了太久")

    def test_asks_the_site_in_two_steps_with_a_plain_request(self):
        graph = FakeGraph({ME.lower(): True, ME2.lower(): False})
        flags = self.flags(graph)
        self.assertEqual(flags.ask(ME), pw.FLAG_YES)
        self.assertEqual(graph.calls, [("GetPredictAccount", ME), ("GetIsApiUser", graph.canonical(ME))])   # 第二步用平台给的写法
        url, request, headers, timeout = graph.requests[0]
        self.assertEqual((url, timeout), (pw.GRAPHQL_URL, pw.FLAG_TIMEOUT))
        self.assertEqual(request, {"query": pw.ACCOUNT_QUERY, "variables": {"address": ME}, "operationName": "GetPredictAccount"})
        self.assertEqual(graph.requests[1][1]["query"], pw.API_USER_QUERY)
        # 就是一个普通的请求: 不带 API Key、不带登录信息, 也不冒充浏览器
        self.assertEqual({name.lower(): value for name, value in headers.items()},
                         {"content-type": "application/json", "accept": "application/json", "user-agent": pp.USER_AGENT})
        self.assertNotIn("Mozilla", pp.USER_AGENT)

        self.assertEqual(flags.ask(ME2), pw.FLAG_NO)
        del graph.calls[:]
        self.assertEqual(flags.ask(STRANGER), pw.FLAG_NONE)        # 平台上没有这个账户: 不用问第二步
        self.assertEqual(graph.calls, [("GetPredictAccount", STRANGER)])
        graph.script.append(graph.answer({"data": {"account": {"address": "不是地址", "name": "x"}}}))
        self.assertEqual(flags.ask(OTHER), pw.FLAG_NONE)
        self.assertEqual(self.cache.get_flags(), {})               # ask 只管问, 不存

    def test_page_lookups_are_queued_answered_and_remembered(self):
        graph = FakeGraph({ME.lower(): True, ME2.lower(): False})
        flags = self.flags(graph)
        self.assertEqual(flags.lookup([ME, ME2, STRANGER]), {"flags": {}, "pending": 3, "state": "ok", "reason": ""})
        self.assertEqual(list(flags.queue), [ME.lower(), ME2.lower(), STRANGER.lower()])     # 页面上排在前面的先查
        self.assertEqual(flags.lookup([OTHER, ME])["pending"], 2)   # 已经在排队的不重复排; 新问的排到最前面
        self.assertEqual(list(flags.queue), [OTHER.lower(), ME.lower(), ME2.lower(), STRANGER.lower()])
        self.assertEqual(graph.calls, [])                          # 还没开始查

        flags.start()
        flags.start()                                              # 多调一次也只有那两个线程
        self.assertEqual(len(flags.threads), pw.FLAG_WORKERS)
        self.wait_for(lambda: len(self.cache.get_flags()) == 4)
        answer = flags.lookup([ME, ME2, STRANGER, OTHER])
        self.assertEqual(answer, {
            "flags": {ME.lower(): pw.FLAG_YES, ME2.lower(): pw.FLAG_NO, STRANGER.lower(): pw.FLAG_NONE, OTHER.lower(): pw.FLAG_NONE},
            "pending": 0, "state": "ok", "reason": ""})
        self.assertEqual(len(graph.calls), 6)                      # 两个账户各问两步, 查不到账户的两个各一步
        self.assertEqual({entry[1] for entry in self.cache.get_flags().values()}, {"auto"})
        self.assertEqual(flags.summary(), {"state": "ok", "reason": "", "known": 4, "api": [ME.lower()]})

        # 查到的结果隔很久才重新查: "不是"和"查不到"三天, "是"三十天; 重新查到之前先用旧的
        self.clock.now += pw.FLAG_TTL[pw.FLAG_NO] + 1
        answer = flags.lookup([ME, ME2])
        self.assertEqual((answer["flags"], answer["pending"]), ({ME.lower(): pw.FLAG_YES, ME2.lower(): pw.FLAG_NO}, 1))
        self.wait_for(lambda: self.cache.get_flags([ME2])[ME2.lower()][2] == int(self.clock.now))
        self.clock.now += pw.FLAG_TTL[pw.FLAG_YES]
        self.assertEqual(flags.lookup([ME])["pending"], 1)

    def test_a_refusal_stops_everything_for_half_an_hour(self):
        refusals = (
            (403, {"content-type": "text/html"}, b"<html>Just a moment...</html>"),                  # 网站的防护页
            (401, {"content-type": "application/json"}, b'{"errors":[{"message":"unauthorized"}]}'),
            (200, {"content-type": "text/html"}, b"<!doctype html><title>Checking your browser</title>"),
        )
        for refusal in refusals:
            graph = FakeGraph({ME.lower(): True, ME2.lower(): True})
            graph.script.append(refusal)
            flags = self.flags(graph)
            self.quiet(flags)
            self.assertEqual(flags.lookup([ME, ME2, OTHER])["pending"], 3)
            self.assertIsNone(flags.resolve(ME))
            self.assertEqual(len(graph.calls), 1, refusal)         # 被拒绝了就是被拒绝了: 不重试, 不换个法子再问
            state, reason = flags.state()
            self.assertEqual(state, "blocked")
            self.assertIn(f"HTTP {refusal[0]}", reason)
            self.assertEqual((list(flags.queue), flags.queued, flags.spelling), ([], set(), {}))     # 排着队的也不查了
            self.assertEqual(len(self.logs), 1)
            self.assertIn("30 分钟", self.logs[0])
            self.assertIsNone(flags.resolve(ME2))                  # 歇着的时候一个请求都不发
            self.assertEqual(flags.lookup([ME, ME2]), {"flags": {}, "pending": 0, "state": "blocked", "reason": reason})
            self.assertEqual(len(graph.calls), 1)
            self.assertEqual(flags.summary()["state"], "blocked")
            self.assertEqual(self.cache.get_flags(), {})

        self.clock.now += pw.FLAG_REST + 1                         # 半小时后才再试
        self.assertEqual(flags.state(), ("ok", ""))
        self.assertEqual(flags.lookup([ME])["pending"], 1)
        self.assertEqual(flags.resolve(ME), pw.FLAG_YES)
        self.assertEqual(self.cache.get_flags([ME])[ME.lower()][:2], (pw.FLAG_YES, "auto"))

    def test_rate_limits_are_retried_slowly_then_everything_cools_down(self):
        graph = FakeGraph({ME.lower(): True, OTHER.lower(): False})
        flags = self.flags(graph)
        naps = self.quiet(flags)
        graph.script.append((429, {"retry-after": "7"}, b"Too Many Requests"))
        self.assertEqual(flags.resolve(ME), pw.FLAG_YES)           # 被限流一次: 等一等再问, 还是能查到
        self.assertEqual(len(graph.calls), 3)
        self.assertEqual(naps, [0, 7.0, 0, 0])                     # 每个请求前都歇一下(测试里设成了 0); 限流后按网站说的等 7 秒

        del naps[:], graph.calls[:]
        limited = graph.answer({"errors": [{"message": "slow down", "extensions": {"code": "RATE_LIMITED"}}]})
        graph.script.extend([limited, graph.answer({"errors": [{"message": "Too many requests"}]})])
        self.assertEqual(flags.resolve(OTHER), pw.FLAG_NO)         # 限流写在应答内容里的也认得
        self.assertEqual((len(graph.calls), naps), (4, [0, 1.0, 0, 2.0, 0, 0]))

        del naps[:], graph.calls[:]
        graph.script.extend([(429, {}, b"")] * pw.FLAG_ATTEMPTS)
        self.assertIsNone(flags.resolve(ME2))                      # 一直限流: 试三次就算了
        self.assertEqual((len(graph.calls), naps), (pw.FLAG_ATTEMPTS, [0, 1.0, 0, 2.0, 0]))
        self.assertEqual(flags.state(), ("blocked", "predict.fun 在限流"))
        self.assertIn("2 分钟", self.logs[-1])
        self.assertEqual(flags.lookup([ME2, STRANGER])["pending"], 0)
        self.clock.now += pw.FLAG_COOL + 1
        self.assertEqual(flags.state(), ("ok", ""))
        self.assertEqual(flags.lookup([ME2, STRANGER])["pending"], 1)       # 刚失败过的那个地址过几分钟再查
        self.clock.now += pw.FLAG_SKIP
        self.assertEqual(flags.lookup([ME2])["pending"], 1)
        self.assertEqual(sorted(self.cache.get_flags()), sorted([ME.lower(), OTHER.lower()]))

    def test_server_and_network_errors_are_retried_then_given_up_quietly(self):
        graph = FakeGraph({ME.lower(): False})
        flags = self.flags(graph)
        naps = self.quiet(flags)
        graph.script.extend([(502, {}, b"Bad Gateway"), urllib.error.URLError("连接被重置")])
        self.assertEqual(flags.resolve(ME), pw.FLAG_NO)
        self.assertEqual((len(graph.calls), naps), (4, [0, 1.0, 0, 2.0, 0, 0]))

        del graph.calls[:]
        graph.script.extend([OSError("网络不通")] * pw.FLAG_ATTEMPTS)
        self.assertIsNone(flags.resolve(ME2))
        self.assertEqual(len(graph.calls), pw.FLAG_ATTEMPTS)
        graph.script.append(graph.answer({"data": {"account": {"address": graph.canonical(ME), "name": ""}}}))
        graph.script.append(graph.answer({"data": {"isApiUser": None}}))        # 答非所问: 不猜
        self.assertIsNone(flags.resolve(OTHER))
        self.assertEqual(flags.state(), ("ok", ""))                # 零星的失败不算被拒绝
        self.assertEqual(self.logs, [])
        self.assertEqual(sorted(self.cache.get_flags()), [ME.lower()])

    def test_failing_again_and_again_means_stop_trying(self):
        graph = FakeGraph({ME.lower(): True})
        flags = self.flags(graph)
        self.quiet(flags)
        broken = graph.answer({"errors": [{"message": 'Cannot query field "isApiUser" on type "Query".'}]})
        addresses = ["0x" + format(index, "040x") for index in range(1, 6)]
        for address in addresses[:4]:
            graph.script.append(broken)
            self.assertIsNone(flags.resolve(address))
        self.assertEqual(len(graph.calls), 4)                      # 这种错重试也没用: 每个地址只问了一次
        self.assertEqual(flags.resolve(ME), pw.FLAG_YES)           # 中间成功过: 重新数
        for address in addresses:
            self.assertEqual(flags.state(), ("ok", ""))
            graph.script.append(broken)
            self.assertIsNone(flags.resolve(address))
        state, reason = flags.state()
        self.assertEqual(state, "blocked")                         # 连着五个都不行: 多半是接口变了, 别再一个个试
        self.assertIn("接连失败", reason)
        self.assertIn("Cannot query field", reason)
        calls = len(graph.calls)
        self.assertIsNone(flags.resolve(ME2))
        self.assertEqual(len(graph.calls), calls)

    def test_results_from_the_browser_or_an_import_are_checked_and_stored(self):
        graph = FakeGraph()
        flags = self.flags(graph)
        flags.lookup([ME, OTHER])
        self.assertEqual(flags.store({ME: True, ME2.upper().replace("0X", "0x"): False, STRANGER: None}, "import"), 3)
        self.assertEqual(self.cache.get_flags(), {
            ME.lower(): (pw.FLAG_YES, "import", int(self.clock.now)),
            ME2.lower(): (pw.FLAG_NO, "import", int(self.clock.now)),
            STRANGER.lower(): (pw.FLAG_NONE, "import", int(self.clock.now)),
        })
        self.assertEqual(list(flags.queue), [OTHER.lower()])       # 已经知道了的不用再去查
        self.assertEqual(flags.store({}, "browser"), 0)
        self.assertEqual(flags.store({ME: False}, "browser"), 1)    # 后来的结果盖掉先前的
        self.assertEqual(self.cache.get_flags([ME])[ME.lower()][:2], (pw.FLAG_NO, "browser"))

        too_many = {"0x" + format(index, "040x"): True for index in range(pw.MAX_FLAG_ITEMS + 1)}
        for bad in (None, [], "x", [[ME, True]], {"0x123": True}, {ME + "00": True}, {ME: "是"}, {ME: 1}, {ME: 0},
                    {OTHER2: True, "nope": False}, too_many):
            with self.assertRaises(pw.BadRequest):
                flags.store(bad, "import")
        self.assertEqual(len(self.cache.get_flags()), 3)            # 有一条不对, 整批都不存
        self.assertEqual(graph.calls, [])

    def test_switched_off_means_cache_and_imports_only(self):
        graph = FakeGraph({ME.lower(): True})
        flags = self.flags(graph, enabled=False)
        self.assertEqual(flags.state()[0], "off")
        flags.store({ME: True}, "import")
        answer = flags.lookup([ME, ME2])
        self.assertEqual((answer["flags"], answer["pending"], answer["state"]), ({ME.lower(): pw.FLAG_YES}, 0, "off"))
        self.assertEqual(len(flags.queue), 0)
        flags.start()
        self.assertEqual(flags.threads, [])
        self.assertIsNone(flags.resolve(ME2))
        self.assertEqual(graph.calls, [])
        self.assertEqual(flags.summary(), {"state": "off", "reason": flags.state()[1], "known": 1, "api": [ME.lower()]})

    def test_queue_is_bounded_and_newest_requests_go_first(self):
        flags = self.flags(FakeGraph())
        addresses = ["0x" + format(index, "040x") for index in range(1, pw.FLAG_QUEUE + 51)]
        flags.lookup(addresses[:pw.FLAG_QUEUE])
        flags.lookup(addresses[pw.FLAG_QUEUE:])                    # 后来的 50 个把最早排的 50 个里排在最后的挤掉
        self.assertEqual(len(flags.queue), pw.FLAG_QUEUE)
        self.assertEqual(list(flags.queue)[:51], addresses[pw.FLAG_QUEUE:] + addresses[:1])
        self.assertEqual(flags.queue[-1], addresses[pw.FLAG_QUEUE - 51])
        self.assertEqual((len(flags.queued), len(flags.spelling)), (pw.FLAG_QUEUE, pw.FLAG_QUEUE))

    def test_stopping_interrupts_the_waiting(self):
        graph = FakeGraph({ME.lower(): True})
        flags = self.flags(graph, pause=60)                        # 每个请求前要歇 60 秒
        flags.start()
        flags.lookup([ME])
        self.wait_for(lambda: flags.active)
        flags.stop()
        for thread in flags.threads:
            thread.join(5)
            self.assertFalse(thread.is_alive())
        self.assertEqual(graph.calls, [])
        self.assertEqual(self.cache.get_flags(), {})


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
        self.addCleanup(self.app.stop)
        self.pauses = []
        self.server = self.serve()
        self.port = self.server.server_address[1]

    def serve(self, host="127.0.0.1", public_urls=(), password=None):
        server = pw.Server((host, 0), self.app, public_urls, password)
        server.pause = self.pauses.append                           # 密码不对时本来要等一下: 测试里只记下来, 不真的等
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server

    def make_app(self, client=None):
        self.graph = FakeGraph()                                   # 测试里绝不去连真的 predict.fun
        return pw.App(self.engine(), pw.Watchlist(self.watch_path), client, RATE, workers=2, auto_days=-1,
                      log=lambda message: None, flag_transport=self.graph)

    def request(self, method, path, body=None, headers=None, host=None, port=None):
        port = port or self.port
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            connection.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
            connection.putheader("Host", host or f"127.0.0.1:{port}")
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
        # 页面除了看板自己, 只允许连 predict.fun 的查询接口(看板服务被拒绝时, 由浏览器去问是不是 API 用户)
        self.assertIn("connect-src 'self' https://graphql.predict.fun;", headers["Content-Security-Policy"])
        self.assertEqual(headers["Content-Security-Policy"].count("https://"), 1)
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
            ({"Content-Type": "application/json", "Origin": "https://evil.example"}, 403),
            ({"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port + 1}"}, 403),
            ({"Content-Type": "application/json", "Origin": f"http://localhost:{self.port}"}, 403),    # 和这次请求的 Host 不是同一个
            ({"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{self.port}.evil.example"}, 403),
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

    def test_behind_an_https_proxy_that_passes_the_host_along(self):
        """托管平台、带 Host 转发的反向代理: 页面是 https 的, 到看板的请求是 http, Host 是对外的域名。"""
        port = self.serve("0.0.0.0").server_address[1]
        items = [{"address": ME, "label": "", "note": "", "addedAt": 5}]
        for host, origin in (("board.example", "https://board.example"), ("board.example:8443", "https://board.example:8443"),
                             ("Board.Example", "https://board.example"), ("board.example", "http://board.example")):
            saved = self.post_json("/api/watchlist", {"items": items}, headers={"Origin": origin}, host=host, port=port)
            self.assertEqual(saved, {"items": items}, (host, origin))
        self.assertEqual(self.request("GET", "/", host="board.example", port=port)[0], 200)
        for host, origin in (("board.example", "https://evil.example"), ("board.example", "https://board.example:8443"),
                             ("board.example", "https://board.example.evil.example"), ("board.example", "null")):
            status, _, body = self.request("POST", "/api/watchlist", body={"items": []}, host=host, port=port,
                                           headers={"Content-Type": "application/json", "Origin": origin})
            self.assertEqual(status, 403, (host, origin))
            self.assertIn("--public-url", json.loads(body)["error"])               # 提示里说了该怎么配
        self.assertEqual(self.get_json("/api/watchlist"), {"items": items})

    def test_public_url_names_the_address_the_page_is_opened_at(self):
        """只监听本机、前面放反向代理: 用 --public-url 写明网页实际的地址。"""
        local = f"127.0.0.1:{self.port}"
        status, _, body = self.request("GET", "/", host="board.example")           # 没写的时候, 转发过来的域名不认
        self.assertEqual(status, 403)
        self.assertIn("--public-url", json.loads(body)["error"])
        status, _, body = self.request("POST", "/api/watchlist", body={"items": []},   # 代理把 Host 换成了本机地址: 来源对不上
                                       headers={"Content-Type": "application/json", "Origin": "https://board.example"})
        self.assertEqual(status, 403)

        server = self.serve(public_urls=["https://Board.Example/", "http://10.0.0.5:8080"])
        port = server.server_address[1]
        local = f"127.0.0.1:{port}"
        self.assertEqual(server.allowed_origins, {"https://board.example", "http://10.0.0.5:8080"})
        items = [{"address": ME, "label": "", "note": "", "addedAt": 5}]
        accepted = [
            ("board.example", "https://board.example"),       # 代理把原来的 Host 转发过来(nginx: proxy_set_header Host $host)
            ("board.example:443", "https://board.example"),
            (local, "https://board.example"),                 # 代理没有转发 Host(nginx 的默认行为)
            ("10.0.0.5:8080", "http://10.0.0.5:8080"),
            ("10.0.0.5", "http://10.0.0.5:8080"),             # $host 不带端口
            (local, f"http://{local}"),                       # 在服务器本机直接打开, 照旧
        ]
        for host, origin in accepted:
            self.assertEqual(self.request("GET", "/api/meta", host=host, port=port)[0], 200, host)
            saved = self.post_json("/api/watchlist", {"items": items}, headers={"Origin": origin}, host=host, port=port)
            self.assertEqual(saved, {"items": items}, (host, origin))
        for host in ("evil.example", "board.example.evil.example", "board.example:8443", "10.0.0.6:8080"):
            self.assertEqual(self.request("GET", "/api/meta", host=host, port=port)[0], 403, host)
        for host, origin in ((local, "https://evil.example"), (local, "http://board.example"), ("board.example", "https://evil.example"),
                             (local, "https://board.example:8443"), (local, "http://10.0.0.5"), (local, "null")):
            status, _, _ = self.request("POST", "/api/watchlist", body={"items": []}, host=host, port=port,
                                        headers={"Content-Type": "application/json", "Origin": origin})
            self.assertEqual(status, 403, (host, origin))
        self.assertEqual(self.get_json("/api/watchlist"), {"items": items})

    def test_access_password(self):
        """设了访问密码: 页面、接口、保存都要带着它; 没设的时候(上面所有测试)什么都不问。"""
        def basic(password, user="me"):
            raw = user.encode("utf-8") + b":" + password.encode("utf-8")
            return {"Authorization": "Basic " + base64.b64encode(raw).decode("ascii")}

        self.assertIsNone(self.server.password_digest)
        secret = "对的密码 horse:battery"                           # 可以有空格、冒号、中文
        server = self.serve("0.0.0.0", password=f"  {secret}\n")     # 平台的变量框里多带的空白不算
        port = server.server_address[1]
        self.assertNotIn(secret.encode("utf-8"), repr(vars(server)).encode("utf-8"))   # 服务里只留摘要

        refused = [None, basic("wrong password"), basic(""), basic(secret[:-1]), basic(secret + "x"), basic(secret.upper()),
                   basic("me", user=secret),                         # 密码写到了用户名里
                   {"Authorization": "Bearer " + base64.b64encode(("me:" + secret).encode("utf-8")).decode("ascii")},
                   {"Authorization": "Basic"}, {"Authorization": "Basic !!!not-base64!!!"}, {"Authorization": "Basic caf\u00e9"},
                   {"Authorization": "Basic " + base64.b64encode(secret.encode("utf-8")).decode("ascii")}]   # 没有"用户名:"
        for path in ("/", "/api/meta", "/js/util.js", "/api/watchlist", "/nope"):
            for headers in refused:
                status, reply, body = self.request("GET", path, headers=headers, port=port, host="board.example")
                self.assertEqual(status, 401, (path, headers))
                self.assertEqual(reply["WWW-Authenticate"], 'Basic realm="Predict Board", charset="UTF-8"')
                self.assertEqual(json.loads(body), {"error": "需要访问密码"})          # 没登录时什么数据都不给
        items = [{"address": ME, "label": "", "note": "", "addedAt": 5}]
        status, _, _ = self.request("POST", "/api/watchlist", body={"items": items}, port=port, host="board.example",
                                    headers={"Content-Type": "application/json", "Origin": "https://board.example"})
        self.assertEqual(status, 401)
        self.assertEqual(self.get_json("/api/watchlist"), {"items": []})               # 没带密码的保存没有生效

        for headers in (basic(secret), basic(secret, user=""), basic(secret, user="随便"),
                        {"Authorization": "basic   " + basic(secret)["Authorization"][6:]}):
            status, reply, body = self.request("GET", "/", headers=headers, port=port, host="board.example")
            self.assertEqual(status, 200, headers)
            self.assertNotIn("WWW-Authenticate", reply)
            self.assertIn(b"<!doctype html>", body.lower())
            self.assertEqual(self.request("GET", "/api/meta", headers=headers, port=port, host="board.example")[0], 200)
        saved = self.post_json("/api/watchlist", {"items": items}, port=port, host="board.example",
                               headers=dict(basic(secret), Origin="https://board.example"))
        self.assertEqual(saved, {"items": items})
        status, _, _ = self.request("POST", "/api/watchlist", body={"items": []}, port=port, host="board.example",   # 有密码也挡跨站请求
                                    headers=dict(basic(secret), **{"Content-Type": "application/json", "Origin": "https://evil.example"}))
        self.assertEqual(status, 403)

        # 密码不对时会等一下再回答; 没带密码的第一次请求(浏览器还没弹框)和密码对的请求都不等
        del self.pauses[:]
        self.assertEqual(self.request("GET", "/api/meta", port=port)[0], 401)
        self.assertEqual(self.request("GET", "/api/meta", headers=basic(secret), port=port)[0], 200)
        self.assertEqual(self.pauses, [])
        self.assertEqual(self.request("GET", "/api/meta", headers=basic("wrong password"), port=port)[0], 401)
        self.assertEqual(self.request("GET", "/api/meta", headers={"Authorization": "Basic !!!"}, port=port)[0], 401)
        self.assertEqual(self.pauses, [pw.LOGIN_DELAY, pw.LOGIN_DELAY])

    def test_refused_post_with_a_password_closes_the_connection_cleanly(self):
        server = self.serve(password="long enough password")
        port = server.server_address[1]
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        self.addCleanup(connection.close)
        connection.request("POST", "/api/watchlist", body=json.dumps({"items": []}), headers={"Content-Type": "application/json"})
        response = connection.getresponse()
        self.assertEqual((response.status, response.getheader("Connection")), (401, "close"))   # 请求体没读: 不留在连接上
        response.read()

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

    def test_order_book_and_counterparties_without_a_connection(self):
        meta = self.get_json("/api/meta")
        self.assertEqual((meta["apiCheck"], meta["graphql"]), (False, pw.GRAPHQL_URL))
        book = self.get_json("/api/book")
        self.assertEqual((book["enabled"], book["book"], book["error"]), (False, None, None))
        self.assertEqual(self.get_json("/api/book?round=next")["enabled"], False)

        versus = self.get_json(f"/api/versus?date=2026-12-03&address={ME}")
        self.assertEqual((versus["online"], versus["rounds"], versus["done"], versus["pending"], versus["failed"], versus["rows"]),
                         (False, 2, 0, 0, 2, []))
        self.assertEqual(tuple(versus["fields"]), pw.VERSUS_FIELDS)
        meetings = self.get_json(f"/api/versus?date=2026-12-03&address={ME}&peer={OTHER}&brief=1")
        self.assertEqual((meetings["peer"], tuple(meetings["fields"]), meetings["rows"]), (OTHER, pw.MEETING_FIELDS, []))
        for path in ("/api/versus", "/api/versus?date=2026-12-03", "/api/versus?date=2026-12-03&address=0x123",
                     f"/api/versus?date=2026-12-03&address={ME}&peer=someone", f"/api/versus?date=2026-12-03&address={ME},{ME2}",
                     f"/api/versus?date=2099-01-01&address={ME}", f"/api/versus?date=tomorrow&address={ME}", f"/api/versus?address={ME}"):
            self.assertTrue(self.get_json(path, expect=400)["error"], path)

    def test_api_user_flags_can_be_imported_and_read_back(self):
        origin = f"http://127.0.0.1:{self.port}"
        before = self.get_json("/api/flags")
        self.assertEqual((before["state"], before["known"], before["api"]), ("off", 0, []))
        saved = self.post_json("/api/flags", {"results": {ME: True, ME2: False, STRANGER: None}, "source": "import"}, headers={"Origin": origin})
        self.assertEqual(saved, {"saved": 3})
        summary = self.get_json("/api/flags")
        self.assertEqual((summary["state"], summary["known"], summary["api"]), ("off", 3, [ME.lower()]))
        answer = self.post_json("/api/flags", {"addresses": [ME, ME2, STRANGER, OTHER]})
        self.assertEqual(answer["flags"], {ME.lower(): pw.FLAG_YES, ME2.lower(): pw.FLAG_NO, STRANGER.lower(): pw.FLAG_NONE})
        self.assertEqual((answer["pending"], answer["state"]), (0, "off"))        # 没联网: 不知道的就是不知道, 不去查
        both = self.post_json("/api/flags", {"results": {OTHER: True}, "source": "browser", "addresses": [OTHER]})
        self.assertEqual((both["saved"], both["flags"]), (1, {OTHER.lower(): pw.FLAG_YES}))
        self.assertEqual(self.post_json("/api/flags", {}), {})

        crowd = ["0x" + format(index, "040x") for index in range(pw.MAX_FLAGS + 1)]
        refused = [
            {"results": {ME: False}, "source": "auto"}, {"results": {ME: False}}, {"results": [ME], "source": "import"},
            {"results": {"nope": True}, "source": "import"}, {"results": {ME: "yes"}, "source": "import"},
            {"results": {ME: False, "0x12": True}, "source": "browser"},
            {"addresses": ["nope"]}, {"addresses": ME}, {"addresses": crowd}, [], "text", None,
        ]
        for body in refused:
            self.assertTrue(self.post_json("/api/flags", body, expect=400)["error"], body if len(str(body)) < 200 else "太多地址")
        self.assertEqual(self.post_json("/api/flags", {"addresses": crowd[:pw.MAX_FLAGS]})["flags"], {})
        # 别的网站不能替用户往看板里写标记
        for headers, expected in (({"Content-Type": "text/plain"}, 400), ({"Content-Type": "application/json", "Origin": "http://evil.example"}, 403)):
            status, _, _ = self.request("POST", "/api/flags", body={"results": {ME: False}, "source": "import"}, headers=headers)
            self.assertEqual(status, expected, headers)
        self.assertEqual(self.get_json("/api/flags")["api"], sorted([ME.lower(), OTHER.lower()]))   # 被拒绝的请求一个都没生效
        self.assertEqual(self.graph.calls, [])                     # 没联网的看板不会去网站查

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

    def test_order_book(self):
        saved = pw.BOOK_FIRST_WAIT
        pw.BOOK_FIRST_WAIT = 0.05                                  # 测试里后台线程没有开, 不用等它
        self.addCleanup(setattr, pw, "BOOK_FIRST_WAIT", saved)
        current = self.engine().round_start(self.clock.now)
        self.api.categories[slug_of(current)] = {"markets": [make_market(41, current, None)]}
        self.api.categories[slug_of(current + 300)] = {"markets": [make_market(42, current + 300, None)]}
        self.api.books[41] = {"bids": [[0.48, 100], [0.5, 20]], "asks": [[0.52, 30]], "updateTimestampMs": current * 1000}
        self.api.books[42] = {"bids": [], "asks": [[0.6, 5]], "updateTimestampMs": current * 1000}

        first = self.get_json("/api/book")                         # 页面第一次来问: 还没拉到
        self.assertEqual((first["enabled"], first["start"], first["book"], first["error"]), (True, current, None, None))
        self.app.book.poll()                                       # 测试里手动走一步(真的服务里是后台线程每秒在走)
        book = self.get_json("/api/book")
        self.assertEqual((book["ahead"], book["marketId"], book["outcomes"]), (0, 41, ["Up", "Down"]))
        self.assertEqual((book["book"]["bids"], book["book"]["asks"]), ([[0.5, 20.0], [0.48, 100.0]], [[0.52, 30.0]]))
        self.assertEqual(self.api.count("/markets/42/"), 0)        # 没人看下一轮: 不拉

        self.get_json("/api/book?round=next")
        self.app.book.poll()
        following = self.get_json("/api/book?round=next")
        self.assertEqual((following["ahead"], following["start"], following["marketId"]), (1, current + 300, 42))
        self.assertEqual(following["book"]["asks"], [[0.6, 5.0]])
        self.assertEqual(self.get_json("/api/book?round=whatever")["ahead"], 0)

    def test_counterparties(self):
        path = f"/api/versus?date=2026-12-03&address={ME}"
        self.api.rounds.update({slug_of(MIDNIGHT): round_events(MIDNIGHT, winner="Up"),
                                slug_of(MIDNIGHT + 300): round_events(MIDNIGHT + 300, winner="Down")})
        self.app.versus.batch, self.app.versus.wait = 1, 10
        first = self.get_json(path + "&brief=1")
        self.assertEqual((first["online"], first["rounds"], first["done"], first["pending"], first["rows"]), (True, 2, 1, 1, None))
        info = self.get_json(path + "&brief=1")
        self.assertEqual((info["done"], info["pending"], info["failed"], info["error"]), (2, 0, 0, None))
        self.assertEqual(info["rows"], [[OTHER, 2, 2, usd(100), 0, usd(100), usd(200), 0, MIDNIGHT + 360]])   # 一轮赢它 50, 一轮输它 50
        meetings = self.get_json(path + f"&peer={OTHER}")
        self.assertEqual([row[:2] for row in meetings["rows"]], [[MIDNIGHT, 1], [MIDNIGHT + 300, 1]])
        self.assertEqual(self.api.count("/orders/matches"), 2)

    def test_api_user_lookups(self):
        self.assertTrue(self.get_json("/api/meta")["apiCheck"])
        self.graph.users.update({ME.lower(): True, ME2.lower(): False})
        self.app.flags.pause = 0
        first = self.post_json("/api/flags", {"addresses": [ME, ME2, OTHER]})
        self.assertEqual(first, {"flags": {}, "pending": 3, "state": "ok", "reason": ""})
        self.app.flags.start()                                     # 真的服务里随看板一起启动
        for _ in range(1000):
            if self.get_json("/api/flags")["known"] == 3:
                break
            time.sleep(0.01)
        answer = self.post_json("/api/flags", {"addresses": [ME, ME2, OTHER]})
        self.assertEqual(answer, {"flags": {ME.lower(): pw.FLAG_YES, ME2.lower(): pw.FLAG_NO, OTHER.lower(): pw.FLAG_NONE},
                                  "pending": 0, "state": "ok", "reason": ""})
        self.assertEqual(self.get_json("/api/flags"), {"state": "ok", "reason": "", "known": 3, "api": [ME.lower()]})

        # 网站开始拒绝看板服务: 页面会被告知, 改由浏览器自己去问, 问到的结果交回来存着
        self.graph.script.append((403, {"content-type": "text/html"}, b"<html>blocked</html>"))
        self.post_json("/api/flags", {"addresses": [STRANGER]})
        for _ in range(1000):
            if self.get_json("/api/flags")["state"] == "blocked":
                break
            time.sleep(0.01)
        blocked = self.post_json("/api/flags", {"addresses": [STRANGER, OTHER2]})
        self.assertEqual((blocked["flags"], blocked["pending"], blocked["state"]), ({}, 0, "blocked"))
        self.assertIn("HTTP 403", blocked["reason"])
        calls = len(self.graph.calls)
        saved = self.post_json("/api/flags", {"results": {STRANGER: True}, "source": "browser", "addresses": [STRANGER, OTHER2]})
        self.assertEqual((saved["saved"], saved["flags"], saved["state"]), (1, {STRANGER.lower(): pw.FLAG_YES}, "blocked"))
        self.assertEqual(self.cache.get_flags([STRANGER])[STRANGER.lower()][:2], (pw.FLAG_YES, "browser"))
        self.assertEqual(len(self.graph.calls), calls)             # 被拒绝以后看板服务没有再发请求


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
        self.assertEqual(data["flags"], {})

    def test_snapshot_carries_known_api_user_flags_but_never_looks_any_up(self):
        online = pw.App(self.engine(), pw.Watchlist(None), FakeApi(), RATE, auto_days=-1, flag_transport=self.graph)
        self.addCleanup(online.stop)
        self.assertTrue(online.meta()["apiCheck"])
        online.flags.store({ME: True, OTHER: False, STRANGER: True}, "import")
        data = json.loads(embedded(online.snapshot([DAY])))
        self.assertEqual(data["flags"], {ME.lower(): pw.FLAG_YES, OTHER.lower(): pw.FLAG_NO})    # 只带榜上有的地址
        self.assertEqual((data["meta"]["apiCheck"], data["meta"]["online"]), (False, False))   # 打开快照的人不会因此去连任何网站
        self.assertEqual(self.graph.calls, [])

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

    def page(self, body):
        """不开浏览器, 只加载页面的工具函数和数据层, 再执行 body(用 input 取输入, 用 output(...) 交结果)。"""
        files = [os.path.join(pw.WEB_DIR, "js", name) for name in ("util.js", "data.js")]
        return ("global.window = global;"
                + "".join(f"require({json.dumps(name)});" for name in files)
                + "const input = JSON.parse(require('fs').readFileSync(0, 'utf8'));"
                + "const output = (value) => process.stdout.write(JSON.stringify(value));"
                + body)

    def test_api_user_results_can_be_imported_in_several_shapes(self):
        profile = "https://predict.fun/profile/"
        texts = {
            # predict.fun 页面上那个批量查询脚本导出的 CSV: 带 BOM, 每一格都加了引号
            "csv": "﻿" + "\r\n".join([
                '"地址","用户名","API用户","主页链接","错误信息"',
                f'"{ME}","阿猫","是","{profile}{ME}",""',
                f'"{ME2}","","否","{profile}{ME2}",""',
                f'"{OTHER}","","未找到","",""',
                f'"{OTHER2}","","错误","","HTTP 500"',
                f'"{STRANGER}","名字里有,逗号 和 ""引号""","是","",""',
                '"不是地址","","是","",""',
            ]) + "\r\n",
            "english": f"address,isApiUser\n{ME},true\n{ME2},false\n",
            "lines": "\n".join([f"{ME} 是", f"{ME2},否", f"{OTHER}\tno", f"'{OTHER2} yes", "", "随手写的一行", STRANGER]),
            "object": json.dumps({ME: True, ME2: False, OTHER: None, OTHER2: "是", "0x12": True, STRANGER: "也许"}),
            "array": json.dumps([{"address": ME, "isApiUser": True}, {"地址": ME2, "API用户": "否"}, {"address": OTHER, "api": False},
                                 None, {"address": "x", "isApiUser": True}]),
            "broken": "{" + f"{ME} 是",
            "empty": "  \n ",
        }
        script = self.page("const found = {}; for (const name of Object.keys(input)) found[name] = PB.data.parseFlags(input[name]); output(found);")
        found = self.run_node(script, texts)
        self.assertEqual(found["csv"], {"results": {ME: True, ME2: False, OTHER: None, STRANGER: True}, "skipped": 2})
        self.assertEqual(found["english"], {"results": {ME: True, ME2: False}, "skipped": 0})
        self.assertEqual(found["lines"], {"results": {ME: True, ME2: False, OTHER: False, OTHER2: True}, "skipped": 2})
        self.assertEqual(found["object"], {"results": {ME: True, ME2: False, OTHER: None, OTHER2: True}, "skipped": 2})
        self.assertEqual(found["array"], {"results": {ME: True, ME2: False, OTHER: False}, "skipped": 1})
        self.assertEqual(found["broken"], {"results": {}, "skipped": 1})
        self.assertEqual(found["empty"], {"results": {}, "skipped": 0})
        # 页面解析出来的东西, 看板服务原样收得下
        cache = pr.Cache(":memory:")
        self.addCleanup(cache.close)
        self.assertEqual(pw.ApiUsers(cache, enabled=False).store(found["csv"]["results"], "import"), 4)

    def test_order_book_views_and_the_buy_estimate(self):
        book = {"bids": [[0.5, 20], [0.48, 100]], "asks": [[0.52, 30], [0.55, 7]]}
        script = self.page(
            "output({"
            "up: PB.calc.bookSides(input.book, 0), down: PB.calc.bookSides(input.book, 1), blank: PB.calc.bookSides({}, 1),"
            "sweeps: input.sweeps.map((item) => PB.calc.sweep(item[0], item[1]))"
            "});")
        ladder = [[0.52, 50], [0.55, 100], [0.6, 1000]]
        sweeps = [[ladder, 81], [ladder, 10], [[[0.5, 10]], 20], [[], 10], [ladder, 0], [[[0, 5], [0.5, 0], [0.4, 10]], 2]]
        found = self.run_node(script, {"book": book, "sweeps": sweeps})
        self.assertEqual(found["up"], book)
        # 想卖 Up 的挂单就是想买 Down 的: 两边对调, 价格取补数, 最优的一档还是在前
        self.assertEqual(found["down"], {"bids": [[0.48, 30], [0.45, 7]], "asks": [[0.5, 20], [0.52, 100]]})
        self.assertEqual(found["blank"], {"bids": [], "asks": []})

        def rounded(result):
            return {key: round(value, 6) if isinstance(value, float) else value for key, value in result.items()}

        results = [rounded(item) for item in found["sweeps"]]
        self.assertEqual(results[0], {"shares": 150, "spent": 81, "average": 0.54, "levels": 2, "worst": 0.55, "short": False})   # 26 + 55
        self.assertEqual(results[1], {"shares": round(10 / 0.52, 6), "spent": 10, "average": 0.52, "levels": 1, "worst": 0.52, "short": False})
        self.assertEqual(results[2], {"shares": 10, "spent": 5, "average": 0.5, "levels": 1, "worst": 0.5, "short": True})         # 卖盘不够
        self.assertEqual(results[3], {"shares": 0, "spent": 0, "average": None, "levels": 0, "worst": None, "short": True})
        self.assertEqual(results[4], {"shares": 0, "spent": 0, "average": None, "levels": 0, "worst": None, "short": False})
        self.assertEqual(results[5], {"shares": 5, "spent": 2, "average": 0.4, "levels": 1, "worst": 0.4, "short": False})         # 看不懂的档位跳过


# --------------------------------------------------------------------------- #
# 订单簿录制与策略分析(predict-book)
# --------------------------------------------------------------------------- #
class FakeRun:
    """代替 subprocess.run: 记下每一次调用, 按命令给出事先准备好的结果。"""

    def __init__(self):
        self.calls = []
        self.replies = {}        # 命令 -> (返回码, 标准输出, 标准错误), 或者一个要抛出的异常

    def __call__(self, argv, **kwargs):
        self.calls.append((list(argv), kwargs))
        reply = self.replies.get(argv[1], (0, b"{}", b""))
        if isinstance(reply, BaseException):
            raise reply
        return subprocess.CompletedProcess(argv, reply[0], reply[1], reply[2])

    def last(self):
        return self.calls[-1][0]


class FakeChild:
    """代替录制进程: 说几句话, 然后一直"跑"到让它退出为止。"""

    def __init__(self, lines, code=0, linger=True, stubborn=False):
        self.released = threading.Event()
        if not linger:
            self.released.set()
        self.lines, self.code, self.stubborn = list(lines), code, stubborn
        self.closed = self.killed = False
        self.stdin = self
        self.stderr = self.speak()

    def speak(self):
        for line in self.lines:
            yield line
        self.released.wait(10)

    def close(self):              # 标准输入被关上: 正常的录制进程会就此收尾
        self.closed = True
        if not self.stubborn:
            self.released.set()

    def poll(self):
        return self.code if self.released.is_set() else None

    def wait(self, timeout=None):
        if not self.released.wait(timeout):
            raise subprocess.TimeoutExpired("predict-book", timeout)
        return self.code

    def kill(self):
        self.killed = True
        self.released.set()


class BookLabTests(HttpCase):
    TOOL = "/opt/tools/predict-book"

    def make_app(self, client=None):
        self.graph = FakeGraph()
        self.runner = FakeRun()
        with mock.patch.dict(os.environ, {"PREDICT_API_KEY": "sk-test-not-real"}):
            self.lab = pw.BookLab(self.TOOL, self.folder, SERIES, "UTC+08:00", run=self.runner)
        return pw.App(self.engine(), pw.Watchlist(self.watch_path), client, RATE, workers=2, auto_days=-1,
                      log=lambda message: None, flag_transport=self.graph, lab=self.lab)

    def common(self):
        return [f"--cache-dir={self.folder}", f"--series={SERIES}", "--tz=UTC+08:00"]

    def test_page_requests_become_checked_arguments(self):
        self.assertEqual(self.get_json("/api/meta")["lab"],
                         {"available": True, "managed": False, "maxDays": pw.BOOK_MAX_DAYS, "maxGrid": pw.BOOK_MAX_GRID})
        self.runner.replies["status"] = (0, json.dumps({"exists": True, "path": "/srv/data/predict_book.sqlite3", "rounds": 3}).encode(), b"")
        status = self.get_json("/api/recorder")
        self.assertEqual(status["store"], {"exists": True, "rounds": 3})          # 服务器上的路径不给页面
        self.assertEqual((status["available"], status["managed"], status["running"], status["error"]), (True, False, False, None))
        self.assertEqual(self.runner.last(), [self.TOOL, "status", "--json", *self.common()])
        argv, kwargs = self.runner.calls[-1]
        self.assertNotIn("shell", kwargs)                                        # 参数是一个个传的, 不经过 shell
        self.assertNotIn("PREDICT_API_KEY", kwargs["env"])                       # 只读本地文件的分析用不着 Key
        self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)

        self.get_json("/api/recorded")
        self.assertEqual(self.runner.last(), [self.TOOL, "rounds", "--json", *self.common(), "--date=2026-12-03", "--days=1"])
        self.get_json("/api/recorded?date=2026-12-02&days=2")
        self.assertEqual(self.runner.last()[-2:], ["--date=2026-12-02", "--days=2"])

        self.get_json("/api/calibration?days=7&at=120,60&buckets=5&budgets=100,500&stale=4")
        self.assertEqual(self.runner.last(), [self.TOOL, "analyze", "--json", *self.common(), "--date=2026-12-03", "--days=7",
                                              "--at=120,60", "--buckets=5", "--budgets=100,500", "--max-stale=4"])

        self.get_json("/api/backtest?side=Favorite,underdog&from=240,120&to=5&min=0.5&max=0.9,1&lookback=30&move=0.05"
                      "&tp=none,0.05&sl=0.1&exit=none&spread=0.02&stake=50&latency=0.25&sort=roi&top=10&entries=5")
        self.assertEqual(self.runner.last(), [
            self.TOOL, "backtest", "--json", *self.common(), "--date=2026-12-03", "--days=1",
            "--side=favorite,underdog", "--from=240,120", "--to=5", "--min-price=0.5", "--max-price=0.9,1", "--lookback=30",
            "--min-move=0.05", "--take-profit=none,0.05", "--stop-loss=0.1", "--exit-at=none",
            "--max-spread=0.02", "--stake=50", "--latency=0.25", "--sort=roi", "--top=10", "--min-entries=5"])
        self.get_json("/api/backtest")                                           # 什么都不给: 用 predict-book 自己的默认值
        self.assertEqual(self.runner.last(), [self.TOOL, "backtest", "--json", *self.common(), "--date=2026-12-03", "--days=1"])

        self.get_json("/api/replay?start=1796270400&at=-5")
        self.assertEqual(self.runner.last(), [self.TOOL, "show", "--json", *self.common(), "--round=1796270400", "--at=-5"])
        self.get_json("/api/replay?start=1796270400")
        self.assertEqual(self.runner.last()[-1], "--round=1796270400")

    def test_anything_unexpected_is_refused_before_the_program_runs(self):
        many = ",".join(["60"] * 30)
        for path in (
            "/api/backtest?side=favorite%7Crm",
            "/api/backtest?side=--help",
            "/api/backtest?from=--version",
            "/api/backtest?from=60&to=5%20--csv%3D/tmp/x",
            "/api/backtest?stake=1e9",
            "/api/backtest?stake=100,200",
            "/api/backtest?tp=nope",
            "/api/backtest?sort=name",
            "/api/backtest?days=99",
            "/api/backtest?days=two",
            "/api/backtest?date=2026-13-40",
            "/api/calibration?buckets=500",
            "/api/calibration?at=" + many,
            "/api/calibration?budgets=-5",
            "/api/replay",
            "/api/replay?start=abc",
            "/api/replay?start=12",
            "/api/replay?start=1796270400&at=999999",
            "/api/replay?start=1796270400&at=1.5",
            "/api/recorded?days=0",
        ):
            self.assertIn("error", self.get_json(path, expect=400), path)
        self.assertEqual(self.runner.calls, [])

        # 批量比较的组数有上限; 追涨 / 抄底才用得上的两个参数, 只在选了它们时才算进组数
        tens = ",".join(str(value) for value in range(10, 110, 10))
        grid = f"/api/backtest?from={tens}&to=1,2,3,4,5&lookback={tens}&move=0.01,0.02"
        self.assertIn("太多", self.get_json(grid + "&side=momentum", expect=400)["error"])
        self.assertEqual(self.runner.calls, [])
        self.get_json(grid + "&side=favorite")
        self.assertEqual(len(self.runner.calls), 1)

    def test_failures_of_the_program_are_explained(self):
        self.runner.replies["analyze"] = (1, b"", "错误: 还没有录制数据(x 不存在)。先运行 predict-book record 录一段时间。\n".encode("utf-8"))
        self.assertTrue(self.get_json("/api/calibration", expect=400)["error"].startswith("还没有录制数据"))
        self.runner.replies["backtest"] = subprocess.TimeoutExpired("predict-book", 60)
        self.assertIn("没算完", self.get_json("/api/backtest", expect=400)["error"])
        self.runner.replies["show"] = OSError("boom")
        self.assertIn("启动不了", self.get_json("/api/replay?start=1796270400", expect=400)["error"])
        self.runner.replies["rounds"] = (0, b"not json", b"")
        self.assertNotIn("not json", json.dumps(self.get_json("/api/recorded", expect=500)))
        self.runner.replies["rounds"] = (2, b"", b"")
        self.assertIn("代码 2", self.get_json("/api/recorded", expect=400)["error"])
        # 录制状态查不出来: 页面照样能打开, 原因写在里面
        self.runner.replies["status"] = (1, b"", "错误: 打不开数据文件\n".encode("utf-8"))
        status = self.get_json("/api/recorder")
        self.assertEqual((status["store"], status["error"]), (None, "打不开数据文件"))
        # 出了错也要把"同时只算几个"的名额还回去
        for _ in range(pw.BOOK_JOBS):
            self.assertTrue(self.lab.slots.acquire(blocking=False))
        with mock.patch.object(pw, "BOOK_BUSY_WAIT", 0.01):
            self.assertIn("没算完", self.get_json("/api/backtest?side=up", expect=400)["error"])     # 名额占满: 排不上
            self.get_json("/api/recorder")                                                              # 看状态不用排队
        for _ in range(pw.BOOK_JOBS):
            self.lab.slots.release()

    def test_without_the_program_the_page_says_what_to_do(self):
        app = pw.App(self.engine(), pw.Watchlist(None))
        self.addCleanup(app.stop)
        self.assertEqual(app.meta()["lab"]["available"], False)
        status = app.lab.status()
        self.assertEqual((status["available"], status["managed"], status["store"]), (False, False, None))
        self.assertIn("cargo build --release", status["error"])
        with self.assertRaises(pw.BadRequest):
            app.lab.call("analyze")
        app.lab.start()           # 没有程序: 什么也不启动
        self.assertIsNone(app.lab.thread)

    def test_the_program_is_looked_up_where_told(self):
        tool = os.path.join(self.folder, "predict-book")
        with open(tool, "w", encoding="utf-8") as handle:
            handle.write("#!/bin/sh\n")
        os.chmod(tool, 0o755)
        self.assertEqual(pw.find_book_tool(tool), tool)
        with mock.patch.dict(os.environ, {pw.BOOK_BIN_ENV: tool}):
            self.assertEqual(pw.find_book_tool(), tool)
        with self.assertRaises(ValueError):
            pw.find_book_tool(os.path.join(self.folder, "missing"))
        os.chmod(tool, 0o644)     # 不能执行的文件不算
        with self.assertRaises(ValueError):
            pw.find_book_tool(tool)

    def test_recording_is_opt_in_and_needs_a_key(self):
        tool = os.path.join(self.folder, "predict-book")
        with open(tool, "w", encoding="utf-8") as handle:
            handle.write("#!/bin/sh\n")
        os.chmod(tool, 0o755)

        def lab(*extra, env=None):
            args = pw.build_parser().parse_args(["--cache-dir", self.folder, "--book-bin", tool, *extra])
            with mock.patch.dict(os.environ, env or {}, clear=True):
                return pw.make_lab(args, SERIES, CST)

        key = {"PREDICT_API_KEY": "sk-test-not-real"}
        self.assertFalse(lab(env=key).record)                                    # 默认不录
        self.assertFalse(lab("--record").record)                                 # 主网没有 Key: 录不了
        self.assertTrue(lab("--record", env=key).record)
        self.assertTrue(lab(env=dict(key, PREDICT_RECORD="1")).record)
        self.assertFalse(lab(env=dict(key, PREDICT_RECORD="0")).record)
        self.assertFalse(lab("--record", "--offline", env=key).record)
        self.assertFalse(lab("--record", "--export", "x.html", env=key).record)
        self.assertTrue(lab("--record", "--testnet").record)
        made = lab("--record", "--api-key", "sk-from-argument", "--base-url", "http://127.0.0.1:9")
        self.assertTrue(made.record)
        self.assertEqual(made.record_env["PREDICT_API_KEY"], "sk-from-argument")
        self.assertNotIn("PREDICT_API_KEY", made.plain_env)
        self.assertEqual(made.common, [f"--cache-dir={self.folder}", f"--series={SERIES}", "--tz=UTC+08:00", "--base-url=http://127.0.0.1:9"])
        self.assertNotIn("sk-from-argument", " ".join(made.common))             # Key 不出现在命令行上

    def test_the_recorder_is_started_watched_restarted_and_stopped(self):
        children = [FakeChild([b"[12-03 12:00:00] first try\n"], code=7, linger=False),
                    FakeChild(["[12-03 12:00:05] 开始录制\n".encode("utf-8")])]
        spawned, logs = [], []

        def popen(argv, **kwargs):
            spawned.append((list(argv), kwargs))
            return children[len(spawned) - 1]

        with mock.patch.object(pw, "BOOK_RESTART", (0.01, 0.01, 0.01)):
            lab = pw.BookLab(self.TOOL, self.folder, SERIES, "UTC+08:00", record=True, api_key="sk-test-not-real",
                             log=logs.append, run=self.runner, popen=popen)
            self.addCleanup(lab.stop)
            lab.start()
            deadline = time.time() + 10
            while time.time() < deadline and not any("开始录制" in line for line in logs):
                time.sleep(0.01)
            self.assertEqual(len(spawned), 2, logs)                               # 第一个进程退出后重启了一次
            argv, kwargs = spawned[0]
            self.assertEqual(argv, [self.TOOL, "record", "--stop-with-stdin", *self.common()])
            self.assertEqual(kwargs["env"]["PREDICT_API_KEY"], "sk-test-not-real")
            self.assertNotIn("sk-test-not-real", " ".join(argv))
            self.assertEqual(kwargs["stdin"], subprocess.PIPE)                    # 靠关掉标准输入来让它停
            status = lab.status()
            self.assertEqual((status["managed"], status["running"], status["exit"]), (True, True, 7))
            self.assertEqual(status["log"][0], "[12-03 12:00:00] first try")
            self.assertIn("[12-03 12:00:05] 开始录制", status["log"])
            self.assertTrue(any("退出了(代码 7)" in line for line in status["log"]))
            self.assertIn("[录制] [12-03 12:00:00] first try", logs)
            lab.stop()
        self.assertTrue(children[1].closed)
        self.assertFalse(children[1].killed)
        self.assertFalse(lab.thread.is_alive())
        self.assertEqual(len(spawned), 2)                                         # 看板自己退出时不再重启
        self.assertFalse(lab.status()["running"])

    def test_the_dashboard_yields_to_another_recorder_and_takes_over_later(self):
        busy = pw.BOOK_BUSY_EXIT
        children = [FakeChild([], code=busy, linger=False), FakeChild([], code=busy, linger=False),
                    FakeChild(["[12-03 12:01:00] 开始录制\n".encode("utf-8")])]
        spawned, logs = [], []

        def popen(argv, **kwargs):
            spawned.append(list(argv))
            return children[len(spawned) - 1]

        # 普通的意外退出要等 30 秒才重启; "已经有人在录"不算出错, 按另一个间隔来
        with mock.patch.object(pw, "BOOK_RESTART", (30, 30, 30)), mock.patch.object(pw, "BOOK_BUSY_RETRY", 0.01):
            lab = pw.BookLab(self.TOOL, self.folder, SERIES, "UTC+08:00", record=True, api_key="sk-test-not-real",
                             log=logs.append, run=self.runner, popen=popen)
            self.addCleanup(lab.stop)
            lab.start()
            deadline = time.time() + 10
            while time.time() < deadline and not any("开始录制" in line for line in logs):
                time.sleep(0.01)
            self.assertEqual(len(spawned), 3, logs)                               # 对方停了以后, 第三次启动接手成功
            self.assertEqual(sum("已经有另一个录制程序" in line for line in logs), 1, logs)   # 只说一次, 不刷屏
            self.assertFalse(any("退出了" in line for line in logs), logs)
            status = lab.status()
            self.assertEqual((status["running"], status["exit"]), (True, busy))
            lab.stop()
        self.assertTrue(children[2].closed)

    def test_a_recorder_that_will_not_stop_is_killed(self):
        child = FakeChild([b"hello\n"], stubborn=True)
        lab = pw.BookLab(self.TOOL, self.folder, SERIES, "UTC+08:00", record=True, api_key="sk-test-not-real",
                         run=self.runner, popen=lambda argv, **kwargs: child)
        lab.start()
        deadline = time.time() + 10
        while time.time() < deadline and lab.child is None:
            time.sleep(0.01)
        with mock.patch.object(pw, "BOOK_STOP_WAIT", 0.05):
            lab.stop()
        self.assertTrue(child.closed and child.killed)
        self.assertFalse(lab.thread.is_alive())


def book_frame(bids, asks):
    """predict-book 存盘格式里的一个完整帧: 标志字节(1 = 完整帧), 然后买盘、卖盘各一段:
    档数, 再是一对对(档位与上一档的差, 数量), 全部是 varint。档位 = 价格 × 100, 数量的单位是 0.01 份。"""
    def varint(value):
        out = bytearray()
        while value >= 0x80:
            out.append((value & 0x7F) | 0x80)
            value >>= 7
        out.append(value)
        return bytes(out)

    out = bytearray([1])
    for levels in (bids, asks):
        out += varint(len(levels))
        last = 0
        for tick, quantity in sorted(levels):
            out += varint(tick - last) + varint(quantity)
            last = tick
    return bytes(out)


def write_book_db(path, rounds):
    """照 predict-book 的存盘格式写一个小数据库。rounds: [(开始时间, 结果, 买一档, 卖一档)], 每轮每秒一帧, 每档 1000 份。"""
    db = sqlite3.connect(path)
    db.executescript(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);"
        "CREATE TABLE rounds (series TEXT NOT NULL, start INTEGER NOT NULL, end INTEGER NOT NULL, market_id INTEGER NOT NULL,"
        " title TEXT, precision INTEGER NOT NULL, fee_bps INTEGER NOT NULL, status TEXT, start_price REAL, end_price REAL,"
        " result TEXT, frames INTEGER, first_ms INTEGER, last_ms INTEGER, gap_ms INTEGER, PRIMARY KEY (series, start));"
        "CREATE TABLE frames (market_id INTEGER NOT NULL, recv_ms INTEGER NOT NULL, upd_ms INTEGER NOT NULL, data BLOB NOT NULL,"
        " PRIMARY KEY (market_id, recv_ms)) WITHOUT ROWID;"
        "INSERT INTO meta VALUES ('schema', '1');")
    for index, (start, result, bid, ask) in enumerate(rounds):
        market = 9000 + index
        db.execute("INSERT INTO rounds VALUES (?, ?, ?, ?, ?, 2, 200, 'RESOLVED', 56000.0, 56010.0, ?, 301, ?, ?, 1000)",
                   (SERIES, start, start + 300, market, "测试轮", result, start * 1000 + 150, (start + 300) * 1000 + 150))
        data = book_frame([(bid - 1, 100000), (bid, 100000)], [(ask, 100000), (ask + 1, 100000)])
        db.executemany("INSERT INTO frames VALUES (?, ?, ?, ?)",
                       [(market, (start + second) * 1000 + 150, (start + second) * 1000, data) for second in range(301)])
    db.commit()
    db.close()


def real_book_tool():
    try:
        return pw.find_book_tool()
    except ValueError:
        return None


@unittest.skipUnless(real_book_tool(), "没有编译 predict-book(cargo build --release), 跳过和真程序一起跑的测试")
class BookToolTests(HttpCase):
    """用真的 predict-book 程序读一份照它的存盘格式写出来的数据, 走一遍页面会发的请求。"""

    def make_app(self, client=None):
        self.graph = FakeGraph()
        first = MIDNIGHT + 11 * 3600 + 1800                  # 北京时间 12 月 3 日 11:30 起的三轮: Up 一直报 0.70 / 0.72
        self.starts = [first, first + 300, first + 600]
        write_book_db(os.path.join(self.folder, "predict_book.sqlite3"),
                      [(self.starts[0], "up", 70, 72), (self.starts[1], "up", 70, 72), (self.starts[2], "down", 70, 72)])
        lab = pw.BookLab(real_book_tool(), self.folder, SERIES, "UTC+08:00")
        return pw.App(self.engine(), pw.Watchlist(self.watch_path), client, RATE, workers=2, auto_days=-1,
                      log=lambda message: None, flag_transport=self.graph, lab=lab)

    def test_recorded_books_are_read_analysed_and_backtested(self):
        status = self.get_json("/api/recorder")
        store = status["store"]
        self.assertEqual((status["available"], status["error"]), (True, None))
        self.assertEqual((store["exists"], store["rounds"], store["resolved"], store["frames"], store["recording"]), (True, 3, 3, 903, False))
        self.assertNotIn("path", store)

        rounds = self.get_json("/api/recorded?date=2026-12-03")["rounds"]
        self.assertEqual([item["start"] for item in rounds], self.starts)
        self.assertEqual([item["result"] for item in rounds], ["up", "up", "down"])
        self.assertEqual(rounds[0]["time"], "2026-12-03 11:30")
        self.assertEqual(self.get_json("/api/recorded?date=2026-12-02")["rounds"], [])

        analysis = self.get_json("/api/calibration?date=2026-12-03&at=60&buckets=10")
        self.assertEqual((analysis["rounds"], analysis["resolved"], analysis["up"], analysis["down"]), (3, 3, 2, 1))
        up, down = analysis["calibration"][0]["cells"][7], analysis["calibration"][0]["cells"][3]
        self.assertEqual((up["n"], up["wins"], down["n"], down["wins"]), (3, 2.0, 3, 1.0))      # Down 的卖一价是 1 - 0.70 = 0.30
        self.assertAlmostEqual(up["avgPrice"], 0.72)
        self.assertAlmostEqual(analysis["liquidity"][0]["spread"], 0.02)

        # 买热门方: 三轮都以 0.72 买到 Up, 赢两轮。手续费 = 2% × min(0.72, 0.28) × 份数, 从到手的份数里扣
        shares = 100 / 0.72 * (1 - 0.02 * 0.28 / 0.72)
        back = self.get_json("/api/backtest?date=2026-12-03&from=60&to=5&stake=100&latency=0.5")
        self.assertEqual((back["rounds"], back["entries"], back["wins"]), (3, 3, 2))
        self.assertAlmostEqual(back["pnl"], 2 * (shares - 100) - 100, delta=0.05)
        self.assertEqual([trade["side"] for trade in back["trades"]], ["Up", "Up", "Up"])
        self.assertEqual([trade["round"] for trade in back["trades"]], self.starts)
        self.assertEqual(back["days"][0]["day"], "2026-12-03")

        grid = self.get_json("/api/backtest?date=2026-12-03&side=favorite,underdog&from=120,60&to=5")
        self.assertEqual((grid["combinations"], len(grid["results"])), (4, 4))
        self.assertEqual(grid["results"][0]["strategy"]["side"], "underdog")                    # 0.30 买 Down, 三轮赢一轮, 是赚的
        self.assertGreater(grid["results"][0]["pnl"], 0)
        self.assertLess(grid["results"][-1]["pnl"], 0)

        replay = self.get_json(f"/api/replay?start={self.starts[1]}&at=150")
        self.assertEqual(replay["round"]["start"], self.starts[1])
        self.assertEqual(replay["ladder"], {"bids": [[0.7, 1000.0], [0.69, 1000.0]], "asks": [[0.72, 1000.0], [0.73, 1000.0]]})
        self.assertEqual((replay["series"][0]["t"], replay["series"][0]["bid"], replay["series"][0]["ask"]), (1, 0.7, 0.72))
        self.assertIn("没有录到", self.get_json("/api/replay?start=1796000100", expect=400)["error"])
        self.assertIn("没有录到", self.get_json(f"/api/replay?start={self.starts[1]}&at=900", expect=400)["error"])

    @unittest.skipIf(fcntl is None, "这个系统没有 fcntl, 没法在测试里模拟另一个录制程序")
    def test_a_second_recorder_on_the_same_data_is_refused(self):
        # 另一个录制程序拿着锁(这里由测试自己拿着)。接口地址指向一个连不上的端口: 被拒绝应当发生在联网之前
        command = [real_book_tool(), "record", f"--cache-dir={self.folder}", f"--series={SERIES}", "--base-url=http://127.0.0.1:9"]
        env = {name: value for name, value in os.environ.items() if not name.startswith("PREDICT_")}
        with open(os.path.join(self.folder, "predict_book.lock"), "w", encoding="utf-8") as holder:
            fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
            done = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=30, check=False)
            self.assertEqual(done.returncode, pw.BOOK_BUSY_EXIT)
            self.assertIn("已经有一个录制程序", done.stderr.decode("utf-8"))
            # 由看板启动的: 只用退出码说话, 看板自己会说明
            quiet = subprocess.run(command + ["--stop-with-stdin"], stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=30, check=False)
            self.assertEqual((quiet.returncode, quiet.stderr), (pw.BOOK_BUSY_EXIT, b""))
        frames = sqlite3.connect(os.path.join(self.folder, "predict_book.sqlite3"))
        self.addCleanup(frames.close)
        self.assertEqual(frames.execute("SELECT COUNT(*) FROM frames").fetchone()[0], 903)      # 被拒绝的那两次什么也没写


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

    def test_public_url(self):
        self.assertIsNone(self.args().public_url)
        self.assertEqual(self.args("--public-url", "https://a.example", "--public-url", "https://b.example").public_url,
                         ["https://a.example", "https://b.example"])
        saved = os.environ.pop("PREDICT_PUBLIC_URL", None)             # 容器里用环境变量写更方便
        self.addCleanup(lambda: os.environ.pop("PREDICT_PUBLIC_URL", None) if saved is None else os.environ.update({"PREDICT_PUBLIC_URL": saved}))
        self.assertEqual(pw.public_urls(self.args()), [])
        self.assertEqual(pw.public_urls(self.args("--public-url", "https://a.example")), ["https://a.example"])
        os.environ["PREDICT_PUBLIC_URL"] = " https://c.example, https://d.example:8443 "
        self.assertEqual(pw.public_urls(self.args("--public-url", "https://a.example")),
                         ["https://a.example", "https://c.example", "https://d.example:8443"])
        os.environ["PREDICT_PUBLIC_URL"] = ""
        self.assertEqual(pw.public_urls(self.args()), [])
        good = {
            "https://board.example": ("https://board.example", {"board.example", "board.example:443"}),
            " HTTPS://Board.Example:443/ ": ("https://board.example", {"board.example", "board.example:443"}),
            "http://board.example": ("http://board.example", {"board.example", "board.example:80"}),
            "https://board.example:8443": ("https://board.example:8443", {"board.example", "board.example:8443"}),
            "http://10.0.0.5:8787/": ("http://10.0.0.5:8787", {"10.0.0.5", "10.0.0.5:8787"}),
            "http://[2001:DB8:0:0::1]:9000": ("http://[2001:db8::1]:9000", {"[2001:db8::1]", "[2001:db8::1]:9000"}),
            "https://例子.测试": ("https://xn--fsqu00a.xn--0zwm56d", {"xn--fsqu00a.xn--0zwm56d", "xn--fsqu00a.xn--0zwm56d:443"}),
        }
        for url, expected in good.items():
            self.assertEqual(pw.public_origin(url), expected, url)
        bad = ["", "board.example", "//board.example", "ftp://board.example", "javascript:alert(1)", "https://",
               "https://board.example/predict",          # 看板只能放在根路径下
               "https://board.example/?a=1", "https://board.example/#x", "https://user:secret@board.example",
               "https://board.example:99999", "https://board.example:port", "https://*.example", "https://a b.example",
               "https://[::1", "https://[nope]"]
        for url in bad:
            with self.assertRaises(ValueError, msg=url):
                pw.public_origin(url)

        app = pw.App(self.engine(), pw.Watchlist(None))
        with socket.socket() as probe:                   # 地址写错时不应该先把端口占上
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with self.assertRaises(ValueError) as caught:
            pw.Server(("127.0.0.1", port), app, ["https://board.example/predict"])
        self.assertIn("--public-url", str(caught.exception))
        server = pw.Server(("127.0.0.1", port), app, ["https://board.example"])
        self.addCleanup(server.server_close)
        self.assertEqual(server.allowed_hosts, {f"127.0.0.1:{port}", f"localhost:{port}", f"[::1]:{port}",
                                                "board.example", "board.example:443"})
        outside = pw.Server(("0.0.0.0", 0), app, ["https://board.example"])
        self.addCleanup(outside.server_close)
        self.assertIsNone(outside.allowed_hosts)
        self.assertEqual(outside.allowed_origins, {"https://board.example"})

    def test_access_password_setting(self):
        self.assertIsNone(pw.password_digest(None))
        self.assertIsNone(pw.password_digest(""))
        self.assertIsNone(pw.password_digest("  \n"))
        self.assertEqual(pw.password_digest(" 12345678\n"), pw.password_digest("12345678"))
        self.assertNotEqual(pw.password_digest("12345678"), pw.password_digest("12345679"))
        self.assertEqual(len(pw.password_digest("密码密码密码密码")), 32)
        for short in ("1234567", "口令", " 1234567 "):
            with self.assertRaises(ValueError) as caught:
                pw.password_digest(short)
            self.assertIn("PREDICT_WEB_PASSWORD", str(caught.exception))
            self.assertNotIn(short.strip(), str(caught.exception))       # 报错里不把密码写出来

        # 变量写得太短: 启动时就报错, 而不是悄悄地不设密码
        saved = {name: os.environ.get(name) for name in ("PREDICT_API_KEY", "PREDICT_WEB_PASSWORD")}
        os.environ.update({"PREDICT_API_KEY": "test-key", "PREDICT_WEB_PASSWORD": "short"})
        self.addCleanup(lambda: [os.environ.pop(name, None) if value is None else os.environ.update({name: value})
                                 for name, value in saved.items()])
        cache = pr.Cache(os.path.join(self.folder, "predict_rank.sqlite3"))   # run() 自己打开的就是这个文件
        cache.save_series_info(SERIES, 300, 0, 2500, 4102444800)             # 很久以后才过期: 不会去请求接口
        cache.close()
        with self.assertRaises(ValueError) as caught:
            pw.run(self.args("--port", "0", "--backfill", "-1"))
        self.assertIn("PREDICT_WEB_PASSWORD", str(caught.exception))

    def test_app_from_arguments(self):
        api = FakeApi(interval=300, rebate_bps=2500)
        app = pw.make_app(self.args("--tz", "UTC+8", "--backfill", "0"), self.cache, api, self.clock)
        self.assertEqual((app.engine.interval, app.engine.offset, app.engine.series), (300, 0, SERIES))
        self.assertEqual((app.syncer.rebate_rate, app.syncer.auto_days), (D("0.25"), 0))
        self.assertTrue(app.meta()["online"])
        self.assertEqual(app.meta()["timezone"], pp.tz_label(pp.resolve_tz("UTC+8")))
        self.assertTrue(app.meta()["apiCheck"])                      # 联网时默认会去查"是不是 API 用户"
        self.assertIsNotNone(app.book)
        manual = pw.make_app(self.args("--no-api-check"), self.cache, api, self.clock)
        self.assertEqual((manual.meta()["apiCheck"], manual.meta()["online"], manual.flags.state()[0]), (False, True, "off"))

        offline = pw.make_app(self.args("--offline", "--maker-rebate-bps", "1000"), self.cache, None, self.clock)   # 系列信息已经在缓存里
        self.assertIsNone(offline.syncer)
        self.assertIsNone(offline.live)
        self.assertIsNone(offline.book)
        self.assertFalse(offline.meta()["online"])
        self.assertFalse(offline.meta()["apiCheck"])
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
