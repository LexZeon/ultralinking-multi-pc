//! Windows 上拖放传文件的两件事，都用系统自己的 OLE 拖放：
//!
//! - 挡板（drag_probe）：光标拖着东西离开本机屏边时，在光标下放一个几乎透明的小窗口，注册成拖放目标。
//!   系统的拖放一进来就读出拖的是哪些文件（CF_HDROP），然后在它上面放开左键：它不接收，
//!   所以那次拖放安全结束，文件不会被放进光标下面的某个文件夹或程序里。
//! - 发起（drag_source）：在光标下放一个小窗口，左键按在它上面时用 SHDoDragDrop 发起一次真正的系统拖放，
//!   拖着收件夹里的文件（收来的副本只许复制，本机自己的原文件和本机直接拖一样）。松手落在哪、交给哪个程序，全由系统决定。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use windows::core::{implement, Ref, Result as WinResult, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINTL, WPARAM};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{IDropSource, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{BHID_DataObject, DragQueryFileW, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, PostQuitMessage, PostThreadMessageW, RegisterClassW, SetLayeredWindowAttributes, SetTimer, ShowWindow, TranslateMessage,
    LWA_ALPHA, MSG, SW_HIDE, SW_SHOWNOACTIVATE, WM_LBUTTONDOWN, WM_QUIT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const SIZE: i32 = 48;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn class(name: &str, proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT) -> Vec<u16> {
    let n = wide(name);
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst.into(), lpszClassName: PCWSTR(n.as_ptr()), ..Default::default() };
    RegisterClassW(&wc); // 已经注册过时失败，没关系
    n
}

/// 几乎透明（不是全透明：全透明的分层窗口接不到鼠标和拖放）、置顶、不抢焦点的小窗口
unsafe fn small_window(cls: &[u16], x: i32, y: i32) -> Option<HWND> {
    let hinst = GetModuleHandleW(None).ok()?;
    let h = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        PCWSTR(cls.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        x - SIZE / 2,
        y - SIZE / 2,
        SIZE,
        SIZE,
        None,
        None,
        Some(hinst.into()),
        None,
    )
    .ok()?;
    let _ = SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA);
    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
    Some(h)
}

unsafe extern "system" fn plain_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

// —— 挡板 ——

#[implement(IDropTarget)]
struct Shield {
    entered: mpsc::Sender<Vec<PathBuf>>,
    dropped: mpsc::Sender<()>,
}

fn hdrop_paths(obj: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    let mut out = Vec::new();
    unsafe {
        let Ok(mut med) = obj.GetData(&fmt) else { return out };
        let h = HDROP(med.u.hGlobal.0);
        let n = DragQueryFileW(h, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(h, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(h, i, Some(&mut buf)) as usize;
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
        }
        ReleaseStgMedium(&mut med);
    }
    out
}

impl IDropTarget_Impl for Shield_Impl {
    fn DragEnter(&self, obj: Ref<IDataObject>, _k: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> WinResult<()> {
        let paths = obj.as_ref().map(hdrop_paths).unwrap_or_default();
        let _ = self.entered.send(paths);
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }
    fn DragOver(&self, _k: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> WinResult<()> {
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }
    fn DragLeave(&self) -> WinResult<()> {
        // 拒收的挡板上松开时系统调的是 DragLeave，不是 Drop：一样算结束，探测不用干等
        let _ = self.dropped.send(());
        Ok(())
    }
    fn Drop(&self, _obj: Ref<IDataObject>, _k: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> WinResult<()> {
        unsafe { *effect = DROPEFFECT_NONE };
        let _ = self.dropped.send(());
        Ok(())
    }
}

/// 在 (x, y) 放挡板。nudge：让系统的拖放重新看一眼光标下是谁（挪一下光标）；release：放开左键
pub fn probe(x: i32, y: i32, nudge: &dyn Fn(), release: &dyn Fn()) -> Option<Vec<PathBuf>> {
    let (ready_tx, ready_rx) = mpsc::channel::<u32>();
    let (ent_tx, ent_rx) = mpsc::channel();
    let (drop_tx, drop_rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = OleInitialize(None);
        let cls = class("ULPCDragShield", plain_proc);
        let Some(h) = small_window(&cls, x, y) else {
            let _ = ready_tx.send(0);
            return;
        };
        let target: IDropTarget = Shield { entered: ent_tx, dropped: drop_tx }.into();
        let _ = RegisterDragDrop(h, &target);
        let _ = ready_tx.send(GetCurrentThreadId());
        // 最多留 2 秒
        SetTimer(Some(h), 1, 2000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd == h {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(Some(h), 1);
        let _ = RevokeDragDrop(h);
        let _ = DestroyWindow(h);
        drop(target);
        OleUninitialize();
    });
    let tid = ready_rx.recv_timeout(Duration::from_millis(500)).ok().filter(|&t| t != 0)?;
    let quit = || unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    };
    nudge();
    let paths = match ent_rx.recv_timeout(Duration::from_millis(250)) {
        Ok(p) => p,
        Err(_) => {
            // 不是系统拖放（选文字、拖窗口……）：什么都不动
            quit();
            super::drag_note("winProbe: nothing entered the shield");
            return None;
        }
    };
    release();
    let _ = drop_rx.recv_timeout(Duration::from_millis(400));
    quit();
    Some(paths)
}

// —— 发起 ——

/// 正等着左键按下来的那个小窗口的线程（0 = 没有）。拿到它的一方说了算：要么开始拖放，要么收掉
static WAITING: AtomicU32 = AtomicU32::new(0);

struct SourceState {
    data: IDataObject,
    native: bool,
    done: Option<Box<dyn FnOnce(bool) + Send>>,
}

thread_local! {
    static SOURCE: std::cell::RefCell<Option<SourceState>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn source_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_LBUTTONDOWN {
        if let Some(mut st) = SOURCE.with(|s| s.borrow_mut().take()) {
            // 窗口先藏起来：拖放开始后它不该挡在光标下面
            let _ = ShowWindow(h, SW_HIDE);
            let me = GetCurrentThreadId();
            if WAITING.compare_exchange(me, 0, Ordering::AcqRel, Ordering::Acquire).is_err() {
                // 这一下按下还在路上时，拖放已经被取消了：左键早放开了，现在开始的话会立刻在光标处放下
                super::drag_note("winSource: cancelled before it started");
                if let Some(done) = st.done.take() {
                    done(false);
                }
                PostQuitMessage(0);
                return LRESULT(0);
            }
            let effects = if st.native { DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK } else { DROPEFFECT_COPY };
            let r = SHDoDragDrop(Some(h), &st.data, None::<&IDropSource>, effects);
            let dropped = matches!(r, Ok(e) if e != DROPEFFECT_NONE);
            super::drag_note(format!("winSource: drag finished {r:?}"));
            if let Some(done) = st.done.take() {
                done(dropped);
            }
            PostQuitMessage(0);
        }
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}

unsafe fn data_object(paths: &[PathBuf]) -> Option<IDataObject> {
    let pidls: Vec<_> = paths.iter().map(|p| ILCreateFromPathW(PCWSTR(wide(&p.to_string_lossy()).as_ptr()))).collect();
    if pidls.iter().any(|p| p.is_null()) {
        for p in pidls {
            ILFree(Some(p));
        }
        return None;
    }
    let consts: Vec<_> = pidls.iter().map(|p| *p as *const _).collect();
    let arr = SHCreateShellItemArrayFromIDLists(&consts);
    for p in pidls {
        ILFree(Some(p));
    }
    arr.ok()?.BindToHandler(None, &BHID_DataObject).ok()
}

/// 小窗口还在等左键按下来：收掉，不再开始。返回 false = 已经开始了（或没有）
pub fn stop_waiting() -> bool {
    let tid = WAITING.swap(0, Ordering::AcqRel);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    tid != 0
}

pub fn source(paths: Vec<PathBuf>, x: i32, y: i32, native: bool, done: Box<dyn FnOnce(bool) + Send>) -> bool {
    let (ready_tx, ready_rx) = mpsc::channel::<bool>();
    let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let d2 = done.clone();
    std::thread::spawn(move || unsafe {
        let _ = OleInitialize(None);
        let Some(data) = data_object(&paths) else {
            let _ = ready_tx.send(false);
            OleUninitialize();
            return;
        };
        let cls = class("ULPCDragSource", source_proc);
        let Some(h) = small_window(&cls, x, y) else {
            let _ = ready_tx.send(false);
            OleUninitialize();
            return;
        };
        let cb = d2.lock().unwrap().take();
        SOURCE.with(|s| *s.borrow_mut() = Some(SourceState { data, native, done: cb }));
        // 左键一直没按下来（被别的窗口挡了）：5 秒后收掉
        SetTimer(Some(h), 1, 5000, None);
        let me = GetCurrentThreadId();
        WAITING.store(me, Ordering::Release);
        let _ = ready_tx.send(true);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd == h {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(Some(h), 1);
        let _ = DestroyWindow(h);
        let _ = WAITING.compare_exchange(me, 0, Ordering::AcqRel, Ordering::Acquire);
        if let Some(mut st) = SOURCE.with(|s| s.borrow_mut().take()) {
            super::drag_note("winSource: closed before the button came down");
            if let Some(done) = st.done.take() {
                done(false);
            }
        }
        OleUninitialize();
    });
    match ready_rx.recv_timeout(Duration::from_millis(1500)) {
        Ok(true) => true,
        _ => {
            if let Some(d) = done.lock().unwrap().take() {
                drop(d);
            }
            false
        }
    }
}
