//! 在真系统上核对拖放传文件用的系统拖放：马上取消、开始后取消都干净收尾；本机的原文件放回原文件夹不会多出一份；
//! 收来的副本放进文件夹会多出一份。CI（.github/workflows/drag.yml）在 Windows 和 Mac 上跑。
//! 用法：drag_check <文件夹>，这个文件夹的窗口要已经打开，盖住 (150,150)-(850,650)；里面只有 note.txt
#[cfg(not(any(windows, target_os = "macos")))]
fn main() {}

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let app = NSApplication::sharedApplication(objc2::MainThreadMarker::new().unwrap());
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        std::thread::spawn(|| std::process::exit(run() as i32));
        app.run();
    }
    #[cfg(windows)]
    std::process::exit(run() as i32);
}

/// 返回 true = 有没过的
#[cfg(any(windows, target_os = "macos"))]
fn run() -> bool {
    use std::sync::mpsc;
    use std::time::Duration;
    use ultralinking_core::input;
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("文件夹"));
    let file = dir.join("note.txt");
    let p = input::native();
    let ms = |n| std::thread::sleep(Duration::from_millis(n));
    let list = || {
        let mut v: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| !n.starts_with('.') && n != "desktop.ini").collect();
        v.sort();
        v
    };
    let mut bad = false;
    let mut check = |ok: bool, what: String| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        bad |= !ok;
    };
    // 从 (60, 400) 发起，返回「结束了」的通知
    let start = |file: &std::path::Path, native: bool| {
        let (x, y) = (60, 400);
        p.inject_move(x, y, 0, 0, 0);
        ms(200);
        let (tx, rx) = mpsc::channel();
        let ok = p.drag_source(vec![file.to_path_buf()], x, y, native, Box::new(move |d| { let _ = tx.send(d); }));
        p.drag_press(x, y);
        (ok, rx)
    };
    let drop_in_folder = |file: &std::path::Path, native: bool| {
        let (ok, rx) = start(file, native);
        ms(400);
        for i in 0..=20 {
            let (x, y) = (60 + i * 32, 400 + i * 7);
            p.inject_move(x, y, 32, 7, 1);
            ms(40);
        }
        ms(800);
        p.inject_button(0, false, 700, 540);
        ms(3000);
        for w in windows() {
            println!("info 放下 3 秒后开着的窗口：{w}");
        }
        let r = rx.recv_timeout(Duration::from_secs(5));
        println!("info {}", std::mem::take(&mut *input::DRAG_NOTE.lock().unwrap()));
        ms(2500);
        (ok, r)
    };
    for (what, wait) in [("刚按下就取消", 0), ("等 20 毫秒取消", 20), ("开始之后取消", 600), ("刚按下就取消（再来一次）", 0)] {
        let (ok, rx) = start(&file, true);
        ms(wait);
        p.drag_cancel();
        let r = rx.recv_timeout(Duration::from_secs(3));
        check(ok && r == Ok(false), format!("{what}：结束了，没放下（{r:?}）"));
        ms(300);
        check(!left_down(&*p), format!("{what}：左键放开了"));
        check(list() == ["note.txt"], format!("{what}：文件夹没变 {:?}", list()));
    }
    let (ok, r) = drop_in_folder(&file, true);
    check(ok && r.is_ok(), format!("本机原文件放回原文件夹：拖放结束了（{r:?}）"));
    check(list() == ["note.txt"], format!("本机原文件放回原文件夹：没有多出一份 {:?}", list()));
    let (ok, r) = drop_in_folder(&file, false);
    check(ok && r == Ok(true), format!("副本放进文件夹：放下了（{r:?}）"));
    check(list().len() == 2, format!("副本放进文件夹：多出一份，说明上面那次真的放在了文件夹里 {:?}", list()));
    let other = dir.with_file_name("dragtest-other");
    std::fs::create_dir_all(&other).unwrap();
    let moved = other.join("moved.txt");
    std::fs::write(&moved, b"moved").unwrap();
    let (ok, r) = drop_in_folder(&moved, true);
    // 移动由资源管理器自己做完时，系统报的结果是「无」，看不出放没放下；看文件
    check(ok && r.is_ok(), format!("本机别的文件夹里的文件放进来：拖放结束了（{r:?}）"));
    check(dir.join("moved.txt").exists() && !moved.exists(), format!("本机别的文件夹里的文件放进来：是移动，和平常一样 {:?}", list()));
    bad
}

/// 看得见的窗口和里面的字（弹了对话框就看得出来）
#[cfg(windows)]
fn windows() -> Vec<String> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> i32 {
        let v = &mut *(l as *mut Vec<String>);
        if IsWindowVisible(h) != 0 {
            let (mut c, mut t) = ([0u16; 128], [0u16; 256]);
            let (n, m) = (GetClassNameW(h, c.as_mut_ptr(), 128).max(0) as usize, GetWindowTextW(h, t.as_mut_ptr(), 256).max(0) as usize);
            if m > 0 {
                v.push(format!("{} {}", String::from_utf16_lossy(&c[..n]), String::from_utf16_lossy(&t[..m])));
            }
        }
        1
    }
    let mut v: Vec<String> = Vec::new();
    unsafe { EnumWindows(Some(each), &mut v as *mut _ as LPARAM) };
    v
}

#[cfg(target_os = "macos")]
fn windows() -> Vec<String> {
    vec![]
}

#[cfg(windows)]
fn left_down(p: &dyn ultralinking_core::input::Platform) -> bool {
    p.button_down(0) == Some(true)
}

#[cfg(target_os = "macos")]
fn left_down(_: &dyn ultralinking_core::input::Platform) -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    }
    unsafe { CGEventSourceButtonState(0, 0) }
}
