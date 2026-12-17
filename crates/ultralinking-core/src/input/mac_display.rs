//! Mac 上把外接屏从桌面上暂时摘掉 / 接回（和 Windows 的摘屏一样）：系统内部接口 CGSConfigureDisplayEnabled，
//! BetterDisplay 的「断开显示器」用的也是它。运行时用 dlsym 找，找不到就和以前一样只挡光标。
//! 只在本次登录内有效（kCGConfigureForSession）：万一没接回来，注销一次就回来了。
//! 摘掉的屏会从系统的屏列表里整个消失，所以摘过哪些记在临时文件里（软件重开也能接回）。
//! 12-17 在 Mac Studio（macOS 27.2.1）上实测：ASUS 停用 5 秒再启用，编号、位置、分辨率、旋转都和原来一样。

use std::ffi::{c_char, c_void};
use std::sync::{Mutex, OnceLock};

type ConfigRef = *mut c_void;
type EnableFn = unsafe extern "C" fn(ConfigRef, u32, bool) -> i32;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGBeginDisplayConfiguration(cfg: *mut ConfigRef) -> i32;
    fn CGCompleteDisplayConfiguration(cfg: ConfigRef, option: u32) -> i32;
    fn CGCancelDisplayConfiguration(cfg: ConfigRef) -> i32;
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, n: *mut u32) -> i32;
    fn CGDisplayIsBuiltin(d: u32) -> u32;
}

extern "C" {
    fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// kCGConfigureForSession
const FOR_SESSION: u32 = 1;

fn enable_fn() -> Option<EnableFn> {
    static F: OnceLock<Option<EnableFn>> = OnceLock::new();
    *F.get_or_init(|| unsafe {
        let mut p = dlsym(dlopen(std::ptr::null(), 1), c"CGSConfigureDisplayEnabled".as_ptr());
        if p.is_null() {
            let h = dlopen(c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(), 1);
            if !h.is_null() {
                p = dlsym(h, c"SLSConfigureDisplayEnabled".as_ptr());
            }
        }
        (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, EnableFn>(p))
    })
}

pub(super) fn available() -> bool {
    enable_fn().is_some()
}

fn active() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    if unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) } != 0 {
        return vec![];
    }
    ids[..n as usize].to_vec()
}

fn configure(ids: &[u32], on: bool) -> Result<(), String> {
    let f = enable_fn().ok_or("no CGSConfigureDisplayEnabled")?;
    unsafe {
        let mut cfg: ConfigRef = std::ptr::null_mut();
        let e = CGBeginDisplayConfiguration(&mut cfg);
        if e != 0 {
            return Err(format!("CGBeginDisplayConfiguration {e}"));
        }
        for &d in ids {
            let e = f(cfg, d, on);
            if e != 0 {
                CGCancelDisplayConfiguration(cfg);
                return Err(format!("CGSConfigureDisplayEnabled({d}, {on}) {e}"));
            }
        }
        let e = CGCompleteDisplayConfiguration(cfg, FOR_SESSION);
        if e != 0 {
            return Err(format!("CGCompleteDisplayConfiguration {e}"));
        }
    }
    Ok(())
}

/// 本软件停用的屏（编号）：临时文件里也记一份（本次登录内有效，和停用本身一样长）
fn store() -> &'static Mutex<Vec<u32>> {
    static S: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()))
}

fn path() -> std::path::PathBuf {
    std::env::temp_dir().join("ultralinking-disabled-displays.json")
}

fn save(v: &[u32]) {
    if let Ok(b) = serde_json::to_vec(v) {
        let _ = std::fs::write(path(), b);
    }
}

/// 停用这些屏。至少留一块在用（Mac Studio 没有自带屏：全停了就什么都看不到），自带屏不停
pub(super) fn detach(ids: &[String]) -> Result<(), String> {
    let now = active();
    let want: Vec<u32> = ids.iter().filter_map(|s| s.parse().ok()).filter(|d| now.contains(d)).filter(|&d| unsafe { CGDisplayIsBuiltin(d) } == 0).collect();
    if want.is_empty() {
        return Ok(());
    }
    if now.iter().all(|d| want.contains(d)) {
        return Err("would leave no display".into());
    }
    let mut s = store().lock().unwrap();
    // 先记下再停：停了以后系统里就找不到它了
    for d in &want {
        if !s.contains(d) {
            s.push(*d);
        }
    }
    save(&s);
    configure(&want, false)
}

/// 接回本软件停用过的所有屏
pub(super) fn restore() -> Result<(), String> {
    let mut s = store().lock().unwrap();
    if s.is_empty() {
        return Ok(());
    }
    let r = configure(&s, true);
    if r.is_ok() {
        s.clear();
        save(&s);
    }
    r
}
