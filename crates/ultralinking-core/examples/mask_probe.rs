//! 在真系统上核对显示器遮罩：遮着时截图和没遮时一样，松开后恢复。CI（.github/workflows/mask.yml）在 Windows 和 Mac 上跑。
//! 用法：mask_probe [遮着停几秒，给别的截图工具用]
#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use ultralinking_core::{input, mask::Want, screen};
    let hold: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let p = input::native();
    let ds = p.displays();
    println!("屏：{:?}", ds.iter().map(|d| (&d.id, d.width, d.height)).collect::<Vec<_>>());
    let failed = Arc::new(std::sync::Mutex::new(None));
    static KEYS: AtomicU32 = AtomicU32::new(0);
    let set = |ids: Vec<String>| {
        let f = failed.clone();
        p.set_mask(
            Want { watch: !ids.is_empty(), ids },
            Box::new(|| {
                KEYS.fetch_add(1, Ordering::Relaxed);
            }),
            Arc::new(move |why| *f.lock().unwrap() = Some(why)),
        );
        std::thread::sleep(Duration::from_millis(1500));
    };
    let shots = || -> Vec<(&'static str, f64)> {
        let mut v = Vec::new();
        if let Ok(s) = screen::native().capture(&ds[0], None, 640, 640) {
            v.push(("软件自己的画面", mean(&s.px)));
        }
        os::shots(&mut v);
        v
    };
    let mut bad = false;
    let mut check = |ok: bool, what: String| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        bad |= !ok;
    };
    let before = shots();
    println!("遮之前 {before:?}");
    check(before.iter().any(|s| s.1 > 20.0), "遮之前画面不是黑的".into());
    set(ds.iter().map(|d| d.id.clone()).collect());
    let why = *failed.lock().unwrap();
    check(why.is_none(), format!("遮上了 {why:?}"));
    let during = shots();
    println!("遮着时 {during:?}");
    for (a, b) in before.iter().zip(&during) {
        check((a.1 - b.1).abs() < 6.0, format!("{}：遮着时截到的和没遮一样（{:.1} → {:.1}）", a.0, a.1, b.1));
    }
    os::covering(&mut check, &ds);
    if hold > 0 {
        println!("HOLD");
        std::thread::sleep(Duration::from_secs(hold));
    }
    os::fake_shift_esc();
    std::thread::sleep(Duration::from_millis(300));
    check(KEYS.load(Ordering::Relaxed) == 0, "合成的 Shift+Esc 不关遮罩".into());
    set(vec![]);
    os::timed(&mut check);
    let after = shots();
    println!("露出后 {after:?}");
    os::lifted(&mut check, &ds);
    std::process::exit(bad as i32);


    #[cfg(windows)]
    mod os {
        use ultralinking_core::geometry::Display;
        use windows_sys::Win32::Graphics::Gdi::*;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;

        pub fn gdi() -> f64 {
            unsafe {
                let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
                let s = GetDC(std::ptr::null_mut());
                let m = CreateCompatibleDC(s);
                let b = CreateCompatibleBitmap(s, w, h);
                let old = SelectObject(m, b);
                BitBlt(m, 0, 0, w, h, s, 0, 0, SRCCOPY | CAPTUREBLT);
                SelectObject(m, old);
                let mut bi: BITMAPINFO = std::mem::zeroed();
                bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..std::mem::zeroed() };
                let mut px = vec![0u8; (w * h * 4) as usize];
                GetDIBits(m, b, 0, h as u32, px.as_mut_ptr() as _, &mut bi, DIB_RGB_COLORS);
                DeleteObject(b);
                DeleteDC(m);
                ReleaseDC(std::ptr::null_mut(), s);
                crate::mean(&px)
            }
        }
        pub fn shots(v: &mut Vec<(&'static str, f64)>) {
            v.push(("BitBlt 截图", gdi()));
        }
        fn window() -> windows_sys::Win32::Foundation::HWND {
            let c: Vec<u16> = "UltraLinkingMask\0".encode_utf16().collect();
            unsafe { FindWindowW(c.as_ptr(), std::ptr::null()) }
        }
        /// 临时取消「不进截图」：这时截到的应该是黑的，证明它真的盖住了整块屏
        pub fn covering(check: &mut dyn FnMut(bool, String), ds: &[Display]) {
            unsafe {
                let h = window();
                check(!h.is_null() && IsWindowVisible(h) != 0, "遮罩窗口在".into());
                SetWindowDisplayAffinity(h, 0);
                std::thread::sleep(std::time::Duration::from_millis(500));
                let m = gdi();
                check(m < 1.0, format!("取消「不进截图」后截到的是黑的（{m:.1}），说明整块屏都盖住了"));
                if m >= 0.1 {
                    // 谁压在遮罩上面
                    let mut w = GetWindow(h, GW_HWNDPREV);
                    while !w.is_null() {
                        if IsWindowVisible(w) != 0 {
                            let mut c = [0u16; 128];
                            let n = GetClassNameW(w, c.as_mut_ptr(), 128).max(0) as usize;
                            let mut r = std::mem::zeroed();
                            GetWindowRect(w, &mut r);
                            println!("info 在遮罩上面：{} {},{} {}x{}", String::from_utf16_lossy(&c[..n]), r.left, r.top, r.right - r.left, r.bottom - r.top);
                        }
                        w = GetWindow(w, GW_HWNDPREV);
                    }
                }
                SetWindowDisplayAffinity(h, 0x11);
                std::thread::sleep(std::time::Duration::from_millis(500));
                let (x, y) = (ds[0].x + ds[0].width as i32 / 2, ds[0].y + ds[0].height as i32 / 2);
                let under = WindowFromPoint(windows_sys::Win32::Foundation::POINT { x, y });
                check(under != h && !under.is_null(), "点击穿过遮罩到下面的窗口".into());
                check(GetForegroundWindow() != h, "不抢焦点".into());
                let mut ci: CURSORINFO = std::mem::zeroed();
                ci.cbSize = std::mem::size_of::<CURSORINFO>() as u32;
                GetCursorInfo(&mut ci);
                println!("info 光标标志 {}（1 = 显示着，0 = 藏了，2 = 触屏时不显示）", ci.flags);
            }
        }
        /// 收到「露出」到窗口没了要多久
        pub fn timed(check: &mut dyn FnMut(bool, String)) {
            let t = std::time::Instant::now();
            while !window().is_null() && t.elapsed().as_secs() < 5 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let ms = t.elapsed().as_millis();
            check(ms < 200, format!("{ms} ms 露出来"));
        }
        pub fn lifted(check: &mut dyn FnMut(bool, String), _: &[Display]) {
            check(window().is_null(), "遮罩窗口没了".into());
        }
        pub fn fake_shift_esc() {
            let k = |vk: u16, up: bool| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { 0 }, time: 0, dwExtraInfo: 0 } } };
            let v = [k(0x10, false), k(0x1B, false), k(0x1B, true), k(0x10, true)];
            unsafe { SendInput(4, v.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        }
    }

    #[cfg(target_os = "macos")]
    mod os {
        use ultralinking_core::geometry::Display;
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGGetDisplayTransferByTable(d: u32, cap: u32, r: *mut f32, g: *mut f32, b: *mut f32, n: *mut u32) -> i32;
        }
        /// 系统自带的截图命令（走 ScreenCaptureKit，和 AI 助手看屏同一条路）
        pub fn shots(v: &mut Vec<(&'static str, f64)>) {
            let f = std::env::temp_dir().join("mask-probe.png");
            let _ = std::fs::remove_file(&f);
            let _ = std::process::Command::new("screencapture").args(["-x", "-m"]).arg(&f).status();
            let Ok(file) = std::fs::File::open(&f) else { return println!("info screencapture 没出图（没权限）") };
            let mut d = png::Decoder::new(std::io::BufReader::new(file));
            d.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
            let mut r = d.read_info().unwrap();
            let mut px = vec![0u8; r.output_buffer_size().unwrap()];
            r.next_frame(&mut px).unwrap();
            v.push(("系统截图", crate::mean(&px)));
        }
        fn top(d: &Display) -> f32 {
            let (mut r, mut g, mut b, mut n) = ([9f32; 1024], [9f32; 1024], [9f32; 1024], 0u32);
            unsafe { CGGetDisplayTransferByTable(d.id.parse().unwrap(), 1024, r.as_mut_ptr(), g.as_mut_ptr(), b.as_mut_ptr(), &mut n) };
            r[..n as usize].iter().chain(&g[..n as usize]).chain(&b[..n as usize]).fold(0.0, |a, b| f32::max(a, *b))
        }
        pub fn covering(check: &mut dyn FnMut(bool, String), ds: &[Display]) {
            check(top(&ds[0]) < 0.001, format!("伽马表归零了（最亮 {}）", top(&ds[0])));
        }
        pub fn timed(_: &mut dyn FnMut(bool, String)) {}
        pub fn lifted(check: &mut dyn FnMut(bool, String), ds: &[Display]) {
            check(top(&ds[0]) > 0.9, format!("伽马表恢复了（最亮 {}）", top(&ds[0])));
        }
        pub fn fake_shift_esc() {
            let _ = std::process::Command::new("osascript").args(["-e", "tell application \"System Events\" to key code 53 using shift down"]).status();
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn mean(px: &[u8]) -> f64 {
    let n = px.chunks_exact(4).count().max(1) as f64;
    px.chunks_exact(4).map(|c| c[0] as f64 + c[1] as f64 + c[2] as f64).sum::<f64>() / n / 3.0
}
