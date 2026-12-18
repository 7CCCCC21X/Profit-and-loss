//! predict: Predict.fun 涨跌市场的账户盈亏、盈利排行榜、网页看板, 以及订单簿录制与策略分析。

mod analyze;
mod anomaly_backtest;
mod api;
mod backtest;
mod book;
mod bookcli;
mod cache;
mod cli;
mod client;
mod clock;
mod dec;
mod error;
#[cfg(test)]
mod fixtures;
mod ledger;
mod pnl;
mod py;
mod rank;
mod record;
mod rounds;
mod space;
mod store;
mod util;
mod version;
mod web;

fn main() -> std::process::ExitCode {
    cli::main()
}
