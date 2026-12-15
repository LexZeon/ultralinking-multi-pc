//! 保持唤醒、锁屏（系统接口）。规则在引擎里（engine_power.rs）：
//! 协同开着、你正在用其中任意一台时，其他相连的电脑不睡眠、不关显示器、不因闲置锁屏；
//! 可选「一起锁屏」：你锁上一台，其他几台跟着锁。
//!
//! 只拦「闲置」：用户自己点睡眠、合盖、按锁屏键照常生效，系统不受影响。
//! Windows 用电源请求（PowerCreateRequest，`powercfg /requests` 里看得到），
//! Mac 用电源断言（IOPMAssertion，`pmset -g assertions` 里看得到）。
//! 程序退出（包括崩溃）系统自动收回，不改任何系统设置。

/// 拿着时：系统不因闲置关显示器、睡眠（随之也不因闲置锁屏）。丢掉就放开
pub struct Awake {
    #[cfg(windows)]
    h: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(target_os = "macos")]
    id: u32,
}

// 句柄只在 Drop 里用一次
unsafe impl Send for Awake {}
unsafe impl Sync for Awake {}

#[cfg(any(windows, target_os = "macos"))]
const REASON: &str = "UltraLinking Multi PC: you are using another computer linked to this one";

#[cfg(windows)]
pub fn keep_awake() -> Option<Awake> {
    use windows_sys::Win32::System::Power::*;
    use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
    unsafe {
        // 系统在创建请求时复制原因字符串
        let mut reason: Vec<u16> = REASON.encode_utf16().chain(Some(0)).collect();
        let ctx = REASON_CONTEXT { Version: 0, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: reason.as_mut_ptr() } };
        let h = PowerCreateRequest(&ctx);
        if h.is_null() || h == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            log::warn!("保持唤醒：PowerCreateRequest 失败");
            return None;
        }
        let a = PowerSetRequest(h, PowerRequestDisplayRequired);
        let b = PowerSetRequest(h, PowerRequestSystemRequired);
        if a == 0 && b == 0 {
            windows_sys::Win32::Foundation::CloseHandle(h);
            log::warn!("保持唤醒：PowerSetRequest 失败");
            return None;
        }
        Some(Awake { h })
    }
}

#[cfg(target_os = "macos")]
pub fn keep_awake() -> Option<Awake> {
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    let ty = CFString::from_static_string("PreventUserIdleDisplaySleep");
    let name = CFString::new(REASON);
    let mut id = 0u32;
    let r = unsafe { mac::IOPMAssertionCreateWithName(ty.as_concrete_TypeRef(), 255, name.as_concrete_TypeRef(), &mut id) };
    if r != 0 {
        log::warn!("保持唤醒：IOPMAssertionCreateWithName 失败 {r:#x}");
        return None;
    }
    Some(Awake { id })
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn keep_awake() -> Option<Awake> {
    None
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::*;
            PowerClearRequest(self.h, PowerRequestDisplayRequired);
            PowerClearRequest(self.h, PowerRequestSystemRequired);
            windows_sys::Win32::Foundation::CloseHandle(self.h);
        }
        #[cfg(target_os = "macos")]
        unsafe {
            mac::IOPMAssertionRelease(self.id);
        }
    }
}

/// 距离本机最后一次键盘鼠标操作多少毫秒（含被别的电脑注入的键鼠）。不知道时 None
#[cfg(windows)]
pub fn idle_ms() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    unsafe {
        let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if GetLastInputInfo(&mut li) == 0 {
            return None;
        }
        Some(GetTickCount().wrapping_sub(li.dwTime) as u64)
    }
}

#[cfg(target_os = "macos")]
pub fn idle_ms() -> Option<u64> {
    // kCGEventSourceStateHIDSystemState = 1，kCGAnyInputEventType = ~0
    let s = unsafe { mac::CGEventSourceSecondsSinceLastEventType(1, u32::MAX) };
    (s.is_finite() && s >= 0.0).then(|| (s * 1000.0) as u64)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn idle_ms() -> Option<u64> {
    None
}

/// 本机现在是不是锁着屏
#[cfg(windows)]
pub fn locked() -> bool {
    use windows_sys::Win32::System::RemoteDesktop::*;
    unsafe {
        let mut buf: windows_sys::core::PWSTR = std::ptr::null_mut();
        let mut n = 0u32;
        if WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut n) == 0 || buf.is_null() {
            return false;
        }
        let info = &*(buf as *const WTSINFOEXW);
        // Windows 10 起 LOCK = 0、UNLOCK = 1（Windows 7 是反的，不支持）
        let locked = info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK;
        WTSFreeMemory(buf as _);
        locked
    }
}

#[cfg(target_os = "macos")]
pub fn locked() -> bool {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;
    unsafe {
        let d = mac::CGSessionCopyCurrentDictionary();
        if d.is_null() {
            return false;
        }
        let d: CFDictionary<CFString, CFType> = CFDictionary::wrap_under_create_rule(d);
        d.find(CFString::from_static_string("CGSSessionScreenIsLocked")).and_then(|v| v.downcast::<CFBoolean>()).map(bool::from).unwrap_or(false)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn locked() -> bool {
    false
}

/// 立刻锁屏（和按 Win+L / ⌃⌘Q 一样）
#[cfg(windows)]
pub fn lock_now() -> bool {
    unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() != 0 }
}

#[cfg(target_os = "macos")]
pub fn lock_now() -> bool {
    // ⌃⌘Q 用的就是它（login.framework 的 SACLockScreenImmediate）
    unsafe {
        let h = mac::dlopen(c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login".as_ptr(), 1);
        if h.is_null() {
            log::warn!("锁屏：打不开 login.framework");
            return false;
        }
        let f = mac::dlsym(h, c"SACLockScreenImmediate".as_ptr());
        if f.is_null() {
            log::warn!("锁屏：找不到 SACLockScreenImmediate");
            return false;
        }
        let f: extern "C" fn() -> i32 = std::mem::transmute(f);
        f() == 0
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn lock_now() -> bool {
    false
}

#[cfg(target_os = "macos")]
mod mac {
    use core_foundation::dictionary::CFDictionaryRef;
    use core_foundation::string::CFStringRef;
    use std::ffi::{c_char, c_void};

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        pub fn IOPMAssertionCreateWithName(ty: CFStringRef, level: u32, name: CFStringRef, id: *mut u32) -> i32;
        pub fn IOPMAssertionRelease(id: u32) -> i32;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        pub fn CGEventSourceSecondsSinceLastEventType(state: i32, ty: u32) -> f64;
        pub fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    }
    extern "C" {
        pub fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        pub fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void;
    }
}
