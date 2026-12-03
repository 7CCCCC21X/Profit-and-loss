#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Predict.fun BTC 5 分钟涨跌市场 —— 网页看板。

在本机起一个网页服务, 用浏览器复盘每天的盈亏排行、看某个地址是怎么交易的、
盯住关注的地址(包括正在进行的这一轮)。数据来自 predict_rank.py 的本地缓存,
还没缓存的轮次会在后台自动拉取。

用法示例:
    export PREDICT_API_KEY=你的APIKey
    python3 predict_web.py                       # 然后用浏览器打开 http://127.0.0.1:8787
    python3 predict_web.py --port 9000 --open    # 换端口, 并自动打开浏览器
    python3 predict_web.py --offline             # 只看已缓存的日期, 不请求接口
    python3 predict_web.py --export 快照.html --days 2    # 导出成一个可以离线打开的网页文件

仅依赖 Python 标准库, 需要 Python 3.9 及以上, 并与 predict_pnl.py、predict_rank.py、web/ 目录放在一起。
API Key 只留在这个服务进程里, 不会发给浏览器。详细说明见 README.md。
"""

from __future__ import annotations

import sys

if sys.version_info < (3, 9):
    sys.exit("需要 Python 3.9 或更高版本")

import argparse
import base64
import collections
import concurrent.futures
import datetime as dt
import errno
import gzip
import hashlib
import hmac
import http.client
import http.server
import ipaddress
import json
import os
import re
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import traceback
import urllib.error
import urllib.parse
import urllib.request
from decimal import Decimal
from typing import Any, Callable, Dict, Iterable, List, Mapping, Optional, Sequence, Set, Tuple

import predict_pnl as pp
import predict_rank as pr

APP_VERSION = "1.1"
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8787
DAY_VERSION = 1            # 按天汇总的格式变了就加 1, 存下来的旧汇总会自动重算
WEB_MARGIN = 60            # 一轮结束后过这么多秒就去拉(比命令行更积极; 还没结算的过一会儿再试)
RETRY_SOON = 30            # 没拿到结果的轮次过多久再试
RETRY_LATER = 300          # 结束很久还拿不到结果的轮次过多久再试
LIVE_POLL = 4.0            # 实时监控每隔几秒拉一次正在进行的这一轮
LIVE_LINGER = 30.0         # 页面多久没来问实时数据就停止轮询
LIVE_AHEAD = 20            # 一轮还剩这么多秒时, 开始预先拉下一轮盘前的成交(换轮时页面不用等)
MAX_ADDRESSES = 60         # 一次请求最多查多少个地址
MAX_WATCH = 300            # 观察列表最多多少个地址
MAX_BODY = 256 * 1024      # 请求体上限
BIG_FILL = 500             # 实时成交里, 单笔金额达到多少 USDT 算大单
SMART_COUNT = 30           # "聪明钱"取最近盈利最多的多少个地址
BOOK_POLL = 1.0            # 订单簿每隔几秒拉一次
BOOK_LINGER = 10.0         # 页面多久没来问订单簿就停止轮询
BOOK_LEVELS = 200          # 订单簿每一边最多留多少档
BOOK_FIRST_WAIT = 1.5      # 页面第一次来问盘口时, 最多等这么久让第一份盘口拉回来
VERSUS_BATCH = 24          # 查对手方时, 一次请求最多同时拉多少轮
VERSUS_WAIT = 2.5          # 查对手方的一次请求最多等几秒(没拉完的下次请求接着拿)
VERSUS_RETRY = 20          # 某一轮没拉下来, 过多少秒再试
MAX_FLAGS = 400            # 一次请求最多问多少个地址是不是 API 用户
MAX_FLAG_ITEMS = 5000      # 一次最多导入多少条 API 用户查询结果

# "是不是 API 用户"查的是 predict.fun 网站自己用的接口(不是官方开放接口, 也不需要 API Key)。
# 查法和节奏照着网站页面自己的请求来: 先取账户, 再问这个账户是不是 API 用户; 一次只问一个地址。
GRAPHQL_URL = "https://graphql.predict.fun/graphql"
GRAPHQL_ORIGIN = "https://graphql.predict.fun"
ACCOUNT_QUERY = "query GetPredictAccount($address: Address!) { account(address: $address) { address name } }"
API_USER_QUERY = "query GetIsApiUser($address: Address!) { isApiUser(address: $address) }"
FLAG_YES, FLAG_NO, FLAG_NONE = 1, 0, 2     # 是 API 用户 / 不是 / 平台上查不到这个账户
FLAG_TTL = {FLAG_YES: 30 * 86400, FLAG_NO: 3 * 86400, FLAG_NONE: 3 * 86400}   # 查到的结果多久之后重新查
FLAG_PAUSE = 0.3           # 每次请求之前先歇多久
FLAG_TIMEOUT = 15.0
FLAG_ATTEMPTS = 3          # 限流或服务端出错时, 一个请求最多试几次
FLAG_WORKERS = 2           # 同时最多几个请求
FLAG_QUEUE = 600           # 最多排多少个地址, 再多就把最早排的挤掉
FLAG_REST = 1800           # 网站拒绝查询以后, 歇多少秒再试
FLAG_COOL = 120            # 一直被限流时歇多少秒
FLAG_SKIP = 300            # 某个地址查失败了, 过多少秒再试
WEB_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "web")

# 录订单簿和策略分析由 Rust 写的 predict-book 程序来做(源码在 src/), 看板负责启动它、把页面的请求转给它
BOOK_BIN_ENV = "PREDICT_BOOK_BIN"      # predict-book 程序放在哪(不设就在脚本旁边、target/release/ 和 PATH 里找)
RECORD_ENV = "PREDICT_RECORD"          # 设成 1: 看板启动时顺带在后台录订单簿
BOOK_TIMEOUT = 60.0        # 一次分析 / 回测最多算多久
BOOK_JOBS = 2              # 同时最多算几个
BOOK_BUSY_WAIT = 20.0      # 都在忙时, 新来的请求最多排多久
BOOK_MAX_DAYS = 31         # 一次最多分析多少天
BOOK_MAX_GRID = 600        # 页面上一次批量回测最多比较多少组参数
BOOK_RESTART = (5, 15, 60)  # 录制程序意外退出后, 过多少秒重启(一次比一次久)
BOOK_LOG_LINES = 30        # 留着录制程序最近的多少行输出给页面看
BOOK_STOP_WAIT = 8.0       # 看板退出时, 最多等录制程序几秒让它自己收尾
BOOK_BUSY_EXIT = 3         # predict-book record 发现已经有别的录制程序在录同一份数据时的退出码
BOOK_BUSY_RETRY = 60.0     # 这种情况下每隔多少秒再看一次(对方停了就接手)
BOOK_NO_TOOL = ("没有找到 predict-book 程序。它是用 Rust 写的: 在看板所在目录执行 cargo build --release 编译出来, "
                f"或者用环境变量 {BOOK_BIN_ENV} 指明它在哪")
NUMBER_RE = re.compile(r"^\d+(\.\d+)?$")
NUMBERS_RE = re.compile(r"^\d+(\.\d+)?(,\d+(\.\d+)?){0,19}$")                           # 60 或 240,120,60
MAYBE_NUMBERS_RE = re.compile(r"^(none|\d+(\.\d+)?)(,(none|\d+(\.\d+)?)){0,19}$")      # none 表示"不设"
SIDES_RE = re.compile(r"^(favorite|underdog|up|down|momentum|reversal)(,(favorite|underdog|up|down|momentum|reversal)){0,5}$")

ADDRESS_RE = re.compile(r"^0x[0-9a-fA-F]{40}$")
RATE_LIMIT_RE = re.compile(r"RATE[\s_-]*LIMIT|TOO[\s_-]*MANY[\s_-]*REQUESTS", re.IGNORECASE)
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")

# 一轮的概况, 顺序即按天汇总里 rounds 每一行的顺序
ROUND_FIELDS = (
    "start", "win", "startPrice", "endPrice", "volume", "fees", "accounts", "events",
    "buyA", "buyB", "sharesA", "sharesB", "best", "bestPnl", "worst", "worstPnl", "path", "flow",
)
# 排行榜的一行: 地址 + 合计 + 最后一次成交所在轮次的开始时间
ROW_FIELDS = ("address",) + pr.SUM_FIELDS + ("last",)
RECORD_FIELDS = ("start",) + pr.FIELDS


class BadRequest(ValueError):
    """请求参数不对。"""


class NotFound(LookupError):
    """要的东西不存在。"""


class Forbidden(Exception):
    """这个请求不允许。"""


class Unauthorized(Exception):
    """设了访问密码, 这个请求没带对。"""


def gz_json(data: Any, level: int = 5) -> bytes:
    text = json.dumps(data, separators=(",", ":"), ensure_ascii=False)
    return gzip.compress(text.encode("utf-8"), level, mtime=0)


def parse_iso_day(text: Any) -> dt.date:
    value = str(text or "")
    if not DATE_RE.match(value):
        raise BadRequest("日期要写成 YYYY-MM-DD")
    try:
        day = dt.date.fromisoformat(value)
    except ValueError as exc:
        raise BadRequest(f"日期不对: {value}") from exc
    if not 2000 <= day.year <= 2200:
        raise BadRequest(f"日期超出范围: {value}")
    return day


def clean_addresses(values: Iterable[Any], limit: int = MAX_ADDRESSES) -> List[str]:
    """校验一组地址, 去重(不区分大小写)后返回。"""
    if not isinstance(values, (list, tuple)):
        raise BadRequest("地址应当放在一个列表里")
    seen: Dict[str, str] = {}
    for value in values:
        text = str(value or "").strip()
        if not text:
            continue
        if not ADDRESS_RE.match(text):
            raise BadRequest(f"不是合法的地址: {text[:60]}")
        seen.setdefault(text.lower(), text)
        if len(seen) > limit:
            raise BadRequest(f"一次最多 {limit} 个地址")
    return list(seen.values())


# --------------------------------------------------------------------------- #
# 数据: 按天汇总、地址明细、单轮明细
# --------------------------------------------------------------------------- #
class DayBoard:
    """一天的排行榜数据。合计放在内存里, 每多结算一轮就把这一轮加进去, 不用整天重算。"""

    def __init__(self) -> None:
        self.totals: Dict[str, List[int]] = {}      # 小写地址 -> SUM_FIELDS 合计 + 最后成交的那一轮
        self.spelling: Dict[str, str] = {}
        self.rounds: Dict[int, List[Any]] = {}      # 开始时间 -> ROUND_FIELDS
        self.missing: Set[int] = set()
        self.stamps: Dict[int, Tuple[Any, ...]] = {}   # 已经加进来的轮次 -> 当时的写入标记(Cache.round_stamps)
        self.rendered: Optional[Tuple[str, bytes]] = None

    def absorb(self, row: Sequence[Any], stamp: Tuple[Any, ...]) -> None:
        """把缓存里的一轮(Cache.raw_rounds 的一行)加进来。"""
        start, state, _market_id, _result, events, accounts, meta_text, blob = row
        if start in self.stamps:
            return
        self.stamps[start] = stamp
        if state == pr.MISSING:
            self.missing.add(start)
            return
        if state != pr.SETTLED:
            return
        meta = json.loads(meta_text) if meta_text else {}
        win = meta.get("win")
        width = len(pr.SUM_FIELDS)
        totals, spelling = self.totals, self.spelling
        for address, values in pr.decode_stats(blob).items():
            key = address.lower()
            total = totals.get(key)
            if total is None:
                total = totals[key] = [0] * (width + 1)
                spelling[key] = address
            pr.add_record(total, values, win)
            if start > total[width]:
                total[width] = start
        best = meta.get("best") or [None, 0]
        worst = meta.get("worst") or [None, 0]
        buy = meta.get("buy") or [0, 0]
        shares = meta.get("shares") or [0, 0]
        self.rounds[start] = [
            start, win, meta.get("startPrice"), meta.get("endPrice"), meta.get("volume", 0), meta.get("fees", 0),
            accounts, events, buy[0], buy[1], shares[0], shares[1], best[0], best[1], worst[0], worst[1],
            meta.get("path"), meta.get("flow"),
        ]

    def rows(self) -> List[List[Any]]:
        """排行榜的全部行, 按净盈亏从高到低; 盈亏相同时成交额大的在前(与命令行的排名一致)。"""
        offset = 1  # 每行第一个是地址
        buy_a, sell_a, buy_b, sell_b = (offset + pr.S[name] for name in ("buy_a", "sell_a", "buy_b", "sell_b"))
        rows = [[self.spelling[key]] + total for key, total in self.totals.items()]
        rows.sort(key=lambda row: (-row[1], -(row[buy_a] + row[sell_a] + row[buy_b] + row[sell_b]), row[0].lower()))
        return rows


class AddressDay:
    """一个地址在某一天的逐轮记录, 以及已经查过哪些轮次(新结算的轮次只需要补查)。"""

    __slots__ = ("done", "rows")

    def __init__(self) -> None:
        self.done: Dict[int, Tuple[Any, ...]] = {}   # 查过的轮次 -> 当时的写入标记
        self.rows: Dict[int, List[int]] = {}


def stale(done: Mapping[int, Tuple[Any, ...]], stamps: Mapping[int, Tuple[Any, ...]]) -> bool:
    """已经算进去的轮次里, 有没有哪一轮后来被删掉或重新拉取过(那就不能接着往上加, 得从头再算)。"""
    return any(stamps.get(start) != stamp for start, stamp in done.items())


class Engine:
    """看板要的数据都从这里取。只读缓存, 不发网络请求; 多个线程可以同时用。"""

    def __init__(
        self,
        cache: pr.Cache,
        series: str,
        tz: dt.tzinfo,
        interval: int,
        offset: int = 0,
        clock: Callable[[], float] = time.time,
    ) -> None:
        self.cache = cache
        self.series = series
        self.tz = tz
        self.interval = interval
        self.offset = offset
        self.clock = clock
        self.lock = threading.RLock()
        self.boards: "collections.OrderedDict[dt.date, DayBoard]" = collections.OrderedDict()
        self.day_locks: Dict[dt.date, threading.Lock] = {}
        self.address_days_cache: "collections.OrderedDict[Tuple[dt.date, str], AddressDay]" = collections.OrderedDict()
        self.slot_cache: Dict[dt.date, List[int]] = {}
        self.top_cache: Dict[Any, List[Dict[str, Any]]] = {}

    # -- 时间 --------------------------------------------------------------- #
    def today(self) -> dt.date:
        return dt.datetime.fromtimestamp(self.clock(), dt.timezone.utc).astimezone(self.tz).date()

    def day_of(self, start: int) -> dt.date:
        return dt.datetime.fromtimestamp(start, dt.timezone.utc).astimezone(self.tz).date()

    def slots(self, day: dt.date) -> List[int]:
        with self.lock:
            slots = self.slot_cache.get(day)
            if slots is None:
                if len(self.slot_cache) > 400:
                    self.slot_cache.clear()
                slots = self.slot_cache[day] = pr.day_slots(day, self.tz, self.interval, self.offset)
            return slots

    def utc_offset(self, day: dt.date) -> int:
        offset = pp.day_start(day, self.tz).utcoffset()
        return int(offset.total_seconds()) if offset is not None else 0

    def round_start(self, when: float) -> int:
        """when 这一刻正在进行的那一轮的开始时间。"""
        return int((when - self.offset) // self.interval) * self.interval + self.offset

    # -- 每天的概况 --------------------------------------------------------- #
    @staticmethod
    def _signature(settled: int, missing: int, newest: int, serial: int) -> str:
        """一天的数据签名: 缓存里这一天的轮次有任何增减、重拉, 签名都会变。"""
        return f"{DAY_VERSION}.{pr.CACHE_VERSION}.{settled}.{missing}.{newest}.{serial}"

    @classmethod
    def _stamps_signature(cls, stamps: Mapping[int, Tuple[Any, ...]]) -> str:
        """和 _signature(*cache.span_stats(...)) 算出来一样, 只是从逐轮的写入标记来算。"""
        states = [stamp[1] for stamp in stamps.values()]
        return cls._signature(states.count(pr.SETTLED), states.count(pr.MISSING),
                              max((stamp[2] for stamp in stamps.values()), default=0),
                              max((stamp[0] for stamp in stamps.values()), default=0))

    def day_info(self, day: dt.date) -> Dict[str, Any]:
        slots = self.slots(day)
        settled, missing, newest, serial = self.cache.span_stats(self.series, slots[0], slots[-1]) if slots else (0, 0, 0, 0)
        now = self.clock()
        return {
            "date": day.isoformat(),
            "total": len(slots),
            "settled": settled,
            "missing": missing,
            "ended": sum(1 for start in slots if start + self.interval <= now),
            "complete": bool(slots) and settled + missing == len(slots),
            "signature": self._signature(settled, missing, newest, serial),
        }

    def available_days(self, limit: int = 120) -> List[dt.date]:
        """缓存里有数据的日期(从最早有数据的那天到今天, 最多 limit 天), 从早到晚。"""
        today = self.today()
        first = today
        span = self.cache.settled_span(self.series)
        if span:
            first = min(first, self.day_of(span[0]))
        first = max(first, today - dt.timedelta(days=limit - 1))
        return [first + dt.timedelta(days=index) for index in range((today - first).days + 1)]

    # -- 按天汇总 ----------------------------------------------------------- #
    def _day_lock(self, day: dt.date) -> threading.Lock:
        with self.lock:
            lock = self.day_locks.get(day)
            if lock is None:
                if len(self.day_locks) > 400:
                    self.day_locks = {key: value for key, value in self.day_locks.items() if value.locked()}
                lock = self.day_locks[day] = threading.Lock()
            return lock

    def day_payload(self, day: dt.date) -> Tuple[str, bytes]:
        """某一天的全部看板数据: (数据签名, gzip 压缩的 JSON)。

        收齐的日期算一次就存进缓存库, 以后直接取; 没收齐的日期合计留在内存里, 新结算一轮加一轮。
        """
        slots = self.slots(day)
        if not slots:
            raise NotFound("这一天没有轮次")
        first, last = slots[0], slots[-1]
        with self._day_lock(day):
            settled, missing, newest, serial = self.cache.span_stats(self.series, first, last)
            signature = self._signature(settled, missing, newest, serial)
            with self.lock:
                board = self.boards.get(day)
            if board is not None and board.rendered and board.rendered[0] == signature:
                return board.rendered   # 没有新数据
            if settled + missing == len(slots):
                stored = self.cache.get_day(self.series, first, last)
                if stored and stored[0] == signature:
                    with self.lock:
                        self.boards.pop(day, None)
                    return stored
            for _ in range(5):   # 汇总期间缓存可能又被改写(后台在拉新的轮次), 以实际加进来的为准
                stamps = self.cache.round_stamps(self.series, first, last)
                if board is None or stale(board.stamps, stamps):
                    board = DayBoard()   # 第一次算; 或者算过的轮次后来被删掉、重拉过 —— 从头再算
                todo = sorted(start for start in stamps if start not in board.stamps)
                for position in range(0, len(todo), 100):
                    for row in self.cache.raw_rounds(self.series, todo[position:position + 100]):
                        board.absorb(row, stamps[row[0]])
                if self.cache.round_stamps(self.series, first, last) == board.stamps:
                    signature = self._stamps_signature(board.stamps)
                    board.rendered = (signature, self._render_day(day, slots, board, signature))
                    break
            else:
                raise RuntimeError("缓存正在被频繁改写, 请稍后再试")
            with self.lock:
                if len(board.stamps) == len(slots):
                    self.cache.save_day(self.series, first, last, signature, board.rendered[1])
                    self.boards.pop(day, None)
                else:
                    self.boards[day] = board
                    self.boards.move_to_end(day)
                    while len(self.boards) > 3:
                        self.boards.popitem(last=False)
            return board.rendered

    def _render_day(self, day: dt.date, slots: Sequence[int], board: DayBoard, signature: str) -> bytes:
        return gz_json({
            "date": day.isoformat(),
            "signature": signature,
            "utcOffset": self.utc_offset(day),
            "interval": self.interval,
            "first": slots[0],
            "slots": len(slots),
            "settled": len(board.rounds),
            "missing": sorted(board.missing),
            "complete": len(board.stamps) == len(slots),
            "roundFields": ROUND_FIELDS,
            "rounds": [board.rounds[start] for start in sorted(board.rounds)],
            "fields": ROW_FIELDS,
            "rows": board.rows(),
        })

    def day_data(self, day: dt.date) -> Dict[str, Any]:
        return json.loads(gzip.decompress(self.day_payload(day)[1]))

    # -- 地址明细 ----------------------------------------------------------- #
    def address_days(self, day: dt.date, addresses: Sequence[str]) -> Dict[str, List[List[int]]]:
        """这些地址在某一天每一轮的记录: 小写地址 -> [[开始时间, ...FIELDS], ...](按时间先后)。"""
        slots = self.slots(day)
        keys = list(dict.fromkeys(address.lower() for address in addresses))
        if not slots:
            return {key: [] for key in keys}
        with self.lock:
            stamps = {start: stamp for start, stamp in self.cache.round_stamps(self.series, slots[0], slots[-1]).items()
                      if stamp[1] == pr.SETTLED}
            entries: Dict[str, AddressDay] = {}
            for key in keys:
                entry = self.address_days_cache.get((day, key))
                if entry is None or stale(entry.done, stamps):   # 没查过; 或者查过的轮次后来被删掉、重拉过
                    entry = AddressDay()
                self.address_days_cache[(day, key)] = entry
                self.address_days_cache.move_to_end((day, key))
                entries[key] = entry
            while len(self.address_days_cache) > 240:
                self.address_days_cache.popitem(last=False)
            todo: Set[int] = set()
            for entry in entries.values():
                todo.update(start for start in stamps if start not in entry.done)
            ordered = sorted(todo)
            for position in range(0, len(ordered), 100):
                for row in self.cache.raw_rounds(self.series, ordered[position:position + 100]):
                    start, state, blob = row[0], row[1], row[7]
                    if state != pr.SETTLED or not blob:
                        continue
                    wanted = [key for key, entry in entries.items() if start not in entry.done]
                    found = pr.find_records(blob, wanted)
                    for key in wanted:
                        entries[key].done[start] = stamps[start]
                        if key in found:
                            entries[key].rows[start] = found[key]
            return {key: [[start] + entry.rows[start] for start in sorted(entry.rows)] for key, entry in entries.items()}

    # -- 单轮明细 ----------------------------------------------------------- #
    def round_detail(self, start: int) -> Dict[str, Any]:
        rows = self.cache.raw_rounds(self.series, [start])
        if not rows or rows[0][1] != pr.SETTLED:
            raise NotFound("这一轮还没有结算, 或不在缓存里")
        _, _state, market_id, result, events, accounts, meta_text, blob = rows[0]
        stats = pr.decode_stats(blob)
        records = [[address] + values for address, values in stats.items()]
        records.sort(key=lambda row: (-row[1], row[0].lower()))
        return {
            "start": start,
            "date": self.day_of(start).isoformat(),
            "utcOffset": self.utc_offset(self.day_of(start)),
            "interval": self.interval,
            "marketId": market_id,
            "result": result,
            "events": events,
            "accounts": accounts,
            "meta": json.loads(meta_text) if meta_text else {},
            "fields": ("address",) + pr.FIELDS,
            "rows": records,
            "partial": False,
        }

    def round_win(self, start: int) -> Optional[int]:
        """某一轮的结果(0 = 方向 a 胜, 1 = 方向 b 胜, 2 = 平局); 还没结算或不在缓存里返回 None。"""
        rows = self.cache.raw_rounds(self.series, [start], with_data=False)
        if not rows or rows[0][1] != pr.SETTLED:
            return None
        return (json.loads(rows[0][6]) if rows[0][6] else {}).get("win")

    # -- 最近最赚钱的地址 --------------------------------------------------- #
    def top_addresses(self, days: Sequence[dt.date], count: int = SMART_COUNT, min_rounds: int = 3) -> List[Dict[str, Any]]:
        """这几天合计盈利最多的地址(至少参与 min_rounds 轮), 实时监控里当作"聪明钱"来盯。"""
        key = tuple((day, self.day_info(day)["signature"]) for day in days) + (count, min_rounds)
        with self.lock:
            cached = self.top_cache.get(key)
        if cached is not None:
            return cached
        merged: Dict[str, List[Any]] = {}
        pnl_at, rounds_at = 1 + pr.S["pnl"], 1 + pr.S["rounds"]
        for day in days:
            for row in self.day_data(day)["rows"]:
                lower = row[0].lower()
                current = merged.get(lower)
                if current is None:
                    merged[lower] = [row[0], row[pnl_at], row[rounds_at]]
                else:
                    current[1] += row[pnl_at]
                    current[2] += row[rounds_at]
        best = sorted((item for item in merged.values() if item[2] >= min_rounds and item[1] > 0),
                      key=lambda item: (-item[1], item[0].lower()))[:count]
        result = [{"address": address, "pnl": pnl, "rounds": rounds} for address, pnl, rounds in best]
        with self.lock:
            if len(self.top_cache) > 8:
                self.top_cache.clear()
            self.top_cache[key] = result
        return result


# --------------------------------------------------------------------------- #
# 观察列表: 存在脚本旁边的一个 JSON 文件里
# --------------------------------------------------------------------------- #
class Watchlist:
    def __init__(self, path: Optional[str]) -> None:
        self.path = path
        self.lock = threading.Lock()
        self.items: List[Dict[str, Any]] = []
        if path and os.path.exists(path):
            try:
                with open(path, encoding="utf-8") as handle:
                    data = json.load(handle)
                # 看板自己写的是 {"items": [...]}; 手写的文件直接给一个数组也认
                self.items = self.clean((data.get("items") or []) if isinstance(data, dict) else (data or []))
            except (OSError, ValueError) as exc:
                raise ValueError(f"观察列表文件 {path} 读不了: {exc}") from exc

    @staticmethod
    def clean(items: Any) -> List[Dict[str, Any]]:
        """校验并整理观察列表: 地址合法、去重、限制备注长度。"""
        if not isinstance(items, list):
            raise BadRequest("观察列表应当是一个数组")
        if len(items) > MAX_WATCH:
            raise BadRequest(f"观察列表最多 {MAX_WATCH} 个地址")
        cleaned: Dict[str, Dict[str, Any]] = {}
        for item in items:
            if not isinstance(item, dict):
                raise BadRequest("观察列表里每一项应当是一个对象")
            address = str(item.get("address") or "").strip()
            if not ADDRESS_RE.match(address):
                raise BadRequest(f"不是合法的地址: {address[:60]}")
            try:
                added = int(item.get("addedAt") or 0)
            except (TypeError, ValueError):
                added = 0
            cleaned.setdefault(address.lower(), {
                "address": address,
                "label": " ".join(str(item.get("label") or "").split())[:40],
                "note": str(item.get("note") or "").strip()[:200],
                "addedAt": max(added, 0),
            })
        return list(cleaned.values())

    def get(self) -> List[Dict[str, Any]]:
        with self.lock:
            return [dict(item) for item in self.items]

    def addresses(self) -> List[str]:
        with self.lock:
            return [item["address"] for item in self.items]

    def replace(self, items: Any) -> List[Dict[str, Any]]:
        cleaned = self.clean(items)
        with self.lock:
            if self.path:
                folder = os.path.dirname(os.path.abspath(self.path))
                os.makedirs(folder, exist_ok=True)
                handle, temporary = tempfile.mkstemp(prefix=".watchlist-", suffix=".tmp", dir=folder)
                try:
                    with os.fdopen(handle, "w", encoding="utf-8") as stream:
                        json.dump({"items": cleaned}, stream, ensure_ascii=False, indent=2)
                        stream.write("\n")
                    os.replace(temporary, self.path)   # 先写临时文件再改名, 中途断电也不会留下半个文件
                except BaseException:
                    try:
                        os.unlink(temporary)
                    except OSError:
                        pass
                    raise
            self.items = cleaned   # 写盘成功了才算数
        return [dict(item) for item in cleaned]


# --------------------------------------------------------------------------- #
# 后台同步: 自动补拉今天(和昨天)新结束的轮次, 以及页面上点"拉取这一天"的任务
# --------------------------------------------------------------------------- #
class Syncer(threading.Thread):
    def __init__(
        self,
        engine: Engine,
        client: Any,
        rebate_rate: Decimal,
        workers: int = pr.DEFAULT_WORKERS,
        auto_days: int = 1,
        margin: int = WEB_MARGIN,
        pause: float = 8.0,
        log: Optional[Callable[[str], None]] = None,
    ) -> None:
        super().__init__(name="predict-sync", daemon=True)
        self.engine = engine
        self.client = client
        self.rebate_rate = rebate_rate
        self.workers = workers
        self.auto_days = auto_days          # 自动补拉今天往前几天; -1 表示不自动拉
        self.margin = margin
        self.pause = pause
        self.log = log or (lambda message: None)
        self.lock = threading.Lock()
        self.halt = threading.Event()
        self.wake = threading.Event()
        self.jobs: List[Dict[str, Any]] = []
        self.retry: Dict[int, float] = {}   # 轮次开始时间 -> 什么时候之后再试
        self.blocked: Optional[str] = None  # API Key 有问题等无法继续的原因
        self.counter = 0

    # -- 任务 --------------------------------------------------------------- #
    def pending(self, day: dt.date, patient: bool = True) -> List[int]:
        """这一天里已经结束、可以去拉、但还没缓存的轮次。patient 为 False 时不管"过一会儿再试"的限制。"""
        engine = self.engine
        now = engine.clock()
        ended = [start for start in engine.slots(day) if start + engine.interval + self.margin <= now]
        cached = engine.cache.cached_starts(engine.series, ended)
        return [start for start in ended
                if start not in cached and not (patient and self.retry.get(start, 0) > now)]

    def _new_job(self, day: dt.date, kind: str) -> Dict[str, Any]:
        self.counter += 1
        job = {"id": self.counter, "date": day.isoformat(), "kind": kind, "state": "queued",
               "done": 0, "total": 0, "fetched": 0, "failed": 0, "error": None}
        self.jobs.append(job)
        del self.jobs[:-20]
        return job

    def request(self, day: dt.date) -> Dict[str, Any]:
        """排一个"拉取这一天"的任务; 这一天已经有任务在排队或进行中时直接返回那个任务。"""
        if day > self.engine.today():
            raise BadRequest("这一天还没到")
        with self.lock:
            for job in self.jobs:
                if job["date"] == day.isoformat() and job["state"] in ("queued", "running"):
                    return dict(job)
            job = self._new_job(day, "manual")
            self.blocked = None   # 用户主动要拉, 再试一次
            snapshot = dict(job)
        self.wake.set()
        return snapshot

    def status(self) -> Dict[str, Any]:
        with self.lock:
            return {"enabled": True, "blocked": self.blocked, "jobs": [dict(job) for job in self.jobs[-6:]]}

    # -- 干活 --------------------------------------------------------------- #
    def step(self) -> bool:
        """做一件事: 先做排队的任务, 没有就看今天、昨天有没有新结束的轮次。返回是否做了事。"""
        with self.lock:
            job = next((item for item in self.jobs if item["state"] == "queued"), None)
        if job is None:
            if self.blocked or self.auto_days < 0:
                return False
            today = self.engine.today()
            for back in range(self.auto_days + 1):
                day = today - dt.timedelta(days=back)
                if self.pending(day):
                    with self.lock:
                        job = self._new_job(day, "auto")
                    break
        if job is None:
            return False
        self._run(job)
        return True

    def _run(self, job: Dict[str, Any]) -> None:
        engine = self.engine
        day = dt.date.fromisoformat(job["date"])
        starts = self.pending(day, patient=job["kind"] != "manual")
        with self.lock:
            job.update(state="running", total=len(starts))

        def progress(done: int, total: int) -> None:
            with self.lock:
                job["done"] = done

        try:
            if starts:
                report = pr.sync_rounds(engine.cache, self.client, engine.series, starts, engine.interval,
                                        self.rebate_rate, engine.clock(), self.workers,
                                        progress=progress, stop=self.halt)
                now = engine.clock()
                for start in set(starts) - engine.cache.cached_starts(engine.series, starts):
                    recent = start + engine.interval + 600 > now
                    self.retry[start] = now + (RETRY_SOON if recent else RETRY_LATER)
                with self.lock:
                    job.update(state="done", fetched=report.fetched, failed=report.failed)
                if report.fetched or report.failed:
                    self.log(f"{job['date']}: 新增 {report.fetched} 轮" + (f", {report.failed} 轮失败" if report.failed else ""))
            else:
                with self.lock:
                    job.update(state="done")
        except pr.Cancelled:
            with self.lock:
                job.update(state="cancelled")
        except pp.ApiError as exc:
            with self.lock:
                job.update(state="error", error=str(exc))
                if exc.status in (401, 403):
                    self.blocked = str(exc)
            self.log(f"[注意] 同步 {job['date']} 失败: {exc}")
            for start in starts:
                self.retry[start] = engine.clock() + RETRY_SOON
        except ValueError as exc:
            with self.lock:
                job.update(state="error", error=str(exc))
                self.blocked = str(exc)
            self.log(f"[注意] 同步 {job['date']} 失败: {exc}")
        if len(self.retry) > 5000:
            now = engine.clock()
            self.retry = {start: until for start, until in self.retry.items() if until > now}

    def run(self) -> None:
        while not self.halt.is_set():
            try:
                busy = self.step()
            except Exception as exc:  # noqa: BLE001  后台线程不能因为一次意外就停掉
                busy = False
                self.log(f"[注意] 后台同步出错: {exc}")
            if not busy:
                self.wake.wait(self.pause)
                self.wake.clear()

    def stop(self) -> None:
        self.halt.set()
        self.wake.set()


# --------------------------------------------------------------------------- #
# 实时监控: 盯住正在进行的这一轮
# --------------------------------------------------------------------------- #
def outcome_names(market: Optional[Mapping[str, Any]]) -> List[str]:
    """市场的各个方向的名字, 按 indexSet 从小到大(涨跌市场里是 Up、Down)。"""
    outcomes = [o for o in (market or {}).get("outcomes") or [] if o.get("indexSet") is not None]
    return [str(o.get("name") or "") for o in sorted(outcomes, key=lambda o: int(o["indexSet"]))]


class LiveRound:
    """正在进行(或刚结束)的一轮: 边拉边记账。"""

    def __init__(self, start: int, interval: int, rebate_rate: Decimal) -> None:
        self.start = start
        self.interval = interval
        self.book = pr.RoundBook(start, rebate_rate, interval)
        # 逐笔成交: (序号, 距开盘秒数, 小写地址, 方向 0/1, 是否买入, 价格, 份额, 金额, 是否挂单,
        #            对手的小写地址, 对手有几个) —— 挂单的对手是吃单方; 吃单的对手是被吃到的挂单里最大的那个
        self.fills: List[Tuple[int, float, str, int, bool, float, int, int, bool, str, int]] = []
        self.ticks: List[Tuple[float, float, float]] = []   # (距开盘秒数, 方向 a 的价格, 份额)
        self.last_ms = 0
        self.primed = False        # 第一次已经把之前的成交全部拉过了
        self.final = False         # 结束后已经补拉过最后一次
        self.polled_at = 0.0

    def add(self, event: Mapping[str, Any]) -> bool:
        if not self.book.add(event):
            return False
        try:
            side_a = self.book.sides()[0]
        except ValueError:
            return True
        moment = pr.event_seconds(event.get("executedAt"))
        self.last_ms = max(self.last_ms, int(moment * 1000))
        offset = round(moment - self.start, 1)
        taker = event.get("taker") or {}
        makers = list(event.get("makers") or [])
        legs = [(taker, pp.taker_notional(taker, makers), False)]
        legs += [(maker, None, True) for maker in makers]
        taker_key = str(taker.get("signer") or "").lower()
        maker_keys = {str(maker.get("signer") or "").lower() for maker in makers} - {""}
        biggest = max(makers, key=lambda maker: pp.from_wei(maker.get("amount")), default=None)
        taker_peer = (str((biggest or {}).get("signer") or "").lower(), len(maker_keys))
        for leg, notional, is_maker in legs:
            signer = str(leg.get("signer") or "").lower()
            index = (leg.get("outcome") or {}).get("indexSet")
            shares = pp.from_wei(leg.get("amount"))
            if not signer or index is None or shares <= 0:
                continue
            if notional is None:
                notional = shares * pp.from_wei(leg.get("price"))
            price = notional / shares
            side = 0 if int(index) == side_a else 1
            buying = str(leg.get("quoteType") or "").lower() == "bid"
            peer, peers = (taker_key, 1) if is_maker else taker_peer
            self.fills.append((len(self.fills) + 1, offset, signer, side, buying, round(float(price), 4),
                               pr.micro(shares), pr.micro(notional), is_maker, peer, peers))
            if not is_maker:
                self.ticks.append((offset, float(price if side == 0 else 1 - price), float(shares)))
        return True

    def path(self, step: int = 5) -> List[List[float]]:
        """方向 a 的成交均价, 每 step 秒一个点(只算开盘后的成交)。"""
        value: Dict[int, float] = {}
        weight: Dict[int, float] = {}
        for offset, price, shares in self.ticks:
            if offset < 0:
                continue
            bucket = int(min(offset, self.interval - 0.001) // step) * step
            value[bucket] = value.get(bucket, 0.0) + price * shares
            weight[bucket] = weight.get(bucket, 0.0) + shares
        return [[bucket, round(value[bucket] / weight[bucket], 4)] for bucket in sorted(value)]

    def last_at(self) -> Optional[float]:
        """最新一笔成交的时间(Unix 秒); 还没有成交时是 None。"""
        return round(self.start + max(tick[0] for tick in self.ticks), 1) if self.ticks else None

    def last_price(self) -> Optional[float]:
        if not self.ticks:
            return None
        newest = max(tick[0] for tick in self.ticks)
        recent = [tick for tick in self.ticks if tick[0] >= newest - 3]
        total = sum(tick[2] for tick in recent)
        return round(sum(tick[1] * tick[2] for tick in recent) / total, 4) if total else None


class LiveTracker(threading.Thread):
    def __init__(
        self,
        engine: Engine,
        client: Any,
        rebate_rate: Decimal,
        pause: float = LIVE_POLL,
        linger: float = LIVE_LINGER,
    ) -> None:
        super().__init__(name="predict-live", daemon=True)
        self.engine = engine
        self.client = client
        self.rebate_rate = rebate_rate
        self.pause = pause
        self.linger = linger
        self.lock = threading.Lock()
        self.halt = threading.Event()
        self.wanted_until = 0.0
        self.round: Optional[LiveRound] = None
        self.prev: Optional[LiveRound] = None
        self.upcoming: Optional[LiveRound] = None     # 快收盘时预先拉着的下一轮
        self.error: Optional[str] = None

    def touch(self) -> None:
        """页面来问实时数据了: 接下来一段时间保持轮询。"""
        self.wanted_until = self.engine.clock() + self.linger

    def _fetch(self, target: LiveRound) -> None:
        params: Dict[str, Any] = {"categoryId": f"{self.engine.series}-{target.start}"}
        if target.primed and target.last_ms:
            params["executedAfter"] = target.last_ms - 2000   # 往回多要两秒, 重复的会被去掉
        fresh = list(self.client.paginate("/orders/matches", params))
        with self.lock:
            for event in reversed(fresh):   # 接口是新的在前; 倒过来按时间先后记
                target.add(event)
            if fresh:
                snapshot = pp.slim_market(fresh[0].get("market") or {})
                if target.book.market is None or snapshot.get("id") == target.book.market.get("id"):
                    target.book.market = snapshot   # 用最新的市场快照(是否已结算以它为准)
            target.primed = True
            target.polled_at = self.engine.clock()

    def poll(self) -> None:
        engine = self.engine
        now = engine.clock()
        start = engine.round_start(now)
        with self.lock:
            if self.round is None or self.round.start != start:
                previous = self.round
                self.prev = previous if previous is not None and previous.start == start - engine.interval else None
                ready = self.upcoming if self.upcoming is not None and self.upcoming.start == start else None
                self.round = ready or LiveRound(start, engine.interval, self.rebate_rate)
                self.upcoming = None
            current, previous = self.round, self.prev
            upcoming = None
            if now >= start + engine.interval - LIVE_AHEAD:
                if self.upcoming is None or self.upcoming.start != start + engine.interval:
                    self.upcoming = LiveRound(start + engine.interval, engine.interval, self.rebate_rate)
                upcoming = self.upcoming
        if previous is not None and not previous.final and now >= previous.start + engine.interval + 8:
            self._fetch(previous)   # 上一轮收盘后再补拉一次, 把最后几秒的成交补齐
            previous.final = True
        self._fetch(current)
        if upcoming is not None:
            try:
                self._fetch(upcoming)   # 下一轮开盘前就有成交了: 先拉好, 换轮的那一刻页面上马上有数据
            except pp.ApiError:
                pass                    # 没拉成不要紧, 换轮以后照常拉

    def run(self) -> None:
        while not self.halt.is_set():
            if self.engine.clock() < self.wanted_until:
                try:
                    self.poll()
                    self.error = None
                except pp.ApiError as exc:
                    self.error = str(exc)
                except Exception as exc:  # noqa: BLE001
                    self.error = f"实时数据出错: {exc}"
            self.halt.wait(self.pause)

    def stop(self) -> None:
        self.halt.set()

    # -- 给页面的数据 ------------------------------------------------------- #
    def view(self, watch: Sequence[str], smart: Sequence[Mapping[str, Any]]) -> Dict[str, Any]:
        groups: Dict[str, str] = {str(item["address"]).lower(): "smart" for item in smart}
        groups.update({address.lower(): "watch" for address in watch})   # 既在观察列表又是聪明钱的算观察
        with self.lock:
            current = self._describe(self.round, groups) if self.round else None
            previous = self._describe(self.prev, groups, brief=True) if self.prev else None
        if previous is not None:
            win = self.engine.round_win(previous["start"])
            if win is not None:
                previous["win"] = win
        return {
            "enabled": True,
            "now": self.engine.clock(),
            "error": self.error,
            "interval": self.engine.interval,
            "round": current,
            "prev": previous,
            "smart": [dict(item) for item in smart],
        }

    def _describe(self, target: LiveRound, groups: Mapping[str, str], brief: bool = False) -> Dict[str, Any]:
        book = target.book
        market = book.market or {}
        payouts = pp.outcome_payouts(market) if market else None
        info: Dict[str, Any] = {
            "start": target.start,
            "end": target.start + target.interval,
            "title": market.get("title") or "",
            "marketId": market.get("id"),
            "startPrice": pr._price(market.get("startPrice")),
            "endPrice": pr._price(market.get("endPrice")) if payouts is not None else None,
            "outcomes": outcome_names(market),
            "events": book.count,
            "accounts": len(book.books),
            "primed": target.primed,
            "polledAt": target.polled_at,
            "win": None,
            "price": target.last_price(),
            "priceAt": target.last_at(),     # 上面这个价格是哪一刻的成交(成交数据比盘口慢几秒, 页面会标出来)
            "positions": [],
            "flow": {},
            "taker": [0, 0, 0, 0],
            "volume": 0,
            "fills": [],
            "path": [],
        }
        try:
            side_a, side_b = book.sides()
        except ValueError:
            return info
        if payouts is not None:
            won_a, won_b = payouts.get(side_a, pp.ZERO) > 0, payouts.get(side_b, pp.ZERO) > 0
            info["win"] = 2 if won_a == won_b else (0 if won_a else 1)

        flow = {name: [0, 0, 0, 0] for name in ("all", "watch", "smart")}   # 买 a, 买 b, 卖 a, 卖 b(USDT)
        for key, activity in book.activity.items():
            amounts = [pr.micro(activity.usd.get(pair, pp.ZERO))
                       for pair in ((side_a, True), (side_b, True), (side_a, False), (side_b, False))]
            for name in ("all", groups.get(key)):
                if name:
                    flow[name] = [total + amount for total, amount in zip(flow[name], amounts)]
        info["flow"] = flow
        info["volume"] = pr.micro(sum(book.path_volume, pp.ZERO))
        taker = [0, 0, 0, 0]   # 吃单一侧: 买 a, 买 b, 卖 a, 卖 b(USDT) —— 看主动成交在推哪一边
        for fill in target.fills:
            if not fill[8]:
                taker[(0 if fill[4] else 2) + fill[3]] += fill[7]
        info["taker"] = taker

        for key, group in groups.items():
            ledger = book.books.get(key)
            if ledger is None:
                continue
            activity = book.activity[key]
            info["positions"].append({
                "address": book.spelling[key],
                "group": group,
                "sharesA": pr.micro(ledger.shares.get(side_a, pp.ZERO)),
                "sharesB": pr.micro(ledger.shares.get(side_b, pp.ZERO)),
                "cash": pr.micro(ledger.cash_flow),
                "buyA": pr.micro(activity.usd.get((side_a, True), pp.ZERO)),
                "buySharesA": pr.micro(activity.shares.get((side_a, True), pp.ZERO)),
                "buyB": pr.micro(activity.usd.get((side_b, True), pp.ZERO)),
                "buySharesB": pr.micro(activity.shares.get((side_b, True), pp.ZERO)),
                "sellA": pr.micro(activity.usd.get((side_a, False), pp.ZERO)),
                "sellB": pr.micro(activity.usd.get((side_b, False), pp.ZERO)),
                "fills": ledger.fills,
                "first": round(activity.first or 0),
                "last": round(activity.last or 0),
            })
        info["positions"].sort(key=lambda item: -(item["buyA"] + item["buyB"] + item["sellA"] + item["sellB"]))
        if brief:
            return info

        info["path"] = target.path()
        tracked = [fill for fill in target.fills if fill[2] in groups][-80:]
        large = [fill for fill in target.fills if fill[7] >= BIG_FILL * 1000000 and fill[2] not in groups][-40:]
        for fill in sorted(tracked + large, key=lambda item: -item[0]):
            seq, offset, key, side, buying, price, shares, usd, is_maker, peer, peers = fill
            info["fills"].append({
                "seq": seq, "t": offset, "address": book.spelling.get(key, key), "group": groups.get(key),
                "side": side, "buy": buying, "price": price, "shares": shares, "usd": usd, "maker": is_maker,
                "peer": book.spelling.get(peer, peer) or None, "peers": peers,
            })
        return info


# --------------------------------------------------------------------------- #
# 订单簿
# --------------------------------------------------------------------------- #
def book_levels(raw: Any, best_high: bool) -> List[List[float]]:
    """接口给的一边盘口 -> [[价格, 份数], ...], 最优的一档在前; 看不懂的档位丢掉。"""
    levels: List[List[float]] = []
    for item in raw if isinstance(raw, list) else []:
        try:
            price, size = float(item[0]), round(float(item[1]), 2)
        except (TypeError, ValueError, IndexError):
            continue
        if 0 < price < 1 and 0 < size < 1e15:
            levels.append([round(price, 4), size])
    levels.sort(key=lambda level: level[0], reverse=best_high)
    return levels[:BOOK_LEVELS]


class BookTracker(threading.Thread):
    """订单簿: 页面在看的时候, 每秒拉一次这一轮(或下一轮)市场的盘口。

    接口里的盘口按第一个方向(Up)报价: bids 是想买 Up 的挂单, asks 是想卖 Up 的挂单。另一个方向不用
    另外拉 —— 想卖 Up 的挂单同时也就是想买 Down 的(价格是 1 - p), 由页面去换算。
    盘口只有每个价位的总量, 看不到是谁挂的。
    """

    def __init__(self, engine: Engine, client: Any, pause: float = BOOK_POLL, linger: float = BOOK_LINGER) -> None:
        super().__init__(name="predict-book", daemon=True)
        self.engine = engine
        self.client = client
        self.pause = pause
        self.linger = linger
        self.lock = threading.Lock()
        self.halt = threading.Event()
        self.wake = threading.Event()
        self.wanted: Dict[int, float] = {}        # 0 = 这一轮, 1 = 下一轮 -> 页面要看到什么时候
        self.markets: Dict[int, Tuple[float, Optional[Dict[str, Any]]]] = {}   # 开始时间 -> (查的时间, 市场)
        self.books: Dict[int, Dict[str, Any]] = {}                             # 开始时间 -> 最近一次的盘口
        self.errors: Dict[int, str] = {}
        self.error: Optional[str] = None

    def touch(self, ahead: int) -> None:
        """页面来问盘口了: 接下来一段时间保持轮询; 之前没在拉的话马上拉一次。"""
        now = self.engine.clock()
        with self.lock:
            fresh = self.wanted.get(ahead, 0.0) <= now
            self.wanted[ahead] = now + self.linger
        if fresh:
            self.wake.set()

    def _market(self, start: int) -> Optional[Dict[str, Any]]:
        """这一轮的市场(只要 id 和方向名); 还没建出来返回 None, 过几秒再查。"""
        now = self.engine.clock()
        with self.lock:
            known = self.markets.get(start)
        if known is not None and (known[1] is not None or now - known[0] < 5):
            return known[1]
        try:
            category = self.client.get(f"/categories/{self.engine.series}-{start}").get("data") or {}
        except pp.ApiError as exc:
            if exc.status != 404:
                raise
            category = {}
        markets = category.get("markets") or []
        market = pp.slim_market(markets[0]) if markets and markets[0].get("id") is not None else None
        with self.lock:
            self.markets[start] = (now, market)
        return market

    def poll(self) -> None:
        engine = self.engine
        now = engine.clock()
        current = engine.round_start(now)
        with self.lock:
            wanted = sorted(ahead for ahead, until in self.wanted.items() if until > now)
        for ahead in wanted:
            start = current + ahead * engine.interval
            try:
                market = self._market(start)
                if market is None:
                    raise LookupError("这一轮的市场还没有建出来")
                data = self.client.get(f"/markets/{market['id']}/orderbook").get("data") or {}
                try:
                    updated: Optional[float] = float(data.get("updateTimestampMs")) / 1000
                except (TypeError, ValueError):
                    updated = None
                book = {
                    "bids": book_levels(data.get("bids"), True),
                    "asks": book_levels(data.get("asks"), False),
                    "updatedAt": updated,
                    "fetchedAt": engine.clock(),
                }
                with self.lock:
                    self.books[start] = book
                    self.errors.pop(start, None)
            except (pp.ApiError, LookupError) as exc:
                with self.lock:
                    self.errors[start] = str(exc)
        with self.lock:   # 过去的轮次不用留着
            for table in (self.markets, self.books, self.errors):
                for start in [key for key in table if key < current]:
                    del table[start]

    def run(self) -> None:
        while not self.halt.is_set():
            began = time.monotonic()
            self.wake.clear()
            try:
                self.poll()
                self.error = None
            except Exception as exc:  # noqa: BLE001
                self.error = f"订单簿出错: {exc}"
            self.wake.wait(max(0.2, self.pause - (time.monotonic() - began)))

    def stop(self) -> None:
        self.halt.set()
        self.wake.set()

    def view(self, ahead: int, wait: float = 0.0) -> Dict[str, Any]:
        """这一轮(ahead = 0)或下一轮(1)的盘口。还没拉到第一份时最多等 wait 秒, 免得页面先看到一片空白。"""
        engine = self.engine
        deadline = time.monotonic() + wait
        while True:
            now = engine.clock()
            start = engine.round_start(now) + ahead * engine.interval
            with self.lock:
                book = self.books.get(start)
                market = (self.markets.get(start) or (0.0, None))[1]
                error = self.errors.get(start) or self.error
            if book is not None or error or time.monotonic() >= deadline or self.halt.wait(0.05):
                break
        return {
            "enabled": True,
            "now": now,
            "ahead": ahead,
            "start": start,
            "end": start + engine.interval,
            "marketId": market.get("id") if market else None,
            "title": (market.get("title") or "") if market else "",
            "outcomes": outcome_names(market),
            "book": book,
            "error": error,
        }


# --------------------------------------------------------------------------- #
# 对手方
# --------------------------------------------------------------------------- #
_PAIR_SUMS = pr.P["edge"] + 1      # PAIR_FIELDS 里前这么多项可以逐项相加
# 一个对手在一天里的合计: 地址、遇到的轮数、可相加的几项、最近一笔成交的时间(Unix 秒)
VERSUS_FIELDS = ("address", "rounds") + pr.PAIR_FIELDS[:_PAIR_SUMS] + ("last",)
# 和某一个对手在一轮里的往来
MEETING_FIELDS = ("start",) + pr.PAIR_FIELDS


class Versus:
    """对手方: 一个地址的每一笔成交是和谁做的。

    排行榜的缓存里只有每个地址自己的账, 没有"和谁成交"。所以这里按需去拉: 只拉这个地址参与过的
    轮次里它自己的成交, 算好以后存进缓存, 以后直接读。页面一次次来问, 每次最多同时拉 batch 轮、
    最多等 wait 秒; 页面不问了, 也就不再拉了。
    """

    def __init__(self, engine: Engine, client: Any = None, workers: int = 4,
                 log: Optional[Callable[[str], None]] = None,
                 batch: int = VERSUS_BATCH, wait: float = VERSUS_WAIT) -> None:
        self.engine = engine
        self.client = client
        self.log = log or (lambda message: None)
        self.batch = batch
        self.wait = wait
        self.lock = threading.Lock()
        self.closed = threading.Event()
        self.flying: Dict[Tuple[str, int], "concurrent.futures.Future[None]"] = {}
        self.failed: Dict[Tuple[str, int], Tuple[float, str]] = {}    # -> (什么时候可以再试, 原因)
        self.blocked: Optional[str] = None                             # 接口不认 API Key: 不再尝试
        self.pool = concurrent.futures.ThreadPoolExecutor(
            max_workers=max(1, min(workers, 6)), thread_name_prefix="predict-versus") if client is not None else None

    def stop(self) -> None:
        self.closed.set()
        if self.pool is not None:
            self.pool.shutdown(wait=False, cancel_futures=True)

    def _fetch(self, address: str, start: int, cached: Sequence[int]) -> None:
        engine = self.engine
        slot = (address.lower(), start)
        try:
            result = pr.fetch_pairs(self.client, engine.series, start, address, engine.interval, self.closed)
            if not result.events:      # 排行榜的缓存里它这一轮明明有成交: 没拿到就是没拉成, 不能当成"没有对手"存下来
                raise pp.ApiError(0, "接口没有返回这个地址在这一轮的成交")
            if not result.settled:
                raise pp.ApiError(0, "接口里这一轮还没有结算结果")
            engine.cache.save_pairs(engine.series, address, start, result.pairs,
                                    pr.same_trades(result.record, cached), result.events, engine.clock())
            with self.lock:
                self.failed.pop(slot, None)
        except pr.Cancelled:
            pass
        except pp.ApiError as exc:
            with self.lock:
                if exc.status in (401, 403):
                    self.blocked = str(exc)
                self.failed[slot] = (engine.clock() + VERSUS_RETRY, str(exc))
        except Exception as exc:  # noqa: BLE001
            self.log("[注意] 拉取对手方数据时出错:\n" + traceback.format_exc())
            with self.lock:
                self.failed[slot] = (engine.clock() + VERSUS_RETRY, f"处理出错: {exc}")
        finally:
            with self.lock:
                self.flying.pop(slot, None)

    def day(self, day: dt.date, address: str, peer: Optional[str] = None, brief: bool = False) -> Dict[str, Any]:
        """某个地址在某一天的对手方。

        peer 给了的话, 改为返回它和这一个对手逐轮的往来。brief 为真时, 还没拉完就先不带明细(页面只要进度)。
        """
        engine = self.engine
        cache = engine.cache
        key = address.lower()
        cached = {record[0]: record[1:] for record in engine.address_days(day, [address]).get(key) or []}
        starts = sorted(cached)
        have = cache.get_pairs(engine.series, key, starts)
        missing = [start for start in starts if start not in have]
        if missing and self.pool is not None:
            now = engine.clock()
            waiting: List["concurrent.futures.Future[None]"] = []
            with self.lock:
                for start in missing if self.blocked is None and not self.closed.is_set() else []:
                    slot = (key, start)
                    future = self.flying.get(slot)
                    if future is None:
                        if len(waiting) >= self.batch or self.failed.get(slot, (0.0, ""))[0] > now:
                            continue
                        future = self.flying[slot] = self.pool.submit(self._fetch, address, start, cached[start])
                    waiting.append(future)
            if waiting:
                concurrent.futures.wait(waiting, timeout=self.wait)
                have = cache.get_pairs(engine.series, key, starts)
                missing = [start for start in starts if start not in have]

        now = engine.clock()
        with self.lock:
            blocked = self.blocked
            cooling = [start for start in missing
                       if (key, start) not in self.flying and self.failed.get((key, start), (0.0, ""))[0] > now]
            error = blocked or next((self.failed[(key, start)][1] for start in cooling), None)
        pending = len(missing) - len(cooling) if self.pool is not None and blocked is None else 0
        covered = {"volume": 0, "pnl": 0, "fees": 0, "rebates": 0}
        for start in have:
            record = cached[start]
            covered["volume"] += pr.record_volume(record)
            covered["pnl"] += record[pr.F["pnl"]]
            covered["fees"] += record[pr.F["fees"]]
            covered["rebates"] += record[pr.F["rebates"]]
        info: Dict[str, Any] = {
            "date": day.isoformat(),
            "address": address,
            "online": self.pool is not None,
            "rounds": len(starts),            # 这一天它参与过的已结算轮数
            "done": len(have),                # 其中对手方数据已经有了的
            "pending": pending,               # 还在拉 / 马上会拉的
            "failed": len(missing) - pending,  # 暂时拉不了的(出错了在等重试, 或者没有 API Key)
            "mismatch": sum(1 for ok, _ in have.values() if not ok),   # 明细和缓存里的记录对不上的轮数
            "error": error if missing else None,
            "covered": covered,               # 已经有对手方数据的这些轮次里, 这个地址自己的合计
        }
        if peer is not None:
            peer_key = peer.lower()
            info["peer"] = peer
            info["fields"] = MEETING_FIELDS
            info["rows"] = [[start] + list(values) for start, (_, pairs) in sorted(have.items())
                            for other, values in pairs.items() if other.lower() == peer_key]
            return info
        info["fields"] = VERSUS_FIELDS
        if brief and pending:
            info["rows"] = None
            return info
        last_at = pr.P["t_last"]
        totals: Dict[str, List[Any]] = {}
        for start, (_, pairs) in have.items():
            for other, values in pairs.items():
                row = totals.get(other.lower())
                if row is None:
                    row = totals[other.lower()] = [other, 0] + [0] * _PAIR_SUMS + [0]
                row[1] += 1
                for index in range(_PAIR_SUMS):
                    row[2 + index] += values[index]
                row[-1] = max(row[-1], start + values[last_at])
        taker_at, maker_at = 2 + pr.P["taker_usd"], 2 + pr.P["maker_usd"]
        info["rows"] = sorted(totals.values(), key=lambda row: (-(row[taker_at] + row[maker_at]), row[0].lower()))
        return info


# --------------------------------------------------------------------------- #
# 是不是 API 用户
# --------------------------------------------------------------------------- #
class Refused(Exception):
    """网站不让查(防护页、401/403)。和限流不是一回事: 限流歇一会儿就好, 这个不是等一等能解决的。"""


class Stopped(Exception):
    """看板正在退出。"""


def graphql_transport(url: str, body: bytes, headers: Dict[str, str], timeout: float) -> Tuple[int, Dict[str, str], bytes]:
    """发一个 POST, 返回 (状态码, 小写响应头, 响应体)。HTTP 错误不抛异常。"""
    request = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, {k.lower(): v for k, v in response.headers.items()}, response.read(1 << 20)
    except urllib.error.HTTPError as err:
        try:
            payload = err.read(1 << 20)
        except Exception:  # noqa: BLE001  响应体读不到不影响错误处理
            payload = b""
        return err.code, {k.lower(): v for k, v in (err.headers or {}).items()}, payload


class ApiUsers:
    """查地址是不是"API 用户"(在 Predict 开通了程序化下单的账户, 多半是机器人或做市程序)。

    这个标记只有 predict.fun 网站自己用的接口能查, 那不是官方开放接口: 网站可能限流, 也可能干脆
    不让网页以外的程序查。所以这里查得很慢(同时最多两个请求, 每个请求前都先歇一下), 查到的存进缓存,
    很久才重新查一次; 一旦被拒绝就停手, 歇上半小时再试, 不会换着花样硬闯。被拒绝期间页面会改由
    浏览器自己去查, 再不行就请用户把在 predict.fun 页面上查到的结果导入进来(见 store)。
    """

    def __init__(
        self,
        cache: pr.Cache,
        clock: Callable[[], float] = time.time,
        enabled: bool = True,
        transport: Callable[[str, bytes, Dict[str, str], float], Tuple[int, Dict[str, str], bytes]] = graphql_transport,
        pause: float = FLAG_PAUSE,
        log: Optional[Callable[[str], None]] = None,
    ) -> None:
        self.cache = cache
        self.clock = clock
        self.enabled = enabled
        self.transport = transport
        self.pause = pause
        self.log = log or (lambda message: None)
        self.ready = threading.Condition()
        self.halt = threading.Event()
        self.queue: "collections.deque[str]" = collections.deque()    # 排着队的小写地址, 最新问的在最前面
        self.queued: Set[str] = set()
        self.active: Set[str] = set()
        self.spelling: Dict[str, str] = {}
        self.skip: Dict[str, float] = {}                 # 查失败了的地址 -> 什么时候可以再试
        self.resting: Tuple[float, str] = (0.0, "")      # 歇到什么时候、为什么
        self.strikes = 0                                 # 连续几个地址没查成
        self.threads: List[threading.Thread] = []

    # -- 状态 --------------------------------------------------------------- #
    def state(self) -> Tuple[str, str]:
        """("ok" 正常 / "blocked" 网站不让查或正在限流 / "off" 没开, 说明)。"""
        if not self.enabled:
            return "off", "没有联网或者关掉了自动查询"
        until, reason = self.resting
        if until > self.clock():
            return "blocked", reason
        return "ok", ""

    def summary(self) -> Dict[str, Any]:
        known = self.cache.get_flags()
        state, reason = self.state()
        return {
            "state": state,
            "reason": reason,
            "known": len(known),
            "api": sorted(address for address, entry in known.items() if entry[0] == FLAG_YES),
        }

    def start(self) -> None:
        if not self.enabled or self.threads:
            return
        for number in range(FLAG_WORKERS):
            thread = threading.Thread(target=self._work, name=f"predict-flags-{number + 1}", daemon=True)
            thread.start()
            self.threads.append(thread)

    def stop(self) -> None:
        self.halt.set()
        with self.ready:
            self.ready.notify_all()

    # -- 页面来问 ----------------------------------------------------------- #
    def lookup(self, addresses: Sequence[str]) -> Dict[str, Any]:
        """这些地址里已经知道的标记(小写地址 -> 1 / 0 / 2); 不知道的和该重新查的排进队里慢慢查。"""
        now = self.clock()
        known = self.cache.get_flags(addresses)
        flags: Dict[str, int] = {}
        todo: List[str] = []
        for address in addresses:
            entry = known.get(address.lower())
            if entry is not None:
                flags[address.lower()] = entry[0]
                if now - entry[2] < FLAG_TTL.get(entry[0], 0):
                    continue
            todo.append(address)
        state, reason = self.state()
        pending = 0
        if todo and state == "ok":
            with self.ready:
                for address in reversed(todo):          # 倒着往队首放, 这样排在前面的地址先查
                    key = address.lower()
                    if self.skip.get(key, 0.0) > now:
                        continue
                    pending += 1
                    if key in self.queued or key in self.active:
                        continue
                    self.spelling[key] = address
                    self.queue.appendleft(key)
                    self.queued.add(key)
                while len(self.queue) > FLAG_QUEUE:
                    dropped = self.queue.pop()
                    self.queued.discard(dropped)
                    self.spelling.pop(dropped, None)
                self.ready.notify_all()
        return {"flags": flags, "pending": pending, "state": state, "reason": reason}

    def store(self, results: Any, source: str) -> int:
        """存一批别处查来的结果(浏览器直接查的、用户导入的): 地址 -> true / false / null(平台上查不到这个账户)。"""
        if not isinstance(results, dict):
            raise BadRequest("results 应当是 地址 -> true / false 的对象")
        if len(results) > MAX_FLAG_ITEMS:
            raise BadRequest(f"一次最多 {MAX_FLAG_ITEMS} 条")
        flags: Dict[str, int] = {}
        for address, value in results.items():
            if not isinstance(address, str) or not ADDRESS_RE.match(address):
                raise BadRequest(f"不是合法的地址: {str(address)[:60]}")
            if value is True:
                flags[address.lower()] = FLAG_YES
            elif value is False:
                flags[address.lower()] = FLAG_NO
            elif value is None:
                flags[address.lower()] = FLAG_NONE
            else:
                raise BadRequest("每个地址的结果只能是 true、false 或 null")
        if flags:
            self.cache.save_flags(flags, source, self.clock())
            with self.ready:                          # 已经知道了的就不用再排队去查
                for key in flags:
                    if key in self.queued:
                        self.queued.discard(key)
                        self.queue.remove(key)
                        self.spelling.pop(key, None)
        return len(flags)

    # -- 去网站查 ----------------------------------------------------------- #
    def _nap(self, seconds: float) -> None:
        if seconds > 0 and self.halt.wait(seconds):
            raise Stopped()

    def _rest(self, seconds: float, reason: str) -> None:
        """停手: 清空队列, 过 seconds 秒再试。"""
        with self.ready:
            fresh = self.resting[0] <= self.clock()
            self.resting = (self.clock() + seconds, reason)
            self.queue.clear()
            self.queued.clear()
            self.spelling.clear()
        if fresh:
            self.log(f"[注意] 查不了 API 用户标记: {reason}; {int(seconds // 60)} 分钟后再试")

    def _query(self, query: str, address: str, operation: str) -> Dict[str, Any]:
        """发一个查询, 返回响应里的 data。限流和服务端出错会重试几次; 被拒绝抛 Refused, 其余失败抛 ApiError。"""
        body = json.dumps({"query": query, "variables": {"address": address}, "operationName": operation}).encode("utf-8")
        headers = {"Content-Type": "application/json", "Accept": "application/json", "User-Agent": pp.USER_AGENT}
        status, message = 0, "请求失败"
        for attempt in range(FLAG_ATTEMPTS):
            self._nap(self.pause)
            wait = float(2 ** attempt)
            try:
                status, response_headers, raw = self.transport(GRAPHQL_URL, body, headers, FLAG_TIMEOUT)
            except (urllib.error.URLError, OSError, http.client.HTTPException) as exc:
                status, retry, message = 0, True, f"网络请求失败: {exc}"
            else:
                retry = status == 429 or 500 <= status < 600
                try:
                    wait = max(wait, min(float(response_headers.get("retry-after") or 0), 60.0))
                except ValueError:
                    pass
                try:
                    payload = json.loads(raw)
                except ValueError:
                    payload = None
                if status in (401, 403):
                    raise Refused(f"HTTP {status}")
                if not isinstance(payload, dict):
                    if not retry:       # 没报错却不是 JSON: 多半是网站的防护页
                        raise Refused(f"HTTP {status}, 返回的不是 JSON")
                    message = f"HTTP {status}"
                else:
                    errors = payload.get("errors") if isinstance(payload.get("errors"), list) else []
                    texts = [f"{(item or {}).get('message') or ''} {((item or {}).get('extensions') or {}).get('code') or ''}"
                             for item in errors if isinstance(item, dict)]
                    if any(RATE_LIMIT_RE.search(text) for text in texts):
                        status, retry = status if status != 200 else 429, True
                    if status == 200 and not errors and isinstance(payload.get("data"), dict):
                        return payload["data"]
                    message = f"HTTP {status}: " + ("; ".join(text.strip() for text in texts)[:200] or "请求失败")
            if not retry or attempt == FLAG_ATTEMPTS - 1:
                raise pp.ApiError(status, message, GRAPHQL_URL)
            self._nap(wait)
        raise pp.ApiError(status, message, GRAPHQL_URL)   # 理论上走不到这里

    def ask(self, address: str) -> int:
        """问网站这个地址是不是 API 用户, 返回 FLAG_YES / FLAG_NO / FLAG_NONE。"""
        account = self._query(ACCOUNT_QUERY, address, "GetPredictAccount").get("account")
        canonical = account.get("address") if isinstance(account, dict) else None
        if not isinstance(canonical, str) or not ADDRESS_RE.match(canonical):
            return FLAG_NONE
        answer = self._query(API_USER_QUERY, canonical, "GetIsApiUser").get("isApiUser")
        if answer is True:
            return FLAG_YES
        if answer is False:
            return FLAG_NO
        raise pp.ApiError(0, "接口没有返回明确的 true / false", GRAPHQL_URL)

    def resolve(self, address: str) -> Optional[int]:
        """查一个地址并存下结果; 查不了(被拒绝、限流、出错)返回 None。"""
        key = address.lower()
        if self.state()[0] != "ok":
            return None
        try:
            flag = self.ask(address)
        except Refused as exc:
            self._rest(FLAG_REST, f"predict.fun 拒绝了看板服务的查询({exc})")
            return None
        except pp.ApiError as exc:
            with self.ready:
                self.strikes += 1
                strikes = self.strikes
                self.skip[key] = self.clock() + FLAG_SKIP
                if len(self.skip) > 5000:
                    self.skip.clear()
            if exc.status == 429:
                self._rest(FLAG_COOL, "predict.fun 在限流")
            elif strikes >= 5:          # 一个接一个地失败: 多半是接口变了或者网络不通, 别再一个个去试
                self._rest(FLAG_REST, f"查询接连失败({exc})")
            return None
        with self.ready:
            self.strikes = 0
        self.cache.save_flags({key: flag}, "auto", self.clock())
        return flag

    def _work(self) -> None:
        while not self.halt.is_set():
            with self.ready:
                while not self.queue and not self.halt.is_set():
                    self.ready.wait(1.0)
                if self.halt.is_set():
                    return
                key = self.queue.popleft()
                self.queued.discard(key)
                address = self.spelling.pop(key, key)
                self.active.add(key)
            try:
                self.resolve(address)
            except Stopped:
                return
            except Exception:  # noqa: BLE001
                self.log("[注意] 查 API 用户标记时出错:\n" + traceback.format_exc())
            finally:
                with self.ready:
                    self.active.discard(key)


# --------------------------------------------------------------------------- #
# 应用: 把上面这些拼起来, 给 HTTP 处理器用
# --------------------------------------------------------------------------- #
def find_book_tool(explicit: Optional[str] = None) -> Optional[str]:
    """predict-book 程序在哪。--book-bin / PREDICT_BOOK_BIN 指明的优先; 否则在脚本旁边、target/release/ 和 PATH 里找。"""
    name = "predict-book.exe" if os.name == "nt" else "predict-book"
    chosen = (explicit or os.environ.get(BOOK_BIN_ENV) or "").strip()
    if chosen:
        if not (os.path.isfile(chosen) and os.access(chosen, os.X_OK)):
            raise ValueError(f"找不到 predict-book 程序: {chosen}(来自 --book-bin 或环境变量 {BOOK_BIN_ENV})")
        return os.path.abspath(chosen)
    here = os.path.dirname(os.path.abspath(__file__))
    for path in (os.path.join(here, name), os.path.join(here, "target", "release", name)):
        if os.path.isfile(path) and os.access(path, os.X_OK):
            return path
    return shutil.which(name)


class BookLab:
    """订单簿录制和策略分析。活是 predict-book 程序干的: 这里启动并看着录制进程, 把页面的请求转成它的命令。

    参数一律以列表传给它(不经过 shell), 而且先按白名单检查过; API Key 只通过环境变量给录制进程, 不出现在命令行上。
    """

    def __init__(
        self,
        binary: Optional[str],
        cache_dir: str,
        series: str,
        tz_name: str,
        record: bool = False,
        api_key: Optional[str] = None,
        extra: Sequence[str] = (),
        log: Optional[Callable[[str], None]] = None,
        run: Callable[..., Any] = subprocess.run,
        popen: Callable[..., Any] = subprocess.Popen,
    ) -> None:
        self.binary = binary
        self.record = bool(record and binary)
        self.common = [f"--cache-dir={cache_dir}", f"--series={series}", f"--tz={tz_name}"] + list(extra)
        self.log = log or (lambda message: None)
        self._run, self._popen = run, popen
        # 分析只读本地文件, 用不着 API Key: 不把它交给那些进程
        self.plain_env = {name: value for name, value in os.environ.items() if name != "PREDICT_API_KEY"}
        self.record_env = dict(self.plain_env)
        if api_key:
            self.record_env["PREDICT_API_KEY"] = api_key
        self.slots = threading.BoundedSemaphore(BOOK_JOBS)
        self.lock = threading.Lock()
        self.stopping = threading.Event()
        self.thread: Optional[threading.Thread] = None
        self.child: Any = None
        self.last_exit: Optional[int] = None
        self.lines: "collections.deque[str]" = collections.deque(maxlen=BOOK_LOG_LINES)
        self.store_cache: Tuple[float, Optional[Dict[str, Any]], Optional[str]] = (0.0, None, None)

    # -- 调用 predict-book 的只读命令 ------------------------------------------- #
    def call(self, command: str, options: Sequence[str] = (), timeout: float = BOOK_TIMEOUT, heavy: bool = True) -> Any:
        """跑一次 predict-book 的只读命令, 返回它输出的 JSON。heavy: 费时的分析要排队, 同时只算几个。"""
        if self.binary is None:
            raise BadRequest(BOOK_NO_TOOL)
        if heavy and not self.slots.acquire(timeout=BOOK_BUSY_WAIT):
            raise BadRequest("前面还有分析没算完, 请过一会儿再试")
        try:
            done = self._run([self.binary, command, "--json", *self.common, *options], stdin=subprocess.DEVNULL,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout, env=self.plain_env, check=False)
        except subprocess.TimeoutExpired:
            raise BadRequest(f"算了 {timeout:.0f} 秒还没算完: 请缩短日期范围, 或者少给几组参数") from None
        except OSError as exc:
            raise BadRequest(f"启动不了 predict-book: {exc}") from exc
        finally:
            if heavy:
                self.slots.release()
        if done.returncode != 0:
            lines = [line.strip() for line in done.stderr.decode("utf-8", "replace").splitlines() if line.strip()]
            message = lines[-1] if lines else f"predict-book 出错了(代码 {done.returncode})"
            raise BadRequest(message[4:] if message.startswith("错误: ") else message)
        try:
            return json.loads(done.stdout.decode("utf-8"))
        except (ValueError, UnicodeDecodeError) as exc:
            raise RuntimeError("predict-book 的输出不是合法的 JSON") from exc

    def status(self) -> Dict[str, Any]:
        """录制器在不在跑、已经录了多少。"""
        with self.lock:
            child = self.child
            info: Dict[str, Any] = {
                "available": self.binary is not None,
                "managed": self.record,                                   # 是不是由看板负责启动
                "running": child is not None and child.poll() is None,    # 看板启动的那个进程还在不在
                "exit": self.last_exit,
                "log": list(self.lines),
                "store": None,
                "error": None if self.binary else BOOK_NO_TOOL,
            }
            stamp, store, error = self.store_cache
        if self.binary is None:
            return info
        if store is None and error is None or time.monotonic() - stamp > 1.5:
            try:
                store, error = self.call("status", timeout=15, heavy=False), None
                store.pop("path", None)        # 服务器上的文件路径不必告诉页面
            except BadRequest as exc:
                store, error = None, str(exc)
            with self.lock:
                self.store_cache = (time.monotonic(), store, error)
        info["store"], info["error"] = store, error
        return info

    # -- 录制进程 --------------------------------------------------------------- #
    def start(self) -> None:
        if self.record and self.thread is None:
            self.thread = threading.Thread(target=self._supervise, name="book-recorder", daemon=True)
            self.thread.start()

    def _supervise(self) -> None:
        """启动录制进程, 把它说的话转到看板的日志里; 它意外退出了就过一会儿重启。"""
        failures = 0
        yielding = False              # 已经有别的录制程序在录同一份数据, 这边先让着
        while not self.stopping.is_set():
            began = time.monotonic()
            try:
                # 标准输入留着不关: 看板一退出它就读到结尾, 录制进程据此自己停下(--stop-with-stdin), 不会变成没人管的进程
                child = self._popen([self.binary, "record", "--stop-with-stdin", *self.common], stdin=subprocess.PIPE,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env=self.record_env)
            except OSError as exc:
                self._say(f"启动不了录制程序: {exc}")
                code: Optional[int] = None
            else:
                with self.lock:
                    self.child = child
                for raw in child.stderr:
                    self._say(raw.decode("utf-8", "replace").rstrip())
                code = child.wait()
                with self.lock:
                    self.child, self.last_exit = None, code
            if self.stopping.wait(0.5):       # 是看板自己在退出(Ctrl+C 两边都会收到): 不用重启
                return
            if code == BOOK_BUSY_EXIT:
                # 同一份数据只能有一个程序在录(两个一起写, 回放出来的订单簿会出错)。这不算出错: 等对方停了再接手
                if not yielding:
                    self._say(f"已经有另一个录制程序在录这份数据, 看板这边先不录; 每 {BOOK_BUSY_RETRY:g} 秒看一次, 它停了就接手")
                yielding, failures = True, 0
                if self.stopping.wait(BOOK_BUSY_RETRY):
                    return
                continue
            yielding = False
            failures = 1 if time.monotonic() - began > 300 else failures + 1     # 跑了很久才退出的, 不算连续失败
            delay = BOOK_RESTART[min(failures, len(BOOK_RESTART)) - 1]
            self._say(f"录制程序退出了(代码 {code}), {delay} 秒后重新启动")
            if self.stopping.wait(delay):
                return

    def _say(self, line: str) -> None:
        if not line:
            return
        with self.lock:
            self.lines.append(line)
        self.log("[录制] " + line)

    def stop(self) -> None:
        self.stopping.set()
        with self.lock:
            child = self.child
        if child is None:
            return
        try:
            child.stdin.close()               # 让它正常收尾
        except OSError:
            pass
        try:
            child.wait(timeout=BOOK_STOP_WAIT)
        except subprocess.TimeoutExpired:
            child.kill()
        if self.thread is not None:
            self.thread.join(timeout=3)


def book_window(query: Mapping[str, str], today: dt.date) -> List[str]:
    """页面选的日期范围 -> predict-book 的 --date / --days。"""
    last = parse_iso_day(query.get("date") or today.isoformat())
    try:
        days = int(query.get("days") or 1)
    except ValueError as exc:
        raise BadRequest("days 应当是天数") from exc
    if not 1 <= days <= BOOK_MAX_DAYS:
        raise BadRequest(f"一次最多分析 {BOOK_MAX_DAYS} 天")
    return [f"--date={last.isoformat()}", f"--days={days}"]


def book_option(query: Mapping[str, str], key: str, flag: str, pattern: "re.Pattern[str]") -> List[str]:
    """页面传来的一个参数 -> predict-book 的一个选项。只放行写法完全符合预期的值; 没给就用 predict-book 的默认值。"""
    value = (query.get(key) or "").strip().lower()
    if not value:
        return []
    if len(value) > 120 or not pattern.fullmatch(value):
        raise BadRequest(f"参数 {key} 的写法不对")
    return [f"{flag}={value}"]


BACKTEST_LISTS = (          # 可以给多个值(逗号隔开)来批量比较的参数: 页面参数名, predict-book 的选项, 写法
    ("side", "--side", SIDES_RE),
    ("from", "--from", NUMBERS_RE),
    ("to", "--to", NUMBERS_RE),
    ("min", "--min-price", NUMBERS_RE),
    ("max", "--max-price", NUMBERS_RE),
    ("lookback", "--lookback", NUMBERS_RE),
    ("move", "--min-move", NUMBERS_RE),
    ("tp", "--take-profit", MAYBE_NUMBERS_RE),
    ("sl", "--stop-loss", MAYBE_NUMBERS_RE),
    ("exit", "--exit-at", MAYBE_NUMBERS_RE),
)
BACKTEST_SINGLES = (        # 只能给一个值的
    ("spread", "--max-spread", NUMBER_RE),
    ("stake", "--stake", NUMBER_RE),
    ("latency", "--latency", NUMBER_RE),
    ("stale", "--max-stale", NUMBER_RE),
    ("sort", "--sort", re.compile(r"^(pnl|roi)$")),
    ("top", "--top", re.compile(r"^\d{1,3}$")),
    ("entries", "--min-entries", re.compile(r"^\d{1,6}$")),
)


def backtest_options(query: Mapping[str, str]) -> List[str]:
    options: List[str] = []
    combinations = 1
    for key, flag, pattern in BACKTEST_LISTS:
        option = book_option(query, key, flag, pattern)
        options += option
        if option and key not in ("lookback", "move"):
            combinations *= option[0].count(",") + 1
    sides = (query.get("side") or "").lower().split(",")
    if "momentum" in sides or "reversal" in sides:      # 这两个参数只有追涨 / 抄底用得上
        for key in ("lookback", "move"):
            combinations *= (query.get(key) or "").count(",") + 1
    if combinations > BOOK_MAX_GRID:
        raise BadRequest(f"参数组合太多了({combinations} 组), 页面上一次最多比较 {BOOK_MAX_GRID} 组; 更多的请用命令行 predict-book backtest")
    for key, flag, pattern in BACKTEST_SINGLES:
        options += book_option(query, key, flag, pattern)
    return options


class App:
    def __init__(
        self,
        engine: Engine,
        watchlist: Watchlist,
        client: Any = None,
        rebate_rate: Decimal = pp.ZERO,
        workers: int = pr.DEFAULT_WORKERS,
        auto_days: int = 1,
        web_dir: str = WEB_DIR,
        log: Optional[Callable[[str], None]] = None,
        verbose: bool = False,
        api_check: bool = True,
        flag_transport: Any = graphql_transport,
        lab: Optional[BookLab] = None,
    ) -> None:
        self.engine = engine
        self.lab = lab or BookLab(None, "", engine.series, pp.tz_label(engine.tz))
        self.watchlist = watchlist
        self.client = client
        self.workers = workers
        self.web_dir = web_dir
        self.log = log or (lambda message: None)
        self.verbose = verbose
        self.syncer = Syncer(engine, client, rebate_rate, workers, auto_days, log=self.log) if client else None
        self.live = LiveTracker(engine, client, rebate_rate) if client else None
        self.book = BookTracker(engine, client) if client else None
        self.versus = Versus(engine, client, workers, log=self.log)
        # 没有联网(离线模式 / 没有 API Key)时不去网站查 API 用户标记, 只用已经存下来的和导入的
        self.flags = ApiUsers(engine.cache, engine.clock, enabled=bool(client) and api_check,
                              transport=flag_transport, log=self.log)
        self.status_cache: Tuple[float, Optional[Dict[str, Any]]] = (0.0, None)
        self.lock = threading.Lock()

    def start(self) -> None:
        for worker in (self.syncer, self.live, self.book, self.flags, self.lab):
            if worker is not None:
                worker.start()

    def stop(self) -> None:
        for worker in (self.syncer, self.live, self.book, self.flags, self.versus, self.lab):
            if worker is not None:
                worker.stop()

    # -- 各个接口的数据 ----------------------------------------------------- #
    def meta(self) -> Dict[str, Any]:
        engine = self.engine
        return {
            "version": APP_VERSION,
            "snapshot": False,
            "series": engine.series,
            "interval": engine.interval,
            "timezone": pp.tz_label(engine.tz),
            "today": engine.today().isoformat(),
            "now": engine.clock(),
            "utcOffset": engine.utc_offset(engine.today()),
            "fields": ROW_FIELDS,
            "recordFields": RECORD_FIELDS,
            "roundFields": ROUND_FIELDS,
            "online": self.client is not None,      # 能不能请求接口(拉取新数据、查昵称、实时监控)
            "bigFill": BIG_FILL,
            "apiCheck": self.flags.enabled,         # 会不会自动去查"是不是 API 用户"
            "graphql": GRAPHQL_URL,
            "lab": {"available": self.lab.binary is not None, "managed": self.lab.record,
                    "maxDays": BOOK_MAX_DAYS, "maxGrid": BOOK_MAX_GRID},
        }

    def status(self) -> Dict[str, Any]:
        engine = self.engine
        now = time.monotonic()
        with self.lock:
            stamp, cached = self.status_cache
            if cached is not None and now - stamp < 1.5:
                return cached
        data = {
            "now": engine.clock(),
            "today": engine.today().isoformat(),
            "days": [engine.day_info(day) for day in engine.available_days()],
            "sync": self.syncer.status() if self.syncer else {"enabled": False, "blocked": None, "jobs": []},
        }
        with self.lock:
            self.status_cache = (now, data)
        return data

    def names(self, addresses: Sequence[str]) -> Dict[str, str]:
        """这些地址的昵称(小写地址 -> 昵称, 没有昵称的是空字符串); 缓存里没有的去接口查。"""
        cache = self.engine.cache
        now = self.engine.clock()
        known = cache.get_names(addresses, now)
        unknown = [address for address in addresses if address.lower() not in known]
        if unknown and self.client is not None:
            found = pr.fetch_names(self.client, unknown, min(self.workers, 8))
            cache.save_names(found, now)
            known.update({address.lower(): name for address, name in found.items()})
        return known

    def smart(self) -> List[Dict[str, Any]]:
        today = self.engine.today()
        return self.engine.top_addresses([today - dt.timedelta(days=1), today])

    def live_view(self) -> Dict[str, Any]:
        if self.live is None:
            return {"enabled": False, "now": self.engine.clock(), "interval": self.engine.interval,
                    "round": None, "prev": None, "smart": [], "error": None}
        self.live.touch()
        return self.live.view(self.watchlist.addresses(), self.smart())

    def book_view(self, ahead: int) -> Dict[str, Any]:
        if self.book is None:
            return {"enabled": False, "now": self.engine.clock(), "book": None, "error": None}
        self.book.touch(ahead)
        return self.book.view(ahead, BOOK_FIRST_WAIT)

    def sync(self, day: dt.date) -> Dict[str, Any]:
        if self.syncer is None:
            raise BadRequest("没有 API Key 或处于离线模式, 无法拉取数据")
        return self.syncer.request(day)

    # -- 快照 --------------------------------------------------------------- #
    def snapshot(self, days: Sequence[dt.date], detail_top: int = 20, with_watchlist: bool = True) -> str:
        return build_snapshot(self, days, detail_top, with_watchlist)


# --------------------------------------------------------------------------- #
# 快照: 把页面和数据打成一个可以离线打开的 HTML 文件
# --------------------------------------------------------------------------- #
LINK_RE = re.compile(r'<link rel="stylesheet" href="([^"]+)">')
SCRIPT_RE = re.compile(r'<script src="([^"]+)"></script>')
SNAPSHOT_CSP = ("default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; "
                "base-uri 'none'; form-action 'none'")


def read_asset(web_dir: str, name: str) -> str:
    root = os.path.realpath(web_dir)
    path = os.path.realpath(os.path.join(root, name))
    if os.path.commonpath([root, path]) != root or not os.path.isfile(path):
        raise NotFound(f"页面文件缺失: {name}")
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def pack(data: Any) -> str:
    """JSON -> gzip -> base64, 页面里用自带的解压代码读。"""
    return base64.b64encode(gz_json(data, 9)).decode("ascii")


def build_snapshot(app: App, days: Sequence[dt.date], detail_top: int = 20, with_watchlist: bool = True) -> str:
    engine = app.engine
    days = sorted(set(days))
    if not days:
        raise BadRequest("至少要选一天")
    payloads = {day: engine.day_data(day) for day in days}
    watch_items = app.watchlist.get() if with_watchlist else []

    # 带逐轮明细的地址: 观察列表 + 每一天盈亏最多的几个 + 这几天合计盈亏最多的几个
    chosen: Dict[str, str] = {item["address"].lower(): item["address"] for item in watch_items}
    pnl_at = 1 + pr.S["pnl"]
    merged: Dict[str, List[Any]] = {}
    def ends(items: Sequence[Any]) -> List[Any]:
        """排好序的列表两头各取 detail_top 个(0 就是一个都不取; 注意 items[-0:] 是整个列表)。"""
        if detail_top <= 0:
            return []
        return list(items[:detail_top]) + list(items[max(len(items) - detail_top, detail_top):])

    for day in days:
        rows = payloads[day]["rows"]
        for row in ends(rows):
            chosen.setdefault(row[0].lower(), row[0])
        for row in rows:
            current = merged.get(row[0].lower())
            if current is None:
                merged[row[0].lower()] = [row[0], row[pnl_at]]
            else:
                current[1] += row[pnl_at]
    ranked = sorted(merged.values(), key=lambda item: -item[1])
    for address, _ in ends(ranked):
        chosen.setdefault(address.lower(), address)

    details: Dict[str, Dict[str, List[List[int]]]] = {}
    addresses = list(chosen.values())
    for day in days:
        found: Dict[str, List[List[int]]] = {}
        for position in range(0, len(addresses), 40):
            found.update(engine.address_days(day, addresses[position:position + 40]))
        details[day.isoformat()] = {key: rows for key, rows in found.items() if rows}

    present = {row[0].lower() for day in days for row in payloads[day]["rows"]}
    names = {key: name for key, name in engine.cache.all_names().items() if key in present}
    flags = {key: entry[0] for key, entry in engine.cache.get_flags().items() if key in present}
    meta = app.meta()
    meta.update(snapshot=True, online=False, apiCheck=False, generatedAt=engine.clock())
    data = {
        "meta": meta,
        "status": {
            "now": engine.clock(),
            "today": engine.today().isoformat(),
            "days": [engine.day_info(day) for day in days],
            "sync": {"enabled": False, "blocked": None, "jobs": []},
        },
        "days": {day.isoformat(): pack(payloads[day]) for day in days},
        "details": pack(details),
        "detailAddresses": sorted(chosen),
        "names": names,
        "flags": flags,
        "watchlist": watch_items,
    }
    blob = json.dumps(data, separators=(",", ":"), ensure_ascii=False).replace("<", "\\u003c")

    page = read_asset(app.web_dir, "index.html")

    def inline_style(match: "re.Match[str]") -> str:
        return "<style>\n" + read_asset(app.web_dir, match.group(1)).replace("</style", "<\\/style") + "\n</style>"

    def inline_script(match: "re.Match[str]") -> str:
        return "<script>\n" + read_asset(app.web_dir, match.group(1)).replace("</script", "<\\/script") + "\n</script>"

    page = LINK_RE.sub(inline_style, page)
    first_script = SCRIPT_RE.search(page)
    if first_script is None:
        raise NotFound("index.html 里没有找到脚本")
    head = page[:first_script.start()]
    tail = SCRIPT_RE.sub(inline_script, page[first_script.start():])
    embedded = f'<script type="application/json" id="snapshot-data">{blob}</script>\n'
    page = head + embedded + tail
    policy = f'<meta http-equiv="Content-Security-Policy" content="{SNAPSHOT_CSP}">'
    return page.replace("<head>", "<head>\n" + policy, 1)


# --------------------------------------------------------------------------- #
# HTTP
# --------------------------------------------------------------------------- #
CONTENT_TYPES = {
    ".html": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".svg": "image/svg+xml",
    ".json": "application/json; charset=utf-8",
}
# connect-src 里多出来的那个地址: 看板服务查不了"是不是 API 用户"时, 页面会自己去问 predict.fun(见 ApiUsers)
PAGE_CSP = ("default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; "
            f"connect-src 'self' {GRAPHQL_ORIGIN}; "
            "object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")
STATIC_RE = re.compile(r"^/(?:[A-Za-z0-9_-]+/)?[A-Za-z0-9_.-]+\.(?:html|css|js|svg)$")
HOSTNAME_RE = re.compile(r"^[a-z0-9_-]+(?:\.[a-z0-9_-]+)*\.?$")
PUBLIC_URL_ENV = "PREDICT_PUBLIC_URL"
PROXY_HINT = f"看板放在反向代理后面时, 要用启动参数 --public-url(或环境变量 {PUBLIC_URL_ENV})写上网页实际打开的地址"
PASSWORD_ENV = "PREDICT_WEB_PASSWORD"
PASSWORD_MIN = 8
LOGIN_CHALLENGE = 'Basic realm="Predict Board", charset="UTF-8"'
LOGIN_DELAY = 0.5          # 密码不对时等这么久再回答


class Handler(http.server.BaseHTTPRequestHandler):
    server_version = "PredictBoard"
    sys_version = ""
    protocol_version = "HTTP/1.1"
    timeout = 60
    unread_body = False

    @property
    def app(self) -> App:
        return self.server.app  # type: ignore[attr-defined]

    def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
        if self.app.verbose:
            sys.stderr.write("%s - %s\n" % (self.address_string(), format % args))

    # -- 应答 --------------------------------------------------------------- #
    def reply(
        self,
        status: int,
        body: bytes,
        content_type: str,
        gzipped: bool = False,
        extra: Optional[Mapping[str, str]] = None,
    ) -> None:
        accepts = "gzip" in (self.headers.get("Accept-Encoding") or "").lower()
        if gzipped and not accepts:
            body, gzipped = gzip.decompress(body), False
        elif not gzipped and accepts and len(body) > 1024:
            body, gzipped = gzip.compress(body, 5), True
        self.send_response(status)
        if self.unread_body:   # 请求体没读完: 应答后断开, 否则剩下的字节会被当成下一个请求
            self.send_header("Connection", "close")
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        if gzipped:
            self.send_header("Content-Encoding", "gzip")
        self.send_header("Vary", "Accept-Encoding")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("X-Frame-Options", "DENY")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Cross-Origin-Resource-Policy", "same-origin")
        self.send_header("Content-Security-Policy", PAGE_CSP)
        for name, value in (extra or {}).items():
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def reply_json(self, data: Any, status: int = 200) -> None:
        body = json.dumps(data, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
        self.reply(status, body, CONTENT_TYPES[".json"])

    def fail(self, status: int, message: str) -> None:
        self.reply_json({"error": message}, status)

    # -- 检查 --------------------------------------------------------------- #
    def check_host(self) -> None:
        """只在本机监听时, Host 必须是本机地址(或 --public-url 写明的地址) —— 防止恶意网页通过 DNS 重绑定读到这里的数据。"""
        allowed = self.server.allowed_hosts  # type: ignore[attr-defined]
        if allowed is not None and (self.headers.get("Host") or "").lower() not in allowed:
            raise Forbidden(f"不接受这个 Host({PROXY_HINT})")

    def check_login(self) -> None:
        """设了访问密码时, 每个请求都要带着它: HTTP Basic 认证, 浏览器会自己弹框来问, 用户名随便填。"""
        expected = self.server.password_digest  # type: ignore[attr-defined]
        if expected is None:
            return
        scheme, _, encoded = (self.headers.get("Authorization") or "").strip().partition(" ")
        if scheme.lower() == "basic" and encoded.strip():
            try:
                supplied = base64.b64decode(encoded.strip(), validate=True).partition(b":")[2]
            except ValueError:
                supplied = b""
            # 比的是摘要: 花的时间和密码对了几位、有多长都没有关系
            if hmac.compare_digest(hashlib.sha256(supplied).digest(), expected):
                return
            self.server.pause(LOGIN_DELAY)  # type: ignore[attr-defined]  不让人很快地一个个试
        raise Unauthorized("需要访问密码")

    def check_origin(self) -> None:
        """浏览器给 POST 带的来源必须是看板自己的页面: 主机就是这次请求的 Host, 或者是 --public-url 写明的地址。
        协议不限 —— 页面经过 HTTPS 反向代理打开时来源是 https 的, 而到这里的请求是 http。"""
        origin = (self.headers.get("Origin") or "").lower()
        if not origin:
            return
        host = (self.headers.get("Host") or "").lower()
        if origin not in (f"http://{host}", f"https://{host}") \
                and origin not in self.server.allowed_origins:  # type: ignore[attr-defined]
            raise Forbidden(f"不接受来自其他网页的请求({PROXY_HINT})")

    def read_json(self) -> Any:
        """读 POST 的 JSON。必须是 application/json(别的网站的表单发不出这种请求), 来源也必须是本页面。"""
        content_type = (self.headers.get("Content-Type") or "").split(";")[0].strip().lower()
        if content_type != "application/json":
            raise BadRequest("请求体必须是 application/json")
        self.check_origin()
        if self.headers.get("Transfer-Encoding"):
            raise BadRequest("不支持分块传输的请求体")
        try:
            length = int(self.headers.get("Content-Length") or "")
        except ValueError as exc:
            raise BadRequest("缺少 Content-Length") from exc
        if length < 0 or length > MAX_BODY:
            raise BadRequest("请求体太大")
        raw = self.rfile.read(length)
        if len(raw) < length:
            raise BadRequest("请求体不完整")
        self.unread_body = False
        try:
            return json.loads(raw.decode("utf-8"))
        except (ValueError, UnicodeDecodeError) as exc:
            raise BadRequest("请求体不是合法的 JSON") from exc

    # -- 路由 --------------------------------------------------------------- #
    def do_GET(self) -> None:  # noqa: N802
        self.dispatch("GET")

    def do_HEAD(self) -> None:  # noqa: N802
        self.dispatch("GET")

    def do_POST(self) -> None:  # noqa: N802
        self.dispatch("POST")

    def dispatch(self, method: str) -> None:
        self.unread_body = bool(self.headers.get("Transfer-Encoding")) \
            or (self.headers.get("Content-Length") or "0").strip() != "0"
        try:
            self.check_host()
            self.check_login()
            parsed = urllib.parse.urlsplit(self.path)
            query = {key: values[-1] for key, values in urllib.parse.parse_qs(parsed.query).items()}
            if parsed.path.startswith("/api/"):
                handler = getattr(self, f"api_{method.lower()}_{parsed.path[5:].replace('/', '_')}", None) \
                    if re.match(r"^/api/[a-z]+$", parsed.path) else None
                if handler is None:
                    raise NotFound("没有这个接口")
                handler(query)
            elif method == "GET":
                self.static(parsed.path)
            else:
                raise NotFound("没有这个接口")
        except BadRequest as exc:
            self.fail(400, str(exc))
        except Forbidden as exc:
            self.fail(403, str(exc))
        except Unauthorized as exc:
            body = json.dumps({"error": str(exc)}, ensure_ascii=False).encode("utf-8")
            self.reply(401, body, CONTENT_TYPES[".json"], extra={"WWW-Authenticate": LOGIN_CHALLENGE})
        except NotFound as exc:
            self.fail(404, str(exc))
        except pp.ApiError as exc:
            self.fail(502, f"接口错误: {exc}")
        except (ConnectionError, socket.timeout):   # 浏览器中途断开或迟迟不发完: 不算服务出错
            self.close_connection = True
        except Exception:  # noqa: BLE001  出错细节只记在服务端, 不发给浏览器
            self.app.log("[注意] 处理请求时出错:\n" + traceback.format_exc())
            try:
                self.fail(500, "服务内部出错, 详情见运行窗口")
            except OSError:
                pass

    def static(self, path: str) -> None:
        if path == "/":
            path = "/index.html"
        if not STATIC_RE.match(path) or ".." in path:
            raise NotFound("没有这个页面")
        text = read_asset(self.app.web_dir, path.lstrip("/"))
        self.reply(200, text.encode("utf-8"), CONTENT_TYPES[os.path.splitext(path)[1]])

    # -- 接口 --------------------------------------------------------------- #
    def api_get_meta(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.meta())

    def api_get_status(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.status())

    def api_get_day(self, query: Mapping[str, str]) -> None:
        day = parse_iso_day(query.get("date"))
        if day > self.app.engine.today() + dt.timedelta(days=1):
            raise BadRequest("这一天还没到")
        _, payload = self.app.engine.day_payload(day)
        self.reply(200, payload, CONTENT_TYPES[".json"], gzipped=True)

    def api_get_address(self, query: Mapping[str, str]) -> None:
        day = parse_iso_day(query.get("date"))
        addresses = clean_addresses((query.get("address") or "").split(","))
        if not addresses:
            raise BadRequest("缺少地址")
        self.reply_json({
            "date": day.isoformat(),
            "fields": RECORD_FIELDS,
            "addresses": self.app.engine.address_days(day, addresses),
        })

    def api_get_round(self, query: Mapping[str, str]) -> None:
        try:
            start = int(query.get("start") or "")
        except ValueError as exc:
            raise BadRequest("start 应当是这一轮开始的 Unix 秒") from exc
        if not 0 <= start < 2 ** 40:
            raise BadRequest("start 应当是这一轮开始的 Unix 秒")
        self.reply_json(self.app.engine.round_detail(start))

    def api_get_names(self, query: Mapping[str, str]) -> None:
        self.reply_json({"names": self.app.engine.cache.all_names()})

    def api_post_names(self, query: Mapping[str, str]) -> None:
        body = self.read_json()
        addresses = clean_addresses(body.get("addresses") if isinstance(body, dict) else [])
        self.reply_json({"names": self.app.names(addresses)})

    def api_get_watchlist(self, query: Mapping[str, str]) -> None:
        self.reply_json({"items": self.app.watchlist.get()})

    def api_post_watchlist(self, query: Mapping[str, str]) -> None:
        body = self.read_json()
        self.reply_json({"items": self.app.watchlist.replace(body.get("items") if isinstance(body, dict) else None)})

    def api_post_sync(self, query: Mapping[str, str]) -> None:
        body = self.read_json()
        day = parse_iso_day(body.get("date") if isinstance(body, dict) else None)
        self.reply_json({"job": self.app.sync(day)})

    def api_get_live(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.live_view())

    def api_get_book(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.book_view(1 if query.get("round") == "next" else 0))

    def api_get_versus(self, query: Mapping[str, str]) -> None:
        day = parse_iso_day(query.get("date"))
        address, peer = query.get("address") or "", query.get("peer")
        if not ADDRESS_RE.match(address) or (peer is not None and not ADDRESS_RE.match(peer)):
            raise BadRequest("地址应当是 0x 开头、后面 40 位十六进制字符")
        if day > self.app.engine.today() + dt.timedelta(days=1):
            raise BadRequest("这一天还没到")
        self.reply_json(self.app.versus.day(day, address, peer, brief=query.get("brief") == "1"))

    def api_get_flags(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.flags.summary())

    def api_post_flags(self, query: Mapping[str, str]) -> None:
        """addresses: 问这些地址是不是 API 用户; results + source: 存下页面自己查到的或用户导入的结果。"""
        body = self.read_json()
        if not isinstance(body, dict):
            raise BadRequest("请求体应当是一个对象")
        reply: Dict[str, Any] = {}
        if "results" in body:
            if body.get("source") not in ("browser", "import"):
                raise BadRequest("source 应当是 browser 或 import")
            reply["saved"] = self.app.flags.store(body.get("results"), body["source"])
        if "addresses" in body:
            reply.update(self.app.flags.lookup(clean_addresses(body.get("addresses"), MAX_FLAGS)))
        self.reply_json(reply)

    # 订单簿录制与策略分析(predict-book)
    def api_get_recorder(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.lab.status())

    def api_get_recorded(self, query: Mapping[str, str]) -> None:
        self.reply_json(self.app.lab.call("rounds", book_window(query, self.app.engine.today()), heavy=False))

    def api_get_replay(self, query: Mapping[str, str]) -> None:
        try:
            start = int(query.get("start") or "")
            at = int(query["at"]) if query.get("at") else None
        except ValueError as exc:
            raise BadRequest("start 应当是这一轮开始的 Unix 秒, at 是开盘后的第几秒") from exc
        if not 10 ** 8 <= start < 2 ** 40 or (at is not None and not -3600 <= at <= 86400):
            raise BadRequest("start 应当是这一轮开始的 Unix 秒, at 是开盘后的第几秒")
        options = [f"--round={start}"] + ([f"--at={at}"] if at is not None else [])
        self.reply_json(self.app.lab.call("show", options + book_option(query, "stale", "--max-stale", NUMBER_RE), heavy=False))

    def api_get_calibration(self, query: Mapping[str, str]) -> None:
        options = book_window(query, self.app.engine.today())
        options += book_option(query, "at", "--at", NUMBERS_RE)
        options += book_option(query, "buckets", "--buckets", re.compile(r"^\d{1,2}$"))
        options += book_option(query, "budgets", "--budgets", NUMBERS_RE)
        options += book_option(query, "stale", "--max-stale", NUMBER_RE)
        self.reply_json(self.app.lab.call("analyze", options))

    def api_get_backtest(self, query: Mapping[str, str]) -> None:
        options = book_window(query, self.app.engine.today()) + backtest_options(query)
        self.reply_json(self.app.lab.call("backtest", options))

    def api_get_snapshot(self, query: Mapping[str, str]) -> None:
        end = parse_iso_day(query.get("end") or self.app.engine.today().isoformat())
        try:
            count = int(query.get("days") or 1)
        except ValueError as exc:
            raise BadRequest("days 应当是天数") from exc
        if not 1 <= count <= 14:
            raise BadRequest("快照最多包含 14 天")
        days = [end - dt.timedelta(days=back) for back in range(count)]
        page = self.app.snapshot(days)
        name = f"predict-board-{end.isoformat()}.html"
        self.reply(200, page.encode("utf-8"), CONTENT_TYPES[".html"],
                   extra={"Content-Disposition": f'attachment; filename="{name}"'})


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    # Windows 上打开这个选项会让两个程序同时占住同一个端口, 请求不知道会落到哪一个
    allow_reuse_address = os.name != "nt"

    def __init__(self, address: Tuple[str, int], app: App, public_urls: Sequence[str] = (),
                 password: Optional[str] = None) -> None:
        public = [public_origin(url) for url in public_urls]   # 写错了就直接报错, 不要先把端口占上
        self.password_digest = password_digest(password)
        self.pause: Callable[[float], None] = time.sleep
        super().__init__(address, Handler)
        self.app = app
        host, port = self.server_address[0], self.server_address[1]
        self.allowed_hosts: Optional[Set[str]] = None
        if is_loopback(str(host)):
            self.allowed_hosts = {f"127.0.0.1:{port}", f"localhost:{port}", f"[::1]:{port}"}
        # 放在反向代理后面时: 浏览器带来的来源是对外的地址, 代理转发过来的 Host 也可能是它
        self.allowed_origins: Set[str] = set()
        for origin, hosts in public:
            self.allowed_origins.add(origin)
            if self.allowed_hosts is not None:
                self.allowed_hosts |= hosts


def is_loopback(host: str) -> bool:
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host.strip("[]")).is_loopback
    except ValueError:
        return False


def password_digest(password: Optional[str]) -> Optional[bytes]:
    """访问密码(环境变量 PREDICT_WEB_PASSWORD)。没设就是 None: 不要求登录。只留摘要, 不留原文。"""
    password = (password or "").strip()
    if not password:
        return None
    if len(password) < PASSWORD_MIN:
        raise ValueError(f"{PASSWORD_ENV} 太短了: 访问密码至少要 {PASSWORD_MIN} 位")
    return hashlib.sha256(password.encode("utf-8")).digest()


def public_origin(url: str) -> Tuple[str, Set[str]]:
    """--public-url: 看板放在反向代理后面时, 网页实际打开的地址, 例如 https://board.example.com。

    返回浏览器会带来的来源(Origin), 和反向代理可能转发过来的几种 Host 写法(带端口的、不带端口的)。
    """
    problem = ValueError(f"--public-url 应当像 https://board.example.com 这样, 只写到域名(和端口)为止"
                         f" —— 看板只能放在根路径下: {url!r}")
    try:
        parts = urllib.parse.urlsplit(url.strip())
        scheme, host, port = parts.scheme.lower(), (parts.hostname or "").lower(), parts.port
    except ValueError:
        raise problem from None
    if scheme not in ("http", "https") or parts.username is not None or parts.password is not None \
            or parts.path not in ("", "/") or parts.query or parts.fragment:
        raise problem
    if not host.isascii():   # 中文域名: 浏览器发过来的是转写后的 xn-- 形式
        try:
            host = host.encode("idna").decode("ascii")
        except UnicodeError:
            raise problem from None
    if ":" in host:
        try:
            host = f"[{ipaddress.IPv6Address(host).compressed}]"
        except ValueError:
            raise problem from None
    elif not HOSTNAME_RE.match(host):
        raise problem
    default = 443 if scheme == "https" else 80
    if port is None:
        port = default
    origin = f"{scheme}://{host}" + ("" if port == default else f":{port}")
    return origin, {host, f"{host}:{port}"}


# --------------------------------------------------------------------------- #
# 命令行
# --------------------------------------------------------------------------- #
def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="predict_web.py",
        description="Predict.fun BTC 5 分钟涨跌市场的网页看板: 排行榜复盘、地址画像、观察列表、轮次复盘、实时监控。",
        epilog="API Key 从环境变量 PREDICT_API_KEY 读取(也可写在当前目录的 .env 里), 只留在本机, 不会发给浏览器。"
               f"对外开放时, 设置环境变量 {PASSWORD_ENV} 可以给看板加一个访问密码。",
    )
    parser.add_argument("--host", default=DEFAULT_HOST,
                        help=f"监听地址, 默认 {DEFAULT_HOST}(只有本机能访问)。改成 0.0.0.0 后, 能连到这个端口的人都能打开")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT, help=f"端口, 默认 {DEFAULT_PORT}")
    parser.add_argument("--public-url", action="append", metavar="URL",
                        help="放在反向代理(域名、HTTPS)后面时, 网页实际打开的地址, 例如 https://board.example.com; 可以写多次, "
                             f"也可以写在环境变量 {PUBLIC_URL_ENV} 里(多个用逗号隔开)")
    parser.add_argument("--open", action="store_true", help="启动后自动用浏览器打开")
    parser.add_argument("--tz", default=os.environ.get("PREDICT_TZ", pp.DEFAULT_TZ),
                        help=f"按哪个时区划分每一天, 默认 {pp.DEFAULT_TZ}; 也可写 UTC、UTC+8")
    parser.add_argument("--series", default=pp.DEFAULT_SERIES, help=f"市场系列, 默认 {pp.DEFAULT_SERIES}")
    parser.add_argument("--cache-dir", default=pr.default_cache_dir(), metavar="DIR",
                        help="缓存目录, 与 predict_rank.py 共用, 默认是脚本所在目录下的 cache/")
    parser.add_argument("--watchlist", metavar="FILE",
                        default=os.path.join(os.path.dirname(os.path.abspath(__file__)), "watchlist.json"),
                        help="观察列表保存在哪个文件, 默认是脚本旁边的 watchlist.json")
    parser.add_argument("--offline", action="store_true", help="只用缓存, 不请求接口(没有实时监控)")
    parser.add_argument("--no-api-check", action="store_true",
                        help="不自动查\"是不是 API 用户\"(这个标记查的是 predict.fun 网站自己的接口); 仍然可以手动导入")
    parser.add_argument("--backfill", type=int, default=1, metavar="N",
                        help="自动补拉今天往前 N 天还没缓存的轮次, 默认 1(今天和昨天); 0 只拉今天, -1 不自动拉")
    parser.add_argument("--workers", type=int, default=pr.DEFAULT_WORKERS,
                        help=f"同时拉取几轮, 默认 {pr.DEFAULT_WORKERS}")
    parser.add_argument("--record", action="store_true",
                        help=f"顺带在后台录订单簿(给\"策略\"页面用; 需要 predict-book 程序), 也可以设环境变量 {RECORD_ENV}=1")
    parser.add_argument("--book-bin", metavar="FILE",
                        help=f"predict-book 程序在哪; 默认在脚本旁边、target/release/ 和 PATH 里找, 也可以写在环境变量 {BOOK_BIN_ENV} 里")
    parser.add_argument("--export", metavar="FILE", help="不启动服务, 把看板和数据导出成一个离线网页文件")
    parser.add_argument("--date", default="today", metavar="DAY",
                        help="配合 --export: 快照的最后一天, today(默认)、yesterday、YYYY-MM-DD 或 -N")
    parser.add_argument("--days", type=int, default=1, help="配合 --export: 快照包含几天, 默认 1")
    parser.add_argument("--detail-top", type=int, default=20, metavar="K",
                        help="配合 --export: 每天盈亏最多的前后各 K 个地址带逐轮明细, 默认 20")
    parser.add_argument("--no-watchlist", action="store_true", help="配合 --export: 快照里不带观察列表和备注")
    parser.add_argument("--api-key", help="API Key; 建议改用环境变量 PREDICT_API_KEY")
    parser.add_argument("--testnet", action="store_true", help="使用测试网(不需要 API Key)")
    parser.add_argument("--base-url", help="自定义接口地址")
    parser.add_argument("--maker-rebate-bps", type=int, metavar="BPS",
                        help="挂单返佣占吃单手续费的万分比; 默认从接口读取")
    parser.add_argument("--verbose", action="store_true", help="显示每一个网页请求")
    return parser


def make_app(args: argparse.Namespace, cache: pr.Cache, client: Any = None,
             clock: Callable[[], float] = time.time, log: Optional[Callable[[str], None]] = None) -> App:
    """按命令行参数把看板搭起来。client 可以传入现成的接口客户端(测试用)。"""
    tz = pp.resolve_tz(args.tz)
    series = args.series.strip()
    if not series or "," in series:
        raise ValueError("--series 只能指定一个系列")
    if args.workers < 1:
        raise ValueError("--workers 至少为 1")
    no_key: Optional[ValueError] = None
    if client is None and not args.offline:
        try:
            client = pr.build_client(args, args.workers)
        except ValueError as exc:
            no_key = exc   # 没有 API Key: 只看缓存
    try:
        interval, offset, rebate_bps = pr.series_settings(cache, series, clock(), (lambda: client) if client else None)
    except ValueError:
        if no_key is not None:   # 缓存还是空的, 又没有 Key: 该提示的是去配 Key
            raise no_key from None
        raise
    if args.maker_rebate_bps is not None:
        rebate_bps = args.maker_rebate_bps
    rebate_rate = Decimal(max(rebate_bps, 0)) / pp.BPS
    engine = Engine(cache, series, tz, interval, offset, clock)
    return App(engine, Watchlist(args.watchlist), client, rebate_rate, args.workers, args.backfill,
               log=log, verbose=args.verbose, api_check=not getattr(args, "no_api_check", False),
               lab=make_lab(args, series, tz, log))


def record_wanted(args: argparse.Namespace) -> bool:
    return bool(getattr(args, "record", False)) or os.environ.get(RECORD_ENV, "").strip().lower() in ("1", "true", "yes", "on")


def make_lab(args: argparse.Namespace, series: str, tz: dt.tzinfo, log: Optional[Callable[[str], None]] = None) -> BookLab:
    """订单簿录制和策略分析: 找到 predict-book 程序, 决定要不要由看板在后台录。"""
    binary = find_book_tool(getattr(args, "book_bin", None))
    wanted = record_wanted(args)
    api_key = getattr(args, "api_key", None) or os.environ.get("PREDICT_API_KEY")
    extra = (["--testnet"] if args.testnet else []) + ([f"--base-url={args.base_url}"] if args.base_url else [])
    # 离线模式、导出快照时不录; 主网没有 API Key 也录不了
    can_record = not args.offline and not getattr(args, "export", None) and bool(api_key or args.testnet or args.base_url)
    return BookLab(binary, getattr(args, "cache_dir", ""), series, pp.tz_label(tz), record=bool(wanted and can_record),
                   api_key=api_key, extra=extra, log=log)


def public_urls(args: argparse.Namespace) -> List[str]:
    """--public-url 和环境变量 PREDICT_PUBLIC_URL(容器里改启动命令不方便, 多个用逗号或空格隔开)合在一起。"""
    return list(args.public_url or ()) + (os.environ.get(PUBLIC_URL_ENV) or "").replace(",", " ").split()


def export_snapshot(args: argparse.Namespace, app: App, log: Callable[[str], None]) -> int:
    engine = app.engine
    if args.days < 1 or args.days > 14:
        raise ValueError("--days 应当在 1 到 14 之间")
    last = pr.parse_day(args.date, engine.today())
    days = [last - dt.timedelta(days=back) for back in range(args.days - 1, -1, -1)]
    if app.syncer is not None:   # 先把这几天还没缓存的轮次补齐
        for day in days:
            todo = app.syncer.pending(day, patient=False)
            if todo:
                log(f"{day.isoformat()}: 需要拉取 {len(todo)} 轮…")
                pr.sync_rounds(engine.cache, app.client, engine.series, todo, engine.interval,
                               app.syncer.rebate_rate, engine.clock(), app.workers, log)
    page = app.snapshot(days, max(args.detail_top, 0), not args.no_watchlist)
    with open(args.export, "w", encoding="utf-8") as handle:
        handle.write(page)
    log(f"快照已写入 {args.export}({len(page.encode('utf-8')) / 1024 / 1024:.1f} MB), 用浏览器直接打开即可")
    return 0


def run(args: argparse.Namespace) -> int:
    def log(message: str) -> None:
        print(message, file=sys.stderr, flush=True)

    cache = pr.Cache(os.path.join(args.cache_dir, "predict_rank.sqlite3"))
    try:
        app = make_app(args, cache, log=log)
        if args.export:
            return export_snapshot(args, app, log)
        try:
            server = Server((args.host, args.port), app, public_urls(args), os.environ.get(PASSWORD_ENV))
        except OSError as exc:
            if exc.errno == errno.EADDRINUSE:
                raise ValueError(f"端口 {args.port} 已经被占用(是不是已经开着一个看板?), 可以换一个: --port {args.port + 1}") from exc
            raise
        host, port = server.server_address[0], server.server_address[1]
        shown = "127.0.0.1" if host in ("0.0.0.0", "::") else host
        url = f"http://{shown}:{port}/"
        log(f"看板已启动: {url}   (按 Ctrl+C 退出)")
        log(f"系列 {app.engine.series} · 按 {pp.tz_label(app.engine.tz)} 划分每一天 · 缓存 {cache.path}")
        if app.client is None:
            log("[注意] 没有 API Key 或处于离线模式: 只能看已经缓存的日期, 没有实时监控")
        elif args.backfill >= 0:
            log("后台会自动补拉" + ("今天" if args.backfill == 0 else f"今天和之前 {args.backfill} 天") + "还没缓存的轮次")
        if app.lab.record:
            log(f"后台在录订单簿(predict-book record), 存到 {os.path.join(args.cache_dir, 'predict_book.sqlite3')}; \"策略\"页面里看")
        elif record_wanted(args):
            log("[注意] 要求了录订单簿, 但没法录: " + (BOOK_NO_TOOL if app.lab.binary is None else "没有 API Key 或处于离线模式"))
        if server.allowed_origins:
            log("对外的地址(经反向代理): " + "、".join(f"{origin}/" for origin in sorted(server.allowed_origins)))
        if server.password_digest is not None:
            log(f"已设置访问密码({PASSWORD_ENV}): 打开页面时浏览器会问, 用户名随便填。密码是明文传的, 只应该在 HTTPS 后面用")
        elif server.allowed_hosts is None or server.allowed_origins:
            log("[注意] 看板对外开放了, 但没有设访问密码: 能连上的人都能打开它、修改观察列表、触发数据拉取。"
                f"请设置环境变量 {PASSWORD_ENV}, 或者在前面加一层访问控制(反向代理的密码、IP 白名单、VPN)")
        app.start()
        if args.open:
            import webbrowser
            webbrowser.open(url)
        try:
            server.serve_forever(poll_interval=0.5)
        except KeyboardInterrupt:
            log("正在退出…")
        finally:
            app.stop()
            server.server_close()
    finally:
        cache.close()
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(errors="replace")  # type: ignore[union-attr]
        except (AttributeError, ValueError):
            pass
    pp.load_dotenv()
    args = build_parser().parse_args(argv)
    try:
        return run(args)
    except ValueError as exc:
        print(f"错误: {exc}", file=sys.stderr)
        return 2
    except pp.ApiError as exc:
        print(f"接口错误: {exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"错误: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
