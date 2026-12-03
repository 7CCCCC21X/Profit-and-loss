//! predict-book: 录 Predict 的订单簿, 并在录下来的数据上做策略分析。

mod analyze;
mod api;
mod backtest;
mod book;
mod cli;
mod record;
mod store;
mod util;

fn main() -> std::process::ExitCode {
    cli::main()
}
