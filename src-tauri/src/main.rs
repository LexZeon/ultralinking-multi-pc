// Windows 发布版不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 带参数运行时是给人和 AI agent 用的命令行，不启动界面
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        std::process::exit(ultralinking_lib::cli::main(&args));
    }
    ultralinking_lib::run()
}
