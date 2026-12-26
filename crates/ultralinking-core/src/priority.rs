//! 电脑忙的时候本软件也要轮得到运行：它转发的是键盘和鼠标，晚一点整台电脑就像卡住了。
//! 平时几乎不占处理器，优先一点不会拖慢别的程序。

/// 程序启动时调一次
pub fn raise() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::*;
        let me = GetCurrentProcess();
        // 高于普通、不到「高」：编译、测试把所有核占满时也能马上轮到，又不和系统自己的键鼠、桌面抢
        if SetPriorityClass(me, ABOVE_NORMAL_PRIORITY_CLASS) == 0 {
            log::warn!("提不了优先级：{}", std::io::Error::last_os_error());
        }
        // 没有窗口在前面的程序会被 Windows 放到省电核、降频（EcoQoS）：关掉
        let s = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED, StateMask: 0 };
        if SetProcessInformation(me, ProcessPowerThrottling, &s as *const _ as *const _, std::mem::size_of_val(&s) as u32) == 0 {
            log::info!("关不掉省电降频（老系统没有这一项）：{}", std::io::Error::last_os_error());
        }
    }
    // Mac 会让没有窗口的程序打盹（App Nap）：说明正在做用户等着的事。不影响电脑自己睡眠
    #[cfg(target_os = "macos")]
    {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        let t = NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &NSString::from_str("Forwarding keyboard and mouse"));
        // 一直有效到程序退出
        std::mem::forget(t);
    }
}
