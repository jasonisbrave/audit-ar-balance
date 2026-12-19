//! 往来科目余额构成（Rust 独立实现）。
//!
//! 模块划分：
//! - [`core`]：业务计算（FIFO/指定核销、账龄、勾稽、异常）与 describe/selfcheck/run；
//! - [`io`]：账表读取（.xlsx/.xls/.csv）与结果输出（result.xlsx/result.json）；
//! - [`rpc`]：JSON-RPC stdio 协议（describe/selfcheck/run/shutdown）；
//! - [`util`]：与 Python 旧版对齐的 JSON/日期/数值辅助函数。

pub mod core;
pub mod io;
pub mod rpc;
pub mod util;

pub const TOOL_ID: &str = "ar-balance-composition";
pub const TOOL_NAME: &str = "往来科目余额构成";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
