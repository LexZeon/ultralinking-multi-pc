//! 同一块显示器接在两台电脑上时，它此刻在显示谁。
//!
//! 显示器切到另一路输入后，线还插着，两台电脑的系统都以为自己在用它：光标和窗口会跑进看不见的屏，
//! 总览里同一块显示器也会在两台电脑上各出现一次。能读 DDC/CI 的电脑（Windows）每隔几秒问一下
//! 显示器「现在用的是哪一路输入」（VCP 0x60），再和自己接它的接口比：
//!
//! - 读到的是 HDMI，本机是用 DP 接的 → 它在显示别的电脑；
//! - 读到的就是本机这一路 → 在显示本机，那么别的电脑上同一块显示器就是在显示别人。
//!
//! 很多显示器在没显示本机时也照样回 DDC/CI，所以这样读是准的。读不出、编码不标准、两边说法矛盾时
//! 一律当「不知道」，界面照旧请用户选。用户自己切过输入时记下的编码（monitor-inputs.json）优先。

use crate::geometry::{same_monitor, Display};
use std::collections::{HashMap, HashSet};

/// 电脑接显示器用的接口
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Vga,
    Dvi,
    Dp,
    Hdmi,
}

/// MCCS 标准输入源编码属于哪种接口。USB-C、雷电等各家自定的编码不认；
/// 高字节不为 0 的也不认（两个字节分开用的显示器先经 active_code 拆开）
pub fn link_of_code(code: u16) -> Option<Link> {
    match code {
        0x01 | 0x02 => Some(Link::Vga),
        0x03 | 0x04 => Some(Link::Dvi),
        0x0F | 0x10 => Some(Link::Dp),
        0x11 | 0x12 => Some(Link::Hdmi),
        _ => None,
    }
}

/// 有的显示器把两个字节分开用：高字节是「问它的那一路」，低字节才是现在显示的那一路。
/// Alienware AW2726DL 实测：True_Dragon 经 HDMI 问，显示自己时回 0x1111；Mac 经 DP 问，显示 Mac 时回 0x0F0F、
/// 切到 True_Dragon 后回 0x0F11。高字节正好是本机接它的接口时才这样拆，别的看不懂的编码原样留着（后面不认）
pub fn active_code(link: Option<Link>, code: u16) -> u16 {
    let (hi, lo) = ((code >> 8) as u8, (code & 0xFF) as u8);
    if hi != 0 && link.is_some() && link_of_code(hi as u16) == link && link_of_code(lo as u16).is_some() {
        lo as u16
    } else {
        code
    }
}

/// 这块屏此刻在显示本机吗？None = 不知道。
/// here / away：用户切换时记下的「本机这一路」「别的电脑那一路」编码
pub fn verdict(link: Option<Link>, code: Option<u16>, here: Option<u16>, away: Option<u16>) -> Option<bool> {
    let raw = code?;
    // 记下的编码是原样读到的值，先按原样比
    if here == Some(raw) {
        return Some(true);
    }
    if away == Some(raw) && here.is_some_and(|h| h != raw) {
        return Some(false);
    }
    let code = active_code(link, raw);
    let (mine, now) = (link?, link_of_code(code)?);
    Some(mine == now)
}

/// 每台电脑报告的结果：哪些屏在显示自己、哪些在显示别人
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub here: HashSet<String>,
    pub away: HashSet<String>,
}

/// 哪些屏（"电脑/屏"）此刻在显示别的电脑。
/// direct：电脑自己读出来的「不在显示我」；还有推出来的：一台电脑说「这块显示器在显示我」，
/// 别的电脑上同型号的那块（每台只有一块这个型号时才推）就不在显示它们。两边都说在显示自己时不推
pub fn elsewhere(devices: &[(&str, &[Display])], reports: &HashMap<String, Report>) -> HashSet<String> {
    let mut out = HashSet::new();
    for (dev, _) in devices {
        if let Some(r) = reports.get(*dev) {
            out.extend(r.away.iter().map(|d| format!("{dev}/{d}")));
        }
    }
    for (dev, displays) in devices {
        let Some(r) = reports.get(*dev) else { continue };
        for d in displays.iter().filter(|d| r.here.contains(&d.id)) {
            for (other, theirs) in devices.iter().filter(|(o, _)| o != dev) {
                let twins: Vec<&Display> = theirs.iter().filter(|t| same_monitor(&t.name, &d.name)).collect();
                let [t] = twins.as_slice() else { continue };
                let claims = reports.get(*other).is_some_and(|o| o.here.contains(&t.id));
                if !claims {
                    out.insert(format!("{other}/{}", t.id));
                }
            }
        }
    }
    out
}

/// 本机哪些屏值得去读：别的电脑上有同型号的显示器（可能是同一块，接在两台电脑上）
pub fn shared_candidates(mine: &[Display], others: &[&[Display]]) -> Vec<String> {
    mine.iter().filter(|d| others.iter().any(|o| o.iter().any(|t| same_monitor(&t.name, &d.name)))).map(|d| d.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disp(id: &str, name: &str) -> Display {
        Display { id: id.into(), name: name.into(), width: 100, height: 100, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 }
    }

    #[test]
    fn codes() {
        assert_eq!(link_of_code(0x11), Some(Link::Hdmi));
        assert_eq!(link_of_code(0x0F), Some(Link::Dp));
        assert_eq!(link_of_code(0x1111), None);
        assert_eq!(link_of_code(0x1B), None);
        assert_eq!(link_of_code(0x0311), None);
    }

    #[test]
    fn verdicts() {
        // True_Dragon 用 DP 接 ASUS，ASUS 读到 HDMI-1：在显示别的电脑
        assert_eq!(verdict(Some(Link::Dp), Some(0x11), None, None), Some(false));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x11), None, None), Some(true));
        assert_eq!(verdict(Some(Link::Dp), None, None, None), None);
        assert_eq!(verdict(None, Some(0x11), None, None), None);
        assert_eq!(verdict(Some(Link::Dp), Some(0x1B), None, None), None);
        // 记下的编码优先（两路都是 DP 时只能靠它）
        assert_eq!(verdict(Some(Link::Dp), Some(0x10), Some(0x0F), Some(0x10)), Some(false));
        assert_eq!(verdict(Some(Link::Dp), Some(0x0F), Some(0x0F), Some(0x10)), Some(true));
        // 外星人：高字节是问它的那一路，低字节才是现在显示的
        assert_eq!(verdict(Some(Link::Dp), Some(0x0F0F), None, None), Some(true));
        assert_eq!(verdict(Some(Link::Dp), Some(0x0F11), None, None), Some(false));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x1111), None, None), Some(true));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x110F), None, None), Some(false));
        // 高字节不是本机这一路：看不懂，不猜
        assert_eq!(verdict(Some(Link::Dp), Some(0x1111), None, None), None);
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x0311), None, None), None);
    }

    #[test]
    fn infer_other_side() {
        let td = vec![disp("DISPLAY6", "AW2726DL"), disp("DISPLAY5", "ASUS PA279"), disp("DISPLAY1", "Display 1")];
        let mac = vec![disp("4", "AW2726DL"), disp("5", "ASUS PA279")];
        let devs = [("td", td.as_slice()), ("mac", mac.as_slice())];
        let mut reports = HashMap::new();
        reports.insert("td".to_string(), Report { here: HashSet::from(["DISPLAY6".to_string()]), away: HashSet::from(["DISPLAY5".to_string()]) });
        let e = elsewhere(&devs, &reports);
        assert_eq!(e, HashSet::from(["td/DISPLAY5".to_string(), "mac/4".to_string()]));
        // 两边都说在显示自己：不推
        reports.insert("mac".to_string(), Report { here: HashSet::from(["4".to_string()]), away: HashSet::new() });
        let e = elsewhere(&devs, &reports);
        assert_eq!(e, HashSet::from(["td/DISPLAY5".to_string()]));
        assert_eq!(shared_candidates(&td, &[mac.as_slice()]), vec!["DISPLAY6".to_string(), "DISPLAY5".to_string()]);
    }
}
