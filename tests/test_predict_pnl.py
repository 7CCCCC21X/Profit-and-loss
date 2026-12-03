# -*- coding: utf-8 -*-
"""predict_pnl.py 的单元测试。全部使用虚构的地址和数据, 不访问网络。

运行:  python3 -m unittest discover -s tests -v
"""

import contextlib
import csv
import datetime as dt
import gzip
import io
import json
import os
import sys
import tempfile
import unittest
import urllib.error
from decimal import Decimal as D

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import predict_pnl as pp  # noqa: E402

UTC = dt.timezone.utc
CST = dt.timezone(dt.timedelta(hours=8), "UTC+08:00")

# 虚构地址
ME = "0x" + "a1" * 20
ME2 = "0x" + "b2" * 20
OTHER = "0x" + "c3" * 20
OTHER2 = "0x" + "d4" * 20

SERIES = "btc-updown-5m"
# 2026-12-02 16:00:00 UTC = 北京时间 12 月 3 日 00:00
MIDNIGHT = int(dt.datetime(2026, 12, 2, 16, 0, tzinfo=UTC).timestamp())
UP, DOWN = 1, 2
_counter = iter(range(1, 10 ** 9))


def wei(value) -> str:
    return str(int(D(str(value)) * 10 ** 18))


def make_market(market_id=1001, start=MIDNIGHT, winner=None, series=SERIES, fee_bps=200, status=None):
    """winner: None(未结算) / "Up" / "Down" / "tie"。"""
    states = {None: (None, None), "Up": ("WON", "LOST"), "Down": ("LOST", "WON"), "tie": ("WON", "WON")}[winner]
    return {
        "id": market_id,
        "title": "BTC Up or Down",
        "status": status or ("RESOLVED" if winner else "REGISTERED"),
        "categorySlug": f"{series}-{start}",
        "seriesSlug": series,
        "feeRateBps": fee_bps,
        "outcomes": [
            {"name": "Up", "indexSet": UP, "status": states[0]},
            {"name": "Down", "indexSet": DOWN, "status": states[1]},
        ],
        "variantData": {"startPrice": 100000.5, "endPrice": 100100.5},
        "description": "x" * 50,  # 接口里还有很多用不到的字段
    }


def leg(signer, side, outcome, amount, price, fee=0, fee_type=None):
    return {
        "quoteType": "Bid" if side == "buy" else "Ask",
        "amount": wei(amount),
        "price": wei(price),
        "outcome": {"name": "Up" if outcome == UP else "Down", "indexSet": outcome, "status": None},
        "signer": signer,
        "hash": f"0xhash{next(_counter)}",
        "fee": {"amount": wei(fee), "type": fee_type or ("SHARES" if side == "buy" else "COLLATERAL")},
    }


def make_match(market, taker, makers, at="2026-12-02T16:01:00.000Z"):
    serial = next(_counter)
    return {
        "market": market,
        "taker": taker,
        "makers": makers,
        "amountFilled": taker["amount"],
        "priceExecuted": taker["price"],
        "transactionHash": f"0xtx{serial}",
        "settlementId": str(serial),
        "executedAt": at,
    }


def make_activity(name, market, amount, outcome=None, at="2026-12-02T16:02:00.000Z", price=1):
    return {
        "name": name,
        "createdAt": at,
        "transactionHash": f"0xact{next(_counter)}",
        "amountFilled": wei(amount),
        "priceExecuted": wei(price),
        "order": None,
        "market": market,
        "outcome": None if outcome is None else {"name": "Up" if outcome == UP else "Down", "indexSet": outcome},
    }


def taker_buy(market, signer, outcome, amount, price, rate="0.02", maker=OTHER, **kwargs):
    """吃单买入: 手续费以份额扣, 对手是同方向的卖单。"""
    price_d = D(str(price))
    fee = D(rate) * min(price_d, 1 - price_d) * D(str(amount)) / price_d
    return make_match(
        market,
        leg(signer, "buy", outcome, amount, price, fee),
        [leg(maker, "sell", outcome, amount, price)],
        **kwargs,
    )


def new_ledger(addresses=(ME,), rebate_bps=2500):
    return pp.Ledger(list(addresses), [SERIES], {SERIES: rebate_bps})


class ParsingTests(unittest.TestCase):
    def test_from_wei(self):
        self.assertEqual(pp.from_wei("1500000000000000000"), D("1.5"))
        self.assertEqual(pp.from_wei(None), 0)
        self.assertEqual(pp.from_wei(""), 0)

    def test_parse_time(self):
        expected = dt.datetime(2026, 12, 3, 2, 14, 52, tzinfo=UTC)
        self.assertEqual(pp.parse_time("2026-12-03T02:14:52.000Z"), expected)
        self.assertEqual(pp.parse_time("2026-12-03T02:14:52Z"), expected)
        self.assertEqual(pp.parse_time("2026-12-03T10:14:52+08:00"), expected)
        self.assertEqual(pp.parse_time("2026-12-03 02:14:52"), expected)
        self.assertEqual(pp.parse_time("2026-12-03T02:14:52.250Z").microsecond, 250000)
        with self.assertRaises(ValueError):
            pp.parse_time("yesterday")

    def test_round_start_from_slug(self):
        self.assertEqual(
            pp.round_start_from_slug(f"btc-updown-5m-{MIDNIGHT}"),
            dt.datetime(2026, 12, 2, 16, 0, tzinfo=UTC),
        )
        self.assertIsNone(pp.round_start_from_slug("btc-updown-5m"))
        self.assertIsNone(pp.round_start_from_slug("some-market-123"))
        self.assertIsNone(pp.round_start_from_slug("some-market-1000000000"))  # 2001 年, 不是轮次时间
        self.assertIsNone(pp.round_start_from_slug(None))

    def test_resolve_tz(self):
        self.assertEqual(pp.resolve_tz("UTC"), UTC)
        for text in ("UTC+8", "+08:00", "utc+08", "GMT+8"):
            self.assertEqual(pp.resolve_tz(text).utcoffset(None), dt.timedelta(hours=8), text)
        self.assertEqual(pp.resolve_tz("-0530").utcoffset(None), -dt.timedelta(hours=5, minutes=30))
        moment = dt.datetime(2026, 12, 3, tzinfo=UTC)
        self.assertEqual(moment.astimezone(pp.resolve_tz("Asia/Shanghai")).utcoffset(), dt.timedelta(hours=8))
        with self.assertRaises(ValueError):
            pp.resolve_tz("Mars/Olympus")
        with self.assertRaises(ValueError):
            pp.resolve_tz("UTC+20")

    def test_parse_addresses(self):
        self.assertEqual(pp.parse_addresses([f"{ME},{ME2}", ME.upper().replace("0X", "0x"), f" {OTHER} "]),
                         [ME, ME2, OTHER])
        self.assertEqual(pp.parse_addresses(["", None]), [])
        with self.assertRaises(ValueError):
            pp.parse_addresses(["0x1234"])

    def test_outcome_payouts(self):
        self.assertIsNone(pp.outcome_payouts(make_market()))
        self.assertEqual(pp.outcome_payouts(make_market(winner="Up")), {UP: 1, DOWN: 0})
        self.assertEqual(pp.outcome_payouts(make_market(winner="Down")), {UP: 0, DOWN: 1})
        # 平局: 接口把两个方向都标成 WON, 实际每份各兑 0.5
        self.assertEqual(pp.outcome_payouts(make_market(winner="tie")), {UP: D("0.5"), DOWN: D("0.5")})
        # 状态是 RESOLVED 但没有胜出方向 -> 无法结算
        self.assertIsNone(pp.outcome_payouts(make_market(status="RESOLVED")))
        # 有胜出方向但状态还不是 RESOLVED -> 不算结算
        self.assertIsNone(pp.outcome_payouts(make_market(winner="Up", status="PRICE_PROPOSED")))

    def test_slim_market_is_idempotent(self):
        slim = pp.slim_market(make_market(winner="Up"))
        self.assertNotIn("description", slim)
        self.assertEqual(slim["startPrice"], 100000.5)
        self.assertEqual(pp.slim_market(slim), slim)


class FillTests(unittest.TestCase):
    def test_taker_buy_pays_fee_in_shares_and_wins(self):
        ledger = new_ledger()
        # 买 100 份 Up @0.50, 手续费 2% × 0.5 × 100 ÷ 0.5 = 2 份
        self.assertEqual(ledger.add_match(taker_buy(make_market(winner="Up"), ME, UP, 100, "0.5")), 1)
        current = ledger.rounds[1001]
        self.assertEqual(current.buy_cost, 50)
        self.assertEqual(current.shares[UP], 98)
        self.assertEqual(current.fees, 1)          # 2 份 × 0.5
        self.assertEqual(current.payout, 98)
        self.assertEqual(current.pnl, 48)
        self.assertEqual(current.result, "Up")
        self.assertEqual((current.fills, current.taker_fills, current.maker_fills), (1, 1, 0))

    def test_taker_buy_loses(self):
        ledger = new_ledger()
        ledger.add_match(taker_buy(make_market(winner="Down"), ME, UP, 100, "0.5"))
        self.assertEqual(ledger.rounds[1001].pnl, -50)
        self.assertEqual(ledger.rounds[1001].payout, 0)

    def test_taker_sell_pays_fee_in_usdt(self):
        ledger = new_ledger()
        market = make_market(winner="Down")
        # 先挂单买入 100 份 Up @0.40(挂单无手续费), 再吃单卖出 @0.60, 手续费 2% × 0.4 × 100 = 0.8 USDT
        ledger.add_match(make_match(market, leg(OTHER, "sell", UP, 100, "0.4", "0.8"), [leg(ME, "buy", UP, 100, "0.4")]))
        ledger.add_match(make_match(market, leg(ME, "sell", UP, 100, "0.6", "0.8"), [leg(OTHER, "buy", UP, 100, "0.6")]))
        current = ledger.rounds[1001]
        self.assertEqual(current.shares[UP], 0)
        self.assertEqual(current.sell_proceeds, 60)
        self.assertEqual(current.sell_net, D("59.2"))
        self.assertEqual(current.fee_collateral, D("0.8"))
        # 对手卖出时给的返佣是 USDT: 25% × 0.8 = 0.2
        self.assertEqual(current.rebate_usd, D("0.2"))
        self.assertEqual(current.pnl, D("59.2") + D("0.2") - 40)
        self.assertEqual(current.volume, 100)

    def test_taker_cost_is_summed_from_maker_fills(self):
        ledger = new_ledger()
        # 一笔买入吃到两个价位: 20 份 @0.62(同方向卖单) + 80 份 @0.61(互补方向的买单, 挂单价 0.39)。
        # 接口给的均价在这种情况下不可靠(这里故意写成 0.6105), 实际花费要按挂单逐笔加总。
        fee = D("0.02") * D("0.388") * 100 / D("0.612")
        event = make_match(
            make_market(winner="Up"),
            leg(ME, "buy", UP, 100, "0.6105", fee),
            [leg(OTHER, "sell", UP, 20, "0.62"), leg(OTHER2, "buy", DOWN, 80, "0.39")],
        )
        self.assertEqual(pp.taker_notional(event["taker"], event["makers"]), D("61.2"))
        ledger.add_match(event)
        current = ledger.rounds[1001]
        self.assertEqual(current.buy_cost, D("61.2"))
        self.assertEqual(current.volume, D("61.2"))
        self.assertAlmostEqual(current.fees, D("0.02") * D("0.388") * 100, places=15)   # 份额手续费按真实均价折价
        self.assertAlmostEqual(current.pnl, 100 - fee - D("61.2"), places=15)
        # 挂单明细缺失或数量对不上时, 退回使用均价
        self.assertIsNone(pp.taker_notional(event["taker"], []))
        self.assertIsNone(pp.taker_notional(event["taker"], event["makers"][:1]))
        fallback = new_ledger()
        event2 = make_match(make_market(), leg(ME, "sell", UP, 100, "0.5", 1), [leg(OTHER, "buy", UP, 60, "0.5")])
        fallback.add_match(event2)
        self.assertEqual(fallback.rounds[1001].sell_proceeds, 50)

    def test_only_own_legs_are_counted(self):
        ledger = new_ledger(rebate_bps=0)
        event = make_match(
            make_market(winner="Up"),
            leg(OTHER, "buy", UP, 300, "0.5", 6),
            [leg(OTHER2, "sell", UP, 100, "0.5"), leg(ME, "sell", UP, 150, "0.5"), leg(ME, "buy", DOWN, 50, "0.5")],
        )
        self.assertEqual(ledger.add_match(event), 2)
        current = ledger.rounds[1001]
        self.assertEqual(current.shares, {UP: -150, DOWN: 50})
        self.assertEqual(current.maker_fills, 2)
        self.assertEqual(current.fees, 0)
        self.assertTrue(current.has_negative_shares)

    def test_unrelated_event_and_other_series_are_ignored(self):
        ledger = new_ledger()
        self.assertEqual(ledger.add_match(taker_buy(make_market(), OTHER, UP, 10, "0.5", maker=OTHER2)), 0)
        self.assertEqual(ledger.add_match(taker_buy(make_market(series="eth-updown-5m"), ME, UP, 10, "0.5")), 0)
        self.assertEqual(ledger.add_match(taker_buy(make_market(series=None), ME, UP, 10, "0.5")), 0)
        self.assertEqual(ledger.rounds, {})

    def test_duplicate_events_are_counted_once(self):
        ledger = new_ledger()
        event = taker_buy(make_market(winner="Up"), ME, UP, 100, "0.5")
        self.assertEqual(ledger.add_match(event), 1)
        self.assertEqual(ledger.add_match(json.loads(json.dumps(event))), 0)
        self.assertEqual(ledger.rounds[1001].fills, 1)

    def test_address_match_is_case_insensitive(self):
        ledger = new_ledger([ME.upper().replace("0X", "0x")])
        self.assertEqual(ledger.add_match(taker_buy(make_market(), ME, UP, 10, "0.5")), 1)

    def test_unknown_quote_type_raises(self):
        ledger = new_ledger()
        event = taker_buy(make_market(), ME, UP, 10, "0.5")
        event["taker"]["quoteType"] = "Hold"
        with self.assertRaises(ValueError):
            ledger.add_match(event)

    def test_tie_pays_half_per_share(self):
        ledger = new_ledger()
        ledger.add_match(taker_buy(make_market(winner="tie"), ME, UP, 100, "0.5"))
        current = ledger.rounds[1001]
        self.assertEqual(current.result, pp.TIE_LABEL)
        self.assertEqual(current.payout, 49)       # 98 份 × 0.5
        self.assertEqual(current.pnl, -1)


class RebateTests(unittest.TestCase):
    def test_share_rebate_goes_to_takers_outcome(self):
        ledger = new_ledger()
        # 对方吃单买 100 份 Up @0.60: 我挂的是买 Down @0.40(互补撮合)40 份, 别人卖 Up @0.60 共 60 份
        fee = D("0.02") * D("0.4") * 100 / D("0.6")
        event = make_match(
            make_market(winner="Up"),
            leg(OTHER, "buy", UP, 100, "0.6", fee),
            [leg(ME, "buy", DOWN, 40, "0.4"), leg(OTHER2, "sell", UP, 60, "0.6")],
        )
        ledger.add_match(event)
        current = ledger.rounds[1001]
        rebate = D("0.25") * D("0.02") * D("0.4") * 40 / D("0.6")   # 以 Up 份额发放
        self.assertEqual(current.shares[DOWN], 40)
        self.assertAlmostEqual(current.shares[UP], rebate, places=15)
        self.assertAlmostEqual(current.rebate_shares_usd, rebate * D("0.6"), places=15)
        self.assertEqual(current.rebate_usd, 0)
        # Up 胜出: 40 份 Down 归零, 只剩返佣的那点 Up
        self.assertAlmostEqual(current.pnl, rebate - 16, places=15)

    def test_usdt_rebate_when_taker_sells(self):
        ledger = new_ledger()
        event = make_match(
            make_market(winner="Up"),
            leg(OTHER, "sell", UP, 100, "0.3", "0.6"),      # 2% × 0.3 × 100
            [leg(ME, "buy", UP, 100, "0.3")],
        )
        ledger.add_match(event)
        current = ledger.rounds[1001]
        self.assertEqual(current.rebate_usd, D("0.15"))
        self.assertEqual(current.shares[UP], 100)
        self.assertEqual(current.pnl, 100 - 30 + D("0.15"))

    def test_discounted_taker_gives_smaller_rebate(self):
        ledger = new_ledger()
        # 吃单方有九折优惠, 实付 1.8% 而不是 2%
        ledger.add_match(make_match(
            make_market(), leg(OTHER, "sell", UP, 100, "0.3", "0.54"), [leg(ME, "buy", UP, 100, "0.3")]))
        self.assertEqual(ledger.rounds[1001].rebate_usd, D("0.135"))

    def test_rebates_are_capped_by_the_fee_actually_paid(self):
        taker_fee = D("0.02") * D("0.3") * 200 / D("0.7")          # 按均价 0.70 计
        taker = leg(OTHER, "buy", UP, 200, "0.7", taker_fee)
        makers = [leg(ME, "sell", UP, 100, "0.6"), leg(OTHER2, "sell", UP, 100, "0.8")]
        rebates = pp.maker_rebates(taker, makers, 200, D("0.25"))
        wanted = [D("0.25") * D("0.02") * D("0.4") * 100 / D("0.6"), D("0.25") * D("0.02") * D("0.2") * 100 / D("0.8")]
        pool = D("0.25") * taker_fee
        self.assertGreater(sum(wanted), pool)
        self.assertAlmostEqual(sum(amount for amount, _ in rebates), pool, places=15)
        self.assertAlmostEqual(rebates[0][0] / rebates[1][0], wanted[0] / wanted[1], places=15)
        self.assertEqual([price for _, price in rebates], [D("0.6"), D("0.8")])

    def test_rebates_are_not_scaled_up_when_below_the_cap(self):
        taker_fee = D("0.02") * D("0.5") * 200 / D("0.5")          # 均价 0.50 -> 4 份
        taker = leg(OTHER, "buy", UP, 200, "0.5", taker_fee)
        makers = [leg(ME, "sell", UP, 100, "0.4"), leg(OTHER2, "buy", DOWN, 100, "0.4")]   # 吃单价 0.40 与 0.60
        rebates = pp.maker_rebates(taker, makers, 200, D("0.25"))
        self.assertEqual(rebates[0], (D("0.5"), D("0.4")))
        self.assertAlmostEqual(rebates[1][0], D("0.25") * D("0.02") * D("0.4") * 100 / D("0.6"), places=15)
        self.assertEqual(rebates[1][1], D("0.6"))
        self.assertLess(sum(amount for amount, _ in rebates), D("0.25") * taker_fee)

    def test_no_rebate_cases(self):
        taker = leg(OTHER, "buy", UP, 100, "0.5", 2)
        makers = [leg(ME, "sell", UP, 100, "0.5")]
        zero = [(0, 0)]
        self.assertEqual(pp.maker_rebates(taker, makers, 200, D(0)), zero)       # 返佣比例为 0
        self.assertEqual(pp.maker_rebates(taker, makers, 0, D("0.25")), zero)    # 市场不收手续费
        self.assertEqual(pp.maker_rebates(taker, [], 200, D("0.25")), [])
        free = leg(OTHER, "buy", UP, 100, "0.5", 0)
        self.assertEqual(pp.maker_rebates(free, makers, 200, D("0.25")), zero)   # 吃单方没付手续费
        ledger = new_ledger(rebate_bps=0)
        ledger.add_match(make_match(make_market(), taker, makers))
        self.assertEqual(ledger.rounds[1001].rebates, 0)
        self.assertEqual(ledger.rounds[1001].shares[UP], -100)

    def test_taker_fill_price(self):
        taker = leg(OTHER, "buy", UP, 10, "0.6")
        self.assertEqual(pp.taker_fill_price(taker, leg(ME, "sell", UP, 10, "0.6")), D("0.6"))
        self.assertEqual(pp.taker_fill_price(taker, leg(ME, "buy", DOWN, 10, "0.41")), D("0.59"))


class MultiAccountTests(unittest.TestCase):
    def test_trade_between_own_accounts(self):
        market = make_market(winner="Up")
        event = make_match(market, leg(ME, "buy", UP, 100, "0.5", 2), [leg(ME2, "sell", UP, 100, "0.5")])
        mine, other, both = new_ledger([ME]), new_ledger([ME2]), new_ledger([ME, ME2])
        self.assertEqual(mine.add_match(event), 1)
        self.assertEqual(other.add_match(event), 1)
        # 合并账本里这条事件会从两个地址各拉到一次, 只处理一次, 但两腿都记
        self.assertEqual(both.add_match(event), 2)
        self.assertEqual(both.add_match(event), 0)
        self.assertEqual(mine.rounds[1001].pnl, 48)
        # 卖方: 收 50, 少 100 份 Up(-100), 外加 0.5 份返佣
        self.assertEqual(other.rounds[1001].pnl, 50 - 100 + D("0.5"))
        combined = both.rounds[1001]
        self.assertEqual(combined.shares[UP], D("-1.5"))        # 98 - 100 + 0.5
        self.assertEqual(combined.pnl, mine.rounds[1001].pnl + other.rounds[1001].pnl)
        self.assertEqual(combined.fills, 2)


class ActivityTests(unittest.TestCase):
    def test_split_merge_and_tie(self):
        ledger = new_ledger()
        market = make_market(winner="tie")
        self.assertTrue(ledger.add_activity(ME, make_activity("SPLIT", market, 10)))
        self.assertTrue(ledger.add_activity(ME, make_activity("MERGE", market, 4)))
        current = ledger.rounds[1001]
        self.assertEqual(current.shares, {UP: 6, DOWN: 6})
        self.assertEqual((current.split_cost, current.merge_proceeds), (10, 4))
        self.assertEqual(current.payout, 6)
        self.assertEqual(current.pnl, 0)

    def test_redeem_is_ignored_and_refund_is_reported(self):
        ledger = new_ledger()
        market = make_market(winner="Up")
        self.assertFalse(ledger.add_activity(ME, make_activity("REDEEM", market, 98, UP)))
        self.assertEqual(ledger.rounds, {})
        self.assertFalse(ledger.add_activity(ME, make_activity("REFUND", market, 5)))
        self.assertEqual(len(ledger.unhandled), 1)
        self.assertIn("REFUND", ledger.unhandled[0])

    def test_activity_filters_and_dedup(self):
        ledger = new_ledger()
        event = make_activity("SPLIT", make_market(), 10)
        self.assertFalse(ledger.add_activity(OTHER, event))                                   # 不是本账户
        self.assertFalse(ledger.add_activity(ME, make_activity("SPLIT", make_market(series="x"), 1)))
        self.assertTrue(ledger.add_activity(ME, event))
        self.assertFalse(ledger.add_activity(ME, event))                                      # 重复
        self.assertEqual(ledger.rounds[1001].split_cost, 10)


class SettlementTests(unittest.TestCase):
    def test_unsettled_round_then_refresh(self):
        ledger = new_ledger()
        ledger.add_match(taker_buy(make_market(), ME, UP, 100, "0.5"))
        current = ledger.rounds[1001]
        self.assertFalse(current.settled)
        self.assertIsNone(current.pnl)
        self.assertEqual(current.payout, 0)
        self.assertEqual(current.result, pp.OPEN_LABEL)
        self.assertEqual(ledger.unsettled_market_ids(), [1001])
        ledger.update_market(make_market(winner="Up"))
        self.assertEqual(current.pnl, 48)
        self.assertEqual(ledger.unsettled_market_ids(), [])
        ledger.update_market(make_market(market_id=4242, winner="Up"))   # 不认识的市场直接忽略

    def test_settled_snapshot_is_not_overwritten_by_stale_one(self):
        ledger = new_ledger()
        # 成交按时间倒序返回: 先看到结算后的快照, 再看到同一市场结算前的旧快照
        ledger.add_match(taker_buy(make_market(winner="Up"), ME, UP, 100, "0.5"))
        ledger.add_match(taker_buy(make_market(), ME, UP, 100, "0.5"))
        current = ledger.rounds[1001]
        self.assertTrue(current.settled)
        self.assertEqual(current.pnl, 96)

    def test_status_is_not_trusted_during_top_up(self):
        ledger = new_ledger()
        ledger.add_match(taker_buy(make_market(1001, winner="Up"), ME, UP, 100, "0.5"))
        # 已结算的轮次: 补拉到的成交照常补记
        ledger.add_match(taker_buy(make_market(1001, winner="Up"), ME, UP, 50, "0.5"), trust_status=False)
        self.assertEqual(ledger.rounds[1001].pnl, 72)
        # 还没结算的轮次: 补拉阶段看到"已结算"也不采信
        ledger.add_match(taker_buy(make_market(1002, MIDNIGHT + 300), ME, UP, 10, "0.5"))
        ledger.add_match(taker_buy(make_market(1002, MIDNIGHT + 300, winner="Up"), ME, UP, 10, "0.5"),
                         trust_status=False)
        self.assertFalse(ledger.rounds[1002].settled)
        self.assertEqual(ledger.rounds[1002].fills, 2)
        # 补拉阶段才第一次出现的轮次: 无法确认成交完整, 当作未结算
        ledger.add_match(taker_buy(make_market(1003, MIDNIGHT + 600, winner="Up"), ME, UP, 10, "0.5"),
                         trust_status=False)
        ledger.add_activity(ME, make_activity("SPLIT", make_market(1004, MIDNIGHT + 900, winner="Up"), 1),
                            trust_status=False)
        for market_id in (1003, 1004):
            self.assertFalse(ledger.rounds[market_id].settled)
            self.assertIsNone(ledger.rounds[market_id].pnl)
            self.assertEqual(ledger.rounds[market_id].result, pp.OPEN_LABEL)
        report = pp.build_report("x", ledger, CST, None, None)
        self.assertEqual(report.total.rounds, 1)
        self.assertEqual(report.total.open_rounds, 3)
        self.assertEqual(report.warnings, [])


class DailyTests(unittest.TestCase):
    def build(self):
        ledger = new_ledger()
        rounds = [
            (1, MIDNIGHT - 300, "Up", "0.5"),      # 北京时间 12-02 23:55  +48
            (2, MIDNIGHT, "Down", "0.5"),          # 北京时间 12-03 00:00  -50
            (3, MIDNIGHT + 300, "Up", "0.25"),     # 北京时间 12-03 00:05  +73.5
            (4, MIDNIGHT + 600, None, "0.5"),      # 未结算
        ]
        for market_id, start, winner, price in rounds:
            ledger.add_match(taker_buy(make_market(market_id, start, winner), ME, UP, 100, price))
        return ledger

    def test_rounds_are_bucketed_by_start_time_in_timezone(self):
        report = pp.build_report("me", self.build(), CST, None, None)
        self.assertEqual([stat.day.isoformat() for stat in report.daily], ["2026-12-02", "2026-12-03"])
        first, second = report.daily
        self.assertEqual((first.rounds, first.wins, first.losses, first.pnl), (1, 1, 0, 48))
        # 买 100 份 @0.25: 手续费 2% × 0.25 × 100 ÷ 0.25 = 2 份, 到手 98 份, 盈亏 98 - 25 = 73
        self.assertEqual((second.rounds, second.wins, second.losses, second.pnl), (2, 1, 1, 23))
        self.assertEqual(second.open_rounds, 1)
        self.assertEqual(second.open_cash_flow, -50)
        self.assertEqual(second.win_rate, D("0.5"))
        self.assertEqual(second.buy_cost, 75)                  # 未结算那轮的 50 不计入
        self.assertEqual(second.roi, D(23) / 75)

    def test_same_rounds_fall_on_one_day_in_utc(self):
        report = pp.build_report("me", self.build(), UTC, None, None)
        self.assertEqual([stat.day.isoformat() for stat in report.daily], ["2026-12-02"])
        self.assertEqual(report.total.rounds, 3)
        self.assertEqual(report.total.pnl, 71)
        self.assertEqual(report.total.fees, D("1") + D("1") + D("0.5"))

    def test_date_range_filter(self):
        ledger = self.build()
        day = dt.date(2026, 12, 3)
        report = pp.build_report("me", ledger, CST, day, day)
        self.assertEqual([r.market_id for r in report.rounds], [2, 3, 4])
        self.assertEqual(report.total.pnl, 23)
        earlier = pp.build_report("me", ledger, CST, None, dt.date(2026, 12, 2))
        self.assertEqual([r.market_id for r in earlier.rounds], [1])
        self.assertEqual(pp.build_report("me", ledger, CST, dt.date(2026, 12, 4), None).rounds, [])

    def test_round_without_slug_time_uses_first_fill(self):
        ledger = pp.Ledger([ME], ["odd"], {})
        market = make_market(series="odd", winner="Up")
        market["categorySlug"] = "odd-market"
        ledger.add_match(taker_buy(market, ME, UP, 100, "0.5", at="2026-12-02T15:59:59.000Z"))
        report = pp.build_report("me", ledger, CST, None, None)
        self.assertEqual(report.daily[0].day, dt.date(2026, 12, 2))

    def test_empty_stats(self):
        stat = pp.DayStat(None)
        self.assertIsNone(stat.win_rate)
        self.assertIsNone(stat.roi)

    def test_warnings(self):
        ledger = new_ledger()
        ledger.add_match(make_match(make_market(1, winner="Up"), leg(ME, "sell", UP, 10, "0.5", "0.1"),
                                    [leg(OTHER, "buy", UP, 10, "0.5")]))
        ledger.add_match(taker_buy(make_market(2, MIDNIGHT + 300, status="RESOLVED"), ME, UP, 10, "0.5"))
        report = pp.build_report("me", ledger, CST, None, None)
        self.assertEqual(len(report.warnings), 2)
        self.assertIn("持仓为负", report.warnings[0])
        self.assertIn("拿不到胜负结果", report.warnings[1])


class FakeTransport:
    def __init__(self, responses):
        self.responses = list(responses)
        self.requests = []

    def __call__(self, url, headers, timeout):
        self.requests.append((url, dict(headers)))
        item = self.responses.pop(0)
        if isinstance(item, Exception):
            raise item
        status, headers, body = item
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        return status, headers, body


def ok(data, cursor=None, headers=None):
    return 200, headers or {}, {"success": True, "cursor": cursor, "data": data}


class ClientTests(unittest.TestCase):
    def client(self, responses, **kwargs):
        self.transport = FakeTransport(responses)
        self.sleeps = []
        kwargs.setdefault("api_key", "test-key")
        return pp.PredictClient("https://api.example.invalid/", transport=self.transport,
                                sleep=self.sleeps.append, **kwargs)

    def test_url_and_headers(self):
        client = self.client([ok([])])
        client.get("/orders/matches", {"signerAddress": ME, "first": 150, "after": None})
        url, headers = self.transport.requests[0]
        self.assertEqual(url, f"https://api.example.invalid/v1/orders/matches?signerAddress={ME}&first=150")
        self.assertEqual(headers["x-api-key"], "test-key")
        self.assertEqual(headers["Accept-Encoding"], "gzip")

    def test_no_key_header_without_key(self):
        client = self.client([ok([])], api_key=None)
        client.get("/series")
        self.assertNotIn("x-api-key", self.transport.requests[0][1])

    def test_pagination_follows_cursor_and_resends_filters(self):
        client = self.client([ok([1, 2], "c1"), ok([3], None)])
        pages = []
        items = list(client.iter_matches(ME, 111, 222, lambda page, size: pages.append((page, size))))
        self.assertEqual(items, [1, 2, 3])
        self.assertEqual(pages, [(1, 2), (2, 1)])
        first, second = (url for url, _ in self.transport.requests)
        self.assertIn("executedAfter=111&executedBefore=222&first=150", first)
        self.assertNotIn("after=c1", first)
        self.assertIn("executedAfter=111&executedBefore=222&first=150&after=c1", second)

    def test_pagination_stops_on_empty_page_and_detects_cursor_loop(self):
        client = self.client([ok([], "c1")])
        self.assertEqual(list(client.paginate("/x")), [])
        client = self.client([ok([1], "c1"), ok([2], "c1")])
        with self.assertRaises(pp.ApiError):
            list(client.paginate("/x"))

    def test_activity_request(self):
        client = self.client([ok([])])
        list(client.iter_activity(ME, 5, None))
        url = self.transport.requests[0][0]
        self.assertIn(f"/v1/account/{ME}/activity?eventTypes=SPLIT%2CMERGE%2CREFUND%2CCONVERT&occurredAfter=5&first=150", url)

    def test_rate_limit_retry_honours_retry_after(self):
        client = self.client([(429, {"retry-after": "2"}, {}), ok([7])])
        self.assertEqual(client.get("/x")["data"], [7])
        self.assertEqual(self.sleeps, [3.0])
        self.assertEqual(client.requests, 2)

    def test_server_errors_are_retried_then_raised(self):
        client = self.client([(500, {}, {"message": "boom"})] * 3, max_retries=2)
        with self.assertRaises(pp.ApiError) as caught:
            client.get("/x")
        self.assertEqual(caught.exception.status, 500)
        self.assertIn("boom", str(caught.exception))
        self.assertEqual(self.sleeps, [1.0, 2.0])

    def test_auth_error_is_not_retried(self):
        client = self.client([(401, {}, {"message": "Invalid API key"})])
        with self.assertRaises(pp.ApiError) as caught:
            client.get("/x")
        self.assertEqual(caught.exception.status, 401)
        self.assertIn("API Key", str(caught.exception))
        self.assertEqual(self.sleeps, [])

    def test_gzip_body(self):
        body = gzip.compress(json.dumps({"success": True, "data": {"id": 5}}).encode())
        client = self.client([(200, {"content-encoding": "gzip"}, body)])
        self.assertEqual(client.get_market(5), {"id": 5})

    def test_network_errors(self):
        client = self.client([urllib.error.URLError("down"), TimeoutError("slow"), ok([1])], max_retries=2)
        self.assertEqual(client.get("/x")["data"], [1])
        client = self.client([urllib.error.URLError("down")] * 2, max_retries=1)
        with self.assertRaises(pp.ApiError) as caught:
            client.get("/x")
        self.assertEqual(caught.exception.status, 0)

    def test_success_false_and_bad_json(self):
        client = self.client([(200, {}, {"success": False, "message": "nope"})])
        with self.assertRaises(pp.ApiError):
            client.get("/x")
        client = self.client([(200, {}, b"<html>"), ok([2])])
        self.assertEqual(client.get("/x")["data"], [2])

    def test_slows_down_when_quota_is_nearly_used(self):
        client = self.client([ok([], headers={"ratelimit-remaining": "0", "ratelimit-reset": "3"}),
                              ok([], headers={"ratelimit-remaining": "500", "ratelimit-reset": "3"})])
        client.get("/x")
        client.get("/x")
        self.assertEqual(self.sleeps, [3.5])

    def test_maker_rebate_bps(self):
        tags = [{"name": "Crypto", "makerRebateBps": 2500}, {"name": "BTC", "makerRebateBps": 0}, {"name": "x"}]
        client = self.client([ok([]), ok([{"slug": "r", "tags": tags}])])
        self.assertEqual(client.get_maker_rebate_bps(SERIES), 2500)
        self.assertIn("status=ACTIVE", self.transport.requests[0][0])
        self.assertIn("status=ENDED", self.transport.requests[1][0])
        self.assertIsNone(self.client([ok([]), ok([])]).get_maker_rebate_bps(SERIES))
        self.assertEqual(self.client([ok([{"slug": "r", "tags": []}])]).get_maker_rebate_bps(SERIES), 0)

    def test_positions_are_requested_in_chunks_of_100(self):
        client = self.client([ok([{"n": 1}]), ok([{"n": 2}])])
        self.assertEqual(list(client.iter_positions(ME, list(range(150)))), [{"n": 1}, {"n": 2}])
        first, second = (url for url, _ in self.transport.requests)
        self.assertIn("marketIds=" + "%2C".join(map(str, range(100))) + "&", first)
        self.assertIn("marketIds=" + "%2C".join(map(str, range(100, 150))) + "&", second)
        self.assertIn("includeLost=true", first)


class RangeTests(unittest.TestCase):
    def test_resolve_range(self):
        today = dt.date(2026, 12, 3)
        self.assertEqual(pp.resolve_range(today), (dt.date(2026, 11, 27), today))
        self.assertEqual(pp.resolve_range(today, days=1), (today, today))
        self.assertEqual(pp.resolve_range(today, start="2026-12-01"), (dt.date(2026, 12, 1), today))
        self.assertEqual(pp.resolve_range(today, days=2, end="2026-11-30"),
                         (dt.date(2026, 11, 29), dt.date(2026, 11, 30)))
        self.assertEqual(pp.resolve_range(today, everything=True), (None, None))
        self.assertEqual(pp.resolve_range(today, end="2026-12-01", everything=True), (None, dt.date(2026, 12, 1)))
        for bad in ({"days": 0}, {"start": "2026-12-05"}, {"start": "12/01"}):
            with self.assertRaises(ValueError):
                pp.resolve_range(today, **bad)

    def test_fetch_window(self):
        day = dt.date(2026, 12, 3)
        after_ms, before_ms = pp.fetch_window(day, day, CST, 26, 6)
        self.assertEqual(after_ms, pp.to_ms(dt.datetime(2026, 12, 1, 14, 0, tzinfo=UTC)) - 1)
        self.assertEqual(before_ms, pp.to_ms(dt.datetime(2026, 12, 3, 22, 0, tzinfo=UTC)))
        self.assertEqual(pp.fetch_window(None, None, CST, 26, 6), (None, None))

    def test_load_dotenv(self):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, ".env")
            with open(path, "w", encoding="utf-8") as handle:
                handle.write("# 注释\nexport PP_TEST_A='one'\nPP_TEST_B = \"two\"\nPP_TEST_C=three\n无效的一行\n")
            saved = {key: os.environ.pop(key, None) for key in ("PP_TEST_A", "PP_TEST_B", "PP_TEST_C")}
            os.environ["PP_TEST_C"] = "kept"
            try:
                pp.load_dotenv(path)
                self.assertEqual(os.environ["PP_TEST_A"], "one")
                self.assertEqual(os.environ["PP_TEST_B"], "two")
                self.assertEqual(os.environ["PP_TEST_C"], "kept")      # 已有的环境变量不覆盖
                pp.load_dotenv(os.path.join(folder, "missing.env"))    # 文件不存在也不报错
            finally:
                for key, value in saved.items():
                    os.environ.pop(key, None)
                    if value is not None:
                        os.environ[key] = value


class RenderTests(unittest.TestCase):
    def test_fmt_money_and_pct(self):
        self.assertEqual(pp.fmt_money(D("1234.565")), "1,234.57")
        self.assertEqual(pp.fmt_money(D("12.3"), signed=True), "+12.30")
        self.assertEqual(pp.fmt_money(D("-12.3"), signed=True), "-12.30")
        self.assertEqual(pp.fmt_money(D("-0.001"), signed=True), "0.00")
        self.assertEqual(pp.fmt_money(None), "-")
        self.assertEqual(pp.fmt_pct(D("0.4826")), "48.3%")
        self.assertEqual(pp.fmt_pct(None), "-")

    def test_table_alignment_with_wide_characters(self):
        text = pp.render_table(["日期", "盈亏"], [["2026-12-03", "+1.00"], None, ["合计", "-12.50"]])
        lines = text.split("\n")
        self.assertEqual(len(lines), 5)
        self.assertEqual(len({pp.display_width(line) for line in lines}), 1)   # 每行显示宽度一致
        self.assertEqual(lines[1], lines[3])
        self.assertTrue(lines[4].startswith("合计"))
        self.assertTrue(lines[4].endswith("-12.50"))

    def test_report_text(self):
        ledger = new_ledger()
        ledger.add_match(taker_buy(make_market(1, MIDNIGHT, "Up"), ME, UP, 100, "0.5"))
        ledger.add_match(taker_buy(make_market(2, MIDNIGHT + 300), ME, DOWN, 100, "0.5"))
        ledger.add_activity(ME, make_activity("SPLIT", make_market(1, MIDNIGHT, "Up"), 10))
        text = pp.render_report(pp.build_report("我的账户", ledger, CST, None, None), CST, detail=True)
        for expected in ("== 我的账户 ==", "2026-12-03", "合计", "拆分", "+48.00", "已结算 1 轮", "另有 1 轮尚未结算",
                         "逐轮明细", "12-03 00:00", pp.OPEN_LABEL, "Up 108.00 / Down 10.00"):
            self.assertIn(expected, text)
        empty = pp.render_report(pp.build_report("空", new_ledger(), CST, None, None), CST, detail=False)
        self.assertIn("没有该系列市场的成交", empty)


class FakeClient:
    """按 run() 用到的方法伪造的客户端。late_matches 只在第二次(补拉)时返回。"""

    def __init__(self, matches=None, late_matches=None, activity=None, markets=None, positions=None,
                 rebate_bps=2500, names=None):
        self.matches = matches or {}
        self.late_matches = late_matches or {}
        self.activity = activity or {}
        self.markets = markets or {}
        self.positions = positions or {}
        self.rebate_bps = rebate_bps
        self.names = names or {}
        self.calls = []

    def get_maker_rebate_bps(self, slug):
        if slug == "missing":
            raise pp.ApiError(404, "not found")
        return self.rebate_bps

    def get_account(self, address):
        if address not in self.names:
            raise pp.ApiError(404, "not found")
        return {"address": address, "name": self.names[address]}

    def iter_matches(self, address, after_ms=None, before_ms=None, on_page=None):
        earlier = sum(1 for call in self.calls if call[:2] == ("matches", address))
        self.calls.append(("matches", address, after_ms, before_ms))
        events = (self.late_matches if earlier else self.matches).get(address, [])
        if on_page:
            on_page(1, len(events))
        return iter(list(events))

    def iter_activity(self, address, after_ms=None, before_ms=None,
                      event_types=("SPLIT", "MERGE", "REFUND", "CONVERT"), on_page=None):
        self.calls.append(("activity", address, after_ms, before_ms))
        return iter([event for event in self.activity.get(address, []) if event["name"] in event_types])

    def get_market(self, market_id):
        self.calls.append(("market", market_id))
        if market_id not in self.markets:
            raise pp.ApiError(500, "unavailable")
        return self.markets[market_id]

    def iter_positions(self, address, market_ids):
        self.calls.append(("positions", address, tuple(market_ids)))
        return iter([p for p in self.positions.get(address, []) if p["market"]["id"] in market_ids])


def position(market_id, outcome, amount):
    return {"market": {"id": market_id}, "outcome": {"indexSet": outcome}, "amount": wei(amount)}


class RunTests(unittest.TestCase):
    NOW = dt.datetime(2026, 12, 2, 16, 12, tzinfo=UTC)          # 北京时间 12-03 00:12

    def run_cli(self, argv, client):
        args = pp.build_parser().parse_args(argv)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = pp.run(args, client=client, now=self.NOW)
        return code, out.getvalue(), err.getvalue()

    def scenario(self):
        events = [
            taker_buy(make_market(1, MIDNIGHT - 300, "Up"), ME, UP, 100, "0.5"),       # 12-02, +48
            taker_buy(make_market(2, MIDNIGHT, "Down"), ME, UP, 100, "0.5"),           # 12-03, -50
            taker_buy(make_market(3, MIDNIGHT + 300), ME, UP, 100, "0.25"),            # 快照未结算, 刷新后 Up 胜
            taker_buy(make_market(4, MIDNIGHT + 600), ME, DOWN, 10, "0.5"),            # 进行中
            taker_buy(make_market(5, MIDNIGHT + 3600), ME, DOWN, 10, "0.5"),           # 还没开始的轮次
        ]
        return FakeClient(
            matches={ME: events},
            markets={3: make_market(3, MIDNIGHT + 300, "Up"), 4: make_market(4, MIDNIGHT + 600)},
            names={ME: "tester"},
        )

    def test_json_output_end_to_end(self):
        client = self.scenario()
        code, out, _ = self.run_cli(["-a", ME, "--days", "2", "--tz", "UTC+8", "--json", "--detail", "--quiet"], client)
        self.assertEqual(code, 0)
        data = json.loads(out)
        self.assertEqual(data["range"], {"start": "2026-12-02", "end": "2026-12-03"})
        self.assertEqual(data["series"], [SERIES])
        report = data["reports"][0]
        self.assertEqual(report["label"], f"{ME} (tester)")
        self.assertEqual([(d["date"], d["rounds"], d["pnl"]) for d in report["daily"]],
                         [("2026-12-02", 1, 48.0), ("2026-12-03", 2, 23.0)])
        self.assertEqual(report["total"]["pnl"], 71.0)
        self.assertEqual(report["total"]["openRounds"], 2)
        self.assertEqual(report["total"]["openCashFlow"], -10.0)
        self.assertEqual([r["marketId"] for r in report["rounds"]], [1, 2, 3, 4, 5])
        self.assertEqual(report["rounds"][2]["result"], "Up")
        self.assertEqual(report["rounds"][2]["holdings"], {"Up": 98.0, "Down": 0.0})
        self.assertIsNone(report["rounds"][3]["pnl"])
        # 只刷新已经开始、还没结算的轮次(3 和 4), 还没开始的 5 不查
        self.assertEqual(sorted(call[1] for call in client.calls if call[0] == "market"), [3, 4])

    def test_fetch_window_and_top_up_calls(self):
        client = self.scenario()
        self.run_cli(["-a", ME, "--days", "2", "--tz", "UTC+8", "--quiet"], client)
        first, second = [call for call in client.calls if call[0] == "matches"]
        start_of_range = dt.datetime(2026, 12, 1, 16, 0, tzinfo=UTC)               # 北京时间 12-02 00:00
        self.assertEqual(first[2], pp.to_ms(start_of_range - dt.timedelta(hours=26)) - 1)
        self.assertEqual(first[3], pp.to_ms(dt.datetime(2026, 12, 3, 22, 0, tzinfo=UTC)))
        # 补拉从"开始拉取前 10 分钟"起
        self.assertEqual(second[2], pp.to_ms(self.NOW) - pp.TOPUP_OVERLAP_MS)
        self.assertEqual(second[3], first[3])
        self.assertEqual(len([call for call in client.calls if call[0] == "activity"]), 2)

    def test_no_top_up_for_a_range_that_ended_long_ago(self):
        client = self.scenario()
        self.run_cli(["-a", ME, "--start", "2026-11-20", "--end", "2026-11-21", "--tz", "UTC+8", "--quiet"], client)
        self.assertEqual(len([call for call in client.calls if call[0] == "matches"]), 1)

    def test_fills_arriving_during_the_fetch_are_topped_up(self):
        client = self.scenario()
        client.late_matches = {ME: [
            taker_buy(make_market(3, MIDNIGHT + 300, "Up"), ME, UP, 100, "0.25"),      # 轮次 3 结算前漏掉的一笔
            taker_buy(make_market(4, MIDNIGHT + 600, "Down"), ME, DOWN, 10, "0.5"),    # 轮次 4 在补拉时才结算
        ]}
        code, out, err = self.run_cli(["-a", ME, "--days", "2", "--tz", "UTC+8", "--json", "--detail"], client)
        rounds = {r["marketId"]: r for r in json.loads(out)["reports"][0]["rounds"]}
        self.assertEqual(rounds[3]["pnl"], 146.0)          # 两笔都算进去: 2 × (98 - 25)
        self.assertFalse(rounds[4]["settled"])             # 补拉阶段的结算状态不采信
        self.assertEqual(rounds[4]["fills"], 2)
        self.assertIn("补拉到拉取期间新增的 2 笔成交", err)

    def test_table_output(self):
        code, out, err = self.run_cli(["-a", ME, "--days", "2", "--tz", "UTC+8", "--detail"], self.scenario())
        self.assertEqual(code, 0)
        for expected in ("每日盈亏", "统计区间: 2026-12-02 ~ 2026-12-03", "tester", "2026-12-02", "2026-12-03",
                         "+71.00", "逐轮明细", "另有 2 轮尚未结算"):
            self.assertIn(expected, out)
        self.assertIn("成交记录第 1 页", err)

    def test_multiple_accounts_get_a_combined_report(self):
        market = make_market(1, MIDNIGHT, "Up")
        shared = make_match(market, leg(ME, "buy", UP, 100, "0.5", 2), [leg(ME2, "sell", UP, 100, "0.5")])
        client = FakeClient(matches={ME: [shared], ME2: [shared]})
        code, out, err = self.run_cli(["-a", f"{ME},{ME2}", "--days", "1", "--tz", "UTC+8", "--json"], client)
        reports = json.loads(out)["reports"]
        self.assertEqual([r["label"] for r in reports], [ME, ME2, "合计(2 个账户)"])
        self.assertEqual([r["total"]["pnl"] for r in reports], [48.0, -49.5, -1.5])
        self.assertEqual(reports[2]["total"]["fills"], 2)
        self.assertIn("查不到账户", err)

    def test_verify_reports_match_and_mismatch(self):
        client = self.scenario()
        client.activity = {ME: [make_activity("REDEEM", make_market(1, MIDNIGHT - 300, "Up"), 98, UP)]}
        client.positions = {ME: [position(2, UP, 98), position(3, UP, 98)]}       # 轮次 1 已赎回, 持仓为 0
        argv = ["-a", ME, "--days", "2", "--tz", "UTC+8", "--verify", "--quiet"]
        _, out, _ = self.run_cli(argv, client)
        self.assertIn("持仓核对: 已结算轮次的 6 个方向, 算出的份额与平台记录全部一致", out)
        client = self.scenario()
        client.positions = {ME: [position(1, UP, 98), position(2, UP, 98), position(3, UP, 90)]}
        _, out, _ = self.run_cli(argv, client)
        self.assertIn("6 个方向里有 1 个与平台不一致", out)
        self.assertIn("算出 98.000000, 平台 90.000000", out)

    def test_verify_ignores_dust_hidden_by_the_platform(self):
        market = make_market(1, MIDNIGHT, "Up")
        events = [
            taker_buy(market, ME, UP, 100, "0.5"),                                       # 到手 98 份
            make_match(market, leg(ME, "sell", UP, "97.995", "0.6", "0.78"), [leg(OTHER, "buy", UP, "97.995", "0.6")]),
        ]
        argv = ["-a", ME, "--days", "1", "--tz", "UTC+8", "--verify", "--quiet"]
        # 卖剩 0.005 份, 平台的持仓接口不返回这种零头
        _, out, _ = self.run_cli(argv, FakeClient(matches={ME: events}))
        self.assertIn("算出的份额与平台记录全部一致", out)
        # 但如果差的不是零头, 仍然要报出来
        _, out, _ = self.run_cli(argv, FakeClient(matches={ME: events[:1]}))
        self.assertIn("2 个方向里有 1 个与平台不一致", out)

    def test_csv_files(self):
        with tempfile.TemporaryDirectory() as folder:
            daily, detail = os.path.join(folder, "daily.csv"), os.path.join(folder, "detail.csv")
            self.run_cli(["-a", ME, "--days", "2", "--tz", "UTC+8", "--csv", daily, "--detail-csv", detail, "--quiet"],
                         self.scenario())
            with open(daily, encoding="utf-8-sig", newline="") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual([(r["date"], r["pnl"]) for r in rows], [("2026-12-02", "48.0"), ("2026-12-03", "23.0")])
            self.assertTrue(rows[0]["account"].startswith(ME))
            with open(detail, encoding="utf-8-sig", newline="") as handle:
                rows = list(csv.DictReader(handle))
            self.assertEqual(len(rows), 5)
            self.assertEqual(json.loads(rows[0]["holdings"]), {"Up": 98.0, "Down": 0.0})

    def test_maker_rebate_option_and_lookup(self):
        market = make_market(1, MIDNIGHT, "Up")
        event = make_match(market, leg(OTHER, "sell", UP, 100, "0.3", "0.6"), [leg(ME, "buy", UP, 100, "0.3")])
        argv = ["-a", ME, "--days", "1", "--tz", "UTC+8", "--json", "--quiet"]
        _, out, _ = self.run_cli(argv, FakeClient(matches={ME: [event]}))
        self.assertEqual(json.loads(out)["reports"][0]["total"]["rebateUsd"], 0.15)
        _, out, _ = self.run_cli(argv + ["--maker-rebate-bps", "0"], FakeClient(matches={ME: [event]}))
        self.assertEqual(json.loads(out)["reports"][0]["total"]["rebateUsd"], 0.0)
        _, out, _ = self.run_cli(argv, FakeClient(matches={ME: [event]}, rebate_bps=None))
        self.assertEqual(json.loads(out)["reports"][0]["total"]["rebateUsd"], 0.0)

    def test_argument_errors(self):
        client = self.scenario()
        for argv in (["--quiet"], ["-a", "0x12", "--quiet"], ["-a", ME, "--series", "missing", "--quiet"],
                     ["-a", ME, "--tz", "Nowhere/City"], ["-a", ME, "--days", "0"], ["-a", ME, "--series", " , "]):
            saved = os.environ.pop("PREDICT_ADDRESS", None)
            try:
                with self.assertRaises(ValueError, msg=str(argv)):
                    self.run_cli(argv, client)
            finally:
                if saved is not None:
                    os.environ["PREDICT_ADDRESS"] = saved

    def test_address_from_environment(self):
        saved = os.environ.get("PREDICT_ADDRESS")
        os.environ["PREDICT_ADDRESS"] = ME
        try:
            code, out, _ = self.run_cli(["--days", "2", "--tz", "UTC+8", "--json", "--quiet"], self.scenario())
        finally:
            os.environ.pop("PREDICT_ADDRESS", None)
            if saved is not None:
                os.environ["PREDICT_ADDRESS"] = saved
        self.assertEqual(json.loads(out)["reports"][0]["total"]["pnl"], 71.0)

    def test_main_reports_missing_api_key(self):
        saved = {key: os.environ.pop(key, None) for key in ("PREDICT_API_KEY", "PREDICT_ADDRESS")}
        cwd = os.getcwd()
        err = io.StringIO()
        try:
            with tempfile.TemporaryDirectory() as folder:
                os.chdir(folder)                     # 避免读到真实的 .env
                with contextlib.redirect_stderr(err), contextlib.redirect_stdout(io.StringIO()):
                    code = pp.main(["-a", ME])
        finally:
            os.chdir(cwd)
            for key, value in saved.items():
                if value is not None:
                    os.environ[key] = value
        self.assertEqual(code, 2)
        self.assertIn("PREDICT_API_KEY", err.getvalue())


if __name__ == "__main__":
    unittest.main()
