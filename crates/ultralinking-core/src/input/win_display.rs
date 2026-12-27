//! Windows 显示配置（CCD API）：显示器的真实型号名；把「给别的电脑用」的屏从桌面上暂时摘掉。
//!
//! 显示器的输入源切到别的电脑后，线还插着，Windows 仍以为它在用：光标和窗口会跑进看不见的屏。
//! 摘掉 = 这条显示路径不再激活（像在「显示设置」里选「断开此显示器」），但不写进系统的显示数据库，
//! 所以恢复时用「扩展」拓扑就回到原来的排列和分辨率。

use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};

fn active() -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    query(QDC_ONLY_ACTIVE_PATHS)
}

fn query(flags: u32) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    unsafe {
        for _ in 0..3 {
            let (mut np, mut nm) = (0u32, 0u32);
            if GetDisplayConfigBufferSizes(flags, &mut np, &mut nm) != 0 {
                return None;
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = vec![std::mem::zeroed(); np as usize];
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = vec![std::mem::zeroed(); nm as usize];
            let r = QueryDisplayConfig(flags, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), std::ptr::null_mut());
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
    let (paths, _) = active()?;
    let p = paths.iter().find(|p| source_id(p).as_deref() == Some(id))?;
    link_of_tech(p.targetInfo.outputTechnology)
}

fn link_of_tech(t: i32) -> Option<crate::monitor::Link> {
    use crate::monitor::Link;
    match t {
        0 => Some(Link::Vga),
        4 => Some(Link::Dvi),
        5 => Some(Link::Hdmi),
        10 | 19 => Some(Link::Dp),
        _ => None,
    }
}

/// 线接着、却没启用的显示器（「仅电脑屏幕」、在显示设置里断开的）：系统列出了这个显示器
/// （targetAvailable），但没有一条启用的路径通到它。按显卡 + 目标编号去重
pub fn idle() -> Vec<super::IdleMonitor> {
    let Some((all, _)) = query(QDC_ALL_PATHS) else { return vec![] };
    let key = |p: &DISPLAYCONFIG_PATH_INFO| (p.targetInfo.adapterId.LowPart, p.targetInfo.adapterId.HighPart, p.targetInfo.id);
    // 1 = DISPLAYCONFIG_PATH_ACTIVE
    let on: Vec<_> = all.iter().filter(|p| p.flags & 1 != 0).map(key).collect();
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for p in all.iter().filter(|p| p.targetInfo.targetAvailable != 0) {
        let k = key(p);
        if on.contains(&k) || seen.contains(&k) {
            continue;
        }
        seen.push(k);
        // 0x80000000 = 内屏（笔记本合上盖子等）：不算可以启用的外接屏
        if p.targetInfo.outputTechnology == i32::MIN {
            continue;
        }
        if let Some(name) = target_name(p) {
            out.push(super::IdleMonitor { name, link: link_of_tech(p.targetInfo.outputTechnology) });
        }
    }
    out
}

/// 这块屏是笔记本的内屏吗（outputTechnology：LVDS、嵌入式 DP / UDI、INTERNAL）
pub fn internal(id: &str) -> bool {
    let Some((paths, _)) = active() else { return false };
    paths.iter().find(|p| source_id(p).as_deref() == Some(id)).is_some_and(|p| matches!(p.targetInfo.outputTechnology as u32, 6 | 11 | 13 | 0x8000_0000))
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
    let mut modes = modes;
    keep_origin(&keep, &mut modes);
    let r = unsafe { SetDisplayConfig(keep.len() as u32, keep.as_ptr(), modes.len() as u32, modes.as_ptr(), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES) };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("SetDisplayConfig {r}"))
    }
}

/// 摘掉的是主屏（桌面原点 0,0 那块）时，剩下的屏里得有一块在原点，否则 SetDisplayConfig 不接受：
/// 把离原点最近的那块挪到原点，其余跟着平移（相对位置不变）
fn keep_origin(keep: &[DISPLAYCONFIG_PATH_INFO], modes: &mut [DISPLAYCONFIG_MODE_INFO]) {
    let mut idx: Vec<usize> = keep
        .iter()
        .map(|p| unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize)
        .filter(|&i| i < modes.len() && modes[i].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
        .collect();
    idx.sort_unstable();
    idx.dedup();
    let pos = |m: &DISPLAYCONFIG_MODE_INFO| unsafe { m.Anonymous.sourceMode.position };
    if idx.is_empty() || idx.iter().any(|&i| pos(&modes[i]).x == 0 && pos(&modes[i]).y == 0) {
        return;
    }
    let Some(&o) = idx.iter().min_by_key(|&&i| pos(&modes[i]).x.unsigned_abs() as u64 + pos(&modes[i]).y.unsigned_abs() as u64) else { return };
    let (dx, dy) = (pos(&modes[o]).x, pos(&modes[o]).y);
    for &i in &idx {
        unsafe {
            modes[i].Anonymous.sourceMode.position.x -= dx;
            modes[i].Anonymous.sourceMode.position.y -= dy;
        }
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
    get_vcp(id, VCP_INPUT)
}

pub fn get_vcp(id: &str, vcp: u8) -> Option<u16> {
    with_physical(id, |h| unsafe {
        let (mut cur, mut max) = (0u32, 0u32);
        (GetVCPFeatureAndVCPFeatureReply(h, vcp, std::ptr::null_mut(), &mut cur, &mut max) != 0).then_some(cur as u16)
    })
}

/// 显示器的 DDC/CI 能力字符串（里面 vcp(… 60(0F 11 12) …) 是它的输入源）
pub fn capabilities(id: &str) -> Option<String> {
    use windows_sys::Win32::Devices::Display::{CapabilitiesRequestAndCapabilitiesReply, GetCapabilitiesStringLength};
    with_physical(id, |h| unsafe {
        let mut n = 0u32;
        if GetCapabilitiesStringLength(h, &mut n) == 0 || n == 0 || n > 64 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; n as usize];
        if CapabilitiesRequestAndCapabilitiesReply(h, buf.as_mut_ptr(), n) == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    })
}

pub fn set_input(id: &str, code: u16) -> bool {
    set_vcp(id, VCP_INPUT, code)
}

pub fn set_vcp(id: &str, vcp: u8, value: u16) -> bool {
    with_physical(id, |h| unsafe { (SetVCPFeature(h, vcp, value as u32) != 0).then_some(()) }).is_some()
}

/// 让电脑和这块显示器重新协商一次画面格式：先换到低一档（1920x1080，同刷新率），再换回原来的模式，位置不变。
/// 12-17 真机：显示器切输入后 HDMI 断了又接上，Windows 照旧按 4K60 送，显示器没接住、一直黑着；手动降一档再升回就亮了。
/// 只改这一块屏，不写注册表（换回原来的模式）
pub fn relink(id: &str) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{ChangeDisplaySettingsExW, EnumDisplaySettingsW, DEVMODEW, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS};
    let name: Vec<u16> = format!(r"\\.\{id}").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut cur: DEVMODEW = std::mem::zeroed();
        cur.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut cur) == 0 {
            return false;
        }
        // 降一档：只从这块屏自己报的模式里挑（见 monitor::lower_mode），方向、刷新率都不写死
        let mut modes = Vec::new();
        let mut i = 0u32;
        while i < 4000 {
            let mut m: DEVMODEW = std::mem::zeroed();
            m.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(name.as_ptr(), i, &mut m) == 0 {
                break;
            }
            i += 1;
            if m.dmBitsPerPel == cur.dmBitsPerPel {
                modes.push((m.dmPelsWidth, m.dmPelsHeight, m.dmDisplayFrequency));
            }
        }
        let Some((lw, lh, lhz)) = crate::monitor::lower_mode((cur.dmPelsWidth, cur.dmPelsHeight, cur.dmDisplayFrequency), &modes) else {
            log::info!("重新协商 {id}：{}x{}@{} 没有同方向、更小的模式可降（共 {} 个模式），不做", cur.dmPelsWidth, cur.dmPelsHeight, cur.dmDisplayFrequency, modes.len());
            return false;
        };
        let mut low = cur;
        low.dmPelsWidth = lw;
        low.dmPelsHeight = lh;
        low.dmDisplayFrequency = lhz;
        low.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_POSITION;
        let mut back = cur;
        back.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_POSITION;
        let a = ChangeDisplaySettingsExW(name.as_ptr(), &low, std::ptr::null_mut(), 0, std::ptr::null());
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let b = ChangeDisplaySettingsExW(name.as_ptr(), &back, std::ptr::null_mut(), 0, std::ptr::null());
        log::info!("重新协商 {id}：降到 {}x{}@{}（{a}），回到 {}x{}@{}（{b}）", low.dmPelsWidth, low.dmPelsHeight, low.dmDisplayFrequency, cur.dmPelsWidth, cur.dmPelsHeight, cur.dmDisplayFrequency);
        a == 0 && b == 0
    }
}

// —— 显示器变化的系统通知 ——
//
// 插拔、改分辨率、改缩放、改排列、显示器睡醒时 Windows 会给顶层窗口广播 WM_DISPLAYCHANGE / WM_SETTINGCHANGE，
// 显示器设备出现或消失还会发 WM_DEVICECHANGE（要先登记关心显示器这一类设备）。只收广播的窗口不能是
// 「仅消息」窗口（收不到广播），所以建一个从不显示的普通顶层窗口。

static DISPLAY_CHANGED: std::sync::OnceLock<std::sync::Arc<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
/// 系统要睡（true）/ 醒来（false）：同一个窗口收 WM_POWERBROADCAST（顶层窗口都会收到）
static SLEEP_CHANGED: std::sync::OnceLock<std::sync::Arc<dyn Fn(bool) + Send + Sync>> = std::sync::OnceLock::new();

/// 登记睡眠通知（窗口由 [`watch`] 建；它没建起来时收不到，靠断线兜底）
pub fn watch_sleep(changed: std::sync::Arc<dyn Fn(bool) + Send + Sync>) {
    let _ = SLEEP_CHANGED.set(changed);
}

unsafe extern "system" fn watch_proc(h: windows_sys::Win32::Foundation::HWND, msg: u32, w: windows_sys::Win32::Foundation::WPARAM, l: LPARAM) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if msg == WM_POWERBROADCAST {
        // PBT_APMSUSPEND = 4：几秒内就睡；PBT_APMRESUMESUSPEND = 7 / PBT_APMRESUMEAUTOMATIC = 0x12：醒了
        let asleep = match w as u32 {
            4 => Some(true),
            7 | 0x12 => Some(false),
            _ => None,
        };
        if let (Some(a), Some(f)) = (asleep, SLEEP_CHANGED.get()) {
            f(a);
        }
    }
    // 关机、重启、注销：系统随后直接结束进程。不记一行的话，日志断得和崩溃一模一样
    if msg == WM_ENDSESSION && w != 0 {
        crate::logfile::leaving(if l as u32 & ENDSESSION_LOGOFF != 0 { "系统注销" } else { "系统关机或重启" });
        crate::disk::flush(std::time::Duration::from_secs(2));
    }
    let hit = match msg {
        WM_DISPLAYCHANGE | WM_DPICHANGED => true,
        // 改缩放、任务栏挪屏都会改工作区
        WM_SETTINGCHANGE => w as u32 == SPI_SETWORKAREA || w == 0,
        WM_DEVICECHANGE => matches!(w as u32, DBT_DEVNODES_CHANGED | DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE),
        _ => false,
    };
    if hit {
        if let Some(f) = DISPLAY_CHANGED.get() {
            f();
        }
    }
    DefWindowProcW(h, msg, w, l)
}

/// 开始收显示器变化的通知（只开一次）
pub fn watch(changed: std::sync::Arc<dyn Fn() + Send + Sync>) -> bool {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    if DISPLAY_CHANGED.set(changed).is_err() {
        return true;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("ulpc-display-watch".into()).spawn(move || unsafe {
        let class: Vec<u16> = "UltraLinkingDisplayWatch\0".encode_utf16().collect();
        let hinst = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(watch_proc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if hwnd.is_null() {
            let _ = tx.send(false);
            return;
        }
        // 显示器这一类设备接口 {E6F07B5F-EE97-4A90-B076-33F57BF4EAA7}
        let mut filter: DEV_BROADCAST_DEVICEINTERFACE_W = std::mem::zeroed();
        filter.dbcc_size = std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32;
        filter.dbcc_devicetype = DBT_DEVTYP_DEVICEINTERFACE;
        filter.dbcc_classguid = windows_sys::core::GUID::from_u128(0xE6F07B5F_EE97_4A90_B076_33F57BF4EAA7);
        RegisterDeviceNotificationW(hwnd, &filter as *const _ as *const _, DEVICE_NOTIFY_WINDOW_HANDLE);
        let _ = tx.send(true);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
    spawned.is_ok() && rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false)
}
