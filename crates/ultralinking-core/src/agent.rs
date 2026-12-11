//! 让 AI 助手经由本机看、操作所有连上的电脑（截屏、点按、打字、剪贴板）。
//!
//! 助手只和本机说话（命令行 / MCP → 127.0.0.1 控制接口），本机再用和总览「直接操作」同一套消息
//! 转给别的电脑，所以不受排列里挨不挨着的限制。
//!
//! 安全：
//! - 授权分级、存在本机：关 / 只看（截屏）/ 操作（键鼠、剪贴板）。可一键全部，也可逐台；可设到期时间。
//!   授权只能由人在面板里或亲手用命令行设，MCP 里没有给自己授权的工具。
//! - 助手在操作哪台，那台的屏幕四周亮框、顶上写明「AI 正在操作」，不管蓝框开关是否打开。
//! - 急停：在本机或被操作的那台按 Ctrl+Alt+Esc（Mac Ctrl+Option+Esc），所有「操作」授权立即降回「只看」。
//! - 日志：每次截屏和操作记一行（打字只记字数，不记内容），在本机 agent-log.jsonl。

use crate::keymap;
use crate::store::now_ms;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const ACCESS_FILE: &str = "agent-access.json";
pub const LOG_FILE: &str = "agent-log.jsonl";
/// 助手截屏的默认大小：长边不超过这么多像素（AI 看图的甜点区；坐标也按这张图算）
pub const SHOT_MAX: u32 = 1400;
/// 助手多久没动作就把那台电脑的键鼠还回去（那台的人就不再看到「AI 正在操作」）
pub const IDLE_SECS: u64 = 10;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "camelCase")]
pub enum Level {
    #[default]
    Off,
    /// 只能截屏
    View,
    /// 截屏 + 键鼠 + 剪贴板
    Control,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        Some(match s {
            "off" | "none" | "0" => Level::Off,
            "view" | "see" | "watch" | "1" => Level::View,
            "control" | "operate" | "full" | "2" => Level::Control,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Off => "off",
            Level::View => "view",
            Level::Control => "control",
        }
    }
}

/// 本机给助手的授权
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Access {
    /// 所有电脑（逐台设过的以逐台为准）
    #[serde(default)]
    pub all: Level,
    /// 逐台：电脑 id → 级别
    #[serde(default)]
    pub devices: BTreeMap<String, Level>,
    /// 到期时间（毫秒时间戳）；None = 一直有效，直到关掉
    #[serde(default)]
    pub until_ms: Option<u64>,
}

impl Access {
    pub fn load(dir: &Path) -> Access {
        std::fs::read(dir.join(ACCESS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    pub fn save(&self, dir: &Path) {
        let path = dir.join(ACCESS_FILE);
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    pub fn expired(&self, now: u64) -> bool {
        self.until_ms.is_some_and(|u| now >= u)
    }
    pub fn level(&self, dev: &str, now: u64) -> Level {
        if self.expired(now) {
            return Level::Off;
        }
        self.devices.get(dev).copied().unwrap_or(self.all)
    }
    /// 设一台（或 "all" = 全部：清掉逐台设置）。hours：多少小时后到期，None = 不改到期时间，Some(0) = 一直有效
    pub fn set(&mut self, dev: &str, level: Level, hours: Option<f64>) {
        if self.expired(now_ms()) {
            // 过期了重新授权：从全关开始，免得旧的逐台设置复活
            *self = Access::default();
        }
        if dev == "all" || dev == "*" {
            self.all = level;
            self.devices.clear();
        } else {
            self.devices.insert(dev.to_string(), level);
        }
        match hours {
            Some(h) if h > 0.0 => self.until_ms = Some(now_ms() + (h * 3_600_000.0) as u64),
            Some(_) => self.until_ms = None,
            None => {}
        }
        if self.all == Level::Off && self.devices.values().all(|l| *l == Level::Off) {
            self.until_ms = None;
        }
    }
    /// 急停：所有「操作」降为「只看」。返回是否有变化
    pub fn stop(&mut self) -> bool {
        let mut changed = false;
        if self.all == Level::Control {
            self.all = Level::View;
            changed = true;
        }
        for l in self.devices.values_mut() {
            if *l == Level::Control {
                *l = Level::View;
                changed = true;
            }
        }
        changed
    }
}

/// 记一行日志。文件太大时只留最近的一半
pub fn log(dir: &Path, entry: serde_json::Value) {
    use std::io::Write;
    let path = dir.join(LOG_FILE);
    if std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        if let Ok(s) = std::fs::read_to_string(&path) {
            let lines: Vec<&str> = s.lines().collect();
            let keep = lines[lines.len() / 2..].join("\n") + "\n";
            let _ = std::fs::write(&path, keep);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{entry}");
    }
}

/// 最近 n 条日志，新的在前
pub fn read_log(dir: &Path, n: usize) -> Vec<serde_json::Value> {
    let s = std::fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default();
    s.lines().rev().filter_map(|l| serde_json::from_str(l).ok()).take(n).collect()
}

/// 截图大小：按比例缩到长边 ≤ max（不放大）
pub fn shot_size(w: u32, h: u32, max: u32) -> (u32, u32) {
    crate::screen::target(w.max(1), h.max(1), max, max)
}

/// 标准 Base64（给 MCP 的图片）
pub fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// —— 键 ——

/// 一个字符 → (HID, 要不要按 Shift)。只认美式键盘上能直接打的 ASCII
pub fn char_hid(c: char) -> Option<(u16, bool)> {
    Some(match c {
        'a'..='z' => (0x04 + (c as u16 - 'a' as u16), false),
        'A'..='Z' => (0x04 + (c as u16 - 'A' as u16), true),
        '1'..='9' => (0x1E + (c as u16 - '1' as u16), false),
        '0' => (0x27, false),
        '\n' => (0x28, false),
        '\t' => (0x2B, false),
        ' ' => (0x2C, false),
        '-' => (0x2D, false),
        '_' => (0x2D, true),
        '=' => (0x2E, false),
        '+' => (0x2E, true),
        '[' => (0x2F, false),
        '{' => (0x2F, true),
        ']' => (0x30, false),
        '}' => (0x30, true),
        '\\' => (0x31, false),
        '|' => (0x31, true),
        ';' => (0x33, false),
        ':' => (0x33, true),
        '\'' => (0x34, false),
        '"' => (0x34, true),
        '`' => (0x35, false),
        '~' => (0x35, true),
        ',' => (0x36, false),
        '<' => (0x36, true),
        '.' => (0x37, false),
        '>' => (0x37, true),
        '/' => (0x38, false),
        '?' => (0x38, true),
        '!' => (0x1E, true),
        '@' => (0x1F, true),
        '#' => (0x20, true),
        '$' => (0x21, true),
        '%' => (0x22, true),
        '^' => (0x23, true),
        '&' => (0x24, true),
        '*' => (0x25, true),
        '(' => (0x26, true),
        ')' => (0x27, true),
        _ => return None,
    })
}

/// 一个键名 → HID。primary = 那台电脑的「主修饰键」（Mac ⌘，其他 Ctrl）
pub fn key_hid(name: &str, target_mac: bool) -> Option<u16> {
    let n = name.trim().to_ascii_lowercase();
    Some(match n.as_str() {
        "ctrl" | "control" | "ctl" => keymap::L_CTRL,
        "shift" => keymap::L_SHIFT,
        "alt" | "option" | "opt" => keymap::L_ALT,
        "cmd" | "command" | "win" | "windows" | "super" | "meta" | "gui" => keymap::L_GUI,
        "primary" | "mod" | "cmdorctrl" | "cmd_or_ctrl" => {
            if target_mac {
                keymap::L_GUI
            } else {
                keymap::L_CTRL
            }
        }
        "rctrl" => keymap::R_CTRL,
        "rshift" => keymap::R_SHIFT,
        "ralt" | "altgr" => keymap::R_ALT,
        "enter" | "return" => 0x28,
        "esc" | "escape" => keymap::ESC,
        "backspace" | "bksp" => 0x2A,
        "tab" => 0x2B,
        "space" | "spacebar" => 0x2C,
        "capslock" | "caps" => keymap::CAPS,
        "printscreen" | "prtsc" => 0x46,
        "insert" | "ins" => 0x49,
        "home" => 0x4A,
        "pageup" | "pgup" => 0x4B,
        "delete" | "del" | "forwarddelete" => 0x4C,
        "end" => 0x4D,
        "pagedown" | "pgdn" => 0x4E,
        "right" | "arrowright" => 0x4F,
        "left" | "arrowleft" => 0x50,
        "down" | "arrowdown" => 0x51,
        "up" | "arrowup" => 0x52,
        "menu" | "contextmenu" | "apps" => 0x65,
        "mute" | "volumemute" => 0x7F,
        "volumeup" => 0x80,
        "volumedown" => 0x81,
        "plus" => 0x2E,
        "minus" => 0x2D,
        _ => {
            if let Some(f) = n.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
                return match f {
                    1..=12 => Some(0x3A + f - 1),
                    13..=24 => Some(0x68 + f - 13),
                    _ => None,
                };
            }
            let mut cs = n.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) => char_hid(c).map(|(h, _)| h)?,
                _ => return None,
            }
        }
    })
}

/// "ctrl+shift+t" → [Ctrl, Shift, T]，按顺序按下、倒序松开
pub fn parse_combo(combo: &str, target_mac: bool) -> Result<Vec<u16>, String> {
    let parts: Vec<&str> = if combo.trim() == "+" { vec!["plus"] } else { combo.split('+').filter(|p| !p.trim().is_empty()).collect() };
    if parts.is_empty() {
        return Err("empty key combo".into());
    }
    parts.iter().map(|p| key_hid(p, target_mac).ok_or_else(|| format!("unknown key: {p}"))).collect()
}

/// 整段文字都能用美式键盘直接打出来吗（能的话旧版对方也能打；否则要走剪贴板粘贴）
pub fn typeable(text: &str) -> bool {
    text.chars().all(|c| c == '\r' || char_hid(c).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_expiry() {
        let mut a = Access::default();
        assert_eq!(a.level("x", 0), Level::Off);
        a.set("all", Level::View, Some(0.0));
        a.set("mac", Level::Control, None);
        let now = now_ms();
        assert_eq!(a.level("pc", now), Level::View);
        assert_eq!(a.level("mac", now), Level::Control);
        assert!(a.stop());
        assert_eq!(a.level("mac", now), Level::View);
        assert!(!a.stop());
        a.set("all", Level::Control, Some(1.0));
        assert!(a.devices.is_empty());
        assert_eq!(a.level("mac", now), Level::Control);
        assert_eq!(a.level("mac", now + 3_700_000), Level::Off);
        a.set("all", Level::Off, None);
        assert_eq!(a.until_ms, None);
    }

    #[test]
    fn keys() {
        assert_eq!(parse_combo("ctrl+shift+t", false).unwrap(), vec![0xE0, 0xE1, 0x17]);
        assert_eq!(parse_combo("primary+v", true).unwrap(), vec![0xE3, 0x19]);
        assert_eq!(parse_combo("primary+v", false).unwrap(), vec![0xE0, 0x19]);
        assert_eq!(parse_combo("F5", false).unwrap(), vec![0x3E]);
        assert_eq!(parse_combo("Enter", false).unwrap(), vec![0x28]);
        assert!(parse_combo("ctrl+nope", false).is_err());
        assert_eq!(char_hid('A'), Some((0x04, true)));
        assert_eq!(char_hid('?'), Some((0x38, true)));
        assert!(typeable("Hello, world! 123"));
        assert!(!typeable("你好"));
        // 每个能打的字符的 HID 在两个平台的键码表里都有
        for c in (32u8..127).map(|b| b as char) {
            let (h, _) = char_hid(c).unwrap();
            assert!(keymap::win_from_hid(h).is_some() && keymap::mac_from_hid(h).is_some(), "{c}");
        }
    }

    #[test]
    fn b64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn shot_sizes() {
        assert_eq!(shot_size(3840, 2160, 1400), (1400, 788));
        assert_eq!(shot_size(1280, 800, 1400), (1280, 800));
    }
}
