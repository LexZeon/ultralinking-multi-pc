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

/// 显示器能力字符串里它支持的输入源（vcp(… 60(0F 11 12) …)）。没写就空
pub fn input_options(caps: &str) -> Vec<u16> {
    let lower = caps.to_ascii_lowercase();
    let Some(start) = lower.find("vcp(") else { return Vec::new() };
    let b = lower.as_bytes();
    let mut i = start + 4;
    let mut depth = 0usize;
    let mut tok = String::new();
    // 在 vcp(...) 这一层找到「60」后面紧跟的括号
    while i < b.len() {
        let c = b[i] as char;
        match c {
            '(' => {
                if depth == 0 && tok == "60" {
                    let rest = &lower[i + 1..];
                    let end = rest.find(')').unwrap_or(rest.len());
                    let mut v: Vec<u16> = rest[..end].split_whitespace().filter_map(|t| u16::from_str_radix(t, 16).ok()).collect();
                    v.dedup();
                    return v;
                }
                depth += 1;
                tok.clear();
            }
            ')' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                tok.clear();
            }
            c if c.is_ascii_hexdigit() => tok.push(c),
            _ => tok.clear(),
        }
        i += 1;
    }
    Vec::new()
}

/// 不知道「切到那台用哪个编码」时，按顺序试哪些：显示器报的输入源（没报就用标准的 DP / HDMI 编码），
/// 去掉本机这一路和已知是别的电脑的那几路；知道那台用什么接口就只留这种接口的
pub fn try_order(options: &[u16], mine: Option<u16>, others: &[u16], link: Option<Link>) -> Vec<u16> {
    let base: Vec<u16> = if options.is_empty() { vec![0x0F, 0x10, 0x11, 0x12] } else { options.to_vec() };
    base.into_iter()
        .filter(|c| Some(*c) != mine && !others.contains(c))
        .filter(|c| link_of_code(*c).is_some())
        .filter(|c| link.is_none_or(|l| link_of_code(*c) == Some(l)))
        .collect()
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
///
/// shared：还有别的电脑用同一种接口接着这块显示器（比如两台都走 HDMI，一台接 HDMI-1、一台接 HDMI-2）。
/// 这时读到「HDMI」只说明是这两台之一，不能说是本机；读到别的接口才能肯定不是本机。
/// 记住过的编码、和高字节标明「问它的那一路」的编码都精确到口，不受影响
pub fn verdict(link: Option<Link>, code: Option<u16>, here: Option<u16>, away: Option<u16>, shared: bool) -> Option<bool> {
    let raw = code?;
    // 记下的编码是原样读到的值，先按原样比
    if here == Some(raw) {
        return Some(true);
    }
    if away == Some(raw) && here.is_some_and(|h| h != raw) {
        return Some(false);
    }
    let code = active_code(link, raw);
    if code != raw {
        // 高字节 = 问它的那一路（精确到口），低字节 = 现在显示的那一路
        return Some(code == raw >> 8);
    }
    let (mine, now) = (link?, link_of_code(code)?);
    if mine != now {
        return Some(false);
    }
    (!shared).then_some(true)
}

pub fn link_name(l: Link) -> &'static str {
    match l {
        Link::Vga => "vga",
        Link::Dvi => "dvi",
        Link::Dp => "dp",
        Link::Hdmi => "hdmi",
    }
}

pub fn link_from_name(s: &str) -> Option<Link> {
    match s {
        "vga" => Some(Link::Vga),
        "dvi" => Some(Link::Dvi),
        "dp" => Some(Link::Dp),
        "hdmi" => Some(Link::Hdmi),
        _ => None,
    }
}

/// 一台别的电脑（在线不在线都算）：它的屏、接口类型（不知道的不在表里）、它「接着没启用」的显示器名字
pub type PeerCopies<'a> = (&'a [Display], &'a HashMap<String, Link>, &'a [String]);

/// 本机哪些屏「接口类型不唯一」：别的电脑（在线不在线都算：不在线的电脑，显示器照样可能停在它那一路；
/// 接口类型用它上次报的）也接着同一块显示器（同型号、每台只一块），而且用同一种接口。
/// 这些屏只凭「读到的编码是本机这种接口」判断不了是不是在显示本机
pub fn shared_links(mine: &[Display], my_links: &HashMap<String, Link>, peers: &[PeerCopies]) -> HashSet<String> {
    let mut out = HashSet::new();
    for d in mine {
        let Some(l) = my_links.get(&d.id) else { continue };
        let clash = peers.iter().any(|(ds, links, _)| {
            let twins: Vec<&Display> = ds.iter().filter(|t| same_monitor(&t.name, &d.name)).collect();
            matches!(twins.as_slice(), [t] if links.get(&t.id) == Some(l))
        });
        if clash {
            out.insert(d.id.clone());
        }
    }
    out
}

/// 本机哪些屏的显示器还接着另外两台以上的电脑（在线不在线、启用没启用都算）。
/// 这些屏不能用排除法学「本机这一路」：读到的和某一台那一路不同，也可能是第三台的
/// （12-20 LexZeon：ASUS 同时接 Mac、True_Dragon，读到的 Mac 那一路和 True_Dragon 的不同，就被记成了本机这一路）
pub fn crowded(mine: &[Display], peers: &[PeerCopies]) -> HashSet<String> {
    mine.iter()
        .filter(|d| peers.iter().filter(|(ds, _, idle)| ds.iter().any(|t| same_monitor(&t.name, &d.name)) || idle.iter().any(|n| same_monitor(n, &d.name))).count() >= 2)
        .map(|d| d.id.clone())
        .collect()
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

/// 重新协商时降到哪一档：只从这块屏自己报的模式里挑（宽、高、刷新率），不写死任何分辨率。
/// 横竖方向和现在一样、像素比现在少；同刷新率的优先；再挑最接近「长宽各一半」的（整数倍缩放的模式显示器一般原生支持，
/// 换过去显示器一定重新握手）。一个合适的都没有就不降（返回 None），不硬塞一个它不支持的模式。
/// 12-17：竖着用的 ASUS（2160x3840）被按横的 1920x1080 降，Windows 拒绝，重新协商等于没做
pub fn lower_mode(cur: (u32, u32, u32), modes: &[(u32, u32, u32)]) -> Option<(u32, u32, u32)> {
    let (cw, ch, chz) = cur;
    let portrait = ch > cw;
    let area = |w: u32, h: u32| w as u64 * h as u64;
    let half = area(cw, ch) / 4;
    modes
        .iter()
        .copied()
        .filter(|&(w, h, _)| w > 0 && h > 0 && (h > w) == portrait && area(w, h) < area(cw, ch))
        .min_by_key(|&(w, h, hz)| (hz != chz, area(w, h).abs_diff(half), hz.abs_diff(chz)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn lower_mode_keeps_orientation_and_refresh() {
        // 竖屏（ASUS 竖着用）：只挑竖的，最接近长宽各一半
        let modes = [(3840, 2160, 60), (1920, 1080, 60), (2160, 3840, 60), (1080, 1920, 60), (1080, 1920, 30), (1440, 2560, 60), (720, 1280, 60)];
        assert_eq!(lower_mode((2160, 3840, 60), &modes), Some((1080, 1920, 60)));
        // 横屏同理
        assert_eq!(lower_mode((3840, 2160, 60), &modes), Some((1920, 1080, 60)));
        // 现在 144Hz：有同刷新率的就用同刷新率的
        let hi = [(1280, 720, 60), (1920, 1080, 60), (1920, 1080, 144), (1280, 720, 144)];
        assert_eq!(lower_mode((2560, 1440, 144), &hi), Some((1280, 720, 144)));
        // 没有同刷新率的：照样降，挑像素最接近一半、刷新率最接近的
        assert_eq!(lower_mode((2560, 1440, 120), &hi), Some((1280, 720, 144)));
        assert_eq!(lower_mode((2560, 1440, 75), &hi), Some((1280, 720, 60)));
        // 同方向更小的一个都没有：不降（不硬塞不支持的模式）
        assert_eq!(lower_mode((1080, 1920, 60), &[(1920, 1080, 60), (1080, 1920, 60)]), None);
        assert_eq!(lower_mode((1080, 1920, 60), &[]), None);
    }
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
        assert_eq!(verdict(Some(Link::Dp), Some(0x11), None, None, false), Some(false));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x11), None, None, false), Some(true));
        assert_eq!(verdict(Some(Link::Dp), None, None, None, false), None);
        assert_eq!(verdict(None, Some(0x11), None, None, false), None);
        assert_eq!(verdict(Some(Link::Dp), Some(0x1B), None, None, false), None);
        // 记下的编码优先（两路都是 DP 时只能靠它）
        assert_eq!(verdict(Some(Link::Dp), Some(0x10), Some(0x0F), Some(0x10), false), Some(false));
        assert_eq!(verdict(Some(Link::Dp), Some(0x0F), Some(0x0F), Some(0x10), false), Some(true));
        // 外星人：高字节是问它的那一路，低字节才是现在显示的
        assert_eq!(verdict(Some(Link::Dp), Some(0x0F0F), None, None, false), Some(true));
        assert_eq!(verdict(Some(Link::Dp), Some(0x0F11), None, None, false), Some(false));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x1111), None, None, false), Some(true));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x110F), None, None, false), Some(false));
        // 高字节不是本机这一路：看不懂，不猜
        assert_eq!(verdict(Some(Link::Dp), Some(0x1111), None, None, false), None);
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x0311), None, None, false), None);
        // 两台都用 HDMI 接（一台 HDMI-1、一台 HDMI-2）：读到 HDMI 不能说是本机；读到 DP 肯定不是本机
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x12), None, None, true), None);
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x0F), None, None, true), Some(false));
        // 记住过的编码、高字节标明问它那一路的编码精确到口，照样算
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x12), Some(0x12), None, true), Some(true));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x1111), None, None, true), Some(true));
        assert_eq!(verdict(Some(Link::Hdmi), Some(0x1112), None, None, true), Some(false));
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

    #[test]
    fn shared_links_finds_same_interface_on_another_computer() {
        let d = |id: &str, name: &str| Display { id: id.into(), name: name.into(), width: 1, height: 1, x: 0, y: 0, physical_mm: [0, 0], scale: 1.0 };
        let mine = vec![d("DISPLAY2", "ASUS PA279"), d("DISPLAY1", "Display 1")];
        let my_links = HashMap::from([("DISPLAY2".to_string(), Link::Hdmi), ("DISPLAY1".to_string(), Link::Hdmi)]);
        let mac = vec![d("5", "ASUS PA279")];
        let td = vec![d("DISPLAY5", "ASUS PA279")];
        let mac_links = HashMap::from([("5".to_string(), Link::Hdmi)]);
        let td_links = HashMap::from([("DISPLAY5".to_string(), Link::Dp)]);
        let none: Vec<String> = vec![];
        assert_eq!(shared_links(&mine, &my_links, &[(&mac, &mac_links, &none), (&td, &td_links, &none)]), HashSet::from(["DISPLAY2".to_string()]));
        assert!(shared_links(&mine, &my_links, &[(&td, &td_links, &none)]).is_empty());
        // 不知道对方用什么接口（老版本）：照旧
        assert!(shared_links(&mine, &my_links, &[(&mac, &HashMap::new(), &none)]).is_empty());
        let idle = vec!["ASUS PA279".to_string()];
        // 另外两台都接着：不能用排除法
        assert!(crowded(&mine, &[(&mac, &mac_links, &none)]).is_empty());
        assert_eq!(crowded(&mine, &[(&mac, &mac_links, &none), (&[], &HashMap::new(), &idle)]), HashSet::from(["DISPLAY2".to_string()]));
    }

    #[test]
    fn reads_input_options_from_capabilities() {
        let caps = "(prot(monitor)type(LCD)model(AW2726DL)cmds(01 02 03 07 0C E3 F3)vcp(02 04 05 08 10 12 14(05 08 0B) 16 18 1A 52 60( 0F 11 12) AC AE B2 B6 C6 C8 C9 D6(01 04 05) DC(00 02 03 05) DF FD)mswhql(1)mccs_ver(2.1))";
        assert_eq!(input_options(caps), vec![0x0F, 0x11, 0x12]);
        assert_eq!(input_options("(vcp(10 12 60(1B 0F 11)))"), vec![0x1B, 0x0F, 0x11]);
        assert!(input_options("(vcp(10 12))").is_empty());
        assert!(input_options("garbage").is_empty());
        // 「60」只认 vcp 那一层，别的括号里的 60 不算
        assert_eq!(input_options("(vcp(14(60 61) 60(0F)))"), vec![0x0F]);
    }

    #[test]
    fn try_order_skips_known_inputs() {
        assert_eq!(try_order(&[0x0F, 0x11, 0x12], Some(0x0F), &[], None), vec![0x11, 0x12]);
        assert_eq!(try_order(&[0x0F, 0x11, 0x12], Some(0x0F), &[0x12], None), vec![0x11]);
        assert_eq!(try_order(&[0x0F, 0x11], Some(0x0F), &[], Some(Link::Hdmi)), vec![0x11]);
        assert_eq!(try_order(&[], Some(0x11), &[], None), vec![0x0F, 0x10, 0x12]);
    }
}
