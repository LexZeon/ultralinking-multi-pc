//! 命令行：让人或 AI agent 不打开界面也能查看和调整。输出都是 JSON，方便程序读。
//!
//!   ultralinking devices                 列出本机和配对过的电脑（在线状态要看正在运行的程序）
//!   ultralinking layout                  打印当前布局
//!   ultralinking layout set <file|->     用 JSON 文件（或标准输入）替换布局，面板下次打开时生效
//!   ultralinking layout path             布局文件的位置
//!
//! 以后会加：pair <code>（配对新电脑）、collab on|off（需要和正在运行的程序通信）、
//! 以及同样能力的 MCP 服务，让 agent 帮用户连接各台电脑。

use std::{fs, io::Read, path::PathBuf};

const IDENTIFIER: &str = "dev.ultralinking.multipc";

fn config_dir() -> Option<PathBuf> {
    layout_path().and_then(|p| p.parent().map(PathBuf::from))
}

fn layout_path() -> Option<PathBuf> {
    // 和 Tauri 的 app_config_dir 一致：Mac ~/Library/Application Support/<id>，Windows %APPDATA%\<id>
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.map(|b| b.join(IDENTIFIER).join("layout.json"))
}

fn usage() -> i32 {
    eprintln!("usage: ultralinking devices | layout [path | set <file|->]");
    2
}

pub fn main(args: &[String]) -> i32 {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["devices"] => {
            let Some(dir) = config_dir() else { return 1 };
            let store = ultralinking_core::store::Store::new(dir);
            let (_, public) = store.identity();
            let mut out = vec![serde_json::json!({
                "id": ultralinking_core::store::device_id(&public),
                "name": crate::computer_name(),
                "os": std::env::consts::OS.replace("macos", "macos"),
                "local": true,
                "displays": ultralinking_core::input::native().displays(),
            })];
            for p in store.peers() {
                out.push(serde_json::json!({ "id": p.id, "name": p.name, "os": p.os, "local": false, "displays": p.displays }));
            }
            println!("{}", serde_json::to_string_pretty(&out).unwrap());
            0
        }
        ["layout"] => match layout_path().map(fs::read_to_string) {
            Some(Ok(s)) => {
                println!("{}", s.trim_end());
                0
            }
            _ => {
                println!("null");
                0
            }
        },
        ["layout", "path"] => {
            println!("{}", layout_path().map(|p| p.display().to_string()).unwrap_or_default());
            0
        }
        ["layout", "set", src] => {
            let mut raw = String::new();
            let read = if *src == "-" {
                std::io::stdin().read_to_string(&mut raw).map(|_| ())
            } else {
                fs::read_to_string(src).map(|s| raw = s)
            };
            if let Err(e) = read {
                eprintln!("读取失败：{e}");
                return 1;
            }
            let mut v: serde_json::Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("不是合法的 JSON：{e}");
                    return 1;
                }
            };
            if !v.get("devices").is_some_and(|r| r.is_array()) {
                eprintln!("布局需要 {{\"version\":2,\"devices\":[{{\"id\",\"x\",\"y\"}}]}}");
                return 1;
            }
            // 版本号用当前时间：运行中的程序下次启动或同步时以新的为准
            if let Some(o) = v.as_object_mut() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                o.insert("rev".into(), now.into());
            }
            let Some(path) = layout_path() else { return 1 };
            let _ = fs::create_dir_all(path.parent().unwrap());
            match fs::write(&path, serde_json::to_string_pretty(&v).unwrap()) {
                Ok(()) => {
                    println!("{}", serde_json::json!({ "ok": true, "path": path }));
                    0
                }
                Err(e) => {
                    eprintln!("写入失败：{e}");
                    1
                }
            }
        }
        _ => usage(),
    }
}
