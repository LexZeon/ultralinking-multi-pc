//! 系统权限：每台电脑报告自己缺什么，同步给配对过的电脑；任何一台的界面上都能一键「请求」，
//! 请求发到缺权限的那台，由它自己弹系统授权框、打开对应设置页。真正允许仍由那台电脑前的人点。
//!
//! 种类（kind）：
//! - accessibility    Mac：辅助功能，键鼠穿梭必需
//! - screenRecording  Mac：屏幕录制，总览里看实时画面才需要（可选）
//! - firewall         Windows：防火墙放行，别的电脑连进来必需（由应用层提供，见 [`Extra`]）

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PermState {
    pub kind: String,
    /// ok / missing / blocked
    pub state: String,
    /// 基础功能必需（false = 可选功能才用到）
    pub required: bool,
}

impl PermState {
    pub fn new(kind: &str, ok: bool, required: bool) -> PermState {
        PermState { kind: kind.into(), state: if ok { "ok" } else { "missing" }.into(), required }
    }
    pub fn ok(&self) -> bool {
        self.state == "ok"
    }
}

/// 应用层补充的权限（核心库不管的，比如 Windows 防火墙）。list 要快（用缓存），request 可以慢
pub trait Extra: Send + Sync + 'static {
    fn list(&self) -> Vec<PermState>;
    fn request(&self, kind: &str);
}

pub struct NoExtra;
impl Extra for NoExtra {
    fn list(&self) -> Vec<PermState> {
        Vec::new()
    }
    fn request(&self, _kind: &str) {}
}

/// 打开系统设置里对应的页面（Mac）。弹框被用户关掉过时，系统不会再弹，只能去设置里开
pub fn open_settings(kind: &str) {
    #[cfg(target_os = "macos")]
    {
        let anchor = match kind {
            "accessibility" => "Privacy_Accessibility",
            "screenRecording" => "Privacy_ScreenCapture",
            _ => return,
        };
        let _ = std::process::Command::new("open").arg(format!("x-apple.systempreferences:com.apple.preference.security?{anchor}")).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = kind;
}
