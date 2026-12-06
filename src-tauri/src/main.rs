// Windows 发布版不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 带参数运行时是给人和 AI agent 用的命令行，不启动界面
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        // 发布版是窗口程序，没有自己的控制台：挂到启动它的终端上，命令行输出才看得见
        // mcp 例外：AI 助手用管道接它的输入输出，不能换成终端
        #[cfg(windows)]
        if args[0] != "mcp" {
            unsafe {
                windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
            }
        }
        std::process::exit(ultralinking_lib::cli::main(&args));
    }
    ultralinking_lib::run()
}
