//! Windows 读写屏的亮度：外接屏走 DDC/CI（VCP 0x10），笔记本内屏走 WMI（和系统「显示亮度」滑块同一个接口）。

use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoSetProxyBlanket, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::{IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY};

const VCP_BRIGHTNESS: u8 = 0x10;

pub fn get(id: &str) -> Option<u16> {
    if super::win_display::internal(id) {
        return wmi(|s| props(s, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE", w!("CurrentBrightness"))?.into_iter().find_map(|v| number(&v)));
    }
    (0..3).find_map(|_| super::win_display::get_vcp(id, VCP_BRIGHTNESS))
}

pub fn set(id: &str, level: u16) -> bool {
    if super::win_display::internal(id) {
        return wmi(|s| set_internal(s, level.min(100) as u8)).is_some();
    }
    (0..3).any(|_| super::win_display::set_vcp(id, VCP_BRIGHTNESS, level))
}

fn number(v: &VARIANT) -> Option<u16> {
    u32::try_from(v).ok().map(|n| n as u16)
}

/// 连上 root\wmi 做一件事。在调用的线程里做，慢（几十毫秒）
fn wmi<T>(f: impl FnOnce(&IWbemServices) -> Option<T>) -> Option<T> {
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let r = (|| {
            let l: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let none = BSTR::new();
            let s = l.ConnectServer(&BSTR::from(r"ROOT\WMI"), &none, &none, &none, 0, &none, None).ok()?;
            // 10 = RPC_C_AUTHN_WINNT，0 = RPC_C_AUTHZ_NONE
            CoSetProxyBlanket(&s, 10, 0, PCWSTR::null(), RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE).ok()?;
            f(&s)
        })();
        if init {
            CoUninitialize();
        }
        r
    }
}

/// 查询结果里每一行的这个属性
fn props(s: &IWbemServices, query: &str, name: PCWSTR) -> Option<Vec<VARIANT>> {
    unsafe {
        let rows = s.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None).ok()?;
        CoSetProxyBlanket(&rows, 10, 0, PCWSTR::null(), RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE).ok()?;
        let mut out = Vec::new();
        for _ in 0..16 {
            let mut row: [Option<IWbemClassObject>; 1] = [None];
            let mut n = 0u32;
            if rows.Next(5000, &mut row, &mut n).is_err() || n == 0 {
                break;
            }
            let Some(o) = &row[0] else { break };
            let mut v = VARIANT::default();
            if o.Get(name, 0, &mut v, None, None).is_ok() {
                out.push(v);
            }
        }
        Some(out)
    }
}

fn set_internal(s: &IWbemServices, level: u8) -> Option<()> {
    unsafe {
        let class = BSTR::from("WmiMonitorBrightnessMethods");
        let path = props(s, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE", w!("__PATH"))?.into_iter().find_map(|v| BSTR::try_from(&v).ok())?;
        let mut def = None;
        s.GetObject(&class, Default::default(), None, Some(&mut def), None).ok()?;
        let mut sig = None;
        def?.GetMethod(w!("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut()).ok()?;
        let args = sig?.SpawnInstance(0).ok()?;
        args.Put(w!("Timeout"), 0, &VARIANT::from(0i32), 0).ok()?;
        args.Put(w!("Brightness"), 0, &VARIANT::from(level), 0).ok()?;
        s.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), Default::default(), None, &args, None, None).ok()
    }
}
