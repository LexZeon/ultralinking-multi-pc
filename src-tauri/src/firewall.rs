//! Windows 防火墙：让同一网络里的其他电脑能连到这台。
//!
//! 安装程序装完后跑一次 `ultralinking firewall setup`：请求一次管理员确认，加一条只放行本程序的入站规则，
//! 同时删掉以前「Windows 安全中心警报」里点了取消留下的阻止规则。这样第一次打开不会再弹防火墙窗口。
//! 用户当时没同意也没关系：「开始之前」里有「允许」按钮，做的是同一件事。

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::Command;

pub const RULE: &str = "UltraLinking Multi PC";
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

#[derive(serde::Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// 有放行规则、没有阻止规则
    Ok,
    /// 没有任何规则：第一次有电脑连过来时 Windows 会弹窗问
    Missing,
    /// 有阻止规则（以前在弹窗里点了取消）：别的电脑连不进来
    Blocked,
    /// 不是 Windows
    NotNeeded,
}

fn exe() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
}

#[cfg(windows)]
fn ps(script: &str) -> Option<String> {
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(NO_WINDOW)
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 读本程序的入站规则（不需要管理员）
pub fn state() -> State {
    #[cfg(not(windows))]
    {
        State::NotNeeded
    }
    #[cfg(windows)]
    {
        let script = format!(
            "Get-NetFirewallApplicationFilter -Program '{}' -ErrorAction SilentlyContinue | Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Enabled -eq 'True' }} | ForEach-Object {{ $_.Action.ToString() }}",
            exe().replace('\'', "''")
        );
        let out = ps(&script).unwrap_or_default();
        if out.lines().any(|l| l.trim() == "Block") {
            State::Blocked
        } else if out.lines().any(|l| l.trim() == "Allow") {
            State::Ok
        } else {
            State::Missing
        }
    }
}

/// 请求一次管理员确认，以管理员身份运行 `firewall apply`。用户点「否」返回 false
pub fn setup() -> bool {
    #[cfg(not(windows))]
    {
        true
    }
    #[cfg(windows)]
    {
        if state() == State::Ok {
            return true;
        }
        let script = format!(
            "try {{ $p = Start-Process -FilePath '{}' -ArgumentList 'firewall','apply' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode }} catch {{ exit 1223 }}",
            exe().replace('\'', "''")
        );
        let ok = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script])
            .creation_flags(NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());
        ok && state() == State::Ok
    }
}

/// 已经是管理员时调用：删掉本程序的旧规则（包括阻止规则），加一条放行规则
pub fn apply() -> bool {
    #[cfg(not(windows))]
    {
        true
    }
    #[cfg(windows)]
    {
        let exe = exe();
        // netsh 自己解析参数：路径和名字里有空格，要写成 program="…"，所以用 raw_arg 原样传
        let program = format!("program=\"{exe}\"");
        let _ = Command::new("netsh").args(["advfirewall", "firewall", "delete", "rule", "name=all"]).raw_arg(&program).creation_flags(NO_WINDOW).status();
        // 配对要输配对码、连接全程加密，所以各种网络类型都放行（很多家用 Wi-Fi 被 Windows 标成「公用」）
        Command::new("netsh")
            .args(["advfirewall", "firewall", "add", "rule"])
            .raw_arg(format!("name=\"{RULE}\""))
            .args(["dir=in", "action=allow"])
            .raw_arg(&program)
            .args(["enable=yes", "profile=any"])
            .creation_flags(NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success())
    }
}
