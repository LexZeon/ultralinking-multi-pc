//! Wi-Fi 低延迟（Windows）：协同开着、有电脑连着时，让无线网卡
//! 1. 进入「媒体流模式」（少省电、少把包攒着一起发）；
//! 2. 暂停后台扫描（Windows 每隔一阵扫一遍附近的 Wi-Fi，扫描时要离开当前频道几十到上百毫秒，鼠标就会顿一下）。
//! 两项都只在本程序拿着句柄时有效，关掉协同、退出程序（包括崩溃）系统自动恢复，不改任何系统设置。
//! 别的系统什么都不做。

pub struct LowLatency {
    #[cfg(windows)]
    h: windows_sys::Win32::Foundation::HANDLE,
    /// 设上了几块无线网卡
    pub interfaces: u32,
}

// 句柄只在 Drop 里用一次
unsafe impl Send for LowLatency {}

#[cfg(windows)]
pub fn low_latency() -> Option<LowLatency> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::NetworkManagement::WiFi::*;
    unsafe {
        let (mut ver, mut h): (u32, HANDLE) = (0, std::ptr::null_mut());
        if WlanOpenHandle(2, std::ptr::null(), &mut ver, &mut h) != 0 {
            return None;
        }
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(h, std::ptr::null(), &mut list) != 0 || list.is_null() {
            WlanCloseHandle(h, std::ptr::null());
            return None;
        }
        let n = (*list).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), n);
        let mut ok = 0;
        for i in items {
            let (on, off): (i32, i32) = (1, 0);
            let sz = std::mem::size_of::<i32>() as u32;
            let a = WlanSetInterface(h, &i.InterfaceGuid, wlan_intf_opcode_media_streaming_mode, sz, &on as *const i32 as _, std::ptr::null());
            let b = WlanSetInterface(h, &i.InterfaceGuid, wlan_intf_opcode_background_scan_enabled, sz, &off as *const i32 as _, std::ptr::null());
            log::info!("Wi-Fi 低延迟：媒体流模式 {a}，暂停后台扫描 {b}（0 = 成功）");
            if a == 0 || b == 0 {
                ok += 1;
            }
        }
        WlanFreeMemory(list as _);
        if ok == 0 {
            WlanCloseHandle(h, std::ptr::null());
            return None;
        }
        Some(LowLatency { h, interfaces: ok })
    }
}

#[cfg(not(windows))]
pub fn low_latency() -> Option<LowLatency> {
    None
}

impl Drop for LowLatency {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::NetworkManagement::WiFi::WlanCloseHandle(self.h, std::ptr::null());
        }
    }
}
