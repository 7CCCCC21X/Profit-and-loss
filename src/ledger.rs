//! 记账核心: 把一组地址的成交与拆分/合并, 累计成每一轮的盈亏, 再按天汇总。
//!
//! 份额和金额都是 18 位小数的整数串, 全程用十进制精确计算。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use jiff::civil::Date;
use serde_json::Value;

use crate::client::{self, Api};
use crate::clock::{self, Zone};
use crate::dec::{Dec, Rounding};
use crate::error::{Error, Res};
use crate::py::{int_of, repr, text_of, text_or_empty, truthy};

pub const TIE_LABEL: &str = "平局";
pub const OPEN_LABEL: &str = "未结算";

fn constant(text: &str) -> Dec {
    Dec::parse(text).expect("常数的写法没问题")
}

static BPS: LazyLock<Dec> = LazyLock::new(|| constant("10000"));
/// 小于这个数的份额差当作没有
pub static DUST: LazyLock<Dec> = LazyLock::new(|| constant("0.000001"));
/// 平台的持仓接口不返回不足 0.01 份的零头
static HIDDEN_DUST: LazyLock<Dec> = LazyLock::new(|| constant("0.01"));

/// 18 位小数的整数串 -> 十进制数(1e18 = 1 USDT 或 1 份)。
pub fn from_wei(value: &Value) -> Res<Dec> {
    match value {
        Value::Null => Ok(Dec::zero()),
        Value::String(text) if text.is_empty() => Ok(Dec::zero()),
        Value::String(text) => Dec::parse_wei(text).ok_or_else(|| Error::usage(format!("数量不是数字: {}", repr(value)))),
        other => {
            let text = text_of(other);
            Dec::parse_wei(&text).ok_or_else(|| Error::usage(format!("数量不是数字: {}", repr(other))))
        }
    }
}

/// `str(值 or "").upper()`
fn upper(value: &Value) -> String {
    text_or_empty(value).to_uppercase()
}

fn lower(value: &Value) -> String {
    text_or_empty(value).to_lowercase()
}

/// 整数编号: 只认 JSON 里的数字。
fn number_id(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    number.as_i64().or_else(|| number.as_f64().filter(|x| x.fract() == 0.0 && x.abs() < 9e15).map(|x| x as i64))
}

/// 一腿成交买卖的是哪个方向。
fn index_of(leg: &Value) -> Res<i64> {
    int_of(&leg["outcome"]["indexSet"]).ok_or_else(|| Error::usage("成交记录里缺少方向(outcome.indexSet)"))
}

/// 金额显示成两位小数、带千分位; `signed` 时非零的数带正负号。
pub fn fmt_money(value: &Dec, signed: bool) -> String {
    let mut amount = value.quantize(-2, Rounding::HalfUp);
    if amount.is_zero() {
        amount = Dec::zero().quantize(-2, Rounding::HalfUp); // 避免出现 -0.00
    }
    amount.format_fixed(2, signed && !amount.is_zero(), true)
}

pub fn fmt_money_opt(value: Option<&Dec>, signed: bool) -> String {
    value.map_or_else(|| "-".to_string(), |value| fmt_money(value, signed))
}

/// 比例显示成一位小数的百分数。
pub fn fmt_pct(value: Option<&Dec>) -> String {
    match value {
        None => "-".into(),
        Some(value) => format!("{}%", (value * Dec::from(100)).quantize(-1, Rounding::HalfUp)),
    }
}

// --------------------------------------------------------------------------- //
// 市场
// --------------------------------------------------------------------------- //
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub name: Value,
    pub index_set: Value,
    pub status: Value,
}

/// 市场对象里计算要用到的那几个字段。接口里的 market 对象很大, 逐条成交都带一份。
#[derive(Clone, Debug, PartialEq)]
pub struct Market {
    pub id: Value,
    pub title: String,
    pub status: Value,
    pub category_slug: Value,
    pub series_slug: Value,
    pub fee_rate_bps: Value,
    pub outcomes: Vec<Outcome>,
    pub start_price: Value,
    pub end_price: Value,
}

impl Market {
    pub fn slim(market: &Value) -> Market {
        let variant = market["variantData"].as_object();
        let price = |name: &str| match variant.and_then(|variant| variant.get(name)) {
            Some(value) => value.clone(),
            None => market[name].clone(),
        };
        let title = [&market["title"], &market["question"]].into_iter().find(|value| truthy(value));
        Market {
            id: market["id"].clone(),
            title: title.map(text_of).unwrap_or_default(),
            status: market["status"].clone(),
            category_slug: market["categorySlug"].clone(),
            series_slug: market["seriesSlug"].clone(),
            fee_rate_bps: market["feeRateBps"].clone(),
            outcomes: market["outcomes"]
                .as_array()
                .map(|outcomes| {
                    outcomes
                        .iter()
                        .map(|outcome| Outcome {
                            name: outcome["name"].clone(),
                            index_set: outcome["indexSet"].clone(),
                            status: outcome["status"].clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            start_price: price("startPrice"),
            end_price: price("endPrice"),
        }
    }

    pub fn status_upper(&self) -> String {
        upper(&self.status)
    }
}

/// 结算后每份各方向能兑回多少 USDT; 尚未结算返回 `None`。
///
/// 胜出方向 status 为 WON。开始价与结束价相同的平局里, 接口会把两个方向都标成
/// WON(而 resolution 字段仍写 Up), 链上实际每份各兑 0.5, 所以按 WON 的个数均分。
pub fn outcome_payouts(market: &Market) -> Option<Vec<(i64, Dec)>> {
    if market.status_upper() != "RESOLVED" {
        return None;
    }
    let won = |outcome: &Outcome| upper(&outcome.status) == "WON";
    let winners = market.outcomes.iter().filter(|outcome| won(outcome)).count();
    if winners == 0 {
        return None;
    }
    let share = Dec::one() / Dec::from(winners);
    let mut payouts: Vec<(i64, Dec)> = Vec::with_capacity(market.outcomes.len());
    for outcome in &market.outcomes {
        let Some(index) = int_of(&outcome.index_set) else {
            continue;
        };
        let value = if won(outcome) { share.clone() } else { Dec::zero() };
        match payouts.iter_mut().find(|(known, _)| *known == index) {
            Some(slot) => slot.1 = value,
            None => payouts.push((index, value)),
        }
    }
    Some(payouts)
}

/// 手续费以什么扣。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// 份额(买入)
    Shares,
    /// USDT(卖出)
    Collateral,
}

/// 这一腿的手续费以什么扣。
pub fn fee_token(leg: &Value) -> Token {
    match upper(&leg["fee"]["type"]).as_str() {
        "SHARES" => Token::Shares,
        "COLLATERAL" => Token::Collateral,
        _ if lower(&leg["quoteType"]) == "bid" => Token::Shares,
        _ => Token::Collateral,
    }
}

/// 某笔挂单成交对吃单方而言的价格。
///
/// 挂单与吃单在同一个方向上(一买一卖)时就是挂单价; 方向互补(一方买 Up、另一方买 Down,
/// 或双方各卖一边)时是 1 - 挂单价。
pub fn taker_fill_price(taker: &Value, maker: &Value) -> Res<Dec> {
    let maker_price = from_wei(&maker["price"])?;
    Ok(if index_of(maker)? == index_of(taker)? { maker_price } else { Dec::one() - maker_price })
}

/// 吃单方这笔成交实际付出(买入)或收到(卖出, 未扣手续费)的 USDT: 按各笔挂单的价格逐笔加总。
///
/// 接口里吃单腿的 price 是一个均价, 但当一笔买入同时吃到"同方向的卖单"和"互补方向的买单"
/// 且价位不止一个时, 它的加权方式有误, 与链上按真实均价算出的手续费对不上; 逐笔加总则
/// 完全吻合。挂单明细与吃单数量对不上时返回 `None`, 调用方退回使用均价。
pub fn taker_notional(taker: &Value, makers: &[Value]) -> Res<Option<Dec>> {
    if makers.is_empty() {
        return Ok(None);
    }
    let mut total = Dec::zero();
    for maker in makers {
        total += from_wei(&maker["amount"])?;
    }
    if (total - from_wei(&taker["amount"])?).abs() > *DUST {
        return Ok(None);
    }
    let mut notional = Dec::zero();
    for maker in makers {
        notional += taker_fill_price(taker, maker)? * from_wei(&maker["amount"])?;
    }
    Ok(Some(notional))
}

/// 挂单明细写全了吗: 各笔挂单的数量加起来够得上吃单方的数量。
///
/// 接口里一笔成交刚出现的那一两秒, makers 可能只写了一部分(实测约一秒后补齐, 吃单方那一腿不变);
/// 写全了的事件两边分毫不差。
pub fn makers_complete(taker: &Value, makers: &[Value]) -> Res<bool> {
    let mut total = Dec::zero();
    for maker in makers {
        total += from_wei(&maker["amount"])?;
    }
    Ok(from_wei(&taker["amount"])? - total <= *DUST)
}

/// 一条成交事件里每笔挂单拿到的返佣, 与 makers 一一对应: (数量, 对应的吃单方成交价)。
///
/// 返佣以吃单方的手续费币种发放: 对方买入时是对方那个方向的份额, 对方卖出时是 USDT。
/// 规则是用挂单账户的链上持仓逐笔反推并核对过的:
///   1. 吃单手续费按整笔成交的加权均价 P 计算: 费率 × min(P, 1-P) × 份额;
///      买入时以份额扣(再除以 P), 卖出时以 USDT 扣。
///   2. 每笔挂单的返佣 = 返佣比例 × 费率 × min(p, 1-p) × 该笔份额, p 是这笔挂单对应的
///      吃单方价格(份额返佣再除以 p)。
///   3. 一条事件里所有挂单的返佣合计不超过"返佣比例 × 吃单方实付手续费", 超出时
///      按比例缩减(一笔吃单吃到多个价位时才会出现)。
///
/// 费率取吃单方实际被收取的费率: 有邀请折扣的账户低于市场的 feeRateBps(实测为九折),
/// 这里用实付手续费反推折扣, 取到百分位以消除舍入误差。
pub fn maker_rebates(taker: &Value, makers: &[Value], fee_rate_bps: &Value, rebate_rate: &Dec) -> Res<Vec<(Dec, Dec)>> {
    let nothing = || Ok(makers.iter().map(|_| (Dec::zero(), Dec::zero())).collect());
    let paid = from_wei(&taker["fee"]["amount"])?;
    if makers.is_empty() || !truthy(fee_rate_bps) || !rebate_rate.is_positive() || !paid.is_positive() {
        return nothing();
    }
    let in_shares = fee_token(taker) == Token::Shares;
    // 费率为 100% 时每份的手续费, 以手续费币种计
    let unit_fee = |price: &Dec| -> Dec {
        if !price.is_positive() || *price >= Dec::one() {
            return Dec::zero();
        }
        let fee = price.clone().min(Dec::one() - price);
        if in_shares { fee / price } else { fee }
    };

    let mut prices = Vec::with_capacity(makers.len());
    let mut sizes = Vec::with_capacity(makers.len());
    for maker in makers {
        prices.push(taker_fill_price(taker, maker)?);
        sizes.push(from_wei(&maker["amount"])?);
    }
    let total = Dec::sum(&sizes);
    if !total.is_positive() {
        return nothing();
    }
    let weighted: Vec<Dec> = prices.iter().zip(&sizes).map(|(price, size)| price * size).collect();
    let average = Dec::sum(&weighted) / &total;
    let rate_text = text_of(fee_rate_bps);
    let market_rate = Dec::parse(&rate_text)
        .ok_or_else(|| Error::usage(format!("市场的手续费率不是数字: {}", repr(fee_rate_bps))))?
        / &*BPS;
    let full = &market_rate * unit_fee(&average) * &total; // 不打折时应收的手续费
    if !full.is_positive() {
        return nothing();
    }
    let discount = (&paid / &full).quantize(-2, Rounding::HalfUp).min(Dec::one());
    let charged_rate = &market_rate * discount;

    let wanted: Vec<Dec> =
        prices.iter().zip(&sizes).map(|(price, size)| rebate_rate * &charged_rate * unit_fee(price) * size).collect();
    let pool = rebate_rate * &paid;
    let total_wanted = Dec::sum(&wanted);
    let scale = if total_wanted > pool { &pool / &total_wanted } else { Dec::one() };
    Ok(wanted.into_iter().zip(prices).map(|(amount, price)| (amount * &scale, price)).collect())
}

// --------------------------------------------------------------------------- //
// 每一轮的账
// --------------------------------------------------------------------------- //
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Taker,
    Maker,
}

/// 账户在某一轮(一个市场)里的全部现金流与结算。金额单位都是 USDT。
#[derive(Clone, Debug)]
pub struct RoundPnl {
    /// 市场快照。排行榜里一轮的每个地址各有一本账, 它们共用同一份快照
    pub market: Arc<Market>,
    pub market_id: i64,
    /// 结算时持有的份额: (方向, 数量), 按第一次出现的先后排
    pub shares: Vec<(i64, Dec)>,
    pub outcome_names: Vec<(i64, String)>,
    /// 买入花掉的 USDT
    pub buy_cost: Dec,
    /// 卖出成交额(未扣手续费)
    pub sell_proceeds: Dec,
    /// 以 USDT 扣的手续费(吃单卖出)
    pub fee_collateral: Dec,
    /// 以份额扣的手续费, 按成交价折合 USDT(吃单买入)
    pub fee_shares_usd: Dec,
    /// 拆分: 1 USDT -> 两个方向各 1 份
    pub split_cost: Dec,
    /// 合并: 两个方向各 1 份 -> 1 USDT
    pub merge_proceeds: Dec,
    /// 挂单返佣里直接发 USDT 的部分
    pub rebate_usd: Dec,
    /// 挂单返佣里发份额的部分, 按成交价折合 USDT(已含在持仓里)
    pub rebate_shares_usd: Dec,
    /// 成交额 = Σ 价格 × 份额
    pub volume: Dec,
    pub fills: u64,
    pub taker_fills: u64,
    pub maker_fills: u64,
    /// 第一笔、最后一笔成交的时刻(微秒)
    pub first_fill_at: Option<i64>,
    pub last_fill_at: Option<i64>,
    /// 成交是否确定拉全了。补拉阶段才第一次见到的轮次无法确定, 一律当作未结算, 下次运行再算。
    pub complete: bool,
}

impl RoundPnl {
    pub fn new(market: impl Into<Arc<Market>>, market_id: i64, complete: bool) -> RoundPnl {
        let mut round = RoundPnl {
            market: market.into(),
            market_id,
            shares: Vec::new(),
            outcome_names: Vec::new(),
            buy_cost: Dec::zero(),
            sell_proceeds: Dec::zero(),
            fee_collateral: Dec::zero(),
            fee_shares_usd: Dec::zero(),
            split_cost: Dec::zero(),
            merge_proceeds: Dec::zero(),
            rebate_usd: Dec::zero(),
            rebate_shares_usd: Dec::zero(),
            volume: Dec::zero(),
            fills: 0,
            taker_fills: 0,
            maker_fills: 0,
            first_fill_at: None,
            last_fill_at: None,
            complete,
        };
        round.register_outcomes();
        round
    }

    fn register_outcomes(&mut self) {
        for position in 0..self.market.outcomes.len() {
            let outcome = &self.market.outcomes[position];
            if outcome.index_set.is_null() {
                continue;
            }
            if let Some(index) = int_of(&outcome.index_set) {
                let name = outcome.name.clone();
                self.register(index, &name);
            }
        }
    }

    /// 新认识的方向从多少份起算。
    ///
    /// 拆分给这个市场的每个方向各加一份、合并各减一份, 所以一个方向不管什么时候才认识, 在那之前记下的拆分与合并它都有份。
    /// 平时用不上: 事件里带的市场快照有全部方向, 建这一轮时就都登记了(这时还没有拆分, 从 0 起算)。
    /// 只在快照里没带方向、之后查到市场才补上时起作用 —— 不然那几笔拆分只记了花掉的钱, 没记换来的份额。
    fn opening_shares(&self) -> Dec {
        &self.split_cost - &self.merge_proceeds
    }

    fn register(&mut self, index: i64, name: &Value) {
        if !self.shares.iter().any(|(known, _)| *known == index) {
            self.shares.push((index, self.opening_shares()));
        }
        if !self.outcome_names.iter().any(|(known, _)| *known == index) {
            let name = if truthy(name) { text_of(name) } else { format!("#{index}") };
            self.outcome_names.push((index, name));
        }
    }

    fn share_mut(&mut self, index: i64) -> &mut Dec {
        let position = match self.shares.iter().position(|(known, _)| *known == index) {
            Some(position) => position,
            None => {
                self.shares.push((index, self.opening_shares()));
                self.shares.len() - 1
            }
        };
        &mut self.shares[position].1
    }

    /// 方向的名字; `fallback` 是不认识这个方向时的写法前缀(`#` 或空)。
    fn name_or(&self, index: i64, prefix: &str) -> String {
        match self.outcome_names.iter().find(|(known, _)| *known == index) {
            Some((_, name)) => name.clone(),
            None => format!("{prefix}{index}"),
        }
    }

    pub fn outcome_name(&self, index: i64) -> String {
        self.name_or(index, "#")
    }

    /// 持仓按方向编号排序。
    pub fn sorted_shares(&self) -> Vec<&(i64, Dec)> {
        let mut shares: Vec<&(i64, Dec)> = self.shares.iter().collect();
        shares.sort_by_key(|(index, _)| *index);
        shares
    }

    // -- 基本信息 ----------------------------------------------------------- //
    pub fn category_slug(&self) -> String {
        text_or_empty(&self.market.category_slug)
    }

    pub fn title(&self) -> &str {
        &self.market.title
    }

    /// 这一轮的开始时间(Unix 秒), 从 categorySlug 里读。
    pub fn start(&self) -> Option<i64> {
        clock::slug_start(&self.category_slug())
    }

    /// 用来把这一轮归到哪一天(微秒): 优先用轮次开始时间, 拿不到时用首笔成交时间。
    pub fn anchor_time(&self) -> Option<i64> {
        self.start().map(|seconds| seconds * 1_000_000).or(self.first_fill_at)
    }

    /// 轮次的 slug, 没有就用市场编号: 给用户指明是哪一轮时用。
    pub fn slug_or_id(&self) -> String {
        let slug = self.category_slug();
        if slug.is_empty() { self.market_id.to_string() } else { slug }
    }

    /// 换成更新的市场快照; 已经结算的快照不会被未结算的旧快照覆盖。
    pub fn update_market(&mut self, market: &Value) {
        let fresh = Market::slim(market);
        if outcome_payouts(&self.market).is_some() && outcome_payouts(&fresh).is_none() {
            return;
        }
        self.market = Arc::new(fresh);
        self.register_outcomes();
    }

    // -- 记账 --------------------------------------------------------------- //
    /// 记一笔成交。`leg` 是成交事件里属于本账户的 taker 或某个 maker。
    ///
    /// `notional` 是这一腿的成交金额(USDT); 不给时按 价格 × 份额 计算。
    pub fn apply_fill(&mut self, role: Role, leg: &Value, when: i64, notional: Option<Dec>) -> Res<()> {
        let shares = from_wei(&leg["amount"])?;
        let mut price = from_wei(&leg["price"])?;
        let notional = match notional {
            None => &shares * &price,
            Some(notional) => {
                if shares.is_positive() {
                    price = &notional / &shares; // 真实均价, 下面给以份额扣的手续费折价用
                }
                notional
            }
        };
        self.apply_fill_parsed(role, leg, when, &shares, &price, &notional)
    }

    pub fn apply_fill_parsed(
        &mut self,
        role: Role,
        leg: &Value,
        when: i64,
        shares: &Dec,
        price: &Dec,
        notional: &Dec,
    ) -> Res<()> {
        let index = index_of(leg)?;
        self.register(index, &leg["outcome"]["name"]);

        match lower(&leg["quoteType"]).as_str() {
            "bid" => {
                // 买入: 付 USDT, 得份额
                self.buy_cost += notional;
                *self.share_mut(index) += shares;
            }
            "ask" => {
                // 卖出: 交份额, 得 USDT
                self.sell_proceeds += notional;
                *self.share_mut(index) -= shares;
            }
            _ => return Err(Error::usage(format!("未知的 quoteType: {}", repr(&leg["quoteType"])))),
        }

        let fee = from_wei(&leg["fee"]["amount"])?;
        if !fee.is_zero() {
            if fee_token(leg) == Token::Shares {
                // 少到手一些份额
                *self.share_mut(index) -= &fee;
                self.fee_shares_usd += &fee * price;
            } else {
                // 少到手一些 USDT
                self.fee_collateral += &fee;
            }
        }

        self.volume += notional;
        self.fills += 1;
        match role {
            Role::Taker => self.taker_fills += 1,
            Role::Maker => self.maker_fills += 1,
        }
        if self.first_fill_at.is_none_or(|first| when < first) {
            self.first_fill_at = Some(when);
        }
        if self.last_fill_at.is_none_or(|last| when > last) {
            self.last_fill_at = Some(when);
        }
        Ok(())
    }

    /// 记一笔挂单返佣。发份额时计入 `index` 方向的持仓, 发 USDT 时计入现金。
    pub fn apply_rebate(&mut self, token: Token, index: i64, amount: &Dec, price: &Dec) {
        match token {
            Token::Shares => {
                *self.share_mut(index) += amount;
                self.rebate_shares_usd += amount * price;
            }
            Token::Collateral => self.rebate_usd += amount,
        }
    }

    pub fn apply_split(&mut self, amount: &Dec) {
        self.split_cost += amount;
        for (_, quantity) in &mut self.shares {
            *quantity += amount;
        }
    }

    pub fn apply_merge(&mut self, amount: &Dec) {
        self.merge_proceeds += amount;
        for (_, quantity) in &mut self.shares {
            *quantity -= amount;
        }
    }

    // -- 结果 --------------------------------------------------------------- //
    pub fn payouts(&self) -> Option<Vec<(i64, Dec)>> {
        if self.complete { outcome_payouts(&self.market) } else { None }
    }

    pub fn settled(&self) -> bool {
        self.payouts().is_some()
    }

    pub fn result(&self) -> String {
        let Some(payouts) = self.payouts() else {
            return OPEN_LABEL.into();
        };
        let winners: Vec<i64> = payouts.iter().filter(|(_, value)| value.is_positive()).map(|(index, _)| *index).collect();
        match winners.as_slice() {
            [winner] => self.outcome_name(*winner),
            _ => TIE_LABEL.into(),
        }
    }

    /// 结算回款: 持有份额 × 每份兑付。已赎回与未赎回的都算, 因为盈亏在结算时已确定。
    pub fn payout(&self) -> Dec {
        let Some(payouts) = self.payouts() else {
            return Dec::zero();
        };
        let mut total = Dec::zero();
        for (index, quantity) in &self.shares {
            let each = payouts.iter().find(|(known, _)| known == index).map(|(_, value)| value.clone());
            total += quantity * each.unwrap_or_else(Dec::zero);
        }
        total
    }

    pub fn fees(&self) -> Dec {
        &self.fee_collateral + &self.fee_shares_usd
    }

    pub fn sell_net(&self) -> Dec {
        &self.sell_proceeds - &self.fee_collateral
    }

    /// 结算之前的净现金流(通常为负, 即净投入)。
    pub fn cash_flow(&self) -> Dec {
        self.sell_net() + &self.merge_proceeds + &self.rebate_usd - &self.buy_cost - &self.split_cost
    }

    pub fn pnl(&self) -> Option<Dec> {
        self.settled().then(|| self.cash_flow() + self.payout())
    }

    pub fn holdings_text(&self) -> String {
        let parts: Vec<String> = self
            .sorted_shares()
            .into_iter()
            .filter(|(_, quantity)| quantity.abs() >= *DUST)
            .map(|(index, quantity)| format!("{} {}", self.outcome_name(*index), fmt_money(quantity, false)))
            .collect();
        if parts.is_empty() { "-".into() } else { parts.join(" / ") }
    }

    pub fn has_negative_shares(&self) -> bool {
        self.shares.iter().any(|(_, quantity)| *quantity < -&*DUST)
    }

    /// JSON 输出里持仓那一项用的方向名(不认识的方向直接写编号)。
    pub fn holding_key(&self, index: i64) -> String {
        self.name_or(index, "")
    }
}

// --------------------------------------------------------------------------- //
// 账本
// --------------------------------------------------------------------------- //
/// 把一组地址的成交与拆分/合并, 累计成每一轮的盈亏。
///
/// 同一个账本里放多个地址时按"一个整体"来算: 账户之间互相成交的事件只处理
/// 一次, 但双方各自的那一腿都会记账。
#[derive(Clone, Debug)]
pub struct Ledger {
    /// 地址一律小写
    pub addresses: BTreeSet<String>,
    pub series: HashSet<String>,
    /// 每个系列的挂单返佣比例(占吃单手续费的万分比), 缺省为 0 即不计返佣
    pub rebate_bps: HashMap<String, i64>,
    pub rounds: IndexMap<i64, RoundPnl>,
    pub unhandled: Vec<String>,
    seen_matches: HashSet<String>,
    seen_activity: HashSet<String>,
}

/// 认出同一条事件用的键(翻页、重复拉取时同一条事件可能出现两次)。
pub fn event_key(parts: &[&Value]) -> String {
    let mut key = String::new();
    for part in parts {
        key.push_str(&part.to_string());
        key.push('\u{1f}');
    }
    key
}

impl Ledger {
    pub fn new<A: AsRef<str>, S: AsRef<str>>(addresses: &[A], series: &[S], rebate_bps: &HashMap<String, i64>) -> Ledger {
        Ledger {
            addresses: addresses.iter().map(|address| address.as_ref().to_lowercase()).collect(),
            series: series.iter().map(|slug| slug.as_ref().to_string()).collect(),
            rebate_bps: rebate_bps.clone(),
            rounds: IndexMap::new(),
            unhandled: Vec::new(),
            seen_matches: HashSet::new(),
            seen_activity: HashSet::new(),
        }
    }

    fn round_for(&mut self, market: &Value, trust_status: bool) -> Res<&mut RoundPnl> {
        let market_id = int_of(&market["id"]).ok_or_else(|| Error::usage("成交记录里的市场没有编号"))?;
        match self.rounds.entry(market_id) {
            indexmap::map::Entry::Occupied(entry) => {
                let current = entry.into_mut();
                if trust_status {
                    current.update_market(market);
                }
                Ok(current)
            }
            indexmap::map::Entry::Vacant(entry) => {
                Ok(entry.insert(RoundPnl::new(Market::slim(market), market_id, trust_status)))
            }
        }
    }

    /// 这个系列在不在统计范围里; 在的话给出它的名字。
    fn series_of<'a>(&self, market: &'a Value) -> Option<&'a str> {
        market["seriesSlug"].as_str().filter(|slug| self.series.contains(*slug))
    }

    /// 处理一条成交事件, 返回记了几腿(0 表示与本账户或本系列无关, 或已处理过)。
    ///
    /// `trust_status` 为假用于补拉阶段: 只补记成交, 不采信事件里附带的市场结算状态。
    /// 因为市场一旦在补拉过程中结算, 就无法保证它结算前的成交都已经拉到。
    pub fn add_match(&mut self, event: &Value, trust_status: bool) -> Res<usize> {
        let market = &event["market"];
        let Some(series) = self.series_of(market) else {
            return Ok(0);
        };
        let taker = &event["taker"];
        let makers: &[Value] = event["makers"].as_array().map(Vec::as_slice).unwrap_or_default();
        // 一条事件描述整笔撮合交易, 里面有很多别人的挂单, 只取本账户签的那几腿。
        let is_mine = |leg: &Value| self.addresses.contains(&lower(&leg["signer"]));
        let taker_is_mine = is_mine(taker);
        let my_makers: Vec<usize> =
            makers.iter().enumerate().filter(|(_, maker)| is_mine(maker)).map(|(position, _)| position).collect();
        let legs = usize::from(taker_is_mine) + my_makers.len();
        if legs == 0 {
            return Ok(0);
        }
        let key = event_key(&[
            &event["transactionHash"],
            &event["settlementId"],
            &taker["hash"],
            &event["executedAt"],
            &event["amountFilled"],
        ]);
        if !self.seen_matches.insert(key) {
            return Ok(0);
        }

        let rebate_rate = Dec::from(self.rebate_bps.get(series).copied().unwrap_or(0)) / &*BPS;
        let current = self.round_for(market, trust_status)?;
        let when = clock::parse_time(&text_of(&event["executedAt"]))
            .ok_or_else(|| Error::usage(format!("无法解析时间: {}", repr(&event["executedAt"]))))?;
        let rebates = if rebate_rate.is_positive() && !my_makers.is_empty() {
            maker_rebates(taker, makers, &market["feeRateBps"], &rebate_rate)?
        } else {
            Vec::new()
        };
        if taker_is_mine {
            current.apply_fill(Role::Taker, taker, when, taker_notional(taker, makers)?)?;
        }
        for position in my_makers {
            current.apply_fill(Role::Maker, &makers[position], when, None)?;
            if let Some((amount, taker_price)) = rebates.get(position) {
                if !amount.is_zero() {
                    current.apply_rebate(fee_token(taker), index_of(taker)?, amount, taker_price);
                }
            }
        }
        Ok(legs)
    }

    /// 处理一条持仓变动事件。只有拆分/合并会影响盈亏。
    ///
    /// 赎回(REDEEM)不用记: 结算回款已经按"持有份额 × 兑付"算过, 赎回只是把钱领走。
    /// `trust_status` 的含义同 `add_match`。
    pub fn add_activity(&mut self, owner: &str, event: &Value, trust_status: bool) -> Res<bool> {
        let owner = owner.to_lowercase();
        if !self.addresses.contains(&owner) {
            return Ok(false);
        }
        let market = &event["market"];
        if self.series_of(market).is_none() {
            return Ok(false);
        }
        let name = upper(&event["name"]);
        let key = event_key(&[
            &Value::String(owner),
            &Value::String(name.clone()),
            &event["transactionHash"],
            &market["id"],
            &event["amountFilled"],
            &event["createdAt"],
        ]);
        if !self.seen_activity.insert(key) {
            return Ok(false);
        }

        if name != "SPLIT" && name != "MERGE" {
            if name == "REFUND" || name == "CONVERT" {
                self.unhandled.push(format!(
                    "{name} 事件未计入盈亏: 市场 {} 数量 {} 时间 {}",
                    text_of(&market["id"]),
                    fmt_money(&from_wei(&event["amountFilled"])?, false),
                    text_of(&event["createdAt"]),
                ));
            }
            return Ok(false);
        }
        let amount = from_wei(&event["amountFilled"])?;
        let current = self.round_for(market, trust_status)?;
        if name == "SPLIT" {
            current.apply_split(&amount);
        } else {
            current.apply_merge(&amount);
        }
        Ok(true)
    }

    pub fn unsettled_market_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> =
            self.rounds.iter().filter(|(_, current)| !current.settled()).map(|(market_id, _)| *market_id).collect();
        ids.sort_unstable();
        ids
    }

    pub fn update_market(&mut self, market: &Value) {
        if let Some(current) = int_of(&market["id"]).and_then(|market_id| self.rounds.get_mut(&market_id)) {
            current.update_market(market);
        }
    }
}

// --------------------------------------------------------------------------- //
// 按天汇总
// --------------------------------------------------------------------------- //
#[derive(Clone, Debug, Default)]
pub struct DayStat {
    /// `None` 表示合计行
    pub day: Option<Date>,
    /// 已结算的轮数
    pub rounds: u64,
    pub wins: u64,
    pub losses: u64,
    pub flats: u64,
    pub volume: Dec,
    pub buy_cost: Dec,
    pub sell_net: Dec,
    pub split_cost: Dec,
    pub merge_proceeds: Dec,
    /// 挂单返佣: 发 USDT 的部分
    pub rebate_usd: Dec,
    /// 挂单返佣: 发份额的部分折合 USDT, 已体现在结算回款里
    pub rebate_shares_usd: Dec,
    pub payout: Dec,
    pub fees: Dec,
    pub pnl: Dec,
    pub fills: u64,
    /// 尚未结算的轮数, 不计入上面的盈亏
    pub open_rounds: u64,
    /// 未结算轮次的净现金流(负数 = 已投入)
    pub open_cash_flow: Dec,
}

impl DayStat {
    pub fn new(day: Option<Date>) -> DayStat {
        DayStat { day, ..DayStat::default() }
    }

    pub fn win_rate(&self) -> Option<Dec> {
        (self.rounds > 0).then(|| Dec::from(self.wins) / Dec::from(self.rounds))
    }

    /// 净盈亏 / 投入(买入 + 拆分)。
    pub fn roi(&self) -> Option<Dec> {
        let invested = &self.buy_cost + &self.split_cost;
        (!invested.is_zero()).then(|| &self.pnl / invested)
    }

    pub fn add_round(&mut self, current: &RoundPnl) {
        let Some(pnl) = current.pnl() else {
            self.open_rounds += 1;
            self.open_cash_flow += current.cash_flow();
            return;
        };
        self.rounds += 1;
        if pnl.is_positive() {
            self.wins += 1;
        } else if pnl.is_negative() {
            self.losses += 1;
        } else {
            self.flats += 1;
        }
        self.volume += &current.volume;
        self.buy_cost += &current.buy_cost;
        self.sell_net += current.sell_net();
        self.split_cost += &current.split_cost;
        self.merge_proceeds += &current.merge_proceeds;
        self.rebate_usd += &current.rebate_usd;
        self.rebate_shares_usd += &current.rebate_shares_usd;
        self.payout += current.payout();
        self.fees += current.fees();
        self.pnl += pnl;
        self.fills += current.fills;
    }
}

pub fn round_day(current: &RoundPnl, zone: &Zone) -> Option<Date> {
    current.anchor_time().map(|anchor| zone.date_of(anchor))
}

/// 取出归属日期落在 [start, end] 内的轮次, 按时间排序。
pub fn select_rounds<'a>(
    rounds: impl IntoIterator<Item = &'a RoundPnl>,
    zone: &Zone,
    start: Option<Date>,
    end: Option<Date>,
) -> Vec<&'a RoundPnl> {
    let mut chosen: Vec<&RoundPnl> = rounds
        .into_iter()
        .filter(|current| {
            round_day(current, zone)
                .is_some_and(|day| start.is_none_or(|start| day >= start) && end.is_none_or(|end| day <= end))
        })
        .collect();
    chosen.sort_by_key(|current| (current.anchor_time(), current.market_id));
    chosen
}

pub fn daily_stats<'a>(rounds: impl IntoIterator<Item = &'a RoundPnl>, zone: &Zone) -> Vec<DayStat> {
    let mut days: BTreeMap<Date, DayStat> = BTreeMap::new();
    for current in rounds {
        if let Some(day) = round_day(current, zone) {
            days.entry(day).or_insert_with(|| DayStat::new(Some(day))).add_round(current);
        }
    }
    days.into_values().collect()
}

pub fn total_stats<'a>(rounds: impl IntoIterator<Item = &'a RoundPnl>) -> DayStat {
    let mut total = DayStat::new(None);
    for current in rounds {
        total.add_round(current);
    }
    total
}

#[derive(Clone, Debug)]
pub struct Report {
    pub label: String,
    pub addresses: Vec<String>,
    pub rounds: Vec<RoundPnl>,
    pub daily: Vec<DayStat>,
    pub total: DayStat,
    pub warnings: Vec<String>,
    pub notes: Vec<String>,
}

pub fn build_report(label: &str, ledger: &Ledger, zone: &Zone, start: Option<Date>, end: Option<Date>) -> Report {
    let rounds = select_rounds(ledger.rounds.values(), zone, start, end);
    let mut warnings = ledger.unhandled.clone();
    let sample = |rounds: &[&RoundPnl]| rounds.iter().take(3).map(|round| round.slug_or_id()).collect::<Vec<_>>().join(", ");
    let negative: Vec<&RoundPnl> = rounds.iter().copied().filter(|round| round.has_negative_shares()).collect();
    if !negative.is_empty() {
        warnings.push(format!(
            "有 {} 轮算出的持仓为负(如 {}): 说明有份额来自统计范围之外(更早的成交或链上转入), \
             这几轮盈亏可能不准, 可调大 --lookback-hours 重试",
            negative.len(),
            sample(&negative)
        ));
    }
    let odd: Vec<&RoundPnl> = rounds
        .iter()
        .copied()
        .filter(|round| {
            round.complete && !round.settled() && matches!(round.market.status_upper().as_str(), "RESOLVED" | "REMOVED")
        })
        .collect();
    if !odd.is_empty() {
        warnings.push(format!("有 {} 轮已关闭但拿不到胜负结果(如 {}), 按未结算处理", odd.len(), sample(&odd)));
    }
    Report {
        label: label.to_string(),
        addresses: ledger.addresses.iter().cloned().collect(),
        daily: daily_stats(rounds.iter().copied(), zone),
        total: total_stats(rounds.iter().copied()),
        rounds: rounds.into_iter().cloned().collect(),
        warnings,
        notes: Vec::new(),
    }
}

/// 用平台自己的记录核对算出的份额, 返回 (核对的方向数, 不一致的说明)。
///
/// 对每个已结算轮次的每个方向, 应当有:
///     成交与返佣得到的份额 - 已赎回 - 已合并 + 已拆分 == 平台上的当前持仓
/// 成交、返佣是本程序算的, 其余三项和当前持仓直接取自平台, 所以对得上就说明算得没错。
pub fn verify_holdings(api: &dyn Api, address: &str, rounds: &[RoundPnl], after_ms: Option<i64>) -> Res<(usize, Vec<String>)> {
    let settled: BTreeMap<i64, &RoundPnl> =
        rounds.iter().filter(|current| current.settled()).map(|current| (current.market_id, current)).collect();
    if settled.is_empty() {
        return Ok((0, Vec::new()));
    }
    // (市场, 方向) -> 已经离开账户的份额
    let mut moved: HashMap<(i64, i64), Dec> = HashMap::new();
    // 翻页的时候同一条记录给了两次的话只算一次(和记账时认重复的办法一样, 另外带上方向:
    // 一笔交易可以把两个方向各赎回同样多)
    let mut seen_events: HashSet<String> = HashSet::new();
    for event in client::iter_activity(api, address, after_ms, None, &["REDEEM", "MERGE", "SPLIT"]) {
        let event = event?;
        let Some((market_id, current)) =
            number_id(&event["market"]["id"]).and_then(|market_id| Some((market_id, settled.get(&market_id)?)))
        else {
            continue;
        };
        let key = event_key(&[
            &Value::String(upper(&event["name"])),
            &event["transactionHash"],
            &event["market"]["id"],
            &event["outcome"]["indexSet"],
            &event["amountFilled"],
            &event["createdAt"],
        ]);
        if !seen_events.insert(key) {
            continue;
        }
        let mut amount = from_wei(&event["amountFilled"])?;
        let name = upper(&event["name"]);
        let indexes: Vec<i64> = if name == "REDEEM" {
            let index = &event["outcome"]["indexSet"];
            vec![if truthy(index) { int_of(index).unwrap_or(0) } else { 0 }]
        } else {
            // 拆分/合并同时作用于两个方向
            if name == "SPLIT" {
                amount = -amount;
            }
            current.shares.iter().map(|(index, _)| *index).collect()
        };
        for index in indexes {
            *moved.entry((market_id, index)).or_default() += &amount;
        }
    }

    let market_ids: Vec<i64> = settled.keys().copied().collect();
    let mut held: HashMap<(i64, i64), Dec> = HashMap::new();
    // 同一条持仓给了两次的话只算一次: 有编号的认编号, 没有的认 (市场, 方向)
    let mut seen_positions: HashSet<String> = HashSet::new();
    for position in client::iter_positions(api, address, &market_ids) {
        let position = position?;
        let market_id =
            int_of(&position["market"]["id"]).ok_or_else(|| Error::usage("持仓记录里的市场没有编号"))?;
        let index =
            int_of(&position["outcome"]["indexSet"]).ok_or_else(|| Error::usage("持仓记录里缺少方向(outcome.indexSet)"))?;
        let key = match &position["id"] {
            id if truthy(id) => event_key(&[id]),
            _ => event_key(&[&Value::from(market_id), &Value::from(index)]),
        };
        if !seen_positions.insert(key) {
            continue;
        }
        *held.entry((market_id, index)).or_default() += from_wei(&position["amount"])?;
    }

    let zero = Dec::zero();
    let mut checked = 0;
    let mut mismatches = Vec::new();
    for (market_id, current) in &settled {
        for (index, quantity) in current.sorted_shares() {
            // 账本里的持仓已含统计窗口内的拆分/合并, 先还原成只由成交和返佣得到的份额
            let traded = quantity + &current.merge_proceeds - &current.split_cost;
            let expected = traded - moved.get(&(*market_id, *index)).unwrap_or(&zero);
            let actual = held.get(&(*market_id, *index)).unwrap_or(&zero);
            checked += 1;
            if actual.is_zero() && expected >= zero && expected < *HIDDEN_DUST {
                continue; // 卖剩的零头: 链上还在, 但平台的持仓接口不显示
            }
            if (&expected - actual).abs() > *DUST {
                mismatches.push(format!(
                    "{} {}: 算出 {}, 平台 {}",
                    current.slug_or_id(),
                    current.outcome_name(*index),
                    expected.format_fixed(6, false, false),
                    actual.format_fixed(6, false, false)
                ));
            }
        }
    }
    Ok((checked, mismatches))
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;
