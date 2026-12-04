//! 原型后端：托盘菜单、协同模式开关、模拟设备、布局读写。
//! 真实的设备发现与连接还没做，`mock_devices()` 以后换成局域网发现的结果。

pub mod cli;
mod i18n;

use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, sync::Mutex};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, Wry,
};

#[derive(Serialize, Clone)]
pub struct Device {
    id: String,
    name: String,
    os: String,
    width: u32,
    height: u32,
    online: bool,
    local: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct Rect {
    id: String,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

#[derive(Serialize, Deserialize, Clone)]
struct Layout {
    version: u32,
    rects: Vec<Rect>,
}

struct TrayItems {
    toggle: CheckMenuItem<Wry>,
    open: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

struct AppState {
    collab: Mutex<bool>,
    lang: Mutex<String>,
    items: Mutex<Option<TrayItems>>,
}

pub fn mock_devices() -> Vec<Device> {
    let d = |id: &str, name: &str, os: &str, w, h, online, local| Device {
        id: id.into(),
        name: name.into(),
        os: os.into(),
        width: w,
        height: h,
        online,
        local,
    };
    vec![
        d("studio-pc", "工作室 PC", "windows", 2560, 1440, true, true),
        d("macbook", "MacBook Pro", "macos", 1512, 982, true, false),
        d("imac", "客厅 iMac", "macos", 2240, 1260, true, false),
        d("travel", "出差笔记本", "windows", 1920, 1080, false, false),
    ]
}

fn layout_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.join("layout.json"))
}

#[tauri::command]
fn list_devices() -> Vec<Device> {
    mock_devices()
}

#[tauri::command]
fn load_layout(app: AppHandle) -> Result<Option<Layout>, String> {
    let path = layout_path(&app)?;
    match fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s).map(Some).map_err(|e| e.to_string()),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
fn save_layout(app: AppHandle, layout: Layout) -> Result<(), String> {
    let path = layout_path(&app)?;
    let s = serde_json::to_string_pretty(&layout).map_err(|e| e.to_string())?;
    fs::write(path, s).map_err(|e| e.to_string())
}

#[tauri::command]
fn get_collab_mode(state: State<AppState>) -> bool {
    *state.collab.lock().unwrap()
}

#[tauri::command]
fn set_collab_mode(app: AppHandle, on: bool) {
    apply_collab(&app, on);
}

/// 托盘和面板都走这里，保证两边状态一致
fn apply_collab(app: &AppHandle, on: bool) {
    let state = app.state::<AppState>();
    *state.collab.lock().unwrap() = on;
    if let Some(items) = state.items.lock().unwrap().as_ref() {
        let _ = items.toggle.set_checked(on);
    }
    refresh_tooltip(app);
    // TODO: 真正开启/关闭输入捕获和网络连接
    let _ = app.emit("collab-mode-changed", on);
}

fn refresh_tooltip(app: &AppHandle) {
    let state = app.state::<AppState>();
    let lang = state.lang.lock().unwrap().clone();
    let key = if *state.collab.lock().unwrap() { "trayTipOn" } else { "trayTipOff" };
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(i18n::t(&lang, key)));
    }
}

/// 面板里换了语言，托盘菜单也跟着换
#[tauri::command]
fn set_language(app: AppHandle, lang: String) {
    let state = app.state::<AppState>();
    let l = i18n::normalize(&lang);
    if let Some(items) = state.items.lock().unwrap().as_ref() {
        let _ = items.toggle.set_text(i18n::t(&l, "trayCollab"));
        let _ = items.open.set_text(i18n::t(&l, "trayOpen"));
        let _ = items.quit.set_text(i18n::t(&l, "trayQuit"));
    }
    *state.lang.lock().unwrap() = l;
    refresh_tooltip(&app);
}

/// 所有语言包，给面板用
#[tauri::command]
fn get_locales() -> &'static std::collections::BTreeMap<String, i18n::Dict> {
    i18n::all()
}

fn show_panel(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("panel") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

pub fn run() {
    tauri::Builder::default()
        .manage(AppState {
            collab: Mutex::new(false),
            lang: Mutex::new(i18n::system_lang()),
            items: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            load_layout,
            save_layout,
            get_collab_mode,
            set_collab_mode,
            set_language,
            get_locales
        ])
        .setup(|app| {
            // Mac 上做成纯菜单栏应用，不占 Dock
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            // 窗口底材用系统材质：Mac 毛玻璃侧栏，Win11 Mica；会自动跟随「减少透明度」
            if let Some(win) = app.get_webview_window("panel") {
                #[cfg(target_os = "macos")]
                let _ = window_vibrancy::apply_vibrancy(
                    &win,
                    window_vibrancy::NSVisualEffectMaterial::Sidebar,
                    None,
                    None,
                );
                #[cfg(target_os = "windows")]
                let _ = window_vibrancy::apply_mica(&win, None);
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                let _ = &win;
            }

            let l = app.state::<AppState>().lang.lock().unwrap().clone();
            let toggle = CheckMenuItem::with_id(app, "toggle", i18n::t(&l, "trayCollab"), true, false, None::<&str>)?;
            let open = MenuItem::with_id(app, "open", i18n::t(&l, "trayOpen"), true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit = MenuItem::with_id(app, "quit", i18n::t(&l, "trayQuit"), true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&toggle, &open, &sep, &quit])?;
            *app.state::<AppState>().items.lock().unwrap() = Some(TrayItems {
                toggle: toggle.clone(),
                open: open.clone(),
                quit: quit.clone(),
            });

            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip(i18n::t(&l, "trayTipOff"))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "toggle" => {
                        let on = !*app.state::<AppState>().collab.lock().unwrap();
                        apply_collab(app, on);
                    }
                    "open" => show_panel(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                // 左键单击托盘图标直接打开面板，右键出菜单
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_panel(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        // 关闭面板只是隐藏，程序继续留在托盘
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("启动失败");
}
