//! Mac（Apple 芯片）读写外接显示器的 DDC/CI：问显示器「现在用的是哪一路输入」（VCP 0x60），或者让它切过去。
//!
//! Apple 芯片的显示输出由 DCP 管，每个外接口在 IO 注册表里有一个 DCPAVServiceProxy，用 IOKit 里没公开的
//! IOAVServiceReadI2C / WriteI2C 走 I2C 发 DDC/CI 消息。这些函数运行时用 dlsym 找，找不到（Intel Mac、
//! 以后的系统改了）就当这台不能读，什么都不影响。
//!
//! 哪个 DCPAVServiceProxy 对应哪块屏：注册表里先出现显示控制器（AppleCLCD2 / IOMobileFramebufferShim，
//! 带 EDID UUID 和型号名），紧跟着就是它的 DCPAVServiceProxy。再按厂商号、产品号、型号名、序列号和
//! CoreGraphics 的屏对上。思路参考 MonitorControl 和 m1ddc（都是 MIT），代码是自己写的。

use core_foundation::base::{kCFAllocatorDefault, CFGetTypeID, CFRelease, CFTypeRef, TCFType};
use core_foundation::dictionary::{CFDictionaryGetTypeID, CFDictionaryGetValue, CFDictionaryRef};
use core_foundation::number::{kCFNumberSInt64Type, CFNumberGetTypeID, CFNumberGetValue, CFNumberRef};
use core_foundation::string::{CFString, CFStringGetTypeID, CFStringRef};
use std::ffi::{c_char, c_void};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

type IoObject = u32;
type AvService = CFTypeRef;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IORegistryGetRootEntry(main: u32) -> IoObject;
    fn IORegistryEntryCreateIterator(entry: IoObject, plane: *const c_char, options: u32, it: *mut IoObject) -> i32;
    fn IOIteratorNext(it: IoObject) -> IoObject;
    fn IORegistryEntryGetName(entry: IoObject, name: *mut c_char) -> i32;
    fn IORegistryEntryCreateCFProperty(entry: IoObject, key: CFStringRef, alloc: *const c_void, options: u32) -> CFTypeRef;
    fn IOObjectRelease(o: IoObject) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDisplayVendorNumber(d: u32) -> u32;
    fn CGDisplayModelNumber(d: u32) -> u32;
    fn CGDisplaySerialNumber(d: u32) -> u32;
    fn CGDisplayIsBuiltin(d: u32) -> u32;
}

extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void;
}

type CreateFn = unsafe extern "C" fn(*const c_void, IoObject) -> AvService;
type I2cFn = unsafe extern "C" fn(AvService, u32, u32, *mut u8, u32) -> i32;

struct Api {
    create: CreateFn,
    read: I2cFn,
    write: I2cFn,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let h = dlopen(c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(), 1);
        if h.is_null() {
            return None;
        }
        let f = |n: &std::ffi::CStr| {
            let p = dlsym(h, n.as_ptr());
            (!p.is_null()).then_some(p)
        };
        Some(Api {
            create: std::mem::transmute::<*mut c_void, CreateFn>(f(c"IOAVServiceCreateWithService")?),
            read: std::mem::transmute::<*mut c_void, I2cFn>(f(c"IOAVServiceReadI2C")?),
            write: std::mem::transmute::<*mut c_void, I2cFn>(f(c"IOAVServiceWriteI2C")?),
        })
    })
    .as_ref()
}

/// 一个外接口：注册表里读到的显示器信息 + 它的 I2C 通道
struct Port {
    edid_uuid: String,
    name: String,
    serial: i64,
    downstream: String,
    svc: AvService,
}

/// 屏（CGDirectDisplayID）→ 它的外接口
struct Map {
    at: Instant,
    ports: Vec<(u32, Port)>,
}

unsafe impl Send for Map {}

impl Drop for Map {
    fn drop(&mut self) {
        for (_, p) in &self.ports {
            unsafe { CFRelease(p.svc) };
        }
    }
}

static MAP: Mutex<Option<Map>> = Mutex::new(None);
/// 同一时间只有一个线程在总线上说话
static BUS: Mutex<()> = Mutex::new(());

/// 显示器变了：下次用时重新对一遍
pub fn invalidate() {
    if let Ok(mut m) = MAP.try_lock() {
        *m = None;
    } else {
        // 正在用：等它用完下次再说（30 秒后也会自己重来）
        STALE.store(true, std::sync::atomic::Ordering::Release);
    }
}

static STALE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe fn prop(entry: IoObject, key: &str) -> Option<CFTypeRef> {
    let k = CFString::new(key);
    // 1 = kIORegistryIterateRecursively：属性可能在子节点上
    let v = IORegistryEntryCreateCFProperty(entry, k.as_concrete_TypeRef(), kCFAllocatorDefault, 1);
    (!v.is_null()).then_some(v)
}

unsafe fn cf_string(v: CFTypeRef) -> Option<String> {
    (CFGetTypeID(v) == CFStringGetTypeID()).then(|| CFString::wrap_under_get_rule(v as CFStringRef).to_string())
}

unsafe fn cf_i64(v: CFTypeRef) -> Option<i64> {
    if CFGetTypeID(v) != CFNumberGetTypeID() {
        return None;
    }
    let mut n: i64 = 0;
    CFNumberGetValue(v as CFNumberRef, kCFNumberSInt64Type, &mut n as *mut i64 as *mut c_void).then_some(n)
}

unsafe fn dict_get(d: CFTypeRef, key: &str) -> Option<CFTypeRef> {
    if CFGetTypeID(d) != CFDictionaryGetTypeID() {
        return None;
    }
    let k = CFString::new(key);
    let v = CFDictionaryGetValue(d as CFDictionaryRef, k.as_concrete_TypeRef() as *const c_void);
    (!v.is_null()).then_some(v)
}

/// 注册表里所有外接口（按出现顺序把显示控制器的信息配给紧跟着的 DCPAVServiceProxy）
fn scan(api: &Api) -> Vec<Port> {
    let mut out = Vec::new();
    unsafe {
        let root = IORegistryGetRootEntry(0);
        let mut it: IoObject = 0;
        if IORegistryEntryCreateIterator(root, c"IOService".as_ptr(), 1, &mut it) != 0 {
            IOObjectRelease(root);
            return out;
        }
        let (mut edid_uuid, mut name, mut serial, mut downstream) = (String::new(), String::new(), 0i64, String::new());
        loop {
            let e = IOIteratorNext(it);
            if e == 0 {
                break;
            }
            let mut buf = [0 as c_char; 128];
            if IORegistryEntryGetName(e, buf.as_mut_ptr()) == 0 {
                let n = std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy();
                if n == "AppleCLCD2" || n == "IOMobileFramebufferShim" {
                    edid_uuid = prop(e, "EDID UUID").map(|v| {
                        let s = cf_string(v).unwrap_or_default();
                        CFRelease(v);
                        s
                    }).unwrap_or_default();
                    (name, serial) = (String::new(), 0);
                    if let Some(a) = prop(e, "DisplayAttributes") {
                        if let Some(p) = dict_get(a, "ProductAttributes") {
                            name = dict_get(p, "ProductName").and_then(|v| cf_string(v)).unwrap_or_default();
                            serial = dict_get(p, "SerialNumber").and_then(|v| cf_i64(v)).unwrap_or(0);
                        }
                        CFRelease(a);
                    }
                    downstream = prop(e, "Transport").map(|t| {
                        let s = dict_get(t, "Downstream").and_then(|v| cf_string(v)).unwrap_or_default();
                        CFRelease(t);
                        s
                    }).unwrap_or_default();
                } else if n == "DCPAVServiceProxy" {
                    let external = prop(e, "Location").is_some_and(|v| {
                        let s = cf_string(v);
                        CFRelease(v);
                        s.as_deref() == Some("External")
                    });
                    if external {
                        let svc = (api.create)(kCFAllocatorDefault, e);
                        if !svc.is_null() {
                            out.push(Port { edid_uuid: edid_uuid.clone(), name: name.clone(), serial, downstream: downstream.clone(), svc });
                        }
                    }
                }
            }
            IOObjectRelease(e);
        }
        IOObjectRelease(it);
        IOObjectRelease(root);
    }
    out
}

/// 这块屏和这个外接口有多像（EDID UUID 的前几段就是厂商号、产品号）
fn score(display: u32, name: &str, p: &Port) -> u32 {
    let (vendor, model, serial) = unsafe { (CGDisplayVendorNumber(display), CGDisplayModelNumber(display), CGDisplaySerialNumber(display)) };
    let u = p.edid_uuid.to_uppercase();
    let mut s = 0;
    if vendor != 0 && u.get(0..4) == Some(format!("{:04X}", vendor & 0xFFFF).as_str()) {
        s += 2;
    }
    if model != 0 && u.get(4..8) == Some(format!("{:02X}{:02X}", model & 0xFF, (model >> 8) & 0xFF).as_str()) {
        s += 2;
    }
    if !p.name.is_empty() && p.name.eq_ignore_ascii_case(name) {
        s += 1;
    }
    if serial != 0 && p.serial == serial as i64 {
        s += 1;
    }
    s
}

/// 把外接口配给屏：分高的先配，一个口只配一块屏。只有一块外接屏、一个外接口时直接配
fn match_ports(displays: &[(u32, String)], ports: Vec<Port>) -> Vec<(u32, Port)> {
    let ext: Vec<&(u32, String)> = displays.iter().filter(|(d, _)| unsafe { CGDisplayIsBuiltin(*d) } == 0).collect();
    let mut cand: Vec<(u32, u32, usize)> = Vec::new();
    for (d, n) in &ext {
        for (i, p) in ports.iter().enumerate() {
            let s = score(*d, n, p);
            if s >= 3 || (ext.len() == 1 && ports.len() == 1) {
                cand.push((s, *d, i));
            }
        }
    }
    cand.sort_by_key(|c| std::cmp::Reverse(c.0));
    let (mut used_d, mut used_p) = (Vec::new(), Vec::new());
    for (_, d, i) in cand {
        if !used_d.contains(&d) && !used_p.contains(&i) {
            used_d.push(d);
            used_p.push(i);
        }
    }
    let mut out = Vec::new();
    for (i, p) in ports.into_iter().enumerate() {
        match used_p.iter().position(|&x| x == i) {
            Some(k) => out.push((used_d[k], p)),
            None => unsafe { CFRelease(p.svc) },
        }
    }
    out
}

fn with_port<T>(id: &str, f: impl FnOnce(&Api, &Port) -> Option<T>) -> Option<T> {
    let api = api()?;
    let d: u32 = id.parse().ok()?;
    let mut m = MAP.lock().ok()?;
    let stale = STALE.swap(false, std::sync::atomic::Ordering::AcqRel);
    if stale || m.as_ref().is_none_or(|m| m.at.elapsed() > Duration::from_secs(30)) {
        let displays = displays_with_names();
        *m = Some(Map { at: Instant::now(), ports: match_ports(&displays, scan(api)) });
    }
    let port = m.as_ref()?.ports.iter().find(|(x, _)| *x == d).map(|(_, p)| p)?;
    f(api, port)
}

fn displays_with_names() -> Vec<(u32, String)> {
    super::macos::list_displays().into_iter().filter_map(|d| Some((d.id.parse().ok()?, d.name))).collect()
}

/// 有没有能读的外接口（Apple 芯片、系统里找得到那几个函数）
pub fn available() -> bool {
    api().is_some() && cfg!(target_arch = "aarch64")
}

const CHIP: u32 = 0x37;
const DATA: u32 = 0x51;

fn xor(seed: u8, b: &[u8]) -> u8 {
    b.iter().fold(seed, |a, x| a ^ x)
}

/// 读一个 VCP 值：(当前值, 最大值)
pub fn read_vcp(id: &str, vcp: u8) -> Option<(u16, u16)> {
    with_port(id, |api, p| unsafe {
        let _bus = BUS.lock().ok()?;
        let mut req = [0x82, 0x01, vcp, 0];
        req[3] = xor(0x6E, &req[..3]);
        for _ in 0..3 {
            for _ in 0..2 {
                std::thread::sleep(Duration::from_millis(10));
                (api.write)(p.svc, CHIP, DATA, req.as_mut_ptr(), req.len() as u32);
            }
            std::thread::sleep(Duration::from_millis(50));
            let mut r = [0u8; 11];
            if (api.read)(p.svc, CHIP, 0, r.as_mut_ptr(), r.len() as u32) == 0 && xor(0x50, &r[..10]) == r[10] && r[2] == 0x02 && r[3] == 0 && r[4] == vcp {
                return Some((u16::from_be_bytes([r[8], r[9]]), u16::from_be_bytes([r[6], r[7]])));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    })
}

pub fn write_vcp(id: &str, vcp: u8, value: u16) -> bool {
    with_port(id, |api, p| unsafe {
        let _bus = BUS.lock().ok()?;
        let [hi, lo] = value.to_be_bytes();
        let mut req = [0x84, 0x03, vcp, hi, lo, 0];
        req[5] = xor(0x6E ^ 0x51, &req[..5]);
        let mut ok = false;
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(10));
            ok |= (api.write)(p.svc, CHIP, DATA, req.as_mut_ptr(), req.len() as u32) == 0;
        }
        ok.then_some(())
    })
    .is_some()
}

// —— 亮度 ——

/// 内屏和苹果自己的显示器不走 DDC，走系统「显示器」设置用的 DisplayServices（没公开，运行时找，找不到就只用 DDC）
struct Lights {
    can: unsafe extern "C" fn(u32) -> bool,
    get: unsafe extern "C" fn(u32, *mut f32) -> i32,
    set: unsafe extern "C" fn(u32, f32) -> i32,
}

fn lights(d: u32) -> Option<&'static Lights> {
    static L: OnceLock<Option<Lights>> = OnceLock::new();
    let l = L.get_or_init(|| unsafe {
        let h = dlopen(c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices".as_ptr(), 1);
        if h.is_null() {
            return None;
        }
        let f = |n: &std::ffi::CStr| {
            let p = dlsym(h, n.as_ptr());
            (!p.is_null()).then_some(p)
        };
        Some(Lights {
            can: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> bool>(f(c"DisplayServicesCanChangeBrightness")?),
            get: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, *mut f32) -> i32>(f(c"DisplayServicesGetBrightness")?),
            set: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, f32) -> i32>(f(c"DisplayServicesSetBrightness")?),
        })
    });
    l.as_ref().filter(|l| unsafe { (l.can)(d) })
}

/// 系统接口的 0..1 换成 0..1000
pub fn brightness(id: &str) -> Option<u16> {
    let d: u32 = id.parse().ok()?;
    if let Some(l) = lights(d) {
        let mut v = 0f32;
        return (unsafe { (l.get)(d, &mut v) } == 0).then(|| (v.clamp(0.0, 1.0) * 1000.0).round() as u16);
    }
    read_vcp(id, 0x10).map(|(cur, _)| cur)
}

pub fn set_brightness(id: &str, level: u16) -> bool {
    let Ok(d) = id.parse::<u32>() else { return false };
    if let Some(l) = lights(d) {
        return unsafe { (l.set)(d, level as f32 / 1000.0) } == 0;
    }
    write_vcp(id, 0x10, level)
}

/// 读显示器的 DDC/CI 能力字符串（分段读，每段最多 32 字节，一两秒）。读不全返回 None
pub fn capabilities(id: &str) -> Option<String> {
    with_port(id, |api, p| unsafe {
        let _bus = BUS.lock().ok()?;
        let mut out: Vec<u8> = Vec::new();
        let mut offset: u16 = 0;
        for _ in 0..64 {
            let [oh, ol] = offset.to_be_bytes();
            let mut req = [0x83, 0xF3, oh, ol, 0];
            req[4] = xor(0x6E ^ 0x51, &req[..4]);
            let mut got: Option<Vec<u8>> = None;
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(10));
                (api.write)(p.svc, CHIP, DATA, req.as_mut_ptr(), req.len() as u32);
                std::thread::sleep(Duration::from_millis(60));
                let mut r = [0u8; 40];
                if (api.read)(p.svc, CHIP, 0, r.as_mut_ptr(), r.len() as u32) != 0 {
                    continue;
                }
                let len = (r[1] & 0x7F) as usize;
                if r[2] != 0xE3 || len < 3 || len + 3 > r.len() || xor(0x50, &r[..2 + len]) != r[2 + len] || u16::from_be_bytes([r[3], r[4]]) != offset {
                    continue;
                }
                got = Some(r[5..2 + len].to_vec());
                break;
            }
            let chunk = got?;
            if chunk.is_empty() {
                break;
            }
            offset = offset.saturating_add(chunk.len() as u16);
            out.extend(chunk.into_iter().filter(|&b| b != 0));
        }
        (!out.is_empty()).then(|| String::from_utf8_lossy(&out).into_owned())
    })
}

/// 本机用什么接口接这块屏（注册表里的 Transport.Downstream）
pub fn link(id: &str) -> Option<crate::monitor::Link> {
    use crate::monitor::Link;
    with_port(id, |_, p| match p.downstream.to_uppercase().as_str() {
        "HDMI" => Some(Link::Hdmi),
        "DP" | "DISPLAYPORT" => Some(Link::Dp),
        _ => None,
    })
}

/// 上一次 describe 的结果：读屏线程正拿着 MAP 时直接给这个
static DESC: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 诊断：每块屏配上的外接口。
///
/// 引擎主循环每次 publish 都会调到这里（status 的 monitors.ports）。读屏线程读一次 DDC 要拿着 MAP
/// 几十到六百多毫秒（HDMI 上读不出的屏每次超时 ~318ms、重试两次），以前这里 `MAP.lock()` 会一直等，
/// 主循环跟着卡住，键鼠都晚到（Mac 上每 15 秒卡 0.5~0.65 秒）。现在拿不到锁就用上一次的结果，
/// 也不在这里重新扫描（扫描留给读屏线程）。
pub fn describe() -> Vec<String> {
    let Ok(m) = MAP.try_lock() else {
        return DESC.lock().map(|d| d.clone()).unwrap_or_default();
    };
    let mut out = Vec::new();
    if let Some(m) = m.as_ref() {
        for (d, p) in &m.ports {
            out.push(format!("{d}: {} {} {}", p.name, p.edid_uuid, p.downstream));
        }
    }
    drop(m);
    if let Ok(mut d) = DESC.lock() {
        d.clone_from(&out);
    }
    out
}
