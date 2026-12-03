//! predict: Predict.fun 涨跌市场的账户盈亏、盈利排行榜、网页看板, 以及订单簿录制与策略分析。

mod analyze;
mod api;
mod backtest;
mod book;
mod bookcli;
mod cli;
mod client;
mod clock;
mod dec;
mod error;
mod ledger;
mod pnl;
mod py;
mod record;
mod store;
mod util;

fn main() -> std::process::ExitCode {
    cli::main()
}
