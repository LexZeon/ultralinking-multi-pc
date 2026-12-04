//! 原型后端：托盘菜单、协同模式开关、模拟设备、布局读写。
//! 真实的设备发现与连接还没做，`mock_devices()` 以后换成局域网发现的结果。

pub mod cli;
mod i18n;

use serde::Serialize;
use std::{fs, path::PathBuf, sync::Mutex};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, Wry,
};

#[derive(Serialize, Clone)]
pub struct Display {
    id: String,
    name: String,
    width: u32,
    height: u32,
    /// 在这台电脑系统设置里的位置，以第一块屏左上角为原点
    x: i32,
    y: i32,
    /// 屏幕实际尺寸（毫米），给按真实比例显示和以后的 VR/AR 版用
    #[serde(rename = "physicalMm")]
    physical_mm: [u32; 2],
}

#[derive(Serialize, Clone)]
pub struct Device {
    id: String,
    name: String,
    os: String,
    online: bool,
    local: bool,
    displays: Vec<Display>,
}

/// 布局按原样存取（JSON）。v2：{"version":2,"devices":[{"id","x","y","pose":null}]}，
/// pose 留给 VR/AR 版放三维位置和朝向。v1 的 {"rects":[...]} 面板也能读。
type Layout = serde_json::Value;

struct TrayItems {
    toggle: CheckMenuItem<Wry>,
    open: MenuItem<Wry>,
    overview: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

struct AppState {
    collab: Mutex<bool>,
    lang: Mutex<String>,
    items: Mutex<Option<TrayItems>>,
}

pub fn mock_devices() -> Vec<Device> {
    let s = |id: &str, name: &str, w, h, x, y, mm: [u32; 2]| Display {
        id: id.into(),
        name: name.into(),
        width: w,
        height: h,
        x,
        y,
        physical_mm: mm,
    };
    let d = |id: &str, name: &str, os: &str, online, local, displays| Device {
        id: id.into(),
        name: name.into(),
        os: os.into(),
        online,
        local,
        displays,
    };
    vec![
        d("studio-pc", "工作室 PC", "windows", true, true, vec![
            s("main", "DELL U2723QE", 2560, 1440, 0, 0, [597, 336]),
            s("side", "竖屏", 1080, 1920, -1080, -240, [336, 597]),
        ]),
        d("macbook", "MacBook Pro", "macos", true, false, vec![
            s("builtin", "内建显示器", 1512, 982, 0, 0, [302, 196]),
            s("studio", "Studio Display", 2560, 1440, -524, -1440, [597, 336]),
        ]),
        d("imac", "客厅 iMac", "macos", true, false, vec![s("builtin", "内建显示器", 2240, 1260, 0, 0, [522, 294])]),
        d("travel", "出差笔记本", "windows", false, false, vec![s("builtin", "内建显示器", 1920, 1080, 0, 0, [344, 194])]),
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
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_icon_templated(Some(tray_image(on)));
    }
    // TODO: 真正开启/关闭输入捕获和网络连接
    let _ = app.emit("collab-mode-changed", on);
}

/// 托盘图标：和应用图标同一个形（两块错开的屏）。开 = 前面那块填满。
/// macOS 用黑色模板图，系统按菜单栏深浅自动配色；Windows 任务栏默认深色，用白色版。
fn tray_image(on: bool) -> tauri::image::Image<'static> {
    #[cfg(target_os = "macos")]
    let bytes: &[u8] = if on {
        include_bytes!("../icons/tray/on@2x.png")
    } else {
        include_bytes!("../icons/tray/off@2x.png")
    };
    #[cfg(not(target_os = "macos"))]
    let bytes: &[u8] = if on {
        include_bytes!("../icons/tray/on-light@2x.png")
    } else {
        include_bytes!("../icons/tray/off-light@2x.png")
    };
    tauri::image::Image::from_bytes(bytes).expect("托盘图标损坏")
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
        let _ = items.overview.set_text(i18n::t(&l, "trayOverview"));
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
        let _ = app.emit("panel-shown", ());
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
            let overview = MenuItem::with_id(app, "overview", i18n::t(&l, "trayOverview"), true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit = MenuItem::with_id(app, "quit", i18n::t(&l, "trayQuit"), true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&toggle, &open, &overview, &sep, &quit])?;
            *app.state::<AppState>().items.lock().unwrap() = Some(TrayItems {
                toggle: toggle.clone(),
                open: open.clone(),
                overview: overview.clone(),
                quit: quit.clone(),
            });

            TrayIconBuilder::with_id("main")
                .icon_templated(tray_image(false))
                .tooltip(i18n::t(&l, "trayTipOff"))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "toggle" => {
                        let on = !*app.state::<AppState>().collab.lock().unwrap();
                        apply_collab(app, on);
                    }
                    "open" | "overview" => {
                        show_panel(app);
                        let view = if event.id.as_ref() == "open" { "arrange" } else { "overview" };
                        let _ = app.emit("open-view", view);
                    }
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
