//! 开机自动运行。电脑重启后不用再手动打开，各台电脑自己就连回来了。
//!
//! - macOS：`~/Library/LaunchAgents/dev.ultralinking.multipc.plist`（RunAtLoad），不需要管理员。
//! - Windows：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 里一项，不需要管理员。
//!
//! 第一次运行装好的版本时默认打开（只默认一次，用户关掉后不会再自己打开）；托盘菜单里可以随时开关。
//! 开发时直接从 target/ 里跑的版本不默认打开，免得开机启动指向一个临时路径。

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

const NAME: &str = "UltraLinking Multi PC";
#[cfg(target_os = "macos")]
const LABEL: &str = "dev.ultralinking.multipc";

fn exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// 是装好的版本（不是开发时 target/ 里的）
pub fn installed() -> bool {
    let Some(p) = exe() else { return false };
    let s = p.to_string_lossy().replace('\\', "/");
    if s.contains("/target/debug/") || s.contains("/target/release/") {
        return false;
    }
    if cfg!(target_os = "macos") {
        s.contains(".app/Contents/MacOS/")
    } else {
        cfg!(windows)
    }
}

#[cfg(target_os = "macos")]
fn plist() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| Path::new(&h).join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        // 指向的程序还在才算（用户可能把旧的 .app 删了）
        let (Some(p), Some(me)) = (plist(), exe()) else { return false };
        std::fs::read_to_string(p).is_ok_and(|s| s.contains(&xml_escape(&me.to_string_lossy())))
    }
    #[cfg(windows)]
    {
        Command::new("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", NAME])
            .creation_flags(NO_WINDOW)
            .output()
            .is_ok_and(|o| o.status.success())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        false
    }
}

pub fn set(on: bool) -> Result<(), String> {
    let me = exe().ok_or("找不到程序路径")?;
    let _ = (&me, NAME);
    #[cfg(target_os = "macos")]
    {
        let p = plist().ok_or("找不到用户目录")?;
        if on {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let body = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{}</string></array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Interactive</string>
</dict>
</plist>
"#,
                xml_escape(&me.to_string_lossy())
            );
            std::fs::write(&p, body).map_err(|e| e.to_string())?;
        } else if p.exists() {
            std::fs::remove_file(&p).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let quoted = format!("\"{}\"", me.display());
        let mut c = Command::new("reg");
        if on {
            c.args(["add", key, "/v", NAME, "/t", "REG_SZ", "/d", &quoted, "/f"]);
        } else {
            c.args(["delete", key, "/v", NAME, "/f"]);
        }
        let o = c.creation_flags(NO_WINDOW).output().map_err(|e| e.to_string())?;
        if o.status.success() || !on {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).into_owned())
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = on;
        Err("这个系统还不支持".into())
    }
}

/// 第一次运行装好的版本：默认打开开机自启。只做一次，用 `dir/autostart-default` 记住做过了。
/// 程序换了位置（比如从 ~/Applications 挪到 /Applications）时，已经打开的开机自启跟着改到新位置。
pub fn first_run_default(dir: &Path) {
    if !installed() {
        return;
    }
    let marker = dir.join("autostart-default");
    if !marker.exists() {
        let _ = std::fs::create_dir_all(dir);
        if set(true).is_ok() {
            let _ = std::fs::write(&marker, "1");
        }
        return;
    }
    #[cfg(target_os = "macos")]
    if plist().is_some_and(|p| p.exists()) && !enabled() {
        let _ = set(true);
    }
}
