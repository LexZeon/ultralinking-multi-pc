//! 收文件时屏幕下方的一枚进度提示：从哪台来、什么文件、多少了、按 Esc 取消。
//! 窗口透明、置顶、不接收鼠标（拖放和点击都穿过去），传完两秒后自己消失。

use std::sync::atomic::Ordering::SeqCst;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use ultralinking_core::files::State;
use ultralinking_core::Notice;

const LABEL: &str = "xfer";
const W: f64 = 420.0;
/// 比四行内容（约 101）高一截，卡片贴底，多出来的是透明的
const H: f64 = 128.0;

static HIDE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 现在该不该露着（窗口还在建的时候就结束了的话，建好也别露出来）
static WANT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BUILDING: Mutex<bool> = Mutex::new(false);
/// 最新的一条（窗口还在建时来的更新，建好后用它）
static LAST: Mutex<String> = Mutex::new(String::new());

fn size(n: u64) -> String {
    let f = n as f64;
    if f >= 1e9 {
        format!("{:.1} GB", f / 1e9)
    } else if f >= 1e6 {
        format!("{:.1} MB", f / 1e6)
    } else if f >= 1e3 {
        format!("{:.0} KB", f / 1e3)
    } else {
        format!("{n} B")
    }
}

/// 在主线程调用
pub fn update(app: &AppHandle, n: &Notice) {
    let Notice::Transfer { name, label, done, total, state, incoming, reason, .. } = n else { return };
    if !incoming {
        return; // 本机在总览里发出去的：进度显示在总览画面上
    }
    if reason == "gone" {
        // 这次拖放在本机没有下文了（拖去了别的电脑、换成了新的）：提示直接收掉
        HIDE_GEN.fetch_add(1, SeqCst);
        return hide(app);
    }
    let lang = app.state::<crate::AppState>().lang.lock().unwrap().clone();
    let t = |k: &str| crate::i18n::t(&lang, k);
    let esc = "Esc";
    let pct = if *total > 0 { (*done as f64 / *total as f64 * 100.0).min(100.0) } else { 100.0 };
    let (title, sub) = match state {
        State::Receiving if reason == "waitDrop" => (t("xferWaitDrop").replace("{name}", name), format!("{} / {} · {}", size(*done), size(*total), t("xferCancelHint").replace("{keys}", esc))),
        State::Receiving if reason == "clip" => (t("xferClipReceiving").replace("{name}", name), format!("{} / {}", size(*done), size(*total))),
        State::Receiving => (t("xferReceiving").replace("{name}", name), format!("{} / {} · {}", size(*done), size(*total), t("xferCancelHint").replace("{keys}", esc))),
        State::Retrying if reason == "permission" => (t("xferRetrying").replace("{name}", name), t("xferWhy_permission")),
        State::Retrying if reason == "offline" => (t("xferRetrying").replace("{name}", name), t("xferWhy_offline")),
        State::Retrying => (t("xferRetrying").replace("{name}", name), format!("{} / {}", size(*done), size(*total))),
        State::Done => (t("xferReady").replace("{name}", name), t("xferReadyHint")),
        State::Dropped if reason == "clip" => (t("xferClip"), String::new()),
        State::Dropped => (t("xferDropped"), String::new()),
        State::Cancelled => (t("xferCancelled"), String::new()),
        State::Failed => (t("xferFailed"), t(&format!("xferWhy_{reason}")).replace(&format!("xferWhy_{reason}"), reason)),
    };
    let finished = matches!(state, State::Dropped | State::Cancelled | State::Failed);
    let js = format!(
        "window.setXfer && setXfer({}, {}, {}, {}, {})",
        serde_json::to_string(label).unwrap_or_default(),
        serde_json::to_string(&title).unwrap_or_default(),
        serde_json::to_string(&sub).unwrap_or_default(),
        pct,
        serde_json::to_string(&format!("{state:?}").to_lowercase()).unwrap_or_default()
    );
    let gen = HIDE_GEN.fetch_add(1, SeqCst) + 1;
    show(app, js);
    if finished {
        let app2 = app.clone();
        // 没成的要留够时间看清原因
        let stay = if *state == State::Failed { 7000 } else { 2200 };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(stay));
            if HIDE_GEN.load(SeqCst) == gen {
                let a = app2.clone();
                let _ = app2.run_on_main_thread(move || {
                    if HIDE_GEN.load(SeqCst) == gen {
                        hide(&a);
                    }
                });
            }
        });
    }
}

fn hide(app: &AppHandle) {
    WANT.store(false, SeqCst);
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.hide();
    }
}

fn place(app: &AppHandle, w: &tauri::WebviewWindow) {
    // 光标所在那块屏的下方正中
    let Some(e) = crate::engine(app) else { return };
    let (cx, cy) = e.cursor();
    let ds = e.devices().into_iter().find(|d| d.local).map(|d| d.displays).unwrap_or_default();
    let Some(d) = ds.iter().find(|d| d.contains(cx, cy)).or(ds.first()) else { return };
    #[cfg(target_os = "macos")]
    {
        let _ = w.set_size(tauri::LogicalSize::new(W, H));
        let _ = w.set_position(tauri::LogicalPosition::new(d.x as f64 + (d.width as f64 - W) / 2.0, d.y as f64 + d.height as f64 - H - 72.0));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let s = d.scale.max(0.5);
        let (pw, ph) = ((W * s) as i32, (H * s) as i32);
        // 先挪到那块屏再定大小：跨到缩放比例不同的屏时，系统会按新比例改一次窗口大小
        let at = tauri::PhysicalPosition::new(d.x + (d.width as i32 - pw) / 2, d.y + d.height as i32 - ph - (72.0 * s) as i32);
        let _ = w.set_position(at);
        let _ = w.set_size(tauri::PhysicalSize::new(pw as u32, ph as u32));
        let _ = w.set_position(at);
    }
}

fn show(app: &AppHandle, js: String) {
    *LAST.lock().unwrap() = js.clone();
    WANT.store(true, SeqCst);
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.eval(&js);
        if !w.is_visible().unwrap_or(false) {
            place(app, &w);
            let _ = w.show();
        }
        return;
    }
    // 建窗口不能在主线程上直接 build（Windows 上会卡住面板），和边框一样放到别的线程
    let mut b = BUILDING.lock().unwrap();
    if *b {
        return;
    }
    *b = true;
    let app2 = app.clone();
    std::thread::spawn(move || {
        let w = WebviewWindowBuilder::new(&app2, LABEL, WebviewUrl::App("transfer.html".into()))
            .title("UltraLinking")
            .inner_size(W, H)
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .focused(false)
            .shadow(false)
            .visible_on_all_workspaces(true)
            .visible(false)
            .build();
        *BUILDING.lock().unwrap() = false;
        let Ok(w) = w else { return };
        let _ = w.set_ignore_cursor_events(true);
        place(&app2, &w);
        // 网页加载好再显示第一条
        std::thread::sleep(std::time::Duration::from_millis(250));
        let _ = js;
        let _ = w.eval(&*LAST.lock().unwrap());
        // 在主线程上看还要不要露，和 hide 不会交错
        let _ = app2.run_on_main_thread(move || {
            if WANT.load(SeqCst) {
                let _ = w.show();
            }
        });
    });
}
