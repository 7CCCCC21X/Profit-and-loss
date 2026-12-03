#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Predict.fun BTC 5 分钟涨跌市场 —— 每日盈利地址排行榜。

把某一天每一轮 5 分钟市场的**全部成交**拉下来, 算出每个地址在每一轮的真实盈亏
(手续费、挂单返佣、平局都算在内), 再按天汇总排名。

已经结算的轮次不会再变, 算完就存进本地缓存(SQLite), 以后再看当天或昨天的排名
都直接读缓存, 只需要补拉新结束的轮次。

用法示例:
    export PREDICT_API_KEY=你的APIKey
    python3 predict_rank.py                       # 今天(北京时间)到目前为止的盈利榜
    python3 predict_rank.py --date yesterday      # 昨天
    python3 predict_rank.py --date 2026-12-01 --top 50 --losers
    python3 predict_rank.py --days 7              # 最近 7 天合计

仅依赖 Python 标准库, 需要 Python 3.9 及以上, 并与 predict_pnl.py 放在同一目录。
详细说明见 README.md。
"""

from __future__ import annotations

import sys

if sys.version_info < (3, 9):
    sys.exit("需要 Python 3.9 或更高版本")

import argparse
import concurrent.futures
import csv
import dataclasses
import datetime as dt
import json
import os
import sqlite3
import threading
import time
import zlib
from decimal import ROUND_HALF_EVEN, Decimal
from typing import Any, Callable, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple

import predict_pnl as pp

DEFAULT_TOP = 20
DEFAULT_WORKERS = 8
CACHE_VERSION = 3          # 计算方法或存储格式变了就加 1, 旧缓存会自动重算
SETTLE_MARGIN = 120        # 一轮结束后至少过这么多秒才去拉, 等结算和接口入库
MISSING_AFTER = 3600       # 结束这么久之后还查不到的轮次, 认定为不存在并记入缓存
SERIES_INFO_TTL = 86400    # 系列信息(轮长、返佣比例)缓存多久
NAME_TTL = 7 * 86400       # 昵称缓存多久
MICRO = Decimal(1000000)   # 缓存里的金额以百万分之一 USDT 的整数保存

SETTLED = "settled"        # 已结算, 结果已定, 可以缓存
OPEN = "open"              # 已结束但还没结算, 下次再拉
MISSING = "missing"        # 这个时间点没有这一轮

# 买入金额按入场时间分成几段: 开盘前 + 把一轮均分成 5 段(5 分钟市场就是每分钟一段)
PHASES = 6
# 每一轮的价格走势分成几格: 开盘前 + 把一轮均分成 10 格(5 分钟市场就是每 30 秒一格)
PATH_BUCKETS = 11

# 缓存里每个地址在一轮中的数据, 顺序即存储顺序。金额、份额都是百万分之一的整数。
# a / b 是这一轮的两个方向(按 indexSet 从小到大, 涨跌市场里 a = Up, b = Down)。
FIELDS = (
    "pnl", "maker_volume", "fees", "rebates", "fills",
    "buy_a", "buy_shares_a", "sell_a", "sell_shares_a",       # 方向 a: 买入金额/份额, 卖出金额/份额
    "buy_b", "buy_shares_b", "sell_b", "sell_shares_b",       # 方向 b
    "t_first", "t_last",                                      # 首笔、末笔成交距开盘的秒数(开盘前为负)
    "buy_pre", "buy_p1", "buy_p2", "buy_p3", "buy_p4", "buy_p5",   # 各时间段的买入金额
)
F = {name: index for index, name in enumerate(FIELDS)}

# 一个地址在若干轮里的合计(排行榜的一行)。前 7 个是按轮次数出来的, 后面的直接把 FIELDS 里
# 同名的两段(挂单成交额 ~ 各方向买卖, 各时间段买入金额)逐项相加。
_SUM_HEAD = (
    "pnl", "rounds", "wins", "losses",
    "gain",                      # 盈利轮次的盈利合计(亏损合计 = gain - pnl), 用来算盈亏比
    "dir_rounds", "dir_wins",    # 有净方向且分出涨跌的轮数, 其中净方向押对的轮数
)
_BODY = (F["maker_volume"], F["sell_shares_b"] + 1)    # FIELDS 里要逐项相加的第一段
_TAIL = (F["buy_pre"], F["buy_p5"] + 1)                # 第二段
SUM_FIELDS = _SUM_HEAD + FIELDS[_BODY[0]:_BODY[1]] + FIELDS[_TAIL[0]:_TAIL[1]]
S = {name: index for index, name in enumerate(SUM_FIELDS)}
_SUM_BODY = (len(_SUM_HEAD), len(_SUM_HEAD) + _BODY[1] - _BODY[0])
_SUM_TAIL = (_SUM_BODY[1], len(SUM_FIELDS))


def micro(value: Decimal) -> int:
    return int((value * MICRO).to_integral_value(rounding=ROUND_HALF_EVEN))


def record_buy(values: Sequence[int]) -> int:
    """一条 FIELDS 记录里的买入额。"""
    return values[F["buy_a"]] + values[F["buy_b"]]


def record_sell(values: Sequence[int]) -> int:
    return values[F["sell_a"]] + values[F["sell_b"]]


def record_volume(values: Sequence[int]) -> int:
    """成交额 = 买入额 + 卖出额。"""
    return record_buy(values) + record_sell(values)


def from_micro(value: int) -> Decimal:
    return Decimal(value) / MICRO


_BSA, _SSA, _BSB, _SSB = F["buy_shares_a"], F["sell_shares_a"], F["buy_shares_b"], F["sell_shares_b"]


def exposure(values: Sequence[int]) -> int:
    """一条 FIELDS 记录的净方向: 正数 = 净买入方向 a(Up), 负数 = 方向 b(Down), 0 = 两边一样多。

    拆分得到的份额不在成交里, 所以拆分后卖出 Up 的做市地址这里是负数 —— 实际上也确实相当于看跌。
    """
    return (values[_BSA] - values[_SSA]) - (values[_BSB] - values[_SSB])


def add_record(total: List[int], values: Sequence[int], win: Optional[int] = None) -> None:
    """把一个地址一轮的 FIELDS 记录累加进它的 SUM_FIELDS 合计。win 是这一轮的结果(0 = a 胜, 1 = b 胜)。

    total 可以比 SUM_FIELDS 长, 多出来的位置留给调用方自己用。一天有二三十万条记录, 所以写得比较紧凑。
    """
    pnl = values[0]
    total[0] += pnl
    total[1] += 1
    if pnl > 0:
        total[2] += 1
        total[4] += pnl
    elif pnl < 0:
        total[3] += 1
    if win == 0 or win == 1:
        lean = (values[_BSA] - values[_SSA]) - (values[_BSB] - values[_SSB])
        if lean:
            total[5] += 1
            if (lean > 0) == (win == 0):
                total[6] += 1
    begin, end = _SUM_BODY
    total[begin:end] = map(int.__add__, total[begin:end], values[_BODY[0]:_BODY[1]])
    begin, end = _SUM_TAIL
    total[begin:end] = map(int.__add__, total[begin:end], values[_TAIL[0]:_TAIL[1]])


def merge_totals(total: List[int], other: Sequence[int]) -> None:
    """把另一份 SUM_FIELDS 合计(比如另一天的)加进来。"""
    width = len(SUM_FIELDS)
    total[:width] = map(int.__add__, total[:width], other[:width])


def total_buy(total: Sequence[int]) -> int:
    return total[S["buy_a"]] + total[S["buy_b"]]


def total_sell(total: Sequence[int]) -> int:
    return total[S["sell_a"]] + total[S["sell_b"]]


# --------------------------------------------------------------------------- #
# 一轮的盈亏: 把全部成交拆到每个地址头上
# --------------------------------------------------------------------------- #
@dataclasses.dataclass
class RoundResult:
    series: str
    start: int                                   # 这一轮开始的 Unix 秒
    state: str
    market_id: Optional[int] = None
    result: str = ""                             # Up / Down / 平局
    events: int = 0                              # 成交事件数
    stats: Dict[str, List[int]] = dataclasses.field(default_factory=dict)  # 地址 -> FIELDS 对应的数值
    # 这一轮本身的信息: outcomes(两个方向的名字)、win(0 = a 胜, 1 = b 胜, 2 = 平局)、
    # startPrice / endPrice(标的开盘、收盘价)、volume / fees(全场成交额、手续费)、
    # buy / shares(两个方向各买入的金额、份额)、path / flow(各时间格里方向 a 的成交均价、成交额)、
    # best / worst(盈亏最多的地址)
    meta: Dict[str, Any] = dataclasses.field(default_factory=dict)

    @property
    def slug(self) -> str:
        return f"{self.series}-{self.start}"


_EPOCH = dt.datetime(1970, 1, 1)


def event_seconds(value: Any) -> float:
    """成交时间串(2026-12-03T02:14:52.000Z) -> Unix 秒。每笔成交都要算, 所以先走快的写法。"""
    text = str(value)
    try:
        if text.endswith("Z"):
            return (dt.datetime.fromisoformat(text[:-1]) - _EPOCH).total_seconds()
    except ValueError:
        pass
    return pp.parse_time(text).timestamp()


class Activity:
    """一个地址在一轮里怎么交易的: 分方向的买卖金额和份额、首末成交时间、买入金额的时间分布。"""

    __slots__ = ("usd", "shares", "first", "last", "phases")

    def __init__(self) -> None:
        self.usd: Dict[Tuple[int, bool], Decimal] = {}      # (方向 indexSet, 是否买入) -> USDT
        self.shares: Dict[Tuple[int, bool], Decimal] = {}   # (方向 indexSet, 是否买入) -> 份额
        self.first: Optional[float] = None                  # 首笔、末笔成交距开盘的秒数
        self.last: Optional[float] = None
        self.phases: List[Decimal] = [pp.ZERO] * PHASES

    def add(self, index: int, buying: bool, usd: Decimal, shares: Decimal, offset: float, interval: int) -> None:
        key = (index, buying)
        self.usd[key] = self.usd.get(key, pp.ZERO) + usd
        self.shares[key] = self.shares.get(key, pp.ZERO) + shares
        if self.first is None or offset < self.first:
            self.first = offset
        if self.last is None or offset > self.last:
            self.last = offset
        if buying:
            self.phases[phase_of(offset, interval)] += usd


def phase_of(offset: float, interval: int, phases: int = PHASES) -> int:
    """成交距开盘 offset 秒, 落在第几个时间段: 0 = 开盘前, 1..5 = 一轮的五等分(收盘后入账的算最后一段)。"""
    if offset < 0:
        return 0
    return min(phases - 1, 1 + int(offset * (phases - 1) // max(interval, 1)))


def event_key(event: Mapping[str, Any]) -> Tuple[Any, ...]:
    """认出同一条成交事件用的键(翻页、重复拉取时同一条事件可能出现两次)。"""
    return (
        event.get("transactionHash"),
        event.get("settlementId"),
        (event.get("taker") or {}).get("hash"),
        event.get("executedAt"),
        event.get("amountFilled"),
    )


class RoundBook:
    """一轮的账: 把成交事件逐条记到每个签名地址头上。

    可以一次喂完(统计已结束的轮次), 也可以边拉边喂(实时监控正在进行的轮次)。
    记账逻辑与 predict_pnl.py 完全相同, 只是这里对事件里的每一个地址都记。
    """

    def __init__(self, start: int, rebate_rate: Decimal, interval: int = 300) -> None:
        self.start = start
        self.rebate_rate = rebate_rate
        self.interval = interval
        self.market: Optional[Dict[str, Any]] = None        # 第一条事件带的市场快照
        self.books: Dict[str, pp.RoundPnl] = {}             # 小写地址 -> 账本
        self.activity: Dict[str, Activity] = {}
        self.maker_volume: Dict[str, Decimal] = {}
        self.spelling: Dict[str, str] = {}                  # 小写地址 -> 原始写法
        self.seen: set = set()
        # 价格走势: 每一格里成交了多少份、折合方向 a 的价格 × 份额、吃单一侧的成交额
        self.path_shares: List[Decimal] = [pp.ZERO] * PATH_BUCKETS
        self.path_value: List[Decimal] = [pp.ZERO] * PATH_BUCKETS
        self.path_volume: List[Decimal] = [pp.ZERO] * PATH_BUCKETS
        self._side_a: Optional[int] = None
        self._when = dt.datetime.fromtimestamp(0, dt.timezone.utc)  # RoundPnl 要的时间参数, 这里用不到

    @property
    def count(self) -> int:
        return len(self.seen)

    def sides(self) -> Tuple[int, int]:
        """两个方向的 indexSet, 从小到大(涨跌市场里是 Up、Down)。"""
        outcomes = sorted(int(o["indexSet"]) for o in (self.market or {}).get("outcomes") or []
                          if o.get("indexSet") is not None)
        if len(outcomes) != 2:
            raise ValueError(f"{(self.market or {}).get('categorySlug') or '这一轮'} 不是两个方向的市场, 排行榜不支持")
        return outcomes[0], outcomes[1]

    def add(self, event: Mapping[str, Any]) -> bool:
        """记一条成交事件; 重复的事件返回 False。"""
        taker = event.get("taker") or {}
        key = event_key(event)
        if key in self.seen:
            return False
        self.seen.add(key)
        if self.market is None:
            self.market = pp.slim_market(event.get("market") or {})
        elif (event.get("market") or {}).get("id") != self.market["id"]:
            # 涨跌系列每一轮只有一个市场; 万一不是, 宁可报错也不要把两个市场的份额混在一起算
            raise ValueError(f"{self.market.get('categorySlug') or '这一轮'} 里有不止一个市场, 排行榜不支持这种系列")
        makers = list(event.get("makers") or [])
        fee_rate_bps = (event.get("market") or {}).get("feeRateBps")
        rebates = pp.maker_rebates(taker, makers, fee_rate_bps, self.rebate_rate) if self.rebate_rate > 0 else []
        offset = event_seconds(event.get("executedAt")) - self.start

        notional = pp.taker_notional(taker, makers)
        self._leg("taker", taker, offset, notional)
        self._trace(taker, offset, notional)
        for position, maker in enumerate(makers):
            current = self._leg("maker", maker, offset, None)
            if current is None:
                continue
            signer = str(maker["signer"]).lower()
            notional = pp.from_wei(maker.get("amount")) * pp.from_wei(maker.get("price"))
            self.maker_volume[signer] = self.maker_volume.get(signer, pp.ZERO) + notional
            if rebates:
                amount, taker_price = rebates[position]
                if amount:
                    current.apply_rebate(pp.fee_token(taker), int(taker["outcome"]["indexSet"]), amount, taker_price)
        return True

    def _leg(self, role: str, leg: Mapping[str, Any], offset: float, notional: Optional[Decimal]) -> Optional[pp.RoundPnl]:
        signer = str(leg.get("signer") or "")
        if not signer:
            return None
        key = signer.lower()
        current = self.books.get(key)
        if current is None:
            current = self.books[key] = pp.RoundPnl(self.market)  # type: ignore[arg-type]
            self.activity[key] = Activity()
            self.spelling[key] = signer
        current.apply_fill(role, leg, self._when, notional)
        shares = pp.from_wei(leg.get("amount"))
        if notional is None:
            notional = shares * pp.from_wei(leg.get("price"))
        buying = str(leg.get("quoteType") or "").lower() == "bid"
        self.activity[key].add(int(leg["outcome"]["indexSet"]), buying, notional, shares, offset, self.interval)
        return current

    def _trace(self, taker: Mapping[str, Any], offset: float, notional: Decimal) -> None:
        """把这笔成交记进价格走势。买卖方向 b 的成交价是 p, 就相当于方向 a 的价格是 1 - p。"""
        shares = pp.from_wei(taker.get("amount"))
        index = (taker.get("outcome") or {}).get("indexSet")
        if shares <= 0 or index is None:
            return
        if self._side_a is None:
            try:
                self._side_a = self.sides()[0]
            except ValueError:
                return
        price = notional / shares
        bucket = phase_of(offset, self.interval, PATH_BUCKETS)
        self.path_shares[bucket] += shares
        self.path_value[bucket] += (price if int(index) == self._side_a else 1 - price) * shares
        self.path_volume[bucket] += notional

    def price_path(self) -> List[Optional[float]]:
        """每一格里方向 a(Up) 的成交均价; 没有成交的格子是 None。"""
        return [round(float(value / shares), 4) if shares > 0 else None
                for value, shares in zip(self.path_value, self.path_shares)]

    def record(self, address: str, sides: Tuple[int, int]) -> List[int]:
        """某个地址(小写)在这一轮的数据, 顺序见 FIELDS; sides 是 self.sides() 的结果。"""
        book = self.books[address]
        act = self.activity[address]
        values = [
            micro(book.pnl or pp.ZERO),
            micro(self.maker_volume.get(address, pp.ZERO)),
            micro(book.fees),
            micro(book.rebates),
            book.fills,
        ]
        for index in sides:
            for buying in (True, False):
                values.append(micro(act.usd.get((index, buying), pp.ZERO)))
                values.append(micro(act.shares.get((index, buying), pp.ZERO)))
        values.append(int(round(act.first or 0)))
        values.append(int(round(act.last or 0)))
        values.extend(micro(amount) for amount in act.phases)
        return values


def settle_events(
    events: Iterable[Mapping[str, Any]],
    rebate_rate: Decimal,
) -> Tuple[Optional[Dict[str, Any]], Dict[str, pp.RoundPnl], Dict[str, Decimal], Dict[str, str], int]:
    """把一轮的成交事件逐条记到每个签名地址的账上。

    返回 (市场快照, 地址 -> 账本, 地址 -> 挂单成交额, 小写地址 -> 原始写法, 事件数)。
    成交按时间倒序返回, 所以第一条事件带的市场快照最新, 只用它来判断是否已结算。
    """
    book = RoundBook(0, rebate_rate)
    for event in events:
        book.add(event)
    return book.market, book.books, book.maker_volume, book.spelling, book.count


class Cancelled(Exception):
    """拉取被中止(用户中断或其他轮次出了无法继续的错误)。"""


def _price(value: Any) -> Optional[float]:
    try:
        return float(value) if value is not None else None
    except (TypeError, ValueError):
        return None


def fetch_round(
    client: Any,
    series: str,
    start: int,
    rebate_rate: Decimal,
    stop: Optional[threading.Event] = None,
    interval: int = 300,
) -> RoundResult:
    """拉取一轮的全部成交并算出每个地址的盈亏。

    只统计成交: 拆分/合并不影响已结算轮次的盈亏(1 USDT 换成的一对 Up+Down 结算时
    正好兑回 1 USDT), 所以不需要逐个地址去查。
    """
    slug = f"{series}-{start}"
    book = RoundBook(start, rebate_rate, interval)
    for event in client.paginate("/orders/matches", {"categoryId": slug}):
        if stop is not None and stop.is_set():
            raise Cancelled(slug)
        book.add(event)

    market = book.market
    if market is None:  # 没有任何成交: 可能是这一轮不存在, 也可能只是没人交易
        try:
            category = client.get(f"/categories/{slug}").get("data") or {}
        except pp.ApiError as exc:
            if exc.status == 404:
                return RoundResult(series, start, MISSING)
            raise
        markets = category.get("markets") or []
        if not markets:
            return RoundResult(series, start, MISSING)
        market = book.market = pp.slim_market(markets[0])

    market_id = int(market["id"]) if market.get("id") is not None else None
    payouts = pp.outcome_payouts(market)
    if payouts is None:
        return RoundResult(series, start, OPEN, market_id, events=book.count)

    sides = side_a, side_b = book.sides()
    names = {int(o["indexSet"]): str(o.get("name") or "") for o in market.get("outcomes") or []
             if o.get("indexSet") is not None}
    stats = {book.spelling[address]: book.record(address, sides) for address in book.books}
    won_a, won_b = payouts.get(side_a, pp.ZERO) > 0, payouts.get(side_b, pp.ZERO) > 0
    meta: Dict[str, Any] = {
        "outcomes": [names.get(side_a, ""), names.get(side_b, "")],
        "win": 2 if won_a == won_b else (0 if won_a else 1),
        "startPrice": _price(market.get("startPrice")),
        "endPrice": _price(market.get("endPrice")),
        "volume": sum(record_volume(values) - values[F["maker_volume"]] for values in stats.values()),
        "fees": sum(values[F["fees"]] for values in stats.values()),
        # 全场在两个方向上各买了多少钱、多少份: 能看出资金往哪边押, 以及这一轮的平均成交价
        "buy": [sum(values[F["buy_a"]] for values in stats.values()),
                sum(values[F["buy_b"]] for values in stats.values())],
        "shares": [sum(values[F["buy_shares_a"]] for values in stats.values()),
                   sum(values[F["buy_shares_b"]] for values in stats.values())],
        # 价格走势: 开盘前 + 十等分, 每格里方向 a 的成交均价和成交额
        "path": book.price_path(),
        "flow": [micro(amount) for amount in book.path_volume],
    }
    if stats:
        best = max(stats.items(), key=lambda item: (item[1][0], item[0]))
        worst = min(stats.items(), key=lambda item: (item[1][0], item[0]))
        meta["best"] = [best[0], best[1][0]]
        meta["worst"] = [worst[0], worst[1][0]]
    result = pp.RoundPnl(market).result
    return RoundResult(series, start, SETTLED, market_id, result, book.count, stats, meta)


# --------------------------------------------------------------------------- #
# 对手方: 一个地址的每一笔成交是和谁做的
# --------------------------------------------------------------------------- #
PAIR_VERSION = 1           # 对手方数据的算法或格式变了就加 1, 存下来的旧数据会重新拉
# 一个地址在一轮里和某个对手的往来, 顺序即存储顺序。金额、份额都是百万分之一的整数。
PAIR_FIELDS = (
    "fills",        # 成交笔数: 吃单的一笔如果吃到几笔挂单, 每笔挂单各算一笔
    "taker_usd",    # 我吃单、对方挂单成交的金额
    "maker_usd",    # 我挂单、对方吃单成交的金额
    "buy_usd",      # 其中我买入的金额(其余是我卖出的)
    "shares",       # 成交份额
    "edge",         # 我对这个对手的输赢: 按结算价算, 不含手续费和返佣; 对方对我的输赢正好相反
    "t_first",      # 首笔、末笔成交距开盘的秒数
    "t_last",
)
P = {name: index for index, name in enumerate(PAIR_FIELDS)}
# 核对"这个地址的成交拉全了没有"时比的字段: 笔数和各方向的买卖金额、份额(不比盈亏和返佣, 它们取决于返佣比例)
_TRADE_FIELDS = tuple(range(F["fills"], F["sell_shares_b"] + 1))


class PairBook:
    """一个地址在一轮里的对手方账。

    每一笔成交都正好有两方: 吃单的一方, 和被它吃到的某一笔挂单。所以这个地址当吃单方时, 对手是
    事件里的每一笔挂单(各按各的数量和价格); 当挂单方时, 对手是吃单方 —— 同一条事件里别的挂单
    和它没有关系。自己吃到自己的挂单(自成交)时, 对手就是它自己。

    两方之间是零和的: 不管是一买一卖, 还是两边各买一个方向(互补撮合)、各卖一个方向, 一方按
    结算价算出来赚的, 正好是另一方亏的。把一个地址对所有对手的输赢加起来, 再扣掉它付的手续费、
    加上它拿的返佣, 就是它这一轮的盈亏。
    """

    def __init__(self, address: str, start: int) -> None:
        self.me = address.lower()
        self.start = start
        self.seen: set = set()
        self.spelling: Dict[str, str] = {}
        self.cells: Dict[str, Dict[Tuple[int, bool], List[Decimal]]] = {}   # 对手 -> (方向, 是否买入) -> [份额, 金额]
        self.notes: Dict[str, List[Any]] = {}                               # 对手 -> [笔数, 吃单金额, 挂单金额, 首笔, 末笔]

    def add(self, event: Mapping[str, Any]) -> bool:
        """记一条成交事件(这个地址没参与的事件不会记下任何东西); 重复的事件返回 False。"""
        key = event_key(event)
        if key in self.seen:
            return False
        self.seen.add(key)
        taker = event.get("taker") or {}
        makers = list(event.get("makers") or [])
        offset = event_seconds(event.get("executedAt")) - self.start
        taker_signer = str(taker.get("signer") or "")
        if taker_signer.lower() == self.me:
            for maker in makers:
                shares = pp.from_wei(maker.get("amount"))
                self._slice(str(maker.get("signer") or ""), True, taker, shares,
                            pp.taker_fill_price(taker, maker) * shares, offset)
        for maker in makers:
            if str(maker.get("signer") or "").lower() == self.me:
                shares = pp.from_wei(maker.get("amount"))
                self._slice(taker_signer, False, maker, shares, shares * pp.from_wei(maker.get("price")), offset)
        return True

    def _slice(self, other: str, as_taker: bool, leg: Mapping[str, Any], shares: Decimal, usd: Decimal,
               offset: float) -> None:
        """记一笔: leg 是这个地址自己的那一腿, other 是对手的地址。"""
        index = (leg.get("outcome") or {}).get("indexSet")
        if not other or index is None or shares <= 0:
            return
        key = other.lower()
        self.spelling.setdefault(key, other)
        buying = str(leg.get("quoteType") or "").lower() == "bid"
        cell = self.cells.setdefault(key, {}).setdefault((int(index), buying), [pp.ZERO, pp.ZERO])
        cell[0] += shares
        cell[1] += usd
        note = self.notes.setdefault(key, [0, pp.ZERO, pp.ZERO, offset, offset])
        note[0] += 1
        note[1 if as_taker else 2] += usd
        note[3] = min(note[3], offset)
        note[4] = max(note[4], offset)

    def rows(self, payouts: Optional[Mapping[int, Decimal]]) -> Dict[str, List[int]]:
        """对手地址(原始写法) -> PAIR_FIELDS 对应的数值。payouts 是结算后每份各方向兑多少; 还没结算时传 None, 输赢记 0。"""
        out: Dict[str, List[int]] = {}
        for key, cells in self.cells.items():
            fills, taker_usd, maker_usd, first, last = self.notes[key]
            buy = shares = edge = pp.ZERO
            for (index, buying), (quantity, usd) in cells.items():
                shares += quantity
                if buying:
                    buy += usd
                if payouts is not None:
                    worth = quantity * payouts.get(index, pp.ZERO)
                    edge += worth - usd if buying else usd - worth
            out[self.spelling[key]] = [fills, micro(taker_usd), micro(maker_usd), micro(buy), micro(shares),
                                       micro(edge), int(round(first)), int(round(last))]
        return out


@dataclasses.dataclass
class PairResult:
    start: int
    address: str
    pairs: Dict[str, List[int]]            # 对手地址 -> PAIR_FIELDS 对应的数值
    events: int = 0                        # 这个地址参与的成交事件数
    record: Optional[List[int]] = None     # 用这些成交重算出来的这个地址的 FIELDS 记录(没有成交时是 None)
    settled: bool = False                  # 市场是否已经结算(没结算时 pairs 里的输赢都是 0)


def fetch_pairs(
    client: Any,
    series: str,
    start: int,
    address: str,
    interval: int = 300,
    stop: Optional[threading.Event] = None,
) -> PairResult:
    """拉取某个地址在一轮里参与的全部成交, 算出它和每个对手的往来。

    只拉这个地址自己的成交(接口按 signerAddress 过滤, 它当吃单方或挂单方的都算), 所以比拉整轮快得多。
    """
    slug = f"{series}-{start}"
    pairs = PairBook(address, start)
    book = RoundBook(start, pp.ZERO, interval)
    for event in client.paginate("/orders/matches", {"categoryId": slug, "signerAddress": address}):
        if stop is not None and stop.is_set():
            raise Cancelled(slug)
        if book.add(event):
            pairs.add(event)
    payouts = pp.outcome_payouts(book.market) if book.market else None
    record: Optional[List[int]] = None
    if pairs.me in book.books:
        try:
            record = book.record(pairs.me, book.sides())
        except ValueError:
            record = None
    return PairResult(start, address, pairs.rows(payouts), book.count, record, payouts is not None)


def same_trades(record: Optional[Sequence[int]], cached: Optional[Sequence[int]]) -> bool:
    """两条 FIELDS 记录的成交是否一致(笔数、各方向买卖的金额和份额)。

    用来核对按地址拉回来的成交和当初拉整轮时算的是不是同一批: 一致就说明这个地址的成交拉全了。
    """
    if record is None or cached is None:
        return False
    return all(record[index] == cached[index] for index in _TRADE_FIELDS)


# --------------------------------------------------------------------------- #
# 本地缓存
# --------------------------------------------------------------------------- #
class Cache:
    """SQLite 缓存: 每一轮的结果存一行, 地址明细压缩后放在 data 里。

    所有方法都加了锁, 网页服务的多个线程可以共用同一个实例。
    """

    def __init__(self, path: str) -> None:
        self.path = path
        if path != ":memory:":
            os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        self.lock = threading.RLock()
        self.db = sqlite3.connect(path, check_same_thread=False)
        columns = {row[1] for row in self.db.execute("PRAGMA table_info(rounds)")}
        if columns and "meta" not in columns:
            self.db.execute("DROP TABLE rounds")     # 早期版本的表, 里面的数据新代码都用不了
        self.db.executescript(
            """
            CREATE TABLE IF NOT EXISTS rounds (
                series TEXT NOT NULL,
                start INTEGER NOT NULL,
                version INTEGER NOT NULL,
                state TEXT NOT NULL,
                market_id INTEGER,
                result TEXT NOT NULL,
                events INTEGER NOT NULL,
                accounts INTEGER NOT NULL,
                fetched_at INTEGER NOT NULL,
                data BLOB NOT NULL,
                meta TEXT NOT NULL DEFAULT '{}',
                PRIMARY KEY (series, start)
            );
            CREATE TABLE IF NOT EXISTS series_info (
                series TEXT PRIMARY KEY,
                interval INTEGER NOT NULL,
                offset INTEGER NOT NULL,
                rebate_bps INTEGER NOT NULL,
                fetched_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS names (
                address TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS days (
                series TEXT NOT NULL,
                first INTEGER NOT NULL,
                last INTEGER NOT NULL,
                signature TEXT NOT NULL,
                payload BLOB NOT NULL,
                PRIMARY KEY (series, first, last)
            );
            CREATE TABLE IF NOT EXISTS pairs (
                series TEXT NOT NULL,
                address TEXT NOT NULL,
                start INTEGER NOT NULL,
                version INTEGER NOT NULL,
                ok INTEGER NOT NULL,
                events INTEGER NOT NULL,
                fetched_at INTEGER NOT NULL,
                data BLOB NOT NULL,
                PRIMARY KEY (series, address, start)
            );
            CREATE TABLE IF NOT EXISTS api_users (
                address TEXT PRIMARY KEY,
                flag INTEGER NOT NULL,
                source TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );
            """
        )
        # 旧版本算出来的轮次缺少现在要用的字段, 读不了, 留着只占地方; 用到时会重新拉取
        self.db.execute("DELETE FROM rounds WHERE version <> ?", (CACHE_VERSION,))
        self.db.commit()

    def close(self) -> None:
        with self.lock:
            self.db.close()

    # -- 轮次 --------------------------------------------------------------- #
    def save_round(self, result: RoundResult, now: float) -> None:
        blob = zlib.compress(json.dumps(result.stats, separators=(",", ":")).encode("utf-8"), 6)
        meta = json.dumps(result.meta, separators=(",", ":"), ensure_ascii=False)
        with self.lock:
            self.db.execute(
                "INSERT OR REPLACE INTO rounds (series, start, version, state, market_id, result, events, accounts,"
                " fetched_at, data, meta) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (result.series, result.start, CACHE_VERSION, result.state, result.market_id, result.result,
                 result.events, len(result.stats), int(now), blob, meta),
            )
            self.db.commit()

    def raw_rounds(self, series: str, starts: Sequence[int], with_data: bool = True) -> List[Tuple[Any, ...]]:
        """这些开始时间里已缓存的轮次(版本不符的当作没有), 按时间先后。

        每行是 (start, state, market_id, result, events, accounts, meta 文本, 压缩的地址明细或 None)。
        """
        if not starts:
            return []
        wanted = set(starts)
        column = "data" if with_data else "NULL"
        with self.lock:
            rows = self.db.execute(
                f"SELECT start, state, market_id, result, events, accounts, meta, {column} FROM rounds "
                "WHERE series = ? AND version = ? AND start BETWEEN ? AND ? ORDER BY start",
                (series, CACHE_VERSION, min(starts), max(starts)),
            ).fetchall()
        return [row for row in rows if row[0] in wanted]

    def iter_rounds(self, series: str, starts: Sequence[int]) -> Iterable[RoundResult]:
        """逐个读出这些开始时间里已缓存的轮次, 按时间先后。

        一轮有上千个地址, 多天合计时轮次很多, 所以分批读、读完即汇总, 不一次全放进内存。
        """
        ordered = sorted(starts)
        for position in range(0, len(ordered), 300):
            for start, state, market_id, result, events, _, meta, blob in self.raw_rounds(
                    series, ordered[position:position + 300]):
                yield RoundResult(series, start, state, market_id, result, events,
                                  decode_stats(blob), json.loads(meta))

    def load_rounds(self, series: str, starts: Sequence[int]) -> Dict[int, RoundResult]:
        return {result.start: result for result in self.iter_rounds(series, starts)}

    def cached_starts(self, series: str, starts: Sequence[int]) -> set:
        return {row[0] for row in self.raw_rounds(series, starts, with_data=False)}

    def delete_rounds(self, series: str, starts: Sequence[int]) -> None:
        with self.lock:
            self.db.executemany("DELETE FROM rounds WHERE series = ? AND start = ?", [(series, s) for s in starts])
            self.db.commit()

    def span_stats(self, series: str, first: int, last: int) -> Tuple[int, int, int, int]:
        """开始时间在 [first, last] 里的轮次: (已结算几轮, 确认不存在几轮, 最近一次写入的时间, 最大的写入序号)。

        不读明细, 很快。写入序号见 round_stamps: 这四个数都没变, 就说明这一段缓存没有变过。
        """
        counts = {SETTLED: 0, MISSING: 0}
        newest = serial = 0
        with self.lock:
            rows = self.db.execute(
                "SELECT state, COUNT(*), MAX(fetched_at), MAX(rowid) FROM rounds "
                "WHERE series = ? AND version = ? AND start BETWEEN ? AND ? GROUP BY state",
                (series, CACHE_VERSION, first, last),
            ).fetchall()
        for state, count, fetched, rowid in rows:
            counts[state] = count
            newest = max(newest, fetched or 0)
            serial = max(serial, rowid or 0)
        return counts[SETTLED], counts[MISSING], newest, serial

    def round_stamps(self, series: str, first: int, last: int) -> Dict[int, Tuple[int, str, int]]:
        """开始时间在 [first, last] 里已缓存的轮次: 开始时间 -> (写入序号, 状态, 写入时间)。

        同一轮每重新写入一次, 写入序号都会变大(SQLite 的 rowid), 所以拿它判断"这一轮是不是被重拉过"。
        """
        with self.lock:
            rows = self.db.execute(
                "SELECT start, rowid, state, fetched_at FROM rounds "
                "WHERE series = ? AND version = ? AND start BETWEEN ? AND ?",
                (series, CACHE_VERSION, first, last),
            ).fetchall()
        return {start: (rowid, state, fetched) for start, rowid, state, fetched in rows}

    def settled_span(self, series: str) -> Optional[Tuple[int, int]]:
        """缓存里最早和最晚一轮已结算轮次的开始时间; 一轮都没有时返回 None。"""
        with self.lock:
            row = self.db.execute(
                "SELECT MIN(start), MAX(start) FROM rounds WHERE series = ? AND version = ? AND state = ?",
                (series, CACHE_VERSION, SETTLED),
            ).fetchone()
        return (row[0], row[1]) if row and row[0] is not None else None

    # -- 整天的汇总(网页看板用) --------------------------------------------- #
    def get_day(self, series: str, first: int, last: int) -> Optional[Tuple[str, bytes]]:
        """某一天(第一轮和最后一轮的开始时间)存下来的汇总: (当时的数据签名, 内容)。"""
        with self.lock:
            row = self.db.execute(
                "SELECT signature, payload FROM days WHERE series = ? AND first = ? AND last = ?",
                (series, first, last),
            ).fetchone()
        return (row[0], bytes(row[1])) if row else None

    def save_day(self, series: str, first: int, last: int, signature: str, payload: bytes) -> None:
        with self.lock:
            self.db.execute(
                "INSERT OR REPLACE INTO days VALUES (?, ?, ?, ?, ?)", (series, first, last, signature, payload)
            )
            self.db.commit()

    # -- 系列信息 ----------------------------------------------------------- #
    def get_series_info(self, series: str) -> Optional[Tuple[int, int, int, int]]:
        """返回 (轮长秒数, 对齐偏移, 返佣万分比, 保存时间)。"""
        with self.lock:
            row = self.db.execute(
                "SELECT interval, offset, rebate_bps, fetched_at FROM series_info WHERE series = ?", (series,)
            ).fetchone()
        return tuple(row) if row else None  # type: ignore[return-value]

    def save_series_info(self, series: str, interval: int, offset: int, rebate_bps: int, now: float) -> None:
        with self.lock:
            self.db.execute(
                "INSERT OR REPLACE INTO series_info VALUES (?, ?, ?, ?, ?)",
                (series, interval, offset, rebate_bps, int(now)),
            )
            self.db.commit()

    # -- 昵称 --------------------------------------------------------------- #
    def get_names(self, addresses: Sequence[str], now: float) -> Dict[str, str]:
        names: Dict[str, str] = {}
        with self.lock:
            for address in addresses:
                row = self.db.execute(
                    "SELECT name, fetched_at FROM names WHERE address = ?", (address.lower(),)
                ).fetchone()
                if row and now - row[1] < NAME_TTL:
                    names[address.lower()] = row[0]
        return names

    def all_names(self) -> Dict[str, str]:
        """缓存里所有查到过昵称的地址(小写) -> 昵称; 不管是否过期, 给看板显示用。"""
        with self.lock:
            return {address: name for address, name in self.db.execute("SELECT address, name FROM names") if name}

    def save_names(self, names: Mapping[str, str], now: float) -> None:
        with self.lock:
            self.db.executemany(
                "INSERT OR REPLACE INTO names VALUES (?, ?, ?)",
                [(address.lower(), name, int(now)) for address, name in names.items()],
            )
            self.db.commit()

    # -- 对手方(网页看板用) ------------------------------------------------- #
    def get_pairs(self, series: str, address: str, starts: Sequence[int]) -> Dict[int, Tuple[bool, Dict[str, List[int]]]]:
        """某个地址在这些轮次里已经存下来的对手方数据: 开始时间 -> (和缓存里的记录是否对得上, 对手 -> 数值)。"""
        if not starts:
            return {}
        wanted = set(starts)
        with self.lock:
            rows = self.db.execute(
                "SELECT start, ok, data FROM pairs WHERE series = ? AND address = ? AND version = ? "
                "AND start BETWEEN ? AND ?",
                (series, address.lower(), PAIR_VERSION, min(starts), max(starts)),
            ).fetchall()
        return {start: (bool(ok), json.loads(zlib.decompress(blob).decode("utf-8")))
                for start, ok, blob in rows if start in wanted}

    def save_pairs(self, series: str, address: str, start: int, pairs: Mapping[str, Sequence[int]],
                   ok: bool, events: int, now: float) -> None:
        blob = zlib.compress(json.dumps(pairs, separators=(",", ":")).encode("utf-8"), 6)
        with self.lock:
            self.db.execute(
                "INSERT OR REPLACE INTO pairs VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                (series, address.lower(), start, PAIR_VERSION, int(ok), events, int(now), blob),
            )
            self.db.commit()

    # -- 是不是 API 用户(网页看板用) ----------------------------------------- #
    def get_flags(self, addresses: Optional[Sequence[str]] = None) -> Dict[str, Tuple[int, str, int]]:
        """小写地址 -> (标记, 来源, 查到的时间); 不给地址就返回全部。标记的含义见 predict_web.py。"""
        with self.lock:
            if addresses is None:
                rows = self.db.execute("SELECT address, flag, source, fetched_at FROM api_users").fetchall()
            else:
                rows = []
                keys = [address.lower() for address in addresses]
                for position in range(0, len(keys), 400):
                    chunk = keys[position:position + 400]
                    rows += self.db.execute(
                        "SELECT address, flag, source, fetched_at FROM api_users WHERE address IN (%s)"
                        % ",".join("?" * len(chunk)), chunk).fetchall()
        return {address: (flag, source, fetched) for address, flag, source, fetched in rows}

    def save_flags(self, flags: Mapping[str, int], source: str, now: float) -> None:
        with self.lock:
            self.db.executemany(
                "INSERT OR REPLACE INTO api_users VALUES (?, ?, ?, ?)",
                [(address.lower(), int(flag), source, int(now)) for address, flag in flags.items()],
            )
            self.db.commit()


def decode_stats(blob: Optional[bytes]) -> Dict[str, List[int]]:
    return json.loads(zlib.decompress(blob).decode("utf-8")) if blob else {}


def find_records(blob: bytes, addresses: Iterable[str]) -> Dict[str, List[int]]:
    """从一轮的压缩明细里只取这些地址的记录, 返回 小写地址 -> 记录(这一轮没有成交的地址不在结果里)。

    比整轮解析快得多: 解压后直接在字节串里找每个地址的键。
    """
    raw = zlib.decompress(blob)
    lowered = raw.lower()
    found: Dict[str, List[int]] = {}
    for address in addresses:
        key = address.lower()
        needle = b'"' + key.encode("ascii", "ignore") + b'":['
        position = lowered.find(needle)
        if position >= 0:
            begin = position + len(needle) - 1
            found[key] = json.loads(raw[begin:raw.index(b"]", begin) + 1])
    return found


def find_record(blob: bytes, address: str) -> Optional[List[int]]:
    """从一轮的压缩明细里只取某个地址的那条记录(不区分大小写), 没有则返回 None。"""
    return find_records(blob, [address]).get(address.lower())


# --------------------------------------------------------------------------- #
# 限流: 多个线程共用一份额度
# --------------------------------------------------------------------------- #
class Throttle:
    """按响应头里的剩余额度控制请求节奏。

    Predict 的限流是固定窗口(每分钟 N 次), 成交接口和其他接口各算各的额度。额度快用完时,
    让所有线程一起等到下一个窗口, 而不是各自撞上 429 再重试。
    """

    def __init__(
        self,
        reserve: int,
        clock: Callable[[], float] = time.monotonic,
        sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        self.reserve = reserve          # 留出的余量, 应不小于同时在途的请求数
        self.clock = clock
        self.sleep = sleep
        self.lock = threading.Lock()
        self.resume: Dict[str, float] = {}

    @staticmethod
    def bucket(url: str) -> str:
        return "orders" if "/v1/orders" in url else "other"

    def before(self, url: str) -> None:
        bucket = self.bucket(url)
        while True:
            with self.lock:
                delay = self.resume.get(bucket, 0.0) - self.clock()
            if delay <= 0:
                return
            self.sleep(delay)

    def after(self, url: str, status: int, headers: Mapping[str, str]) -> None:
        def number(name: str) -> Optional[float]:
            try:
                return float(headers[name])
            except (KeyError, TypeError, ValueError):
                return None

        remaining = number("ratelimit-remaining")
        if status != 429 and (remaining is None or remaining > self.reserve):
            return
        reset = number("ratelimit-reset")
        wait = min(max(reset if reset is not None else 5.0, 0.0), 60.0) + 0.5
        bucket = self.bucket(url)
        with self.lock:
            self.resume[bucket] = max(self.resume.get(bucket, 0.0), self.clock() + wait)

    def wrap(self, transport: pp.Transport) -> pp.Transport:
        def throttled(url: str, headers: Dict[str, str], timeout: float) -> Tuple[int, Dict[str, str], bytes]:
            self.before(url)
            status, response_headers, body = transport(url, headers, timeout)
            self.after(url, status, response_headers)
            return status, response_headers, body

        return throttled


# --------------------------------------------------------------------------- #
# 按天汇总与排名
# --------------------------------------------------------------------------- #
@dataclasses.dataclass
class Trader:
    address: str
    pnl: int = 0             # 以下金额均为百万分之一 USDT
    volume: int = 0          # 成交额 = 买入额 + 卖出额
    buy: int = 0             # 买入额: 买入花掉的 USDT
    sell: int = 0            # 卖出额: 卖出的成交金额(未扣手续费)
    maker_volume: int = 0
    fees: int = 0
    rebates: int = 0
    fills: int = 0
    rounds: int = 0          # 参与并已结算的轮数
    wins: int = 0
    losses: int = 0

    @property
    def win_rate(self) -> Optional[Decimal]:
        return Decimal(self.wins) / self.rounds if self.rounds else None

    @property
    def margin(self) -> Optional[Decimal]:
        """利润率 = 净盈亏 ÷ 成交额。"""
        return Decimal(self.pnl) / self.volume if self.volume else None

    @property
    def maker_share(self) -> Optional[Decimal]:
        return Decimal(self.maker_volume) / self.volume if self.volume else None


def sum_rounds(
    results: Iterable[RoundResult],
    totals: Optional[Dict[str, List[int]]] = None,
    spelling: Optional[Dict[str, str]] = None,
) -> Tuple[Dict[str, List[int]], Dict[str, str]]:
    """把若干轮的结果按地址(不区分大小写)加总。

    返回 (小写地址 -> SUM_FIELDS 合计, 小写地址 -> 原始写法)。可以传入已有的合计接着加,
    网页看板就是这样在新的一轮结算后只加这一轮, 而不用把当天重算一遍。
    """
    totals = {} if totals is None else totals
    spelling = {} if spelling is None else spelling
    width = len(SUM_FIELDS)
    for result in results:
        if result.state != SETTLED:
            continue
        win = result.meta.get("win")
        for address, values in result.stats.items():
            key = address.lower()
            total = totals.get(key)
            if total is None:
                total = totals[key] = [0] * width
                spelling[key] = address
            add_record(total, values, win)
    return totals, spelling


def trader_from_total(address: str, total: Sequence[int]) -> Trader:
    buy, sell = total_buy(total), total_sell(total)
    return Trader(
        address=address,
        pnl=total[S["pnl"]],
        volume=buy + sell,
        buy=buy,
        sell=sell,
        maker_volume=total[S["maker_volume"]],
        fees=total[S["fees"]],
        rebates=total[S["rebates"]],
        fills=total[S["fills"]],
        rounds=total[S["rounds"]],
        wins=total[S["wins"]],
        losses=total[S["losses"]],
    )


def aggregate(results: Iterable[RoundResult]) -> Dict[str, Trader]:
    """把若干轮的结果按地址(不区分大小写)加总成排行榜的一行。"""
    totals, spelling = sum_rounds(results)
    return {key: trader_from_total(spelling[key], total) for key, total in totals.items()}


def rank_traders(traders: Mapping[str, Trader]) -> List[Trader]:
    """按净盈亏从高到低排序; 盈亏相同时成交额大的在前。"""
    return sorted(traders.values(), key=lambda t: (-t.pnl, -t.volume, t.address.lower()))


@dataclasses.dataclass
class Board:
    series: str
    days: List[dt.date]
    tz: dt.tzinfo
    ranking: List[Trader]
    total_rounds: int        # 所选日期一共有多少轮
    settled_rounds: int
    waiting_rounds: int      # 还没结束或还没结算
    failed_rounds: int       # 拉取失败
    uncached_rounds: int     # 离线模式下没有缓存的
    last_start: Optional[int]  # 已统计的最后一轮的开始时间
    fetched_rounds: int = 0
    names: Dict[str, str] = dataclasses.field(default_factory=dict)

    @property
    def market_volume(self) -> int:
        """市场成交额: 每笔成交只按吃单一侧计一次。"""
        return sum(t.volume - t.maker_volume for t in self.ranking)

    @property
    def total_fees(self) -> int:
        return sum(t.fees for t in self.ranking)

    def position_of(self, address: str) -> Optional[int]:
        for index, trader in enumerate(self.ranking):
            if trader.address.lower() == address.lower():
                return index + 1
        return None


def day_slots(day: dt.date, tz: dt.tzinfo, interval: int, offset: int = 0) -> List[int]:
    """某一天(按给定时区)里每一轮的开始时间。轮次对齐到 offset + n × interval。"""
    begin = int(pp.day_start(day, tz).timestamp())
    end = int(pp.day_start(day + dt.timedelta(days=1), tz).timestamp())
    first = begin + ((offset - begin) % interval)
    return list(range(first, end, interval))


def parse_day(text: str, today: dt.date) -> dt.date:
    """today / yesterday / 今天 / 昨天 / 前天 / -N(N 天前) / YYYY-MM-DD。"""
    value = text.strip().lower()
    words = {"today": 0, "今天": 0, "yesterday": 1, "昨天": 1, "前天": 2}
    if value in words:
        return today - dt.timedelta(days=words[value])
    if value.startswith("-") and value[1:].isdigit():
        return today - dt.timedelta(days=int(value[1:]))
    return pp.parse_date(value)


# --------------------------------------------------------------------------- #
# 输出
# --------------------------------------------------------------------------- #
def fmt_usd(value: int, signed: bool = False) -> str:
    return pp.fmt_money(from_micro(value), signed)


def _row(position: int, trader: Trader, names: Mapping[str, str]) -> List[str]:
    return [
        str(position),
        trader.address,
        names.get(trader.address.lower()) or "-",
        fmt_usd(trader.pnl, signed=True),
        str(trader.rounds),
        pp.fmt_pct(trader.win_rate),
        fmt_usd(trader.volume),
        fmt_usd(trader.buy),
        fmt_usd(trader.sell),
        pp.fmt_pct(trader.margin),
        pp.fmt_pct(trader.maker_share),
        fmt_usd(trader.fees),
        fmt_usd(trader.rebates),
    ]


HEADERS = [
    "排名", "地址", "昵称", "净盈亏", "轮数", "胜率", "成交额", "买入额", "卖出额", "利润率", "挂单占比", "手续费", "返佣",
]


def render_rows(rows: Sequence[Tuple[int, Trader]], names: Mapping[str, str]) -> str:
    return pp.render_table(HEADERS, [_row(position, trader, names) for position, trader in rows], left=(1, 2))


def describe_days(days: Sequence[dt.date]) -> str:
    if len(days) == 1:
        return days[0].isoformat()
    return f"{days[0].isoformat()} ~ {days[-1].isoformat()}({len(days)} 天合计)"


def render_board(board: Board, top: int, losers: bool, addresses: Sequence[str]) -> str:
    ranking = board.ranking
    lines = [
        f"Predict.fun {board.series} 盈利地址排行榜(单位 USDT)",
        f"日期: {describe_days(board.days)}   时区: {pp.tz_label(board.tz)}   按每轮开始时间归属日期",
    ]
    coverage = f"已结算 {board.settled_rounds} / {board.total_rounds} 轮"
    if board.last_start is not None:
        last = dt.datetime.fromtimestamp(board.last_start, dt.timezone.utc).astimezone(board.tz)
        coverage += f"(统计到 {last.strftime('%m-%d %H:%M')} 开始的那一轮)"
    lines.append(coverage)
    if not ranking:
        lines.append("所选日期还没有已结算的轮次。")
    else:
        winners = sum(1 for t in ranking if t.pnl > 0)
        losing = sum(1 for t in ranking if t.pnl < 0)
        lines.append(
            f"参与地址 {len(ranking):,} 个: 盈利 {winners:,} / 亏损 {losing:,}   "
            f"市场成交额 {fmt_usd(board.market_volume)}   手续费合计 {fmt_usd(board.total_fees)}"
        )
        lines += ["", f"盈利榜 Top {min(top, len(ranking))}", render_rows(list(enumerate(ranking[:top], 1)), board.names)]
        if losers:
            tail = [(position, trader) for position, trader in enumerate(ranking, 1) if trader.pnl < 0][-top:][::-1]
            if tail:
                lines += ["", f"亏损榜 Top {len(tail)}", render_rows(tail, board.names)]
        if addresses:
            rows = []
            absent = []
            for address in addresses:
                position = board.position_of(address)
                if position is None:
                    absent.append(address)
                else:
                    rows.append((position, ranking[position - 1]))
            if rows:
                lines += ["", "指定地址", render_rows(rows, board.names)]
            for address in absent:
                lines.append(f"{address}: 所选日期在已结算的轮次里没有成交")
    notes = []
    if board.waiting_rounds:
        notes.append(f"有 {board.waiting_rounds} 轮还没结束或尚未结算, 未计入")
    if board.failed_rounds:
        notes.append(f"有 {board.failed_rounds} 轮拉取失败, 未计入, 重新运行会再试")
    if board.uncached_rounds:
        notes.append(f"有 {board.uncached_rounds} 轮不在缓存里(离线模式), 未计入")
    for note in notes:
        lines.append(f"[注意] {note}")
    return "\n".join(lines)


def trader_to_dict(position: int, trader: Trader, names: Mapping[str, str]) -> Dict[str, Any]:
    def number(value: Optional[Decimal]) -> Optional[float]:
        return None if value is None else float(round(value, 6))

    return {
        "rank": position,
        "address": trader.address,
        "name": names.get(trader.address.lower()) or None,
        "pnl": float(from_micro(trader.pnl)),
        "rounds": trader.rounds,
        "wins": trader.wins,
        "losses": trader.losses,
        "winRate": number(trader.win_rate),
        "volume": float(from_micro(trader.volume)),
        "buyVolume": float(from_micro(trader.buy)),
        "sellVolume": float(from_micro(trader.sell)),
        "makerVolume": float(from_micro(trader.maker_volume)),
        "margin": number(trader.margin),
        "fees": float(from_micro(trader.fees)),
        "rebates": float(from_micro(trader.rebates)),
        "fills": trader.fills,
    }


def board_to_dict(board: Board, limit: Optional[int] = None) -> Dict[str, Any]:
    ranking = board.ranking if limit is None else board.ranking[:limit]
    return {
        "series": board.series,
        "days": [day.isoformat() for day in board.days],
        "timezone": pp.tz_label(board.tz),
        "totalRounds": board.total_rounds,
        "settledRounds": board.settled_rounds,
        "waitingRounds": board.waiting_rounds,
        "failedRounds": board.failed_rounds,
        "uncachedRounds": board.uncached_rounds,
        "accounts": len(board.ranking),
        "marketVolume": float(from_micro(board.market_volume)),
        "totalFees": float(from_micro(board.total_fees)),
        "ranking": [trader_to_dict(i, trader, board.names) for i, trader in enumerate(ranking, 1)],
    }


def write_csv(path: str, board: Board) -> None:
    rows = [trader_to_dict(i, trader, board.names) for i, trader in enumerate(board.ranking, 1)]
    fields = list(trader_to_dict(1, Trader("0x"), {}).keys())
    with open(path, "w", newline="", encoding="utf-8-sig") as handle:  # 带 BOM, Excel 打开中文不乱码
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)


# --------------------------------------------------------------------------- #
# 命令行
# --------------------------------------------------------------------------- #
def default_cache_dir() -> str:
    return os.environ.get("PREDICT_CACHE_DIR") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "cache")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="predict_rank.py",
        description="Predict.fun BTC 5 分钟涨跌市场的每日盈利地址排行榜(已结算的轮次会缓存到本地)。",
        epilog="API Key 从环境变量 PREDICT_API_KEY 读取(也可写在当前目录的 .env 里)。",
    )
    parser.add_argument("--date", default="today", metavar="DAY",
                        help="看哪一天: today(默认)、yesterday、YYYY-MM-DD, 或 -N 表示 N 天前")
    parser.add_argument("--days", type=int, default=1, help="连续统计几天(以 --date 为最后一天), 默认 1")
    parser.add_argument("--top", type=int, default=DEFAULT_TOP, help=f"显示前多少名, 默认 {DEFAULT_TOP}")
    parser.add_argument("--losers", action="store_true", help="同时显示亏损最多的地址")
    parser.add_argument("-a", "--address", action="append", default=[], metavar="0x...",
                        help="额外显示这些地址的名次, 可重复或用逗号分隔")
    parser.add_argument("--tz", default=os.environ.get("PREDICT_TZ", pp.DEFAULT_TZ),
                        help=f"按哪个时区划分每一天, 默认 {pp.DEFAULT_TZ}; 也可写 UTC、UTC+8")
    parser.add_argument("--series", default=pp.DEFAULT_SERIES, help=f"市场系列, 默认 {pp.DEFAULT_SERIES}")
    parser.add_argument("--cache-dir", default=default_cache_dir(), metavar="DIR",
                        help="缓存目录, 默认是脚本所在目录下的 cache/(也可用环境变量 PREDICT_CACHE_DIR)")
    parser.add_argument("--refresh", action="store_true", help="忽略所选日期的缓存, 全部重新拉取")
    parser.add_argument("--offline", action="store_true", help="只用缓存, 不请求接口")
    parser.add_argument("--no-names", action="store_true", help="不查询地址的昵称")
    parser.add_argument("--workers", type=int, default=DEFAULT_WORKERS,
                        help=f"同时拉取几轮, 默认 {DEFAULT_WORKERS}")
    parser.add_argument("--csv", metavar="FILE", help="把完整排名(所有地址)写入 CSV")
    parser.add_argument("--json", action="store_true", help="以 JSON 输出(包含前 --top 名; 加 --all 输出全部)")
    parser.add_argument("--all", action="store_true", help="配合 --json: 输出全部地址")
    parser.add_argument("--api-key", help="API Key; 建议改用环境变量 PREDICT_API_KEY")
    parser.add_argument("--testnet", action="store_true", help="使用测试网(不需要 API Key)")
    parser.add_argument("--base-url", help="自定义接口地址")
    parser.add_argument("--maker-rebate-bps", type=int, metavar="BPS",
                        help="挂单返佣占吃单手续费的万分比; 默认从接口读取")
    parser.add_argument("--quiet", action="store_true", help="不显示拉取进度")
    return parser


def load_series_info(client: Any, series: str) -> Tuple[int, int, int]:
    """从接口读出 (每轮秒数, 轮次对齐偏移, 挂单返佣万分比)。"""
    try:
        info = client.get(f"/series/{series}").get("data") or {}
    except pp.ApiError as exc:
        if exc.status == 404:
            raise ValueError(f"找不到市场系列 {series!r}(BTC 5 分钟是 {pp.DEFAULT_SERIES})") from exc
        raise
    interval = int(info.get("intervalSeconds") or 0)
    if interval <= 0:
        raise ValueError(f"系列 {series} 没有固定的轮次间隔, 无法按天排名")
    offset = 0
    rebate_bps = 0
    for status in ("ENDED", "ACTIVE"):
        rounds = client.get(f"/series/{series}/rounds", {"status": status, "first": 1}).get("data") or []
        if rounds:
            started = pp.round_start_from_slug(rounds[0].get("slug"))
            if started is not None:
                offset = int(started.timestamp()) % interval
            rates = [tag.get("makerRebateBps") or 0 for tag in (rounds[0].get("tags") or [])]
            rebate_bps = int(max(rates)) if rates else 0
            break
    return interval, offset, rebate_bps


@dataclasses.dataclass
class SyncReport:
    fetched: int = 0     # 新算出并存进缓存的轮数
    failed: int = 0      # 拉取失败的轮数(下次再试)
    open: int = 0        # 已结束但平台还没结算的轮数
    absent: int = 0      # 查不到、但还没到认定"不存在"时限的轮数


def sync_rounds(
    cache: Cache,
    api: Any,
    series: str,
    starts: Sequence[int],
    interval: int,
    rebate_rate: Decimal,
    now_ts: float,
    workers: int = DEFAULT_WORKERS,
    log: Optional[Callable[[str], None]] = None,
    progress: Optional[Callable[[int, int], None]] = None,
    stop: Optional[threading.Event] = None,
) -> SyncReport:
    """拉取这些轮次并存进缓存, 算完一轮存一轮(中途中断也不会白拉)。

    stop 被置位时尽快停下并抛出 Cancelled; 401/403 说明 Key 有问题, 直接抛出。
    """
    report = SyncReport()
    if not starts:
        return report
    began = time.monotonic()
    halt = threading.Event()   # 让还在跑的线程停下: 出错、中断或外面要求停止时置位
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=max(1, workers))
    try:
        futures = {
            pool.submit(fetch_round, api, series, start, rebate_rate, halt, interval): start
            for start in starts
        }
        for done, future in enumerate(concurrent.futures.as_completed(futures), 1):
            start = futures[future]
            try:
                result = future.result()
            except pp.ApiError as exc:
                if exc.status in (401, 403):
                    raise
                report.failed += 1
                if log:
                    log(f"[注意] {series}-{start} 拉取失败: {exc}")
                result = None
            if result is None:
                pass
            elif result.state == SETTLED:
                cache.save_round(result, now_ts)
                report.fetched += 1
            elif result.state == OPEN:
                report.open += 1
            elif start + interval + MISSING_AFTER <= now_ts:
                cache.save_round(result, now_ts)   # 确定不存在, 记下来以后不用再查
            else:
                report.absent += 1
            if progress:
                progress(done, len(futures))
            if log and (done % 10 == 0 or done == len(futures)):
                elapsed = time.monotonic() - began
                remaining = elapsed / done * (len(futures) - done)
                log(f"  已完成 {done}/{len(futures)} 轮, 用时 {elapsed:.0f} 秒, 预计还需 {remaining:.0f} 秒")
            if stop is not None and stop.is_set():
                raise Cancelled(series)
    finally:
        halt.set()
        pool.shutdown(wait=False, cancel_futures=True)
    return report


def build_client(args: argparse.Namespace, workers: int) -> pp.PredictClient:
    """按命令行参数建一个带限流的接口客户端; 主网没有 API Key 时报错。"""
    base_url = args.base_url or (pp.TESTNET_URL if args.testnet else pp.MAINNET_URL)
    api_key = args.api_key or os.environ.get("PREDICT_API_KEY")
    if not api_key and base_url == pp.MAINNET_URL:
        raise ValueError(
            "缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请); "
            "只看已缓存的日期可以加 --offline"
        )
    throttle = Throttle(reserve=workers + 2)
    return pp.PredictClient(base_url, api_key, transport=throttle.wrap(pp.urllib_transport))


def series_settings(
    cache: Cache,
    series: str,
    now_ts: float,
    get_client: Optional[Callable[[], Any]],
    refresh: bool = False,
) -> Tuple[int, int, int]:
    """(每轮秒数, 对齐偏移, 返佣万分比)。一天内用缓存; get_client 为 None 表示只用缓存(离线)。"""
    info = cache.get_series_info(series)
    if get_client is None:
        if info is None:
            raise ValueError(f"缓存里没有系列 {series} 的信息, 请先联网运行一次")
    elif info is None or now_ts - info[3] > SERIES_INFO_TTL or refresh:
        interval, offset, rebate_bps = load_series_info(get_client(), series)
        cache.save_series_info(series, interval, offset, rebate_bps, now_ts)
        info = (interval, offset, rebate_bps, int(now_ts))
    return info[0], info[1], info[2]


def run(
    args: argparse.Namespace,
    client: Any = None,
    now: Optional[dt.datetime] = None,
    cache: Optional[Cache] = None,
) -> int:
    def log(message: str) -> None:
        if not args.quiet:
            print(message, file=sys.stderr, flush=True)

    tz = pp.resolve_tz(args.tz)
    series = args.series.strip()
    if not series or "," in series:
        raise ValueError("--series 只能指定一个系列")
    if args.days < 1:
        raise ValueError("--days 至少为 1")
    if args.top < 1:
        raise ValueError("--top 至少为 1")
    if args.workers < 1:
        raise ValueError("--workers 至少为 1")
    addresses = pp.parse_addresses(args.address)

    now = now or dt.datetime.now(dt.timezone.utc)
    now_ts = now.timestamp()
    last_day = parse_day(args.date, now.astimezone(tz).date())
    days = [last_day - dt.timedelta(days=back) for back in range(args.days - 1, -1, -1)]

    own_cache = cache is None
    if cache is None:
        cache = Cache(os.path.join(args.cache_dir, "predict_rank.sqlite3"))
    try:
        def need_client() -> Any:
            nonlocal client
            if client is None:
                client = build_client(args, args.workers)
            return client

        # 1. 系列信息: 每轮多长、返佣比例。一天内用缓存, 这样看已缓存的日期不用发任何请求。
        interval, offset, rebate_bps = series_settings(
            cache, series, now_ts, None if args.offline else need_client, args.refresh)
        if args.maker_rebate_bps is not None:
            rebate_bps = args.maker_rebate_bps
        rebate_rate = Decimal(max(rebate_bps, 0)) / pp.BPS

        # 2. 所选日期的全部轮次, 分成: 已缓存 / 可以拉取 / 还没结束
        slots = [start for day in days for start in day_slots(day, tz, interval, offset)]
        if args.refresh and not args.offline:
            cache.delete_rounds(series, slots)
        cached = cache.cached_starts(series, slots)
        ended = [start for start in slots if start + interval + SETTLE_MARGIN <= now_ts]
        todo = [start for start in ended if start not in cached]
        waiting = len(slots) - len(ended)
        uncached = 0
        failed = 0
        fetched = 0
        absent = 0   # 本次发现不存在、但还没到写入缓存时限的轮次

        # 3. 拉取还没缓存的轮次, 算完一轮存一轮(中途中断也不会白拉)
        if todo and args.offline:
            uncached = len(todo)
        elif todo:
            api = need_client()
            log(f"需要拉取 {len(todo)} 轮(已缓存 {len(cached)} 轮), {args.workers} 路并行…")
            report = sync_rounds(cache, api, series, todo, interval, rebate_rate, now_ts, args.workers, log)
            fetched, failed, absent = report.fetched, report.failed, report.absent
            waiting += report.open

        # 4. 从缓存读出所选日期的结果并排名
        settled_starts: List[int] = []

        def settled_rounds() -> Iterable[RoundResult]:
            nonlocal absent
            for result in cache.iter_rounds(series, slots):
                if result.state == MISSING:
                    absent += 1
                elif result.state == SETTLED:
                    settled_starts.append(result.start)
                    yield result

        ranking = rank_traders(aggregate(settled_rounds()))
        board = Board(
            series=series,
            days=days,
            tz=tz,
            ranking=ranking,
            total_rounds=len(slots) - absent,
            settled_rounds=len(settled_starts),
            waiting_rounds=waiting,
            failed_rounds=failed,
            uncached_rounds=uncached,
            last_start=max(settled_starts, default=None),
            fetched_rounds=fetched,
        )

        # 5. 给要显示的地址查昵称(只查榜上有名的, 结果缓存一周)
        shown = [t.address for t in ranking[:args.top]]
        if args.losers:
            shown += [t.address for t in ranking[-args.top:]]
        shown += [a for a in addresses if board.position_of(a) is not None]
        if not args.no_names and shown:
            board.names = cache.get_names(shown, now_ts)
            unknown = [a for a in dict.fromkeys(shown) if a.lower() not in board.names]
            if unknown and not args.offline:
                try:
                    api = need_client()
                except ValueError:
                    api = None  # 没有 API Key 时只显示地址
                if api is not None:
                    found = fetch_names(api, unknown, args.workers)
                    cache.save_names(found, now_ts)
                    board.names.update({address.lower(): name for address, name in found.items()})

        if args.csv:
            write_csv(args.csv, board)
            log(f"完整排名已写入 {args.csv}")
        if args.json:
            print(json.dumps(board_to_dict(board, None if args.all else args.top), ensure_ascii=False, indent=2))
        else:
            print(render_board(board, args.top, args.losers, addresses))
    finally:
        if own_cache:
            cache.close()
    return 0


def fetch_names(client: Any, addresses: Sequence[str], workers: int) -> Dict[str, str]:
    """查询地址的昵称。查不到账户或没有昵称的记为空字符串(同样缓存, 免得反复查)。"""
    def lookup(address: str) -> Tuple[str, Optional[str]]:
        try:
            return address, str((client.get(f"/account/{address}").get("data") or {}).get("name") or "")
        except pp.ApiError as exc:
            return address, "" if exc.status == 404 else None

    names: Dict[str, str] = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, min(workers, len(addresses)))) as pool:
        for address, name in pool.map(lookup, addresses):
            if name is not None:
                names[address] = name
    return names


def main(argv: Optional[Sequence[str]] = None) -> int:
    for stream in (sys.stdout, sys.stderr):  # 终端编码不支持某些字符时用 ? 代替, 而不是报错退出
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
    except KeyboardInterrupt:
        print("已中断(已算完的轮次都存进缓存了, 重新运行会接着拉)", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
