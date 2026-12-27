//! Windows 的遮罩窗口、键盘钩子。见 mask.rs。

use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, Once};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmFlush, DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, GetStockObject, BLACK_BRUSH, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::Magnification::{MagInitialize, MagShowSystemCursor};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(super) static CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);
static TID: AtomicU32 = AtomicU32::new(0);
static WANT: Mutex<Option<(Want, Fail)>> = Mutex::new(None);
const WM_WANT: u32 = WM_APP + 1;
const WM_LIFT: u32 = WM_APP + 2;
const WM_OFF: u32 = WM_APP + 3;
/// 从这一版起窗口可以对截图隐身（旧系统上标了会变成一块黑）
const EXCLUDE: u32 = 0x11;

pub(super) fn set(want: Want, fail: Fail) {
    static START: Once = Once::new();
    let idle = want == Want::default();
    if idle && !START.is_completed() {
        return; // 从没用过遮罩：不起线程
    }
    *WANT.lock().unwrap() = Some((want, fail));
    START.call_once(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("ulpc-mask".into()).spawn(move || unsafe {
            // 先建消息队列，别人才能发消息进来
            let mut m: MSG = std::mem::zeroed();
            PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            TID.store(GetCurrentThreadId(), Relaxed);
            let _ = tx.send(());
            run();
        });
        let _ = rx.recv();
    });
    unsafe { PostThreadMessageW(TID.load(Relaxed), WM_WANT, 0, 0) };
}

/// 按了 Shift+Esc：叫遮罩线程马上收窗口
pub(super) fn wake() {
    let tid = TID.load(Relaxed);
    if tid != 0 {
        unsafe { PostThreadMessageW(tid, WM_OFF, 0, 0) };
    }
}

unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_CLOSE => 0, // Alt+F4 之类关不掉
        _ => DefWindowProcW(h, m, w, l),
    }
}

unsafe extern "system" fn key_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(l as *const KBDLLHOOKSTRUCT);
        if win_key(k.vkCode, k.flags & LLKHF_UP == 0, k.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0 || k.dwExtraInfo == crate::input::MAGIC, k.time as u64) {
            return 1;
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, w, l)
}

/// 有窗口出现或换到前台：马上看要不要把遮罩重新提到最上面，不等定时
unsafe extern "system" fn on_window(_h: HWINEVENTHOOK, _e: u32, w: HWND, obj: i32, _child: i32, _t: u32, _ms: u32) {
    if obj == OBJID_WINDOW && !w.is_null() {
        PostThreadMessageW(GetCurrentThreadId(), WM_LIFT, 0, 0);
    }
}

unsafe extern "system" fn enum_monitor(h: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> i32 {
    let out = &mut *(data as *mut Vec<(String, RECT)>);
    let mut mi: MONITORINFOEXW = std::mem::zeroed();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) != 0 {
        let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        out.push((String::from_utf16_lossy(&mi.szDevice[..len]).trim_start_matches(r"\\.\").to_string(), mi.monitorInfo.rcMonitor));
    }
    1
}

fn monitors() -> Vec<(String, RECT)> {
    let mut v: Vec<(String, RECT)> = Vec::new();
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(enum_monitor), &mut v as *mut _ as LPARAM) };
    v
}

fn same(a: &RECT, b: &RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

/// 遮罩上面有没有别的看得见的窗口盖着这块屏
unsafe fn covered(h: HWND, r: &RECT, ours: &HashMap<String, (HWND, RECT)>) -> bool {
    let mut w = h;
    for _ in 0..500 {
        w = GetWindow(w, GW_HWNDPREV);
        if w.is_null() {
            return false;
        }
        if IsWindowVisible(w) == 0 || ours.values().any(|(o, _)| *o == w) {
            continue;
        }
        let mut wr: RECT = std::mem::zeroed();
        if GetWindowRect(w, &mut wr) == 0 || wr.left >= r.right || wr.right <= r.left || wr.top >= r.bottom || wr.bottom <= r.top || wr.left >= wr.right || wr.top >= wr.bottom {
            continue;
        }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(w, DWMWA_CLOAKED as u32, &mut cloaked as *mut u32 as _, 4);
        if cloaked == 0 {
            return true;
        }
    }
    false
}

unsafe fn open(r: &RECT) -> Result<HWND, &'static str> {
    static CLASS: Once = Once::new();
    let name: Vec<u16> = "UltraLinkingMask\0".encode_utf16().collect();
    let inst = GetModuleHandleW(std::ptr::null());
    CLASS.call_once(|| {
        let mut c: WNDCLASSW = std::mem::zeroed();
        c.lpfnWndProc = Some(wnd_proc);
        c.hInstance = inst;
        c.hbrBackground = GetStockObject(BLACK_BRUSH);
        c.lpszClassName = name.as_ptr();
        RegisterClassW(&c);
    });
    let ex = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    let h = CreateWindowExW(ex, name.as_ptr(), name.as_ptr(), WS_POPUP, r.left, r.top, r.right - r.left, r.bottom - r.top, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
    if h.is_null() {
        return Err("system");
    }
    SetLayeredWindowAttributes(h, 0, 255, LWA_ALPHA);
    // 先标成不进截图，再显示：一帧都不能被截到
    let mut got = 0u32;
    if SetWindowDisplayAffinity(h, EXCLUDE) == 0 || GetWindowDisplayAffinity(h, &mut got) == 0 || got != EXCLUDE {
        DestroyWindow(h);
        return Err("oldSystem");
    }
    ShowWindow(h, SW_SHOWNOACTIVATE);
    Ok(h)
}

struct State {
    want: Want,
    fail: Fail,
    open: HashMap<String, (HWND, RECT)>,
    hook: HHOOK,
    events: [HWINEVENTHOOK; 2],
    mag: Option<bool>,
}

impl State {
    /// 屏变了（插拔、改分辨率、切走又切回）窗口跟着变；多的关掉，少的补上
    unsafe fn sync(&mut self) {
        let mons = monitors();
        self.open.retain(|id, (h, _)| {
            let keep = self.want.ids.contains(id) && mons.iter().any(|(m, _)| m == id) && IsWindow(*h) != 0;
            if !keep {
                DestroyWindow(*h);
            }
            keep
        });
        for (id, r) in mons.iter().filter(|(id, _)| self.want.ids.contains(id)) {
            match self.open.get_mut(id) {
                Some((h, old)) => {
                    if !same(old, r) {
                        SetWindowPos(*h, HWND_TOPMOST, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
                        *old = *r;
                    }
                }
                None => match open(r) {
                    Ok(h) => {
                        self.open.insert(id.clone(), (h, *r));
                    }
                    Err(why) => {
                        log::warn!("遮罩：{id} 遮不了（{why}）");
                        self.want.ids.clear();
                        (self.fail)(why);
                        for (_, (h, _)) in self.open.drain() {
                            DestroyWindow(h);
                        }
                        break;
                    }
                },
            }
        }
        self.lift();
    }

    unsafe fn lift(&self) {
        for (h, r) in self.open.values() {
            if covered(*h, r, &self.open) {
                SetWindowPos(*h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    unsafe fn mag(&mut self) -> bool {
        *self.mag.get_or_insert_with(|| MagInitialize() != 0)
    }

    /// 光标是显卡单独画的，盖不住：停在遮住的屏上时藏起来
    unsafe fn cursor(&mut self) {
        let mut p = POINT { x: 0, y: 0 };
        GetPhysicalCursorPos(&mut p);
        let hide = self.open.values().any(|(_, r)| p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom);
        if hide != CURSOR_HIDDEN.load(Relaxed) && self.mag() {
            CURSOR_HIDDEN.store(hide, Relaxed);
            MagShowSystemCursor(!hide as i32);
        }
    }

    unsafe fn hooks(&mut self) {
        // Shift+Esc 的 Esc 还没松开时先别摘：松开也要吞掉
        let keys = self.want.watch || EATING.load(Relaxed);
        if keys && self.hook.is_null() {
            self.hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), GetModuleHandleW(std::ptr::null()), 0);
            if self.hook.is_null() {
                log::warn!("遮罩：键盘钩子装不上");
                if !self.want.ids.is_empty() {
                    self.want.ids.clear();
                    (self.fail)("system");
                }
            }
        } else if !keys && !self.hook.is_null() {
            UnhookWindowsHookEx(self.hook);
            self.hook = std::ptr::null_mut();
        }
        let ev = !self.want.ids.is_empty();
        if ev && self.events[0].is_null() {
            for (i, e) in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_SHOW].into_iter().enumerate() {
                self.events[i] = SetWinEventHook(e, e, std::ptr::null_mut(), Some(on_window), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
            }
        } else if !ev {
            for h in self.events.iter_mut().filter(|h| !h.is_null()) {
                UnhookWinEvent(*h);
                *h = std::ptr::null_mut();
            }
        }
    }
}

unsafe fn run() {
    let mut st = State { want: Want::default(), fail: std::sync::Arc::new(|_| ()), open: HashMap::new(), hook: std::ptr::null_mut(), events: [std::ptr::null_mut(); 2], mag: None };
    let mut timer = 0usize;
    let mut n = 0u32;
    let mut m: MSG = std::mem::zeroed();
    while GetMessageW(&mut m, std::ptr::null_mut(), 0, 0) > 0 {
        match m.message {
            WM_WANT => {
                if let Some((w, f)) = WANT.lock().unwrap().take() {
                    (st.want, st.fail) = (w, f);
                }
                // 钩子要排在最前面（协同的钩子可能后装）：新要求来时重装一次
                if !st.hook.is_null() && !EATING.load(Relaxed) {
                    UnhookWindowsHookEx(st.hook);
                    st.hook = std::ptr::null_mut();
                }
                st.hooks();
                st.sync();
                st.cursor();
            }
            WM_LIFT => st.lift(),
            WM_OFF => {
                if let Some(t) = take_lift() {
                    let any = !st.open.is_empty();
                    st.want.ids.clear();
                    st.sync();
                    st.cursor();
                    if any {
                        DwmFlush(); // 等到屏幕上真的画出来，记的才是人看到的
                        log::info!("遮罩：按了 Shift+Esc，{} ms 后本机露出", now_ms() - t);
                    }
                }
            }
            WM_TIMER if m.hwnd.is_null() => {
                n = n.wrapping_add(1);
                st.cursor();
                if n % 5 == 0 {
                    let m = MISSED.swap(0, Relaxed);
                    if m != 0 {
                        log::info!("遮罩：按了 Esc 但不是只按着 Shift，没关（修饰键 {:#04x}：左右 Shift 1/2，Ctrl 4/8，Alt 10/20，Win 40/80）", m - 1);
                    }
                    st.hooks();
                    st.sync();
                }
            }
            _ => {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        // 没事做时连定时器也不留
        let busy = !st.want.ids.is_empty() || !st.open.is_empty() || !st.hook.is_null() || CURSOR_HIDDEN.load(Relaxed);
        if busy && timer == 0 {
            timer = SetTimer(std::ptr::null_mut(), 0, 50, None);
        } else if !busy && timer != 0 {
            KillTimer(std::ptr::null_mut(), timer);
            timer = 0;
        }
    }
}
