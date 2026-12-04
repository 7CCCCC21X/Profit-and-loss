use serde_json::json;

use super::*;
use crate::fixtures::*;

fn ledger_of(addresses: &[&str], rebate_bps: i64) -> Ledger {
    Ledger::new(addresses, &[SERIES], &HashMap::from([(SERIES.to_string(), rebate_bps)]))
}

fn new_ledger() -> Ledger {
    ledger_of(&[ME], 2500)
}

fn share(round: &RoundPnl, index: i64) -> Dec {
    round.shares.iter().find(|(known, _)| *known == index).map(|(_, quantity)| quantity.clone()).expect("没有这个方向")
}

fn close(left: &Dec, right: &Dec) -> bool {
    (left - right).abs() < d("0.000000000000001")
}

#[test]
fn wei_amounts() {
    assert_eq!(from_wei(&json!("1500000000000000000")).unwrap(), d("1.5"));
    assert_eq!(from_wei(&json!(2)).unwrap().to_string(), "2E-18");
    assert_eq!(from_wei(&Value::Null).unwrap(), Dec::zero());
    assert_eq!(from_wei(&json!("")).unwrap(), Dec::zero());
    assert_eq!(from_wei(&json!("abc")).unwrap_err(), Error::usage("数量不是数字: 'abc'"));
    assert_eq!(wei(&d("0.5")), "500000000000000000");
    assert_eq!(wei(&(d("1") / d("3"))), "333333333333333333");
}

#[test]
fn money_and_percent_formatting() {
    assert_eq!(fmt_money(&d("1234567.891"), false), "1,234,567.89");
    assert_eq!(fmt_money(&d("12.345"), true), "+12.35");
    assert_eq!(fmt_money(&d("-12.345"), true), "-12.35");
    assert_eq!(fmt_money(&d("-0.004"), true), "0.00", "修约成零以后不带负号");
    assert_eq!(fmt_money(&d("0.005"), false), "0.01", "金额四舍五入, 不是五成双");
    assert_eq!(fmt_money_opt(None, true), "-");
    assert_eq!(fmt_pct(Some(&d("0.5"))), "50.0%");
    assert_eq!(fmt_pct(Some(&d("0.12345"))), "12.3%");
    assert_eq!(fmt_pct(Some(&d("0.6665"))), "66.7%");
    assert_eq!(fmt_pct(Some(&d("-0.0001"))), "-0.0%");
    assert_eq!(fmt_pct(None), "-");
}

#[test]
fn payouts_come_from_the_outcome_statuses() {
    let payouts = |spec: MarketSpec| outcome_payouts(&Market::slim(&market(spec)));
    assert_eq!(payouts(spec()), None);
    assert_eq!(payouts(won("Up")), Some(vec![(UP, d("1")), (DOWN, d("0"))]));
    assert_eq!(payouts(won("Down")), Some(vec![(UP, d("0")), (DOWN, d("1"))]));
    // 平局: 接口把两个方向都标成 WON, 实际每份各兑 0.5
    assert_eq!(payouts(won("tie")), Some(vec![(UP, d("0.5")), (DOWN, d("0.5"))]));
    // 状态是 RESOLVED 但没有胜出方向 -> 无法结算
    assert_eq!(payouts(MarketSpec { status: Some("RESOLVED"), ..spec() }), None);
    // 有胜出方向但状态还不是 RESOLVED -> 不算结算
    assert_eq!(payouts(MarketSpec { status: Some("PRICE_PROPOSED"), ..won("Up") }), None);
}

#[test]
fn slim_market_keeps_only_what_is_needed() {
    let slim = Market::slim(&market(won("Up")));
    assert_eq!(slim.title, "BTC Up or Down");
    assert_eq!(slim.start_price, json!(100000.5));
    assert_eq!(slim.outcomes.len(), 2);
    let plain = Market::slim(&json!({"id": 7, "question": "会涨吗", "startPrice": 5, "variantData": {"endPrice": null}}));
    assert_eq!(plain.title, "会涨吗");
    assert_eq!(plain.start_price, json!(5), "variantData 里没有时用市场自己的字段");
    assert_eq!(plain.end_price, Value::Null, "variantData 里写了 null 就是 null");
}

#[test]
fn taker_buy_pays_fee_in_shares_and_wins() {
    let mut ledger = new_ledger();
    // 买 100 份 Up @0.50, 手续费 2% × 0.5 × 100 ÷ 0.5 = 2 份
    assert_eq!(ledger.add_match(&taker_buy(market(won("Up")), ME, UP, "100", "0.5"), true).unwrap(), 1);
    let current = &ledger.rounds[&1001];
    assert_eq!(current.buy_cost, d("50"));
    assert_eq!(share(current, UP), d("98"));
    assert_eq!(current.fees(), d("1")); // 2 份 × 0.5
    assert_eq!(current.payout(), d("98"));
    assert_eq!(current.pnl(), Some(d("48")));
    assert_eq!(current.result(), "Up");
    assert_eq!((current.fills, current.taker_fills, current.maker_fills), (1, 1, 0));
    assert_eq!(current.holdings_text(), "Up 98.00");
}

#[test]
fn taker_buy_loses_and_tie_pays_half() {
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(market(won("Down")), ME, UP, "100", "0.5"), true).unwrap();
    assert_eq!(ledger.rounds[&1001].pnl(), Some(d("-50")));
    assert_eq!(ledger.rounds[&1001].payout(), d("0"));
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(market(won("tie")), ME, UP, "100", "0.5"), true).unwrap();
    let current = &ledger.rounds[&1001];
    assert_eq!(current.result(), TIE_LABEL);
    assert_eq!(current.payout(), d("49")); // 98 份 × 0.5
    assert_eq!(current.pnl(), Some(d("-1")));
}

#[test]
fn taker_sell_pays_fee_in_usdt() {
    let mut ledger = new_ledger();
    let down = || market(won("Down"));
    // 先挂单买入 100 份 Up @0.40(挂单无手续费), 再吃单卖出 @0.60, 手续费 2% × 0.4 × 100 = 0.8 USDT
    let first = make_match(down(), leg(OTHER, "sell", UP, "100", "0.4", &d("0.8")), vec![free(ME, "buy", UP, "100", "0.4")]);
    let second = make_match(down(), leg(ME, "sell", UP, "100", "0.6", &d("0.8")), vec![free(OTHER, "buy", UP, "100", "0.6")]);
    ledger.add_match(&first, true).unwrap();
    ledger.add_match(&second, true).unwrap();
    let current = &ledger.rounds[&1001];
    assert_eq!(share(current, UP), d("0"));
    assert_eq!(current.sell_proceeds, d("60"));
    assert_eq!(current.sell_net(), d("59.2"));
    assert_eq!(current.fee_collateral, d("0.8"));
    // 对手卖出时给的返佣是 USDT: 25% × 0.8 = 0.2
    assert_eq!(current.rebate_usd, d("0.2"));
    assert_eq!(current.pnl(), Some(d("59.2") + d("0.2") - d("40")));
    assert_eq!(current.volume, d("100"));
}

#[test]
fn taker_cost_is_summed_from_maker_fills() {
    let mut ledger = new_ledger();
    // 一笔买入吃到两个价位: 20 份 @0.62(同方向卖单) + 80 份 @0.61(互补方向的买单, 挂单价 0.39)。
    // 接口给的均价在这种情况下不可靠(这里故意写成 0.6105), 实际花费要按挂单逐笔加总。
    let fee = d("0.02") * d("0.388") * d("100") / d("0.612");
    let event = make_match(
        market(won("Up")),
        leg(ME, "buy", UP, "100", "0.6105", &fee),
        vec![free(OTHER, "sell", UP, "20", "0.62"), free(OTHER2, "buy", DOWN, "80", "0.39")],
    );
    let makers = event["makers"].as_array().unwrap();
    assert_eq!(taker_notional(&event["taker"], makers).unwrap(), Some(d("61.2")));
    ledger.add_match(&event, true).unwrap();
    let current = &ledger.rounds[&1001];
    assert_eq!(current.buy_cost, d("61.2"));
    assert_eq!(current.volume, d("61.2"));
    assert!(close(&current.fees(), &(d("0.02") * d("0.388") * d("100")))); // 份额手续费按真实均价折价
    assert!(close(&current.pnl().unwrap(), &(d("100") - &fee - d("61.2"))));
    // 挂单明细缺失或数量对不上时, 退回使用均价
    assert_eq!(taker_notional(&event["taker"], &[]).unwrap(), None);
    assert_eq!(taker_notional(&event["taker"], &makers[..1]).unwrap(), None);
    let mut fallback = new_ledger();
    let partial = make_match(market(spec()), leg(ME, "sell", UP, "100", "0.5", &d("1")), vec![free(OTHER, "buy", UP, "60", "0.5")]);
    fallback.add_match(&partial, true).unwrap();
    assert_eq!(fallback.rounds[&1001].sell_proceeds, d("50"));
}

#[test]
fn only_own_legs_are_counted() {
    let mut ledger = ledger_of(&[ME], 0);
    let event = make_match(
        market(won("Up")),
        leg(OTHER, "buy", UP, "300", "0.5", &d("6")),
        vec![free(OTHER2, "sell", UP, "100", "0.5"), free(ME, "sell", UP, "150", "0.5"), free(ME, "buy", DOWN, "50", "0.5")],
    );
    assert_eq!(ledger.add_match(&event, true).unwrap(), 2);
    let current = &ledger.rounds[&1001];
    assert_eq!(current.shares, vec![(UP, d("-150")), (DOWN, d("50"))]);
    assert_eq!(current.maker_fills, 2);
    assert_eq!(current.fees(), d("0"));
    assert!(current.has_negative_shares());
    assert_eq!(current.holdings_text(), "Up -150.00 / Down 50.00");
}

#[test]
fn unrelated_events_other_series_and_duplicates_are_ignored() {
    let mut ledger = new_ledger();
    let stranger = make_match(
        market(spec()),
        leg(OTHER, "buy", UP, "10", "0.5", &d("0.2")),
        vec![free(OTHER2, "sell", UP, "10", "0.5")],
    );
    assert_eq!(ledger.add_match(&stranger, true).unwrap(), 0);
    let elsewhere = MarketSpec { series: "eth-updown-5m", ..spec() };
    assert_eq!(ledger.add_match(&taker_buy(market(elsewhere), ME, UP, "10", "0.5"), true).unwrap(), 0);
    let mut nameless = taker_buy(market(spec()), ME, UP, "10", "0.5");
    nameless["market"]["seriesSlug"] = Value::Null;
    assert_eq!(ledger.add_match(&nameless, true).unwrap(), 0);
    assert!(ledger.rounds.is_empty());

    let event = taker_buy(market(won("Up")), ME, UP, "100", "0.5");
    assert_eq!(ledger.add_match(&event, true).unwrap(), 1);
    assert_eq!(ledger.add_match(&event.clone(), true).unwrap(), 0);
    assert_eq!(ledger.rounds[&1001].fills, 1);
}

#[test]
fn address_match_is_case_insensitive() {
    let upper = ME.to_uppercase().replace("0X", "0x");
    let mut ledger = ledger_of(&[&upper], 2500);
    assert_eq!(ledger.add_match(&taker_buy(market(spec()), ME, UP, "10", "0.5"), true).unwrap(), 1);
    let mut ledger = new_ledger();
    let mut event = taker_buy(market(spec()), ME, UP, "10", "0.5");
    event["taker"]["signer"] = json!(upper);
    assert_eq!(ledger.add_match(&event, true).unwrap(), 1);
}

#[test]
fn unknown_quote_type_and_bad_times_are_errors() {
    let mut ledger = new_ledger();
    let mut event = taker_buy(market(spec()), ME, UP, "10", "0.5");
    event["taker"]["quoteType"] = json!("Hold");
    assert_eq!(ledger.add_match(&event, true).unwrap_err(), Error::usage("未知的 quoteType: 'Hold'"));
    let mut event = taker_buy(market(spec()), ME, UP, "10", "0.5");
    event["executedAt"] = json!("昨天");
    assert_eq!(ledger.add_match(&event, true).unwrap_err(), Error::usage("无法解析时间: '昨天'"));
}

#[test]
fn share_rebate_goes_to_takers_outcome() {
    let mut ledger = new_ledger();
    // 对方吃单买 100 份 Up @0.60: 我挂的是买 Down @0.40(互补撮合)40 份, 别人卖 Up @0.60 共 60 份
    let fee = d("0.02") * d("0.4") * d("100") / d("0.6");
    let event = make_match(
        market(won("Up")),
        leg(OTHER, "buy", UP, "100", "0.6", &fee),
        vec![free(ME, "buy", DOWN, "40", "0.4"), free(OTHER2, "sell", UP, "60", "0.6")],
    );
    ledger.add_match(&event, true).unwrap();
    let current = &ledger.rounds[&1001];
    let rebate = d("0.25") * d("0.02") * d("0.4") * d("40") / d("0.6"); // 以 Up 份额发放
    assert_eq!(share(current, DOWN), d("40"));
    assert!(close(&share(current, UP), &rebate));
    assert!(close(&current.rebate_shares_usd, &(&rebate * d("0.6"))));
    assert_eq!(current.rebate_usd, d("0"));
    // Up 胜出: 40 份 Down 归零, 只剩返佣的那点 Up
    assert!(close(&current.pnl().unwrap(), &(rebate - d("16"))));
}

#[test]
fn usdt_rebate_when_taker_sells_and_discounted_takers_give_less() {
    let mut ledger = new_ledger();
    // 2% × 0.3 × 100 = 0.6
    let event = make_match(market(won("Up")), leg(OTHER, "sell", UP, "100", "0.3", &d("0.6")), vec![free(ME, "buy", UP, "100", "0.3")]);
    ledger.add_match(&event, true).unwrap();
    let current = &ledger.rounds[&1001];
    assert_eq!(current.rebate_usd, d("0.15"));
    assert_eq!(share(current, UP), d("100"));
    assert_eq!(current.pnl(), Some(d("100") - d("30") + d("0.15")));
    // 吃单方有九折优惠, 实付 1.8% 而不是 2%
    let mut ledger = new_ledger();
    let event = make_match(market(spec()), leg(OTHER, "sell", UP, "100", "0.3", &d("0.54")), vec![free(ME, "buy", UP, "100", "0.3")]);
    ledger.add_match(&event, true).unwrap();
    assert_eq!(ledger.rounds[&1001].rebate_usd, d("0.135"));
}

#[test]
fn rebates_are_capped_by_the_fee_actually_paid() {
    let rate = d("0.25");
    let taker_fee = d("0.02") * d("0.3") * d("200") / d("0.7"); // 按均价 0.70 计
    let taker = leg(OTHER, "buy", UP, "200", "0.7", &taker_fee);
    let makers = vec![free(ME, "sell", UP, "100", "0.6"), free(OTHER2, "sell", UP, "100", "0.8")];
    let rebates = maker_rebates(&taker, &makers, &json!(200), &rate).unwrap();
    let wanted = [d("0.25") * d("0.02") * d("0.4") * d("100") / d("0.6"), d("0.25") * d("0.02") * d("0.2") * d("100") / d("0.8")];
    let pool = &rate * &taker_fee;
    assert!(&wanted[0] + &wanted[1] > pool);
    assert!(close(&(&rebates[0].0 + &rebates[1].0), &from_wei(&json!(wei(&pool))).unwrap()));
    assert!(close(&(&rebates[0].0 / &rebates[1].0), &(&wanted[0] / &wanted[1])));
    assert_eq!((rebates[0].1.clone(), rebates[1].1.clone()), (d("0.6"), d("0.8")));

    // 没到上限时不往上凑: 均价 0.50 -> 4 份, 吃单价 0.40 与 0.60
    let taker_fee = d("4");
    let taker = leg(OTHER, "buy", UP, "200", "0.5", &taker_fee);
    let makers = vec![free(ME, "sell", UP, "100", "0.4"), free(OTHER2, "buy", DOWN, "100", "0.4")];
    let rebates = maker_rebates(&taker, &makers, &json!(200), &rate).unwrap();
    assert_eq!(rebates[0], (d("0.5"), d("0.4")));
    assert!(close(&rebates[1].0, &(d("0.25") * d("0.02") * d("0.4") * d("100") / d("0.6"))));
    assert_eq!(rebates[1].1, d("0.6"));
    assert!(&rebates[0].0 + &rebates[1].0 < &rate * &taker_fee);
}

#[test]
fn no_rebate_cases() {
    let taker = leg(OTHER, "buy", UP, "100", "0.5", &d("2"));
    let makers = vec![free(ME, "sell", UP, "100", "0.5")];
    let zero = vec![(Dec::zero(), Dec::zero())];
    assert_eq!(maker_rebates(&taker, &makers, &json!(200), &d("0")).unwrap(), zero); // 返佣比例为 0
    assert_eq!(maker_rebates(&taker, &makers, &json!(0), &d("0.25")).unwrap(), zero); // 市场不收手续费
    assert_eq!(maker_rebates(&taker, &makers, &Value::Null, &d("0.25")).unwrap(), zero);
    assert_eq!(maker_rebates(&taker, &[], &json!(200), &d("0.25")).unwrap(), vec![]);
    let unpaid = free(OTHER, "buy", UP, "100", "0.5");
    assert_eq!(maker_rebates(&unpaid, &makers, &json!(200), &d("0.25")).unwrap(), zero); // 吃单方没付手续费
    let mut ledger = ledger_of(&[ME], 0);
    ledger.add_match(&make_match(market(spec()), taker, makers), true).unwrap();
    assert_eq!(&ledger.rounds[&1001].rebate_usd + &ledger.rounds[&1001].rebate_shares_usd, d("0"));
    assert_eq!(share(&ledger.rounds[&1001], UP), d("-100"));
}

#[test]
fn taker_fill_prices() {
    let taker = free(OTHER, "buy", UP, "10", "0.6");
    assert_eq!(taker_fill_price(&taker, &free(ME, "sell", UP, "10", "0.6")).unwrap(), d("0.6"));
    assert_eq!(taker_fill_price(&taker, &free(ME, "buy", DOWN, "10", "0.41")).unwrap(), d("0.59"));
    assert_eq!(fee_token(&json!({"quoteType": "Bid"})), Token::Shares);
    assert_eq!(fee_token(&json!({"quoteType": "Ask", "fee": {}})), Token::Collateral);
    assert_eq!(fee_token(&json!({"quoteType": "Ask", "fee": {"type": "shares"}})), Token::Shares);
    assert_eq!(fee_token(&json!({"quoteType": "Bid", "fee": {"type": "OTHER"}})), Token::Shares);
}

#[test]
fn trade_between_own_accounts() {
    let event = make_match(market(won("Up")), leg(ME, "buy", UP, "100", "0.5", &d("2")), vec![free(ME2, "sell", UP, "100", "0.5")]);
    let (mut mine, mut other, mut both) = (ledger_of(&[ME], 2500), ledger_of(&[ME2], 2500), ledger_of(&[ME, ME2], 2500));
    assert_eq!(mine.add_match(&event, true).unwrap(), 1);
    assert_eq!(other.add_match(&event, true).unwrap(), 1);
    // 合并账本里这条事件会从两个地址各拉到一次, 只处理一次, 但两腿都记
    assert_eq!(both.add_match(&event, true).unwrap(), 2);
    assert_eq!(both.add_match(&event, true).unwrap(), 0);
    assert_eq!(mine.rounds[&1001].pnl(), Some(d("48")));
    // 卖方: 收 50, 少 100 份 Up(-100), 外加 0.5 份返佣
    assert_eq!(other.rounds[&1001].pnl(), Some(d("50") - d("100") + d("0.5")));
    let combined = &both.rounds[&1001];
    assert_eq!(share(combined, UP), d("-1.5")); // 98 - 100 + 0.5
    assert_eq!(combined.pnl().unwrap(), mine.rounds[&1001].pnl().unwrap() + other.rounds[&1001].pnl().unwrap());
    assert_eq!(combined.fills, 2);
}

#[test]
fn split_merge_redeem_and_refund() {
    let mut ledger = new_ledger();
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", market(won("tie")), "10"), true).unwrap());
    assert!(ledger.add_activity(ME, &make_activity("MERGE", market(won("tie")), "4"), true).unwrap());
    let current = &ledger.rounds[&1001];
    assert_eq!(current.shares, vec![(UP, d("6")), (DOWN, d("6"))]);
    assert_eq!((current.split_cost.clone(), current.merge_proceeds.clone()), (d("10"), d("4")));
    assert_eq!(current.payout(), d("6"));
    assert_eq!(current.pnl(), Some(d("0")));

    // 赎回不用记; 退款记不了, 提醒一声
    let mut ledger = new_ledger();
    assert!(!ledger.add_activity(ME, &make_activity("REDEEM", market(won("Up")), "98"), true).unwrap());
    assert!(ledger.rounds.is_empty());
    assert!(!ledger.add_activity(ME, &make_activity("REFUND", market(won("Up")), "5"), true).unwrap());
    assert_eq!(ledger.unhandled, vec!["REFUND 事件未计入盈亏: 市场 1001 数量 5.00 时间 2026-12-02T16:02:00.000Z"]);

    // 不是本账户的、别的系列的、重复的都不记
    let mut ledger = new_ledger();
    let event = make_activity("SPLIT", market(spec()), "10");
    assert!(!ledger.add_activity(OTHER, &event, true).unwrap());
    let elsewhere = MarketSpec { series: "x", ..spec() };
    assert!(!ledger.add_activity(ME, &make_activity("SPLIT", market(elsewhere), "1"), true).unwrap());
    assert!(ledger.add_activity(ME, &event, true).unwrap());
    assert!(!ledger.add_activity(ME, &event, true).unwrap());
    assert_eq!(ledger.rounds[&1001].split_cost, d("10"));
}

#[test]
fn unsettled_round_then_refresh() {
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(market(spec()), ME, UP, "100", "0.5"), true).unwrap();
    let current = &ledger.rounds[&1001];
    assert!(!current.settled());
    assert_eq!(current.pnl(), None);
    assert_eq!(current.payout(), d("0"));
    assert_eq!(current.result(), OPEN_LABEL);
    assert_eq!(ledger.unsettled_market_ids(), vec![1001]);
    ledger.update_market(&market(won("Up")));
    assert_eq!(ledger.rounds[&1001].pnl(), Some(d("48")));
    assert_eq!(ledger.unsettled_market_ids(), Vec::<i64>::new());
    ledger.update_market(&market(MarketSpec { id: 4242, ..won("Up") })); // 不认识的市场直接忽略
    assert_eq!(ledger.rounds.len(), 1);

    // 成交按时间倒序返回: 先看到结算后的快照, 再看到同一市场结算前的旧快照, 不能被旧的盖掉
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(market(won("Up")), ME, UP, "100", "0.5"), true).unwrap();
    ledger.add_match(&taker_buy(market(spec()), ME, UP, "100", "0.5"), true).unwrap();
    assert!(ledger.rounds[&1001].settled());
    assert_eq!(ledger.rounds[&1001].pnl(), Some(d("96")));
}

#[test]
fn status_is_not_trusted_during_top_up() {
    let mut ledger = new_ledger();
    let at = |id: i64, offset: i64, winner: Option<&'static str>| MarketSpec { id, start: MIDNIGHT + offset, winner, ..spec() };
    ledger.add_match(&taker_buy(market(at(1001, 0, Some("Up"))), ME, UP, "100", "0.5"), true).unwrap();
    // 已结算的轮次: 补拉到的成交照常补记
    ledger.add_match(&taker_buy(market(at(1001, 0, Some("Up"))), ME, UP, "50", "0.5"), false).unwrap();
    assert_eq!(ledger.rounds[&1001].pnl(), Some(d("72")));
    // 还没结算的轮次: 补拉阶段看到"已结算"也不采信
    ledger.add_match(&taker_buy(market(at(1002, 300, None)), ME, UP, "10", "0.5"), true).unwrap();
    ledger.add_match(&taker_buy(market(at(1002, 300, Some("Up"))), ME, UP, "10", "0.5"), false).unwrap();
    assert!(!ledger.rounds[&1002].settled());
    assert_eq!(ledger.rounds[&1002].fills, 2);
    // 补拉阶段才第一次出现的轮次: 无法确认成交完整, 当作未结算
    ledger.add_match(&taker_buy(market(at(1003, 600, Some("Up"))), ME, UP, "10", "0.5"), false).unwrap();
    ledger.add_activity(ME, &make_activity("SPLIT", market(at(1004, 900, Some("Up"))), "1"), false).unwrap();
    for market_id in [1003, 1004] {
        assert!(!ledger.rounds[&market_id].settled());
        assert_eq!(ledger.rounds[&market_id].pnl(), None);
        assert_eq!(ledger.rounds[&market_id].result(), OPEN_LABEL);
    }
    let report = build_report("x", &ledger, &shanghai(), None, None);
    assert_eq!(report.total.rounds, 1);
    assert_eq!(report.total.open_rounds, 3);
    assert_eq!(report.warnings, Vec::<String>::new());
}

#[test]
fn rounds_are_grouped_by_the_day_they_start() {
    let mut ledger = new_ledger();
    let at = |id: i64, offset: i64, winner: &'static str| MarketSpec { id, start: MIDNIGHT + offset, winner: Some(winner), ..spec() };
    // 12 月 2 日 23:55 开始的一轮(成交在零点以后)、3 日的两轮、4 日的一轮
    ledger.add_match(&taker_buy(market(at(1, -300, "Up")), ME, UP, "100", "0.5"), true).unwrap();
    ledger.add_match(&taker_buy(market(at(2, 0, "Down")), ME, UP, "100", "0.5"), true).unwrap();
    ledger.add_match(&taker_buy(market(at(3, 300, "Up")), ME, UP, "10", "0.5"), true).unwrap();
    ledger.add_match(&taker_buy(market(at(4, 86400, "Up")), ME, UP, "10", "0.5"), true).unwrap();
    let zone = shanghai();
    let report = build_report("我", &ledger, &zone, None, None);
    let days: Vec<(String, u64, u64, u64, Dec)> = report
        .daily
        .iter()
        .map(|stat| (stat.day.unwrap().to_string(), stat.rounds, stat.wins, stat.losses, stat.pnl.clone()))
        .collect();
    assert_eq!(
        days,
        vec![
            ("2026-12-02".to_string(), 1, 1, 0, d("48")),
            ("2026-12-03".to_string(), 2, 1, 1, d("-45.2")),
            ("2026-12-04".to_string(), 1, 1, 0, d("4.8")),
        ]
    );
    assert_eq!(report.total.rounds, 4);
    assert_eq!(report.total.win_rate(), Some(d("0.75")));
    assert_eq!(report.total.roi(), Some(d("7.6") / d("110")));
    assert_eq!(report.addresses, vec![ME]);
    let day = |text: &str| Some(clock::parse_date(text).unwrap());
    let only = build_report("我", &ledger, &zone, day("2026-12-03"), day("2026-12-03"));
    assert_eq!(only.rounds.iter().map(|round| round.market_id).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(only.total.pnl, d("-45.2"));
}

#[test]
fn reports_warn_about_negative_holdings_and_closed_rounds_without_a_result() {
    let mut ledger = ledger_of(&[ME], 0);
    let sold = make_match(market(spec()), leg(ME, "sell", UP, "100", "0.5", &d("1")), vec![free(OTHER, "buy", UP, "100", "0.5")]);
    ledger.add_match(&sold, true).unwrap();
    let closed = MarketSpec { id: 1002, start: MIDNIGHT + 300, status: Some("RESOLVED"), ..spec() };
    ledger.add_match(&taker_buy(market(closed), ME, UP, "10", "0.5"), true).unwrap();
    let report = build_report("x", &ledger, &shanghai(), None, None);
    assert_eq!(
        report.warnings,
        vec![
            "有 1 轮算出的持仓为负(如 btc-updown-5m-1796227200): 说明有份额来自统计范围之外(更早的成交或链上转入), \
             这几轮盈亏可能不准, 可调大 --lookback-hours 重试"
                .to_string(),
            "有 1 轮已关闭但拿不到胜负结果(如 btc-updown-5m-1796227500), 按未结算处理".to_string(),
        ]
    );
}

#[test]
fn splits_reach_outcomes_that_turn_up_later() {
    // 活动里带的市场快照没有方向(抓到的真实记录都带着, 这里防的是哪天不带): 拆分花掉的钱记了, 份额先没处放
    let mut bare = market(spec());
    bare.as_object_mut().unwrap().remove("outcomes");
    let mut ledger = new_ledger();
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", bare.clone(), "10"), true).unwrap());
    assert!(ledger.add_activity(ME, &make_activity("MERGE", bare.clone(), "4"), true).unwrap());
    let current = &ledger.rounds[&1001];
    assert!(current.shares.is_empty() && !current.settled());
    assert_eq!((current.split_cost.clone(), current.merge_proceeds.clone()), (d("10"), d("4")));
    assert_eq!(ledger.unsettled_market_ids(), vec![1001], "没结算的轮次会再去查市场");
    // 查到市场以后, 两个方向都有拆出来还没合并的 6 份; 和一开始就带着方向时算出来的一样
    ledger.update_market(&market(won("Up")));
    let current = &ledger.rounds[&1001];
    assert_eq!(current.shares, vec![(UP, d("6")), (DOWN, d("6"))]);
    assert_eq!(current.payout(), d("6"));
    assert_eq!(current.pnl(), Some(d("0")));
    // 之后的拆分照常两边各加
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", market(won("Up")), "1"), true).unwrap());
    assert_eq!(ledger.rounds[&1001].shares, vec![(UP, d("7")), (DOWN, d("7"))]);

    // 先有一笔成交认识了 Up(到手 98 份), 再拆分 10 份, 最后才知道还有 Down
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(bare.clone(), ME, UP, "100", "0.5"), true).unwrap();
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", bare.clone(), "10"), true).unwrap());
    assert_eq!(ledger.rounds[&1001].shares, vec![(UP, d("108"))]);
    ledger.update_market(&market(won("Down")));
    let current = &ledger.rounds[&1001];
    assert_eq!(current.shares, vec![(UP, d("108")), (DOWN, d("10"))]);
    assert_eq!(current.pnl(), Some(d("-50")), "花了 50 + 10, Down 赢了拿回 10");

    // 拆分在前、成交在后: 成交才第一次提到的方向也带着之前拆出来的份额
    let mut ledger = new_ledger();
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", bare.clone(), "10"), true).unwrap());
    ledger.add_match(&taker_buy(bare.clone(), ME, DOWN, "100", "0.5"), true).unwrap();
    assert_eq!(ledger.rounds[&1001].shares, vec![(DOWN, d("108"))]);
    ledger.update_market(&market(won("Up")));
    assert_eq!(ledger.rounds[&1001].shares, vec![(DOWN, d("108")), (UP, d("10"))]);
    assert_eq!(ledger.rounds[&1001].pnl(), Some(d("-50")));

    // 拆分在前; 之后一笔成交里我挂的是买 Down, 返佣却是按吃单方的方向发的 Up 份额:
    // 返佣才第一次提到的 Up, 同样带着之前拆出来的 10 份
    let mut ledger = new_ledger();
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", bare.clone(), "10"), true).unwrap());
    let fee = d("0.02") * d("0.4") * d("100") / d("0.6");
    let crossed = make_match(
        bare,
        leg(OTHER, "buy", UP, "100", "0.6", &fee),
        vec![free(ME, "buy", DOWN, "40", "0.4"), free(OTHER2, "sell", UP, "60", "0.6")],
    );
    ledger.add_match(&crossed, true).unwrap();
    let rebate = d("0.25") * d("0.02") * d("0.4") * d("40") / d("0.6");
    let current = &ledger.rounds[&1001];
    assert_eq!(share(current, DOWN), d("50"));
    assert!(close(&share(current, UP), &(d("10") + rebate)), "{:?}", current.shares);
}

/// 核对持仓时用的假接口: 活动和持仓各有几页, 一页一页给。
struct Platform {
    activity: Vec<Vec<Value>>,
    positions: Vec<Vec<Value>>,
}

impl Api for Platform {
    fn get(&self, path: &str, query: &client::Query) -> Result<Value, crate::api::ApiError> {
        let pages = if path == format!("/account/{ME}/activity") {
            assert_eq!(query.get("eventTypes"), Some("REDEEM,MERGE,SPLIT"));
            &self.activity
        } else if path == format!("/positions/{ME}") {
            assert_eq!(query.get("includeLost"), Some("true"));
            &self.positions
        } else {
            panic!("没料到的请求: {path}")
        };
        let page = query.get("after").map_or(0, |cursor| cursor.parse::<usize>().unwrap());
        let cursor = if page + 1 < pages.len() { json!((page + 1).to_string()) } else { Value::Null };
        Ok(json!({"success": true, "cursor": cursor, "data": pages.get(page).cloned().unwrap_or_default()}))
    }
}

/// 一条赎回记录。
fn redeem(spec: MarketSpec, index: i64, amount: &str) -> Value {
    let mut event = make_activity("REDEEM", market(spec), amount);
    event["outcome"] = json!({"indexSet": index, "name": if index == UP { "Up" } else { "Down" }});
    event
}

/// 一条持仓记录; `id` 给 `None` 就不带编号。
fn position(id: Option<&str>, market_id: i64, index: i64, amount: &str) -> Value {
    let mut row = json!({"market": {"id": market_id}, "outcome": {"indexSet": index}, "amount": wei(&d(amount))});
    if let Some(id) = id {
        row["id"] = json!(id);
    }
    row
}

fn verified(ledger: &Ledger, platform: &Platform) -> (usize, Vec<String>) {
    let rounds: Vec<RoundPnl> = ledger.rounds.values().cloned().collect();
    verify_holdings(platform, ME, &rounds, None).unwrap()
}

#[test]
fn holdings_are_checked_against_the_platform() {
    // 买到 98 份 Up, 赢了; 平台上还拿着 98 份
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(market(won("Up")), ME, UP, "100", "0.5"), true).unwrap();
    let holding = Platform { activity: vec![], positions: vec![vec![position(Some("p1"), 1001, UP, "98")]] };
    assert_eq!(verified(&ledger, &holding), (2, vec![]));
    // 赎回了: 持仓没了, 活动里有一条赎回
    let redeemed = Platform { activity: vec![vec![redeem(won("Up"), UP, "98")]], positions: vec![] };
    assert_eq!(verified(&ledger, &redeemed), (2, vec![]));
    // 对不上的照样报
    let short = Platform { activity: vec![], positions: vec![vec![position(Some("p1"), 1001, UP, "90")]] };
    assert_eq!(verified(&ledger, &short), (2, vec!["btc-updown-5m-1796227200 Up: 算出 98.000000, 平台 90.000000".to_string()]));
    let twice = Platform { activity: vec![vec![redeem(won("Up"), UP, "98"), redeem(won("Up"), UP, "98")]], positions: vec![] };
    assert_eq!(verified(&ledger, &twice).1.len(), 1, "两笔不同的赎回(交易不同)都要算");
    // 没结算的轮次不核对, 也就不用去问平台
    let mut open = new_ledger();
    open.add_match(&taker_buy(market(spec()), ME, UP, "100", "0.5"), true).unwrap();
    assert_eq!(verified(&open, &Platform { activity: vec![vec![json!("不会被读到")]], positions: vec![] }), (0, vec![]));
}

#[test]
fn records_repeated_across_pages_are_counted_once() {
    let mut ledger = new_ledger();
    ledger.add_match(&taker_buy(market(won("Up")), ME, UP, "100", "0.5"), true).unwrap();
    // 同一条赎回在两页里各出现一次(翻页的时候账户正好有新动静, 记录往后挪了一位)
    let event = redeem(won("Up"), UP, "98");
    let repeated = Platform { activity: vec![vec![event.clone()], vec![event.clone()], vec![event]], positions: vec![] };
    assert_eq!(verified(&ledger, &repeated), (2, vec![]));
    // 同一条持仓出现两次: 有编号的认编号
    let row = position(Some("p1"), 1001, UP, "98");
    let repeated = Platform { activity: vec![], positions: vec![vec![row.clone()], vec![row]] };
    assert_eq!(verified(&ledger, &repeated), (2, vec![]));
    // 没有编号的认 (市场, 方向)
    let row = position(None, 1001, UP, "98");
    let repeated = Platform { activity: vec![], positions: vec![vec![row.clone(), row]] };
    assert_eq!(verified(&ledger, &repeated), (2, vec![]));
    // 编号不同的两条是两笔持仓, 加起来算(和原来一样)
    let parts = Platform {
        activity: vec![],
        positions: vec![vec![position(Some("p1"), 1001, UP, "40")], vec![position(Some("p2"), 1001, UP, "58")]],
    };
    assert_eq!(verified(&ledger, &parts), (2, vec![]));

    // 拆了 10 份, 结算后一笔交易把两个方向各赎回 10 份: 两条赎回只差在方向上, 不能当成重复
    let mut ledger = new_ledger();
    assert!(ledger.add_activity(ME, &make_activity("SPLIT", market(won("tie")), "10"), true).unwrap());
    let split = make_activity("SPLIT", market(won("tie")), "10");
    let mut up = redeem(won("tie"), UP, "10");
    let mut down = redeem(won("tie"), DOWN, "10");
    up["transactionHash"] = json!("0xboth");
    down["transactionHash"] = json!("0xboth");
    let both = Platform { activity: vec![vec![up.clone(), down.clone()], vec![down.clone(), split.clone()], vec![split.clone()]], positions: vec![] };
    assert_eq!(verified(&ledger, &both), (2, vec![]));
    // 少了 Down 的那条赎回就对不上: 说明上面确实两条都算了
    let one = Platform { activity: vec![vec![up, split.clone()]], positions: vec![] };
    assert_eq!(verified(&ledger, &one), (2, vec!["btc-updown-5m-1796227200 Down: 算出 10.000000, 平台 0.000000".to_string()]));
    // 还没赎回: 两个方向各拿着 10 份。持仓记录没有编号时, 同一个市场的两个方向也是两条
    let held = Platform {
        activity: vec![vec![split]],
        positions: vec![vec![position(None, 1001, UP, "10"), position(None, 1001, DOWN, "10")], vec![position(None, 1001, DOWN, "10")]],
    };
    assert_eq!(verified(&ledger, &held), (2, vec![]));

    // 同一笔交易里先拆 10 份、又合并 10 份: 两条记录只差在是哪种活动上, 也不能当成重复
    let mut ledger = new_ledger();
    let mut split = make_activity("SPLIT", market(won("tie")), "10");
    let mut merge = make_activity("MERGE", market(won("tie")), "10");
    split["transactionHash"] = json!("0xround-trip");
    merge["transactionHash"] = json!("0xround-trip");
    assert!(ledger.add_activity(ME, &split, true).unwrap() && ledger.add_activity(ME, &merge, true).unwrap());
    assert_eq!(ledger.rounds[&1001].shares, vec![(UP, d("0")), (DOWN, d("0"))]);
    let round_trip = Platform { activity: vec![vec![split, merge]], positions: vec![] };
    assert_eq!(verified(&ledger, &round_trip), (2, vec![]));
}
