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
CACHE_VERSION = 2          # 计算方法或存储格式变了就加 1, 旧缓存会自动重算
SETTLE_MARGIN = 120        # 一轮结束后至少过这么多秒才去拉, 等结算和接口入库
MISSING_AFTER = 3600       # 结束这么久之后还查不到的轮次, 认定为不存在并记入缓存
SERIES_INFO_TTL = 86400    # 系列信息(轮长、返佣比例)缓存多久
NAME_TTL = 7 * 86400       # 昵称缓存多久
MICRO = Decimal(1000000)   # 缓存里的金额以百万分之一 USDT 的整数保存

SETTLED = "settled"        # 已结算, 结果已定, 可以缓存
OPEN = "open"              # 已结束但还没结算, 下次再拉
MISSING = "missing"        # 这个时间点没有这一轮

# 缓存里每个地址在一轮中的数据, 顺序即存储顺序。buy + sell = volume
FIELDS = ("pnl", "volume", "maker_volume", "fees", "rebates", "fills", "buy", "sell")


def micro(value: Decimal) -> int:
    return int((value * MICRO).to_integral_value(rounding=ROUND_HALF_EVEN))


def from_micro(value: int) -> Decimal:
    return Decimal(value) / MICRO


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

    @property
    def slug(self) -> str:
        return f"{self.series}-{self.start}"


def settle_events(
    events: Iterable[Mapping[str, Any]],
    rebate_rate: Decimal,
) -> Tuple[Optional[Dict[str, Any]], Dict[str, pp.RoundPnl], Dict[str, Decimal], Dict[str, str], int]:
    """把一轮的成交事件逐条记到每个签名地址的账上。

    返回 (市场快照, 地址 -> 账本, 地址 -> 挂单成交额, 小写地址 -> 原始写法, 事件数)。
    成交按时间倒序返回, 所以第一条事件带的市场快照最新, 只用它来判断是否已结算。
    记账逻辑与 predict_pnl.py 完全相同, 只是这里对事件里的每一个地址都记。
    """
    market: Optional[Dict[str, Any]] = None
    books: Dict[str, pp.RoundPnl] = {}
    maker_volume: Dict[str, Decimal] = {}
    spelling: Dict[str, str] = {}
    seen = set()
    when = dt.datetime.fromtimestamp(0, dt.timezone.utc)  # 这里用不到成交时间

    def book_for(leg: Mapping[str, Any]) -> Optional[pp.RoundPnl]:
        signer = str(leg.get("signer") or "")
        if not signer:
            return None
        key = signer.lower()
        current = books.get(key)
        if current is None:
            current = books[key] = pp.RoundPnl(market)  # type: ignore[arg-type]
            spelling[key] = signer
        return current

    for event in events:
        taker = event.get("taker") or {}
        key = (
            event.get("transactionHash"),
            event.get("settlementId"),
            taker.get("hash"),
            event.get("executedAt"),
            event.get("amountFilled"),
        )
        if key in seen:
            continue
        seen.add(key)
        if market is None:
            market = pp.slim_market(event.get("market") or {})
        elif (event.get("market") or {}).get("id") != market["id"]:
            # 涨跌系列每一轮只有一个市场; 万一不是, 宁可报错也不要把两个市场的份额混在一起算
            raise ValueError(f"{market.get('categorySlug') or '这一轮'} 里有不止一个市场, 排行榜不支持这种系列")
        makers = list(event.get("makers") or [])
        fee_rate_bps = (event.get("market") or {}).get("feeRateBps")
        rebates = pp.maker_rebates(taker, makers, fee_rate_bps, rebate_rate) if rebate_rate > 0 else []

        current = book_for(taker)
        if current is not None:
            current.apply_fill("taker", taker, when, pp.taker_notional(taker, makers))
        for position, maker in enumerate(makers):
            current = book_for(maker)
            if current is None:
                continue
            current.apply_fill("maker", maker, when)
            signer = str(maker["signer"]).lower()
            notional = pp.from_wei(maker.get("amount")) * pp.from_wei(maker.get("price"))
            maker_volume[signer] = maker_volume.get(signer, pp.ZERO) + notional
            if rebates:
                amount, taker_price = rebates[position]
                if amount:
                    current.apply_rebate(pp.fee_token(taker), int(taker["outcome"]["indexSet"]), amount, taker_price)
    return market, books, maker_volume, spelling, len(seen)


class Cancelled(Exception):
    """拉取被中止(用户中断或其他轮次出了无法继续的错误)。"""


def fetch_round(
    client: Any,
    series: str,
    start: int,
    rebate_rate: Decimal,
    stop: Optional[threading.Event] = None,
) -> RoundResult:
    """拉取一轮的全部成交并算出每个地址的盈亏。

    只统计成交: 拆分/合并不影响已结算轮次的盈亏(1 USDT 换成的一对 Up+Down 结算时
    正好兑回 1 USDT), 所以不需要逐个地址去查。
    """
    slug = f"{series}-{start}"

    def events() -> Iterable[Mapping[str, Any]]:
        for event in client.paginate("/orders/matches", {"categoryId": slug}):
            if stop is not None and stop.is_set():
                raise Cancelled(slug)
            yield event

    market, books, maker_volume, spelling, count = settle_events(events(), rebate_rate)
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
        market = pp.slim_market(markets[0])

    market_id = int(market["id"]) if market.get("id") is not None else None
    if pp.outcome_payouts(market) is None:
        return RoundResult(series, start, OPEN, market_id, events=count)

    stats: Dict[str, List[int]] = {}
    for address, book in books.items():
        stats[spelling[address]] = [
            micro(book.pnl or pp.ZERO),
            micro(book.volume),
            micro(maker_volume.get(address, pp.ZERO)),
            micro(book.fees),
            micro(book.rebates),
            book.fills,
            micro(book.buy_cost),
            micro(book.sell_proceeds),
        ]
    result = pp.RoundPnl(market).result
    return RoundResult(series, start, SETTLED, market_id, result, count, stats)


# --------------------------------------------------------------------------- #
# 本地缓存
# --------------------------------------------------------------------------- #
class Cache:
    """SQLite 缓存: 每一轮的结果存一行, 地址明细压缩后放在 data 里。只在主线程里使用。"""

    def __init__(self, path: str) -> None:
        self.path = path
        if path != ":memory:":
            os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        self.db = sqlite3.connect(path)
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
            """
        )
        # 旧版本算出来的轮次缺少现在要用的字段, 读不了, 留着只占地方; 用到时会重新拉取
        self.db.execute("DELETE FROM rounds WHERE version <> ?", (CACHE_VERSION,))
        self.db.commit()

    def close(self) -> None:
        self.db.close()

    # -- 轮次 --------------------------------------------------------------- #
    def save_round(self, result: RoundResult, now: float) -> None:
        blob = zlib.compress(json.dumps(result.stats, separators=(",", ":")).encode("utf-8"), 6)
        self.db.execute(
            "INSERT OR REPLACE INTO rounds VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (result.series, result.start, CACHE_VERSION, result.state, result.market_id, result.result,
             result.events, len(result.stats), int(now), blob),
        )
        self.db.commit()

    def iter_rounds(self, series: str, starts: Sequence[int]) -> Iterable[RoundResult]:
        """逐个读出这些开始时间里已缓存的轮次(版本不符的当作没有), 按时间先后。

        一轮有上千个地址, 多天合计时轮次很多, 所以逐个读、读完即汇总, 不一次全放进内存。
        """
        if not starts:
            return
        wanted = set(starts)
        rows = self.db.execute(
            "SELECT start, state, market_id, result, events, data FROM rounds "
            "WHERE series = ? AND version = ? AND start BETWEEN ? AND ? ORDER BY start",
            (series, CACHE_VERSION, min(starts), max(starts)),
        )
        for start, state, market_id, result, events, blob in rows:
            if start in wanted:
                stats = json.loads(zlib.decompress(blob).decode("utf-8"))
                yield RoundResult(series, start, state, market_id, result, events, stats)

    def load_rounds(self, series: str, starts: Sequence[int]) -> Dict[int, RoundResult]:
        return {result.start: result for result in self.iter_rounds(series, starts)}

    def cached_starts(self, series: str, starts: Sequence[int]) -> set:
        if not starts:
            return set()
        rows = self.db.execute(
            "SELECT start FROM rounds WHERE series = ? AND version = ? AND start BETWEEN ? AND ?",
            (series, CACHE_VERSION, min(starts), max(starts)),
        )
        wanted = set(starts)
        return {start for (start,) in rows if start in wanted}

    def delete_rounds(self, series: str, starts: Sequence[int]) -> None:
        self.db.executemany("DELETE FROM rounds WHERE series = ? AND start = ?", [(series, s) for s in starts])
        self.db.commit()

    # -- 系列信息 ----------------------------------------------------------- #
    def get_series_info(self, series: str) -> Optional[Tuple[int, int, int, int]]:
        """返回 (轮长秒数, 对齐偏移, 返佣万分比, 保存时间)。"""
        row = self.db.execute(
            "SELECT interval, offset, rebate_bps, fetched_at FROM series_info WHERE series = ?", (series,)
        ).fetchone()
        return tuple(row) if row else None  # type: ignore[return-value]

    def save_series_info(self, series: str, interval: int, offset: int, rebate_bps: int, now: float) -> None:
        self.db.execute(
            "INSERT OR REPLACE INTO series_info VALUES (?, ?, ?, ?, ?)", (series, interval, offset, rebate_bps, int(now))
        )
        self.db.commit()

    # -- 昵称 --------------------------------------------------------------- #
    def get_names(self, addresses: Sequence[str], now: float) -> Dict[str, str]:
        names: Dict[str, str] = {}
        for address in addresses:
            row = self.db.execute(
                "SELECT name, fetched_at FROM names WHERE address = ?", (address.lower(),)
            ).fetchone()
            if row and now - row[1] < NAME_TTL:
                names[address.lower()] = row[0]
        return names

    def save_names(self, names: Mapping[str, str], now: float) -> None:
        self.db.executemany(
            "INSERT OR REPLACE INTO names VALUES (?, ?, ?)",
            [(address.lower(), name, int(now)) for address, name in names.items()],
        )
        self.db.commit()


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


def aggregate(results: Iterable[RoundResult]) -> Dict[str, Trader]:
    """把若干轮的结果按地址(不区分大小写)加总。"""
    traders: Dict[str, Trader] = {}
    for result in results:
        if result.state != SETTLED:
            continue
        for address, values in result.stats.items():
            key = address.lower()
            trader = traders.get(key)
            if trader is None:
                trader = traders[key] = Trader(address)
            pnl, volume, maker_volume, fees, rebates, fills, buy, sell = values
            trader.pnl += pnl
            trader.volume += volume
            trader.buy += buy
            trader.sell += sell
            trader.maker_volume += maker_volume
            trader.fees += fees
            trader.rebates += rebates
            trader.fills += fills
            trader.rounds += 1
            if pnl > 0:
                trader.wins += 1
            elif pnl < 0:
                trader.losses += 1
    return traders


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
                base_url = args.base_url or (pp.TESTNET_URL if args.testnet else pp.MAINNET_URL)
                api_key = args.api_key or os.environ.get("PREDICT_API_KEY")
                if not api_key and base_url == pp.MAINNET_URL:
                    raise ValueError(
                        "缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请); "
                        "只看已缓存的日期可以加 --offline"
                    )
                throttle = Throttle(reserve=args.workers + 2)
                client = pp.PredictClient(base_url, api_key, transport=throttle.wrap(pp.urllib_transport))
            return client

        # 1. 系列信息: 每轮多长、返佣比例。一天内用缓存, 这样看已缓存的日期不用发任何请求。
        info = cache.get_series_info(series)
        if args.offline:
            if info is None:
                raise ValueError(f"缓存里没有系列 {series} 的信息, 请先联网运行一次")
        elif info is None or now_ts - info[3] > SERIES_INFO_TTL or args.refresh:
            interval, offset, rebate_bps = load_series_info(need_client(), series)
            cache.save_series_info(series, interval, offset, rebate_bps, now_ts)
            info = (interval, offset, rebate_bps, int(now_ts))
        interval, offset, rebate_bps = info[0], info[1], info[2]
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
            began = time.monotonic()
            pool = concurrent.futures.ThreadPoolExecutor(max_workers=args.workers)
            stop = threading.Event()
            try:
                futures = {pool.submit(fetch_round, api, series, start, rebate_rate, stop): start for start in todo}
                for done, future in enumerate(concurrent.futures.as_completed(futures), 1):
                    start = futures[future]
                    try:
                        result = future.result()
                    except pp.ApiError as exc:
                        if exc.status in (401, 403):
                            raise
                        failed += 1
                        log(f"[注意] {series}-{start} 拉取失败: {exc}")
                        continue
                    if result.state == SETTLED:
                        cache.save_round(result, now_ts)
                        fetched += 1
                    elif result.state == OPEN:
                        waiting += 1
                    elif start + interval + MISSING_AFTER <= now_ts:
                        cache.save_round(result, now_ts)   # 确定不存在, 记下来以后不用再查
                    else:
                        absent += 1
                    if done % 10 == 0 or done == len(futures):
                        elapsed = time.monotonic() - began
                        remaining = elapsed / done * (len(futures) - done)
                        log(f"  已完成 {done}/{len(futures)} 轮, 用时 {elapsed:.0f} 秒, 预计还需 {remaining:.0f} 秒")
            finally:
                stop.set()   # 出错或中断时, 让还在跑的线程尽快停下
                pool.shutdown(wait=False, cancel_futures=True)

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
