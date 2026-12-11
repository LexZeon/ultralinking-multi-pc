//! Windows 显示配置（CCD API）：显示器的真实型号名；把「给别的电脑用」的屏从桌面上暂时摘掉。
//!
//! 显示器的输入源切到别的电脑后，线还插着，Windows 仍以为它在用：光标和窗口会跑进看不见的屏。
//! 摘掉 = 这条显示路径不再激活（像在「显示设置」里选「断开此显示器」），但不写进系统的显示数据库，
//! 所以恢复时用「扩展」拓扑就回到原来的排列和分辨率。

use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};

fn active() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    unsafe {
        for _ in 0..3 {
            let (mut np, mut nm) = (0u32, 0u32);
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != 0 {
                return None;
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
            let r = QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), std::ptr::null_mut());
            // 122 = ERROR_INSUFFICIENT_BUFFER：两次调用之间显示器变了，重来
            if r == 122 {
                continue;
            }
            if r != 0 {
                return None;
            }
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Some((paths, modes));
        }
        None
    }
}

fn wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
}

/// 这条路径对应的 GDI 名字（"DISPLAY2"，和 EnumDisplayMonitors 的 szDevice 一致，去掉 \\.\）
fn source_id(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    unsafe {
        let mut n: DISPLAYCONFIG_SOURCE_DEVICE_NAME = std::mem::zeroed();
        n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        n.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        n.header.adapterId = p.sourceInfo.adapterId;
        n.header.id = p.sourceInfo.id;
        (DisplayConfigGetDeviceInfo(&mut n.header) == 0).then(|| wide(&n.viewGdiDeviceName).trim_start_matches(r"\\.\").to_string())
    }
}

/// 显示器自己报的型号名（EDID），比如 "AW2726DL"；笔记本内屏常常是空的
fn target_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    unsafe {
        let mut n: DISPLAYCONFIG_TARGET_DEVICE_NAME = std::mem::zeroed();
        n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        n.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        n.header.adapterId = p.targetInfo.adapterId;
        n.header.id = p.targetInfo.id;
        if DisplayConfigGetDeviceInfo(&mut n.header) != 0 {
            return None;
        }
        let s = wide(&n.monitorFriendlyDeviceName).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// 本机用什么接口接这块屏（CCD 的 outputTechnology）。USB-C 走 DP 时显示器那边常是各家自定的编码，
/// 照样报 Dp，读到的编码不认就当不知道
pub fn link(id: &str) -> Option<crate::monitor::Link> {
    use crate::monitor::Link;
    let (paths, _) = active()?;
    let p = paths.iter().find(|p| source_id(p).as_deref() == Some(id))?;
    match p.targetInfo.outputTechnology {
        0 => Some(Link::Vga),
        4 => Some(Link::Dvi),
        5 => Some(Link::Hdmi),
        10 | 19 => Some(Link::Dp),
        _ => None,
    }
}

/// GDI 名字 → 显示器型号名
pub fn friendly_names() -> Vec<(String, String)> {
    let Some((paths, _)) = active() else { return vec![] };
    paths.iter().filter_map(|p| Some((source_id(p)?, target_name(p)?))).collect()
}

/// 把这些屏从桌面上摘掉（其余的屏保持原样）。至少留一块屏，不然这台电脑就没有画面了
pub fn detach(ids: &[String]) -> Result<(), String> {
    let (paths, modes) = active().ok_or("QueryDisplayConfig failed")?;
    let keep: Vec<DISPLAYCONFIG_PATH_INFO> = paths.iter().filter(|p| source_id(p).is_none_or(|id| !ids.contains(&id))).copied().collect();
    if keep.len() == paths.len() {
        return Ok(());
    }
    if keep.is_empty() {
        return Err("lastDisplay".into());
    }
    let r = unsafe { SetDisplayConfig(keep.len() as u32, keep.as_ptr(), modes.len() as u32, modes.as_ptr(), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES) };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("SetDisplayConfig {r}"))
    }
}

/// 恢复所有摘掉的屏：回到系统记住的「扩展」排列（摘的时候没有改它）
pub fn restore() -> Result<(), String> {
    let r = unsafe { SetDisplayConfig(0, std::ptr::null(), 0, std::ptr::null(), SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("SetDisplayConfig {r}"))
    }
}

// —— DDC/CI：让显示器自己切输入源（VCP 0x60）。显示器菜单里 DDC/CI 要开着（大多数默认开）——

use windows_sys::Win32::Devices::Display::{DestroyPhysicalMonitors, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, SetVCPFeature, PHYSICAL_MONITOR};
use windows_sys::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};

const VCP_INPUT: u8 = 0x60;

unsafe extern "system" fn find_monitor(h: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
    let (want, out) = &mut *(l as *mut (String, HMONITOR));
    let mut mi: MONITORINFOEXW = std::mem::zeroed();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(h, &mut mi as *mut _ as *mut _) != 0 && wide(&mi.szDevice).trim_start_matches(r"\\.\") == want.as_str() {
        *out = h;
        return 0;
    }
    1
}

/// 对这块屏（GDI 名字）的物理显示器做点事。摘掉的屏没有 HMONITOR，找不到
fn with_physical<T>(id: &str, f: impl FnOnce(windows_sys::Win32::Foundation::HANDLE) -> Option<T>) -> Option<T> {
    unsafe {
        let mut st: (String, HMONITOR) = (id.to_string(), std::ptr::null_mut());
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(find_monitor), &mut st as *mut _ as LPARAM);
        if st.1.is_null() {
            return None;
        }
        let mut n = 0u32;
        if GetNumberOfPhysicalMonitorsFromHMONITOR(st.1, &mut n) == 0 || n == 0 {
            return None;
        }
        let mut pm: Vec<PHYSICAL_MONITOR> = vec![std::mem::zeroed(); n as usize];
        if GetPhysicalMonitorsFromHMONITOR(st.1, n, pm.as_mut_ptr()) == 0 {
            return None;
        }
        let r = f(pm[0].hPhysicalMonitor);
        DestroyPhysicalMonitors(n, pm.as_ptr());
        r
    }
}

/// 显示器现在用的输入源（MCCS 编码，比如 0x0F DP1、0x11 HDMI1；有的型号用自己的编码）
pub fn get_input(id: &str) -> Option<u16> {
    with_physical(id, |h| unsafe {
        let (mut cur, mut max) = (0u32, 0u32);
        (GetVCPFeatureAndVCPFeatureReply(h, VCP_INPUT, std::ptr::null_mut(), &mut cur, &mut max) != 0).then_some(cur as u16)
    })
}

pub fn set_input(id: &str, code: u16) -> bool {
    with_physical(id, |h| unsafe { (SetVCPFeature(h, VCP_INPUT, code as u32) != 0).then_some(()) }).is_some()
}
