//! 找光标：光标周围亮一圈（连按两下 Ctrl、热键切到这台、锁住 / 放开光标时）。
//! 一个透明、置顶、不接收鼠标的小窗口，放在光标那里放一遍动画后藏起来，下次再用。

use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

const LABEL: &str = "ring";
/// 窗口边长（逻辑点）
const SIZE: f64 = 260.0;
static GEN: AtomicU64 = AtomicU64::new(0);

fn pct(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// (x, y)：本机系统坐标（Mac 是点，Windows 是物理像素）
pub fn show(app: &AppHandle, x: i32, y: i32, kind: &str) {
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let lang = app.state::<crate::AppState>().lang.lock().unwrap().clone();
    let mac = cfg!(target_os = "macos");
    let mods = crate::engine(app).and_then(|e| e.prefs().get("switchKeys").and_then(|v| v.as_str()).map(String::from));
    let keys = match mods.as_deref() {
        Some("ctrlShift") => "Ctrl+Shift+L",
        Some("altShift") if mac => "Option+Shift+L",
        Some("altShift") => "Alt+Shift+L",
        _ if mac => "Ctrl+Option+L",
        _ => "Ctrl+Alt+L",
    };
    let text = match kind {
        "lock" => crate::i18n::t(&lang, "ringLocked").replace("{keys}", keys),
        "unlock" => crate::i18n::t(&lang, "ringUnlocked"),
        _ => String::new(),
    };
    // 光标所在那块屏的缩放：Windows 上窗口大小按物理像素给
    let scale = crate::engine(app)
        .and_then(|e| e.devices().into_iter().find(|d| d.local))
        .and_then(|d| d.displays.into_iter().find(|s| x >= s.x && y >= s.y && x < s.x + s.width as i32 && y < s.y + s.height as i32))
        .map(|s| s.scale)
        .unwrap_or(1.0);
    let (app2, kind) = (app.clone(), kind.to_string());
    // 建窗口放到别的线程（在主线程上直接 build 会在 Windows 上卡住面板，和边框一样）
    std::thread::spawn(move || {
        let w = match app2.get_webview_window(LABEL) {
            Some(w) => w,
            None => {
                let b = WebviewWindowBuilder::new(&app2, LABEL, WebviewUrl::App(format!("ring.html#{}", pct(&serde_json::json!([kind, text]).to_string())).into()))
                    .title("UltraLinking")
                    .decorations(false)
                    .transparent(true)
                    .always_on_top(true)
                    .skip_taskbar(true)
                    .resizable(false)
                    .focused(false)
                    .shadow(false)
                    .visible_on_all_workspaces(true)
                    .visible(false);
                match b.build() {
                    Ok(w) => w,
                    Err(e) => {
                        eprintln!("找光标窗口建不了：{e}");
                        return;
                    }
                }
            }
        };
        #[cfg(target_os = "macos")]
        {
            let _ = scale;
            let _ = w.set_size(tauri::LogicalSize::new(SIZE, SIZE));
            let _ = w.set_position(tauri::LogicalPosition::new(x as f64 - SIZE / 2.0, y as f64 - SIZE / 2.0));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let px = (SIZE * scale).round() as i32;
            let _ = w.set_size(tauri::PhysicalSize::new(px as u32, px as u32));
            let _ = w.set_position(tauri::PhysicalPosition::new(x - px / 2, y - px / 2));
        }
        let _ = w.set_ignore_cursor_events(true);
        let _ = w.eval(format!("window.play && play({}, {})", serde_json::json!(kind), serde_json::json!(text)));
        let _ = w.show();
        std::thread::sleep(std::time::Duration::from_millis(1600));
        if GEN.load(Ordering::SeqCst) == gen {
            let _ = w.hide();
        }
    });
}
