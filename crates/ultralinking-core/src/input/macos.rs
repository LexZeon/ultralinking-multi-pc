//! macOS：用 CGEventTap 采集（需要「辅助功能」权限），用 CGEventPost 注入。
//! 交出控制时用 CGAssociateMouseAndMouseCursorPosition(false) 冻结光标、只收位移，并隐藏光标。

#![allow(non_upper_case_globals, non_snake_case, clippy::upper_case_acronyms)]

use super::{Hub, Platform, MAGIC};
use crate::geometry::Display;
use crate::keymap;
use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

type CGEventRef = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type CGEventSourceRef = *mut c_void;
type CGEventTapProxy = *mut c_void;
type CGDirectDisplayID = u32;
type TapCallback = extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
#[link(name = "ApplicationServices", kind = "framework")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, callback: TapCallback, user: *mut c_void) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: CFMachPortRef, order: isize) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRun();
    static kCFRunLoopCommonModes: CFStringRef;
    fn CFRelease(p: *const c_void);
    fn CFBundleGetMainBundle() -> *const c_void;
    fn CFBundleGetIdentifier(b: *const c_void) -> CFStringRef;

    fn CGEventGetLocation(e: CGEventRef) -> CGPoint;
    fn CGEventGetIntegerValueField(e: CGEventRef, field: u32) -> i64;
    fn CGEventGetDoubleValueField(e: CGEventRef, field: u32) -> f64;
    fn CGEventSetIntegerValueField(e: CGEventRef, field: u32, v: i64);
    fn CGEventGetFlags(e: CGEventRef) -> u64;
    fn CGEventSetFlags(e: CGEventRef, flags: u64);
    fn CGEventSetType(e: CGEventRef, t: u32);
    fn CGEventCreate(src: CGEventSourceRef) -> CGEventRef;
    fn CGEventCreateMouseEvent(src: CGEventSourceRef, t: u32, p: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(src: CGEventSourceRef, vk: u16, down: bool) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(src: CGEventSourceRef, units: u32, count: u32, w1: i32, ...) -> CGEventRef;
    fn CGEventPost(tap: u32, e: CGEventRef);
    fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    fn CGEventSourceSetLocalEventsSuppressionInterval(src: CGEventSourceRef, secs: f64);

    fn CGWarpMouseCursorPosition(p: CGPoint) -> i32;
    fn CGCursorIsVisible() -> u8;
    fn CGEventSourceButtonState(state: i32, button: u32) -> u8;
    fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
    fn CGDisplayHideCursor(d: CGDirectDisplayID) -> i32;
    fn CGDisplayShowCursor(d: CGDirectDisplayID) -> i32;
    fn CGGetActiveDisplayList(max: u32, ids: *mut CGDirectDisplayID, count: *mut u32) -> i32;
    fn CGDisplayBounds(d: CGDirectDisplayID) -> CGRect;
    fn CGDisplayScreenSize(d: CGDirectDisplayID) -> CGSize;
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayIsBuiltin(d: CGDirectDisplayID) -> u32;

    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(opts: *const c_void) -> u8;
    static kAXTrustedCheckOptionPrompt: CFStringRef;

    // 私有接口：允许后台应用隐藏光标（Barrier、Deskflow 等同类工具都这么做）
    fn CGWindowListCopyWindowInfo(opts: u32, rel: u32) -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut CGRect) -> bool;
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, i: isize) -> *const c_void;
    fn CFDictionaryGetValue(d: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(n: *const c_void, ty: isize, out: *mut c_void) -> bool;
    static kCGWindowLayer: CFStringRef;
    static kCGWindowBounds: CFStringRef;
    static kCGWindowAlpha: CFStringRef;

    fn _CGSDefaultConnection() -> i32;
    fn CGSSetConnectionProperty(cid: i32, target: i32, key: CFStringRef, value: *const c_void) -> i32;
}

// —— 屏幕的真实名字（「系统设置 › 显示器」里那个，比如 AW2726DL）——
// 只有 NSScreen.localizedName 给得出来；用 Objective-C 运行时直接调用，不额外引依赖。
#[link(name = "AppKit", kind = "framework")]
#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const std::ffi::c_char) -> *mut c_void;
    fn sel_registerName(name: *const std::ffi::c_char) -> *mut c_void;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

/// 前台应用是不是游戏：看它 Info.plist 的 LSApplicationCategoryType（App Store 分类）。
/// 在事件回调线程里调用，自己开一个自动释放池，不漏对象
fn front_app_is_game() -> bool {
    unsafe {
        type Id = *mut c_void;
        let send0: extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send1: extern "C" fn(Id, Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_str: extern "C" fn(Id, Id) -> *const std::ffi::c_char = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let sel = |n: &[u8]| sel_registerName(n.as_ptr() as *const _);
        let pool = objc_autoreleasePoolPush();
        let mut game = false;
        let ws = objc_getClass(b"NSWorkspace\0".as_ptr() as *const _);
        let bundle_cls = objc_getClass(b"NSBundle\0".as_ptr() as *const _);
        if !ws.is_null() && !bundle_cls.is_null() {
            let shared = send0(ws, sel(b"sharedWorkspace\0"));
            let app = if shared.is_null() { std::ptr::null_mut() } else { send0(shared, sel(b"frontmostApplication\0")) };
            let url = if app.is_null() { std::ptr::null_mut() } else { send0(app, sel(b"bundleURL\0")) };
            let bundle = if url.is_null() { std::ptr::null_mut() } else { send1(bundle_cls, sel(b"bundleWithURL:\0"), url) };
            if !bundle.is_null() {
                let key = CFString::from_static_string("LSApplicationCategoryType");
                let v = send1(bundle, sel(b"objectForInfoDictionaryKey:\0"), key.as_concrete_TypeRef() as Id);
                if !v.is_null() {
                    let c = send_str(v, sel(b"UTF8String\0"));
                    if !c.is_null() {
                        game = std::ffi::CStr::from_ptr(c).to_string_lossy().ends_with("games");
                    }
                }
            }
        }
        objc_autoreleasePoolPop(pool);
        game
    }
}

/// 显示器 id → 名字。取不到（太老的系统、出错）就是空表，用「Display N」
fn screen_names() -> std::collections::HashMap<CGDirectDisplayID, String> {
    let mut out = std::collections::HashMap::new();
    unsafe {
        type Id = *mut c_void;
        let send0: extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send1: extern "C" fn(Id, Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_idx: extern "C" fn(Id, Id, usize) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_count: extern "C" fn(Id, Id) -> usize = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_u32: extern "C" fn(Id, Id) -> u32 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let send_str: extern "C" fn(Id, Id) -> *const std::ffi::c_char = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let sel = |n: &[u8]| sel_registerName(n.as_ptr() as *const _);
        let cls = objc_getClass(b"NSScreen\0".as_ptr() as *const _);
        if cls.is_null() {
            return out;
        }
        // 每隔几秒都会来一次：自己开自动释放池，不然取名字时生成的对象一直不释放
        struct Pool(*mut c_void);
        impl Drop for Pool {
            fn drop(&mut self) {
                unsafe { objc_autoreleasePoolPop(self.0) }
            }
        }
        let _pool = Pool(objc_autoreleasePoolPush());
        let responds = sel(b"respondsToSelector:\0");
        let localized = sel(b"localizedName\0");
        let screens = send0(cls, sel(b"screens\0"));
        if screens.is_null() {
            return out;
        }
        let key = CFString::from_static_string("NSScreenNumber");
        for i in 0..send_count(screens, sel(b"count\0")) {
            let scr = send_idx(screens, sel(b"objectAtIndex:\0"), i);
            let desc = send0(scr, sel(b"deviceDescription\0"));
            let num = send1(desc, sel(b"objectForKey:\0"), key.as_concrete_TypeRef() as Id);
            if num.is_null() || send1(scr, responds, localized).is_null() {
                continue;
            }
            let id = send_u32(num, sel(b"unsignedIntValue\0"));
            let name = send0(scr, localized);
            if name.is_null() {
                continue;
            }
            let c = send_str(name, sel(b"UTF8String\0"));
            if !c.is_null() {
                out.insert(id, std::ffi::CStr::from_ptr(c).to_string_lossy().into_owned());
            }
        }
    }
    out
}

// 事件类型
/// 交出时光标冻住的位置（打包的 x、y）
static FROZEN: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

fn pack(x: i32, y: i32) -> i64 {
    ((x as i64) << 32) | (y as u32 as i64)
}

fn unpack(v: i64) -> (i32, i32) {
    ((v >> 32) as i32, v as i32)
}

const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SCROLL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_USER: u32 = 0xFFFF_FFFF;

// 字段
const F_CLICK_STATE: u32 = 1;
const F_BUTTON: u32 = 3;
const F_DELTA_X: u32 = 4;
const F_DELTA_Y: u32 = 5;
const F_KEYCODE: u32 = 9;
const F_SCROLL_FIXED_1: u32 = 93;
const F_SCROLL_FIXED_2: u32 = 94;
const F_USER_DATA: u32 = 42;

// 修饰键标志
const FLAG_SHIFT: u64 = 0x0002_0000;
const FLAG_CTRL: u64 = 0x0004_0000;
const FLAG_ALT: u64 = 0x0008_0000;
const FLAG_CMD: u64 = 0x0010_0000;
const FLAG_NUMPAD: u64 = 0x0020_0000;
const FLAG_FN: u64 = 0x0080_0000;

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// 协同模式关着时整个事件监听停用（系统不再把事件送进来）
static ACTIVE: AtomicBool = AtomicBool::new(true);
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// 左右修饰键各自的设备位（NX_DEVICE*KEYMASK），用来判断 FlagsChanged 是按下还是松开
fn device_bit(vk: u16) -> Option<u64> {
    Some(match vk {
        0x3B => 0x0000_0001, // 左 Ctrl
        0x38 => 0x0000_0002, // 左 Shift
        0x3C => 0x0000_0004, // 右 Shift
        0x37 => 0x0000_0008, // 左 ⌘
        0x36 => 0x0000_0010, // 右 ⌘
        0x3A => 0x0000_0020, // 左 Option
        0x3D => 0x0000_0040, // 右 Option
        0x3E => 0x0000_2000, // 右 Ctrl
        _ => return None,
    })
}

extern "C" fn tap_cb(_proxy: CGEventTapProxy, ty: u32, ev: CGEventRef, _user: *mut c_void) -> CGEventRef {
    // 回调里出错不能往外抛（会让整个程序崩溃）：吞掉，事件原样放行
    match std::panic::catch_unwind(|| tap_cb_inner(ty, ev)) {
        Ok(r) => r,
        Err(_) => ev,
    }
}

/// 别的程序合成的事件（CGEventPost：自动化工具、AI 的 computer use），不是本机的人按的：
/// 发事件的进程号不是 0、而且不是用硬件那一路的事件源（HIDSystemState = 1）发的。两条都满足才算，拿不准就当本机的人
fn foreign(ev: CGEventRef) -> bool {
    const F_SOURCE_PID: u32 = 41;
    const F_SOURCE_STATE: u32 = 45;
    unsafe { CGEventGetIntegerValueField(ev, F_SOURCE_PID) != 0 && CGEventGetIntegerValueField(ev, F_SOURCE_STATE) != 1 }
}

fn tap_cb_inner(ty: u32, ev: CGEventRef) -> CGEventRef {
    unsafe {
        if ty == TAP_DISABLED_TIMEOUT || ty == TAP_DISABLED_USER {
            let t = TAP.load(Ordering::Acquire);
            if !t.is_null() && ACTIVE.load(Ordering::Acquire) {
                CGEventTapEnable(t, true);
            }
            return ev;
        }
        let Some(hub) = HUB.get() else { return ev };
        if CGEventGetIntegerValueField(ev, F_USER_DATA) == MAGIC as i64 {
            return ev;
        }
        // 显示器遮罩开着时的 Shift+Esc（只读原子变量）
        if crate::mask::mac_key(ty, ev) {
            return std::ptr::null_mut();
        }
        let swallow = match ty {
            MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED => {
                let p = CGEventGetLocation(ev);
                if hub.grabbed() {
                    // 交出期间光标应该冻在原地。系统有时会把鼠标和光标重新关联起来（光标在本机跟着动，
                    // 别的电脑上也在动 = 一只鼠标操作两台）：当场再冻住，键鼠照常只给别的电脑
                    let (fx, fy) = unpack(FROZEN.load(Ordering::Acquire));
                    let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
                    if (x - fx).abs() > 2 || (y - fy).abs() > 2 {
                        CGAssociateMouseAndMouseCursorPosition(0);
                        FROZEN.store(pack(x, y), Ordering::Release);
                        super::GRAB_DRIFTS.fetch_add(1, Ordering::Relaxed);
                    }
                }
                let dx = CGEventGetIntegerValueField(ev, F_DELTA_X) as f64;
                let dy = CGEventGetIntegerValueField(ev, F_DELTA_Y) as f64;
                hub.on_motion(p.x.floor() as i32, p.y.floor() as i32, dx, dy)
            }
            LEFT_DOWN => {
                super::drag_mac::note_left(true);
                hub.on_button_from(0, true, foreign(ev))
            }
            LEFT_UP => {
                super::drag_mac::note_left(false);
                hub.on_button(0, false)
            }
            RIGHT_DOWN => hub.on_button_from(1, true, foreign(ev)),
            RIGHT_UP => hub.on_button(1, false),
            OTHER_DOWN | OTHER_UP => {
                let b = CGEventGetIntegerValueField(ev, F_BUTTON).clamp(2, 7) as u8;
                if ty == OTHER_DOWN {
                    hub.on_button_from(b, true, foreign(ev))
                } else {
                    hub.on_button(b, false)
                }
            }
            SCROLL => {
                // 定点数「行」，换成 1/120 格；Mac 的横向正数是向左，线上约定向右为正
                let dy = (CGEventGetDoubleValueField(ev, F_SCROLL_FIXED_1) * 120.0).round() as i32;
                let dx = -(CGEventGetDoubleValueField(ev, F_SCROLL_FIXED_2) * 120.0).round() as i32;
                if hub.grabbed() && dx == 0 && dy == 0 {
                    true
                } else {
                    hub.on_wheel(dx, dy)
                }
            }
            KEY_DOWN | KEY_UP => {
                let vk = CGEventGetIntegerValueField(ev, F_KEYCODE) as u16;
                match keymap::hid_from_mac(vk) {
                    Some(hid) => hub.on_key(hid, ty == KEY_DOWN),
                    None => hub.grabbed(),
                }
            }
            FLAGS_CHANGED => {
                let vk = CGEventGetIntegerValueField(ev, F_KEYCODE) as u16;
                let flags = CGEventGetFlags(ev);
                match (keymap::hid_from_mac(vk), device_bit(vk)) {
                    (Some(hid), Some(bit)) => hub.on_key(hid, flags & bit != 0),
                    // Caps Lock：每按一次切换一次，转成一次按下+松开
                    (Some(hid), None) if hid == keymap::CAPS => {
                        let s = hub.on_key(hid, true);
                        hub.on_key(hid, false);
                        s
                    }
                    _ => hub.grabbed(),
                }
            }
            _ => false,
        };
        if swallow {
            std::ptr::null_mut()
        } else {
            ev
        }
    }
}

struct Src(CGEventSourceRef);
unsafe impl Send for Src {}
unsafe impl Sync for Src {}

pub struct Mac {
    src: Src,
    /// 「硬件」状态的事件源：用它松开左键，系统记的按键状态才真的变成松开（结束本机正在进行的拖放要靠这个）
    hid: Src,
    /// 双击判断：上次按下的键、时间、位置、连击数
    clicks: Mutex<(u8, Instant, (i32, i32), i64)>,
    wheel: Mutex<(i32, i32)>,
}

impl Mac {
    pub fn new() -> Mac {
        let src = unsafe { CGEventSourceCreate(0) }; // CombinedSessionState
        if !src.is_null() {
            unsafe { CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0) };
        }
        let hid = unsafe { CGEventSourceCreate(1) }; // HIDSystemState
        Mac { src: Src(src), hid: Src(hid), clicks: Mutex::new((255, Instant::now(), (0, 0), 0)), wheel: Mutex::new((0, 0)) }
    }

    /// 像真鼠标那样松开/按下左键（改的是系统记的硬件按键状态）
    fn hid_left(&self, down: bool, x: i32, y: i32) {
        super::drag_mac::note_left(down);
        let src = if self.hid.0.is_null() { self.src.0 } else { self.hid.0 };
        unsafe {
            let e = CGEventCreateMouseEvent(src, if down { LEFT_DOWN } else { LEFT_UP }, CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 }, 0);
            self.post(e);
        }
    }

    unsafe fn post(&self, e: CGEventRef) {
        if e.is_null() {
            return;
        }
        CGEventSetIntegerValueField(e, F_USER_DATA, MAGIC as i64);
        CGEventPost(0, e); // kCGHIDEventTap
        CFRelease(e);
    }
}

impl Default for Mac {
    fn default() -> Self {
        Self::new()
    }
}

/// 主屏高度（点）
pub(super) fn main_height() -> f64 {
    unsafe { CGDisplayBounds(CGMainDisplayID()).size.height }
}

fn hide() {
    if !HIDDEN.swap(true, Ordering::AcqRel) {
        unsafe { CGDisplayHideCursor(CGMainDisplayID()) };
    }
}

pub(super) fn emergency_restore() {
    unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
    show();
}

fn show() {
    if HIDDEN.swap(false, Ordering::AcqRel) {
        unsafe { CGDisplayShowCursor(CGMainDisplayID()) };
    }
}

/// 这个安装版本（按可执行文件大小+修改时间认）是不是第一次发现没权限。记在用户数据目录里
fn first_untrusted_run_of_this_build() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let Ok(meta) = std::fs::metadata(&exe) else { return false };
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    let key = format!("{}:{}:{}", exe.display(), meta.len(), mtime);
    let Some(home) = std::env::var_os("HOME") else { return false };
    let dir = std::path::Path::new(&home).join("Library/Application Support/dev.ultralinking.multipc");
    let mark = dir.join("ax-reset");
    if std::fs::read_to_string(&mark).is_ok_and(|s| s.trim() == key) {
        return false;
    }
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(&mark, key).is_ok()
}

/// 清掉系统「辅助功能」列表里本应用的条目（不需要管理员权限，只动自己）
fn reset_own_accessibility() {
    let id = unsafe {
        let b = CFBundleGetMainBundle();
        if b.is_null() {
            return;
        }
        let s = CFBundleGetIdentifier(b);
        if s.is_null() {
            return;
        }
        CFString::wrap_under_get_rule(s).to_string()
    };
    // 不在 .app 里运行（命令行测试）时没有正式的标识，不动
    if !id.contains('.') {
        return;
    }
    let _ = std::process::Command::new("/usr/bin/tccutil").args(["reset", "Accessibility", &id]).status();
}

pub(super) fn list_displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) } != 0 {
        return vec![];
    }
    let main = unsafe { CGMainDisplayID() };
    let mut list: Vec<u32> = ids[..n as usize].to_vec();
    list.sort_by_key(|&d| d != main);
    let mut ext = 0;
    let screen_names = screen_names();
    list.into_iter()
        .map(|d| unsafe {
            let b = CGDisplayBounds(d);
            let mm = CGDisplayScreenSize(d);
            let builtin = CGDisplayIsBuiltin(d) != 0;
            let name = match screen_names.get(&d) {
                Some(n) if !n.is_empty() => n.clone(),
                _ if builtin => "Built-in Display".to_string(),
                _ => {
                    ext += 1;
                    format!("Display {ext}")
                }
            };
            Display {
                id: d.to_string(),
                name,
                width: b.size.width.round() as u32,
                height: b.size.height.round() as u32,
                x: b.origin.x.round() as i32,
                y: b.origin.y.round() as i32,
                physical_mm: [mm.width.round() as u32, mm.height.round() as u32],
                scale: 1.0,
            }
        })
        .collect()
}

impl Platform for Mac {
    fn os(&self) -> &'static str {
        "macos"
    }

    fn displays(&self) -> Vec<Display> {
        list_displays()
    }

    fn can_read_input(&self) -> bool {
        super::mac_ddc::available()
    }

    fn ddc_input(&self, id: &str) -> Option<u16> {
        super::mac_ddc::read_vcp(id, 0x60).map(|(cur, _)| cur)
    }

    fn backlight(&self, id: &str) -> Option<u16> {
        super::mac_ddc::brightness(id)
    }

    fn set_backlight(&self, id: &str, level: u16) -> bool {
        super::mac_ddc::set_brightness(id, level)
    }

    fn ddc_power(&self, id: &str) -> Option<u16> {
        super::mac_ddc::read_vcp(id, 0xD6).map(|(cur, _)| cur)
    }

    fn ddc_set_input(&self, id: &str, code: u16) -> bool {
        super::mac_ddc::write_vcp(id, 0x60, code)
    }

    fn ddc_capabilities(&self, id: &str) -> Option<String> {
        super::mac_ddc::capabilities(id)
    }

    fn monitor_link(&self, id: &str) -> Option<crate::monitor::Link> {
        super::mac_ddc::link(id)
    }

    fn can_detach(&self) -> bool {
        super::mac_display::available()
    }

    fn detach_displays(&self, ids: &[String]) -> Result<(), String> {
        super::mac_display::detach(ids)
    }

    fn restore_displays(&self) -> Result<(), String> {
        super::mac_display::restore()
    }

    fn appear_is_operation(&self) -> bool {
        // 经转接头接的屏：显示器换输入、开菜单、待机时线路会断一下再接上，接着的时候也不一定在显示 Mac（12-17 ASUS）
        false
    }

    fn watch_displays(&self, changed: Arc<dyn Fn() + Send + Sync>) -> bool {
        watch_displays(changed)
    }

    fn monitor_diag(&self) -> Vec<String> {
        super::mac_ddc::describe()
    }

    fn trusted(&self, prompt: bool) -> bool {
        unsafe {
            if !prompt || AXIsProcessTrusted() != 0 {
                return AXIsProcessTrusted() != 0;
            }
            // 列表里可能留着旧版本（签名不同）的条目：开关看着是开的，其实对新版本无效。
            // 以前每次没权限都清一次，用户刚打开的开关会被这一下又关掉（点「允许」/开协同反而先关权限）。
            // 现在每个安装版本最多清一次，之后只弹框、开设置页，绝不再动用户的开关。
            if first_untrusted_run_of_this_build() {
                reset_own_accessibility();
            }
            let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
            let dict = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
            AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef() as *const c_void) != 0
        }
    }

    fn start(&self, hub: Arc<Hub>) -> Result<(), String> {
        if HUB.set(hub).is_err() {
            return Ok(());
        }
        unsafe {
            let conn = _CGSDefaultConnection();
            let key = CFString::from_static_string("SetsCursorInBackground");
            CGSSetConnectionProperty(conn, conn, key.as_concrete_TypeRef(), CFBoolean::true_value().as_concrete_TypeRef() as *const c_void);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("ulpc-tap".into())
            .spawn(move || unsafe {
                let mask: u64 = [
                    LEFT_DOWN, LEFT_UP, RIGHT_DOWN, RIGHT_UP, MOVED, LEFT_DRAGGED, RIGHT_DRAGGED, KEY_DOWN, KEY_UP, FLAGS_CHANGED, SCROLL, OTHER_DOWN, OTHER_UP, OTHER_DRAGGED,
                ]
                .iter()
                .fold(0, |m, t| m | (1u64 << t));
                // kCGSessionEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault（可以吞事件）
                let tap = CGEventTapCreate(1, 0, 0, mask, tap_cb, std::ptr::null_mut());
                if tap.is_null() {
                    let _ = tx.send(Err("需要在「系统设置 › 隐私与安全性 › 辅助功能」里允许 UltraLinking Multi PC".to_string()));
                    return;
                }
                TAP.store(tap, Ordering::Release);
                let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, ACTIVE.load(Ordering::Acquire));
                let _ = tx.send(Ok(()));
                CFRunLoopRun();
            })
            .map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?
    }

    fn set_active(&self, on: bool) {
        ACTIVE.store(on, Ordering::Release);
        let t = TAP.load(Ordering::Acquire);
        if !t.is_null() {
            unsafe { CGEventTapEnable(t, on) };
        }
    }

    fn grab(&self, _x: i32, _y: i32) {
        let (x, y) = self.cursor();
        FROZEN.store(pack(x, y), Ordering::Release);
        unsafe { CGAssociateMouseAndMouseCursorPosition(0) };
        hide();
    }

    fn fullscreen_at(&self, x: i32, y: i32) -> bool {
        // 只拦游戏：全屏的浏览器、视频、演示照常能把光标推到别的电脑上。
        // 游戏在 Info.plist 里标了 LSApplicationCategoryType = public.app-category.*games
        // （英雄联盟对局本体就是这样标的）；藏起或锁住光标的游戏另由 edge_blocked 拦
        fullscreen_at(x as f64, y as f64) && front_app_is_game()
    }

    fn button_down(&self, b: u8) -> Option<bool> {
        // 硬件那一路（HIDSystemState）的状态：只算真鼠标，不受本程序注入影响
        (b < 5).then(|| unsafe { CGEventSourceButtonState(1, b as u32) } != 0)
    }

    fn edge_blocked(&self) -> bool {
        // 全屏游戏会藏起系统光标；我们自己交出控制时也会藏，但那时已经不走到这里。
        // 系统拖放文件时光标也会被报成「看不见」（拖着的是文件图标）：左键按着、正在拖文件就照常交出去
        if unsafe { CGCursorIsVisible() } != 0 {
            return false;
        }
        // 1 = kCGEventSourceStateHIDSystemState，0 = 左键
        let left_down = unsafe { CGEventSourceButtonState(1, 0) } != 0;
        !(left_down && super::drag_mac::drag_in_progress())
    }

    fn ascii_input(&self, on: bool) {
        // 输入法接口只能在主线程用
        dispatch2::DispatchQueue::main().exec_async(move || tis::ascii(on));
    }

    fn warp(&self, x: i32, y: i32) {
        unsafe {
            CGWarpMouseCursorPosition(CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 });
            // 取消 warp 之后 0.25 秒的本地事件抑制，不然光标会卡一下
            CGAssociateMouseAndMouseCursorPosition(1);
        }
    }

    fn drag_probe(&self) -> super::DragProbe {
        let (x, y) = self.cursor();
        let post = |kind: u8, px: i32, py: i32| {
            if kind == 0 {
                self.inject_move(px, py, px - x, py - y, 1);
            } else {
                self.hid_left(false, px, py);
            }
        };
        match super::drag_mac::probe(x, y, &post) {
            Some(p) => super::DragProbe::Drag(p),
            None => super::DragProbe::None,
        }
    }

    fn drag_source(&self, paths: Vec<std::path::PathBuf>, x: i32, y: i32, native: bool, done: Box<dyn FnOnce(bool) + Send>) -> bool {
        super::drag_mac::source(paths, x, y, native, done)
    }

    fn drag_cancel(&self) {
        let (x, y) = self.cursor();
        if super::drag_mac::stop_waiting() {
            // 还没开始：小窗口收掉就行
            self.hid_left(false, x, y);
            return;
        }
        let post = |kind: u8, px: i32, py: i32| {
            if kind == 0 {
                self.inject_move(px, py, px - x, py - y, 1);
            } else {
                self.hid_left(false, px, py);
            }
        };
        // 已经开始：在挡板上放开（不管拖放剪贴板读不读得到，我们知道正拖着）；挡板没出来就按 Esc 再放开
        if !super::drag_mac::release_on_shield(x, y, &post) {
            let none = HashSet::new();
            self.inject_key(keymap::ESC, true, &none);
            self.inject_key(keymap::ESC, false, &none);
            std::thread::sleep(std::time::Duration::from_millis(30));
            self.hid_left(false, x, y);
        }
    }

    fn ungrab(&self, warp: Option<(i32, i32)>) {
        unsafe {
            if let Some((x, y)) = warp {
                CGWarpMouseCursorPosition(CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 });
            }
            // 重新关联也顺便取消了 warp 之后 0.25 秒的本地事件抑制
            CGAssociateMouseAndMouseCursorPosition(1);
        }
        show();
    }

    fn show_cursor(&self) {
        show();
    }

    fn cursor(&self) -> (i32, i32) {
        unsafe {
            let e = CGEventCreate(std::ptr::null_mut());
            if e.is_null() {
                return (0, 0);
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            (p.x.floor() as i32, p.y.floor() as i32)
        }
    }

    fn inject_move(&self, x: i32, y: i32, dx: i32, dy: i32, buttons: u8) {
        let (ty, btn) = if buttons & 1 != 0 {
            (LEFT_DRAGGED, 0)
        } else if buttons & 2 != 0 {
            (RIGHT_DRAGGED, 1)
        } else if buttons & !3 != 0 {
            (OTHER_DRAGGED, 2)
        } else {
            (MOVED, 0)
        };
        unsafe {
            let e = CGEventCreateMouseEvent(self.src.0, ty, CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 }, btn);
            if e.is_null() {
                return;
            }
            CGEventSetIntegerValueField(e, F_DELTA_X, dx as i64);
            CGEventSetIntegerValueField(e, F_DELTA_Y, dy as i64);
            self.post(e);
        }
    }

    fn inject_button(&self, b: u8, down: bool, x: i32, y: i32) {
        if b == 0 {
            super::drag_mac::note_left(down);
        }
        let (ty, btn) = match (b, down) {
            (0, true) => (LEFT_DOWN, 0),
            (0, false) => (LEFT_UP, 0),
            (1, true) => (RIGHT_DOWN, 1),
            (1, false) => (RIGHT_UP, 1),
            (b, true) => (OTHER_DOWN, b as u32),
            (b, false) => (OTHER_UP, b as u32),
        };
        // 连击：0.5 秒内、4 像素内、同一个键 → 双击/三击
        let count = {
            let mut c = self.clicks.lock().unwrap();
            if down {
                let near = (c.2 .0 - x).abs() <= 4 && (c.2 .1 - y).abs() <= 4;
                c.3 = if c.0 == b && near && c.1.elapsed().as_millis() < 500 { c.3 + 1 } else { 1 };
                *c = (b, Instant::now(), (x, y), c.3);
            }
            c.3.max(1)
        };
        unsafe {
            let e = CGEventCreateMouseEvent(self.src.0, ty, CGPoint { x: x as f64 + 0.5, y: y as f64 + 0.5 }, btn);
            if e.is_null() {
                return;
            }
            CGEventSetIntegerValueField(e, F_CLICK_STATE, count);
            self.post(e);
        }
    }

    fn inject_wheel(&self, dx: i32, dy: i32) {
        unsafe {
            if dx % 120 == 0 && dy % 120 == 0 {
                // 普通滚轮：一格一行
                let e = CGEventCreateScrollWheelEvent(self.src.0, 1, 2, dy / 120, -dx / 120);
                self.post(e);
            } else {
                // 触控板 / 高精度滚轮：按像素，一格约 40 像素
                let mut w = self.wheel.lock().unwrap();
                w.0 += dx * 40;
                w.1 += dy * 40;
                let (px, py) = (w.0 / 120, w.1 / 120);
                w.0 -= px * 120;
                w.1 -= py * 120;
                if px != 0 || py != 0 {
                    let e = CGEventCreateScrollWheelEvent(self.src.0, 0, 2, py, -px);
                    self.post(e);
                }
            }
        }
    }

    fn inject_key(&self, hid: u16, down: bool, held: &HashSet<u16>) {
        let Some(vk) = keymap::mac_from_hid(hid) else { return };
        let mut flags = 0u64;
        let has = |a: u16, b: u16| held.contains(&a) || held.contains(&b);
        if has(keymap::L_SHIFT, keymap::R_SHIFT) {
            flags |= FLAG_SHIFT;
        }
        if has(keymap::L_CTRL, keymap::R_CTRL) {
            flags |= FLAG_CTRL;
        }
        if has(keymap::L_ALT, keymap::R_ALT) {
            flags |= FLAG_ALT;
        }
        if has(keymap::L_GUI, keymap::R_GUI) {
            flags |= FLAG_CMD;
        }
        for &h in held {
            if let Some(bit) = keymap::mac_from_hid(h).and_then(device_bit) {
                flags |= bit;
            }
        }
        // 方向键和导航键在 Mac 上带 Fn / 小键盘标志，有的程序靠它判断
        if (0x4F..=0x52).contains(&hid) {
            flags |= FLAG_FN | FLAG_NUMPAD;
        } else if (0x49..=0x4E).contains(&hid) {
            flags |= FLAG_FN;
        }
        unsafe {
            let e = CGEventCreateKeyboardEvent(self.src.0, vk, down);
            if e.is_null() {
                return;
            }
            if keymap::is_modifier(hid) {
                CGEventSetType(e, FLAGS_CHANGED);
            }
            CGEventSetFlags(e, flags);
            self.post(e);
        }
    }
}

/// 光标所在屏上最前面的普通窗口（第 0 层）盖满整块屏 = 全屏（包括菜单栏那一条；最大化的窗口盖不到菜单栏）
fn fullscreen_at(x: f64, y: f64) -> bool {
    const ON_SCREEN_ONLY: u32 = 1;
    const EXCLUDE_DESKTOP: u32 = 16;
    const CF_NUMBER_SINT32: isize = 3;
    const CF_NUMBER_FLOAT64: isize = 6;
    unsafe {
        let mut ids = [0u32; 16];
        let mut n = 0u32;
        CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n);
        let Some(screen) = ids[..n as usize].iter().map(|&d| CGDisplayBounds(d)).find(|b| {
            x >= b.origin.x && x < b.origin.x + b.size.width && y >= b.origin.y && y < b.origin.y + b.size.height
        }) else {
            return false;
        };
        let list = CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP, 0);
        if list.is_null() {
            return false;
        }
        let mut full = false;
        for i in 0..CFArrayGetCount(list) {
            let w = CFArrayGetValueAtIndex(list, i);
            let layer = CFDictionaryGetValue(w, kCGWindowLayer as *const c_void);
            let mut l: i32 = -1;
            if layer.is_null() || !CFNumberGetValue(layer, CF_NUMBER_SINT32, &mut l as *mut i32 as *mut c_void) || l != 0 {
                continue;
            }
            let alpha = CFDictionaryGetValue(w, kCGWindowAlpha as *const c_void);
            let mut a: f64 = 1.0;
            if !alpha.is_null() && CFNumberGetValue(alpha, CF_NUMBER_FLOAT64, &mut a as *mut f64 as *mut c_void) && a <= 0.0 {
                continue;
            }
            let b = CFDictionaryGetValue(w, kCGWindowBounds as *const c_void);
            let mut r = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 0.0, height: 0.0 } };
            if b.is_null() || !CGRectMakeWithDictionaryRepresentation(b, &mut r) {
                continue;
            }
            // 只看和这块屏有交集的窗口：最前面那个盖满整块屏才算全屏
            let overlaps = r.origin.x < screen.origin.x + screen.size.width
                && r.origin.x + r.size.width > screen.origin.x
                && r.origin.y < screen.origin.y + screen.size.height
                && r.origin.y + r.size.height > screen.origin.y;
            if !overlaps {
                continue;
            }
            full = r.origin.x <= screen.origin.x
                && r.origin.y <= screen.origin.y
                && r.origin.x + r.size.width >= screen.origin.x + screen.size.width
                && r.origin.y + r.size.height >= screen.origin.y + screen.size.height;
            break;
        }
        CFRelease(list);
        full
    }
}

/// AI 逐键打字时把输入法临时切到英文（ABC 之类能打 ASCII 的键盘），打完切回原来的（拼音等）
mod tis {
    use std::ffi::c_void;
    use std::sync::Mutex;

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
        fn TISCopyCurrentASCIICapableKeyboardInputSource() -> *const c_void;
        fn TISSelectInputSource(src: *const c_void) -> i32;
    }
    extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFEqual(a: *const c_void, b: *const c_void) -> u8;
    }

    /// 切之前的输入法（已 retain，存成整数）
    static SAVED: Mutex<Option<usize>> = Mutex::new(None);

    pub fn ascii(on: bool) {
        let mut saved = SAVED.lock().unwrap();
        unsafe {
            if on {
                if saved.is_some() {
                    return;
                }
                let cur = TISCopyCurrentKeyboardInputSource();
                let abc = TISCopyCurrentASCIICapableKeyboardInputSource();
                if cur.is_null() || abc.is_null() || CFEqual(cur, abc) != 0 {
                    // 本来就是英文键盘
                    if !cur.is_null() {
                        CFRelease(cur);
                    }
                    if !abc.is_null() {
                        CFRelease(abc);
                    }
                    return;
                }
                TISSelectInputSource(abc);
                CFRelease(abc);
                *saved = Some(cur as usize);
            } else if let Some(cur) = saved.take() {
                let cur = cur as *const c_void;
                TISSelectInputSource(cur);
                CFRelease(cur);
            }
        }
    }
}

// —— 显示器变化的系统通知 ——
// CGDisplayRegisterReconfigurationCallback：插拔、改分辨率/缩放/排列、镜像、睡醒都会调（一次变化前后各调几次）。
// 回调从主线程的运行循环里来，所以只在 .app 里（有 NSApplication 在跑）才算数；命令行测试时引擎照旧轮询，
// 引擎发现轮询比通知先看到变化时也会自己退回轮询

type ReconfigCb = extern "C" fn(u32, u32, *mut c_void);

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDisplayRegisterReconfigurationCallback(cb: ReconfigCb, user: *mut c_void) -> i32;
}

static DISPLAY_CHANGED: OnceLock<Arc<dyn Fn() + Send + Sync>> = OnceLock::new();

extern "C" fn on_reconfig(_display: u32, flags: u32, _user: *mut c_void) {
    // 1 = kCGDisplayBeginConfigurationFlag：还没改完，等改完那次
    if flags & 1 != 0 {
        return;
    }
    super::mac_ddc::invalidate();
    if let Some(f) = DISPLAY_CHANGED.get() {
        f();
    }
}

fn watch_displays(changed: Arc<dyn Fn() + Send + Sync>) -> bool {
    if DISPLAY_CHANGED.set(changed).is_err() {
        return true;
    }
    let ok = unsafe { CGDisplayRegisterReconfigurationCallback(on_reconfig, std::ptr::null_mut()) } == 0;
    // 不在 .app 里（没有主运行循环）收不到回调
    ok && std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
}
