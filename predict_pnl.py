#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Predict.fun BTC 5 分钟涨跌市场 —— 账户每日盈亏统计。

只读 Predict 的公开 REST 接口(需要 API Key, 不需要私钥), 按"每一轮 5 分钟市场"
计算账户的真实现金流盈亏, 再按天汇总。

用法示例:
    export PREDICT_API_KEY=你的APIKey
    python3 predict_pnl.py --address 0x你的Predict账户地址          # 最近 7 天
    python3 predict_pnl.py -a 0x... --start 2026-12-01 --end 2026-12-03 --detail
    python3 predict_pnl.py -a 0xA,0xB --csv daily.csv              # 多账户 + 合计

仅依赖 Python 标准库, 需要 Python 3.9 及以上。详细说明见 README.md。
"""

from __future__ import annotations

import sys

if sys.version_info < (3, 9):  # zoneinfo 从 3.9 开始才有
    sys.exit("需要 Python 3.9 或更高版本")

import argparse
import csv
import dataclasses
import datetime as dt
import gzip
import http.client
import json
import os
import re
import time
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
from decimal import ROUND_HALF_UP, Decimal, getcontext
from typing import Any, Callable, Dict, Iterable, Iterator, List, Mapping, Optional, Sequence, Set, Tuple
from zoneinfo import ZoneInfo

getcontext().prec = 60  # 份额/金额都是 18 位小数的整数串, 用 Decimal 精确计算

MAINNET_URL = "https://api.predict.fun"
TESTNET_URL = "https://api-testnet.predict.fun"
DEFAULT_SERIES = "btc-updown-5m"
DEFAULT_TZ = "Asia/Shanghai"
DEFAULT_DAYS = 7
# 每一轮市场会提前约 24 小时创建并开放交易, 所以要多往前拉一段成交。
DEFAULT_LOOKBACK_HOURS = 26
# 一轮结束到链上结算之间仍可能有成交, 往后多拉一段。
DEFAULT_GRACE_HOURS = 6
PAGE_SIZE = 150  # /orders/matches 与 /account/{address}/activity 的单页上限
MAX_MARKET_REFRESH = 80
# 拉取成交期间还会有新成交进来, 刷新完结算状态后要把这段时间的成交补拉一遍;
# 往前多重叠几分钟, 防止接口入库有延迟(重复的事件会自动去重)。
TOPUP_OVERLAP_MS = 10 * 60 * 1000
BPS = Decimal(10000)
USER_AGENT = "predict-pnl/1.0"
RETRY_STATUS = {429, 500, 502, 503, 504}

WEI = Decimal(10) ** 18
ZERO = Decimal(0)
CENT = Decimal("0.01")
DUST = Decimal("0.000001")
HIDDEN_DUST = Decimal("0.01")  # 平台的持仓接口不返回不足 0.01 份的零头
TIE_LABEL = "平局"
OPEN_LABEL = "未结算"

Transport = Callable[[str, Dict[str, str], float], Tuple[int, Dict[str, str], bytes]]


# --------------------------------------------------------------------------- #
# HTTP 客户端
# --------------------------------------------------------------------------- #
class ApiError(RuntimeError):
    """接口返回错误, 或重试后仍然请求失败。"""

    def __init__(self, status: int, message: str, url: str = "") -> None:
        super().__init__(message)
        self.status = status
        self.url = url


def urllib_transport(url: str, headers: Dict[str, str], timeout: float) -> Tuple[int, Dict[str, str], bytes]:
    """默认传输层: 返回 (状态码, 小写响应头, 原始响应体)。HTTP 错误不抛异常。"""
    request = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, {k.lower(): v for k, v in response.headers.items()}, response.read()
    except urllib.error.HTTPError as err:
        try:
            body = err.read()
        except Exception:  # 响应体读不到不影响错误处理
            body = b""
        return err.code, {k.lower(): v for k, v in (err.headers or {}).items()}, body


class PredictClient:
    """Predict REST API 的只读客户端: 自动翻页、限流等待、失败重试。"""

    def __init__(
        self,
        base_url: str = MAINNET_URL,
        api_key: Optional[str] = None,
        timeout: float = 30.0,
        max_retries: int = 5,
        transport: Transport = urllib_transport,
        sleep: Callable[[float], None] = time.sleep,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.api_key = api_key
        self.timeout = timeout
        self.max_retries = max_retries
        self.transport = transport
        self.sleep = sleep
        self.requests = 0

    # -- 基础请求 ----------------------------------------------------------- #
    def get(self, path: str, params: Optional[Mapping[str, Any]] = None) -> Dict[str, Any]:
        query = urllib.parse.urlencode({k: v for k, v in (params or {}).items() if v is not None})
        url = f"{self.base_url}/v1{path}" + (f"?{query}" if query else "")
        headers = {"Accept": "application/json", "Accept-Encoding": "gzip", "User-Agent": USER_AGENT}
        if self.api_key:
            headers["x-api-key"] = self.api_key

        delay = 1.0
        for attempt in range(self.max_retries + 1):
            last_attempt = attempt == self.max_retries
            self.requests += 1
            try:
                status, response_headers, body = self.transport(url, headers, self.timeout)
            except (urllib.error.URLError, OSError, http.client.HTTPException) as exc:
                if last_attempt:
                    raise ApiError(0, f"网络请求失败: {exc}", url) from exc
                self.sleep(delay)
                delay = min(delay * 2, 30.0)
                continue

            if response_headers.get("content-encoding", "").lower() == "gzip":
                try:
                    body = gzip.decompress(body)
                except (OSError, EOFError) as exc:
                    if last_attempt:
                        raise ApiError(status, f"响应解压失败: {exc}", url) from exc
                    self.sleep(delay)
                    delay = min(delay * 2, 30.0)
                    continue

            if status == 200:
                try:
                    payload = json.loads(body)
                except ValueError as exc:
                    if last_attempt:
                        raise ApiError(status, "接口返回的不是合法 JSON", url) from exc
                    self.sleep(delay)
                    delay = min(delay * 2, 30.0)
                    continue
                if isinstance(payload, dict) and payload.get("success") is False:
                    raise ApiError(status, self._error_message(status, body), url)
                self._pace(response_headers)
                return payload

            if status in RETRY_STATUS and not last_attempt:
                self.sleep(self._retry_wait(status, response_headers, delay))
                delay = min(delay * 2, 30.0)
                continue
            raise ApiError(status, self._error_message(status, body), url)
        raise ApiError(0, "请求失败", url)  # 理论上走不到这里

    @staticmethod
    def _header_seconds(headers: Mapping[str, str], name: str) -> Optional[float]:
        try:
            return float(headers[name])
        except (KeyError, TypeError, ValueError):
            return None

    def _retry_wait(self, status: int, headers: Mapping[str, str], delay: float) -> float:
        if status == 429:
            hinted = self._header_seconds(headers, "retry-after")
            if hinted is None:
                hinted = self._header_seconds(headers, "ratelimit-reset")
            if hinted is not None:
                return min(max(hinted, 0.0) + 1.0, 65.0)
        return delay

    def _pace(self, headers: Mapping[str, str]) -> None:
        """额度快用完时主动等到下一个限流窗口, 避免触发 429。"""
        remaining = self._header_seconds(headers, "ratelimit-remaining")
        if remaining is not None and remaining <= 1:
            reset = self._header_seconds(headers, "ratelimit-reset")
            self.sleep(min(max(reset if reset is not None else 1.0, 0.0) + 0.5, 65.0))

    @staticmethod
    def _error_message(status: int, body: bytes) -> str:
        detail = ""
        try:
            payload = json.loads(body)
            if isinstance(payload, dict):
                detail = str(payload.get("message") or payload.get("error") or "")
        except ValueError:
            detail = body[:200].decode("utf-8", "replace").strip()
        hints = {
            401: "API Key 无效或缺失(主网每个请求都需要 x-api-key)",
            403: "没有权限访问该接口",
            404: "资源不存在",
            429: "请求过于频繁, 已超出限流额度",
        }
        hint = hints.get(status, "接口请求失败")
        return f"HTTP {status}: {hint}" + (f" — {detail}" if detail else "")

    # -- 翻页 --------------------------------------------------------------- #
    def paginate(
        self,
        path: str,
        params: Optional[Mapping[str, Any]] = None,
        page_size: int = PAGE_SIZE,
        on_page: Optional[Callable[[int, int], None]] = None,
    ) -> Iterator[Dict[str, Any]]:
        """按 cursor 逐页读取列表接口。过滤条件每一页都会重新带上。"""
        query = dict(params or {})
        query["first"] = page_size
        seen_cursors: Set[str] = set()
        page = 0
        while True:
            payload = self.get(path, query)
            items = payload.get("data") or []
            page += 1
            if on_page:
                on_page(page, len(items))
            yield from items
            cursor = payload.get("cursor")
            if not cursor or not items:
                return
            if cursor in seen_cursors:
                raise ApiError(0, f"翻页游标重复, 已中止: {path}")
            seen_cursors.add(cursor)
            query["after"] = cursor

    # -- 业务接口 ----------------------------------------------------------- #
    def iter_matches(
        self,
        address: str,
        after_ms: Optional[int] = None,
        before_ms: Optional[int] = None,
        on_page: Optional[Callable[[int, int], None]] = None,
    ) -> Iterator[Dict[str, Any]]:
        """某地址作为吃单方或挂单方参与的成交, 新的在前。时间边界均为开区间(毫秒)。"""
        params = {"signerAddress": address, "executedAfter": after_ms, "executedBefore": before_ms}
        return self.paginate("/orders/matches", params, PAGE_SIZE, on_page)

    def iter_activity(
        self,
        address: str,
        after_ms: Optional[int] = None,
        before_ms: Optional[int] = None,
        event_types: Sequence[str] = ("SPLIT", "MERGE", "REFUND", "CONVERT"),
        on_page: Optional[Callable[[int, int], None]] = None,
    ) -> Iterator[Dict[str, Any]]:
        """某地址的链上持仓变动(拆分/合并/退款/转换)。成交不在这里, 在 iter_matches。"""
        params = {
            "eventTypes": ",".join(event_types),
            "occurredAfter": after_ms,
            "occurredBefore": before_ms,
        }
        return self.paginate(f"/account/{address}/activity", params, PAGE_SIZE, on_page)

    def get_market(self, market_id: int) -> Dict[str, Any]:
        return self.get(f"/markets/{market_id}")["data"]

    def get_account(self, address: str) -> Dict[str, Any]:
        return self.get(f"/account/{address}")["data"]

    def get_maker_rebate_bps(self, series_slug: str) -> Optional[int]:
        """某个系列的挂单返佣比例(占吃单手续费的万分比); 查不到返回 None。

        返佣比例挂在轮次所属分类的标签上(makerRebateBps), 取其中最大的一个。
        """
        for status in ("ACTIVE", "ENDED"):
            rounds = self.get(f"/series/{series_slug}/rounds", {"status": status, "first": 1}).get("data") or []
            if rounds:
                rates = [tag.get("makerRebateBps") or 0 for tag in (rounds[0].get("tags") or [])]
                return int(max(rates)) if rates else 0
        return None

    def iter_positions(self, address: str, market_ids: Sequence[int]) -> Iterator[Dict[str, Any]]:
        """某地址在指定市场里的当前持仓(含已判负的方向)。一次最多 100 个市场。"""
        for offset in range(0, len(market_ids), 100):
            chunk = ",".join(str(market_id) for market_id in market_ids[offset:offset + 100])
            yield from self.paginate(f"/positions/{address}", {"marketIds": chunk, "includeLost": "true"}, 100)


# --------------------------------------------------------------------------- #
# 解析工具
# --------------------------------------------------------------------------- #
_TIME_RE = re.compile(r"^(\d{4}-\d{2}-\d{2})[T ](\d{2}:\d{2}:\d{2})(?:\.(\d+))?\s*(Z|[+-]\d{2}:?\d{2})?$")
_SLUG_TS_RE = re.compile(r"-(\d{9,11})$")
_ADDRESS_RE = re.compile(r"^0x[0-9a-fA-F]{40}$")
_OFFSET_RE = re.compile(r"^(?:UTC|GMT)?\s*([+-])(\d{1,2})(?::?(\d{2}))?$", re.IGNORECASE)


def parse_time(value: str) -> dt.datetime:
    """解析接口返回的时间串(如 2026-12-03T02:14:52.000Z), 统一成 UTC。"""
    match = _TIME_RE.match(str(value).strip())
    if not match:
        raise ValueError(f"无法解析时间: {value!r}")
    date_part, time_part, fraction, zone = match.groups()
    micro = int((fraction or "0")[:6].ljust(6, "0"))
    parsed = dt.datetime.strptime(f"{date_part} {time_part}", "%Y-%m-%d %H:%M:%S").replace(microsecond=micro)
    if zone in (None, "Z"):
        tzinfo: dt.tzinfo = dt.timezone.utc
    else:
        digits = zone[1:].replace(":", "")
        offset = dt.timedelta(hours=int(digits[:2]), minutes=int(digits[2:]))
        tzinfo = dt.timezone(offset if zone[0] == "+" else -offset)
    return parsed.replace(tzinfo=tzinfo).astimezone(dt.timezone.utc)


def from_wei(value: Any) -> Decimal:
    """18 位小数的整数串 -> Decimal(1e18 = 1 USDT 或 1 份)。"""
    if value is None or value == "":
        return ZERO
    return Decimal(str(value)) / WEI


def round_start_from_slug(category_slug: Optional[str]) -> Optional[dt.datetime]:
    """轮次的 categorySlug 形如 btc-updown-5m-1796263800, 末尾是该轮开始的 Unix 秒。"""
    match = _SLUG_TS_RE.search(category_slug or "")
    if not match:
        return None
    timestamp = int(match.group(1))
    if not 1_500_000_000 <= timestamp < 4_102_444_800:  # 2017 ~ 2100, 排除碰巧像时间戳的数字
        return None
    return dt.datetime.fromtimestamp(timestamp, dt.timezone.utc)


def resolve_tz(name: str) -> dt.tzinfo:
    """支持 IANA 名称(Asia/Shanghai)以及 UTC、UTC+8、+08:00 这类固定偏移。"""
    text = name.strip()
    if text.upper() in ("UTC", "GMT", "Z"):
        return dt.timezone.utc
    match = _OFFSET_RE.match(text)
    if match:
        sign, hours, minutes = match.groups()
        offset = dt.timedelta(hours=int(hours), minutes=int(minutes or 0))
        if offset > dt.timedelta(hours=14):
            raise ValueError(f"时区偏移超出范围: {name}")
        if sign == "-":
            offset = -offset
        total = int(offset.total_seconds() // 60)
        label = "UTC%s%02d:%02d" % ("+" if total >= 0 else "-", abs(total) // 60, abs(total) % 60)
        return dt.timezone(offset, label)
    try:
        return ZoneInfo(text)
    except Exception as exc:  # 找不到时区数据(常见于没装 tzdata 的 Windows)
        if text == "Asia/Shanghai":
            return dt.timezone(dt.timedelta(hours=8), "Asia/Shanghai")
        raise ValueError(f"无法识别时区 {name!r}: 可改用 UTC+8 这种写法, 或执行 pip install tzdata") from exc


def tz_label(tz: dt.tzinfo) -> str:
    return getattr(tz, "key", None) or str(tz)


def to_ms(moment: dt.datetime) -> int:
    return int(moment.timestamp() * 1000)


def day_start(day: dt.date, tz: dt.tzinfo) -> dt.datetime:
    return dt.datetime.combine(day, dt.time.min, tzinfo=tz)


def parse_addresses(values: Iterable[str]) -> List[str]:
    """把 -a 0xA,0xB -a 0xC 展开成去重后的地址列表, 并校验格式。"""
    result: List[str] = []
    seen: Set[str] = set()
    for value in values:
        for part in re.split(r"[\s,;]+", value or ""):
            if not part:
                continue
            if not _ADDRESS_RE.match(part):
                raise ValueError(f"地址格式不正确: {part!r}(应为 0x 开头的 40 位十六进制)")
            if part.lower() not in seen:
                seen.add(part.lower())
                result.append(part)
    return result


# --------------------------------------------------------------------------- #
# 盈亏计算
# --------------------------------------------------------------------------- #
def slim_market(market: Mapping[str, Any]) -> Dict[str, Any]:
    """只留下计算需要的字段。接口里的 market 对象很大, 逐条成交都带一份。"""
    variant = market.get("variantData") or {}
    return {
        "id": market.get("id"),
        "title": market.get("title") or market.get("question") or "",
        "status": market.get("status"),
        "categorySlug": market.get("categorySlug"),
        "seriesSlug": market.get("seriesSlug"),
        "feeRateBps": market.get("feeRateBps"),
        "outcomes": [
            {"name": o.get("name"), "indexSet": o.get("indexSet"), "status": o.get("status")}
            for o in (market.get("outcomes") or [])
        ],
        "startPrice": variant.get("startPrice", market.get("startPrice")),
        "endPrice": variant.get("endPrice", market.get("endPrice")),
    }


def outcome_payouts(market: Mapping[str, Any]) -> Optional[Dict[int, Decimal]]:
    """结算后每份各方向能兑回多少 USDT; 尚未结算返回 None。

    胜出方向 status 为 WON。开始价与结束价相同的平局里, 接口会把两个方向都标成
    WON(而 resolution 字段仍写 Up), 链上实际每份各兑 0.5, 所以按 WON 的个数均分。
    """
    if str(market.get("status") or "").upper() != "RESOLVED":
        return None
    outcomes = market.get("outcomes") or []
    winners = [o for o in outcomes if str(o.get("status") or "").upper() == "WON"]
    if not winners:
        return None
    share = Decimal(1) / len(winners)
    return {
        int(o["indexSet"]): (share if str(o.get("status") or "").upper() == "WON" else ZERO)
        for o in outcomes
    }


def fee_token(leg: Mapping[str, Any]) -> str:
    """这一腿的手续费以什么扣: SHARES(份额, 买入) 或 COLLATERAL(USDT, 卖出)。"""
    declared = str((leg.get("fee") or {}).get("type") or "").upper()
    if declared in ("SHARES", "COLLATERAL"):
        return declared
    return "SHARES" if str(leg.get("quoteType") or "").lower() == "bid" else "COLLATERAL"


def taker_fill_price(taker: Mapping[str, Any], maker: Mapping[str, Any]) -> Decimal:
    """某笔挂单成交对吃单方而言的价格。

    挂单与吃单在同一个方向上(一买一卖)时就是挂单价; 方向互补(一方买 Up、另一方买 Down,
    或双方各卖一边)时是 1 - 挂单价。
    """
    maker_price = from_wei(maker.get("price"))
    same_outcome = int(maker["outcome"]["indexSet"]) == int(taker["outcome"]["indexSet"])
    return maker_price if same_outcome else 1 - maker_price


def taker_notional(taker: Mapping[str, Any], makers: Sequence[Mapping[str, Any]]) -> Optional[Decimal]:
    """吃单方这笔成交实际付出(买入)或收到(卖出, 未扣手续费)的 USDT: 按各笔挂单的价格逐笔加总。

    接口里吃单腿的 price 是一个均价, 但当一笔买入同时吃到"同方向的卖单"和"互补方向的买单"
    且价位不止一个时, 它的加权方式有误, 与链上按真实均价算出的手续费对不上; 逐笔加总则
    完全吻合。挂单明细与吃单数量对不上时返回 None, 调用方退回使用均价。
    """
    if not makers:
        return None
    total = sum((from_wei(maker.get("amount")) for maker in makers), ZERO)
    if abs(total - from_wei(taker.get("amount"))) > DUST:
        return None
    return sum((taker_fill_price(taker, maker) * from_wei(maker.get("amount")) for maker in makers), ZERO)


def maker_rebates(
    taker: Mapping[str, Any],
    makers: Sequence[Mapping[str, Any]],
    fee_rate_bps: Any,
    rebate_rate: Decimal,
) -> List[Tuple[Decimal, Decimal]]:
    """一条成交事件里每笔挂单拿到的返佣, 与 makers 一一对应: (数量, 对应的吃单方成交价)。

    返佣以吃单方的手续费币种发放: 对方买入时是对方那个方向的份额, 对方卖出时是 USDT。
    规则是用挂单账户的链上持仓逐笔反推并核对过的:
      1. 吃单手续费按整笔成交的加权均价 P 计算: 费率 × min(P, 1-P) × 份额;
         买入时以份额扣(再除以 P), 卖出时以 USDT 扣。
      2. 每笔挂单的返佣 = 返佣比例 × 费率 × min(p, 1-p) × 该笔份额, p 是这笔挂单对应的
         吃单方价格(份额返佣再除以 p)。
      3. 一条事件里所有挂单的返佣合计不超过"返佣比例 × 吃单方实付手续费", 超出时
         按比例缩减(一笔吃单吃到多个价位时才会出现)。
    费率取吃单方实际被收取的费率: 有邀请折扣的账户低于市场的 feeRateBps(实测为九折),
    这里用实付手续费反推折扣, 取到百分位以消除舍入误差。
    """
    nothing = [(ZERO, ZERO) for _ in makers]
    paid = from_wei((taker.get("fee") or {}).get("amount"))
    if not makers or not fee_rate_bps or rebate_rate <= 0 or paid <= 0:
        return nothing
    in_shares = fee_token(taker) == "SHARES"

    def unit_fee(price: Decimal) -> Decimal:
        """费率为 100% 时每份的手续费, 以手续费币种计。"""
        if not ZERO < price < 1:
            return ZERO
        fee = min(price, 1 - price)
        return fee / price if in_shares else fee

    prices = [taker_fill_price(taker, maker) for maker in makers]
    sizes = [from_wei(maker.get("amount")) for maker in makers]
    total = sum(sizes, ZERO)
    if total <= 0:
        return nothing
    average = sum((price * size for price, size in zip(prices, sizes)), ZERO) / total
    market_rate = Decimal(str(fee_rate_bps)) / BPS
    full = market_rate * unit_fee(average) * total  # 不打折时应收的手续费
    if full <= 0:
        return nothing
    discount = min((paid / full).quantize(CENT, rounding=ROUND_HALF_UP), Decimal(1))
    charged_rate = market_rate * discount

    wanted = [rebate_rate * charged_rate * unit_fee(price) * size for price, size in zip(prices, sizes)]
    pool = rebate_rate * paid
    total_wanted = sum(wanted, ZERO)
    scale = pool / total_wanted if total_wanted > pool else Decimal(1)
    return [(amount * scale, price) for amount, price in zip(wanted, prices)]


@dataclasses.dataclass
class RoundPnl:
    """账户在某一轮(一个市场)里的全部现金流与结算。金额单位都是 USDT。"""

    market: Dict[str, Any]
    shares: Dict[int, Decimal] = dataclasses.field(default_factory=dict)  # 结算时持有的份额
    outcome_names: Dict[int, str] = dataclasses.field(default_factory=dict)
    buy_cost: Decimal = ZERO          # 买入花掉的 USDT
    sell_proceeds: Decimal = ZERO     # 卖出成交额(未扣手续费)
    fee_collateral: Decimal = ZERO    # 以 USDT 扣的手续费(吃单卖出)
    fee_shares_usd: Decimal = ZERO    # 以份额扣的手续费, 按成交价折合 USDT(吃单买入)
    split_cost: Decimal = ZERO        # 拆分: 1 USDT -> 两个方向各 1 份
    merge_proceeds: Decimal = ZERO    # 合并: 两个方向各 1 份 -> 1 USDT
    rebate_usd: Decimal = ZERO        # 挂单返佣里直接发 USDT 的部分
    rebate_shares_usd: Decimal = ZERO  # 挂单返佣里发份额的部分, 按成交价折合 USDT(已含在持仓里)
    volume: Decimal = ZERO            # 成交额 = Σ 价格 × 份额
    fills: int = 0
    taker_fills: int = 0
    maker_fills: int = 0
    first_fill_at: Optional[dt.datetime] = None
    last_fill_at: Optional[dt.datetime] = None
    # 成交是否确定拉全了。补拉阶段才第一次见到的轮次无法确定, 一律当作未结算, 下次运行再算。
    complete: bool = True

    def __post_init__(self) -> None:
        for outcome in self.market.get("outcomes") or []:
            if outcome.get("indexSet") is None:
                continue
            index = int(outcome["indexSet"])
            self.shares.setdefault(index, ZERO)
            self.outcome_names.setdefault(index, str(outcome.get("name") or f"#{index}"))

    # -- 基本信息 ----------------------------------------------------------- #
    @property
    def market_id(self) -> int:
        return int(self.market["id"])

    @property
    def category_slug(self) -> str:
        return str(self.market.get("categorySlug") or "")

    @property
    def title(self) -> str:
        return str(self.market.get("title") or "")

    @property
    def start(self) -> Optional[dt.datetime]:
        return round_start_from_slug(self.category_slug)

    @property
    def anchor_time(self) -> Optional[dt.datetime]:
        """用来把这一轮归到哪一天: 优先用轮次开始时间, 拿不到时用首笔成交时间。"""
        return self.start or self.first_fill_at

    def update_market(self, market: Mapping[str, Any]) -> None:
        """换成更新的市场快照; 已经结算的快照不会被未结算的旧快照覆盖。"""
        if outcome_payouts(self.market) is not None and outcome_payouts(market) is None:
            return
        self.market = slim_market(market)
        self.__post_init__()

    # -- 记账 --------------------------------------------------------------- #
    def apply_fill(
        self,
        role: str,
        leg: Mapping[str, Any],
        when: dt.datetime,
        notional: Optional[Decimal] = None,
    ) -> None:
        """记一笔成交。leg 是成交事件里属于本账户的 taker 或某个 maker。

        notional 是这一腿的成交金额(USDT); 不给时按 价格 × 份额 计算。
        """
        shares = from_wei(leg.get("amount"))
        price = from_wei(leg.get("price"))
        outcome = leg.get("outcome") or {}
        index = int(outcome["indexSet"])
        self.shares.setdefault(index, ZERO)
        self.outcome_names.setdefault(index, str(outcome.get("name") or f"#{index}"))
        if notional is None:
            notional = shares * price
        elif shares > 0:
            price = notional / shares  # 真实均价, 下面给以份额扣的手续费折价用

        quote_type = str(leg.get("quoteType") or "").lower()
        if quote_type == "bid":      # 买入: 付 USDT, 得份额
            self.buy_cost += notional
            self.shares[index] += shares
        elif quote_type == "ask":    # 卖出: 交份额, 得 USDT
            self.sell_proceeds += notional
            self.shares[index] -= shares
        else:
            raise ValueError(f"未知的 quoteType: {leg.get('quoteType')!r}")

        fee = from_wei((leg.get("fee") or {}).get("amount"))
        if fee:
            if fee_token(leg) == "SHARES":   # 少到手一些份额
                self.shares[index] -= fee
                self.fee_shares_usd += fee * price
            else:                            # 少到手一些 USDT
                self.fee_collateral += fee

        self.volume += notional
        self.fills += 1
        if role == "taker":
            self.taker_fills += 1
        else:
            self.maker_fills += 1
        if self.first_fill_at is None or when < self.first_fill_at:
            self.first_fill_at = when
        if self.last_fill_at is None or when > self.last_fill_at:
            self.last_fill_at = when

    def apply_rebate(self, token: str, index: int, amount: Decimal, price: Decimal) -> None:
        """记一笔挂单返佣。发份额时计入 index 方向的持仓, 发 USDT 时计入现金。"""
        if token == "SHARES":
            self.shares[index] = self.shares.get(index, ZERO) + amount
            self.rebate_shares_usd += amount * price
        else:
            self.rebate_usd += amount

    def apply_split(self, amount: Decimal) -> None:
        self.split_cost += amount
        for index in self.shares:
            self.shares[index] += amount

    def apply_merge(self, amount: Decimal) -> None:
        self.merge_proceeds += amount
        for index in self.shares:
            self.shares[index] -= amount

    # -- 结果 --------------------------------------------------------------- #
    @property
    def payouts(self) -> Optional[Dict[int, Decimal]]:
        return outcome_payouts(self.market) if self.complete else None

    @property
    def settled(self) -> bool:
        return self.payouts is not None

    @property
    def result(self) -> str:
        payouts = self.payouts
        if payouts is None:
            return OPEN_LABEL
        winners = [index for index, value in payouts.items() if value > 0]
        if len(winners) == 1:
            return self.outcome_names.get(winners[0], f"#{winners[0]}")
        return TIE_LABEL

    @property
    def payout(self) -> Decimal:
        """结算回款: 持有份额 × 每份兑付。已赎回与未赎回的都算, 因为盈亏在结算时已确定。"""
        payouts = self.payouts
        if payouts is None:
            return ZERO
        return sum((qty * payouts.get(index, ZERO) for index, qty in self.shares.items()), ZERO)

    @property
    def fees(self) -> Decimal:
        return self.fee_collateral + self.fee_shares_usd

    @property
    def sell_net(self) -> Decimal:
        return self.sell_proceeds - self.fee_collateral

    @property
    def rebates(self) -> Decimal:
        return self.rebate_usd + self.rebate_shares_usd

    @property
    def cash_flow(self) -> Decimal:
        """结算之前的净现金流(通常为负, 即净投入)。"""
        return self.sell_net + self.merge_proceeds + self.rebate_usd - self.buy_cost - self.split_cost

    @property
    def pnl(self) -> Optional[Decimal]:
        return self.cash_flow + self.payout if self.settled else None

    @property
    def holdings_text(self) -> str:
        parts = [
            f"{self.outcome_names.get(index, f'#{index}')} {fmt_money(qty)}"
            for index, qty in sorted(self.shares.items())
            if abs(qty) >= DUST
        ]
        return " / ".join(parts) if parts else "-"

    @property
    def has_negative_shares(self) -> bool:
        return any(qty < -DUST for qty in self.shares.values())


class Ledger:
    """把一组地址的成交与拆分/合并, 累计成每一轮的盈亏。

    同一个 Ledger 里放多个地址时按"一个整体"来算: 账户之间互相成交的事件只处理
    一次, 但双方各自的那一腿都会记账。
    """

    def __init__(
        self,
        addresses: Iterable[str],
        series: Iterable[str],
        rebate_bps: Optional[Mapping[str, int]] = None,
    ) -> None:
        self.addresses = {a.lower() for a in addresses}
        self.series = set(series)
        # 每个系列的挂单返佣比例(占吃单手续费的万分比), 缺省为 0 即不计返佣
        self.rebate_bps = dict(rebate_bps or {})
        self.rounds: Dict[int, RoundPnl] = {}
        self.unhandled: List[str] = []
        self._seen_matches: Set[Tuple[Any, ...]] = set()
        self._seen_activity: Set[Tuple[Any, ...]] = set()

    def _round_for(self, market: Mapping[str, Any], trust_status: bool = True) -> RoundPnl:
        market_id = int(market["id"])
        current = self.rounds.get(market_id)
        if current is None:
            current = RoundPnl(slim_market(market), complete=trust_status)
            self.rounds[market_id] = current
        elif trust_status:
            current.update_market(market)
        return current

    def add_match(self, event: Mapping[str, Any], trust_status: bool = True) -> int:
        """处理一条成交事件, 返回记了几腿(0 表示与本账户或本系列无关, 或已处理过)。

        trust_status=False 用于补拉阶段: 只补记成交, 不采信事件里附带的市场结算状态。
        因为市场一旦在补拉过程中结算, 就无法保证它结算前的成交都已经拉到。
        """
        market = event.get("market") or {}
        if market.get("seriesSlug") not in self.series:
            return 0
        taker = event.get("taker") or {}
        makers = list(event.get("makers") or [])
        legs = [("taker", -1, taker)] + [("maker", position, maker) for position, maker in enumerate(makers)]
        # 一条事件描述整笔撮合交易, 里面有很多别人的挂单, 只取本账户签的那几腿。
        mine = [leg for leg in legs if str(leg[2].get("signer") or "").lower() in self.addresses]
        if not mine:
            return 0
        key = (
            event.get("transactionHash"),
            event.get("settlementId"),
            taker.get("hash"),
            event.get("executedAt"),
            event.get("amountFilled"),
        )
        if key in self._seen_matches:
            return 0
        self._seen_matches.add(key)

        current = self._round_for(market, trust_status)
        when = parse_time(event["executedAt"])
        rebate_rate = Decimal(self.rebate_bps.get(market.get("seriesSlug"), 0)) / BPS
        rebates: List[Tuple[Decimal, Decimal]] = []
        if rebate_rate > 0 and any(role == "maker" for role, _, _ in mine):
            rebates = maker_rebates(taker, makers, market.get("feeRateBps"), rebate_rate)
        for role, position, leg in mine:
            current.apply_fill(role, leg, when, taker_notional(taker, makers) if role == "taker" else None)
            if role == "maker" and rebates:
                amount, taker_price = rebates[position]
                if amount:
                    current.apply_rebate(fee_token(taker), int(taker["outcome"]["indexSet"]), amount, taker_price)
        return len(mine)

    def add_activity(self, owner: str, event: Mapping[str, Any], trust_status: bool = True) -> bool:
        """处理一条持仓变动事件。只有拆分/合并会影响盈亏。

        赎回(REDEEM)不用记: 结算回款已经按"持有份额 × 兑付"算过, 赎回只是把钱领走。
        trust_status 的含义同 add_match。
        """
        if owner.lower() not in self.addresses:
            return False
        market = event.get("market") or {}
        if market.get("seriesSlug") not in self.series:
            return False
        name = str(event.get("name") or "").upper()
        key = (
            owner.lower(),
            name,
            event.get("transactionHash"),
            market.get("id"),
            event.get("amountFilled"),
            event.get("createdAt"),
        )
        if key in self._seen_activity:
            return False
        self._seen_activity.add(key)

        if name not in ("SPLIT", "MERGE"):
            if name in ("REFUND", "CONVERT"):
                self.unhandled.append(
                    f"{name} 事件未计入盈亏: 市场 {market.get('id')} "
                    f"数量 {fmt_money(from_wei(event.get('amountFilled')))} 时间 {event.get('createdAt')}"
                )
            return False
        amount = from_wei(event.get("amountFilled"))
        current = self._round_for(market, trust_status)
        if name == "SPLIT":
            current.apply_split(amount)
        else:
            current.apply_merge(amount)
        return True

    def unsettled_market_ids(self) -> List[int]:
        return sorted(market_id for market_id, current in self.rounds.items() if not current.settled)

    def update_market(self, market: Mapping[str, Any]) -> None:
        current = self.rounds.get(int(market["id"]))
        if current is not None:
            current.update_market(market)


# --------------------------------------------------------------------------- #
# 按天汇总
# --------------------------------------------------------------------------- #
@dataclasses.dataclass
class DayStat:
    day: Optional[dt.date]            # None 表示合计行
    rounds: int = 0                   # 已结算的轮数
    wins: int = 0
    losses: int = 0
    flats: int = 0
    volume: Decimal = ZERO
    buy_cost: Decimal = ZERO
    sell_net: Decimal = ZERO
    split_cost: Decimal = ZERO
    merge_proceeds: Decimal = ZERO
    rebate_usd: Decimal = ZERO        # 挂单返佣: 发 USDT 的部分
    rebate_shares_usd: Decimal = ZERO  # 挂单返佣: 发份额的部分折合 USDT, 已体现在结算回款里
    payout: Decimal = ZERO
    fees: Decimal = ZERO
    pnl: Decimal = ZERO
    fills: int = 0
    open_rounds: int = 0              # 尚未结算的轮数, 不计入上面的盈亏
    open_cash_flow: Decimal = ZERO    # 未结算轮次的净现金流(负数 = 已投入)

    @property
    def win_rate(self) -> Optional[Decimal]:
        return Decimal(self.wins) / self.rounds if self.rounds else None

    @property
    def roi(self) -> Optional[Decimal]:
        """净盈亏 / 投入(买入 + 拆分)。"""
        invested = self.buy_cost + self.split_cost
        return self.pnl / invested if invested else None

    def add_round(self, current: RoundPnl) -> None:
        if not current.settled:
            self.open_rounds += 1
            self.open_cash_flow += current.cash_flow
            return
        pnl = current.pnl or ZERO
        self.rounds += 1
        if pnl > 0:
            self.wins += 1
        elif pnl < 0:
            self.losses += 1
        else:
            self.flats += 1
        self.volume += current.volume
        self.buy_cost += current.buy_cost
        self.sell_net += current.sell_net
        self.split_cost += current.split_cost
        self.merge_proceeds += current.merge_proceeds
        self.rebate_usd += current.rebate_usd
        self.rebate_shares_usd += current.rebate_shares_usd
        self.payout += current.payout
        self.fees += current.fees
        self.pnl += pnl
        self.fills += current.fills


def round_day(current: RoundPnl, tz: dt.tzinfo) -> Optional[dt.date]:
    anchor = current.anchor_time
    return anchor.astimezone(tz).date() if anchor else None


def select_rounds(
    rounds: Iterable[RoundPnl],
    tz: dt.tzinfo,
    start: Optional[dt.date] = None,
    end: Optional[dt.date] = None,
) -> List[RoundPnl]:
    """取出归属日期落在 [start, end] 内的轮次, 按时间排序。"""
    chosen = []
    for current in rounds:
        day = round_day(current, tz)
        if day is None:
            continue
        if (start is None or day >= start) and (end is None or day <= end):
            chosen.append(current)
    return sorted(chosen, key=lambda r: (r.anchor_time, r.market_id))


def daily_stats(rounds: Iterable[RoundPnl], tz: dt.tzinfo) -> List[DayStat]:
    days: Dict[dt.date, DayStat] = {}
    for current in rounds:
        day = round_day(current, tz)
        if day is None:
            continue
        days.setdefault(day, DayStat(day)).add_round(current)
    return [days[day] for day in sorted(days)]


def total_stats(rounds: Iterable[RoundPnl]) -> DayStat:
    total = DayStat(None)
    for current in rounds:
        total.add_round(current)
    return total


@dataclasses.dataclass
class Report:
    label: str
    addresses: List[str]
    rounds: List[RoundPnl]
    daily: List[DayStat]
    total: DayStat
    warnings: List[str]
    notes: List[str] = dataclasses.field(default_factory=list)


def build_report(
    label: str,
    ledger: Ledger,
    tz: dt.tzinfo,
    start: Optional[dt.date],
    end: Optional[dt.date],
) -> Report:
    rounds = select_rounds(ledger.rounds.values(), tz, start, end)
    warnings = list(ledger.unhandled)
    negative = [r for r in rounds if r.has_negative_shares]
    if negative:
        sample = ", ".join(r.category_slug or str(r.market_id) for r in negative[:3])
        warnings.append(
            f"有 {len(negative)} 轮算出的持仓为负(如 {sample}): 说明有份额来自统计范围之外"
            "(更早的成交或链上转入), 这几轮盈亏可能不准, 可调大 --lookback-hours 重试"
        )
    odd = [
        r for r in rounds
        if r.complete and not r.settled and str(r.market.get("status") or "").upper() in ("RESOLVED", "REMOVED")
    ]
    if odd:
        sample = ", ".join(r.category_slug or str(r.market_id) for r in odd[:3])
        warnings.append(f"有 {len(odd)} 轮已关闭但拿不到胜负结果(如 {sample}), 按未结算处理")
    return Report(label, sorted(ledger.addresses), rounds, daily_stats(rounds, tz), total_stats(rounds), warnings)


def verify_holdings(
    client: PredictClient,
    address: str,
    rounds: Sequence[RoundPnl],
    after_ms: Optional[int],
    tolerance: Decimal = DUST,
) -> Tuple[int, List[str]]:
    """用平台自己的记录核对算出的份额, 返回 (核对的方向数, 不一致的说明)。

    对每个已结算轮次的每个方向, 应当有:
        成交与返佣得到的份额 - 已赎回 - 已合并 + 已拆分 == 平台上的当前持仓
    成交、返佣是本脚本算的, 其余三项和当前持仓直接取自平台, 所以对得上就说明算得没错。
    """
    settled = {current.market_id: current for current in rounds if current.settled}
    if not settled:
        return 0, []
    moved: Dict[Tuple[int, int], Decimal] = {}  # (市场, 方向) -> 已经离开账户的份额
    for event in client.iter_activity(address, after_ms, None, ("REDEEM", "MERGE", "SPLIT")):
        market_id = (event.get("market") or {}).get("id")
        current = settled.get(market_id)
        if current is None:
            continue
        name = str(event.get("name") or "").upper()
        amount = from_wei(event.get("amountFilled"))
        if name == "REDEEM":
            indexes = [int((event.get("outcome") or {}).get("indexSet") or 0)]
        else:  # 拆分/合并同时作用于两个方向
            indexes = list(current.shares)
            if name == "SPLIT":
                amount = -amount
        for index in indexes:
            moved[(market_id, index)] = moved.get((market_id, index), ZERO) + amount

    held: Dict[Tuple[int, int], Decimal] = {}
    for position in client.iter_positions(address, sorted(settled)):
        key = (int(position["market"]["id"]), int(position["outcome"]["indexSet"]))
        held[key] = held.get(key, ZERO) + from_wei(position.get("amount"))

    checked = 0
    mismatches: List[str] = []
    for market_id, current in sorted(settled.items()):
        for index, quantity in sorted(current.shares.items()):
            # 账本里的持仓已含统计窗口内的拆分/合并, 先还原成只由成交和返佣得到的份额
            traded = quantity + current.merge_proceeds - current.split_cost
            expected = traded - moved.get((market_id, index), ZERO)
            actual = held.get((market_id, index), ZERO)
            checked += 1
            if actual == 0 and ZERO <= expected < HIDDEN_DUST:
                continue  # 卖剩的零头: 链上还在, 但平台的持仓接口不显示
            if abs(expected - actual) > tolerance:
                name = current.outcome_names.get(index, f"#{index}")
                mismatches.append(
                    f"{current.category_slug or market_id} {name}: 算出 {expected:.6f}, 平台 {actual:.6f}"
                )
    return checked, mismatches


# --------------------------------------------------------------------------- #
# 输出
# --------------------------------------------------------------------------- #
def fmt_money(value: Optional[Decimal], signed: bool = False) -> str:
    if value is None:
        return "-"
    amount = value.quantize(CENT, rounding=ROUND_HALF_UP)
    if amount == 0:
        amount = Decimal("0.00")  # 避免出现 -0.00
    return format(amount, "+,.2f") if signed and amount != 0 else format(amount, ",.2f")


def fmt_pct(value: Optional[Decimal]) -> str:
    if value is None:
        return "-"
    return f"{(value * 100).quantize(Decimal('0.1'), rounding=ROUND_HALF_UP)}%"


def display_width(text: str) -> int:
    """终端显示宽度: 中日韩全角字符占两格。"""
    return sum(2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1 for ch in text)


def render_table(
    headers: Sequence[str],
    rows: Sequence[Optional[Sequence[str]]],
    left: Sequence[int] = (0,),
) -> str:
    """对齐输出一张表。rows 里的 None 表示一条分隔线。"""
    widths = [display_width(h) for h in headers]
    for row in rows:
        for i, cell in enumerate(row or ()):
            widths[i] = max(widths[i], display_width(cell))

    def line(cells: Sequence[str]) -> str:
        parts = []
        for i, cell in enumerate(cells):
            gap = " " * (widths[i] - display_width(cell))
            parts.append(cell + gap if i in left else gap + cell)
        return "  ".join(parts).rstrip()

    rule = "  ".join("-" * w for w in widths)
    out = [line(headers), rule]
    for row in rows:
        out.append(rule if row is None else line(row))
    return "\n".join(out)


def _daily_row(
    stat: DayStat,
    label: str,
    cumulative: Optional[Decimal],
    with_split: bool,
    with_rebate: bool,
) -> List[str]:
    row = [
        label,
        str(stat.rounds),
        f"{stat.wins}/{stat.losses}/{stat.flats}",
        fmt_pct(stat.win_rate),
        fmt_money(stat.volume),
        fmt_money(stat.buy_cost),
        fmt_money(stat.sell_net),
    ]
    if with_split:
        row += [fmt_money(stat.split_cost), fmt_money(stat.merge_proceeds)]
    if with_rebate:
        row.append(fmt_money(stat.rebate_usd))
    row += [
        fmt_money(stat.payout),
        fmt_money(stat.fees),
        fmt_money(stat.pnl, signed=True),
        fmt_money(cumulative, signed=True) if cumulative is not None else "",
    ]
    return row


def render_daily(report: Report) -> str:
    with_split = bool(report.total.split_cost or report.total.merge_proceeds)
    with_rebate = bool(report.total.rebate_usd)
    headers = ["日期", "轮数", "胜/负/平", "胜率", "成交额", "买入", "卖出(净)"]
    if with_split:
        headers += ["拆分", "合并"]
    if with_rebate:
        headers.append("返佣")
    headers += ["结算回款", "手续费", "净盈亏", "累计盈亏"]

    rows: List[Optional[List[str]]] = []
    cumulative = ZERO
    for stat in report.daily:
        cumulative += stat.pnl
        label = stat.day.isoformat() if stat.day else ""
        rows.append(_daily_row(stat, label, cumulative, with_split, with_rebate))
    rows.append(None)
    rows.append(_daily_row(report.total, "合计", None, with_split, with_rebate))
    return render_table(headers, rows)


def render_detail(report: Report, tz: dt.tzinfo) -> str:
    # 支出 = 买入 + 拆分; 收回 = 卖出(扣手续费后) + 合并 + USDT 返佣; 盈亏 = 收回 + 结算回款 - 支出
    headers = ["开始时间", "结果", "支出", "收回", "结算回款", "手续费", "盈亏", "笔数", "结算时持仓"]
    rows = []
    for current in report.rounds:
        anchor = current.anchor_time
        rows.append([
            anchor.astimezone(tz).strftime("%m-%d %H:%M") if anchor else "-",
            current.result,
            fmt_money(current.buy_cost + current.split_cost),
            fmt_money(current.sell_net + current.merge_proceeds + current.rebate_usd),
            fmt_money(current.payout) if current.settled else "-",
            fmt_money(current.fees),
            fmt_money(current.pnl, signed=True),
            str(current.fills),
            current.holdings_text,
        ])
    return render_table(headers, rows, left=(0, 1, 8))


def render_report(report: Report, tz: dt.tzinfo, detail: bool) -> str:
    total = report.total
    lines = [f"== {report.label} =="]
    if not report.rounds:
        lines.append("统计区间内没有该系列市场的成交。")
    else:
        lines.append(render_daily(report))
        lines.append("")
        lines.append(
            f"已结算 {total.rounds} 轮: 盈利 {total.wins} / 亏损 {total.losses} / 持平 {total.flats}, "
            f"胜率 {fmt_pct(total.win_rate)}"
        )
        lines.append(
            f"净盈亏 {fmt_money(total.pnl, signed=True)} USDT, 手续费 {fmt_money(total.fees)} USDT, "
            f"成交额 {fmt_money(total.volume)} USDT, 收益率 {fmt_pct(total.roi)}(净盈亏 ÷ 投入)"
        )
        if total.rebate_usd or total.rebate_shares_usd:
            lines.append(
                f"挂单返佣: USDT {fmt_money(total.rebate_usd)}, 份额折合 {fmt_money(total.rebate_shares_usd)} USDT"
                "(份额返佣已体现在结算回款里)"
            )
        if total.open_rounds:
            lines.append(
                f"另有 {total.open_rounds} 轮尚未结算, 未计入盈亏: 净现金流 "
                f"{fmt_money(total.open_cash_flow, signed=True)} USDT"
            )
        if detail:
            lines += ["", "逐轮明细:", render_detail(report, tz)]
    lines.extend(report.notes)
    for warning in report.warnings:
        lines.append(f"[注意] {warning}")
    return "\n".join(lines)


def _num(value: Optional[Decimal]) -> Optional[float]:
    return None if value is None else float(round(value, 8))


def day_to_dict(stat: DayStat) -> Dict[str, Any]:
    return {
        "date": stat.day.isoformat() if stat.day else None,
        "rounds": stat.rounds,
        "wins": stat.wins,
        "losses": stat.losses,
        "flats": stat.flats,
        "winRate": _num(stat.win_rate),
        "fills": stat.fills,
        "volume": _num(stat.volume),
        "buyCost": _num(stat.buy_cost),
        "sellNet": _num(stat.sell_net),
        "splitCost": _num(stat.split_cost),
        "mergeProceeds": _num(stat.merge_proceeds),
        "rebateUsd": _num(stat.rebate_usd),
        "rebateSharesUsd": _num(stat.rebate_shares_usd),
        "payout": _num(stat.payout),
        "fees": _num(stat.fees),
        "pnl": _num(stat.pnl),
        "roi": _num(stat.roi),
        "openRounds": stat.open_rounds,
        "openCashFlow": _num(stat.open_cash_flow),
    }


def round_to_dict(current: RoundPnl, tz: dt.tzinfo) -> Dict[str, Any]:
    anchor = current.anchor_time
    return {
        "date": anchor.astimezone(tz).date().isoformat() if anchor else None,
        "start": current.start.isoformat() if current.start else None,
        "marketId": current.market_id,
        "categorySlug": current.category_slug,
        "title": current.title,
        "status": current.market.get("status"),
        "settled": current.settled,
        "result": current.result,
        "startPrice": current.market.get("startPrice"),
        "endPrice": current.market.get("endPrice"),
        "fills": current.fills,
        "takerFills": current.taker_fills,
        "makerFills": current.maker_fills,
        "volume": _num(current.volume),
        "buyCost": _num(current.buy_cost),
        "sellProceeds": _num(current.sell_proceeds),
        "feeCollateral": _num(current.fee_collateral),
        "feeSharesUsd": _num(current.fee_shares_usd),
        "splitCost": _num(current.split_cost),
        "mergeProceeds": _num(current.merge_proceeds),
        "rebateUsd": _num(current.rebate_usd),
        "rebateSharesUsd": _num(current.rebate_shares_usd),
        "payout": _num(current.payout) if current.settled else None,
        "pnl": _num(current.pnl),
        "holdings": {
            current.outcome_names.get(index, str(index)): _num(qty) for index, qty in sorted(current.shares.items())
        },
    }


def report_to_dict(report: Report, tz: dt.tzinfo, detail: bool) -> Dict[str, Any]:
    data: Dict[str, Any] = {
        "label": report.label,
        "addresses": report.addresses,
        "total": day_to_dict(report.total),
        "daily": [day_to_dict(stat) for stat in report.daily],
        "notes": report.notes,
        "warnings": report.warnings,
    }
    if detail:
        data["rounds"] = [round_to_dict(current, tz) for current in report.rounds]
    return data


def write_daily_csv(path: str, reports: Sequence[Report]) -> None:
    fields = ["account"] + list(day_to_dict(DayStat(None)).keys())
    with open(path, "w", newline="", encoding="utf-8-sig") as handle:  # 带 BOM, Excel 打开中文不乱码
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        for report in reports:
            for stat in report.daily:
                writer.writerow({"account": report.label, **day_to_dict(stat)})


def write_detail_csv(path: str, reports: Sequence[Report], tz: dt.tzinfo) -> None:
    rows = [
        {"account": report.label, **{k: (json.dumps(v, ensure_ascii=False) if isinstance(v, dict) else v)
                                     for k, v in round_to_dict(current, tz).items()}}
        for report in reports
        for current in report.rounds
    ]
    fields = ["account"] + list(round_to_dict(RoundPnl({"id": 0}), tz).keys())
    with open(path, "w", newline="", encoding="utf-8-sig") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)


# --------------------------------------------------------------------------- #
# 命令行
# --------------------------------------------------------------------------- #
def load_dotenv(path: str = ".env") -> None:
    """读取当前目录下的 .env(KEY=VALUE), 不覆盖已有的环境变量。"""
    try:
        with open(path, encoding="utf-8") as handle:
            lines = handle.readlines()
    except OSError:
        return
    for raw in lines:
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        key = key.strip()
        if key.startswith("export "):
            key = key[len("export "):].strip()
        value = value.strip().strip("'\"")
        if key and key not in os.environ:
            os.environ[key] = value


def parse_date(text: str) -> dt.date:
    try:
        return dt.date.fromisoformat(text.strip())
    except ValueError:
        raise ValueError(f"日期格式应为 YYYY-MM-DD: {text!r}") from None


def resolve_range(
    today: dt.date,
    days: int = DEFAULT_DAYS,
    start: Optional[str] = None,
    end: Optional[str] = None,
    everything: bool = False,
) -> Tuple[Optional[dt.date], Optional[dt.date]]:
    """算出统计的起止日期(含两端)。everything 为真时不设下限。"""
    if everything:
        return None, (parse_date(end) if end else None)
    if days < 1:
        raise ValueError("--days 至少为 1")
    end_day = parse_date(end) if end else today
    start_day = parse_date(start) if start else end_day - dt.timedelta(days=days - 1)
    if start_day > end_day:
        raise ValueError(f"开始日期 {start_day} 晚于结束日期 {end_day}")
    return start_day, end_day


def fetch_window(
    start: Optional[dt.date],
    end: Optional[dt.date],
    tz: dt.tzinfo,
    lookback_hours: float,
    grace_hours: float,
) -> Tuple[Optional[int], Optional[int]]:
    """把日期区间换成拉取成交用的毫秒时间窗(接口两端都是开区间)。"""
    after_ms = before_ms = None
    if start is not None:
        after_ms = to_ms(day_start(start, tz) - dt.timedelta(hours=lookback_hours)) - 1
    if end is not None:
        before_ms = to_ms(day_start(end + dt.timedelta(days=1), tz) + dt.timedelta(hours=grace_hours))
    return after_ms, before_ms


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="predict_pnl.py",
        description="统计 Predict.fun 账户在 BTC 5 分钟涨跌市场的每日盈亏。",
        epilog="API Key 从环境变量 PREDICT_API_KEY 读取(也可写在当前目录的 .env 里)。",
    )
    parser.add_argument("-a", "--address", action="append", default=[], metavar="0x...",
                        help="Predict 账户地址, 可重复或用逗号分隔多个; 缺省读 PREDICT_ADDRESS")
    parser.add_argument("--days", type=int, default=DEFAULT_DAYS,
                        help=f"统计最近 N 天(含今天), 默认 {DEFAULT_DAYS}")
    parser.add_argument("--start", metavar="YYYY-MM-DD", help="开始日期(含)")
    parser.add_argument("--end", metavar="YYYY-MM-DD", help="结束日期(含), 默认今天")
    parser.add_argument("--all", action="store_true", help="统计全部历史(成交多的账户会比较慢)")
    parser.add_argument("--tz", default=os.environ.get("PREDICT_TZ", DEFAULT_TZ),
                        help=f"按哪个时区划分每一天, 默认 {DEFAULT_TZ}; 也可写 UTC、UTC+8")
    parser.add_argument("--series", default=DEFAULT_SERIES,
                        help=f"市场系列, 默认 {DEFAULT_SERIES}; 可用逗号分隔多个, 如 btc-updown-5m,eth-updown-5m")
    parser.add_argument("--detail", action="store_true", help="同时输出逐轮明细")
    parser.add_argument("--csv", metavar="FILE", help="把每日汇总写入 CSV")
    parser.add_argument("--detail-csv", metavar="FILE", help="把逐轮明细写入 CSV")
    parser.add_argument("--json", action="store_true", help="以 JSON 输出(加 --detail 时包含逐轮明细)")
    parser.add_argument("--api-key", help="API Key; 建议改用环境变量 PREDICT_API_KEY, 避免留在命令历史里")
    parser.add_argument("--testnet", action="store_true", help="使用测试网(不需要 API Key)")
    parser.add_argument("--base-url", help="自定义接口地址")
    parser.add_argument("--lookback-hours", type=float, default=DEFAULT_LOOKBACK_HOURS,
                        help=f"开始日期之前多拉多少小时的成交, 默认 {DEFAULT_LOOKBACK_HOURS}")
    parser.add_argument("--maker-rebate-bps", type=int, metavar="BPS",
                        help="挂单返佣占吃单手续费的万分比; 默认从接口读取(目前为 2500 即 25%%), 填 0 则不计返佣")
    parser.add_argument("--verify", action="store_true",
                        help="用平台的持仓和赎回记录核对算出的份额(会多几次请求)")
    parser.add_argument("--quiet", action="store_true", help="不显示拉取进度")
    return parser


def run(args: argparse.Namespace, client: Optional[PredictClient] = None, now: Optional[dt.datetime] = None) -> int:
    def log(message: str) -> None:
        if not args.quiet:
            print(message, file=sys.stderr, flush=True)

    tz = resolve_tz(args.tz)
    addresses = parse_addresses(args.address or [os.environ.get("PREDICT_ADDRESS", "")])
    if not addresses:
        raise ValueError("请用 --address 指定 Predict 账户地址(或设置环境变量 PREDICT_ADDRESS)")
    series = [s.strip() for s in args.series.split(",") if s.strip()]
    if not series:
        raise ValueError("--series 不能为空")

    fixed_now = now  # 测试时传入固定时间; 正常运行用真实时钟
    clock: Callable[[], dt.datetime] = lambda: fixed_now or dt.datetime.now(dt.timezone.utc)
    now = clock()
    start, end = resolve_range(now.astimezone(tz).date(), args.days, args.start, args.end, args.all)
    after_ms, before_ms = fetch_window(start, end, tz, args.lookback_hours, DEFAULT_GRACE_HOURS)

    if client is None:
        base_url = args.base_url or (TESTNET_URL if args.testnet else MAINNET_URL)
        api_key = args.api_key or os.environ.get("PREDICT_API_KEY")
        if not api_key and base_url == MAINNET_URL:
            raise ValueError(
                "缺少 API Key: 请设置环境变量 PREDICT_API_KEY(在 https://developers.predict.fun 申请)"
            )
        client = PredictClient(base_url, api_key)

    rebate_bps: Dict[str, int] = {}
    for slug in series:
        if args.maker_rebate_bps is not None:
            rebate_bps[slug] = args.maker_rebate_bps
            continue
        try:
            found = client.get_maker_rebate_bps(slug)
        except ApiError as exc:
            if exc.status == 404:
                raise ValueError(f"找不到市场系列 {slug!r}(BTC 5 分钟是 {DEFAULT_SERIES})") from exc
            raise
        if found is None:
            log(f"[注意] 查不到 {slug} 的挂单返佣比例, 按 0 处理; 可用 --maker-rebate-bps 指定")
        rebate_bps[slug] = found or 0

    ledgers = {address: Ledger([address], series, rebate_bps) for address in addresses}
    combined = Ledger(addresses, series, rebate_bps) if len(addresses) > 1 else None
    all_ledgers = list(ledgers.values()) + ([combined] if combined else [])
    labels: Dict[str, str] = {}
    fetch_started: Dict[str, int] = {}

    def targets_of(address: str) -> List[Ledger]:
        return [ledgers[address]] + ([combined] if combined else [])

    for address in addresses:
        labels[address] = address
        try:
            name = client.get_account(address).get("name")
            if name:
                labels[address] = f"{address} ({name})"
        except ApiError as exc:
            if exc.status == 404:
                log(f"[注意] {address} 在 Predict 上查不到账户。网页端用户请填 Predict 账户地址"
                    "(在 https://predict.fun/portfolio 页面可以看到), 不是登录用的钱包地址, "
                    "也不是跨链充值用的 Global Deposit Address。")
            elif exc.status in (401, 403):
                raise

        targets = targets_of(address)
        counter = {"events": 0, "legs": 0}

        def on_page(page: int, size: int, _address: str = address) -> None:
            log(f"  {_address[:10]}… 成交记录第 {page} 页, 本页 {size} 条")

        fetch_started[address] = to_ms(clock())
        for event in client.iter_matches(address, after_ms, before_ms, on_page):
            counter["events"] += 1
            counter["legs"] += targets[0].add_match(event)
            for extra in targets[1:]:
                extra.add_match(event)
        for event in client.iter_activity(address, after_ms, before_ms):
            for target in targets:
                target.add_activity(address, event)
        log(f"  {address[:10]}… 共 {counter['events']} 条成交事件, 记入 {'/'.join(series)} 成交 {counter['legs']} 笔")

    # 成交里附带的市场状态可能是结算前的快照: 对已经开始但还没结算的轮次再查一次最新状态。
    # 还没开始的轮次(每轮提前约一天就能交易)不可能已结算, 不用查。
    refresh_time = clock()
    pending: Dict[int, Optional[dt.datetime]] = {}
    for ledger in all_ledgers:
        for market_id in ledger.unsettled_market_ids():
            round_start = ledger.rounds[market_id].start
            if round_start is None or round_start <= refresh_time:
                pending[market_id] = round_start
    epoch = dt.datetime.fromtimestamp(0, dt.timezone.utc)
    newest_first = sorted(pending, key=lambda market_id: (pending[market_id] or epoch, market_id), reverse=True)
    skipped = max(len(newest_first) - MAX_MARKET_REFRESH, 0)
    for market_id in newest_first[:MAX_MARKET_REFRESH]:
        try:
            market = client.get_market(market_id)
        except ApiError as exc:
            log(f"[注意] 查询市场 {market_id} 的最新状态失败: {exc}")
            continue
        for ledger in all_ledgers:
            ledger.update_market(market)

    # 补拉: 上面拉成交要花一段时间, 这期间进来的新成交(排在列表最前面)会被漏掉, 而它们所在的
    # 轮次可能刚刚被上一步标成"已结算"。这里把每个地址开始拉取之后的成交再拉一遍补齐,
    # 并且不再采信这一遍里的结算状态, 这样凡是算作已结算的轮次, 成交一定是完整的。
    for address in addresses:
        since = fetch_started[address] - TOPUP_OVERLAP_MS
        if after_ms is not None:
            since = max(since, after_ms)
        if before_ms is not None and since >= before_ms - 1:
            continue  # 统计区间早已结束, 不会再有新成交
        added = 0
        for event in client.iter_matches(address, since, before_ms):
            legs = [target.add_match(event, trust_status=False) for target in targets_of(address)]
            added += legs[0]
        for event in client.iter_activity(address, since, before_ms):
            for target in targets_of(address):
                target.add_activity(address, event, trust_status=False)
        if added:
            log(f"  {address[:10]}… 补拉到拉取期间新增的 {added} 笔成交")

    reports = [build_report(labels[address], ledgers[address], tz, start, end) for address in addresses]
    if combined:
        reports.append(build_report(f"合计({len(addresses)} 个账户)", combined, tz, start, end))
    if skipped:
        for report in reports:
            report.warnings.append(f"未结算的轮次过多, 有 {skipped} 轮没有刷新最新状态")
    if args.verify:
        for address, report in zip(addresses, reports):
            checked, mismatches = verify_holdings(client, address, report.rounds, after_ms)
            if mismatches:
                report.warnings.append(
                    f"持仓核对: {checked} 个方向里有 {len(mismatches)} 个与平台不一致(盈亏可能有偏差), 例如 "
                    + "; ".join(mismatches[:3])
                )
            else:
                report.notes.append(f"持仓核对: 已结算轮次的 {checked} 个方向, 算出的份额与平台记录全部一致")

    if args.csv:
        write_daily_csv(args.csv, reports)
        log(f"每日汇总已写入 {args.csv}")
    if args.detail_csv:
        write_detail_csv(args.detail_csv, reports, tz)
        log(f"逐轮明细已写入 {args.detail_csv}")

    range_text = f"{start.isoformat() if start else '最早'} ~ {end.isoformat() if end else '现在'}"
    if args.json:
        print(json.dumps({
            "generatedAt": now.astimezone(dt.timezone.utc).isoformat().replace("+00:00", "Z"),
            "timezone": tz_label(tz),
            "series": series,
            "range": {"start": start.isoformat() if start else None, "end": end.isoformat() if end else None},
            "reports": [report_to_dict(report, tz, args.detail) for report in reports],
        }, ensure_ascii=False, indent=2))
    else:
        print(f"Predict.fun {' + '.join(series)} 每日盈亏(单位 USDT)")
        print(f"统计区间: {range_text}   时区: {tz_label(tz)}   按每轮开始时间归属日期")
        for report in reports:
            print()
            print(render_report(report, tz, args.detail))
    return 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    for stream in (sys.stdout, sys.stderr):  # 终端编码不支持某些字符时用 ? 代替, 而不是报错退出
        try:
            stream.reconfigure(errors="replace")  # type: ignore[union-attr]
        except (AttributeError, ValueError):
            pass
    load_dotenv()
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return run(args)
    except ValueError as exc:
        print(f"错误: {exc}", file=sys.stderr)
        return 2
    except ApiError as exc:
        print(f"接口错误: {exc}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("已中断", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
