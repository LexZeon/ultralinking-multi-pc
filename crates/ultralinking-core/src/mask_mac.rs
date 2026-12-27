//! Mac 的遮罩：伽马表归零、键盘监听。见 mask.rs。

use super::*;
use core_foundation::base::TCFType;
use core_foundation::string::{CFString, CFStringRef};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

type Ref = *mut c_void;

#[link(name = "CoreGraphics", kind = "framework")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGGetDisplayTransferByTable(d: u32, cap: u32, r: *mut f32, g: *mut f32, b: *mut f32, n: *mut u32) -> i32;
    fn CGSetDisplayTransferByTable(d: u32, n: u32, r: *const f32, g: *const f32, b: *const f32) -> i32;
    fn CGDisplayRestoreColorSyncSettings();

    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: extern "C" fn(Ref, u32, Ref, Ref) -> Ref, user: Ref) -> Ref;
    fn CGEventTapEnable(tap: Ref, on: bool);
    fn CGEventGetIntegerValueField(e: Ref, field: u32) -> i64;
    fn CGEventGetFlags(e: Ref) -> u64;
    fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: Ref, order: isize) -> Ref;
    fn CFMachPortInvalidate(port: Ref);
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(rl: Ref, src: Ref, mode: CFStringRef);
    fn CFRunLoopRunInMode(mode: CFStringRef, secs: f64, one: u8) -> i32;
    fn CFRelease(p: *const c_void);
    static kCFRunLoopDefaultMode: CFStringRef;
    static kCFRunLoopCommonModes: CFStringRef;
}
#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}
extern "C" {
    fn sysctlbyname(name: *const std::ffi::c_char, old: Ref, len: *mut usize, new: Ref, newlen: usize) -> i32;
}

const ESC: u16 = 0x35;
const SHIFT: u64 = 0x0002_0000;
const OTHERS: u64 = 0x0004_0000 | 0x0008_0000 | 0x0010_0000;
fn shift_only(flags: u64) -> bool {
    flags & SHIFT != 0 && flags & OTHERS == 0
}

static TX: Mutex<Option<Sender<(Want, Fail)>>> = Mutex::new(None);
static TAP: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub(super) fn set(want: Want, fail: Fail) {
    let mut tx = TX.lock().unwrap();
    if tx.is_none() {
        if want == Want::default() {
            return; // 从没用过遮罩：不起线程
        }
        let (t, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("ulpc-mask".into()).spawn(move || run(rx));
        *tx = Some(t);
    }
    let _ = tx.as_ref().unwrap().send((want, fail));
}

/// 遮罩线程每 50 毫秒看一次，不用叫
pub(super) fn wake() {}

pub(super) fn chip() -> String {
    let mut buf = [0u8; 128];
    let mut n = buf.len();
    let r = unsafe { sysctlbyname(c"machdep.cpu.brand_string".as_ptr(), buf.as_mut_ptr() as Ref, &mut n, std::ptr::null_mut(), 0) };
    if r != 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..n.min(buf.len())]).trim_end_matches('\0').to_string()
}

pub(super) fn gamma_doubtful() -> bool {
    let c = chip();
    ["M5 Pro", "M5 Max", "M5 Ultra", "A18 Pro"].iter().any(|k| c.contains(k))
}

extern "C" fn tap_cb(_p: Ref, ty: u32, ev: Ref, _u: Ref) -> Ref {
    unsafe {
        if ty >= 0xFFFF_FFFE {
            let t = TAP.load(Ordering::Acquire);
            if !t.is_null() {
                CGEventTapEnable(t, true);
            }
            return ev;
        }
        if tap_key(ty, ev) {
            return std::ptr::null_mut();
        }
    }
    ev
}

/// 协同用的事件监听和遮罩自己的都问这里。true = 吞掉
pub(super) unsafe fn tap_key(ty: u32, ev: Ref) -> bool {
    // 10 按下、11 松开
    if (ty != 10 && ty != 11) || !(WATCH.load(Ordering::Acquire) || EATING.load(Ordering::Acquire)) || CGEventGetIntegerValueField(ev, 9) != ESC as i64 {
        return false;
    }
    // 本软件注入的（别的电脑送来的）、别的程序合成的（发送者进程号不是 0，也不是用硬件事件源发的）都不算
    if CGEventGetIntegerValueField(ev, 42) == crate::input::MAGIC as i64 || (CGEventGetIntegerValueField(ev, 41) != 0 && CGEventGetIntegerValueField(ev, 45) != 1) {
        return false;
    }
    esc(ty == 10, shift_only(CGEventGetFlags(ev)))
}

type Table = (Vec<f32>, Vec<f32>, Vec<f32>);

fn read(d: u32) -> Option<Table> {
    let (mut r, mut g, mut b) = (vec![0f32; 1024], vec![0f32; 1024], vec![0f32; 1024]);
    let mut n = 0u32;
    let e = unsafe { CGGetDisplayTransferByTable(d, 1024, r.as_mut_ptr(), g.as_mut_ptr(), b.as_mut_ptr(), &mut n) };
    if e != 0 || n < 2 {
        return None;
    }
    for t in [&mut r, &mut g, &mut b] {
        t.truncate(n as usize);
    }
    Some((r, g, b))
}

fn is_black(t: &Table) -> bool {
    [&t.0, &t.1, &t.2].iter().all(|c| c.iter().all(|v| *v < 0.001))
}

fn write(d: u32, t: &Table) -> bool {
    unsafe { CGSetDisplayTransferByTable(d, t.0.len() as u32, t.0.as_ptr(), t.1.as_ptr(), t.2.as_ptr()) == 0 }
}

fn active() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) };
    ids[..n as usize].to_vec()
}

#[derive(Default)]
struct State {
    want: Want,
    fail: Option<Fail>,
    /// 遮住的屏原来的伽马表
    dark: HashMap<u32, Table>,
    tap: Option<(Ref, Ref)>,
}

impl State {
    fn give_up(&mut self, why: &'static str) {
        log::warn!("遮罩：遮不了（{why}）");
        self.want.ids.clear();
        if let Some(f) = &self.fail {
            f(why);
        }
    }

    fn keys(&mut self) {
        let need = self.want.watch || EATING.load(Ordering::Acquire);
        if need && self.tap.is_none() {
            unsafe {
                let tap = CGEventTapCreate(1, 0, 0, (1 << 10) | (1 << 11), tap_cb, std::ptr::null_mut());
                if tap.is_null() {
                    // 收不到 Shift+Esc 就不遮：不然人面对一块黑屏关不掉
                    if !self.want.ids.is_empty() {
                        self.give_up("permission");
                    }
                    return;
                }
                TAP.store(tap, Ordering::Release);
                let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                self.tap = Some((tap, src));
            }
        } else if !need {
            if let Some((tap, src)) = self.tap.take() {
                TAP.store(std::ptr::null_mut(), Ordering::Release);
                unsafe {
                    CGEventTapEnable(tap, false);
                    CFMachPortInvalidate(tap);
                    CFRelease(src);
                    CFRelease(tap);
                }
            }
        }
        // 有密码框占着键盘时系统不把按键给监听：直接问硬件状态，免得黑屏关不掉（这时吞不掉这个键）
        if self.want.watch && unsafe { IsSecureEventInputEnabled() } != 0 && unsafe { CGEventSourceKeyState(1, ESC) && shift_only(CGEventSourceFlagsState(1)) } {
            WATCH.store(false, Ordering::Release);
            self.want.watch = false;
            pressed();
        }
    }

    /// 夜览、换显示器、睡醒都会让系统重写伽马表：每次都看一眼，不是黑的就再写
    fn gamma(&mut self) {
        let on = active();
        let want: Vec<u32> = self.want.ids.iter().filter_map(|i| i.parse().ok()).filter(|d| on.contains(d)).collect();
        for d in want.iter().copied() {
            let now = read(d);
            if now.as_ref().is_some_and(is_black) && self.dark.contains_key(&d) {
                continue;
            }
            // 记下最近一次不是黑的（夜览改过就记新的）
            if let Some(t) = now.filter(|t| !is_black(t)) {
                self.dark.insert(d, t);
            } else {
                self.dark.entry(d).or_insert_with(|| {
                    let ramp: Vec<f32> = (0..256).map(|i| i as f32 / 255.0).collect();
                    (ramp.clone(), ramp.clone(), ramp)
                });
            }
            let z = vec![0f32; 256];
            if !write(d, &(z.clone(), z.clone(), z)) {
                self.give_up("system");
                break;
            }
        }
        let lift: Vec<u32> = self.dark.keys().copied().filter(|d| !self.want.ids.iter().any(|i| i.parse() == Ok(*d))).collect();
        for d in lift {
            if let Some(t) = self.dark.remove(&d) {
                if on.contains(&d) {
                    write(d, &t);
                }
            }
            if self.dark.is_empty() {
                // 全部恢复：交还给系统，按各屏的颜色描述文件重新来
                unsafe { CGDisplayRestoreColorSyncSettings() };
            }
        }
    }
}

fn run(rx: Receiver<(Want, Fail)>) {
    let mut st = State::default();
    let _keep = CFString::from_static_string(""); // 让框架在本线程先初始化
    let _ = _keep.as_concrete_TypeRef();
    log::info!("遮罩：芯片 {}{}", chip(), if gamma_doubtful() { "（这类芯片上系统可能不理会伽马表）" } else { "" });
    let mut looked = Instant::now();
    loop {
        let busy = st.want != Want::default() || st.tap.is_some() || !st.dark.is_empty();
        // 一次要求接一次的（几块屏一块块遮）只照最新的做
        let next = if busy { rx.try_iter().last() } else { rx.recv().ok() };
        let mut fresh = next.is_some();
        if let Some((w, f)) = next {
            st.want = w;
            st.fail = Some(f);
        } else if !busy {
            return; // 发送端没了
        }
        st.keys();
        let lift = take_lift();
        if lift.is_some() {
            st.want.ids.clear();
            fresh = true;
        }
        if fresh || looked.elapsed() > Duration::from_millis(500) {
            looked = Instant::now();
            let any = !st.dark.is_empty();
            st.gamma();
            if let Some(t) = lift.filter(|_| any) {
                log::info!("遮罩：按了 Shift+Esc，{} ms 后本机露出", now_ms() - t);
            }
        }
        unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 0) };
        if st.tap.is_none() {
            std::thread::sleep(Duration::from_millis(50)); // 没有监听时上面那句会马上返回
        }
    }
}
