//! 独立二进制入口：在较大的工作线程栈上运行 JSON-RPC stdio 服务。
//!
//! Windows 主线程默认栈约 1MB；写入 xlsx 时部分 crates 在 debug 构建下栈占用较高，
//! 因此显式使用 16MB 栈的工作线程，避免栈溢出。

fn main() {
    let handle = std::thread::Builder::new()
        .name("ar-balance-rpc".to_string())
        .stack_size(16 * 1024 * 1024)
        .spawn(ar_balance_composition::rpc::serve)
        .expect("无法启动 RPC 工作线程");
    if handle.join().is_err() {
        std::process::exit(1);
    }
}
