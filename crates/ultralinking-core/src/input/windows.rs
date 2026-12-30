//! Windows：低级钩子（WH_MOUSE_LL / WH_KEYBOARD_LL）采集，SendInput 注入。
//! 进程按「每显示器 DPI 感知 v2」运行，坐标都是物理像素。
//! 交出控制时把光标停在所在屏的中心，用钩子里的位置差算位移，并把系统光标换成透明的。
//! 不需要管理员权限；但以管理员身份运行的窗口收不到注入的键鼠（系统的 UIPI 限制）。

use super::{Hub, Platform, MAGIC};
use crate::geometry::Display;
use crate::keymap;
use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{BOOL, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateDCW, DeleteDC, EnumDisplayMonitors, GetDeviceCaps, GetMonitorInfoW, HDC, HMONITOR, HORZSIZE, MONITORINFO, MONITORINFOEXW, VERTSIZE};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC_EX,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_PAUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CopyIcon, PostThreadMessageW, UnhookWindowsHookEx, WM_APP, CreateCursor, DispatchMessageW, GetMessageW, GetPhysicalCursorPos, GetSystemMetrics, SetCursorPos, SetSystemCursor, SetWindowsHookExW, SystemParametersInfoW,
    TranslateMessage, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, MSG, MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SPI_SETCURSORS, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();
/// 交出控制时光标停的位置（x 在高 32 位，y 在低 32 位）
static PARK: AtomicI64 = AtomicI64::new(0);
static CURSOR_TX: OnceLock<Mutex<mpsc::Sender<bool>>> = OnceLock::new();
/// 钩子线程的 id：协同开关时发消息让它装上 / 摘掉钩子（钩子只能由装它的线程摘）
static HOOK_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 钩子最近收到事件的时刻（事件自带的系统毫秒计时，和 GetLastInputInfo 同一把尺）
static HOOK_SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 钩子该开着吗（协同关着时会主动摘掉，看门狗别去装回来）
static HOOKS_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
const WM_HOOKS_OFF: u32 = WM_APP + 1;
const WM_HOOKS_ON: u32 = WM_APP + 2;
const WM_HOOKS_REFRESH: u32 = WM_APP + 3;
const WM_ESC_HOTKEY: u32 = WM_APP + 4;
const HOTKEY_ID: i32 = 0x554C;

fn pack(x: i32, y: i32) -> i64 {
    ((x as i64) << 32) | (y as u32 as i64)
}
fn unpack(v: i64) -> (i32, i32) {
    ((v >> 32) as i32, v as i32)
}

/// 光标的实际像素位置（和钩子报的 pt、显示器列表同一套坐标）。
/// 不用 GetCursorPos：12-17 True_Dragon 实测，钩子回调里 GetCursorPos 可能给按缩放换算过的坐标
/// （ASUS 250%、笔记本 125% 时 x 只有实际的 0.8 倍左右），和 pt 一减算出的移动方向、来自哪块屏就错了
fn cursor_pos() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    unsafe { GetPhysicalCursorPos(&mut p) };
    (p.x, p.y)
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // 回调里出错不能往外抛（会直接让整个程序崩溃）：吞掉，事件照常交给系统
    match std::panic::catch_unwind(|| mouse_proc_inner(code, w, l)) {
        Ok(r) => r,
        Err(_) => CallNextHookEx(std::ptr::null_mut(), code, w, l),
    }
}

unsafe fn mouse_proc_inner(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        HOOK_SEEN.store((*(l as *const MSLLHOOKSTRUCT)).time, Ordering::Relaxed);
        if let Some(hub) = HUB.get() {
            let m = &*(l as *const MSLLHOOKSTRUCT);
            if m.dwExtraInfo != MAGIC {
                let msg = w as u32;
                let hi = (m.mouseData >> 16) as u16;
                // 别的程序用 SendInput 合成的（LLMHF_INJECTED / LLMHF_LOWER_IL_INJECTED），不是本机的人
                let foreign = m.flags & 0x3 != 0;
                let swallow = match msg {
                    WM_MOUSEMOVE => {
                        let (bx, by) = if hub.grabbed() { unpack(PARK.load(Ordering::Acquire)) } else { cursor_pos() };
                        hub.on_motion(m.pt.x, m.pt.y, (m.pt.x - bx) as f64, (m.pt.y - by) as f64)
                    }
                    WM_LBUTTONDOWN => hub.on_button_from(0, true, foreign),
                    WM_LBUTTONUP => hub.on_button(0, false),
                    WM_RBUTTONDOWN => hub.on_button_from(1, true, foreign),
                    WM_RBUTTONUP => hub.on_button(1, false),
                    WM_MBUTTONDOWN => hub.on_button_from(2, true, foreign),
                    WM_MBUTTONUP => hub.on_button(2, false),
                    WM_XBUTTONDOWN => hub.on_button_from(if hi == 1 { 3 } else { 4 }, true, foreign),
                    WM_XBUTTONUP => hub.on_button(if hi == 1 { 3 } else { 4 }, false),
                    WM_MOUSEWHEEL => hub.on_wheel(0, hi as i16 as i32),
                    WM_MOUSEHWHEEL => hub.on_wheel(hi as i16 as i32, 0),
                    _ => false,
                };
                if swallow {
                    return 1;
                }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, w, l)
}

unsafe extern "system" fn key_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // 回调里出错不能往外抛（会直接让整个程序崩溃）：吞掉，事件照常交给系统
    match std::panic::catch_unwind(|| key_proc_inner(code, w, l)) {
        Ok(r) => r,
        Err(_) => CallNextHookEx(std::ptr::null_mut(), code, w, l),
    }
}

unsafe fn key_proc_inner(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        HOOK_SEEN.store((*(l as *const KBDLLHOOKSTRUCT)).time, Ordering::Relaxed);
        if let Some(hub) = HUB.get() {
            let k = &*(l as *const KBDLLHOOKSTRUCT);
            if k.dwExtraInfo != MAGIC {
                let down = k.flags & LLKHF_UP == 0;
                // 显示器遮罩开着时的 Shift+Esc（只读原子变量）
                if crate::mask::win_key(k.vkCode, down, k.flags & (LLKHF_INJECTED | 0x02) != 0, k.time as u64) {
                    return 1;
                }
                if down {
                    super::note_raw(((k.vkCode as u64) << 24) | ((k.scanCode as u64 & 0xFFFF) << 8) | (k.flags as u64 & 0xFF));
                }
                let hid = match k.vkCode {
                    0x13 => Some(0x48),              // Pause
                    0x90 => keymap::hid_from_win(0x45), // Num Lock 报告为扩展键，其实是 0x45
                    0x2C => Some(0x46),              // Print Screen
                    // 右 Shift：低级钩子常把它报成扩展键（0xE036），按扩展键查会查不到，交出控制时右 Shift 就丢了
                    0xA1 if k.scanCode & 0xFF == 0x36 => Some(keymap::R_SHIFT),
                    0xE7 => None, // VK_PACKET：注入的 Unicode 字符，scanCode 里是字符不是扫描码
                    vk => {
                        let mut sc = k.scanCode as u16;
                        // 别的程序注入的键（自动化工具、远程桌面）扫描码常常不可靠：按虚拟键码重新查
                        if sc == 0 || k.flags & LLKHF_INJECTED != 0 {
                            sc = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) as u16;
                        } else if k.flags & LLKHF_EXTENDED != 0 {
                            sc |= 0xE000;
                        }
                        keymap::hid_from_win(sc)
                    }
                };
                let swallow = match hid {
                    Some(h) => hub.on_key(h, down),
                    None => hub.grabbed(),
                };
                if swallow {
                    return 1;
                }
            }
        }
    }
    let _ = w;
    CallNextHookEx(std::ptr::null_mut(), code, w, l)
}

/// 透明光标：把所有系统光标换掉；恢复时让系统重新加载用户的光标方案
fn cursor_thread() -> mpsc::Sender<bool> {
    let (tx, rx) = mpsc::channel::<bool>();
    let _ = std::thread::Builder::new().name("ulpc-cursor".into()).spawn(move || {
        while let Ok(mut hide) = rx.recv() {
            while let Ok(h) = rx.try_recv() {
                hide = h; // 只做最后一次
            }
            log::info!("系统光标{}", if hide { "换成透明（键鼠交出）" } else { "恢复" });
            unsafe {
                if hide {
                    let and = [0xFFu8; 128];
                    let xor = [0u8; 128];
                    let blank = CreateCursor(GetModuleHandleW(std::ptr::null()), 0, 0, 32, 32, and.as_ptr() as _, xor.as_ptr() as _);
                    for id in [32512u32, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651] {
                        SetSystemCursor(CopyIcon(blank), id);
                    }
                } else {
                    SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0);
                }
            }
        }
    });
    tx
}

/// 直接在当前线程恢复用户的光标方案（panic 钩子里用：光标线程可能已经不在了）
pub(super) fn emergency_restore() {
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0) };
}

fn set_hidden(h: bool) {
    if let Some(tx) = CURSOR_TX.get() {
        let _ = tx.lock().unwrap().send(h);
    }
}

pub struct Win;

impl Win {
    pub fn new() -> Win {
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let _ = CURSOR_TX.set(Mutex::new(cursor_thread()));
        // 上次异常退出时光标可能还是透明的
        set_hidden(false);
        Win
    }

    fn send(&self, inputs: &[INPUT]) {
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    }

    fn mouse(&self, dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
        INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as _, dwFlags: flags, time: 0, dwExtraInfo: MAGIC } } }
    }
}

impl Default for Win {
    fn default() -> Self {
        Self::new()
    }
}

/// 桌面坐标 → SendInput 的绝对坐标（整个虚拟桌面 0..65535）
fn virtual_abs(x: i32, y: i32) -> (i32, i32) {
    let (vx, vy) = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
    let (vw, vh) = unsafe { (GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2), GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2)) };
    (((x - vx) as f64 * 65535.0 / (vw - 1) as f64).round() as i32, ((y - vy) as f64 * 65535.0 / (vh - 1) as f64).round() as i32)
}

unsafe extern "system" fn enum_monitor(h: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> BOOL {
    let out = &mut *(data as *mut Vec<(HMONITOR, MONITORINFOEXW)>);
    let mut mi: MONITORINFOEXW = std::mem::zeroed();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) != 0 {
        out.push((h, mi));
    }
    1
}

impl Platform for Win {
    fn os(&self) -> &'static str {
        "windows"
    }

    fn displays(&self) -> Vec<Display> {
        let mut found: Vec<(HMONITOR, MONITORINFOEXW)> = Vec::new();
        unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(enum_monitor), &mut found as *mut _ as LPARAM) };
        // 主屏放第一个
        found.sort_by_key(|(_, mi)| mi.monitorInfo.dwFlags & 1 == 0);
        // 显示器自己的型号名（AW2726DL、ASUS PA279…），比「Display 2」好认，也用来认出接在两台电脑上的同一块屏
        let names = super::win_display::friendly_names();
        found
            .into_iter()
            .map(|(h, mi)| {
                let r = mi.monitorInfo.rcMonitor;
                let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
                let dev = String::from_utf16_lossy(&mi.szDevice[..len]);
                let id = dev.trim_start_matches(r"\\.\").to_string();
                let (mut dx, mut dy) = (96u32, 96u32);
                unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
                let (w, hgt) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                // 实际物理尺寸（显示器 EDID 报的毫米数）；拿不到就按缩放估计。排列默认按它显示真实大小
                let real = unsafe {
                    let dc = CreateDCW(std::ptr::null(), mi.szDevice.as_ptr(), std::ptr::null(), std::ptr::null());
                    if dc.is_null() {
                        None
                    } else {
                        let r = (GetDeviceCaps(dc, HORZSIZE as i32), GetDeviceCaps(dc, VERTSIZE as i32));
                        DeleteDC(dc);
                        (r.0 > 50 && r.1 > 30).then_some([r.0 as u32, r.1 as u32])
                    }
                };
                let mm = |px: u32| (px as f64 / dx.max(1) as f64 * 25.4).round() as u32;
                Display {
                    name: names.iter().find(|(g, _)| *g == id).map(|(_, n)| n.clone()).unwrap_or_else(|| id.replace("DISPLAY", "Display ")),
                    id,
                    width: w,
                    height: hgt,
                    x: r.left,
                    y: r.top,
                    physical_mm: real.unwrap_or([mm(w), mm(hgt)]),
                    scale: dx as f64 / 96.0,
                }
            })
            .collect()
    }

    fn trusted(&self, _prompt: bool) -> bool {
        true
    }

    fn start(&self, hub: Arc<Hub>) -> Result<(), String> {
        if HUB.set(hub).is_err() {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("ulpc-hooks".into())
            .spawn(move || unsafe {
                // 钩子回调必须很快返回，否则系统会悄悄摘掉钩子
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                let hmod = GetModuleHandleW(std::ptr::null());
                let mut m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0);
                let mut k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hmod, 0);
                if m.is_null() || k.is_null() {
                    let _ = tx.send(Err("键鼠钩子安装失败".to_string()));
                    return;
                }
                HOOK_TID.store(GetCurrentThreadId(), Ordering::Release);
                let _ = tx.send(Ok(()));
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    match msg.message {
                        WM_HOOKS_OFF => {
                            if !m.is_null() {
                                UnhookWindowsHookEx(m);
                                m = std::ptr::null_mut();
                            }
                            if !k.is_null() {
                                UnhookWindowsHookEx(k);
                                k = std::ptr::null_mut();
                            }
                        }
                        WM_ESC_HOTKEY => {
                            use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
                            UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
                            if msg.wParam != 0 {
                                RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 0x1B);
                            }
                        }
                        windows_sys::Win32::UI::WindowsAndMessaging::WM_HOTKEY if msg.wParam as i32 == HOTKEY_ID => {
                            if let Some(hub) = HUB.get() {
                                hub.hotkey_escape();
                            }
                        }
                        WM_HOOKS_REFRESH if !k.is_null() => {
                            UnhookWindowsHookEx(m);
                            UnhookWindowsHookEx(k);
                            m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0);
                            k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hmod, 0);
                        }
                        WM_HOOKS_ON => {
                            if m.is_null() {
                                m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hmod, 0);
                            }
                            if k.is_null() {
                                k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hmod, 0);
                            }
                        }
                        _ => {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())??;
        // 看门狗：开机时、系统很忙时回调一慢，Windows 会悄悄把低级钩子摘掉（不报错、也不再调我们），
        // 之后热键、急停、锁光标的解锁键都收不到。系统记下的最近一次输入比钩子收到的新了 1.5 秒以上，就重新装钩子
        std::thread::Builder::new()
            .name("ulpc-hook-watch".into())
            .spawn(|| {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
                let mut last_seen_input = 0u32;
                let mut told = None;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
                    if unsafe { GetLastInputInfo(&mut li) } == 0 || li.dwTime == last_seen_input {
                        continue;
                    }
                    last_seen_input = li.dwTime;
                    let seen = HOOK_SEEN.load(Ordering::Relaxed);
                    if HOOKS_WANTED.load(Ordering::Relaxed) && li.dwTime.wrapping_sub(seen) > 1500 && li.dwTime.wrapping_sub(seen) < 0x8000_0000 {
                        let tid = HOOK_TID.load(Ordering::Acquire);
                        if tid != 0 {
                            let n = super::HOOK_REVIVES.fetch_add(1, Ordering::Relaxed) + 1;
                            let (exe, admin) = foreground();
                            // 管理员权限的窗口在最前面时，系统不把键鼠给普通权限的钩子，重装也没用：一直换着窗口报就看得出来
                            let now = (exe, admin);
                            if told.as_ref().is_none_or(|(w, t): &((String, Option<bool>), std::time::Instant)| *w != now || t.elapsed().as_secs() >= 60) {
                                let c = cursor_pos();
                                log::warn!("键鼠钩子没收到系统收到的输入（差 {} ms），重新装上（第 {n} 次）；最前面是 {}（管理员权限 {:?}），光标在 {c:?}", li.dwTime.wrapping_sub(seen), now.0, now.1);
                                told = Some((now, std::time::Instant::now()));
                            }
                            HOOK_SEEN.store(li.dwTime, Ordering::Relaxed);
                            unsafe { PostThreadMessageW(tid, WM_HOOKS_REFRESH, 0, 0) };
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn set_active(&self, on: bool) {
        HOOKS_WANTED.store(on, Ordering::Relaxed);
        let tid = HOOK_TID.load(Ordering::Acquire);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, if on { WM_HOOKS_ON } else { WM_HOOKS_OFF }, 0, 0) };
        }
    }

    fn ascii_input(&self, on: bool) {
        // 不在引擎线程里等别的程序回消息（它卡住时最多等 150 ms × 几次）
        std::thread::spawn(move || ime::ascii(on));
    }

    fn set_esc_hotkey(&self, on: bool) {
        let tid = HOOK_TID.load(Ordering::Acquire);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, WM_ESC_HOTKEY, on as usize, 0) };
        }
    }

    fn refresh_hooks(&self) {
        let tid = HOOK_TID.load(Ordering::Acquire);
        if tid != 0 {
            unsafe { PostThreadMessageW(tid, WM_HOOKS_REFRESH, 0, 0) };
        }
    }

    fn grab(&self, x: i32, y: i32) {
        // 停在所在屏的中心：离边远，位移不会被屏边截断
        let ds = self.displays();
        let (cx, cy) = ds
            .iter()
            .find(|d| d.contains(x, y))
            .or(ds.first())
            .map(|d| (d.x + d.width as i32 / 2, d.y + d.height as i32 / 2))
            .unwrap_or((x, y));
        PARK.store(pack(cx, cy), Ordering::Release);
        unsafe { SetCursorPos(cx, cy) };
        set_hidden(true);
    }

    fn warp(&self, x: i32, y: i32) {
        unsafe { SetCursorPos(x, y) };
    }

    fn fullscreen_at(&self, x: i32, y: i32) -> bool {
        // 只拦游戏：全屏的浏览器、视频、PPT 放映照常能从屏边切走
        fullscreen_at(x, y) && foreground_is_game()
    }

    fn button_down(&self, b: u8) -> Option<bool> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        use windows_sys::Win32::UI::WindowsAndMessaging::SM_SWAPBUTTON;
        // GetAsyncKeyState 按物理键报：左右键对调过（左手习惯）时逻辑左键 = 物理右键
        let swap = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let vk = match (b, swap) {
            (0, false) | (1, true) => 0x01,
            (1, false) | (0, true) => 0x02,
            (2, _) => 0x04,
            (3, _) => 0x05,
            (4, _) => 0x06,
            _ => return None,
        };
        Some(unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 != 0)
    }

    fn edge_blocked(&self) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClipCursor, GetCursorInfo, CURSORINFO, CURSOR_SHOWING};
        unsafe {
            // 光标藏起来了（游戏里）
            let mut ci: CURSORINFO = std::mem::zeroed();
            ci.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
            if !crate::mask::cursor_hidden() && GetCursorInfo(&mut ci) != 0 && ci.flags & CURSOR_SHOWING == 0 {
                return true;
            }
            // 光标被锁在一块区域里（游戏、远程桌面全屏）：比整个虚拟桌面小就算
            let mut r: RECT = std::mem::zeroed();
            if GetClipCursor(&mut r) != 0 {
                let (vx, vy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
                let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
                if r.left > vx || r.top > vy || r.right < vx + vw || r.bottom < vy + vh {
                    return true;
                }
            }
        }
        false
    }

    fn can_detach(&self) -> bool {
        true
    }

    fn detach_displays(&self, ids: &[String]) -> Result<(), String> {
        super::win_display::detach(ids)
    }

    fn restore_displays(&self) -> Result<(), String> {
        super::win_display::restore()
    }

    fn ddc_input(&self, id: &str) -> Option<u16> {
        super::win_display::get_input(id)
    }

    fn backlight(&self, id: &str) -> Option<u16> {
        super::win_backlight::get(id)
    }

    fn set_backlight(&self, id: &str, level: u16) -> bool {
        super::win_backlight::set(id, level)
    }

    fn ddc_power(&self, id: &str) -> Option<u16> {
        super::win_display::get_vcp(id, 0xD6)
    }

    fn relink_display(&self, id: &str) -> bool {
        super::win_display::relink(id)
    }

    fn can_relink(&self) -> bool {
        true
    }

    fn ddc_set_input(&self, id: &str, code: u16) -> bool {
        super::win_display::set_input(id, code)
    }

    fn ddc_capabilities(&self, id: &str) -> Option<String> {
        super::win_display::capabilities(id)
    }

    fn can_read_input(&self) -> bool {
        true
    }

    fn monitor_link(&self, id: &str) -> Option<crate::monitor::Link> {
        super::win_display::link(id)
    }

    fn watch_sleep(&self, changed: Arc<dyn Fn(bool) + Send + Sync>) {
        super::win_display::watch_sleep(changed)
    }

    fn watch_displays(&self, changed: Arc<dyn Fn() + Send + Sync>) -> bool {
        super::win_display::watch(changed)
    }

    fn idle_monitors(&self) -> Vec<super::IdleMonitor> {
        super::win_display::idle()
    }

    fn enable_idle_monitors(&self) -> Result<(), String> {
        // 扩展 = 所有接着的显示器都用上（像 Win+P 选「扩展」），回到系统记住的扩展排列
        super::win_display::restore()
    }

    fn drag_probe(&self) -> super::DragProbe {
        let (x, y) = cursor_pos();
        // 挪一下光标（再挪回来），系统的拖放才会发现光标下换成了挡板
        let nudge = || {
            self.inject_move(x + 2, y, 2, 0, 1);
            std::thread::sleep(std::time::Duration::from_millis(20));
            self.inject_move(x, y, -2, 0, 1);
        };
        let release = || self.inject_button(0, false, x, y);
        match super::drag_win::probe(x, y, &nudge, &release) {
            Some(p) => super::DragProbe::Drag(p),
            None => super::DragProbe::None,
        }
    }

    fn drag_source(&self, paths: Vec<std::path::PathBuf>, x: i32, y: i32, native: bool, done: Box<dyn FnOnce(bool) + Send>) -> bool {
        super::drag_win::source(paths, x, y, native, done)
    }

    fn drag_press(&self, x: i32, y: i32) {
        // 移动和按下放在同一个事件里：中间插不进真鼠标的移动，一定按在小窗口上
        let (ax, ay) = virtual_abs(x, y);
        self.send(&[self.mouse(ax, ay, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_LEFTDOWN)]);
    }

    fn drag_cancel(&self) {
        let (x, y) = cursor_pos();
        if super::drag_win::stop_waiting() {
            // 还没开始：小窗口收掉就行
            self.inject_button(0, false, x, y);
            return;
        }
        // 已经开始：在挡板上放开，不会落进别的程序；挡板没接到就按 Esc 取消，再放开
        if matches!(self.drag_probe(), super::DragProbe::None) {
            let none = HashSet::new();
            self.inject_key(keymap::ESC, true, &none);
            self.inject_key(keymap::ESC, false, &none);
            std::thread::sleep(std::time::Duration::from_millis(30));
            self.inject_button(0, false, x, y);
        }
    }

    fn ungrab(&self, warp: Option<(i32, i32)>) {
        if let Some((x, y)) = warp {
            unsafe { SetCursorPos(x, y) };
        }
        set_hidden(false);
    }

    fn cursor(&self) -> (i32, i32) {
        cursor_pos()
    }

    fn inject_move(&self, x: i32, y: i32, dx: i32, dy: i32, _buttons: u8) {
        // 游戏把光标藏起来或锁在窗口里（转视角、FPS）：发相对位移，游戏的原始输入才收得到移动；
        // 绝对坐标在这种游戏里转不动视角，还会和游戏抢光标位置。办公时照旧用绝对坐标，位置最准
        if (dx != 0 || dy != 0) && self.edge_blocked() {
            self.send(&[self.mouse(dx, dy, 0, MOUSEEVENTF_MOVE)]);
            return;
        }
        let (nx, ny) = virtual_abs(x, y);
        self.send(&[self.mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
    }

    fn inject_button(&self, b: u8, down: bool, _x: i32, _y: i32) {
        let (flags, data) = match (b, down) {
            (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, false) => (MOUSEEVENTF_LEFTUP, 0),
            (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (3, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 1),
            (4, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 2),
            _ => return,
        };
        self.send(&[self.mouse(0, 0, data, flags)]);
    }

    fn inject_wheel(&self, dx: i32, dy: i32) {
        let mut v = Vec::new();
        if dy != 0 {
            v.push(self.mouse(0, 0, dy, MOUSEEVENTF_WHEEL));
        }
        if dx != 0 {
            v.push(self.mouse(0, 0, dx, MOUSEEVENTF_HWHEEL));
        }
        self.send(&v);
    }

    fn inject_key(&self, hid: u16, down: bool, _held: &HashSet<u16>) {
        let Some(sc) = keymap::win_from_hid(hid) else { return };
        let up = if down { 0 } else { KEYEVENTF_KEYUP };
        let ki = if sc == 0xE11D {
            KEYBDINPUT { wVk: VK_PAUSE, wScan: 0, dwFlags: up, time: 0, dwExtraInfo: MAGIC }
        } else {
            let ext = if sc & 0xFF00 == 0xE000 { KEYEVENTF_EXTENDEDKEY } else { 0 };
            KEYBDINPUT { wVk: 0, wScan: sc & 0xFF, dwFlags: KEYEVENTF_SCANCODE | ext | up, time: 0, dwExtraInfo: MAGIC }
        };
        self.send(&[INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }]);
    }
}

/// 前台窗口没有标题栏、并且盖满光标所在的那块屏 = 全屏（游戏、全屏视频、演示）。
/// 桌面本身也盖满整块屏，要排除；最大化的窗口有标题栏，不算
fn fullscreen_at(x: i32, y: i32) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONULL};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect, GWL_STYLE, WS_CAPTION};
    unsafe {
        let w = GetForegroundWindow();
        if w.is_null() || w == GetShellWindow() {
            return false;
        }
        let mut cls = [0u16; 32];
        let n = GetClassNameW(w, cls.as_mut_ptr(), cls.len() as i32).max(0) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if cls == "WorkerW" || cls == "Progman" {
            return false;
        }
        if GetWindowLongW(w, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION {
            return false;
        }
        let mon = MonitorFromWindow(w, MONITOR_DEFAULTTONULL);
        if mon.is_null() || mon != MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let mut r: RECT = std::mem::zeroed();
        if GetMonitorInfoW(mon, &mut mi) == 0 || GetWindowRect(w, &mut r) == 0 {
            return false;
        }
        let m = mi.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

/// 前台是不是游戏：独占全屏的 Direct3D 程序，或者 Windows 游戏栏认出来的游戏
/// （HKCU\\System\\GameConfigStore\\Children 里登记的程序，英雄联盟这类常见游戏都在）。
/// 办公软件、浏览器、播放器不在那张表里，不会被当成游戏
/// 最前面的窗口是哪个程序（只取文件名）、是不是管理员权限（查不到 = None）
fn foreground() -> (String, Option<bool>) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return (format!("pid {pid}"), None);
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let name = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0 {
            String::from_utf16_lossy(&buf[..len as usize]).rsplit('\\').next().unwrap_or("").to_string()
        } else {
            format!("pid {pid}")
        };
        let mut tok = std::ptr::null_mut();
        let mut admin = None;
        if OpenProcessToken(h, TOKEN_QUERY, &mut tok) != 0 {
            let mut e: TOKEN_ELEVATION = std::mem::zeroed();
            let mut n = 0u32;
            if GetTokenInformation(tok, TokenElevation, &mut e as *mut _ as *mut _, std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n) != 0 {
                admin = Some(e.TokenIsElevated != 0);
            }
            CloseHandle(tok);
        }
        CloseHandle(h);
        (name, admin)
    }
}

fn foreground_is_game() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let mut st = 0;
        if SHQueryUserNotificationState(&mut st) == 0 && st == QUNS_RUNNING_D3D_FULL_SCREEN {
            return true;
        }
        let w = GetForegroundWindow();
        if w.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(h);
        if !ok {
            return false;
        }
        let exe = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        known_games().iter().any(|g| *g == exe)
    }
}

/// 游戏栏登记的游戏（小写的完整路径）。读注册表要几毫秒，一分钟刷新一次
fn known_games() -> std::sync::Arc<Vec<String>> {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, Arc<Vec<String>>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    if let Some((t, v)) = c.as_ref() {
        if t.elapsed() < Duration::from_secs(60) {
            return v.clone();
        }
    }
    let v = Arc::new(read_game_store());
    *c = Some((Instant::now(), v.clone()));
    v
}

fn read_game_store() -> Vec<String> {
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut out = Vec::new();
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide("System\\GameConfigStore\\Children").as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return out;
        }
        let value = wide("MatchedExeFullPath");
        for i in 0..4096u32 {
            let mut name = [0u16; 256];
            let mut n = name.len() as u32;
            if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut n, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                break;
            }
            let mut buf = [0u16; 1024];
            let mut bytes = (buf.len() * 2) as u32;
            if RegGetValueW(key, name.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as *mut _, &mut bytes) == 0 {
                let len = (bytes as usize / 2).saturating_sub(1);
                let path = String::from_utf16_lossy(&buf[..len]).to_lowercase();
                if !path.is_empty() {
                    out.push(path);
                }
            }
        }
        RegCloseKey(key);
    }
    out
}

/// AI 逐键打字时把前台窗口的输入法临时切到英文，打完恢复。
/// 实测（LexZeon，微软拼音）：WM_IME_CONTROL 设转换模式有时不生效（4 次里 2 次读回仍是中文），
/// 单按一下 Shift 每次都能切换（和人自己切中英文一样）。所以先设、读回确认，不行就按 Shift，再读回确认
mod ime {
    use super::MAGIC;
    use std::sync::Mutex;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SendMessageTimeoutW, SMTO_ABORTIFHUNG, SMTO_BLOCK};

    const WM_IME_CONTROL: u32 = 0x0283;
    const IMC_GETCONVERSIONMODE: usize = 0x0001;
    const IMC_SETCONVERSIONMODE: usize = 0x0002;
    const IMC_GETOPENSTATUS: usize = 0x0005;
    const IMC_SETOPENSTATUS: usize = 0x0006;
    const IME_CMODE_NATIVE: isize = 0x0001;

    #[derive(Clone, Copy, PartialEq)]
    enum How {
        Mode,
        Open,
        Shift,
    }

    /// 切之前的样子：输入法窗口（存成整数）、转换模式、开关、用哪种办法切的
    static SAVED: Mutex<Option<(usize, isize, isize, How)>> = Mutex::new(None);

    fn ctl(w: HWND, cmd: usize, val: isize) -> Option<isize> {
        let mut out: usize = 0;
        let ok = unsafe { SendMessageTimeoutW(w, WM_IME_CONTROL, cmd, val, SMTO_ABORTIFHUNG | SMTO_BLOCK, 150, &mut out) };
        (ok != 0).then_some(out as isize)
    }

    /// 现在打字母会不会进输入法（开着且是中文模式）
    fn native(w: HWND) -> Option<bool> {
        let open = ctl(w, IMC_GETOPENSTATUS, 0)?;
        let mode = ctl(w, IMC_GETCONVERSIONMODE, 0)?;
        Some(open != 0 && mode & IME_CMODE_NATIVE != 0)
    }

    fn settle() {
        std::thread::sleep(Duration::from_millis(40));
    }

    /// 单按一下左 Shift（中文输入法里就是切中英文）
    fn tap_shift() {
        let key = |up: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: 0x2A, dwFlags: KEYEVENTF_SCANCODE | up, time: 0, dwExtraInfo: MAGIC } },
        };
        unsafe {
            SendInput(1, &key(0), std::mem::size_of::<INPUT>() as i32);
            std::thread::sleep(Duration::from_millis(30));
            SendInput(1, &key(KEYEVENTF_KEYUP), std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn ascii(on: bool) {
        let mut saved = SAVED.lock().unwrap();
        if on {
            if saved.is_some() {
                return;
            }
            let ime = unsafe { ImmGetDefaultIMEWnd(GetForegroundWindow()) };
            if ime.is_null() || native(ime) != Some(true) {
                return; // 没有输入法，或本来就是英文
            }
            let (mode, open) = (ctl(ime, IMC_GETCONVERSIONMODE, 0).unwrap_or(0), ctl(ime, IMC_GETOPENSTATUS, 0).unwrap_or(0));
            let mut how = None;
            for _ in 0..2 {
                ctl(ime, IMC_SETCONVERSIONMODE, mode & !IME_CMODE_NATIVE);
                settle();
                if native(ime) == Some(false) {
                    how = Some(How::Mode);
                    break;
                }
            }
            if how.is_none() {
                tap_shift();
                settle();
                if native(ime) == Some(false) {
                    how = Some(How::Shift);
                }
            }
            if how.is_none() {
                // 日文等：只能整个关掉
                ctl(ime, IMC_SETOPENSTATUS, 0);
                settle();
                if native(ime) == Some(false) {
                    how = Some(How::Open);
                }
            }
            match how {
                Some(h) => {
                    log::debug!("输入法临时切到英文（原转换模式 {mode:#x}）");
                    *saved = Some((ime as usize, mode, open, h));
                }
                None => log::warn!("输入法切不到英文，字母可能会被当成拼音"),
            }
        } else if let Some((ime, mode, open, how)) = saved.take() {
            let ime = ime as HWND;
            if native(ime) == Some(true) {
                return; // 已经是中文了（人自己切回去了）
            }
            match how {
                How::Shift => tap_shift(),
                How::Open => {
                    ctl(ime, IMC_SETOPENSTATUS, open);
                }
                How::Mode => {
                    ctl(ime, IMC_SETCONVERSIONMODE, mode);
                }
            }
            settle();
            if native(ime) == Some(false) && how != How::Shift {
                tap_shift();
            }
        }
    }
}
